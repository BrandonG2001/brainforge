//! Small vector icons drawn with egui's painter (no icon font or emoji needed).

use egui::{Color32, Painter, Pos2, Rect, Response, Sense, Stroke, Ui, Vec2, WidgetInfo, pos2};

/// Icons used by the ribbon and toolbars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    /// Show or hide the left sidebar (file explorer).
    LeftSidebar,
    /// Show or hide the right sidebar (backlinks, outline).
    RightSidebar,
    /// Create a new note.
    NewNote,
    /// Open another vault.
    SwitchVault,
    /// Settings menu.
    Settings,
    /// Command palette (a prompt chevron).
    CommandPalette,
    /// Quick switcher (a magnifying glass).
    QuickSwitcher,
}

/// Draw a square icon button with a tooltip.
///
/// # Arguments
///
/// * `ui` - Where to place the button
/// * `icon` - Which icon to draw
/// * `label` - Tooltip and accessibility label
/// * `selected` - Draw the button as toggled on
///
/// # Returns
///
/// The button's response; check `.clicked()`.
pub fn icon_button(ui: &mut Ui, icon: Icon, label: &str, selected: bool) -> Response {
    let size = Vec2::splat(ui.spacing().interact_size.y * 1.4);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    // Gives screen readers and `egui_kittest` queries a label for the button.
    response.widget_info(|| WidgetInfo::selected(egui::Role::Button, true, selected, label));
    let visuals = ui.style().interact_selectable(&response, selected);
    if selected || response.hovered() {
        ui.painter()
            .rect_filled(rect, visuals.corner_radius, visuals.weak_bg_fill);
    }
    paint(
        icon,
        ui.painter(),
        rect.shrink(size.x * 0.22),
        visuals.fg_stroke.color,
    );
    response.on_hover_text(label)
}

/// Paint `icon` inside `rect`.
///
/// # Arguments
///
/// * `icon` - Which icon
/// * `painter` - Target painter
/// * `rect` - Square area for the icon
/// * `color` - Stroke color
pub fn paint(icon: Icon, painter: &Painter, rect: Rect, color: Color32) {
    let stroke = Stroke::new((rect.width() / 10.0).max(1.2), color);
    // Points are given in a 0..1 unit square and scaled into `rect`.
    let at = |x: f32, y: f32| {
        pos2(
            rect.left() + x * rect.width(),
            rect.top() + y * rect.height(),
        )
    };
    let line = |from: Pos2, to: Pos2| painter.line_segment([from, to], stroke);
    let outline = |min: Pos2, max: Pos2| {
        painter.rect_stroke(
            Rect::from_min_max(min, max),
            1.5,
            stroke,
            egui::StrokeKind::Middle,
        );
    };
    match icon {
        Icon::LeftSidebar | Icon::RightSidebar => {
            outline(at(0.0, 0.1), at(1.0, 0.9));
            let x = if icon == Icon::LeftSidebar {
                0.35
            } else {
                0.65
            };
            line(at(x, 0.1), at(x, 0.9));
        }
        Icon::NewNote => {
            outline(at(0.15, 0.0), at(0.85, 1.0));
            line(at(0.5, 0.3), at(0.5, 0.7));
            line(at(0.3, 0.5), at(0.7, 0.5));
        }
        Icon::SwitchVault => {
            outline(at(0.0, 0.25), at(1.0, 1.0));
            line(at(0.0, 0.25), at(0.15, 0.05));
            line(at(0.15, 0.05), at(0.45, 0.05));
            line(at(0.45, 0.05), at(0.55, 0.25));
        }
        Icon::CommandPalette => {
            outline(at(0.0, 0.1), at(1.0, 0.9));
            line(at(0.2, 0.3), at(0.4, 0.5));
            line(at(0.4, 0.5), at(0.2, 0.7));
            line(at(0.5, 0.7), at(0.8, 0.7));
        }
        Icon::QuickSwitcher => {
            painter.circle_stroke(at(0.42, 0.42), rect.width() * 0.3, stroke);
            line(at(0.64, 0.64), at(0.95, 0.95));
        }
        Icon::Settings => {
            painter.circle_stroke(rect.center(), rect.width() * 0.22, stroke);
            for step in 0..8_u8 {
                // Eight teeth around the gear; `f32::from` converts the loop counter.
                let angle = f32::from(step) * std::f32::consts::FRAC_PI_4;
                let direction = Vec2::angled(angle);
                line(
                    rect.center() + direction * rect.width() * 0.32,
                    rect.center() + direction * rect.width() * 0.5,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    use super::*;

    #[test]
    fn icon_buttons_are_labelled_and_clickable() {
        let mut clicked = false;
        let mut harness = Harness::new_ui(|ui| {
            for icon in [
                Icon::LeftSidebar,
                Icon::RightSidebar,
                Icon::NewNote,
                Icon::SwitchVault,
                Icon::CommandPalette,
                Icon::QuickSwitcher,
            ] {
                icon_button(ui, icon, &format!("{icon:?}"), false);
            }
            if icon_button(ui, Icon::Settings, "Settings", true).clicked() {
                clicked = true;
            }
        });

        harness.get_by_label("Settings").click();
        harness.run();
        drop(harness);

        assert!(clicked);
    }
}
