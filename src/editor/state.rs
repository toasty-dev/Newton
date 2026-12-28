use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use eframe::egui::{Pos2, Rect as Area, TextureHandle, Vec2 as Shift};
use vello_gpu::kurbo::{Affine, Point, Rect, Vec2};

use super::pen::Pen;
use super::stage::Gesture;
use super::write::Writing;
use crate::document::{Document, Fragment, Kind, NodeId, Problem};
use crate::mcp::workspace::Workspace;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tool {
    #[default]
    Select,
    /// Selects like `Select`, but its handles scale everything inside too.
    Scale,
    Hand,
    Frame,
    Section,
    Rectangle,
    Ellipse,
    Line,
    Text,
    /// Puts text along the shape that is clicked.
    PathText,
    Pen,
}

impl Tool {
    /// What dragging with this tool draws.
    pub const fn draws(self) -> Option<Kind> {
        match self {
            Self::Frame => Some(Kind::Frame),
            Self::Section => Some(Kind::Section),
            Self::Rectangle => Some(Kind::Rectangle),
            Self::Ellipse => Some(Kind::Ellipse),
            Self::Line => Some(Kind::Line),
            Self::Text => Some(Kind::Text),
            Self::Select | Self::Scale | Self::Hand | Self::PathText | Self::Pen => None,
        }
    }

    /// Whether clicks select what is under them.
    pub const fn picks(self) -> bool {
        matches!(self, Self::Select | Self::Scale)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Design,
    Prototype,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Library {
    #[default]
    Layers,
    Components,
}

/// What the scale field started from, so changing it again never adds up.
#[derive(Clone, Debug)]
pub struct Scaling {
    pub start: Arc<Document>,
    pub ids: Vec<NodeId>,
    pub percent: f64,
    /// The revision the last change left behind; another one means something else was edited.
    pub revision: u64,
}

/// Which part of the page the canvas shows.
#[derive(Clone, Copy, Debug)]
pub struct View {
    /// Where the canvas is in the window.
    pub area: Area,
    /// The page position at the canvas's top left.
    pub origin: Point,
    pub zoom: f64,
}

impl View {
    pub const CLOSEST: f64 = 64.0;
    pub const FURTHEST: f64 = 0.02;

    pub fn to_screen(self, point: Point) -> Pos2 {
        let at = (point - self.origin) * self.zoom;
        self.area.min + Shift::new(at.x as f32, at.y as f32)
    }

    pub fn to_page(self, at: Pos2) -> Point {
        let at = at - self.area.min;
        self.origin + Vec2::new(f64::from(at.x), f64::from(at.y)) / self.zoom
    }

    /// From page coordinates to pixels of the canvas texture.
    pub fn pixels(self, scale: f64) -> Affine {
        Affine::scale(self.zoom * scale) * Affine::translate(-self.origin.to_vec2())
    }

    pub fn pan(&mut self, shift: Shift) {
        self.origin -= Vec2::new(f64::from(shift.x), f64::from(shift.y)) / self.zoom;
    }

    pub fn zoom_to(&mut self, zoom: f64, around: Pos2) {
        let fixed = self.to_page(around);
        self.zoom = zoom.clamp(Self::FURTHEST, Self::CLOSEST);
        self.origin += fixed - self.to_page(around);
    }

    pub fn show(&mut self, content: Rect, closest: f64) {
        let margin = 56.0;
        let (width, height) = (f64::from(self.area.width()), f64::from(self.area.height()));
        self.zoom = ((width - 2.0 * margin) / content.width().max(1.0))
            .min((height - 2.0 * margin) / content.height().max(1.0))
            .clamp(Self::FURTHEST, closest);
        self.origin = content.center() - Vec2::new(width, height) / (2.0 * self.zoom);
    }
}

#[derive(Clone, Debug)]
pub struct Notice {
    pub text: String,
    pub is_problem: bool,
    /// Set when it is first shown.
    pub since: Option<f64>,
}

/// Work that needs the window, a dialog or another screen.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    Home,
    PickFile,
    Save,
    SaveAs,
    PlaceImage,
    /// Puts an image in one of the selection's fills.
    FillImage(usize),
    ImportSvg,
    Export {
        scale: f64,
        svg: bool,
    },
    Play,
}

/// Everything about the editor that isn't part of the document.
pub struct State {
    pub tool: Tool,
    pub mode: Mode,
    pub library: Library,
    pub view: View,
    /// The next frame should zoom to the whole page.
    pub fit: bool,
    /// Where that left the view, to do it again if the window changes size before it moves.
    pub fitted: Option<(Point, f64)>,
    pub gesture: Gesture,
    pub scaling: Option<Scaling>,
    /// The scale field should take the keyboard.
    pub type_scale: bool,
    pub writing: Option<Writing>,
    pub pen: Option<Pen>,
    pub hovered: Option<NodeId>,
    pub expanded: HashSet<NodeId>,
    /// The layer list should scroll to the selection.
    pub reveal: bool,
    pub renaming: Option<(NodeId, String)>,
    pub clipboard: Fragment,
    pub notice: Option<Notice>,
    pub requests: Vec<Request>,
    /// Small pictures of components, with the revision each was drawn at.
    pub previews: HashMap<NodeId, (u64, TextureHandle)>,
    /// Components on screen whose picture is missing or old.
    pub outdated: Vec<NodeId>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            tool: Tool::Select,
            mode: Mode::Design,
            library: Library::Layers,
            view: View {
                area: Area::from_min_size(Pos2::ZERO, Shift::new(800.0, 600.0)),
                origin: Point::ZERO,
                zoom: 1.0,
            },
            fit: true,
            fitted: None,
            gesture: Gesture::None,
            scaling: None,
            type_scale: false,
            writing: None,
            pen: None,
            hovered: None,
            expanded: HashSet::new(),
            reveal: false,
            renaming: None,
            clipboard: Fragment::default(),
            notice: None,
            requests: Vec::new(),
            previews: HashMap::new(),
            outdated: Vec::new(),
        }
    }
}

impl State {
    pub fn say(&mut self, text: impl Into<String>) {
        self.notice = Some(Notice {
            text: text.into(),
            is_problem: false,
            since: None,
        });
    }

    /// Passes a result through, telling the user when it failed.
    pub fn attempt<T>(&mut self, result: Result<T, Problem>) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(Problem(message)) => {
                let mut letters = message.chars();
                let text = letters.next().map_or_else(String::new, |first| {
                    first.to_uppercase().chain(letters).collect()
                });
                self.notice = Some(Notice {
                    text,
                    is_problem: true,
                    since: None,
                });
                None
            }
        }
    }

    pub fn select(&mut self, workspace: &mut Workspace, ids: Vec<NodeId>) {
        let document = workspace.session.document();
        for id in &ids {
            self.expanded
                .extend(document.ancestors(*id).map(|parent| parent.id));
        }
        self.reveal = true;
        workspace.selection = ids;
    }
}
