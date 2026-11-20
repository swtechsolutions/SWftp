//! Modern look: Inter-like default font + Phosphor icons, rounded widgets, accent colour.

use egui::{Color32, CornerRadius, FontFamily, FontId, Margin, Stroke, TextStyle, Visuals};

pub const ACCENT: Color32 = Color32::from_rgb(79, 140, 255);
pub const OK: Color32 = Color32::from_rgb(64, 192, 120);
pub const WARN: Color32 = Color32::from_rgb(235, 170, 60);
pub const ERR: Color32 = Color32::from_rgb(235, 87, 87);

pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    ctx.set_fonts(fonts);
}

pub fn apply(ctx: &egui::Context, dark: bool, scale: f32) {
    let mut v = if dark { Visuals::dark() } else { Visuals::light() };
    let r = CornerRadius::same(6);
    if dark {
        v.panel_fill = Color32::from_rgb(24, 25, 30);
        v.window_fill = Color32::from_rgb(32, 34, 40);
        v.extreme_bg_color = Color32::from_rgb(18, 19, 23);
        v.faint_bg_color = Color32::from_rgb(30, 32, 38);
        v.widgets.noninteractive.bg_fill = Color32::from_rgb(32, 34, 40);
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(44, 47, 56));
        v.widgets.inactive.bg_fill = Color32::from_rgb(42, 45, 54);
        v.widgets.inactive.weak_bg_fill = Color32::from_rgb(38, 40, 48);
        v.widgets.hovered.bg_fill = Color32::from_rgb(52, 56, 68);
        v.widgets.hovered.weak_bg_fill = Color32::from_rgb(50, 54, 66);
        v.widgets.active.bg_fill = Color32::from_rgb(60, 66, 82);
        v.selection.bg_fill = Color32::from_rgba_unmultiplied(79, 140, 255, 90);
        v.selection.stroke = Stroke::new(1.0, Color32::from_rgb(170, 200, 255));
    } else {
        v.panel_fill = Color32::from_rgb(246, 247, 250);
        v.window_fill = Color32::from_rgb(255, 255, 255);
        v.extreme_bg_color = Color32::from_rgb(255, 255, 255);
        v.faint_bg_color = Color32::from_rgb(240, 242, 247);
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(222, 225, 232));
        v.widgets.inactive.weak_bg_fill = Color32::from_rgb(234, 236, 242);
        v.widgets.inactive.bg_fill = Color32::from_rgb(230, 232, 238);
        v.widgets.hovered.weak_bg_fill = Color32::from_rgb(222, 228, 240);
        v.selection.bg_fill = Color32::from_rgba_unmultiplied(79, 140, 255, 70);
        v.selection.stroke = Stroke::new(1.0, Color32::from_rgb(30, 80, 190));
    }
    v.hyperlink_color = ACCENT;
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);
    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.corner_radius = r;
    }
    v.widgets.inactive.bg_stroke = Stroke::NONE;
    v.striped = true;
    ctx.set_visuals(v);

    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        style.spacing.window_margin = Margin::same(14);
        style.spacing.menu_margin = Margin::same(6);
        style.spacing.interact_size.y = 26.0;
        style.text_styles = [
            (TextStyle::Small, FontId::new(11.5, FontFamily::Proportional)),
            (TextStyle::Body, FontId::new(13.5, FontFamily::Proportional)),
            (TextStyle::Button, FontId::new(13.5, FontFamily::Proportional)),
            (TextStyle::Heading, FontId::new(19.0, FontFamily::Proportional)),
            (TextStyle::Monospace, FontId::new(12.5, FontFamily::Monospace)),
        ]
        .into();
    });
    ctx.set_zoom_factor(scale.clamp(0.6, 2.5));
}

/// A frameless icon button with tooltip.
pub fn icon_button(ui: &mut egui::Ui, icon: &str, tip: &str) -> egui::Response {
    ui.add(egui::Button::new(egui::RichText::new(icon).size(16.0)).frame(false).min_size(egui::vec2(26.0, 26.0)))
        .on_hover_text(tip)
}

/// A "card" frame used for panes.
pub fn card(ui: &egui::Ui) -> egui::Frame {
    egui::Frame::new()
        .fill(ui.visuals().extreme_bg_color)
        .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(6))
}
