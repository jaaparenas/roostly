//! Tema oscuro de roostly.

use eframe::egui::{
    self, Color32, CornerRadius, FontFamily, FontId, Margin, Stroke, TextStyle, Vec2,
};
use vt100::Color;

use crate::fonts;

pub const BG: Color32 = Color32::from_rgb(0x0b, 0x0e, 0x14);
pub const FG: Color32 = Color32::from_rgb(0xe6, 0xea, 0xf2);
pub const ACCENT: Color32 = Color32::from_rgb(0x7a, 0xa2, 0xf7);
pub const SECONDARY: Color32 = Color32::from_rgb(0xbb, 0x9a, 0xf7);
pub const CHART_INPUT: Color32 = Color32::from_rgb(0x4b, 0x50, 0x58);
pub const CHART_INPUT_TEXT: Color32 = Color32::from_rgb(0x9a, 0xa3, 0xb2);
pub const CHART_OUTPUT: Color32 = Color32::from_rgb(0x4a, 0xa3, 0xff);
pub const ACCENT_SOFT: Color32 = Color32::from_rgb(0x2b, 0x3b, 0x63);
pub const SELECTION: Color32 = Color32::from_rgba_premultiplied(0x25, 0x31, 0x4b, 0x4d);
pub const DIMMED: Color32 = Color32::from_rgb(0x8a, 0x93, 0xa6);
pub const OVERLAY: Color32 = Color32::from_rgba_premultiplied(0x0a, 0x0d, 0x13, 0xe6);
pub const SURFACE: Color32 = Color32::from_rgb(0x0f, 0x13, 0x1b);
pub const CARD: Color32 = Color32::from_rgb(0x15, 0x1a, 0x24);
pub const CARD_HOVER: Color32 = Color32::from_rgb(0x1b, 0x21, 0x2e);
pub const TABBAR_BG: Color32 = Color32::from_rgb(0x0b, 0x0e, 0x14);
pub const MENU_BG: Color32 = Color32::from_rgb(0x0b, 0x0e, 0x14);
pub const TAB_ACTIVE: Color32 = CARD;
pub const TAB_INACTIVE: Color32 = Color32::TRANSPARENT;
pub const DIVIDER: Color32 = Color32::from_rgb(0x23, 0x2a, 0x39);
pub const BORDER: Color32 = Color32::from_rgb(0x20, 0x26, 0x34);
pub const BORDER_STRONG: Color32 = Color32::from_rgb(0x30, 0x3a, 0x4e);
pub const ERROR_BG: Color32 = Color32::from_rgb(0x2a, 0x16, 0x1e);
pub const ERROR_FG: Color32 = Color32::from_rgb(0xf7, 0x76, 0x8e);
pub const ATTENTION: Color32 = Color32::from_rgb(0xe0, 0xaf, 0x68);
pub const SUCCESS: Color32 = Color32::from_rgb(0x9e, 0xce, 0x6a);

pub const PALETTE: [Color32; 16] = [
    Color32::from_rgb(0x15, 0x1a, 0x24),
    Color32::from_rgb(0xf7, 0x76, 0x8e),
    Color32::from_rgb(0x9e, 0xce, 0x6a),
    Color32::from_rgb(0xe0, 0xaf, 0x68),
    Color32::from_rgb(0x7a, 0xa2, 0xf7),
    Color32::from_rgb(0xbb, 0x9a, 0xf7),
    Color32::from_rgb(0x7d, 0xcf, 0xff),
    Color32::from_rgb(0xa9, 0xb1, 0xc5),
    Color32::from_rgb(0x51, 0x59, 0x6b),
    Color32::from_rgb(0xf7, 0x76, 0x8e),
    Color32::from_rgb(0x9e, 0xce, 0x6a),
    Color32::from_rgb(0xe0, 0xaf, 0x68),
    Color32::from_rgb(0x7a, 0xa2, 0xf7),
    Color32::from_rgb(0xbb, 0x9a, 0xf7),
    Color32::from_rgb(0x7d, 0xcf, 0xff),
    Color32::from_rgb(0xc0, 0xca, 0xe1),
];

const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];

pub fn resolve(color: Color, default: Color32) -> Color32 {
    match color {
        Color::Default => default,
        Color::Idx(index) => indexed(index),
        Color::Rgb(r, g, b) => Color32::from_rgb(r, g, b),
    }
}

fn indexed(index: u8) -> Color32 {
    match index {
        0..=15 => PALETTE[index as usize],
        16..=231 => {
            let value = index - 16;
            let r = CUBE[(value / 36) as usize];
            let g = CUBE[((value % 36) / 6) as usize];
            let b = CUBE[(value % 6) as usize];
            Color32::from_rgb(r, g, b)
        }
        _ => {
            let level = 8 + (index - 232) * 10;
            Color32::from_gray(level)
        }
    }
}

pub fn brighten(color: Color32) -> Color32 {
    let mix = |channel: u8| channel.saturating_add((255 - channel) / 5);
    Color32::from_rgb(mix(color.r()), mix(color.g()), mix(color.b()))
}

pub fn install(ctx: &egui::Context) {
    fonts::install(ctx);

    let mut style = (*ctx.style_of(egui::Theme::Dark)).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(10.0, 5.0);
    style.spacing.interact_size = Vec2::new(30.0, 26.0);
    style.spacing.menu_margin = Margin::same(8);
    style.spacing.window_margin = Margin::same(12);
    style.spacing.menu_width = 260.0;
    style.spacing.scroll = egui::style::ScrollStyle::floating();
    style.spacing.scroll.bar_width = 8.0;
    style.spacing.scroll.floating_width = 5.0;
    style.spacing.scroll.handle_min_length = 28.0;

    style
        .text_styles
        .insert(TextStyle::Small, fonts::regular(11.5));
    style
        .text_styles
        .insert(TextStyle::Body, fonts::regular(13.5));
    style
        .text_styles
        .insert(TextStyle::Button, fonts::medium(13.0));
    style
        .text_styles
        .insert(TextStyle::Heading, fonts::semibold(20.0));
    style.text_styles.insert(
        TextStyle::Monospace,
        FontId::new(12.5, FontFamily::Monospace),
    );

    let mut visuals = egui::Visuals::dark();
    visuals.dark_mode = true;
    visuals.panel_fill = BG;
    visuals.window_fill = CARD;
    visuals.extreme_bg_color = SURFACE;
    visuals.text_edit_bg_color = Some(SURFACE);
    visuals.code_bg_color = SURFACE;
    visuals.faint_bg_color = Color32::from_rgb(0x11, 0x15, 0x1e);
    visuals.override_text_color = None;
    visuals.weak_text_color = Some(DIMMED);
    visuals.hyperlink_color = ACCENT;
    visuals.warn_fg_color = ATTENTION;
    visuals.error_fg_color = ERROR_FG;
    visuals.window_corner_radius = CornerRadius::same(12);
    visuals.menu_corner_radius = CornerRadius::same(10);
    visuals.window_stroke = Stroke::new(1.0, BORDER);
    visuals.window_shadow = egui::epaint::Shadow {
        offset: [0, 10],
        blur: 28,
        spread: 0,
        color: Color32::from_black_alpha(150),
    };
    visuals.popup_shadow = egui::epaint::Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 2,
        color: Color32::from_black_alpha(140),
    };
    visuals.selection.bg_fill = ACCENT_SOFT;
    visuals.selection.stroke = Stroke::new(1.0, FG);
    visuals.button_frame = true;
    visuals.striped = false;

    let radius = CornerRadius::same(8);
    let widgets = &mut visuals.widgets;
    for widget in [
        &mut widgets.noninteractive,
        &mut widgets.inactive,
        &mut widgets.hovered,
        &mut widgets.active,
        &mut widgets.open,
    ] {
        widget.corner_radius = radius;
        widget.expansion = 0.0;
    }
    widgets.noninteractive.bg_fill = SURFACE;
    widgets.noninteractive.weak_bg_fill = Color32::TRANSPARENT;
    widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    widgets.noninteractive.fg_stroke = Stroke::new(1.0, FG);

    widgets.inactive.bg_fill = SURFACE;
    widgets.inactive.weak_bg_fill = SURFACE;
    widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER);
    widgets.inactive.fg_stroke = Stroke::new(1.0, FG);

    widgets.hovered.bg_fill = CARD_HOVER;
    widgets.hovered.weak_bg_fill = CARD_HOVER;
    widgets.hovered.bg_stroke = Stroke::new(1.0, BORDER_STRONG);
    widgets.hovered.fg_stroke = Stroke::new(1.0, FG);

    widgets.active.bg_fill = ACCENT_SOFT;
    widgets.active.weak_bg_fill = ACCENT_SOFT;
    widgets.active.bg_stroke = Stroke::new(1.0, ACCENT);
    widgets.active.fg_stroke = Stroke::new(1.0, FG);

    widgets.open.bg_fill = CARD_HOVER;
    widgets.open.weak_bg_fill = CARD_HOVER;
    widgets.open.bg_stroke = Stroke::new(1.0, BORDER_STRONG);
    widgets.open.fg_stroke = Stroke::new(1.0, FG);

    style.visuals = visuals;
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.set_style_of(egui::Theme::Dark, style);
}
