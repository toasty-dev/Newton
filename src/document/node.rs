use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use vello_gpu::kurbo::BezPath;

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct NodeId(pub u32);

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Page,
    #[default]
    Frame,
    /// Holds screens on a page. It never lays out, clips or resizes them.
    Section,
    Group,
    Rectangle,
    Ellipse,
    Line,
    Text,
    Path,
    Boolean,
    Component,
    VariantSet,
    Instance,
}

impl Kind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Page => "Page",
            Self::Frame => "Frame",
            Self::Section => "Section",
            Self::Group => "Group",
            Self::Rectangle => "Rectangle",
            Self::Ellipse => "Ellipse",
            Self::Line => "Line",
            Self::Text => "Text",
            Self::Path => "Vector",
            Self::Boolean => "Boolean",
            Self::Component => "Component",
            Self::VariantSet => "Variants",
            Self::Instance => "Instance",
        }
    }

    pub const fn holds_children(self) -> bool {
        !matches!(
            self,
            Self::Rectangle | Self::Ellipse | Self::Line | Self::Text | Self::Path
        )
    }

    /// Frames in every sense that matters to layout: a box with its own size and content.
    pub const fn is_frame(self) -> bool {
        matches!(
            self,
            Self::Frame | Self::Component | Self::VariantSet | Self::Instance
        )
    }

    /// Shapes with a path text can run along.
    pub const fn carries_text(self) -> bool {
        matches!(
            self,
            Self::Rectangle | Self::Ellipse | Self::Line | Self::Path | Self::Boolean
        )
    }

    /// These take their bounds from what they contain.
    pub const fn fits_children(self) -> bool {
        matches!(self, Self::Group | Self::Boolean)
    }
}

/// An sRGB color written as `#rrggbb` or `#rrggbbaa`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Color(pub [u8; 4]);

impl Color {
    pub const BLACK: Self = Self([0, 0, 0, 255]);
    pub const WHITE: Self = Self([255; 4]);

    pub fn parse(text: &str) -> Option<Self> {
        let hex = text.trim().trim_start_matches('#');
        if !hex.is_ascii() {
            return None;
        }
        let wide: String = match hex.len() {
            3 | 4 => hex.chars().flat_map(|c| [c, c]).collect(),
            6 | 8 => hex.to_owned(),
            _ => return None,
        };
        let mut channels = [255; 4];
        for (channel, pair) in channels.iter_mut().zip(wide.as_bytes().chunks(2)) {
            *channel = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
        }
        Some(Self(channels))
    }
}

impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [red, green, blue, alpha] = self.0;
        write!(f, "#{red:02x}{green:02x}{blue:02x}")?;
        if alpha < 255 {
            write!(f, "{alpha:02x}")?;
        }
        Ok(())
    }
}

impl Serialize for Color {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Color {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).ok_or_else(|| {
            D::Error::custom(format!(
                "bad color \"{text}\", expected #rrggbb or #rrggbbaa"
            ))
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stop {
    pub at: f32,
    pub color: Color,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageFit {
    #[default]
    Fill,
    Fit,
    Stretch,
    Tile,
}

const fn full() -> f32 {
    1.0
}

/// Gradient points are fractions of the node's box, so they survive resizing.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Paint {
    Solid {
        color: Color,
    },
    /// A color saved in the document, by name.
    Saved {
        name: String,
    },
    Linear {
        stops: Vec<Stop>,
        from: [f64; 2],
        to: [f64; 2],
    },
    Radial {
        stops: Vec<Stop>,
        center: [f64; 2],
        radius: f64,
    },
    Image {
        asset: String,
        fit: ImageFit,
        opacity: f32,
    },
}

impl<'de> Deserialize<'de> for Paint {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
        enum Full {
            Solid {
                color: Color,
            },
            Saved {
                name: String,
            },
            Linear {
                stops: Vec<Stop>,
                #[serde(default = "top")]
                from: [f64; 2],
                #[serde(default = "bottom")]
                to: [f64; 2],
            },
            Radial {
                stops: Vec<Stop>,
                #[serde(default = "middle")]
                center: [f64; 2],
                #[serde(default = "half")]
                radius: f64,
            },
            Image {
                asset: String,
                #[serde(default)]
                fit: ImageFit,
                #[serde(default = "full")]
                opacity: f32,
            },
        }
        const fn top() -> [f64; 2] {
            [0.5, 0.0]
        }
        const fn bottom() -> [f64; 2] {
            [0.5, 1.0]
        }
        const fn middle() -> [f64; 2] {
            [0.5, 0.5]
        }
        const fn half() -> f64 {
            0.5
        }
        // Going through a value keeps the specific error an untagged enum would swallow.
        let value = serde_json::Value::deserialize(deserializer)?;
        if value.is_string() {
            let color = serde_json::from_value(value).map_err(D::Error::custom)?;
            return Ok(Self::Solid { color });
        }
        Ok(
            match serde_json::from_value(value).map_err(D::Error::custom)? {
                Full::Solid { color } => Self::Solid { color },
                Full::Saved { name } => Self::Saved { name },
                Full::Linear { stops, from, to } => Self::Linear { stops, from, to },
                Full::Radial {
                    stops,
                    center,
                    radius,
                } => Self::Radial {
                    stops,
                    center,
                    radius,
                },
                Full::Image {
                    asset,
                    fit,
                    opacity,
                } => Self::Image {
                    asset,
                    fit,
                    opacity,
                },
            },
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StrokeAlign {
    #[default]
    Inside,
    Center,
    Outside,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StrokeCap {
    #[default]
    Butt,
    Round,
    Square,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StrokeJoin {
    #[default]
    Miter,
    Round,
    Bevel,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Stroke {
    pub paint: Paint,
    pub width: f64,
    pub align: StrokeAlign,
    pub cap: StrokeCap,
    pub join: StrokeJoin,
    pub dash: Vec<f64>,
}

impl Default for Stroke {
    fn default() -> Self {
        Self {
            paint: Paint::Solid {
                color: Color::BLACK,
            },
            width: 1.0,
            align: StrokeAlign::default(),
            cap: StrokeCap::default(),
            join: StrokeJoin::default(),
            dash: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Shadow {
    pub x: f64,
    pub y: f64,
    pub blur: f64,
    pub spread: f64,
    pub color: Color,
}

impl Default for Shadow {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 4.0,
            blur: 12.0,
            spread: 0.0,
            color: Color([0, 0, 0, 64]),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Effect {
    DropShadow(Shadow),
    InnerShadow(Shadow),
    LayerBlur { radius: f64 },
    BackgroundBlur { radius: f64 },
    Noise(Noise),
    Texture(Texture),
    Glass(Glass),
}

impl Effect {
    pub(super) fn scale(&mut self, by: f64) {
        match self {
            Self::DropShadow(shadow) | Self::InnerShadow(shadow) => {
                shadow.x *= by;
                shadow.y *= by;
                shadow.blur *= by;
                shadow.spread *= by;
            }
            Self::LayerBlur { radius } | Self::BackgroundBlur { radius } => *radius *= by,
            Self::Noise(noise) => noise.size *= by,
            Self::Texture(texture) => {
                texture.size *= by;
                texture.radius *= by;
            }
            Self::Glass(glass) => {
                glass.depth *= by;
                glass.frost *= by;
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Grain {
    /// Specks of one color.
    #[default]
    One,
    Two,
    /// Specks of any color.
    Many,
}

/// Specks scattered over a layer.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Noise {
    pub colors: Grain,
    pub color: Color,
    /// Only with two colors.
    pub second_color: Color,
    /// Only with many colors; otherwise the colors have their own.
    pub opacity: f64,
    pub size: f64,
    /// The share of the layer that gets a speck, 0 to 1.
    pub density: f64,
}

impl Default for Noise {
    fn default() -> Self {
        Self {
            colors: Grain::One,
            color: Color([0, 0, 0, 64]),
            second_color: Color([255, 255, 255, 64]),
            opacity: 0.25,
            size: 1.0,
            density: 0.5,
        }
    }
}

/// Roughens a layer, most visibly at its edge.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Texture {
    pub size: f64,
    /// How far the edge is scattered.
    pub radius: f64,
    /// Keeps the result inside the original outline.
    pub clip: bool,
}

impl Default for Texture {
    fn default() -> Self {
        Self {
            size: 2.0,
            radius: 6.0,
            clip: false,
        }
    }
}

/// Bends what is behind a layer, like a lens with a rounded edge.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Glass {
    /// Where the light comes from, in degrees clockwise from straight above.
    pub light_angle: f64,
    /// 0 to 1.
    pub light_intensity: f64,
    /// How strongly the edge bends the view, 0 to 1.
    pub refraction: f64,
    /// How wide the rounded edge is.
    pub depth: f64,
    /// How far colors split at the edge, 0 to 1.
    pub dispersion: f64,
    /// Blurs what shows through.
    pub frost: f64,
}

impl Default for Glass {
    fn default() -> Self {
        Self {
            light_angle: -45.0,
            light_intensity: 0.8,
            refraction: 0.8,
            depth: 20.0,
            dispersion: 0.5,
            frost: 4.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
    Justify,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextVertical {
    #[default]
    Top,
    Middle,
    Bottom,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decoration {
    #[default]
    None,
    Underline,
    Strikethrough,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TextStyle {
    pub family: String,
    pub size: f64,
    pub weight: u16,
    pub italic: bool,
    /// Multiple of the font size.
    pub line_height: f64,
    pub letter_spacing: f64,
    pub decoration: Decoration,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            family: "Inter".to_owned(),
            size: 16.0,
            weight: 400,
            italic: false,
            line_height: 1.4,
            letter_spacing: 0.0,
            decoration: Decoration::None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Text {
    pub content: String,
    /// Name of a saved text style. While set, it wins over `style`.
    pub saved_style: Option<String>,
    pub style: TextStyle,
    pub align: TextAlign,
    pub vertical: TextVertical,
    /// Where text on a path begins, as a fraction of the path.
    #[serde(skip_serializing_if = "is_zero")]
    pub path_start: f64,
    /// Runs text along the other side of its path, the other way around.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub path_flip: bool,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde passes a reference"
)]
fn is_zero(value: &f64) -> bool {
    *value == 0.0
}

/// Vector outline in its own coordinates; `view` is the box that maps onto the node's size.
#[derive(Clone, Debug, PartialEq)]
pub struct Outline {
    pub path: BezPath,
    pub view: [f64; 2],
    pub even_odd: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OutlineFile {
    d: String,
    view: [f64; 2],
    #[serde(default)]
    even_odd: bool,
}

impl Serialize for Outline {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        OutlineFile {
            d: self.path.to_svg(),
            view: self.view,
            even_odd: self.even_odd,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Outline {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let file = OutlineFile::deserialize(deserializer)?;
        let path = BezPath::from_svg(&file.d)
            .map_err(|e| D::Error::custom(format!("bad path data in \"d\": {e}")))?;
        Ok(Self {
            path,
            view: file.view,
            even_odd: file.even_odd,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BooleanOperation {
    #[default]
    Union,
    Subtract,
    Intersect,
    Exclude,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    #[default]
    Row,
    Column,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Align {
    #[default]
    Start,
    Center,
    End,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Distribute {
    #[default]
    Start,
    Center,
    End,
    SpaceBetween,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AutoLayout {
    pub direction: Direction,
    pub gap: f64,
    /// Top, right, bottom, left.
    #[serde(deserialize_with = "sides")]
    pub padding: [f64; 4],
    /// Along the direction.
    pub distribute: Distribute,
    /// Across the direction.
    pub align: Align,
    pub wrap: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sizing {
    #[default]
    Fixed,
    Hug,
    Fill,
}

/// What an edge keeps when an ordinary parent frame resizes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pin {
    #[default]
    Start,
    End,
    Both,
    Center,
    Scale,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    #[default]
    Click,
    Hover,
    Press,
    Delay,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    GoTo { target: NodeId },
    Back,
    OpenOverlay { target: NodeId },
    CloseOverlay,
    ChangeVariant { target: NodeId },
}

impl Action {
    pub const fn target(self) -> Option<NodeId> {
        match self {
            Self::GoTo { target }
            | Self::OpenOverlay { target }
            | Self::ChangeVariant { target } => Some(target),
            Self::Back | Self::CloseOverlay => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransitionKind {
    #[default]
    Instant,
    Dissolve,
    Slide,
    Push,
    Smart,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Edge {
    Left,
    #[default]
    Right,
    Top,
    Bottom,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Easing {
    Linear,
    EaseIn,
    #[default]
    EaseOut,
    EaseInOut,
    Spring,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Transition {
    pub kind: TransitionKind,
    /// The side new content arrives from.
    pub from: Edge,
    pub easing: Easing,
    pub duration_ms: u32,
}

impl Default for Transition {
    fn default() -> Self {
        Self {
            kind: TransitionKind::Instant,
            from: Edge::Right,
            easing: Easing::EaseOut,
            duration_ms: 300,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Interaction {
    pub trigger: Trigger,
    /// Only used by the delay trigger.
    #[serde(default)]
    pub delay_ms: u32,
    pub action: Action,
    #[serde(default)]
    pub transition: Transition,
}

/// Groups of properties a copy inside an instance can hold on to when its component changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Field {
    Content,
    TextStyle,
    Fills,
    Stroke,
    Effects,
    Opacity,
    Visible,
    Radius,
    Size,
    Layout,
    Component,
    Interactions,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent switches that files and agents see by name"
)]
pub struct Node {
    pub id: NodeId,
    #[serde(rename = "type")]
    pub kind: Kind,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,

    /// Top left corner in the parent, before rotation.
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// Degrees clockwise around the center.
    pub rotation: f64,

    pub visible: bool,
    pub locked: bool,
    pub opacity: f32,
    #[serde(deserialize_with = "one_or_many")]
    pub fills: Vec<Paint>,
    pub stroke: Option<Stroke>,
    /// Top left, top right, bottom right, bottom left.
    #[serde(deserialize_with = "sides")]
    pub radius: [f64; 4],
    pub effects: Vec<Effect>,
    pub clip: bool,

    pub layout: Option<AutoLayout>,
    pub sizing_x: Sizing,
    pub sizing_y: Sizing,
    /// Keeps its own position inside an auto layout parent.
    pub floating: bool,
    pub pin_x: Pin,
    pub pin_y: Pin,

    pub text: Option<Text>,
    /// The shape of a path, or what text runs along.
    pub outline: Option<Outline>,
    pub operation: BooleanOperation,

    /// For instances, the component this is a copy of.
    pub component: Option<NodeId>,
    /// For instances, how much larger than the component this is.
    pub scale: f64,
    /// For components in a variant set, such as `{"State": "Hover"}`.
    pub variant: BTreeMap<String, String>,
    /// For nodes inside an instance, the node in the component this mirrors.
    pub source: Option<NodeId>,
    pub overrides: BTreeSet<Field>,

    pub interactions: Vec<Interaction>,
}

impl Default for Node {
    fn default() -> Self {
        Self {
            id: NodeId(0),
            kind: Kind::Frame,
            name: String::new(),
            parent: None,
            children: Vec::new(),
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
            rotation: 0.0,
            visible: true,
            locked: false,
            opacity: 1.0,
            fills: Vec::new(),
            stroke: None,
            radius: [0.0; 4],
            effects: Vec::new(),
            clip: false,
            layout: None,
            sizing_x: Sizing::Fixed,
            sizing_y: Sizing::Fixed,
            floating: false,
            pin_x: Pin::Start,
            pin_y: Pin::Start,
            text: None,
            outline: None,
            operation: BooleanOperation::Union,
            component: None,
            scale: 1.0,
            variant: BTreeMap::new(),
            source: None,
            overrides: BTreeSet::new(),
            interactions: Vec::new(),
        }
    }
}

impl Node {
    pub fn new(kind: Kind) -> Self {
        Self {
            kind,
            name: kind.label().to_owned(),
            ..Self::default()
        }
    }

    /// Whether this is text in lines, rather than along a path.
    pub fn is_block_text(&self) -> bool {
        self.kind == Kind::Text && self.outline.is_none()
    }

    /// Records which property groups differ from `before`, for nodes inside an instance.
    pub fn note_overrides(&mut self, before: &Self) {
        let text = |n: &Self| n.text.clone().unwrap_or_default();
        let (new, old) = (text(self), text(before));
        let checks = [
            (Field::Content, new.content != old.content),
            (
                Field::TextStyle,
                new.style != old.style
                    || new.saved_style != old.saved_style
                    || new.align != old.align
                    || new.vertical != old.vertical
                    || new.path_start.to_bits() != old.path_start.to_bits()
                    || new.path_flip != old.path_flip,
            ),
            (Field::Fills, self.fills != before.fills),
            (Field::Stroke, self.stroke != before.stroke),
            (Field::Effects, self.effects != before.effects),
            (
                Field::Opacity,
                (self.opacity - before.opacity).abs() > f32::EPSILON,
            ),
            (Field::Visible, self.visible != before.visible),
            (
                Field::Radius,
                self.radius
                    .iter()
                    .zip(before.radius)
                    .any(|(new, old)| (new - old).abs() > 1e-6),
            ),
            (
                Field::Size,
                (self.width - before.width).abs() > 1e-6
                    || (self.height - before.height).abs() > 1e-6
                    || self.sizing_x != before.sizing_x
                    || self.sizing_y != before.sizing_y,
            ),
            (Field::Layout, self.layout != before.layout),
            (Field::Component, self.component != before.component),
            (
                Field::Interactions,
                self.interactions != before.interactions,
            ),
        ];
        self.overrides.extend(
            checks
                .iter()
                .filter(|(_, changed)| *changed)
                .map(|(f, _)| *f),
        );
    }

    /// Copies the property groups `from` has overridden onto this node.
    pub fn take_overrides(&mut self, from: &Self) {
        for field in &from.overrides {
            match field {
                Field::Content => {
                    if let (Some(mine), Some(theirs)) = (&mut self.text, &from.text) {
                        mine.content.clone_from(&theirs.content);
                    }
                }
                Field::TextStyle => {
                    if let (Some(mine), Some(theirs)) = (&mut self.text, &from.text) {
                        *mine = Text {
                            content: std::mem::take(&mut mine.content),
                            ..theirs.clone()
                        };
                    }
                }
                Field::Fills => self.fills.clone_from(&from.fills),
                Field::Stroke => self.stroke.clone_from(&from.stroke),
                Field::Effects => self.effects.clone_from(&from.effects),
                Field::Opacity => self.opacity = from.opacity,
                Field::Visible => self.visible = from.visible,
                Field::Radius => self.radius = from.radius,
                Field::Size => {
                    self.width = from.width;
                    self.height = from.height;
                    self.sizing_x = from.sizing_x;
                    self.sizing_y = from.sizing_y;
                }
                Field::Layout => self.layout = from.layout,
                Field::Component => self.component = from.component,
                Field::Interactions => self.interactions.clone_from(&from.interactions),
            }
        }
        self.overrides.clone_from(&from.overrides);
    }
}

/// Accepts one number for all four sides, or a list of four.
fn sides<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[f64; 4], D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged, expecting = "expected a number or a list of 4 numbers")]
    enum Sides {
        One(f64),
        Four([f64; 4]),
    }
    Ok(match Sides::deserialize(deserializer)? {
        Sides::One(side) => [side; 4],
        Sides::Four(sides) => sides,
    })
}

fn one_or_many<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Paint>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    let list = match value {
        serde_json::Value::Array(list) => list,
        one => vec![one],
    };
    list.into_iter()
        .map(|item| serde_json::from_value(item).map_err(D::Error::custom))
        .collect()
}
