//! Graph view frame costs at 10,000 nodes: one layout step (on the layout thread) and
//! building the frame's mesh and hit test (on the UI thread). Both must fit in a 16 ms
//! frame for 60 FPS.

// `criterion_group!` expands to undocumented public functions.
#![allow(missing_docs)]

use std::hint::black_box;

use brainforge_app::graph::layout::{Forces, Simulation, initial_position};
use brainforge_app::graph::render::{Camera, Display, Scene, build_mesh, hit, node_radius};
use criterion::{Criterion, criterion_group, criterion_main};
use egui::{Color32, Rect, pos2, vec2};

/// Nodes in the benchmark graph.
const NODES: usize = 10_000;
/// Links per node (a typical vault has a few).
const LINKS_PER_NODE: usize = 3;

/// A deterministic graph: each note links to a few others, mostly nearby ones (like
/// notes in the same folder) and sometimes anywhere.
fn edges() -> Vec<(u32, u32)> {
    let mut state: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = move || {
        // xorshift64: a small, fast pseudo-random generator.
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    (0..NODES)
        .flat_map(|source| (0..LINKS_PER_NODE).map(move |link| (source, link)))
        .map(|(source, _)| {
            let random = next();
            let target = if random % 4 == 0 {
                (random >> 8) as usize % NODES
            } else {
                (source + 1 + (random >> 8) as usize % 50) % NODES
            };
            (source as u32, target as u32)
        })
        .collect()
}

fn bench_graph(criterion: &mut Criterion) {
    let edges = edges();
    let positions = (0..NODES).map(initial_position).collect();
    let mut simulation = Simulation::new(positions, &edges, Forces::default(), 1.0);
    // Let the layout spread out first so the tree and the view look like a real graph.
    for _ in 0..50 {
        simulation.step();
    }
    criterion.bench_function("layout step (10k nodes)", |bench| {
        bench.iter(|| simulation.step());
    });

    let positions = simulation.positions().to_vec();
    let mut degree = vec![0_usize; NODES];
    for &(source, target) in &edges {
        degree[source as usize] += 1;
        degree[target as usize] += 1;
    }
    let radii: Vec<f32> = degree
        .iter()
        .map(|&links| node_radius(links, 1.0))
        .collect();
    let colors = vec![Color32::LIGHT_GRAY; NODES];
    let scene = Scene {
        positions: &positions,
        radii: &radii,
        colors: &colors,
        edges: &edges,
        edge_color: Color32::DARK_GRAY,
        highlight: None,
    };
    let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(1600.0, 1000.0));
    let mut whole = Camera::default();
    whole.fit(rect, &positions);
    let display = Display {
        arrows: true,
        ..Display::default()
    };
    criterion.bench_function("mesh, whole graph in view (10k nodes)", |bench| {
        bench.iter(|| black_box(build_mesh(&scene, &whole, rect, &display)));
    });
    let close = Camera { zoom: 2.0, ..whole };
    criterion.bench_function("mesh, zoomed in (10k nodes, culled)", |bench| {
        bench.iter(|| black_box(build_mesh(&scene, &close, rect, &display)));
    });
    criterion.bench_function("hover hit test (10k nodes)", |bench| {
        bench.iter(|| black_box(hit(&positions, &radii, &whole, rect, rect.center())));
    });
}

criterion_group! {
    name = benches;
    config = Criterion::default().sample_size(30);
    targets = bench_graph
}
criterion_main!(benches);
