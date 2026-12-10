//! Rendered Mermaid diagrams, cached by source so each renders once.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use brainforge_markdown::{CodeTheme, render_mermaid};
use egui::Vec2;
use egui::load::Bytes;

/// Entries kept before the cache is cleared (diagrams re-render on demand).
const MAX_ENTRIES: usize = 256;

/// A diagram ready to draw as an SVG image.
#[derive(Debug, Clone)]
pub struct DiagramImage {
    /// Unique `bytes://` URI for egui's image loaders.
    pub uri: String,
    /// The SVG document.
    pub bytes: Bytes,
    /// Natural size in points.
    pub size: Vec2,
}

/// Cache of rendered diagrams; failures are cached too, with their message.
#[derive(Debug, Default)]
pub struct DiagramCache {
    entries: HashMap<u64, Result<DiagramImage, String>>,
}

impl DiagramCache {
    /// The rendered diagram for `code`, rendering it on first use.
    ///
    /// # Arguments
    ///
    /// * `code` - Mermaid source
    /// * `theme` - Dark or light colors
    ///
    /// # Returns
    ///
    /// The image, or the reason it could not be rendered
    pub fn get(&mut self, code: &str, theme: CodeTheme) -> Result<&DiagramImage, &str> {
        let mut hasher = DefaultHasher::new();
        (code, theme == CodeTheme::Dark).hash(&mut hasher);
        let key = hasher.finish();
        if self.entries.len() >= MAX_ENTRIES && !self.entries.contains_key(&key) {
            self.entries.clear();
        }
        self.entries
            .entry(key)
            .or_insert_with(|| {
                render_mermaid(code, theme)
                    .map(|svg| DiagramImage {
                        uri: format!("bytes://diagram-{key:016x}.svg"),
                        size: svg_size(&svg),
                        bytes: Bytes::Shared(Arc::from(svg.into_bytes())),
                    })
                    .map_err(|error| error.to_string())
            })
            .as_ref()
            .map_err(String::as_str)
    }
}

/// Size from the root element's `viewBox` (or `width`/`height`), defaulting to 400x300.
fn svg_size(svg: &str) -> Vec2 {
    let root = svg.find("<svg").map_or("", |start| {
        let rest = &svg[start..];
        &rest[..rest.find('>').unwrap_or(rest.len())]
    });
    let attribute = |name: &str| {
        let start = root.find(&format!(" {name}=\""))? + name.len() + 3;
        let end = start + root[start..].find('"')?;
        Some(&root[start..end])
    };
    let number = |value: &str| value.trim_end_matches("px").parse::<f32>().ok();
    let from_view_box = attribute("viewBox").and_then(|view_box| {
        let values: Vec<f32> = view_box
            .split([' ', ','])
            .filter_map(|value| value.parse().ok())
            .collect();
        (values.len() == 4).then(|| Vec2::new(values[2], values[3]))
    });
    let from_size = attribute("width")
        .and_then(number)
        .zip(attribute("height").and_then(number))
        .map(|(width, height)| Vec2::new(width, height));
    from_view_box
        .or(from_size)
        .filter(|size| size.x > 0.0 && size.y > 0.0)
        .unwrap_or(Vec2::new(400.0, 300.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagrams_render_once_and_failures_are_kept() {
        let mut cache = DiagramCache::default();

        let first = cache
            .get("flowchart LR\n  A --> B", CodeTheme::Dark)
            .map(|image| image.uri.clone())
            .unwrap();
        let second = cache
            .get("flowchart LR\n  A --> B", CodeTheme::Dark)
            .map(|image| image.uri.clone())
            .unwrap();

        assert_eq!(first, second);
        assert!(cache.get("nonsense", CodeTheme::Dark).is_err());
        assert_eq!(cache.entries.len(), 2);
    }

    #[test]
    fn svg_size_prefers_view_box() {
        assert_eq!(
            svg_size("<svg width=\"10\" height=\"5\" viewBox=\"0 0 200 100\">"),
            Vec2::new(200.0, 100.0)
        );
        assert_eq!(
            svg_size("<svg width=\"10px\" height=\"5\">"),
            Vec2::new(10.0, 5.0)
        );
        assert_eq!(svg_size("garbage"), Vec2::new(400.0, 300.0));
    }
}
