//! Markdown note editor: a rope-backed buffer with multiple cursors, undo/redo,
//! find/replace, Markdown commands, autocomplete and live preview.

pub mod buffer;
pub mod commands;
pub mod preview;
pub mod view;

pub use preview::HitTarget;
pub use view::{
    CompletionKind, CompletionSource, EditorCommand, EditorEnv, EditorMode, EditorState,
    EmbedResolver, show,
};
