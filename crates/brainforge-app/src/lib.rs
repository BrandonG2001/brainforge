//! BrainForge application: the window, vault picker, workspace, editor and viewers.
//!
//! The `brainforge` binary in `main.rs` only sets up logging and starts the window;
//! everything else lives in this library so benchmarks and tests can use it.

pub mod app;
pub mod attachments;
pub mod commands;
pub mod config;
pub mod diagrams;
pub mod editor;
pub mod fuzzy;
pub mod graph;
pub mod icons;
pub mod logging;
pub mod media;
pub mod palette;
pub mod picker;
pub mod reading;
pub mod search;
pub mod theme;
pub mod workspace;
