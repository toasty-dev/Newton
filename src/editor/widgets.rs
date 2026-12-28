//! Controls the panels share.

use eframe::egui::{
    Align, Align2, Button, Color32, DragValue, Frame, Key, Layout, Margin, Modifiers, Response,
    RichText, Role, Sense, Stroke, Ui, UiBuilder, Vec2, WidgetInfo, vec2,
};

use super::theme;

pub fn icon(icon: char, size: f32, color: Color32) -> RichText {
    RichText::new(icon)
        .font(theme::icon_font(size))
        .color(color)
}

/// A square button showing only an icon. `name` is its tooltip and what screen readers say.
pub fn icon_button(ui: &mut Ui, symbol: char, name: &str, selected: bool) -> Response {
    sized_icon(ui, symbol, name, selected, vec2(26.0, 26.0), 14.0)
}

pub fn sized_icon(
    ui: &mut Ui,
    symbol: char,
    name: &str,
    selected: bool,
    size: Vec2,
    glyph: f32,
) -> Response {
    let (area, response) = ui.allocate_exact_size(size, Sense::click());
    let (fill, color) = match (selected, response.hovered(), ui.is_enabled()) {
        (.., false) => (Color32::TRANSPARENT, theme::FAINT.gamma_multiply(0.6)),
        (true, ..) => (theme::ACCENT_DIM, Color32::WHITE),
        (_, true, _) => (theme::HOVER, theme::TEXT),
        _ => (Color32::TRANSPARENT, theme::MUTED),
    };
    ui.painter().rect_filled(area, theme::ROUND, fill);
    if response.has_focus() {
        let ring = Stroke::new(1.0, theme::ACCENT);
        ui.painter()
            .rect_stroke(area, theme::ROUND, ring, eframe::egui::StrokeKind::Inside);
    }
    ui.painter().text(
        area.center(),
        Align2::CENTER_CENTER,
        symbol,
        theme::icon_font(glyph),
        color,
    );
    let enabled = ui.is_enabled();
    response.widget_info(|| WidgetInfo::selected(Role::Button, enabled, selected, name));
    response.on_hover_text(name)
}

/// A main action, in the accent color.
pub fn primary(ui: &mut Ui, text: &str) -> Response {
    let label = RichText::new(text)
        .font(theme::strong(12.5))
        .color(Color32::WHITE);
    ui.add(
        Button::new(label)
            .fill(theme::ACCENT)
            .min_size(vec2(0.0, 28.0)),
    )
}

/// One block of the right panel, with an optional control beside its title.
pub fn section(ui: &mut Ui, title: &str, aside: impl FnOnce(&mut Ui), body: impl FnOnce(&mut Ui)) {
    Frame::new()
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(26.0);
                ui.label(theme::title(title, 12.5));
                ui.with_layout(Layout::right_to_left(Align::Center), aside);
            });
            body(ui);
        });
    let bottom = ui.min_rect().bottom();
    let across = ui.max_rect().x_range();
    ui.painter()
        .hline(across, bottom, Stroke::new(1.0, theme::LINE));
}

/// How a number is shown and limited.
#[derive(Clone, Copy, Debug)]
pub struct Range {
    pub least: f64,
    pub most: f64,
    pub speed: f64,
    pub suffix: &'static str,
}

impl Range {
    pub const ANY: Self = Self {
        least: -1e6,
        most: 1e6,
        speed: 1.0,
        suffix: "",
    };
    pub const SIZE: Self = Self {
        least: 0.0,
        ..Self::ANY
    };
    pub const PERCENT: Self = Self {
        least: 0.0,
        most: 100.0,
        speed: 1.0,
        suffix: "%",
    };
    pub const DEGREES: Self = Self {
        least: -360.0,
        most: 360.0,
        speed: 1.0,
        suffix: "°",
    };
}

/// A number that can be dragged or typed. `None` means the selected nodes differ.
pub fn number(
    ui: &mut Ui,
    label: impl Into<RichText>,
    name: &str,
    width: f32,
    value: Option<f64>,
    range: Range,
) -> Option<f64> {
    number_field(ui, label, name, width, value, range).1
}

/// Like [`number`], with the field itself.
pub fn number_field(
    ui: &mut Ui,
    label: impl Into<RichText>,
    name: &str,
    width: f32,
    value: Option<f64>,
    range: Range,
) -> (Response, Option<f64>) {
    let mut now = value.unwrap_or_default();
    let mixed = value.is_none();
    let field = DragValue::new(&mut now)
        .speed(range.speed)
        .range(range.least..=range.most)
        .max_decimals(2)
        .prefix(label.into().color(theme::FAINT))
        .min_size(vec2(width, 26.0))
        .clip_text(true)
        .custom_formatter(move |value, _| {
            if mixed {
                "Mixed".to_owned()
            } else {
                format!("{}{}", super::stage::short(value), range.suffix)
            }
        })
        .custom_parser(|text| calculate(text.trim_end_matches(['%', '°', ' '])));
    // A long number is cut off: growing would push the panel aside and move the canvas.
    let (area, _) = ui.allocate_exact_size(vec2(width, 26.0), Sense::hover());
    let layout = Layout::top_down_justified(Align::LEFT);
    let mut inside = ui.new_child(UiBuilder::new().max_rect(area).layout(layout));
    inside.shrink_clip_rect(area);
    let response = inside.add(field).on_hover_text(name);
    if response.lost_focus() {
        // Otherwise the canvas would act on the same key.
        ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Enter));
    }
    let changed = response.changed().then_some(now);
    (response, changed)
}

/// Lets fields take small sums such as `120+16` or `390/2`.
fn calculate(text: &str) -> Option<f64> {
    let text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if let Ok(number) = text.parse() {
        return Some(number);
    }
    // Splitting at the last + or - first gives the usual order of operations.
    for operators in [['+', '-'], ['*', '/']] {
        let split = text
            .char_indices()
            .skip(1)
            .filter(|(_, c)| operators.contains(c))
            .last();
        if let Some((at, operator)) = split {
            let (left, right) = (calculate(&text[..at])?, calculate(&text[at + 1..])?);
            let result = match operator {
                '+' => left + right,
                '-' => left - right,
                '*' => left * right,
                _ => left / right,
            };
            return result.is_finite().then_some(result);
        }
    }
    None
}

/// A row of icons where one is chosen.
pub fn choices<T: Copy + PartialEq>(
    ui: &mut Ui,
    now: Option<T>,
    options: &[(T, char, &str)],
) -> Option<T> {
    let mut picked = None;
    Frame::new()
        .fill(theme::FIELD)
        .corner_radius(theme::ROUND)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                for (value, symbol, name) in options {
                    if icon_button(ui, *symbol, name, now == Some(*value)).clicked() {
                        picked = Some(*value);
                    }
                }
            });
        });
    picked
}

/// A dropdown with text options.
pub fn dropdown<T: Clone + PartialEq>(
    ui: &mut Ui,
    salt: impl std::hash::Hash + std::fmt::Debug,
    width: f32,
    now: Option<&T>,
    options: &[(T, String)],
) -> Option<T> {
    let shown = now
        .and_then(|now| options.iter().find(|(value, _)| value == now))
        .map_or("Mixed", |(_, label)| label.as_str());
    let mut picked = None;
    eframe::egui::ComboBox::from_id_salt(salt)
        .width(width)
        .height(320.0)
        .truncate()
        .icon(|ui, area, _, _| {
            ui.painter().text(
                area.center(),
                Align2::CENTER_CENTER,
                theme::icon::DOWN,
                theme::icon_font(12.0),
                theme::MUTED,
            );
        })
        .selected_text(shown)
        .show_ui(ui, |ui| {
            for (value, label) in options {
                if ui.selectable_label(Some(value) == now, label).clicked() {
                    picked = Some(value.clone());
                }
            }
        });
    picked
}

/// A button that opens a menu, marked with a small arrow.
pub fn menu_button(label: RichText) -> Button<'static> {
    let arrow = icon(theme::icon::DOWN, 11.0, theme::MUTED);
    Button::new((label, arrow)).frame_when_inactive(false)
}

/// Tabs written as plain words.
pub fn tabs<T: Copy + PartialEq>(ui: &mut Ui, now: &mut T, options: &[(T, &str)]) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 16.0;
        for (value, label) in options {
            let on = now == value;
            let color = if on { theme::TEXT } else { theme::MUTED };
            let text = RichText::new(*label).font(theme::strong(12.5)).color(color);
            let response = ui.add(Button::new(text).frame(false));
            if on {
                let line = response.rect.bottom() + 3.0;
                ui.painter().hline(
                    response.rect.x_range(),
                    line,
                    Stroke::new(2.0, theme::ACCENT),
                );
            }
            if response.clicked() {
                *now = *value;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::calculate;

    #[test]
    fn sums() {
        assert_eq!(calculate("120 + 16*2"), Some(152.0));
        assert_eq!(calculate("-5"), Some(-5.0));
        assert_eq!(calculate("10-2-3"), Some(5.0));
        assert_eq!(calculate("1/0"), None);
        assert_eq!(calculate("abc"), None);
    }
}
