//! The BrainForge main window.

use anyhow::{Context as _, Result};
use eframe::{App, CreationContext, Frame};
use egui::{CentralPanel, Context, IconData, Theme, Ui};

/// Display name shown in the title bar and used for platform directories.
pub const APP_NAME: &str = "BrainForge";

/// Smallest and largest UI zoom factor reachable with Ctrl+scroll.
const ZOOM_RANGE: std::ops::RangeInclusive<f32> = 0.5..=3.0;

/// 512x512 application icon. `include_bytes!` embeds the file in the executable at
/// compile time, so no asset files need to ship next to it.
const ICON_PNG: &[u8] = include_bytes!("../../../assets/icon.png");

/// Decode the embedded application icon for the window title bar and taskbar.
///
/// # Returns
///
/// RGBA icon data for [`egui::ViewportBuilder::with_icon`]
///
/// # Errors
///
/// Returns an error if the embedded PNG cannot be decoded.
pub fn window_icon() -> Result<IconData> {
    eframe::icon_data::from_png_bytes(ICON_PNG).context("embedded icon is not a valid PNG")
}

/// Application state. Empty until the vault and editor arrive in later phases.
#[derive(Debug, Default)]
pub struct BrainForgeApp;

impl BrainForgeApp {
    /// Create the app and apply startup settings (dark theme by default).
    ///
    /// # Arguments
    ///
    /// * `creation_context` - eframe startup context holding the egui context
    pub fn new(creation_context: &CreationContext<'_>) -> Self {
        creation_context.egui_ctx.set_theme(Theme::Dark);
        Self
    }
}

impl App for BrainForgeApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut Frame) {
        apply_ctrl_scroll_zoom(ui.ctx());
        CentralPanel::default().show(ui, |ui| {
            ui.centered_and_justified(|ui| ui.heading(APP_NAME));
        });
    }
}

/// Scale the whole UI by this frame's Ctrl+scroll (or pinch) zoom, within [`ZOOM_RANGE`].
/// Ctrl+= and Ctrl+- are handled by egui itself.
fn apply_ctrl_scroll_zoom(ctx: &Context) {
    // `ctx.input` takes a closure because egui guards its input state with a lock.
    let zoom_delta = ctx.input(|input| input.zoom_delta());
    if zoom_delta != 1.0 {
        let zoom = (ctx.zoom_factor() * zoom_delta).clamp(*ZOOM_RANGE.start(), *ZOOM_RANGE.end());
        ctx.set_zoom_factor(zoom);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, MouseWheelSource, MouseWheelUnit, TouchPhase, Vec2};
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    fn harness() -> Harness<'static, BrainForgeApp> {
        Harness::new_eframe(|creation_context| BrainForgeApp::new(creation_context))
    }

    fn ctrl_scroll(harness: &mut Harness<'_, BrainForgeApp>, lines: f32) {
        harness.event(Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta: Vec2::new(0.0, lines),
            phase: TouchPhase::Move,
            source: MouseWheelSource::Unknown,
            modifiers: Modifiers::CTRL,
        });
        harness.run();
    }

    #[test]
    fn window_icon_decodes_to_512_square() {
        let icon = window_icon().unwrap();

        assert_eq!((icon.width, icon.height), (512, 512));
    }

    #[test]
    fn app_starts_dark_and_shows_its_name() {
        let mut harness = harness();

        harness.run();

        assert_eq!(harness.ctx.theme(), Theme::Dark);
        harness.get_by_label(APP_NAME);
    }

    #[test]
    fn ctrl_scroll_up_zooms_in_and_down_zooms_out() {
        let mut harness = harness();
        harness.run();

        ctrl_scroll(&mut harness, 1.0);
        let zoomed_in = harness.ctx.zoom_factor();
        ctrl_scroll(&mut harness, -2.0);
        let zoomed_out = harness.ctx.zoom_factor();

        assert!(zoomed_in > 1.0);
        assert!(zoomed_out < zoomed_in);
    }

    #[test]
    fn zoom_is_clamped_to_range() {
        let mut harness = harness();
        harness.run();

        harness.event(Event::Zoom(100.0));
        harness.run();

        assert_eq!(harness.ctx.zoom_factor(), *ZOOM_RANGE.end());
    }
}
