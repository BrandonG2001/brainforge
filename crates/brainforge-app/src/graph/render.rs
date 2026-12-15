//! Drawing the graph: one triangle mesh for all edges and nodes, so even ten thousand
//! nodes cost a single draw call. Off-screen items are skipped (culling), and small
//! nodes are drawn with fewer triangles (level of detail).

use egui::epaint::{Mesh, Vertex, WHITE_UV};
use egui::{Color32, Pos2, Rect, Vec2, vec2};

/// Closest zoom out and in.
const ZOOM_RANGE: (f32, f32) = (0.005, 20.0);
/// Arrowheads are drawn only from this zoom in (they are too small to see before).
const ARROW_MIN_ZOOM: f32 = 0.4;
/// Width of the soft edge drawn around shapes, in pixels (anti-aliasing).
const FEATHER: f32 = 1.0;
/// Fewest and most segments a node circle is drawn with.
const SEGMENTS: (usize, usize) = (6, 32);

/// Where the graph is looked at from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    /// The graph point shown at the middle of the view.
    pub center: Vec2,
    /// Pixels per graph unit.
    pub zoom: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            center: Vec2::ZERO,
            zoom: 1.0,
        }
    }
}

impl Camera {
    /// Screen position of graph point `point` in the view `rect`.
    pub fn to_screen(&self, rect: Rect, point: Vec2) -> Pos2 {
        rect.center() + (point - self.center) * self.zoom
    }

    /// Graph point under screen position `screen` in the view `rect`.
    pub fn to_graph(&self, rect: Rect, screen: Pos2) -> Vec2 {
        self.center + (screen - rect.center()) / self.zoom
    }

    /// Zoom by `factor`, keeping the graph point under `anchor` in place.
    pub fn zoom_at(&mut self, rect: Rect, anchor: Pos2, factor: f32) {
        let before = self.to_graph(rect, anchor);
        self.zoom = (self.zoom * factor).clamp(ZOOM_RANGE.0, ZOOM_RANGE.1);
        self.center += before - self.to_graph(rect, anchor);
    }

    /// Center and zoom so every point fits in `rect` with a margin.
    pub fn fit(&mut self, rect: Rect, points: &[Vec2]) {
        let Some(&first) = points.first() else {
            return;
        };
        let (min, max) = points.iter().fold((first, first), |(min, max), &point| {
            (min.min(point), max.max(point))
        });
        let size = (max - min).max(Vec2::splat(50.0)) * 1.15;
        self.center = (min + max) * 0.5;
        self.zoom = (rect.width() / size.x)
            .min(rect.height() / size.y)
            .clamp(ZOOM_RANGE.0, ZOOM_RANGE.1);
    }
}

/// Appearance settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Display {
    /// Node size multiplier.
    pub node_size: f32,
    /// Link width in graph units.
    pub link_thickness: f32,
    /// Draw arrowheads showing link direction.
    pub arrows: bool,
    /// Zoom at which labels are fully shown (they fade in from half of it).
    pub text_fade: f32,
}

impl Default for Display {
    fn default() -> Self {
        Self {
            node_size: 1.0,
            link_thickness: 1.0,
            arrows: false,
            text_fade: 1.2,
        }
    }
}

impl Display {
    /// Label opacity at `zoom`, 0 (hidden) to 1.
    pub fn label_alpha(&self, zoom: f32) -> f32 {
        let start = self.text_fade * 0.5;
        ((zoom - start) / (self.text_fade - start).max(1e-3)).clamp(0.0, 1.0)
    }
}

/// Radius of a node with `degree` links, in graph units: better-linked notes are bigger.
pub fn node_radius(degree: usize, node_size: f32) -> f32 {
    node_size * (3.0 + (degree as f32).sqrt())
}

/// The hovered node: it and its neighbors stay bright, everything else fades.
#[derive(Debug, Clone, Copy)]
pub struct Highlight<'a> {
    /// The hovered node.
    pub node: usize,
    /// Per node: true for the hovered node and its neighbors.
    pub lit: &'a [bool],
    /// Color of the hovered node's links.
    pub color: Color32,
}

/// Everything drawn in one frame.
#[derive(Debug, Clone, Copy)]
pub struct Scene<'a> {
    /// Node positions (graph units).
    pub positions: &'a [Vec2],
    /// Node radii (graph units).
    pub radii: &'a [f32],
    /// Node colors.
    pub colors: &'a [Color32],
    /// Links as node index pairs.
    pub edges: &'a [(u32, u32)],
    /// Link color.
    pub edge_color: Color32,
    /// The hovered node, if any.
    pub highlight: Option<Highlight<'a>>,
}

/// Faded color for items outside the highlight.
fn faded(color: Color32) -> Color32 {
    color.gamma_multiply(0.2)
}

/// Builds a mesh, reusing unit circles between nodes.
#[derive(Default)]
struct MeshBuilder {
    mesh: Mesh,
    /// `circles[n]`: `n` unit vectors around a circle (filled on first use).
    circles: Vec<Vec<Vec2>>,
}

impl MeshBuilder {
    fn vertex(&mut self, pos: Pos2, color: Color32) -> u32 {
        let index = self.mesh.vertices.len() as u32;
        self.mesh.vertices.push(Vertex {
            pos,
            uv: WHITE_UV,
            color,
        });
        index
    }

    fn triangle(&mut self, a: u32, b: u32, c: u32) {
        self.mesh.indices.extend_from_slice(&[a, b, c]);
    }

    /// A filled circle with a soft rim.
    fn circle(&mut self, center: Pos2, radius: f32, color: Color32) {
        let segments = ((radius * 1.5) as usize).clamp(SEGMENTS.0, SEGMENTS.1);
        if self.circles.len() <= segments {
            self.circles.resize(segments + 1, Vec::new());
        }
        if self.circles[segments].is_empty() {
            self.circles[segments] = (0..segments)
                .map(|step| {
                    let angle = std::f32::consts::TAU * step as f32 / segments as f32;
                    vec2(angle.cos(), angle.sin())
                })
                .collect();
        }
        let inner = (radius - FEATHER * 0.5).max(0.0);
        let outer = radius + FEATHER * 0.5;
        let middle = self.vertex(center, color);
        // `mem::take` borrows the table out so `self` can be changed meanwhile.
        let directions = std::mem::take(&mut self.circles[segments]);
        for &direction in &directions {
            self.vertex(center + direction * inner, color);
            self.vertex(center + direction * outer, Color32::TRANSPARENT);
        }
        for step in 0..segments as u32 {
            let next = (step + 1) % segments as u32;
            let (inner_here, inner_next) = (middle + 1 + 2 * step, middle + 1 + 2 * next);
            self.triangle(middle, inner_here, inner_next);
            self.triangle(inner_here, inner_here + 1, inner_next + 1);
            self.triangle(inner_here, inner_next + 1, inner_next);
        }
        self.circles[segments] = directions;
    }

    /// A square dot, for nodes too small to show a circle (level of detail).
    fn dot(&mut self, center: Pos2, radius: f32, color: Color32) {
        let half = radius.max(0.5);
        let corners = [
            vec2(-half, -half),
            vec2(half, -half),
            vec2(half, half),
            vec2(-half, half),
        ];
        let first = self.vertex(center + corners[0], color);
        for corner in &corners[1..] {
            self.vertex(center + *corner, color);
        }
        self.triangle(first, first + 1, first + 2);
        self.triangle(first, first + 2, first + 3);
    }

    /// A line with soft edges; lines thinner than a pixel are drawn fainter instead.
    fn line(&mut self, from: Pos2, to: Pos2, width: f32, color: Color32) {
        let along = to - from;
        let length = along.length();
        if length < 0.5 {
            return;
        }
        let normal = vec2(-along.y, along.x) / length;
        let half = width * 0.5;
        let (inner, color) = if half < FEATHER * 0.5 {
            (0.0, color.gamma_multiply(half * 2.0 / FEATHER))
        } else {
            (half - FEATHER * 0.5, color)
        };
        let outer = inner + FEATHER;
        let first = self.vertex(from + normal * outer, Color32::TRANSPARENT);
        self.vertex(from + normal * inner, color);
        self.vertex(from - normal * inner, color);
        self.vertex(from - normal * outer, Color32::TRANSPARENT);
        self.vertex(to + normal * outer, Color32::TRANSPARENT);
        self.vertex(to + normal * inner, color);
        self.vertex(to - normal * inner, color);
        self.vertex(to - normal * outer, Color32::TRANSPARENT);
        for strip in 0..3 {
            let (a, b) = (first + strip, first + strip + 1);
            self.triangle(a, b, b + 4);
            self.triangle(a, b + 4, a + 4);
        }
    }

    fn arrow(&mut self, tip: Pos2, direction: Vec2, size: f32, color: Color32) {
        let normal = vec2(-direction.y, direction.x);
        let base = tip - direction * size;
        let a = self.vertex(tip, color);
        self.vertex(base + normal * size * 0.5, color);
        self.vertex(base - normal * size * 0.5, color);
        self.triangle(a, a + 1, a + 2);
    }
}

/// Build the mesh for one frame.
///
/// # Arguments
///
/// * `scene` - Nodes, links and highlight
/// * `camera` - Where the view looks
/// * `rect` - The view on screen (items outside it are skipped)
/// * `display` - Sizes and arrowheads
///
/// # Returns
///
/// A mesh of links (under) and nodes (over), in screen coordinates
pub fn build_mesh(scene: &Scene<'_>, camera: &Camera, rect: Rect, display: &Display) -> Mesh {
    let zoom = camera.zoom;
    let screen: Vec<Pos2> = scene
        .positions
        .iter()
        .map(|&point| camera.to_screen(rect, point))
        .collect();
    let width = (display.link_thickness * zoom).clamp(0.2, 8.0);
    let arrows = display.arrows && zoom >= ARROW_MIN_ZOOM;
    let mut builder = MeshBuilder::default();
    // Reserving the worst case up front avoids re-copying the buffers as they grow.
    builder
        .mesh
        .reserve_vertices(scene.edges.len() * 11 + screen.len() * 17);
    builder
        .mesh
        .reserve_triangles(scene.edges.len() * 7 + screen.len() * 21);
    for &(source, target) in scene.edges {
        let (source, target) = (source as usize, target as usize);
        let (Some(&from), Some(&to)) = (screen.get(source), screen.get(target)) else {
            continue;
        };
        if !rect.intersects(Rect::from_two_pos(from, to)) {
            continue;
        }
        let color = match scene.highlight {
            Some(highlight) if highlight.node == source || highlight.node == target => {
                highlight.color
            }
            Some(_) => faded(scene.edge_color),
            None => scene.edge_color,
        };
        builder.line(from, to, width, color);
        let along = to - from;
        let length = along.length();
        let radius = scene.radii.get(target).copied().unwrap_or(0.0) * zoom;
        if arrows && length > radius + 1.0 {
            let direction = along / length;
            let size = (4.0 * display.link_thickness * zoom).clamp(3.0, 14.0);
            builder.arrow(to - direction * radius, direction, size, color);
        }
    }
    for (index, &center) in screen.iter().enumerate() {
        let radius = scene.radii.get(index).copied().unwrap_or(1.0) * zoom;
        if !rect.expand(radius + FEATHER).contains(center) {
            continue;
        }
        let base = scene.colors.get(index).copied().unwrap_or(Color32::GRAY);
        let color = match scene.highlight {
            Some(highlight) if !highlight.lit.get(index).copied().unwrap_or(false) => faded(base),
            _ => base,
        };
        if radius < 1.5 {
            builder.dot(center, radius, color);
        } else {
            builder.circle(center, radius, color);
        }
    }
    builder.mesh
}

/// The node under `pointer`, preferring the nearest when several overlap.
///
/// # Arguments
///
/// * `positions`, `radii` - Nodes in graph units
/// * `camera`, `rect` - The view
/// * `pointer` - Screen position
pub fn hit(
    positions: &[Vec2],
    radii: &[f32],
    camera: &Camera,
    rect: Rect,
    pointer: Pos2,
) -> Option<usize> {
    let point = camera.to_graph(rect, pointer);
    // Tiny nodes still get a few pixels of target.
    let slack = 4.0 / camera.zoom;
    positions
        .iter()
        .zip(radii)
        .enumerate()
        .filter_map(|(index, (&position, &radius))| {
            let distance = (position - point).length();
            (distance <= radius.max(slack)).then_some((index, distance))
        })
        .min_by(|(_, first), (_, second)| first.total_cmp(second))
        .map(|(index, _)| index)
}

#[cfg(test)]
mod tests {
    use egui::pos2;

    use super::*;

    fn view() -> Rect {
        Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0))
    }

    #[test]
    fn camera_round_trips_and_zooms_around_the_anchor() {
        let rect = view();
        let mut camera = Camera {
            center: vec2(10.0, -5.0),
            zoom: 2.0,
        };
        let anchor = pos2(600.0, 100.0);
        let under = camera.to_graph(rect, anchor);

        camera.zoom_at(rect, anchor, 1.5);

        assert!((camera.to_graph(rect, anchor) - under).length() < 1e-3);
        assert!((camera.zoom - 3.0).abs() < 1e-6);
        let point = vec2(3.0, 4.0);
        assert!((camera.to_graph(rect, camera.to_screen(rect, point)) - point).length() < 1e-3);
    }

    #[test]
    fn fit_shows_every_point() {
        let rect = view();
        let points = [vec2(-500.0, 0.0), vec2(700.0, 300.0), vec2(0.0, -900.0)];
        let mut camera = Camera::default();

        camera.fit(rect, &points);

        assert!(
            points
                .iter()
                .all(|&point| rect.contains(camera.to_screen(rect, point)))
        );
    }

    #[test]
    fn mesh_skips_off_screen_items_and_simplifies_small_nodes() {
        let rect = view();
        let positions = [vec2(0.0, 0.0), vec2(50.0, 0.0), vec2(5000.0, 5000.0)];
        let radii = [5.0, 5.0, 5.0];
        let colors = [Color32::WHITE; 3];
        let edges = [(0, 1), (1, 2), (2, 2)];
        let scene = Scene {
            positions: &positions,
            radii: &radii,
            colors: &colors,
            edges: &edges,
            edge_color: Color32::GRAY,
            highlight: None,
        };
        let near = Camera::default();
        let far = Camera {
            zoom: 0.05,
            ..Camera::default()
        };

        let close = build_mesh(&scene, &near, rect, &Display::default());
        let distant = build_mesh(&scene, &far, rect, &Display::default());

        // Close: two circles (the third node is off screen) and two visible links
        // (the one towards the far node still crosses the view).
        let circle = 1 + 2 * 7;
        assert_eq!(close.vertices.len(), 2 * circle + 2 * 8);
        // Far: every node is a 4-vertex dot; the short link vanishes.
        assert!(distant.vertices.len() < close.vertices.len());
        assert!(close.is_valid() && distant.is_valid());
    }

    #[test]
    fn highlight_fades_unrelated_nodes() {
        let rect = view();
        let positions = [vec2(0.0, 0.0), vec2(40.0, 0.0), vec2(-40.0, 0.0)];
        let radii = [5.0; 3];
        let colors = [Color32::WHITE; 3];
        let lit = [true, true, false];
        let scene = Scene {
            positions: &positions,
            radii: &radii,
            colors: &colors,
            edges: &[(0, 1)],
            edge_color: Color32::GRAY,
            highlight: Some(Highlight {
                node: 0,
                lit: &lit,
                color: Color32::RED,
            }),
        };

        let mesh = build_mesh(&scene, &Camera::default(), rect, &Display::default());

        assert!(
            mesh.vertices
                .iter()
                .any(|vertex| vertex.color == Color32::RED)
        );
        assert!(
            mesh.vertices
                .iter()
                .any(|vertex| vertex.color == faded(Color32::WHITE))
        );
    }

    #[test]
    fn hit_finds_the_nearest_node_within_reach() {
        let rect = view();
        let camera = Camera::default();
        let positions = [vec2(0.0, 0.0), vec2(8.0, 0.0)];
        let radii = [5.0, 5.0];

        let on_second = hit(
            &positions,
            &radii,
            &camera,
            rect,
            rect.center() + vec2(7.0, 0.0),
        );
        let empty = hit(
            &positions,
            &radii,
            &camera,
            rect,
            rect.center() + vec2(0.0, 40.0),
        );

        assert_eq!(on_second, Some(1));
        assert_eq!(empty, None);
    }

    #[test]
    fn labels_fade_in_with_zoom() {
        let display = Display::default();

        assert_eq!(display.label_alpha(0.1), 0.0);
        assert_eq!(display.label_alpha(display.text_fade), 1.0);
        assert!(display.label_alpha(display.text_fade * 0.75) > 0.0);
    }
}
