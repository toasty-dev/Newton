//! Choosing colors, gradients and image fills.

use eframe::egui::ecolor::Hsva;
use eframe::egui::{
    Color32, Id, Mesh, Popup, PopupCloseBehavior, Pos2, Rect as Area, RectAlign, Response,
    RichText, Role, Sense, Stroke, StrokeKind, TextEdit, Ui, Vec2, WidgetInfo, pos2, vec2,
};

use super::theme::{self, icon};
use super::widgets::{self, Range};
use crate::document::{Color, Document, ImageFit, Paint, Stop};

const WIDTH: f32 = 220.0;

/// What the picker asks for besides a changed paint.
#[derive(Debug, Default)]
pub struct Asked {
    pub paint: Option<Paint>,
    pub save: Option<Color>,
    pub image: bool,
}

pub fn shade(color: Color) -> Color32 {
    let [red, green, blue, alpha] = color.0;
    Color32::from_rgba_unmultiplied(red, green, blue, alpha)
}

fn hue_only(hue: f32) -> Color32 {
    Hsva::new(hue, 1.0, 1.0, 1.0).into()
}

fn quad(area: Area, corners: [Color32; 4]) -> Mesh {
    let mut mesh = Mesh::default();
    let points = [
        area.left_top(),
        area.right_top(),
        area.right_bottom(),
        area.left_bottom(),
    ];
    for (point, color) in points.into_iter().zip(corners) {
        mesh.colored_vertex(point, color);
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    mesh
}

fn checker(ui: &Ui, area: Area) {
    let painter = ui.painter().with_clip_rect(area.intersect(ui.clip_rect()));
    painter.rect_filled(area, 0, Color32::from_gray(200));
    let side = 5.0;
    let (columns, rows) = (
        (area.width() / side) as usize,
        (area.height() / side) as usize,
    );
    for row in 0..=rows {
        for column in (row % 2..=columns).step_by(2) {
            let at = area.min + vec2(column as f32, row as f32) * side;
            painter.rect_filled(
                Area::from_min_size(at, Vec2::splat(side)),
                0,
                Color32::from_gray(150),
            );
        }
    }
}

fn band(ui: &Ui, area: Area, stops: &[(f32, Color32)]) {
    checker(ui, area);
    let at = |t: f32| area.left() + area.width() * t;
    for pair in stops.windows(2) {
        let part = Area::from_min_max(
            pos2(at(pair[0].0), area.top()),
            pos2(at(pair[1].0), area.bottom()),
        );
        ui.painter()
            .add(quad(part, [pair[0].1, pair[1].1, pair[1].1, pair[0].1]));
    }
    if let (Some(first), Some(last)) = (stops.first(), stops.last()) {
        let start = Area::from_min_max(area.min, pos2(at(first.0), area.bottom()));
        let end = Area::from_min_max(pos2(at(last.0), area.top()), area.max);
        ui.painter().rect_filled(start, 0, first.1);
        ui.painter().rect_filled(end, 0, last.1);
    }
}

/// A small filled square showing a paint.
pub fn swatch(ui: &mut Ui, document: &Document, paint: &Paint, size: f32, name: &str) -> Response {
    let (area, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    match paint {
        Paint::Solid { .. } | Paint::Saved { .. } => {
            let color = document.color(paint).unwrap_or(Color::BLACK);
            if color.0[3] < 255 {
                checker(ui, area);
            }
            ui.painter().rect_filled(area, 0, shade(color));
        }
        Paint::Linear { stops, .. } | Paint::Radial { stops, .. } => {
            band(ui, area, &bands(stops));
        }
        Paint::Image { .. } => {
            ui.painter().rect_filled(area, 0, theme::HOVER);
            ui.painter().text(
                area.center(),
                eframe::egui::Align2::CENTER_CENTER,
                icon::IMAGE,
                theme::icon_font(size * 0.6),
                theme::TEXT,
            );
        }
    }
    let edge = if response.hovered() {
        theme::TEXT
    } else {
        Color32::from_white_alpha(50)
    };
    ui.painter()
        .rect_stroke(area, 2, Stroke::new(1.0, edge), StrokeKind::Inside);
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
    response
}

fn bands(stops: &[Stop]) -> Vec<(f32, Color32)> {
    let mut bands: Vec<(f32, Color32)> = stops
        .iter()
        .map(|stop| (stop.at, shade(stop.color)))
        .collect();
    bands.sort_by(|a, b| a.0.total_cmp(&b.0));
    bands
}

fn popup(response: &Response) -> Popup<'_> {
    Popup::from_toggle_button_response(response)
        .align(RectAlign::LEFT_START)
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        .gap(18.0)
}

/// A swatch that opens the full paint picker beside the panel.
pub fn button(ui: &mut Ui, document: &Document, paint: &Paint, name: &str) -> Asked {
    let response = swatch(ui, document, paint, 20.0, name);
    let mut asked = Asked::default();
    popup(&response).show(|ui| {
        ui.set_width(WIDTH);
        kinds(ui, document, paint, &mut asked);
        ui.add_space(4.0);
        match paint {
            Paint::Solid { color } => {
                if let Some(color) = picker(ui, *color) {
                    asked.paint = Some(Paint::Solid { color });
                }
                saved(ui, document, *color, &mut asked);
            }
            Paint::Saved { name } => {
                ui.horizontal(|ui| {
                    swatch(ui, document, paint, 20.0, name);
                    ui.label(name);
                    if widgets::icon_button(ui, icon::UNLINK, "Use without the saved color", false)
                        .clicked()
                    {
                        let color = document.color(paint).unwrap_or(Color::BLACK);
                        asked.paint = Some(Paint::Solid { color });
                    }
                });
                saved(ui, document, Color::BLACK, &mut asked);
            }
            Paint::Linear { .. } | Paint::Radial { .. } => {
                asked.paint = gradient(ui, paint).or_else(|| asked.paint.take());
            }
            Paint::Image {
                asset,
                fit,
                opacity,
            } => image(ui, asset, *fit, *opacity, &mut asked),
        }
    });
    asked
}

/// A swatch for things that can only have a plain color, such as shadows.
pub fn plain(ui: &mut Ui, document: &Document, color: Color, name: &str) -> Option<Color> {
    let response = swatch(ui, document, &Paint::Solid { color }, 20.0, name);
    let mut picked = None;
    popup(&response).show(|ui| {
        ui.set_width(WIDTH);
        picked = picker(ui, color);
    });
    picked
}

fn kinds(ui: &mut Ui, document: &Document, paint: &Paint, asked: &mut Asked) {
    let color = match paint {
        Paint::Linear { stops, .. } | Paint::Radial { stops, .. } => {
            stops.first().map_or(Color::WHITE, |stop| stop.color)
        }
        Paint::Image { .. } => Color([217, 217, 217, 255]),
        _ => document.color(paint).unwrap_or(Color::WHITE),
    };
    let stops = match paint {
        Paint::Linear { stops, .. } | Paint::Radial { stops, .. } => stops.clone(),
        _ => {
            let [red, green, blue, _] = color.0;
            vec![
                Stop { at: 0.0, color },
                Stop {
                    at: 1.0,
                    color: Color([red, green, blue, 0]),
                },
            ]
        }
    };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        let solid = matches!(paint, Paint::Solid { .. } | Paint::Saved { .. });
        if ui.selectable_label(solid, "Solid").clicked() && !solid {
            asked.paint = Some(Paint::Solid { color });
        }
        let linear = matches!(paint, Paint::Linear { .. });
        if ui.selectable_label(linear, "Linear").clicked() && !linear {
            asked.paint = Some(Paint::Linear {
                stops: stops.clone(),
                from: [0.5, 0.0],
                to: [0.5, 1.0],
            });
        }
        let radial = matches!(paint, Paint::Radial { .. });
        if ui.selectable_label(radial, "Radial").clicked() && !radial {
            asked.paint = Some(Paint::Radial {
                stops,
                center: [0.5, 0.5],
                radius: 0.5,
            });
        }
        let picture = matches!(paint, Paint::Image { .. });
        if ui.selectable_label(picture, "Image").clicked() && !picture {
            asked.image = true;
        }
    });
}

fn saved(ui: &mut Ui, document: &Document, color: Color, asked: &mut Asked) {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(theme::muted("Saved colors"));
        ui.with_layout(
            eframe::egui::Layout::right_to_left(eframe::egui::Align::Center),
            |ui| {
                if widgets::icon_button(ui, icon::PLUS, "Save this color", false).clicked() {
                    asked.save = Some(color);
                }
            },
        );
    });
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        for name in document.colors.keys() {
            let paint = Paint::Saved { name: name.clone() };
            if swatch(ui, document, &paint, 20.0, name)
                .on_hover_text(name)
                .clicked()
            {
                asked.paint = Some(paint);
            }
        }
    });
}

fn image(ui: &mut Ui, asset: &str, fit: ImageFit, opacity: f32, asked: &mut Asked) {
    let options = [
        (ImageFit::Fill, "Fill".to_owned()),
        (ImageFit::Fit, "Fit".to_owned()),
        (ImageFit::Stretch, "Stretch".to_owned()),
        (ImageFit::Tile, "Tile".to_owned()),
    ];
    ui.horizontal(|ui| {
        if let Some(fit) = widgets::dropdown(ui, "fit", 100.0, Some(&fit), &options) {
            asked.paint = Some(Paint::Image {
                asset: asset.to_owned(),
                fit,
                opacity,
            });
        }
        let now = Some(f64::from(opacity) * 100.0);
        if let Some(percent) = widgets::number(ui, "", "Opacity", 80.0, now, Range::PERCENT) {
            asked.paint = Some(Paint::Image {
                asset: asset.to_owned(),
                fit,
                opacity: (percent / 100.0) as f32,
            });
        }
    });
    if ui.button("Replace image").clicked() {
        asked.image = true;
    }
}

/// Follows the pointer across an area, as fractions of it.
fn track(ui: &Ui, area: Area, id: Id) -> Option<Vec2> {
    let response = ui.interact(area, id, Sense::click_and_drag());
    let at = response.interact_pointer_pos()?;
    let place = (at - area.min) / area.size();
    Some(place.clamp(Vec2::ZERO, Vec2::splat(1.0)))
}

fn knob(ui: &Ui, at: Pos2, fill: Color32) {
    ui.painter()
        .circle(at, 6.5, fill, Stroke::new(2.0, Color32::WHITE));
    ui.painter()
        .circle_stroke(at, 8.0, Stroke::new(1.0, Color32::from_black_alpha(120)));
}

fn slider(
    ui: &mut Ui,
    name: &str,
    stops: &[(f32, Color32)],
    at: f32,
    fill: Color32,
) -> Option<f32> {
    let (area, _) = ui.allocate_exact_size(vec2(WIDTH, 16.0), Sense::hover());
    let bar = area.shrink2(vec2(0.0, 3.0));
    band(ui, bar, stops);
    knob(
        ui,
        pos2(bar.left() + bar.width() * at, bar.center().y),
        fill,
    );
    track(ui, area, ui.scope_id().with(name)).map(|place| place.x)
}

/// The color field with hue, opacity and a hex value.
fn picker(ui: &mut Ui, color: Color) -> Option<Color> {
    // Black and grey have no hue, so the last one is remembered while the color stays the same.
    let memory = ui.scope_id().with("hsva");
    let [red, green, blue, alpha] = color.0;
    let mut now = ui
        .data(|data| data.get_temp::<([u8; 4], Hsva)>(memory))
        .filter(|(known, _)| *known == color.0)
        .map_or_else(
            || Hsva::from_srgba_unmultiplied([red, green, blue, alpha]),
            |(_, hsva)| hsva,
        );
    let before = now;
    let (area, _) = ui.allocate_exact_size(vec2(WIDTH, 150.0), Sense::hover());
    let hue = hue_only(now.h);
    let white = Color32::WHITE;
    let (clear, black) = (Color32::TRANSPARENT, Color32::BLACK);
    ui.painter().add(quad(area, [white, hue, hue, white]));
    ui.painter().add(quad(area, [clear, clear, black, black]));
    if let Some(place) = track(ui, area, ui.scope_id().with("shade")) {
        (now.s, now.v) = (place.x, 1.0 - place.y);
    }
    let at = area.min + vec2(now.s, 1.0 - now.v) * area.size();
    knob(ui, at, Hsva { a: 1.0, ..now }.into());
    let rainbow: Vec<(f32, Color32)> = (0..=6_u8)
        .map(|step| f32::from(step) / 6.0)
        .map(|hue| (hue, hue_only(hue)))
        .collect();
    if let Some(hue) = slider(ui, "hue", &rainbow, now.h, hue_only(now.h)) {
        // A full turn is red again, which would throw the knob back to the start.
        now.h = hue.min(0.9999);
    }
    let solid: Color32 = Hsva { a: 1.0, ..now }.into();
    let fade = [(0.0, clear), (1.0, solid)];
    if let Some(alpha) = slider(ui, "opacity", &fade, now.a, solid) {
        now.a = alpha;
    }
    let mut picked = (now != before).then(|| {
        let color = Color(now.to_srgba_unmultiplied());
        ui.data_mut(|data| data.insert_temp(memory, (color.0, now)));
        color
    });
    ui.horizontal(|ui| {
        if let Some(typed) = hex(ui, color, 100.0) {
            picked = Some(typed);
        }
        let percent = Some((f64::from(alpha) / 255.0 * 100.0).round());
        if let Some(percent) = widgets::number(ui, "", "Opacity", 72.0, percent, Range::PERCENT) {
            picked = Some(Color([red, green, blue, (percent * 2.55).round() as u8]));
        }
    });
    picked.filter(|picked| *picked != color)
}

/// A hex field. Keeps the color's own opacity unless eight digits are typed.
pub fn hex(ui: &mut Ui, color: Color, width: f32) -> Option<Color> {
    let id = ui.scope_id().with("hex");
    let [red, green, blue, alpha] = color.0;
    let shown = format!("{red:02X}{green:02X}{blue:02X}");
    let mut text = ui
        .data(|data| data.get_temp::<String>(id))
        .unwrap_or_else(|| shown.clone());
    let response = ui.add_sized(
        vec2(width, 26.0),
        TextEdit::singleline(&mut text)
            .prefix(RichText::new("#").color(theme::FAINT))
            .char_limit(9)
            .align(eframe::egui::Align2::LEFT_CENTER),
    );
    if response.has_focus() {
        ui.data_mut(|data| data.insert_temp(id, text.clone()));
        return None;
    }
    if !response.lost_focus() {
        return None;
    }
    ui.data_mut(|data| data.remove::<String>(id));
    let typed = Color::parse(&text)?;
    let full = text.trim().trim_start_matches('#').len() == 8;
    let typed = if full {
        typed
    } else {
        Color([typed.0[0], typed.0[1], typed.0[2], alpha])
    };
    (typed != color).then_some(typed)
}

/// Gradient direction in degrees: 0 runs left to right, 90 top to bottom.
fn angle(from: [f64; 2], to: [f64; 2]) -> f64 {
    let degrees = (to[1] - from[1]).atan2(to[0] - from[0]).to_degrees();
    degrees.round().rem_euclid(360.0)
}

/// End points that reach the box's corners at any angle.
fn along(degrees: f64) -> ([f64; 2], [f64; 2]) {
    let (sine, cosine) = degrees.to_radians().sin_cos();
    let half = f64::midpoint(sine.abs(), cosine.abs());
    let tidy = |value: f64| (value * 1e4).round() / 1e4;
    (
        [tidy(0.5 - cosine * half), tidy(0.5 - sine * half)],
        [tidy(0.5 + cosine * half), tidy(0.5 + sine * half)],
    )
}

fn blended(stops: &[Stop], at: f32) -> Color {
    let mut sorted = stops.to_vec();
    sorted.sort_by(|a, b| a.at.total_cmp(&b.at));
    let after = sorted.iter().find(|stop| stop.at >= at);
    let before = sorted.iter().rev().find(|stop| stop.at <= at);
    match (before, after) {
        (Some(a), Some(b)) if b.at > a.at => {
            let t = (at - a.at) / (b.at - a.at);
            Color(std::array::from_fn(|channel| {
                let (low, high) = (f32::from(a.color.0[channel]), f32::from(b.color.0[channel]));
                (high - low).mul_add(t, low).round() as u8
            }))
        }
        (Some(stop), _) | (_, Some(stop)) => stop.color,
        _ => Color::BLACK,
    }
}

/// Where a gradient runs: its angle, or how far it reaches.
fn course(ui: &mut Ui, paint: &mut Paint) {
    match paint {
        Paint::Linear { from, to, .. } => {
            let now = Some(angle(*from, *to));
            if let Some(degrees) =
                widgets::number(ui, "Angle ", "Angle", 110.0, now, Range::DEGREES)
            {
                (*from, *to) = along(degrees);
            }
        }
        Paint::Radial { radius, .. } => {
            let now = Some(*radius * 100.0);
            let range = Range {
                least: 1.0,
                most: 400.0,
                ..Range::PERCENT
            };
            if let Some(size) = widgets::number(ui, "Radius ", "Radius", 110.0, now, range) {
                *radius = size / 100.0;
            }
        }
        _ => {}
    }
}

fn gradient(ui: &mut Ui, paint: &Paint) -> Option<Paint> {
    let mut paint = paint.clone();
    let before = paint.clone();
    let chosen = ui.scope_id().with("stop");
    let (Paint::Linear { stops, .. } | Paint::Radial { stops, .. }) = &mut paint else {
        return None;
    };
    let mut picked = ui
        .data(|data| data.get_temp::<usize>(chosen))
        .unwrap_or_default()
        .min(stops.len().saturating_sub(1));
    let (area, _) = ui.allocate_exact_size(vec2(WIDTH, 24.0), Sense::hover());
    let bar = area.shrink2(vec2(6.0, 5.0));
    band(ui, bar, &bands(stops));
    let response = ui.interact(area, ui.scope_id().with("bar"), Sense::click_and_drag());
    let place = |at: Pos2| ((at.x - bar.left()) / bar.width()).clamp(0.0, 1.0);
    let pressed = ui.input(|input| input.pointer.primary_pressed()) && response.contains_pointer();
    if let Some(at) = response.interact_pointer_pos() {
        let at = place(at);
        if pressed {
            let near = (0..stops.len())
                .filter(|index| (stops[*index].at - at).abs() * bar.width() < 9.0)
                .min_by(|a, b| {
                    let off = |index: usize| (stops[index].at - at).abs();
                    off(*a).total_cmp(&off(*b))
                });
            picked = near.unwrap_or_else(|| {
                let color = blended(stops, at);
                stops.push(Stop { at, color });
                stops.len() - 1
            });
        } else if response.dragged()
            && let Some(stop) = stops.get_mut(picked)
        {
            stop.at = at;
        }
    }
    for (index, stop) in stops.iter().enumerate() {
        let at = pos2(bar.left() + bar.width() * stop.at, bar.center().y);
        knob(
            ui,
            at,
            shade(Color([
                stop.color.0[0],
                stop.color.0[1],
                stop.color.0[2],
                255,
            ])),
        );
        if index == picked {
            ui.painter()
                .circle_stroke(at, 8.5, Stroke::new(2.0, theme::ACCENT));
        }
    }
    let enough = stops.len() > 2;
    let removed = ui
        .horizontal(|ui| {
            if let Some(stop) = stops.get_mut(picked) {
                let now = Some(f64::from(stop.at) * 100.0);
                if let Some(at) = widgets::number(ui, "At ", "Position", 84.0, now, Range::PERCENT)
                {
                    stop.at = (at / 100.0) as f32;
                }
            }
            ui.add_enabled_ui(enough, |ui| {
                widgets::icon_button(ui, icon::MINUS, "Remove color", false).clicked()
            })
            .inner
        })
        .inner;
    if removed && enough {
        stops.remove(picked);
        picked = picked.saturating_sub(1);
    }
    ui.data_mut(|data| data.insert_temp(chosen, picked));
    if let Some(stop) = stops.get_mut(picked)
        && let Some(color) = ui.push_id(picked, |ui| picker(ui, stop.color)).inner
    {
        stop.color = color;
    }
    course(ui, &mut paint);
    (paint != before).then_some(paint)
}

#[cfg(test)]
mod tests {
    use super::{along, angle};

    #[test]
    fn angles_round_trip() {
        for degrees in [0.0, 45.0, 90.0, 135.0, 270.0, 359.0] {
            let (from, to) = along(degrees);
            assert!((angle(from, to) - degrees).abs() < 1.0);
        }
        assert_eq!(along(90.0), ([0.5, 0.0], [0.5, 1.0]));
    }
}
