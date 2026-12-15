//! Force-directed graph layout: springs along links, Barnes-Hut repulsion between all
//! nodes and a pull toward the center, cooled over time (the scheme d3-force uses).
//!
//! [`Simulation`] is the pure algorithm; [`LayoutWorker`] runs it on its own thread and
//! publishes positions for the UI to draw.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use egui::{Context, Vec2, vec2};
// `prelude::*` brings rayon's parallel-iterator traits (`par_iter`) into scope.
use rayon::prelude::*;

/// The simulation stops once its energy (`alpha`) falls below this.
const ALPHA_MIN: f32 = 0.001;
/// Fraction of the way `alpha` moves to its target per step (about 300 steps to cool).
const ALPHA_DECAY: f32 = 0.0228;
/// `alpha` is held here while a node is dragged, so its neighbors follow.
const ALPHA_DRAGGING: f32 = 0.3;
/// Fraction of velocity lost per step (friction).
const VELOCITY_DECAY: f32 = 0.4;
/// Barnes-Hut accuracy: a cell this small relative to its distance counts as one body.
const THETA: f32 = 0.9;
/// Squared distances are at least this, so overlapping nodes do not fling apart.
const MIN_DISTANCE_SQUARED: f32 = 1.0;
/// Repulsion per unit of the repel setting (d3-force's default many-body strength).
const REPEL_SCALE: f32 = 30.0;
/// Most points in a quadtree leaf (compared pairwise).
const LEAF_SIZE: usize = 8;
/// Deepest quadtree level (coincident points end up in one leaf).
const MAX_DEPTH: u32 = 24;

/// Strengths of the layout forces.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Forces {
    /// Pull of every node toward the center (0 to 1).
    pub center: f32,
    /// Repulsion between nodes (0 to 5; 1 is d3-force's default).
    pub repel: f32,
    /// Spring strength along links (0 to 2).
    pub link: f32,
    /// Rest length of the link springs.
    pub link_distance: f32,
}

impl Default for Forces {
    fn default() -> Self {
        Self {
            center: 0.1,
            repel: 1.0,
            link: 1.0,
            link_distance: 30.0,
        }
    }
}

/// Starting position of node `index`: a sunflower spiral, so nodes start spread out
/// without randomness.
pub fn initial_position(index: usize) -> Vec2 {
    // The golden angle spaces successive points evenly around the spiral.
    let golden_angle = std::f32::consts::PI * (3.0 - 5.0_f32.sqrt());
    let index = index as f32;
    let radius = 10.0 * (0.5 + index).sqrt();
    let angle = index * golden_angle;
    vec2(radius * angle.cos(), radius * angle.sin())
}

/// One quadtree cell.
#[derive(Debug, Clone, Copy)]
struct Cell {
    /// Center of mass of the points inside.
    mass_center: Vec2,
    /// Number of points inside.
    mass: f32,
    /// Side length.
    size: f32,
    /// Child cells, `NONE` where a quadrant is empty; all `NONE` for a leaf.
    children: [u32; 4],
    /// Range of `QuadTree::order` holding a leaf's points.
    start: u32,
    end: u32,
}

/// Marks a missing child.
const NONE: u32 = u32::MAX;

/// A Barnes-Hut quadtree over node positions, rebuilt every step.
#[derive(Debug, Default)]
struct QuadTree {
    cells: Vec<Cell>,
    /// Point indices, grouped so each leaf's points are contiguous.
    order: Vec<u32>,
}

impl QuadTree {
    fn build(&mut self, positions: &[Vec2]) {
        self.cells.clear();
        self.order.clear();
        self.order.extend(0..positions.len() as u32);
        if positions.is_empty() {
            return;
        }
        let (min, max) = positions.iter().fold(
            (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY)),
            |(min, max), &point| (min.min(point), max.max(point)),
        );
        let size = (max - min).max_elem().max(1.0);
        let center = (min + max) * 0.5;
        self.build_cell(positions, 0, positions.len(), center, size, 0);
    }

    /// Build the cell holding `order[start..end]`; returns its index.
    fn build_cell(
        &mut self,
        positions: &[Vec2],
        start: usize,
        end: usize,
        center: Vec2,
        size: f32,
        depth: u32,
    ) -> u32 {
        let id = self.cells.len() as u32;
        self.cells.push(Cell {
            mass_center: Vec2::ZERO,
            mass: (end - start) as f32,
            size,
            children: [NONE; 4],
            start: start as u32,
            end: end as u32,
        });
        if end - start <= LEAF_SIZE || depth >= MAX_DEPTH {
            let sum = self.order[start..end]
                .iter()
                .fold(Vec2::ZERO, |sum, &point| sum + positions[point as usize]);
            self.cells[id as usize].mass_center = sum / (end - start) as f32;
            return id;
        }
        // Sort the points into quadrants: first left/right, then each half top/bottom.
        let order = &mut self.order[start..end];
        let split_x = partition(order, |point| positions[point as usize].x < center.x);
        let (left, right) = order.split_at_mut(split_x);
        let split_left = partition(left, |point| positions[point as usize].y < center.y);
        let split_right = partition(right, |point| positions[point as usize].y < center.y);
        let bounds = [
            (start, start + split_left, vec2(-1.0, -1.0)),
            (start + split_left, start + split_x, vec2(-1.0, 1.0)),
            (
                start + split_x,
                start + split_x + split_right,
                vec2(1.0, -1.0),
            ),
            (start + split_x + split_right, end, vec2(1.0, 1.0)),
        ];
        let quarter = size * 0.25;
        let mut weighted = Vec2::ZERO;
        for (slot, (child_start, child_end, direction)) in bounds.into_iter().enumerate() {
            if child_start == child_end {
                continue;
            }
            let child = self.build_cell(
                positions,
                child_start,
                child_end,
                center + direction * quarter,
                size * 0.5,
                depth + 1,
            );
            let cell = self.cells[child as usize];
            weighted += cell.mass_center * cell.mass;
            self.cells[id as usize].children[slot] = child;
        }
        self.cells[id as usize].mass_center = weighted / (end - start) as f32;
        id
    }

    /// Sum of `(other - self) / distance²` over all other points, approximated for far
    /// cells. Multiplied by a negative strength, this pushes the point away.
    fn field(&self, positions: &[Vec2], index: usize) -> Vec2 {
        let point = positions[index];
        let mut total = Vec2::ZERO;
        let mut stack = Vec::with_capacity(64);
        if !self.cells.is_empty() {
            stack.push(0_u32);
        }
        let theta_squared = THETA * THETA;
        while let Some(id) = stack.pop() {
            let cell = &self.cells[id as usize];
            if cell.children == [NONE; 4] {
                for &other in &self.order[cell.start as usize..cell.end as usize] {
                    if other as usize != index {
                        total += pull(positions[other as usize] - point, index, other as usize);
                    }
                }
                continue;
            }
            let offset = cell.mass_center - point;
            let distance_squared = offset.length_sq();
            if distance_squared > 0.0 && cell.size * cell.size < theta_squared * distance_squared {
                total += offset * (cell.mass / distance_squared.max(MIN_DISTANCE_SQUARED));
            } else {
                stack.extend(cell.children.iter().copied().filter(|&child| child != NONE));
            }
        }
        total
    }
}

/// `offset / distance²`, with a tiny deterministic nudge for points on top of each other.
fn pull(offset: Vec2, index: usize, other: usize) -> Vec2 {
    let offset = if offset == Vec2::ZERO {
        // Opposite nudges for the two points of a pair, so they separate.
        let sign = if index < other { 1.0 } else { -1.0 };
        vec2(sign * 1e-3, sign * 0.7e-3)
    } else {
        offset
    };
    offset / offset.length_sq().max(MIN_DISTANCE_SQUARED)
}

/// Move the items for which `left` holds to the front; returns how many there are.
fn partition(items: &mut [u32], left: impl Fn(u32) -> bool) -> usize {
    let mut boundary = 0;
    for index in 0..items.len() {
        if left(items[index]) {
            items.swap(boundary, index);
            boundary += 1;
        }
    }
    boundary
}

/// The layout state of one graph.
#[derive(Debug)]
pub struct Simulation {
    positions: Vec<Vec2>,
    velocities: Vec<Vec2>,
    edges: Vec<(u32, u32)>,
    /// Per edge: how much of the spring's pull moves the target (the rest moves the
    /// source); the less connected end moves more.
    bias: Vec<f32>,
    /// Per edge: spring strength before the link setting (1 / smaller degree).
    strength: Vec<f32>,
    forces: Forces,
    alpha: f32,
    /// A dragged node and where it is held.
    held: Option<(usize, Vec2)>,
    tree: QuadTree,
}

impl Simulation {
    /// Start a layout.
    ///
    /// # Arguments
    ///
    /// * `positions` - Starting positions, one per node
    /// * `edges` - Links as `(source, target)` node indices (out-of-range ones are ignored)
    /// * `forces` - Force strengths
    /// * `alpha` - Starting energy: 1 for a new layout, less to settle an existing one
    pub fn new(positions: Vec<Vec2>, edges: &[(u32, u32)], forces: Forces, alpha: f32) -> Self {
        let count = positions.len();
        let edges: Vec<(u32, u32)> = edges
            .iter()
            .copied()
            .filter(|&(source, target)| {
                source != target && (source as usize) < count && (target as usize) < count
            })
            .collect();
        let mut degree = vec![0_u32; count];
        for &(source, target) in &edges {
            degree[source as usize] += 1;
            degree[target as usize] += 1;
        }
        let (bias, strength) = edges
            .iter()
            .map(|&(source, target)| {
                let (source, target) = (degree[source as usize], degree[target as usize]);
                let bias = source as f32 / (source + target) as f32;
                (bias, 1.0 / source.min(target) as f32)
            })
            .unzip();
        Self {
            velocities: vec![Vec2::ZERO; count],
            positions,
            edges,
            bias,
            strength,
            forces,
            alpha,
            held: None,
            tree: QuadTree::default(),
        }
    }

    /// Current node positions.
    pub fn positions(&self) -> &[Vec2] {
        &self.positions
    }

    /// True once the layout has cooled and nothing is dragged.
    pub fn settled(&self) -> bool {
        self.alpha < ALPHA_MIN && self.held.is_none()
    }

    /// Change the force strengths and warm the layout up so it adjusts.
    pub fn set_forces(&mut self, forces: Forces) {
        self.forces = forces;
        self.alpha = self.alpha.max(ALPHA_DRAGGING);
    }

    /// Hold node `index` at `position` (while dragged), or let it go with `None`.
    pub fn hold(&mut self, index: usize, position: Option<Vec2>) {
        self.held = position
            .filter(|_| index < self.positions.len())
            .map(|position| (index, position));
        if self.held.is_some() {
            self.alpha = self.alpha.max(ALPHA_DRAGGING);
        }
    }

    /// Advance the layout one step.
    pub fn step(&mut self) {
        let target = if self.held.is_some() {
            ALPHA_DRAGGING
        } else {
            0.0
        };
        self.alpha += (target - self.alpha) * ALPHA_DECAY;
        let alpha = self.alpha;
        // Springs: few per node, so a plain loop over the edges.
        let link = self.forces.link * alpha;
        for (edge, &(source, target)) in self.edges.iter().enumerate() {
            let (source, target) = (source as usize, target as usize);
            let offset = self.positions[target] + self.velocities[target]
                - self.positions[source]
                - self.velocities[source];
            let length = offset.length().max(1e-6);
            let pull = offset
                * ((length - self.forces.link_distance) / length * link * self.strength[edge]);
            self.velocities[target] -= pull * self.bias[edge];
            self.velocities[source] += pull * (1.0 - self.bias[edge]);
        }
        // Repulsion and centering: each node reads the shared tree, so nodes run in
        // parallel.
        self.tree.build(&self.positions);
        let repel = -REPEL_SCALE * self.forces.repel * alpha;
        let center = self.forces.center * alpha;
        let (positions, tree) = (&self.positions, &self.tree);
        self.velocities
            .par_iter_mut()
            .enumerate()
            .for_each(|(index, velocity)| {
                *velocity += tree.field(positions, index) * repel - positions[index] * center;
                *velocity *= 1.0 - VELOCITY_DECAY;
            });
        self.positions
            .par_iter_mut()
            .zip(self.velocities.par_iter())
            .for_each(|(position, velocity)| *position += *velocity);
        if let Some((index, position)) = self.held {
            self.positions[index] = position;
            self.velocities[index] = Vec2::ZERO;
        }
    }
}

/// Messages to the layout thread.
#[derive(Debug)]
enum Command {
    /// Lay out a new graph.
    Graph {
        id: u64,
        positions: Vec<Vec2>,
        edges: Vec<(u32, u32)>,
        alpha: f32,
    },
    Forces(Forces),
    Hold(usize, Option<Vec2>),
}

/// The latest published positions.
#[derive(Debug, Default)]
pub struct Frame {
    /// The graph these positions belong to.
    pub graph: u64,
    /// One position per node.
    pub positions: Vec<Vec2>,
}

/// Runs a [`Simulation`] on its own thread and publishes each step.
#[derive(Debug)]
pub struct LayoutWorker {
    commands: Sender<Command>,
    frame: Arc<RwLock<Frame>>,
    /// Bumps with every published frame.
    published: Arc<AtomicU64>,
    /// The last graph sent to the thread.
    requested: AtomicU64,
    /// The last graph whose layout came to rest.
    rested: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
}

impl LayoutWorker {
    /// Start the layout thread.
    ///
    /// # Arguments
    ///
    /// * `ctx` - Repainted after every step
    /// * `forces` - Initial force strengths
    /// * `interval` - Shortest time between steps (caps the step rate to the frame rate)
    pub fn start(ctx: &Context, forces: Forces, interval: Duration) -> Self {
        let (commands, receiver) = channel();
        let frame = Arc::new(RwLock::new(Frame::default()));
        let published = Arc::new(AtomicU64::new(0));
        let rested = Arc::new(AtomicU64::new(0));
        let shared = Shared {
            ctx: ctx.clone(),
            frame: Arc::clone(&frame),
            published: Arc::clone(&published),
            rested: Arc::clone(&rested),
        };
        let thread = std::thread::Builder::new()
            .name("brainforge-graph-layout".to_owned())
            .spawn(move || shared.run(&receiver, forces, interval))
            .inspect_err(|error| tracing::warn!(%error, "cannot start the graph layout"))
            .ok();
        Self {
            commands,
            frame,
            published,
            requested: AtomicU64::new(0),
            rested,
            thread,
        }
    }

    /// Lay out a new graph.
    ///
    /// # Arguments
    ///
    /// * `id` - Identifies the graph in published frames (non-zero, increasing)
    /// * `positions` - Starting positions
    /// * `edges` - Links as node index pairs
    /// * `alpha` - Starting energy (1 for a fresh layout)
    pub fn set_graph(&self, id: u64, positions: Vec<Vec2>, edges: Vec<(u32, u32)>, alpha: f32) {
        self.requested.store(id, Ordering::Relaxed);
        self.send(Command::Graph {
            id,
            positions,
            edges,
            alpha,
        });
    }

    /// Change the force strengths.
    pub fn set_forces(&self, forces: Forces) {
        self.send(Command::Forces(forces));
    }

    /// Hold a node at a position while it is dragged; `None` lets it go.
    pub fn hold(&self, node: usize, position: Option<Vec2>) {
        self.send(Command::Hold(node, position));
    }

    /// Number of frames published so far.
    pub fn published(&self) -> u64 {
        self.published.load(Ordering::Acquire)
    }

    /// True once the layout of the last graph sent has come to rest.
    pub fn rested(&self) -> bool {
        self.rested.load(Ordering::Acquire) == self.requested.load(Ordering::Relaxed)
    }

    /// Copy the latest positions of graph `graph` into `positions`.
    ///
    /// # Returns
    ///
    /// False if the latest frame belongs to another graph (nothing is copied)
    pub fn read(&self, graph: u64, positions: &mut Vec<Vec2>) -> bool {
        let Ok(frame) = self.frame.read() else {
            return false;
        };
        if frame.graph != graph {
            return false;
        }
        positions.clone_from(&frame.positions);
        true
    }

    fn send(&self, command: Command) {
        // The thread only stops when this worker is dropped.
        let _ = self.commands.send(command);
    }
}

impl Drop for LayoutWorker {
    fn drop(&mut self) {
        // Disconnect the channel (the thread then stops) and wait for the thread.
        drop(std::mem::replace(&mut self.commands, channel().0));
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::warn!("the graph layout thread panicked");
        }
    }
}

/// What the layout thread shares with the UI.
struct Shared {
    ctx: Context,
    frame: Arc<RwLock<Frame>>,
    published: Arc<AtomicU64>,
    rested: Arc<AtomicU64>,
}

impl Shared {
    fn run(self, receiver: &Receiver<Command>, mut forces: Forces, interval: Duration) {
        let mut graph = 0;
        let mut simulation: Option<Simulation> = None;
        loop {
            let idle = simulation.as_ref().is_none_or(Simulation::settled);
            if idle {
                // `Release` makes the last frame visible to whoever sees this.
                self.rested.store(graph, Ordering::Release);
            }
            let command = if idle {
                // Nothing moves: sleep until told otherwise.
                match receiver.recv() {
                    Ok(command) => Some(command),
                    Err(_) => return,
                }
            } else {
                match receiver.try_recv() {
                    Ok(command) => Some(command),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => return,
                }
            };
            if let Some(command) = command {
                apply(command, &mut simulation, &mut graph, &mut forces);
                continue;
            }
            let Some(running) = simulation.as_mut() else {
                continue;
            };
            let started = Instant::now();
            running.step();
            self.publish(graph, running.positions());
            // Wait out the rest of the interval, still reacting to commands.
            let remaining = interval.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                continue;
            }
            match receiver.recv_timeout(remaining) {
                Ok(command) => apply(command, &mut simulation, &mut graph, &mut forces),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn publish(&self, graph: u64, positions: &[Vec2]) {
        if let Ok(mut frame) = self.frame.write() {
            frame.graph = graph;
            frame.positions.clear();
            frame.positions.extend_from_slice(positions);
        }
        self.published.fetch_add(1, Ordering::Release);
        self.ctx.request_repaint();
    }
}

fn apply(
    command: Command,
    simulation: &mut Option<Simulation>,
    graph: &mut u64,
    forces: &mut Forces,
) {
    match command {
        Command::Graph {
            id,
            positions,
            edges,
            alpha,
        } => {
            *graph = id;
            *simulation = Some(Simulation::new(positions, &edges, *forces, alpha));
        }
        Command::Forces(new) => {
            *forces = new;
            if let Some(simulation) = simulation {
                simulation.set_forces(new);
            }
        }
        Command::Hold(node, position) => {
            if let Some(simulation) = simulation {
                simulation.hold(node, position);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(simulation: &mut Simulation) {
        for _ in 0..400 {
            simulation.step();
        }
    }

    #[test]
    fn linked_nodes_settle_near_the_link_distance_and_apart_from_others() {
        // Arrange: a linked pair plus an unlinked node.
        let positions = (0..3).map(initial_position).collect();
        let mut simulation = Simulation::new(positions, &[(0, 1)], Forces::default(), 1.0);

        // Act
        run(&mut simulation);

        // Assert
        let points = simulation.positions();
        let linked = (points[0] - points[1]).length();
        assert!(simulation.settled());
        assert!((10.0..60.0).contains(&linked), "linked distance {linked}");
        assert!((points[2] - points[0]).length() > linked * 0.5);
    }

    #[test]
    fn barnes_hut_field_matches_the_exact_sum_closely() {
        // Arrange
        let positions: Vec<Vec2> = (0..500).map(initial_position).collect();
        let mut tree = QuadTree::default();
        tree.build(&positions);

        // Act
        let approximate = tree.field(&positions, 7);
        let exact = (0..positions.len())
            .filter(|&other| other != 7)
            .fold(Vec2::ZERO, |sum, other| {
                sum + pull(positions[other] - positions[7], 7, other)
            });

        // Assert
        let error = (approximate - exact).length() / exact.length();
        assert!(error < 0.1, "relative error {error}");
    }

    #[test]
    fn coincident_points_are_pushed_apart() {
        // Arrange
        let positions = vec![Vec2::ZERO; 20];
        let mut simulation = Simulation::new(positions, &[], Forces::default(), 1.0);

        // Act
        run(&mut simulation);

        // Assert
        let points = simulation.positions();
        assert!(points.iter().all(|point| point.is_finite()));
        assert!((points[0] - points[1]).length() > 1.0);
    }

    #[test]
    fn a_held_node_stays_put_and_bad_edges_are_ignored() {
        // Arrange
        let positions = (0..4).map(initial_position).collect();
        let edges = [(0, 1), (1, 2), (2, 2), (3, 99)];
        let mut simulation = Simulation::new(positions, &edges, Forces::default(), 1.0);
        simulation.hold(1, Some(vec2(100.0, 50.0)));

        // Act
        run(&mut simulation);

        // Assert
        assert_eq!(simulation.positions()[1], vec2(100.0, 50.0));
        assert!(!simulation.settled());
        simulation.hold(1, None);
        run(&mut simulation);
        assert!(simulation.settled());
    }

    #[test]
    fn the_worker_publishes_frames_for_the_current_graph() {
        // Arrange
        let ctx = Context::default();
        let worker = LayoutWorker::start(&ctx, Forces::default(), Duration::ZERO);
        let positions: Vec<Vec2> = (0..10).map(initial_position).collect();

        // Act
        worker.set_graph(7, positions, vec![(0, 1), (1, 2)], 1.0);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !worker.rested() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut read = Vec::new();

        // Assert
        assert!(worker.rested());
        assert!(worker.published() > 0);
        assert!(worker.read(7, &mut read));
        assert_eq!(read.len(), 10);
        assert!(!worker.read(8, &mut read));
    }
}
