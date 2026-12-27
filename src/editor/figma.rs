//! Asks for a Figma file, then brings it in on a background thread.

use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread;

use eframe::egui::{
    Align, Button, Context, Frame, Id, Key, Layout, Modal, ScrollArea, Spinner, TextEdit, Ui, vec2,
};

use super::{files, theme, widgets};
use crate::document::Problem;
use crate::import::figma::{self, Imported};

const WIDTH: f32 = 400.0;

enum News {
    Progress(String),
    Done(Box<Result<Imported, Problem>>),
}

/// The token lives here and nowhere else, so closing the dialog forgets it.
#[derive(Default)]
pub struct Dialog {
    link: String,
    token: String,
    progress: String,
    problem: Option<String>,
    news: Option<Receiver<News>>,
    seen: bool,
}

pub enum Outcome {
    Closed,
    Imported(Box<Imported>),
}

impl Dialog {
    pub fn show(&mut self, ctx: &Context) -> Option<Outcome> {
        if let Some(imported) = self.listen() {
            return Some(Outcome::Imported(Box::new(imported)));
        }
        let modal = Modal::new(Id::unique("figma"))
            .frame(card())
            .show(ctx, |ui| {
                ui.set_width(WIDTH);
                ui.label(theme::title("Import from Figma", 16.0));
                ui.add_space(12.0);
                let busy = self.news.is_some();
                ui.add_enabled_ui(!busy, |ui| self.fields(ui));
                ui.add_space(12.0);
                if busy {
                    ui.horizontal(|ui| {
                        ui.add(Spinner::new().size(14.0));
                        ui.label(&self.progress);
                    });
                } else if let Some(problem) = &self.problem {
                    ui.colored_label(theme::DANGER, problem);
                }
                ui.add_space(4.0);
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    let ready =
                        !busy && !self.link.trim().is_empty() && !self.token.trim().is_empty();
                    let go =
                        ui.add_enabled_ui(ready, |ui| widgets::primary(ui, "Import").clicked());
                    let enter = ready && ui.input(|input| input.key_pressed(Key::Enter));
                    if go.inner || enter {
                        self.start(ctx);
                    }
                    quiet(ui, "Cancel")
                })
                .inner
            });
        (modal.inner || modal.should_close()).then_some(Outcome::Closed)
    }

    fn fields(&mut self, ui: &mut Ui) {
        let field = |ui: &mut Ui, label: &str, text: &mut String, hidden: bool| {
            let label = ui.label(label);
            let edit = TextEdit::singleline(text)
                .password(hidden)
                .desired_width(f32::INFINITY)
                .margin(vec2(8.0, 7.0));
            let edit = ui.add(edit).labelled_by(label.id);
            ui.add_space(8.0);
            edit
        };
        let link = field(ui, "File link", &mut self.link, false);
        if !std::mem::replace(&mut self.seen, true) {
            link.request_focus();
        }
        field(ui, "Access token", &mut self.token, true);
        ui.weak(
            "Made in Figma's security settings, with file content access. Newton never saves it.",
        );
    }

    fn start(&mut self, ctx: &Context) {
        if figma::file_key(&self.link).is_none() {
            self.problem = Some("That doesn't look like a link to a Figma file".to_owned());
            return;
        }
        let (send, news) = channel();
        let (link, token, ctx) = (self.link.clone(), self.token.clone(), ctx.clone());
        let work = move || {
            // Closing the dialog drops the receiver; the finished download still gets kept.
            let tell = |news| {
                let _ = send.send(news);
                ctx.request_repaint();
            };
            let progress = |text: &str| tell(News::Progress(text.to_owned()));
            let result = figma::fetch(&link, &token, &files::figma_folder(), &progress);
            tell(News::Done(Box::new(result)));
        };
        match thread::Builder::new().stack_size(figma::STACK).spawn(work) {
            Ok(_) => {
                self.problem = None;
                "Starting".clone_into(&mut self.progress);
                self.news = Some(news);
            }
            Err(e) => self.problem = Some(format!("The import couldn't start: {e}")),
        }
    }

    fn listen(&mut self) -> Option<Imported> {
        loop {
            match self.news.as_ref()?.try_recv() {
                Ok(News::Progress(text)) => self.progress = text,
                Ok(News::Done(result)) => {
                    self.news = None;
                    match *result {
                        Ok(imported) => return Some(imported),
                        Err(Problem(reason)) => self.problem = Some(capitalized(&reason)),
                    }
                }
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => {
                    self.news = None;
                    self.problem = Some("The import stopped unexpectedly".to_owned());
                }
            }
        }
    }
}

/// What the import had to change. Returns false once dismissed.
pub fn notes(ctx: &Context, notes: &[String]) -> bool {
    let modal = Modal::new(Id::unique("figma notes"))
        .frame(card())
        .show(ctx, |ui| {
            ui.set_width(WIDTH);
            ui.label(theme::title("Imported with changes", 16.0));
            ui.add_space(12.0);
            ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                // Keeps the floating scroll bar off the text.
                ui.set_max_width(WIDTH - 16.0);
                for note in notes {
                    ui.label(note);
                }
            });
            ui.add_space(12.0);
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                widgets::primary(ui, "Done").clicked()
            })
            .inner
        });
    !(modal.inner || modal.should_close())
}

fn card() -> Frame {
    Frame::new()
        .fill(theme::PANEL)
        .corner_radius(12)
        .inner_margin(20)
}

fn quiet(ui: &mut Ui, text: &str) -> bool {
    let button = Button::new(text)
        .fill(theme::RAISED)
        .min_size(vec2(72.0, 28.0));
    ui.add(button).clicked()
}

fn capitalized(text: &str) -> String {
    let mut letters = text.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}
