//! The window: a home screen, or one open design.

mod commands;
mod design;
mod figma;
mod files;
mod home;
mod layers;
mod library;
mod paint;
mod pen;
mod pick;
mod picture;
mod play;
mod prototype;
mod snap;
mod stage;
mod state;
mod theme;
mod top;
mod widgets;
mod write;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use eframe::egui::{self, Align2, CentralPanel, Context, Event, Frame, Margin, Panel, Ui, vec2};
use eframe::egui_wgpu::RenderState;
use vello_gpu::kurbo::Point;

use crate::document::file::{self, EXTENSION};
use crate::document::{Document, Kind, Node, NodeId, Paint, Problem, problem};
use crate::import;
use crate::import::figma::Imported;
use crate::mcp::live::{self, Door};
use crate::mcp::workspace::Workspace;
use commands::Command;
use picture::Picture;
use state::{Library, Mode, Request, State, Tool};

const AUTOSAVE: f64 = 1.0;
const IMAGES: [&str; 5] = ["png", "jpg", "jpeg", "webp", "gif"];
const PASTED: &str = "newton-selection";

/// What a dialog or background job came back with.
enum Finished {
    Open(PathBuf),
    SaveAs(PathBuf),
    Image(PathBuf),
    Fill(PathBuf, usize),
    Svg(PathBuf),
    Export {
        path: PathBuf,
        scale: f64,
        svg: bool,
    },
}

/// The design currently open.
struct Desk {
    workspace: Arc<Mutex<Workspace>>,
    state: State,
    picture: Picture,
    /// Keeps agents able to connect.
    _door: Option<Door>,
    /// When the document last changed, and at which revision.
    touched: (u64, f64),
    saving: Option<JoinHandle<Result<Arc<Document>, Problem>>>,
    play: Option<play::Play>,
}

pub struct App {
    render: RenderState,
    desk: Option<Desk>,
    home: home::Home,
    figma: Option<figma::Dialog>,
    /// What the last import had to change, until dismissed.
    notes: Vec<String>,
    finished: (Sender<Finished>, Receiver<Finished>),
}

pub fn run(path: Option<PathBuf>) -> Result<(), Problem> {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../../assets/newton.png"))
        .map_err(|e| Problem(format!("the icon is damaged: {e}")))?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_icon(icon)
            .with_title("Newton")
            .with_app_id("newton")
            .with_inner_size([1440.0, 900.0])
            .with_min_inner_size([900.0, 560.0]),
        ..eframe::NativeOptions::default()
    };
    eframe::run_native(
        "Newton",
        options,
        Box::new(move |context| Ok(Box::new(App::new(context, path.as_deref())?))),
    )
    .map_err(|e| Problem(format!("the window couldn't open: {e}")))
}

fn lock(workspace: &Mutex<Workspace>) -> MutexGuard<'_, Workspace> {
    workspace.lock().unwrap_or_else(PoisonError::into_inner)
}

impl App {
    pub fn new(
        context: &eframe::CreationContext<'_>,
        path: Option<&Path>,
    ) -> Result<Self, Problem> {
        theme::apply(&context.egui_ctx);
        let render = context
            .wgpu_render_state
            .clone()
            .ok_or_else(|| Problem("Newton needs a graphics card it can draw with".to_owned()))?;
        let mut app = Self {
            render,
            desk: None,
            home: home::Home::default(),
            figma: None,
            notes: Vec::new(),
            finished: channel(),
        };
        if let Some(path) = path {
            app.open(&context.egui_ctx, path);
        }
        Ok(app)
    }

    /// The open design, for driving the editor from outside.
    pub fn workspace(&self) -> Option<Arc<Mutex<Workspace>>> {
        self.desk.as_ref().map(|desk| Arc::clone(&desk.workspace))
    }

    /// Where a point of the page is in the window.
    pub fn to_screen(&self, x: f64, y: f64) -> egui::Pos2 {
        self.desk.as_ref().map_or(egui::Pos2::ZERO, |desk| {
            desk.state.view.to_screen(Point::new(x, y))
        })
    }

    pub fn start(&mut self, ctx: &Context, workspace: Workspace) {
        self.leave(ctx);
        let picture = Picture::new(&self.render);
        let workspace = Arc::new(Mutex::new(workspace));
        let again = ctx.clone();
        let door = live::listen(&workspace, picture.gpu().clone(), move || {
            again.request_repaint();
        });
        let mut state = State::default();
        let revision = lock(&workspace).session.revision();
        let door = state.attempt(door);
        self.desk = Some(Desk {
            workspace,
            state,
            picture,
            _door: door,
            touched: (revision, 0.0),
            saving: None,
            play: None,
        });
    }

    fn open(&mut self, ctx: &Context, path: &Path) {
        // Reopening the same file would fail on its own lock.
        let already = self.desk.as_ref().is_some_and(|desk| {
            lock(&desk.workspace)
                .path
                .as_deref()
                .is_some_and(|open| open.canonicalize().ok() == path.canonicalize().ok())
        });
        if already {
            return;
        }
        match Workspace::open(path) {
            Ok(workspace) => {
                self.start(ctx, workspace);
                if let Err(Problem(reason)) = files::remember(path) {
                    eprintln!("newton: {reason}");
                }
            }
            Err(Problem(reason)) => match &mut self.desk {
                Some(desk) => {
                    desk.state.attempt::<()>(Err(Problem(reason)));
                }
                None => self.home.problem = Some(reason),
            },
        }
    }

    /// Saves and closes the open design. Stays open when saving fails.
    fn leave(&mut self, ctx: &Context) -> bool {
        let Some(desk) = &mut self.desk else {
            return true;
        };
        // Undo can't bring an image back after this, so nothing needs the unused ones.
        let _ = lock(&desk.workspace).session.edit(|document| {
            document.forget_unused_assets();
            Ok(())
        });
        let saved = desk.save_now();
        if desk.state.attempt(saved).is_none() {
            ctx.request_repaint();
            return false;
        }
        store_preview(&mut lock(&desk.workspace), &mut desk.picture);
        self.desk = None;
        self.home.refresh();
        true
    }

    fn requests(&mut self, ctx: &Context) {
        let requests = self
            .desk
            .as_mut()
            .map(|desk| std::mem::take(&mut desk.state.requests))
            .unwrap_or_default();
        for request in requests {
            match request {
                Request::Home => {
                    self.leave(ctx);
                }
                Request::PickFile => self.ask(ctx, Dialog::Open),
                Request::SaveAs => self.ask(ctx, Dialog::SaveAs),
                Request::PlaceImage => self.ask(ctx, Dialog::Image),
                Request::FillImage(index) => self.ask(ctx, Dialog::Fill(index)),
                Request::ImportSvg => self.ask(ctx, Dialog::Svg),
                Request::Export { scale, svg } => self.ask(ctx, Dialog::Export { scale, svg }),
                Request::Save => {
                    if let Some(desk) = &mut self.desk {
                        let saved = desk.save_now();
                        if desk.state.attempt(saved).is_some() {
                            desk.state.say("Saved");
                        }
                    }
                }
                Request::Play => {
                    if let Some(desk) = &mut self.desk {
                        let started = play::Play::start(&self.render, &lock(&desk.workspace), ctx);
                        desk.play = desk.state.attempt(started);
                    }
                }
            }
        }
        while let Ok(finished) = self.finished.1.try_recv() {
            self.accept(ctx, finished);
        }
    }

    fn accept(&mut self, ctx: &Context, finished: Finished) {
        if let Finished::Open(path) = finished {
            return self.open(ctx, &path);
        }
        let Some(desk) = &mut self.desk else { return };
        let result = accept(
            &mut lock(&desk.workspace),
            &mut desk.state,
            &mut desk.picture,
            finished,
        );
        if let Some(Some(message)) = desk.state.attempt(result) {
            desk.state.say(message);
        }
    }

    /// Dialogs run on their own thread, so the window keeps drawing behind them.
    fn ask(&self, ctx: &Context, dialog: Dialog) {
        let (send, ctx) = (self.finished.0.clone(), ctx.clone());
        let name = self
            .desk
            .as_ref()
            .map_or_else(String::new, |desk| lock(&desk.workspace).name());
        std::thread::spawn(move || {
            if let Some(finished) = dialog.show(&name) {
                // Nothing is left to tell once the app has closed.
                let _ = send.send(finished);
                ctx.request_repaint();
            }
        });
    }
}

#[derive(Clone, Copy)]
enum Dialog {
    Open,
    SaveAs,
    Image,
    Fill(usize),
    Svg,
    Export { scale: f64, svg: bool },
}

impl Dialog {
    fn show(self, name: &str) -> Option<Finished> {
        let files = rfd::FileDialog::new();
        let designs = || rfd::FileDialog::new().set_directory(files::designs_folder());
        match self {
            Self::Open => designs()
                .add_filter("Newton design", &[EXTENSION])
                .pick_file()
                .map(Finished::Open),
            Self::SaveAs => designs()
                .add_filter("Newton design", &[EXTENSION])
                .set_file_name(format!("{name}.{EXTENSION}"))
                .save_file()
                .map(|path| Finished::SaveAs(with_extension(path, EXTENSION))),
            Self::Image => files
                .add_filter("Images", &IMAGES)
                .pick_file()
                .map(Finished::Image),
            Self::Fill(index) => files
                .add_filter("Images", &IMAGES)
                .pick_file()
                .map(|path| Finished::Fill(path, index)),
            Self::Svg => files
                .add_filter("SVG", &["svg"])
                .pick_file()
                .map(Finished::Svg),
            Self::Export { scale, svg } => {
                let kind = if svg { "svg" } else { "png" };
                files
                    .add_filter(kind.to_uppercase(), &[kind])
                    .set_file_name(format!("{name}.{kind}"))
                    .save_file()
                    .map(|path| Finished::Export {
                        path: with_extension(path, kind),
                        scale,
                        svg,
                    })
            }
        }
    }
}

fn with_extension(path: PathBuf, kind: &str) -> PathBuf {
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(kind))
    {
        return path;
    }
    let mut name = path.into_os_string();
    name.push(".");
    name.push(kind);
    PathBuf::from(name)
}

fn read(path: &Path) -> Result<Vec<u8>, Problem> {
    std::fs::read(path).map_err(|e| Problem(format!("can't read {}: {e}", path.display())))
}

impl Desk {
    fn save_now(&mut self) -> Result<(), Problem> {
        self.collect_save(true)?;
        let mut workspace = lock(&self.workspace);
        if workspace.is_saved() {
            return Ok(());
        }
        if workspace.path.is_some() {
            return workspace.save();
        }
        let path = files::free_path("Untitled")?;
        workspace.save_as(&path)?;
        drop(workspace);
        files::remember(&path)
    }

    /// Picks up a finished background save, waiting for it when asked to.
    fn collect_save(&mut self, wait: bool) -> Result<(), Problem> {
        let ready = self
            .saving
            .as_ref()
            .is_some_and(|saving| wait || saving.is_finished());
        if let Some(saving) = self.saving.take_if(|_| ready) {
            let written = saving
                .join()
                .unwrap_or_else(|_| problem("saving stopped unexpectedly"))?;
            lock(&self.workspace).mark_saved(written);
        }
        Ok(())
    }

    /// Writes changes a moment after they stop, away from the thread that draws.
    fn autosave(&mut self, ctx: &Context) {
        let now = ctx.input(|input| input.time);
        let collected = self.collect_save(false);
        if self.state.attempt(collected).is_none() {
            self.touched.1 = now;
        }
        let workspace = lock(&self.workspace);
        let revision = workspace.session.revision();
        if revision != self.touched.0 {
            self.touched = (revision, now);
        }
        if workspace.is_saved() || self.saving.is_some() {
            return;
        }
        let wait = self.touched.1 + AUTOSAVE - now;
        if wait > 0.0 {
            ctx.request_repaint_after(Duration::from_secs_f64(wait));
            return;
        }
        let Some(path) = workspace.path.clone() else {
            drop(workspace);
            let saved = self.save_now();
            self.touched.1 = now;
            self.state.attempt(saved);
            return;
        };
        let document = Arc::clone(workspace.session.document());
        drop(workspace);
        let ctx = ctx.clone();
        self.saving = Some(std::thread::spawn(move || {
            let written = file::save(&document, &path).map(|()| document);
            ctx.request_repaint();
            written
        }));
    }
}

fn store_preview(workspace: &mut Workspace, picture: &mut Picture) {
    let Some(path) = workspace.path.clone() else {
        return;
    };
    let document = Arc::clone(workspace.session.document());
    let page = document.node(document.pages[0]);
    let shown = page.and_then(|page| page.children.first().copied());
    let Some((id, area)) = shown.and_then(|id| Some((id, document.bounds(id)?))) else {
        return;
    };
    let scale = (560.0 / area.width().max(1.0)).min(2.0);
    let stored = picture
        .snapshot(&document, &mut workspace.session.text, &[id], scale)
        .and_then(|picture| files::store_preview(&path, &picture));
    if let Err(Problem(reason)) = stored {
        eprintln!("newton: {reason}");
    }
}

/// Acts on a dialog's answer. Returns what to tell the user, if anything.
fn accept(
    workspace: &mut Workspace,
    state: &mut State,
    picture: &mut Picture,
    finished: Finished,
) -> Result<Option<String>, Problem> {
    let middle = state.view.to_page(state.view.area.center());
    match finished {
        Finished::Open(_) => Ok(None),
        Finished::SaveAs(path) => {
            workspace.save_as(&path)?;
            files::remember(&path)?;
            Ok(Some("Saved".to_owned()))
        }
        Finished::Image(path) => {
            let name = path.file_stem().map(|s| s.to_string_lossy().into_owned());
            let id = place_image(workspace, read(&path)?, &name.unwrap_or_default(), middle)?;
            state.select(workspace, vec![id]);
            Ok(None)
        }
        Finished::Fill(path, index) => {
            let bytes = read(&path)?;
            let ids = workspace.selection.clone();
            workspace.session.edit(|document| {
                let asset = document.add_asset(bytes)?;
                ids.iter().try_for_each(|id| {
                    document.update(*id, |node| {
                        if let Some(fill) = node.fills.get_mut(index) {
                            *fill = Paint::Image {
                                asset: asset.clone(),
                                fit: crate::document::ImageFit::Fill,
                                opacity: 1.0,
                            };
                        }
                    })
                })
            })?;
            Ok(None)
        }
        Finished::Svg(path) => {
            let name = path.file_stem().map(|s| s.to_string_lossy().into_owned());
            let text = String::from_utf8(read(&path)?)
                .map_err(|_| Problem("this SVG isn't plain text".to_owned()))?;
            let id = place_svg(workspace, &text, &name.unwrap_or_default(), middle)?;
            state.select(workspace, vec![id]);
            Ok(None)
        }
        Finished::Export { path, scale, svg } => {
            let document = Arc::clone(workspace.session.document());
            let ids = if workspace.selection.is_empty() {
                vec![workspace.page]
            } else {
                document.outermost(&workspace.selection)
            };
            let text = &mut workspace.session.text;
            let bytes = if svg {
                crate::render::svg::export(&document, text, &ids)?.into_bytes()
            } else {
                let image = picture.snapshot(&document, text, &ids, scale)?;
                let mut bytes = std::io::Cursor::new(Vec::new());
                image
                    .write_to(&mut bytes, image::ImageFormat::Png)
                    .map_err(|e| Problem(format!("can't export: {e}")))?;
                bytes.into_inner()
            };
            file::write_safely(&path, &bytes)?;
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            Ok(Some(format!("Exported {name}")))
        }
    }
}

fn show(ui: &mut Ui, workspace: &mut Workspace, state: &mut State, picture: &mut Picture) {
    workspace.tidy();
    state.hovered = None;
    commands::keyboard(ui.ctx(), state, workspace);
    clipboard(ui.ctx(), state, workspace);
    let bar = Frame::new()
        .fill(theme::PANEL)
        .inner_margin(Margin::symmetric(8, 6));
    Panel::top("top")
        .exact_size(44.0)
        .frame(bar)
        .show(ui, |ui| top::show(ui, state, workspace));
    Panel::left("tools")
        .exact_size(44.0)
        .resizable(false)
        .frame(Frame::new().fill(theme::PANEL).inner_margin(6))
        .show(ui, |ui| rail(ui, state));
    let side = Frame::new().fill(theme::PANEL);
    Panel::left("library")
        .default_size(236.0)
        .size_range(180.0..=420.0)
        .frame(side)
        .show(ui, |ui| {
            Frame::new()
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    let options = [
                        (Library::Layers, "Layers"),
                        (Library::Components, "Components"),
                    ];
                    widgets::tabs(ui, &mut state.library, &options);
                });
            match state.library {
                Library::Layers => layers::show(ui, state, workspace),
                Library::Components => library::show(ui, state, workspace),
            }
        });
    Panel::right("properties")
        .exact_size(268.0)
        .resizable(false)
        .frame(side)
        .show(ui, |ui| {
            Frame::new()
                .inner_margin(Margin::symmetric(14, 8))
                .show(ui, |ui| {
                    let options = [(Mode::Design, "Design"), (Mode::Prototype, "Prototype")];
                    widgets::tabs(ui, &mut state.mode, &options);
                });
            match state.mode {
                Mode::Design => design::show(ui, state, workspace),
                Mode::Prototype => prototype::show(ui, state, workspace),
            }
        });
    CentralPanel::no_frame().show(ui, |ui| canvas(ui, state, workspace, picture));
    previews(ui.ctx(), workspace, state, picture);
    notice(ui.ctx(), state);
    let busy = ui.input(|input| input.pointer.any_down() || !input.keys_down.is_empty());
    if !busy && !ui.ctx().text_edit_focused() && state.writing.is_none() {
        workspace.session.end_merge();
    }
}

/// Draws at most one outdated component picture a frame, so a full panel never stutters.
fn previews(ctx: &Context, workspace: &mut Workspace, state: &mut State, picture: &mut Picture) {
    let outdated = std::mem::take(&mut state.outdated);
    let Some(id) = outdated.first().copied() else {
        return;
    };
    if ctx.input(|input| input.pointer.any_down()) {
        return;
    }
    let document = Arc::clone(workspace.session.document());
    let revision = workspace.session.revision();
    let Some(area) = document.bounds(id) else {
        return;
    };
    let scale = (200.0 / area.width().max(1.0)).min(160.0 / area.height().max(1.0));
    let text = &mut workspace.session.text;
    let drawn = picture.snapshot(&document, text, &[id], scale.min(2.0));
    if let Some(drawn) = state.attempt(drawn) {
        let size = [drawn.width() as usize, drawn.height() as usize];
        let pixels = egui::ColorImage::from_rgba_unmultiplied(size, drawn.as_raw());
        let options = egui::TextureOptions::LINEAR;
        // Replacing the texture would blank it for a frame, since the old one is already queued.
        if let Some((shown, texture)) = state.previews.get_mut(&id) {
            texture.set(pixels, options);
            *shown = revision;
        } else {
            let texture = ctx.load_texture("component", pixels, options);
            state.previews.insert(id, (revision, texture));
        }
    }
    ctx.request_repaint();
}

fn canvas(ui: &Ui, state: &mut State, workspace: &mut Workspace, picture: &mut Picture) {
    let area = ui.max_rect();
    let response = stage::interact(ui, area, state, workspace);
    response.context_menu(|ui| {
        ui.set_min_width(200.0);
        let mut separate = false;
        for group in stage::MENU {
            let useful: Vec<Command> = group
                .iter()
                .copied()
                .filter(|command| command.applies(workspace))
                .collect();
            if separate && !useful.is_empty() {
                ui.separator();
            }
            separate |= !useful.is_empty();
            for command in useful {
                let button =
                    egui::Button::new(command.label()).shortcut_text(command.shortcut(ui.ctx()));
                if ui.add(button).clicked() {
                    command.run(state, workspace);
                    ui.close();
                }
            }
        }
    });
    let scale = f64::from(ui.ctx().pixels_per_point());
    let pixels = |side: f32| (f64::from(side) * scale).round() as u16;
    let size = (pixels(area.width()), pixels(area.height()));
    let view = state.view;
    let key = vec![
        workspace.session.revision(),
        u64::from(workspace.page.0),
        view.origin.x.to_bits(),
        view.origin.y.to_bits(),
        view.zoom.to_bits(),
        scale.to_bits(),
        u64::from(size.0),
        u64::from(size.1),
    ];
    let document = Arc::clone(workspace.session.document());
    let backdrop = picture::backdrop(&document, workspace.page);
    let page = workspace.page;
    let text = &mut workspace.session.text;
    let drawn = picture.refresh(key, size, backdrop, |painter| {
        painter.canvas.quick_text = true;
        picture::page(painter, &document, text, page, view.pixels(scale))
    });
    state.attempt(drawn.map_err(|e| Problem(e.0)));
    ui.painter().image(
        picture.texture,
        area,
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        egui::Color32::WHITE,
    );
    stage::overlay(ui, state, workspace);
}

fn rail(ui: &mut Ui, state: &mut State) {
    use theme::icon;
    ui.spacing_mut().item_spacing.y = 4.0;
    let families: [&[(Tool, char, &str)]; 8] = [
        &[
            (Tool::Select, icon::SELECT, "Select"),
            (Tool::Scale, icon::SCALE, "Scale"),
        ],
        &[(Tool::Hand, icon::HAND, "Move around")],
        &[
            (Tool::Frame, icon::FRAME, "Frame"),
            (Tool::Section, icon::SECTION, "Section"),
        ],
        &[(Tool::Rectangle, icon::RECTANGLE, "Rectangle")],
        &[(Tool::Ellipse, icon::ELLIPSE, "Ellipse")],
        &[(Tool::Line, icon::LINE, "Line")],
        &[(Tool::Pen, icon::PEN, "Pen")],
        &[
            (Tool::Text, icon::TEXT, "Text"),
            (Tool::PathText, icon::PATH_TEXT, "Text on a path"),
        ],
    ];
    for family in families {
        tools(ui, state, family);
    }
    if widgets::sized_icon(ui, icon::IMAGE, "Image", false, theme::TOOL, 16.0).clicked() {
        state.requests.push(Request::PlaceImage);
    }
}

/// One slot of the tool rail: a tool, with the ones related to it on a right click.
fn tools(ui: &mut Ui, state: &mut State, family: &[(Tool, char, &str)]) {
    let used = family.iter().find(|(tool, ..)| *tool == state.tool);
    let Some((tool, symbol, name)) = used.or_else(|| family.first()) else {
        return;
    };
    let label = format!("{name}  {}", commands::tool_key(ui.ctx(), *tool));
    let slot = widgets::sized_icon(ui, *symbol, &label, used.is_some(), theme::TOOL, 16.0);
    if slot.clicked() {
        state.tool = *tool;
    }
    if family.len() < 2 {
        return;
    }
    // A corner mark shows that there is more here.
    let corner = slot.rect.right_bottom() - vec2(4.0, 4.0);
    let mark = vec![corner, corner - vec2(4.0, 0.0), corner - vec2(0.0, 4.0)];
    ui.painter().add(egui::Shape::convex_polygon(
        mark,
        theme::MUTED,
        egui::Stroke::NONE,
    ));
    let toggle = slot
        .secondary_clicked()
        .then_some(egui::SetOpenCommand::Toggle);
    egui::Popup::menu(&slot)
        .open_memory(toggle)
        .align(egui::RectAlign::RIGHT_START)
        .show(|ui| {
            ui.set_min_width(170.0);
            for (tool, symbol, name) in family {
                let icon = widgets::icon(*symbol, 14.0, theme::MUTED);
                let button = egui::Button::new((icon, *name))
                    .shortcut_text(commands::tool_key(ui.ctx(), *tool));
                if ui.add(button).clicked() {
                    state.tool = *tool;
                    ui.close();
                }
            }
        });
}

fn notice(ctx: &Context, state: &mut State) {
    let now = ctx.input(|input| input.time);
    let Some(notice) = &mut state.notice else {
        return;
    };
    let since = *notice.since.get_or_insert(now);
    let left = since + if notice.is_problem { 6.0 } else { 2.0 } - now;
    if left <= 0.0 {
        state.notice = None;
        return;
    }
    ctx.request_repaint_after(Duration::from_secs_f64(left));
    let color = if notice.is_problem {
        theme::DANGER
    } else {
        theme::TEXT
    };
    egui::Area::new(egui::Id::unique("notice"))
        .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -28.0))
        .order(egui::Order::Tooltip)
        .interactable(false)
        .show(ctx, |ui| {
            Frame::popup(ui.style())
                .inner_margin(Margin::symmetric(14, 9))
                .show(ui, |ui| {
                    ui.set_max_width(460.0);
                    ui.label(egui::RichText::new(&notice.text).color(color));
                });
        });
}

/// Copy and paste. A marker on the system clipboard tells a copied selection from other text.
fn clipboard(ctx: &Context, state: &mut State, workspace: &mut Workspace) {
    if ctx.text_edit_focused() || state.writing.is_some() {
        return;
    }
    let events = ctx.input(|input| input.events.clone());
    for event in events {
        match event {
            Event::Copy | Event::Cut if !workspace.selection.is_empty() => {
                let command = if event == Event::Copy {
                    Command::Copy
                } else {
                    Command::Cut
                };
                command.run(state, workspace);
                ctx.copy_text(PASTED.to_owned());
            }
            Event::Paste(text) if text == PASTED => Command::Paste.run(state, workspace),
            Event::Paste(text) => {
                let middle = state.view.to_page(state.view.area.center());
                let placed = if text.trim_start().starts_with("<svg")
                    || text.trim_start().starts_with("<?xml")
                {
                    place_svg(workspace, &text, "SVG", middle)
                } else {
                    place_text(workspace, &text, middle)
                };
                if let Some(id) = state.attempt(placed) {
                    state.select(workspace, vec![id]);
                }
            }
            Event::PasteImage(image) => {
                let middle = state.view.to_page(state.view.area.center());
                let placed =
                    encode(&image).and_then(|bytes| place_image(workspace, bytes, "Image", middle));
                if let Some(id) = state.attempt(placed) {
                    state.select(workspace, vec![id]);
                }
            }
            _ => {}
        }
    }
}

fn encode(image: &egui::ColorImage) -> Result<Vec<u8>, Problem> {
    let [width, height] = image.resolution().map(|side| side as u32);
    let pixels = image
        .pixels()
        .iter()
        .flat_map(egui::Color32::to_srgba_unmultiplied)
        .collect();
    let picture = image::RgbaImage::from_raw(width, height, pixels)
        .ok_or_else(|| Problem("the pasted image is damaged".to_owned()))?;
    let mut bytes = std::io::Cursor::new(Vec::new());
    picture
        .write_to(&mut bytes, image::ImageFormat::Png)
        .map_err(|e| Problem(format!("can't paste the image: {e}")))?;
    Ok(bytes.into_inner())
}

/// The frame new content goes into: the selected one, or the page.
fn landing(workspace: &Workspace) -> NodeId {
    let document = workspace.session.document();
    workspace
        .selection
        .first()
        .and_then(|id| document.node(*id))
        .filter(|node| {
            matches!(node.kind, Kind::Frame | Kind::Component | Kind::Section)
                && node.source.is_none()
        })
        .map_or(workspace.page, |node| node.id)
}

/// Where a box of some size sits when centered in its new parent, or on the visible canvas.
fn centered(document: &Document, parent: NodeId, size: (f64, f64), middle: Point) -> (f64, f64) {
    let middle = document
        .node(parent)
        .filter(|node| node.kind != Kind::Page)
        .map_or(middle, |node| {
            Point::new(node.width / 2.0, node.height / 2.0)
        });
    (
        (middle.x - size.0 / 2.0).round(),
        (middle.y - size.1 / 2.0).round(),
    )
}

fn place_image(
    workspace: &mut Workspace,
    bytes: Vec<u8>,
    name: &str,
    middle: Point,
) -> Result<NodeId, Problem> {
    let parent = landing(workspace);
    workspace.session.edit(|document| {
        let asset = document.add_asset(bytes)?;
        let (width, height) = document
            .assets
            .get(&asset)
            .map_or((1.0, 1.0), |a| (f64::from(a.width), f64::from(a.height)));
        let limit = document
            .node(parent)
            .filter(|node| node.kind != Kind::Page)
            .map_or((1200.0, 1200.0), |node| (node.width, node.height));
        let scale = (limit.0 / width).min(limit.1 / height).min(1.0);
        let size = ((width * scale).round(), (height * scale).round());
        let (x, y) = centered(document, parent, size, middle);
        document.insert(
            parent,
            None,
            Node {
                name: name.to_owned(),
                x,
                y,
                width: size.0,
                height: size.1,
                fills: vec![Paint::Image {
                    asset,
                    fit: crate::document::ImageFit::Fill,
                    opacity: 1.0,
                }],
                ..Node::starter(Kind::Rectangle)
            },
        )
    })
}

fn place_svg(
    workspace: &mut Workspace,
    svg: &str,
    name: &str,
    middle: Point,
) -> Result<NodeId, Problem> {
    let parent = landing(workspace);
    workspace.session.edit(|document| {
        let id = import::svg::import(document, parent, None, svg, name)?;
        let size = document.get(id).map(|node| (node.width, node.height))?;
        let (x, y) = centered(document, parent, size, middle);
        document.update(id, |node| (node.x, node.y) = (x, y))?;
        Ok(id)
    })
}

fn place_text(workspace: &mut Workspace, text: &str, middle: Point) -> Result<NodeId, Problem> {
    let content = text.trim_end().replace("\r\n", "\n");
    if content.is_empty() {
        return problem("there is nothing to paste");
    }
    let parent = landing(workspace);
    workspace.session.edit(|document| {
        let mut node = Node::starter(Kind::Text);
        node.name = content
            .lines()
            .next()
            .unwrap_or("Text")
            .chars()
            .take(40)
            .collect();
        (node.x, node.y) = centered(document, parent, (0.0, 0.0), middle);
        if let Some(text) = &mut node.text {
            text.content = content;
        }
        document.insert(parent, None, node)
    })
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        match &mut self.desk {
            Some(desk) => {
                show(
                    ui,
                    &mut lock(&desk.workspace),
                    &mut desk.state,
                    &mut desk.picture,
                );
                if desk.play.as_mut().is_some_and(|play| !play.show(&ctx)) {
                    desk.play = None;
                }
                desk.autosave(&ctx);
            }
            None => {
                if let Some(choice) = self.home.show(ui) {
                    self.choose(&ctx, choice);
                }
            }
        }
        match self.figma.as_mut().and_then(|dialog| dialog.show(&ctx)) {
            Some(figma::Outcome::Closed) => self.figma = None,
            Some(figma::Outcome::Imported(imported)) => {
                self.figma = None;
                self.take_in(&ctx, *imported);
            }
            None => {}
        }
        if !self.notes.is_empty() && !figma::notes(&ctx, &self.notes) {
            self.notes.clear();
        }
        let dropped = ctx.input(|input| input.raw.dropped_files.clone());
        for path in dropped.iter().map(|file| file.path().to_path_buf()) {
            self.drop_in(&ctx, path);
        }
        self.requests(&ctx);
        let title = self.desk.as_ref().map_or_else(
            || "Newton".to_owned(),
            |desk| format!("{} - Newton", lock(&desk.workspace).name()),
        );
        if ctx.input(|input| input.viewport().title.as_ref() != Some(&title)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        }
        if ctx.input(|input| input.viewport().close_requested()) && !self.leave(&ctx) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
    }

    fn on_exit(&mut self) {
        // Reached when the session ends without a close request, so save what is left.
        if let Some(desk) = &mut self.desk
            && let Err(Problem(reason)) = desk.save_now()
        {
            eprintln!("newton: {reason}");
        }
    }
}

impl App {
    /// Opens an import as a new design with a file of its own.
    pub fn take_in(&mut self, ctx: &Context, imported: Imported) {
        let mut workspace = Workspace::new(imported.document);
        let saved = files::free_path(&imported.name).and_then(|path| {
            workspace.save_as(&path)?;
            files::remember(&path)
        });
        self.start(ctx, workspace);
        self.notes = imported.notes;
        if let Some(desk) = &mut self.desk {
            desk.state.attempt(saved);
        }
    }

    fn choose(&mut self, ctx: &Context, choice: home::Choice) {
        match choice {
            home::Choice::Open(path) => self.open(ctx, &path),
            home::Choice::Browse => self.ask(ctx, Dialog::Open),
            home::Choice::Starter(starter) => match file::from_bytes(starter.design) {
                Ok(document) => self.take_in(
                    ctx,
                    Imported {
                        name: starter.name.to_owned(),
                        document,
                        notes: Vec::new(),
                    },
                ),
                Err(Problem(reason)) => self.home.problem = Some(reason),
            },
            home::Choice::Figma => self.figma = Some(figma::Dialog::default()),
            home::Choice::New(size) => {
                let mut document = Document::default();
                let page = document.pages[0];
                let mut first = None;
                if let Some((name, width, height)) = size {
                    let frame = Node {
                        name: name.to_owned(),
                        width,
                        height,
                        ..Node::starter(Kind::Frame)
                    };
                    match document.insert(page, None, frame) {
                        Ok(id) => first = Some(id),
                        Err(Problem(reason)) => self.home.problem = Some(reason),
                    }
                }
                let mut workspace = Workspace::new(document);
                workspace.selection.extend(first);
                self.start(ctx, workspace);
            }
        }
    }

    fn drop_in(&mut self, ctx: &Context, path: PathBuf) {
        let kind = path
            .extension()
            .map(|kind| kind.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let finished = match kind.as_str() {
            EXTENSION => Finished::Open(path),
            "svg" => Finished::Svg(path),
            _ => Finished::Image(path),
        };
        self.accept(ctx, finished);
    }
}
