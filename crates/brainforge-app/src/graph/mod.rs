//! The graph view: notes as nodes and links as edges, laid out by a force simulation on
//! its own thread and drawn with a custom painter.
//!
//! The same view serves the global graph (a tab) and the local graph of the active note
//! (a sidebar view, limited to a number of links away).

pub mod layout;
pub mod model;
pub mod render;

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::Receiver;
use std::time::Duration;

use brainforge_core::{Vault, VaultPath};
use brainforge_search::Query;
use egui::{
    Align2, Button, Color32, CornerRadius, DragValue, FontId, Frame, Rect, Role, ScrollArea, Sense,
    Shape, Slider, TextEdit, Ui, UiBuilder, Vec2, WidgetInfo, vec2,
};

use self::layout::{Forces, LayoutWorker, initial_position};
use self::model::{BuildInput, Filters, GraphData, NodeKind};
use self::render::{Camera, Display, Highlight, Scene, build_mesh, hit, node_radius};
use crate::search::{SearchHandle, spawn_job, take_result};

/// Shortest time between layout steps: one per frame at 60 FPS (tests run flat out).
const STEP_INTERVAL: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_millis(16)
};
/// Most labels drawn at once (beyond that they would overlap into noise anyway).
const MAX_LABELS: usize = 400;
/// Starting energy when a graph changes but most nodes keep their places.
const REHEAT: f32 = 0.3;
/// Width of the settings panel.
const PANEL_WIDTH: f32 = 250.0;
/// Colors offered for new groups, in order.
const GROUP_COLORS: [Color32; 8] = [
    Color32::from_rgb(0x4e, 0x8c, 0xe8),
    Color32::from_rgb(0x4c, 0xaf, 0x50),
    Color32::from_rgb(0xef, 0x8a, 0x17),
    Color32::from_rgb(0x9c, 0x6a, 0xde),
    Color32::from_rgb(0xe8, 0x4a, 0x5f),
    Color32::from_rgb(0x26, 0xa6, 0x9a),
    Color32::from_rgb(0xe6, 0xc2, 0x29),
    Color32::from_rgb(0xec, 0x6f, 0xb5),
];
/// Attachment and tag node colors.
const ATTACHMENT_COLOR: Color32 = Color32::from_rgb(0xd4, 0xa0, 0x17);
const TAG_COLOR: Color32 = Color32::from_rgb(0x4c, 0xaf, 0x50);

/// Nodes matching a search query get the group's color.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// Search query selecting the group's files.
    pub query: String,
    /// Node color.
    pub color: Color32,
}

/// Everything the settings panel controls.
#[derive(Debug, Clone, PartialEq)]
pub struct GraphSettings {
    /// Which nodes are shown.
    pub filters: Filters,
    /// Color groups; a node takes the first matching one.
    pub groups: Vec<Group>,
    /// Sizes, arrows and labels.
    pub display: Display,
    /// Layout forces.
    pub forces: Forces,
    /// Local graph: links away from the active note to include.
    pub depth: usize,
}

impl Default for GraphSettings {
    fn default() -> Self {
        Self {
            filters: Filters::default(),
            groups: Vec::new(),
            display: Display::default(),
            forces: Forces::default(),
            depth: 1,
        }
    }
}

/// What the view is built from, borrowed from the workspace each frame.
#[derive(Debug, Clone, Copy)]
pub struct GraphSource<'a> {
    /// The vault.
    pub vault: &'a Vault,
    /// Bumps whenever the vault index changes.
    pub generation: u64,
    /// Runs filter and group queries.
    pub search: &'a SearchHandle,
    /// The local graph's center note (`None` for the global graph).
    pub center: Option<&'a VaultPath>,
}

/// A node the user clicked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphClick {
    /// Its file.
    pub path: VaultPath,
    /// Ctrl was held (open in a new tab).
    pub new_tab: bool,
}

/// Paths matching the filter query and each group query.
#[derive(Debug, Clone, Default)]
struct Sets {
    filter: Option<HashSet<String>>,
    groups: Vec<HashSet<String>>,
}

/// Filter and group query results, searched in the background.
#[derive(Debug, Default)]
struct QuerySets {
    /// Queries and index version of `sets` (or of the running job).
    key: Option<(Vec<String>, u64)>,
    job: Option<Receiver<Result<Sets, String>>>,
    sets: Sets,
    error: Option<String>,
    /// Bumps whenever `sets` changes.
    serial: u64,
}

impl QuerySets {
    /// Start searching if the queries or the index changed; collect finished results.
    fn update(&mut self, ctx: &egui::Context, search: &SearchHandle, queries: Vec<String>) {
        if let Some(result) = take_result(&mut self.job) {
            match result {
                Ok(sets) => {
                    self.sets = sets;
                    self.error = None;
                }
                Err(error) => self.error = Some(error),
            }
            self.serial += 1;
        }
        let any = queries.iter().any(|query| !query.trim().is_empty());
        // Without queries the results never depend on the index.
        let key = (queries, if any { search.version() } else { 0 });
        if self.key.as_ref() == Some(&key) {
            return;
        }
        if !any {
            self.sets = Sets {
                filter: None,
                groups: vec![HashSet::new(); key.0.len().saturating_sub(1)],
            };
            self.error = None;
            self.job = None;
            self.serial += 1;
        } else {
            let (search, queries) = (search.clone(), key.0.clone());
            self.job = Some(spawn_job(ctx, move || run_queries(&search, &queries)));
        }
        self.key = Some(key);
    }
}

/// Search every query; the first is the filter (empty: none), the rest are groups.
fn run_queries(search: &SearchHandle, queries: &[String]) -> Result<Sets, String> {
    let matches = |text: &str| -> Result<Option<HashSet<String>>, String> {
        match Query::parse(text).map_err(|error| error.to_string())? {
            None => Ok(None),
            Some(query) => Ok(Some(search.paths(&query)?.into_iter().collect())),
        }
    };
    let (filter, groups) = match queries.split_first() {
        Some((filter, groups)) => (Some(filter), groups),
        None => (None, &[][..]),
    };
    Ok(Sets {
        filter: filter.map_or(Ok(None), |filter| matches(filter))?,
        groups: groups
            .iter()
            .map(|group| Ok(matches(group)?.unwrap_or_default()))
            .collect::<Result<_, String>>()?,
    })
}

/// What a built graph was built from.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BuildKey {
    generation: u64,
    revision: u64,
    sets: u64,
    center: Option<VaultPath>,
}

/// A graph view and its state.
#[derive(Debug)]
pub struct GraphView {
    local: bool,
    settings: GraphSettings,
    settings_open: bool,
    /// Bumps when filters, groups or depth change.
    revision: u64,
    queries: QuerySets,
    built: Option<BuildKey>,
    data: GraphData,
    /// Identifies the current graph to the layout thread.
    graph_id: u64,
    positions: Vec<Vec2>,
    seen_frame: u64,
    worker: Option<LayoutWorker>,
    camera: Camera,
    /// Keep everything in view until the user pans or zooms.
    follow: bool,
    hover: Option<usize>,
    /// Hovered node and its neighbors.
    lit: Vec<bool>,
    dragging: Option<usize>,
    /// Where the view was drawn last.
    rect: Rect,
}

impl GraphView {
    /// A new view; `local` for the active note's neighborhood.
    pub fn new(local: bool) -> Self {
        Self {
            local,
            settings: GraphSettings::default(),
            settings_open: false,
            revision: 0,
            queries: QuerySets::default(),
            built: None,
            data: GraphData::default(),
            graph_id: 0,
            positions: Vec::new(),
            seen_frame: 0,
            worker: None,
            camera: Camera::default(),
            follow: true,
            hover: None,
            lit: Vec::new(),
            dragging: None,
            rect: Rect::NOTHING,
        }
    }

    /// Draw the view and handle input.
    ///
    /// # Arguments
    ///
    /// * `ui` - Where to draw (the view fills the available space)
    /// * `source` - The vault and search index
    ///
    /// # Returns
    ///
    /// The clicked node's file, if one was clicked
    pub fn show(&mut self, ui: &mut Ui, source: &GraphSource<'_>) -> Option<GraphClick> {
        let ctx = ui.ctx().clone();
        let queries = std::iter::once(&self.settings.filters.search)
            .chain(self.settings.groups.iter().map(|group| &group.query))
            .cloned()
            .collect();
        self.queries.update(&ctx, source.search, queries);
        self.rebuild(&ctx, source);
        if let Some(worker) = &self.worker
            && worker.published() != self.seen_frame
        {
            self.seen_frame = worker.published();
            if self.dragging.is_none() {
                worker.read(self.graph_id, &mut self.positions);
            }
        }
        let (rect, response) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        response.widget_info(|| {
            let name = if self.local {
                "Local graph"
            } else {
                "Graph view"
            };
            WidgetInfo::labeled(Role::Image, true, name)
        });
        self.rect = rect;
        let radii: Vec<f32> = (0..self.data.nodes.len())
            .map(|node| node_radius(self.data.degree(node), self.settings.display.node_size))
            .collect();
        let click = self.interact(ui, &response, &radii);
        if self.follow {
            self.camera.fit(rect, &self.positions);
        }
        self.paint(ui, rect, &radii);
        self.overlay(ui, rect);
        click
    }

    /// Build the graph again if anything it depends on changed.
    fn rebuild(&mut self, ctx: &egui::Context, source: &GraphSource<'_>) {
        let key = BuildKey {
            generation: source.generation,
            revision: self.revision,
            sets: self.queries.serial,
            center: source.center.cloned(),
        };
        if self.built.as_ref() == Some(&key) {
            return;
        }
        let index = source.vault.index();
        let center = if self.local {
            match source.center.and_then(|path| index.id(path)) {
                Some(id) => Some((id, self.settings.depth)),
                None => {
                    self.built = Some(key);
                    self.replace(ctx, GraphData::default());
                    return;
                }
            }
        } else {
            None
        };
        let data = GraphData::build(BuildInput {
            index,
            filters: &self.settings.filters,
            matches: self.queries.sets.filter.as_ref(),
            groups: &self.queries.sets.groups,
            local: center,
        });
        self.built = Some(key);
        self.replace(ctx, data);
    }

    /// Show `data`, keeping nodes that were already shown where they were.
    fn replace(&mut self, ctx: &egui::Context, data: GraphData) {
        if data.same_shape(&self.data) {
            // Only colors or labels changed.
            self.data = data;
            return;
        }
        let old: HashMap<&str, Vec2> = self
            .data
            .nodes
            .iter()
            .map(|node| node.key.as_str())
            .zip(self.positions.iter().copied())
            .collect();
        let kept = data
            .nodes
            .iter()
            .filter(|node| old.contains_key(node.key.as_str()))
            .count();
        let positions: Vec<Vec2> = data
            .nodes
            .iter()
            .enumerate()
            .map(|(index, node)| {
                old.get(node.key.as_str()).copied().unwrap_or_else(|| {
                    // A new node starts next to a neighbor that was already shown.
                    data.neighbors(index)
                        .iter()
                        .find_map(|&neighbor| old.get(data.nodes[neighbor as usize].key.as_str()))
                        .map_or_else(
                            || initial_position(index),
                            |&near| near + initial_position(index % 7 + 1),
                        )
                })
            })
            .collect();
        let alpha = if kept == 0 { 1.0 } else { REHEAT };
        let forces = self.settings.forces;
        let worker = self
            .worker
            .get_or_insert_with(|| LayoutWorker::start(ctx, forces, STEP_INTERVAL));
        self.graph_id += 1;
        worker.set_graph(self.graph_id, positions.clone(), data.edges.clone(), alpha);
        self.positions = positions;
        self.data = data;
        self.hover = None;
        self.dragging = None;
        self.lit.clear();
    }

    /// Hover, drag, pan, zoom and click.
    fn interact(
        &mut self,
        ui: &Ui,
        response: &egui::Response,
        radii: &[f32],
    ) -> Option<GraphClick> {
        let rect = response.rect;
        let pointer = response.hover_pos();
        if self.dragging.is_none() {
            let hovered = pointer
                .and_then(|pointer| hit(&self.positions, radii, &self.camera, rect, pointer));
            if hovered != self.hover {
                self.hover = hovered;
                self.lit = vec![false; self.data.nodes.len()];
                if let Some(node) = hovered {
                    self.lit[node] = true;
                    for &neighbor in self.data.neighbors(node) {
                        self.lit[neighbor as usize] = true;
                    }
                }
            }
        }
        if response.drag_started() {
            self.dragging = self.hover;
        }
        if response.dragged() {
            match (self.dragging, response.interact_pointer_pos()) {
                (Some(node), Some(pointer)) => {
                    let position = self.camera.to_graph(rect, pointer);
                    if let Some(slot) = self.positions.get_mut(node) {
                        *slot = position;
                    }
                    if let Some(worker) = &self.worker {
                        worker.hold(node, Some(position));
                    }
                }
                _ => {
                    self.camera.center -= response.drag_delta() / self.camera.zoom;
                    self.follow = false;
                }
            }
        }
        if response.drag_stopped()
            && let Some(node) = self.dragging.take()
            && let Some(worker) = &self.worker
        {
            worker.hold(node, None);
        }
        if response.hovered()
            && let Some(pointer) = pointer
        {
            let scroll = ui.input(|input| input.smooth_scroll_delta.y);
            if scroll != 0.0 {
                self.camera.zoom_at(rect, pointer, (scroll * 0.0015).exp());
                self.follow = false;
            }
        }
        if !response.clicked() {
            return None;
        }
        let path = self.data.nodes.get(self.hover?)?.path.clone()?;
        Some(GraphClick {
            path,
            new_tab: ui.input(|input| input.modifiers.command),
        })
    }

    /// Draw nodes, links and labels.
    fn paint(&self, ui: &Ui, rect: Rect, radii: &[f32]) {
        let visuals = ui.visuals();
        let text = visuals.text_color();
        let accent = visuals.selection.bg_fill;
        let center_key = self.built.as_ref().and_then(|key| key.center.as_ref());
        let colors: Vec<Color32> = self
            .data
            .nodes
            .iter()
            .map(|node| {
                if self.local && node.path.as_ref() == center_key {
                    return accent;
                }
                if let Some(group) = node.group.and_then(|group| self.settings.groups.get(group)) {
                    return group.color;
                }
                match node.kind {
                    NodeKind::Note => text,
                    NodeKind::Attachment => ATTACHMENT_COLOR,
                    NodeKind::Tag => TAG_COLOR,
                    NodeKind::Unresolved => text.gamma_multiply(0.35),
                }
            })
            .collect();
        let highlight = self.hover.map(|node| Highlight {
            node,
            lit: &self.lit,
            color: accent,
        });
        let scene = Scene {
            positions: &self.positions,
            radii,
            colors: &colors,
            edges: &self.data.edges,
            edge_color: text.gamma_multiply(0.3),
            highlight,
        };
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, CornerRadius::ZERO, visuals.extreme_bg_color);
        let display = &self.settings.display;
        painter.add(Shape::mesh(build_mesh(&scene, &self.camera, rect, display)));
        // Labels: all of them once zoomed in enough, the hovered neighborhood always.
        let alpha = display.label_alpha(self.camera.zoom);
        let font = FontId::proportional(12.0);
        let mut drawn = 0;
        for (index, node) in self.data.nodes.iter().enumerate() {
            let lit = self.lit.get(index).copied().unwrap_or(false);
            let opacity = if lit { 1.0 } else { alpha };
            if opacity <= 0.0 || (drawn >= MAX_LABELS && !lit) {
                continue;
            }
            let Some(&position) = self.positions.get(index) else {
                continue;
            };
            let anchor = self.camera.to_screen(rect, position);
            if !rect.contains(anchor) {
                continue;
            }
            let below = anchor + vec2(0.0, radii[index] * self.camera.zoom + 2.0);
            let color = if self.hover.is_some() && !lit {
                text.gamma_multiply(opacity * 0.2)
            } else {
                text.gamma_multiply(opacity)
            };
            painter.text(below, Align2::CENTER_TOP, &node.label, font.clone(), color);
            drawn += 1;
        }
        let notes = self
            .data
            .nodes
            .iter()
            .filter(|node| node.kind == NodeKind::Note)
            .count();
        painter.text(
            rect.left_top() + vec2(8.0, 8.0),
            Align2::LEFT_TOP,
            format!("{notes} notes, {} links", self.data.edges.len()),
            FontId::proportional(11.0),
            text.gamma_multiply(0.6),
        );
    }

    /// The settings button and panel in the top-right corner.
    fn overlay(&mut self, ui: &mut Ui, rect: Rect) {
        let width = PANEL_WIDTH.min(rect.width() - 16.0).max(80.0);
        let area = Rect::from_min_size(
            rect.right_top() + vec2(-width - 8.0, 8.0),
            vec2(width, (rect.height() - 16.0).max(40.0)),
        );
        ui.scope_builder(UiBuilder::new().max_rect(area), |ui| {
            Frame::popup(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.toggle_value(&mut self.settings_open, "Graph settings");
                    if ui
                        .button("Fit")
                        .on_hover_text("Show the whole graph")
                        .clicked()
                    {
                        self.follow = true;
                    }
                });
                if self.settings_open {
                    ScrollArea::vertical()
                        .max_height(area.height() - 60.0)
                        .show(ui, |ui| self.settings_panel(ui));
                }
            });
        });
    }

    fn settings_panel(&mut self, ui: &mut Ui) {
        let before = self.settings.clone();
        let settings = &mut self.settings;
        ui.strong("Filters");
        let label = ui.label("Search files");
        ui.add(TextEdit::singleline(&mut settings.filters.search).desired_width(f32::INFINITY))
            .labelled_by(label.id);
        if let Some(error) = &self.queries.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        let filters = &mut settings.filters;
        ui.checkbox(&mut filters.tags, "Tags");
        ui.checkbox(&mut filters.attachments, "Attachments");
        ui.checkbox(&mut filters.existing_only, "Existing files only");
        ui.checkbox(&mut filters.orphans, "Orphans");
        if self.local {
            ui.horizontal(|ui| {
                ui.label("Depth");
                ui.add(DragValue::new(&mut settings.depth).range(1..=5));
            });
        }
        ui.separator();
        ui.strong("Groups");
        let mut remove = None;
        for (index, group) in settings.groups.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                ui.color_edit_button_srgba(&mut group.color);
                ui.add(TextEdit::singleline(&mut group.query).desired_width(width_left(ui, 60.0)));
                if ui.small_button("Remove").clicked() {
                    remove = Some(index);
                }
            });
        }
        if let Some(index) = remove {
            settings.groups.remove(index);
        }
        if ui.add(Button::new("New group")).clicked() {
            let color = GROUP_COLORS[settings.groups.len() % GROUP_COLORS.len()];
            settings.groups.push(Group {
                query: String::new(),
                color,
            });
        }
        ui.separator();
        ui.strong("Display");
        let display = &mut settings.display;
        ui.checkbox(&mut display.arrows, "Arrows");
        ui.add(Slider::new(&mut display.text_fade, 0.2..=4.0).text("Text fade threshold"));
        ui.add(Slider::new(&mut display.node_size, 0.2..=4.0).text("Node size"));
        ui.add(Slider::new(&mut display.link_thickness, 0.2..=5.0).text("Link thickness"));
        ui.separator();
        ui.strong("Forces");
        let forces = &mut settings.forces;
        ui.add(Slider::new(&mut forces.center, 0.0..=1.0).text("Center force"));
        ui.add(Slider::new(&mut forces.repel, 0.0..=5.0).text("Repel force"));
        ui.add(Slider::new(&mut forces.link, 0.0..=2.0).text("Link force"));
        ui.add(Slider::new(&mut forces.link_distance, 5.0..=300.0).text("Link distance"));
        if settings.filters != before.filters
            || settings.groups != before.groups
            || settings.depth != before.depth
        {
            self.revision += 1;
        }
        if settings.forces != before.forces
            && let Some(worker) = &self.worker
        {
            worker.set_forces(settings.forces);
        }
    }

    /// True once the layout of the current graph has come to rest.
    #[cfg(test)]
    pub fn rested(&self) -> bool {
        self.worker.as_ref().is_none_or(LayoutWorker::rested)
    }

    /// Screen position of the node with `key`, as last drawn.
    #[cfg(test)]
    pub fn node_screen_pos(&self, key: &str) -> Option<egui::Pos2> {
        let index = self.data.nodes.iter().position(|node| node.key == key)?;
        Some(
            self.camera
                .to_screen(self.rect, *self.positions.get(index)?),
        )
    }

    /// Keys of the shown nodes.
    #[cfg(test)]
    pub fn node_keys(&self) -> Vec<&str> {
        self.data
            .nodes
            .iter()
            .map(|node| node.key.as_str())
            .collect()
    }
}

/// Width left in the row after reserving `reserve` points.
fn width_left(ui: &Ui, reserve: f32) -> f32 {
    (ui.available_width() - reserve).max(40.0)
}
