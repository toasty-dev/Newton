use std::sync::Arc;

use eframe::egui::epaint::text::VariationCoords;
use eframe::egui::{
    Color32, Context, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, FontTweak,
    Margin, RichText, Stroke, Style, TextStyle, Theme, Vec2, Visuals, vec2,
};

pub const BACKDROP: Color32 = Color32::from_rgb(24, 24, 26);
pub const PANEL: Color32 = Color32::from_rgb(36, 36, 39);
pub const RAISED: Color32 = Color32::from_rgb(48, 48, 52);
pub const FIELD: Color32 = Color32::from_rgb(27, 27, 30);
pub const HOVER: Color32 = Color32::from_rgb(58, 58, 63);
pub const LINE: Color32 = Color32::from_rgb(52, 52, 57);
pub const TEXT: Color32 = Color32::from_rgb(232, 232, 236);
pub const MUTED: Color32 = Color32::from_rgb(158, 158, 168);
pub const FAINT: Color32 = Color32::from_rgb(110, 110, 120);
pub const ACCENT: Color32 = Color32::from_rgb(56, 132, 255);
pub const ACCENT_DIM: Color32 = Color32::from_rgb(38, 62, 104);
pub const COMPONENT: Color32 = Color32::from_rgb(176, 122, 255);
pub const GUIDE: Color32 = Color32::from_rgb(255, 84, 120);
pub const DANGER: Color32 = Color32::from_rgb(255, 107, 107);

pub const ROUND: u8 = 6;
pub const ROW: f32 = 28.0;

/// Characters in the bundled Lucide icon font.
pub mod icon {
    pub const HOME: char = '\u{e0f5}';
    pub const SELECT: char = '\u{e1c3}';
    pub const HAND: char = '\u{e1d7}';
    pub const FRAME: char = '\u{e291}';
    pub const RECTANGLE: char = '\u{e167}';
    pub const ELLIPSE: char = '\u{e076}';
    pub const LINE: char = '\u{e51d}';
    pub const TEXT: char = '\u{e198}';
    pub const PEN: char = '\u{e131}';
    pub const IMAGE: char = '\u{e0f6}';
    pub const PLAY: char = '\u{e13c}';
    pub const PLUS: char = '\u{e13d}';
    pub const MINUS: char = '\u{e11c}';
    pub const EYE: char = '\u{e0ba}';
    pub const EYE_OFF: char = '\u{e0bb}';
    pub const LOCK: char = '\u{e10b}';
    pub const LOCK_OPEN: char = '\u{e10c}';
    pub const DOWN: char = '\u{e06d}';
    pub const RIGHT: char = '\u{e06f}';
    pub const TRASH: char = '\u{e18e}';
    pub const COMPONENT: char = '\u{e2ad}';
    pub const INSTANCE: char = '\u{e2d2}';
    pub const VARIANTS: char = '\u{e4ff}';
    pub const FILE: char = '\u{e0c0}';
    pub const FOLDER: char = '\u{e247}';
    pub const GROUP: char = '\u{e464}';
    pub const UNITE: char = '\u{e65a}';
    pub const SUBTRACT: char = '\u{e659}';
    pub const INTERSECT: char = '\u{e658}';
    pub const EXCLUDE: char = '\u{e657}';
    pub const LEFT_EDGES: char = '\u{e271}';
    pub const CENTERS_X: char = '\u{e26d}';
    pub const RIGHT_EDGES: char = '\u{e26f}';
    pub const TOP_EDGES: char = '\u{e270}';
    pub const CENTERS_Y: char = '\u{e26c}';
    pub const BOTTOM_EDGES: char = '\u{e26e}';
    pub const SPREAD_X: char = '\u{e03c}';
    pub const SPREAD_Y: char = '\u{e27e}';
    pub const ACROSS: char = '\u{e049}';
    pub const DOWNWARD: char = '\u{e042}';
    pub const WRAP: char = '\u{e248}';
    pub const UNDO: char = '\u{e2a1}';
    pub const REDO: char = '\u{e2a0}';
    pub const TEXT_LEFT: char = '\u{e185}';
    pub const TEXT_CENTER: char = '\u{e182}';
    pub const TEXT_RIGHT: char = '\u{e183}';
    pub const TEXT_JUSTIFY: char = '\u{e184}';
    pub const UNDERLINE: char = '\u{e19a}';
    pub const STRIKE: char = '\u{e177}';
    pub const ITALIC: char = '\u{e0fb}';
    pub const LINK: char = '\u{e102}';
    pub const UNLINK: char = '\u{e19c}';
    pub const SIDES: char = '\u{e245}';
    pub const PHONE: char = '\u{e163}';
    pub const TABLET: char = '\u{e17e}';
    pub const DESKTOP: char = '\u{e11d}';
    pub const LAYOUT: char = '\u{e435}';
    pub const SWATCH: char = '\u{e59f}';
    pub const BACK: char = '\u{e048}';
    pub const RESTART: char = '\u{e149}';
    pub const CLOSE: char = '\u{e1b2}';
    pub const CHECK: char = '\u{e06c}';
    pub const SEARCH: char = '\u{e151}';
    pub const DOWNLOAD: char = '\u{e0b2}';
    pub const MORE: char = '\u{e0b6}';
    pub const FLIP: char = '\u{e411}';
}

pub fn icon_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("icons".into()))
}

pub fn strong(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("strong".into()))
}

pub fn title(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(strong(size)).color(TEXT)
}

pub fn muted(text: impl Into<String>) -> RichText {
    RichText::new(text).color(MUTED)
}

pub fn apply(ctx: &Context) {
    ctx.set_theme(Theme::Dark);
    ctx.set_fonts(fonts());
    ctx.set_global_style(style());
}

fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let inter = |weight: f32| {
        Arc::new(
            FontData::from_static(crate::layout::text::INTER).tweak(FontTweak {
                coords: VariationCoords::new([(b"wght", weight)]),
                ..FontTweak::default()
            }),
        )
    };
    let icons = FontData::from_static(include_bytes!("../../assets/fonts/Lucide.ttf"));
    fonts.font_data.insert("inter".to_owned(), inter(400.0));
    fonts
        .font_data
        .insert("inter-strong".to_owned(), inter(600.0));
    fonts.font_data.insert("lucide".to_owned(), Arc::new(icons));
    let regular = fonts.families.entry(FontFamily::Proportional).or_default();
    regular.insert(0, "inter".to_owned());
    let mut strong = regular.clone();
    strong.insert(0, "inter-strong".to_owned());
    fonts
        .families
        .insert(FontFamily::Name("strong".into()), strong);
    fonts
        .families
        .insert(FontFamily::Name("icons".into()), vec!["lucide".to_owned()]);
    fonts
}

fn style() -> Style {
    let mut style = Style {
        visuals: visuals(),
        ..Style::default()
    };
    let sans = |size| FontId::new(size, FontFamily::Proportional);
    style.text_styles = [
        (TextStyle::Small, sans(11.0)),
        (TextStyle::Body, sans(12.5)),
        (TextStyle::Button, sans(12.5)),
        (TextStyle::Heading, strong(18.0)),
        (TextStyle::Monospace, FontId::monospace(12.0)),
    ]
    .into();
    style.drag_value_text_style = TextStyle::Body;
    style.spacing.item_spacing = vec2(8.0, 6.0);
    style.spacing.button_padding = vec2(10.0, 5.0);
    style.spacing.interact_size = vec2(28.0, 26.0);
    style.spacing.menu_margin = Margin::same(6);
    style.spacing.scroll.floating = true;
    style.interaction.selectable_labels = false;
    style.interaction.tooltip_delay = 0.35;
    style.animation_time = 0.08;
    style
}

fn visuals() -> Visuals {
    let mut visuals = Visuals::dark();
    let round = CornerRadius::same(ROUND);
    visuals.panel_fill = PANEL;
    visuals.window_fill = RAISED;
    visuals.window_stroke = Stroke::new(1.0, HOVER);
    visuals.window_corner_radius = CornerRadius::same(10);
    visuals.menu_corner_radius = CornerRadius::same(8);
    visuals.extreme_bg_color = FIELD;
    visuals.text_edit_bg_color = Some(FIELD);
    visuals.override_text_color = None;
    visuals.selection.bg_fill = ACCENT_DIM;
    visuals.selection.stroke = Stroke::new(1.0, TEXT);
    visuals.hyperlink_color = ACCENT;
    visuals.error_fg_color = DANGER;
    let widgets = &mut visuals.widgets;
    widgets.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
    for (state, fill, text) in [
        (&mut widgets.noninteractive, PANEL, TEXT),
        (&mut widgets.inactive, FIELD, TEXT),
        (&mut widgets.hovered, HOVER, Color32::WHITE),
        (&mut widgets.active, HOVER, Color32::WHITE),
        (&mut widgets.open, HOVER, Color32::WHITE),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.fg_stroke = Stroke::new(1.0, text);
        state.corner_radius = round;
        state.expansion = 0.0;
    }
    // Checkboxes and sliders sit directly on a panel and need to stand out from it.
    widgets.inactive.bg_fill = Color32::from_rgb(72, 72, 79);
    for state in [
        &mut widgets.inactive,
        &mut widgets.hovered,
        &mut widgets.active,
        &mut widgets.open,
    ] {
        state.bg_stroke = Stroke::NONE;
    }
    visuals
}

pub const TOOL: Vec2 = vec2(32.0, 32.0);
