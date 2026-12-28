//! Palette, egui style setup and a few tiny reusable widgets.

use egui::{
    Align2, Button, Color32, CornerRadius, FontFamily, FontId, Frame, Margin, Response, RichText,
    Sense, Stroke, Ui, Vec2, Visuals, vec2,
};

/// Colours of the single dark theme used in Phase 1.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    /// Deep background behind conversations.
    pub window: Color32,
    /// Sidebar, headers and cards.
    pub panel: Color32,
    /// Inputs, chips and incoming bubbles.
    pub surface: Color32,
    /// Chat row hover.
    pub hover: Color32,
    /// Selected chat row.
    pub selected: Color32,
    /// Incoming message bubble.
    pub bubble_in: Color32,
    /// Outgoing message bubble.
    pub bubble_out: Color32,
    /// Brand green used for actions and highlights.
    pub accent: Color32,
    /// Text drawn on top of `accent`.
    pub on_accent: Color32,
    /// Primary text.
    pub text: Color32,
    /// Secondary text.
    pub secondary: Color32,
    /// Muted text and timestamps.
    pub dim: Color32,
    /// Hairline borders.
    pub outline: Color32,
    /// Errors and destructive actions.
    pub danger: Color32,
    /// Warnings and reconnecting banners.
    pub warning: Color32,
    /// Links.
    pub link: Color32,
    /// Timestamps and delivery marks on outgoing bubbles.
    pub meta_out: Color32,
}

pub const PALETTE: Palette = Palette {
    window: Color32::from_rgb(0x0B, 0x14, 0x1A),
    panel: Color32::from_rgb(0x11, 0x1B, 0x21),
    surface: Color32::from_rgb(0x20, 0x2C, 0x33),
    hover: Color32::from_rgb(0x1B, 0x28, 0x30),
    selected: Color32::from_rgb(0x2A, 0x39, 0x42),
    bubble_in: Color32::from_rgb(0x20, 0x2C, 0x33),
    bubble_out: Color32::from_rgb(0x00, 0x5C, 0x4B),
    accent: Color32::from_rgb(0x00, 0xA8, 0x84),
    on_accent: Color32::from_rgb(0x04, 0x12, 0x0E),
    text: Color32::from_rgb(0xE9, 0xED, 0xEF),
    secondary: Color32::from_rgb(0xAE, 0xBA, 0xC1),
    dim: Color32::from_rgb(0x86, 0x96, 0xA0),
    outline: Color32::from_rgb(0x2A, 0x39, 0x42),
    danger: Color32::from_rgb(0xF1, 0x5C, 0x6D),
    warning: Color32::from_rgb(0xFF, 0xB7, 0x4D),
    link: Color32::from_rgb(0x53, 0xBD, 0xEB),
    meta_out: Color32::from_rgb(0xA9, 0xD6, 0xCB),
};

/// Mixes two colours: `t == 0` returns `a`, `t == 1` returns `b`.
pub fn blend(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| -> u8 {
        (f32::from(x) + (f32::from(y) - f32::from(x)) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color32::from_rgb(
        mix(a.r(), b.r()),
        mix(a.g(), b.g()),
        mix(a.b(), b.b()),
    )
}

/// Applies the Niwami2 look to the egui context once at startup.
pub fn install(ctx: &egui::Context) {
    let p = PALETTE;
    // The app has a single dark theme regardless of the Windows setting.
    ctx.set_theme(egui::Theme::Dark);
    let mut visuals = Visuals::dark();
    visuals.override_text_color = Some(p.text);
    visuals.panel_fill = p.window;
    visuals.window_fill = p.panel;
    visuals.window_stroke = Stroke::new(1.0, p.outline);
    visuals.window_corner_radius = CornerRadius::same(12);
    visuals.menu_corner_radius = CornerRadius::same(10);
    visuals.faint_bg_color = p.panel;
    visuals.extreme_bg_color = p.surface;
    visuals.hyperlink_color = p.link;
    visuals.warn_fg_color = p.warning;
    visuals.error_fg_color = p.danger;
    visuals.selection.bg_fill = p.accent.gamma_multiply(0.35);
    visuals.selection.stroke = Stroke::new(1.0, p.text);

    visuals.widgets.noninteractive.bg_fill = p.panel;
    visuals.widgets.noninteractive.weak_bg_fill = p.panel;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.outline);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(8);

    visuals.widgets.inactive.bg_fill = p.surface;
    visuals.widgets.inactive.weak_bg_fill = p.surface;
    visuals.widgets.inactive.bg_stroke = Stroke::new(0.0, Color32::TRANSPARENT);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, p.text);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(8);

    visuals.widgets.hovered.bg_fill = p.selected;
    visuals.widgets.hovered.weak_bg_fill = p.selected;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, p.outline);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.5, p.text);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);

    visuals.widgets.active.bg_fill = p.selected;
    visuals.widgets.active.weak_bg_fill = p.selected;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, p.outline);
    visuals.widgets.active.fg_stroke = Stroke::new(1.5, p.text);
    visuals.widgets.active.corner_radius = CornerRadius::same(8);
    visuals.widgets.open = visuals.widgets.active;

    ctx.set_visuals(visuals);

    ctx.style_mut_of(egui::Theme::Dark, |style| {
        style.spacing.item_spacing = vec2(8.0, 6.0);
        style.spacing.button_padding = vec2(12.0, 7.0);
        style.spacing.menu_margin = Margin::same(6);
        style.text_styles.insert(
            egui::TextStyle::Body,
            FontId::new(14.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            egui::TextStyle::Button,
            FontId::new(14.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            egui::TextStyle::Small,
            FontId::new(11.5, FontFamily::Proportional),
        );
        style.text_styles.insert(
            egui::TextStyle::Heading,
            FontId::new(20.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            egui::TextStyle::Monospace,
            FontId::new(13.0, FontFamily::Monospace),
        );
    });
}

/// Neutral filled button for secondary actions.
pub fn secondary_button(ui: &mut Ui, label: &str) -> Response {
    let p = PALETTE;
    ui.add(
        Button::new(RichText::new(label).size(13.0).color(p.text))
            .fill(p.surface)
            .corner_radius(CornerRadius::same(8))
            .min_size(Vec2::new(64.0, 32.0)),
    )
}

/// Red button for destructive confirmation.
pub fn danger_button(ui: &mut Ui, label: &str) -> Response {
    ui.add(
        Button::new(RichText::new(label).size(13.0).color(Color32::from_rgb(0x1A, 0x06, 0x08)))
            .fill(Color32::from_rgb(0xE5, 0x53, 0x65))
            .corner_radius(CornerRadius::same(8))
            .min_size(Vec2::new(88.0, 34.0)),
    )
}

const AVATAR_COLORS: [Color32; 8] = [
    Color32::from_rgb(0x1F, 0x6F, 0x8B),
    Color32::from_rgb(0x6B, 0x4F, 0x9E),
    Color32::from_rgb(0x9A, 0x5B, 0x3F),
    Color32::from_rgb(0x3E, 0x7D, 0x58),
    Color32::from_rgb(0x8A, 0x4A, 0x6B),
    Color32::from_rgb(0x4A, 0x5F, 0x9E),
    Color32::from_rgb(0x8C, 0x6D, 0x2F),
    Color32::from_rgb(0x2F, 0x7A, 0x7A),
];

const NAME_COLORS: [Color32; 8] = [
    Color32::from_rgb(0x8F, 0xD6, 0xF5),
    Color32::from_rgb(0xF7, 0xB2, 0xC8),
    Color32::from_rgb(0xC3, 0xE8, 0x9A),
    Color32::from_rgb(0xFF, 0xD8, 0x8A),
    Color32::from_rgb(0xD2, 0xB8, 0xFF),
    Color32::from_rgb(0x8F, 0xE6, 0xD8),
    Color32::from_rgb(0xFF, 0xB3, 0x99),
    Color32::from_rgb(0xAA, 0xD4, 0xFF),
];

fn stable_hash(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Circle with the title's initials, coloured deterministically per title.
pub fn avatar(ui: &mut Ui, title: &str, diameter: f32) -> Response {
    avatar_for(ui, title, title, diameter)
}

/// Avatar whose colour is derived from `key` (e.g. a chat id) and whose
/// initials come from `title`.
pub fn avatar_for(ui: &mut Ui, key: &str, title: &str, diameter: f32) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(diameter), Sense::hover());
    let color = AVATAR_COLORS[(stable_hash(key) % AVATAR_COLORS.len() as u64) as usize];
    let painter = ui.painter();
    painter.circle_filled(rect.center(), diameter / 2.0, color);
    let initials = crate::util::initials(title);
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        initials,
        FontId::new(diameter * 0.36, FontFamily::Proportional),
        Color32::from_rgb(0xF3, 0xF6, 0xF7),
    );
    response
}

/// Readable colour for a sender name inside a group bubble.
pub fn sender_color(name: &str) -> Color32 {
    let name = name.trim();
    if name.is_empty() {
        return Color32::from_rgb(0x8F, 0xD6, 0xF5);
    }
    NAME_COLORS[(stable_hash(name) % NAME_COLORS.len() as u64) as usize]
}

/// Small green pill showing an unread count.
pub fn badge(ui: &mut Ui, count: u32) {
    let p = PALETTE;
    let label = if count > 99 {
        "99+".to_owned()
    } else {
        count.to_string()
    };
    Frame::new()
        .fill(p.accent)
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::symmetric(6, 1))
        .show(ui, |ui| {
            ui.label(
                RichText::new(label)
                    .size(11.0)
                    .color(p.on_accent),
            );
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blend_reaches_both_ends() {
        let a = Color32::from_rgb(0, 0, 0);
        let b = Color32::from_rgb(200, 100, 50);
        assert_eq!(blend(a, b, 0.0), a);
        assert_eq!(blend(a, b, 1.0), b);
        assert_eq!(blend(a, b, 0.5), Color32::from_rgb(100, 50, 25));
    }

    #[test]
    fn avatar_colour_is_stable() {
        assert_eq!(avatar_color_for_test("chat-a"), avatar_color_for_test("chat-a"));
        assert_eq!(sender_color("Budi"), sender_color("Budi"));
    }

    fn avatar_color_for_test(key: &str) -> Color32 {
        AVATAR_COLORS[(stable_hash(key) % AVATAR_COLORS.len() as u64) as usize]
    }
}
