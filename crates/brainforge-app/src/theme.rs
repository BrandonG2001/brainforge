//! Color themes: dark (default), light, dark blue and gray.

use brainforge_markdown::CodeTheme;
use egui::{Color32, Context, Stroke, Theme, Visuals};
use serde::{Deserialize, Serialize};

/// A color theme the user can pick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeChoice {
    /// egui's dark palette.
    #[default]
    Dark,
    /// egui's light palette.
    Light,
    /// Dark navy backgrounds with blue accents.
    DarkBlue,
    /// Neutral mid-gray backgrounds.
    Gray,
}

impl ThemeChoice {
    /// Every theme, in menu order.
    pub const ALL: [Self; 4] = [Self::Dark, Self::Light, Self::DarkBlue, Self::Gray];

    /// Name shown in menus.
    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::DarkBlue => "Dark blue",
            Self::Gray => "Gray",
        }
    }

    /// True for themes with light text on dark backgrounds.
    pub fn is_dark(self) -> bool {
        !matches!(self, Self::Light)
    }

    /// Matching syntax-highlighting and diagram colors.
    pub fn code_theme(self) -> CodeTheme {
        if self.is_dark() {
            CodeTheme::Dark
        } else {
            CodeTheme::Light
        }
    }

    /// The egui visuals for this theme.
    pub fn visuals(self) -> Visuals {
        match self {
            Self::Dark => Visuals::dark(),
            Self::Light => Visuals::light(),
            Self::DarkBlue => tinted_dark(Palette {
                panel: Color32::from_rgb(0x16, 0x1e, 0x2e),
                window: Color32::from_rgb(0x1b, 0x25, 0x38),
                extreme: Color32::from_rgb(0x0e, 0x14, 0x20),
                faint: Color32::from_rgb(0x1f, 0x2a, 0x40),
                widget: Color32::from_rgb(0x26, 0x33, 0x4d),
                hovered: Color32::from_rgb(0x30, 0x41, 0x63),
                accent: Color32::from_rgb(0x3b, 0x82, 0xf6),
            }),
            Self::Gray => tinted_dark(Palette {
                panel: Color32::from_rgb(0x3a, 0x3a, 0x3c),
                window: Color32::from_rgb(0x40, 0x40, 0x42),
                extreme: Color32::from_rgb(0x2c, 0x2c, 0x2e),
                faint: Color32::from_rgb(0x44, 0x44, 0x46),
                widget: Color32::from_rgb(0x4c, 0x4c, 0x4f),
                hovered: Color32::from_rgb(0x5a, 0x5a, 0x5e),
                accent: Color32::from_rgb(0x8e, 0x8e, 0x93),
            }),
        }
    }

    /// Apply this theme to every egui widget.
    ///
    /// # Arguments
    ///
    /// * `ctx` - The egui context
    pub fn apply(self, ctx: &Context) {
        // egui keeps one style per light/dark mode; the custom dark themes replace the
        // dark one.
        let mode = if self.is_dark() {
            Theme::Dark
        } else {
            Theme::Light
        };
        ctx.set_visuals_of(mode, self.visuals());
        ctx.set_theme(mode);
    }
}

/// Background and accent colors for a dark theme variant.
struct Palette {
    panel: Color32,
    window: Color32,
    extreme: Color32,
    faint: Color32,
    widget: Color32,
    hovered: Color32,
    accent: Color32,
}

fn tinted_dark(palette: Palette) -> Visuals {
    let mut visuals = Visuals::dark();
    visuals.panel_fill = palette.panel;
    visuals.window_fill = palette.window;
    visuals.extreme_bg_color = palette.extreme;
    visuals.faint_bg_color = palette.faint;
    visuals.widgets.noninteractive.bg_fill = palette.panel;
    visuals.widgets.noninteractive.weak_bg_fill = palette.panel;
    for widget in [&mut visuals.widgets.inactive, &mut visuals.widgets.open] {
        widget.bg_fill = palette.widget;
        widget.weak_bg_fill = palette.widget;
    }
    visuals.widgets.hovered.bg_fill = palette.hovered;
    visuals.widgets.hovered.weak_bg_fill = palette.hovered;
    visuals.widgets.active.bg_fill = palette.accent;
    visuals.widgets.active.weak_bg_fill = palette.accent;
    visuals.selection.bg_fill = palette.accent.gamma_multiply(0.6);
    visuals.selection.stroke = Stroke::new(1.0, Color32::WHITE);
    visuals.window_stroke = Stroke::new(1.0, palette.hovered);
    visuals
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_theme_has_distinct_panels() {
        let fills: std::collections::HashSet<_> = ThemeChoice::ALL
            .iter()
            .map(|theme| theme.visuals().panel_fill)
            .collect();

        assert_eq!(fills.len(), ThemeChoice::ALL.len());
    }

    #[test]
    fn only_light_is_light() {
        let light: Vec<_> = ThemeChoice::ALL
            .iter()
            .filter(|theme| !theme.visuals().dark_mode)
            .collect();

        assert_eq!(light, [&ThemeChoice::Light]);
        assert_eq!(ThemeChoice::Light.code_theme(), CodeTheme::Light);
    }

    #[test]
    fn apply_switches_egui_mode() {
        let ctx = Context::default();

        ThemeChoice::Light.apply(&ctx);
        assert_eq!(ctx.theme(), Theme::Light);
        ThemeChoice::DarkBlue.apply(&ctx);

        assert_eq!(ctx.theme(), Theme::Dark);
        assert_eq!(
            ctx.global_style().visuals.panel_fill,
            ThemeChoice::DarkBlue.visuals().panel_fill
        );
    }
}
