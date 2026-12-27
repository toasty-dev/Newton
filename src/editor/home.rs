//! The screen shown when no design is open.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui::{
    Align, Align2, Button, CentralPanel, ColorImage, Context, FontId, Frame, Image, Layout, Rect,
    Response, Role, ScrollArea, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, Vec2,
    WidgetInfo, pos2, vec2,
};

use super::layers::truncated;
use super::top::SCREENS;
use super::{files, theme, widgets};
use crate::document::Problem;
use crate::starters::{STARTERS, Starter};

const WIDEST: f32 = 1040.0;
const GAP: f32 = 16.0;

#[derive(Default)]
pub struct Home {
    pub problem: Option<String>,
    /// Read when first shown after a refresh.
    recent: Option<Vec<Recent>>,
    /// Pictures of the starter designs, loaded once.
    starters: Vec<Option<TextureHandle>>,
}

pub enum Choice {
    New(Option<(&'static str, f64, f64)>),
    Open(PathBuf),
    Browse,
    Figma,
    Starter(&'static Starter),
}

struct Recent {
    path: PathBuf,
    name: String,
    when: String,
    preview: Option<TextureHandle>,
}

impl Home {
    pub fn refresh(&mut self) {
        self.recent = None;
    }

    pub fn show(&mut self, ui: &mut Ui) -> Option<Choice> {
        CentralPanel::default()
            .frame(Frame::new().fill(theme::BACKDROP))
            .show(ui, |ui| {
                ScrollArea::vertical()
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        let width = (ui.available_width() - 64.0).min(WIDEST);
                        let side = (ui.available_width() - width) / 2.0;
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            ui.add_space(side);
                            ui.vertical(|ui| {
                                ui.set_width(width);
                                ui.spacing_mut().item_spacing = vec2(GAP, GAP);
                                self.content(ui)
                            })
                            .inner
                        })
                        .inner
                    })
                    .inner
            })
            .inner
    }

    fn content(&mut self, ui: &mut Ui) -> Option<Choice> {
        let mut choice = None;
        ui.add_space(24.0);
        self.warning(ui);
        ui.horizontal(|ui| {
            ui.label(theme::title("Newton", 28.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if widgets::primary(ui, "New design").clicked() {
                    choice = Some(Choice::New(None));
                }
                let open = Button::new("Open")
                    .fill(theme::RAISED)
                    .min_size(vec2(72.0, 28.0));
                if ui.add(open).clicked() {
                    choice = Some(Choice::Browse);
                }
                let figma = Button::new("Import from Figma")
                    .fill(theme::RAISED)
                    .min_size(vec2(0.0, 28.0));
                if ui.add(figma).clicked() {
                    choice = Some(Choice::Figma);
                }
            });
        });
        ui.add_space(16.0);
        ui.label(theme::title("Start with a screen", 14.0));
        ui.horizontal_wrapped(|ui| {
            for (name, _, width, height) in SCREENS {
                if screen(ui, name, width, height).clicked() {
                    choice = Some(Choice::New(Some((name, width, height))));
                }
            }
        });
        let opened = self.recents(ui);
        let started = self.starters(ui);
        ui.add_space(24.0);
        choice.or(started).or(opened)
    }

    fn warning(&mut self, ui: &mut Ui) {
        let Some(problem) = &self.problem else { return };
        let mut close = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.colored_label(theme::DANGER, problem);
            close = widgets::icon_button(ui, theme::icon::CLOSE, "Dismiss", false).clicked();
        });
        if close {
            self.problem = None;
        }
    }

    fn starters(&mut self, ui: &mut Ui) -> Option<Choice> {
        if self.starters.is_empty() {
            let ctx = ui.ctx();
            self.starters = STARTERS
                .iter()
                .map(|starter| {
                    let picture = image::load_from_memory(starter.preview).ok()?;
                    Some(texture(ctx, starter.name, &picture))
                })
                .collect();
        }
        ui.add_space(16.0);
        ui.label(theme::title("Start with a design", 14.0));
        let width = ((ui.available_width() - 2.0 * GAP) / 3.0).floor();
        let mut choice = None;
        ui.horizontal(|ui| {
            for (starter, preview) in STARTERS.iter().zip(&self.starters) {
                if card(ui, starter.name, starter.detail, preview.as_ref(), width).clicked() {
                    choice = Some(Choice::Starter(starter));
                }
            }
        });
        choice
    }

    fn recents(&mut self, ui: &mut Ui) -> Option<Choice> {
        let recent = self.recent.get_or_insert_with(|| load(ui.ctx()));
        if recent.is_empty() {
            return None;
        }
        ui.add_space(16.0);
        ui.label(theme::title("Recent", 14.0));
        let width = ui.available_width();
        let columns = ((width + GAP) / (220.0 + GAP)).floor().max(1.0);
        let card_width = ((width - GAP * (columns - 1.0)) / columns).floor();
        let mut choice = None;
        let mut removed = None;
        ui.horizontal_wrapped(|ui| {
            for entry in recent.iter() {
                let response = card(
                    ui,
                    &entry.name,
                    &entry.when,
                    entry.preview.as_ref(),
                    card_width,
                );
                if response.clicked() {
                    choice = Some(Choice::Open(entry.path.clone()));
                }
                response.context_menu(|ui| {
                    if ui.button("Remove from recent").clicked() {
                        removed = Some(entry.path.clone());
                        ui.close();
                    }
                });
            }
        });
        if let Some(path) = removed {
            if let Err(Problem(reason)) = files::forget(&path) {
                self.problem = Some(reason);
            }
            self.refresh();
        }
        choice
    }
}

fn load(ctx: &Context) -> Vec<Recent> {
    let now = SystemTime::now();
    files::recent()
        .into_iter()
        .map(|path| Recent {
            name: path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default(),
            when: std::fs::metadata(&path)
                .and_then(|data| data.modified())
                .map_or_else(|_| String::new(), |then| date(day(then), day(now))),
            preview: preview(ctx, &path),
            path,
        })
        .collect()
}

fn preview(ctx: &Context, path: &Path) -> Option<TextureHandle> {
    // A missing or damaged preview only means a plain card.
    let picture = image::open(files::preview_path(path)).ok()?;
    Some(texture(ctx, &path.to_string_lossy(), &picture))
}

fn texture(ctx: &Context, name: &str, picture: &image::DynamicImage) -> TextureHandle {
    let picture = picture.to_rgba8();
    let size = [picture.width() as usize, picture.height() as usize];
    let pixels = ColorImage::from_rgba_unmultiplied(size, picture.as_raw());
    ctx.load_texture(name, pixels, TextureOptions::LINEAR)
}

/// Days since 1970.
// shortcut: days are counted in UTC, since std has no time zones; add one if dates look off.
fn day(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |since| (since.as_secs() / 86_400).cast_signed())
}

fn date(then: i64, today: i64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    match today - then {
        0 => return "Today".to_owned(),
        1 => return "Yesterday".to_owned(),
        _ => {}
    }
    // Howard Hinnant's civil_from_days, with years starting in March.
    let shifted = then + 719_468;
    let era = shifted.div_euclid(146_097);
    let of_era = shifted.rem_euclid(146_097);
    let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let march_month = (5 * of_year + 2) / 153;
    let day = of_year - (153 * march_month + 2) / 5 + 1;
    let month = (march_month + 2) % 12;
    let year = year_of_era + era * 400 + i64::from(month < 2);
    format!("{day} {} {year}", MONTHS[month as usize])
}

/// A clickable, rounded tile.
fn tile(ui: &mut Ui, size: Vec2, name: &str) -> (Rect, Response) {
    let (area, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
    let fill = if response.hovered() {
        theme::RAISED
    } else {
        theme::PANEL
    };
    ui.painter().rect_filled(area, 10, fill);
    if response.has_focus() {
        let ring = Stroke::new(1.0, theme::ACCENT);
        ui.painter().rect_stroke(area, 10, ring, StrokeKind::Inside);
    }
    (area, response)
}

/// Two lines at the bottom of a tile.
fn caption(ui: &Ui, area: Rect, name: &str, detail: &str) {
    let width = area.width() - 24.0;
    let lines = [
        (name, theme::strong(12.5), theme::TEXT, 34.0),
        (detail, FontId::proportional(11.5), theme::MUTED, 17.0),
    ];
    for (text, font, color, up) in lines {
        let at = pos2(area.left() + 12.0, area.bottom() - up);
        truncated(
            ui.painter(),
            at,
            Align2::LEFT_CENTER,
            text,
            font,
            color,
            width,
        );
    }
}

fn screen(ui: &mut Ui, name: &str, width: f64, height: f64) -> Response {
    let size = vec2(((WIDEST - 5.0 * GAP) / 6.0).floor(), 166.0);
    let (area, response) = tile(ui, size, name);
    let scale = (104.0 / width).min(84.0 / height);
    // The watch is tiny in real life too, but its outline still has to read.
    let scale = if width < 300.0 { scale * 0.6 } else { scale };
    let outline = Rect::from_center_size(
        pos2(area.center().x, area.top() + 60.0),
        vec2((width * scale) as f32, (height * scale) as f32),
    );
    let line = Stroke::new(1.5, theme::MUTED);
    ui.painter()
        .rect_stroke(outline, 5, line, StrokeKind::Inside);
    caption(ui, area, name, &format!("{width} × {height}"));
    response
}

fn card(
    ui: &mut Ui,
    name: &str,
    detail: &str,
    preview: Option<&TextureHandle>,
    width: f32,
) -> Response {
    let picture_height = (width * 0.64).round();
    let (area, response) = tile(ui, vec2(width, picture_height + 50.0), name);
    let picture = Rect::from_min_size(area.min, vec2(width, picture_height)).shrink(6.0);
    ui.painter()
        .rect_filled(picture, theme::ROUND, theme::FIELD);
    if let Some(texture) = preview {
        // Crop the longer side so the picture fills the frame without stretching.
        let have = texture.resolution_vec2();
        let spare = picture.size() / (have * (picture.size() / have).max_elem());
        let uv = Rect::from_center_size(pos2(0.5, 0.5), spare);
        Image::from_texture(texture)
            .uv(uv)
            .corner_radius(theme::ROUND)
            .paint_at(ui, picture);
    } else {
        ui.painter().text(
            picture.center(),
            Align2::CENTER_CENTER,
            theme::icon::FILE,
            theme::icon_font(24.0),
            theme::FAINT,
        );
    }
    caption(ui, area, name, detail);
    response
}

#[cfg(test)]
mod tests {
    use super::date;

    #[test]
    fn dates() {
        assert_eq!(date(100, 100), "Today");
        assert_eq!(date(99, 100), "Yesterday");
        assert_eq!(date(0, 100), "1 Jan 1970");
        assert_eq!(date(11_016, 30_000), "29 Feb 2000");
        assert_eq!(date(20_799, 30_000), "12 Dec 2026");
    }
}
