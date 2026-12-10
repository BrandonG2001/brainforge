//! Mermaid diagrams (code blocks with language `mermaid`) rendered to SVG in pure Rust.

use std::panic::{AssertUnwindSafe, catch_unwind};

use ariel_rs::theme::Theme;

use crate::highlight::CodeTheme;

/// Why a diagram could not be rendered.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DiagramError {
    /// The source is not a diagram type the renderer knows, or has a syntax error.
    #[error("invalid Mermaid diagram: {0}")]
    Invalid(String),
    /// The renderer crashed on this input; the code block should be shown instead.
    #[error("the Mermaid renderer failed on this diagram")]
    RendererFailed,
}

/// Render Mermaid source to an SVG document.
///
/// Supports every built-in Mermaid diagram type (flowchart, sequence, class, state, ER,
/// Gantt, pie, mindmap, timeline, Git graph and more).
///
/// # Arguments
///
/// * `source` - Diagram source (the code block's text)
/// * `theme` - Dark or light colors, to match the app theme
///
/// # Returns
///
/// The SVG document as text
///
/// # Errors
///
/// Returns [`DiagramError::Invalid`] for unknown diagram types and syntax errors, and
/// [`DiagramError::RendererFailed`] if the renderer panics.
///
/// # Examples
///
/// ```
/// use brainforge_markdown::{CodeTheme, render_mermaid};
///
/// let svg = render_mermaid("flowchart TD\n  A --> B", CodeTheme::Dark).expect("valid diagram");
/// assert!(svg.contains("<svg"));
/// assert!(render_mermaid("not a diagram", CodeTheme::Dark).is_err());
/// ```
pub fn render_mermaid(source: &str, theme: CodeTheme) -> Result<String, DiagramError> {
    let theme = match theme {
        CodeTheme::Dark => Theme::Dark,
        CodeTheme::Light => Theme::Default,
    };
    // `catch_unwind` turns a panic inside the renderer into an `Err`, like wrapping a
    // call in `try/except BaseException`, so one bad diagram cannot crash the app.
    // `AssertUnwindSafe` promises no shared state is left half-updated, which holds
    // because the closure only reads `source`.
    match catch_unwind(AssertUnwindSafe(|| ariel_rs::try_render(source, theme))) {
        Ok(Ok(svg)) => Ok(svg),
        Ok(Err(error)) => Err(DiagramError::Invalid(error.to_string())),
        Err(_) => Err(DiagramError::RendererFailed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_diagram_types_render() {
        let diagrams = [
            "flowchart LR\n  A[Start] --> B{Ok?}\n  B -->|yes| C",
            "sequenceDiagram\n  Alice->>Bob: Hi",
            "classDiagram\n  Note <|-- Daily",
            "pie title Pets\n  \"Dogs\" : 3\n  \"Cats\" : 2",
        ];

        for diagram in diagrams {
            let svg = render_mermaid(diagram, CodeTheme::Light).unwrap();

            assert!(svg.starts_with("<svg"), "{diagram}");
        }
    }

    #[test]
    fn invalid_source_is_an_error() {
        assert!(matches!(
            render_mermaid("", CodeTheme::Dark),
            Err(DiagramError::Invalid(_))
        ));
    }
}
