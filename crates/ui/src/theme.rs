// SPDX-License-Identifier: GPL-3.0-or-later

//! Dark, compact visual theme for the settings window.

use eframe::egui::{self, Color32, Stroke};

/// Primary teal/blue accent.
pub const ACCENT: Color32 = Color32::from_rgb(56, 189, 248);
/// Recording indicator.
pub const RECORDING: Color32 = Color32::from_rgb(52, 211, 153);
/// Transitional state.
pub const WARNING: Color32 = Color32::from_rgb(251, 191, 36);
/// Error state.
pub const ERROR: Color32 = Color32::from_rgb(248, 113, 113);

const PANEL: Color32 = Color32::from_rgb(24, 27, 33);
const WINDOW: Color32 = Color32::from_rgb(30, 34, 41);
const EXTREME: Color32 = Color32::from_rgb(16, 18, 22);
const FAINT: Color32 = Color32::from_rgb(35, 40, 48);
const TEXT: Color32 = Color32::from_rgb(226, 232, 240);
const MUTED: Color32 = Color32::from_rgb(148, 163, 184);
const BORDER: Color32 = Color32::from_rgb(55, 65, 81);

/// Apply the theme to an egui context.
pub fn apply(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();

    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(10.0, 4.0);
    style.spacing.interact_size = egui::vec2(40.0, 24.0);
    style.spacing.window_margin = egui::Margin::same(10);
    style.spacing.menu_margin = egui::Margin::same(6);
    style.spacing.indent = 16.0;
    style.spacing.slider_width = 220.0;
    style.spacing.combo_width = 220.0;
    style.spacing.text_edit_width = 320.0;

    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = PANEL;
    visuals.window_fill = WINDOW;
    visuals.extreme_bg_color = EXTREME;
    visuals.faint_bg_color = FAINT;
    visuals.override_text_color = Some(TEXT);
    visuals.hyperlink_color = ACCENT;
    visuals.selection.bg_fill = Color32::from_rgb(14, 116, 144);
    visuals.selection.stroke = Stroke::new(1.0_f32, Color32::from_rgb(186, 230, 253));

    let interactive = egui::style::WidgetVisuals {
        bg_fill: Color32::from_rgb(38, 44, 53),
        weak_bg_fill: Color32::from_rgb(38, 44, 53),
        bg_stroke: Stroke::new(1.0_f32, BORDER),
        corner_radius: egui::CornerRadius::same(5),
        fg_stroke: Stroke::new(1.0_f32, TEXT),
        expansion: 0.0,
    };
    visuals.widgets.inactive = interactive;
    visuals.widgets.open = egui::style::WidgetVisuals {
        bg_fill: FAINT,
        weak_bg_fill: FAINT,
        ..interactive
    };
    visuals.widgets.hovered = egui::style::WidgetVisuals {
        bg_fill: Color32::from_rgb(45, 55, 66),
        weak_bg_fill: Color32::from_rgb(45, 55, 66),
        bg_stroke: Stroke::new(1.0_f32, ACCENT),
        fg_stroke: Stroke::new(1.0_f32, Color32::WHITE),
        ..interactive
    };
    visuals.widgets.active = egui::style::WidgetVisuals {
        bg_fill: Color32::from_rgb(14, 116, 144),
        weak_bg_fill: Color32::from_rgb(14, 116, 144),
        bg_stroke: Stroke::new(1.0_f32, ACCENT),
        fg_stroke: Stroke::new(1.0_f32, Color32::WHITE),
        ..interactive
    };
    visuals.widgets.noninteractive = egui::style::WidgetVisuals {
        bg_fill: PANEL,
        weak_bg_fill: FAINT,
        bg_stroke: Stroke::new(1.0_f32, BORDER),
        fg_stroke: Stroke::new(1.0_f32, MUTED),
        ..interactive
    };

    style.visuals = visuals;
    ctx.set_style(style);
}
