//! Turns Figma's JSON into nodes. Every field is optional here: odd input is skipped, not trusted.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::BuildHasher;

use serde_json::Value;
use vello_gpu::kurbo::{Affine, BezPath, Point, Vec2};

use super::Imported;
use crate::document::{
    Action, Align, AutoLayout, BooleanOperation, Color, DEEPEST, Decoration, Direction, Distribute,
    Document, Easing, Edge, Effect, Field, Glass, Grain, ImageFit, Interaction, Kind, Node, NodeId,
    Noise, Outline, Paint, Pin, Problem, Shadow, Sizing, Stop, Stroke, StrokeAlign, StrokeCap,
    StrokeJoin, Text, TextAlign, TextStyle, TextVertical, Texture, Transition, TransitionKind,
    Trigger, local, problem,
};

const FARTHEST: f64 = 1e6;

/// Where a layer goes and what its coordinates are measured from.
#[derive(Clone, Copy)]
struct Place<'a> {
    parent: NodeId,
    /// A group parent's transform in its frame; Figma measures its children from that frame.
    within: Affine,
    /// The containing frame on the page, for layers that come without a matrix.
    origin: Point,
    flow: Option<Direction>,
    /// The component this is inside.
    owner: Option<&'a str>,
    depth: usize,
}

#[derive(Default)]
struct Converter<'a> {
    /// Figma's image ref to the asset it became.
    assets: HashMap<String, String>,
    ids: HashMap<&'a str, NodeId>,
    components: HashMap<&'a str, &'a Value>,
    /// Instances wait as empty frames until the component they are inside is complete.
    waiting: HashMap<Option<&'a str>, Vec<(NodeId, &'a Value)>>,
    links: Vec<(NodeId, &'a Value)>,
    /// Links on parts of instances, which only count where they differ from the component.
    copied_links: Vec<(NodeId, &'a Value)>,
    notes: BTreeMap<(&'static str, &'static str), usize>,
}

/// Builds a document from the answer of `GET /v1/files/:key?geometry=paths`.
pub fn convert<S: BuildHasher>(
    file: &Value,
    images: &HashMap<String, Vec<u8>, S>,
) -> Result<Imported, Problem> {
    let pages: Vec<&Value> = list(&file["document"]["children"])
        .iter()
        .filter(|page| word(&page["type"]) == "CANVAS")
        .collect();
    if pages.is_empty() {
        return problem("this isn't a Figma file: it has no pages");
    }
    let mut converter = Converter::default();
    let mut document = Document::default();
    for (name, bytes) in images {
        if let Ok(asset) = document.add_asset(bytes.clone()) {
            converter.assets.insert(name.clone(), asset);
        }
    }
    let mut components = Vec::new();
    for page in &pages {
        find_components(page, 0, &mut components);
    }
    converter.components = components.iter().copied().collect();

    let blank = document.pages[0];
    for page in &pages {
        converter.page(&mut document, page);
    }
    document.remove(blank)?;

    let mut order = Vec::new();
    let mut seen = HashSet::new();
    for (id, _) in &components {
        converter.order(id, 0, &mut seen, &mut order);
    }
    for owner in order.into_iter().map(Some).chain([None]) {
        for (placeholder, json) in converter.waiting.remove(&owner).unwrap_or_default() {
            converter.instantiate(&mut document, placeholder, json);
        }
    }
    converter.link(&mut document);
    document.forget_unused_assets();
    document.start = pages
        .iter()
        .flat_map(|page| list(&page["flowStartingPoints"]))
        .find_map(|start| converter.ids.get(word(&start["nodeId"])).copied());
    let notes = converter
        .notes
        .iter()
        .map(|((one, many), count)| format!("{count} {}", if *count == 1 { one } else { many }))
        .collect();
    let name = word(&file["name"]).trim();
    Ok(Imported {
        name: if name.is_empty() {
            "Figma import"
        } else {
            name
        }
        .to_owned(),
        document,
        notes,
    })
}

impl<'a> Converter<'a> {
    fn note(&mut self, one: &'static str, many: &'static str) {
        *self.notes.entry((one, many)).or_default() += 1;
    }

    fn page(&mut self, document: &mut Document, json: &'a Value) {
        let name = Some(word(&json["name"])).filter(|n| !n.is_empty());
        let page = document.add_page(name.unwrap_or("Page"));
        let background = &json["backgroundColor"];
        if background.is_object()
            && let Some(node) = document.raw(page)
        {
            node.fills = vec![Paint::Solid {
                color: color(background, 1.0),
            }];
        }
        let place = Place {
            parent: page,
            within: Affine::IDENTITY,
            origin: Point::ZERO,
            flow: None,
            owner: None,
            depth: 0,
        };
        for child in list(&json["children"]) {
            self.add(document, child, place);
        }
    }

    // Kept small: it recurses as deep as the file nests.
    fn add(&mut self, document: &mut Document, json: &'a Value, place: Place<'a>) {
        let Some((id, inside)) = self.insert(document, json, place) else {
            return;
        };
        for child in list(&json["children"]) {
            self.add(document, child, inside);
        }
        let empty = document.node(id).is_some_and(|n| {
            n.children.is_empty() && (n.kind.fits_children() || n.kind == Kind::VariantSet)
        });
        if empty {
            if let Some(parent) = document.raw(place.parent) {
                parent.children.retain(|child| *child != id);
            }
            document.drop_node(id);
            self.ids.remove(word(&json["id"]));
        }
    }

    /// Adds one layer, returning where its contents go if it has any to add.
    fn insert(
        &mut self,
        document: &mut Document,
        json: &'a Value,
        place: Place<'a>,
    ) -> Option<(NodeId, Place<'a>)> {
        if place.depth >= DEEPEST {
            self.note(
                "layer nested too deeply was skipped",
                "layers nested too deeply were skipped",
            );
            return None;
        }
        let mut node = self.node(json, place.within, place.origin, place.flow)?;
        if place.owner.is_some() && matches!(node.kind, Kind::Component | Kind::VariantSet) {
            node.kind = Kind::Frame;
            self.note(
                "component inside another component became a frame",
                "components inside other components became frames",
            );
        }
        if document.node(place.parent)?.kind == Kind::VariantSet {
            node.variant = variant(&node.name);
        }
        let instance = node.kind == Kind::Instance;
        if instance {
            node.kind = Kind::Frame;
        }
        let kind = node.kind;
        let flow = node.layout.map(|layout| layout.direction);
        let fits = kind.fits_children();
        let within = if fits {
            place.within * local(&node)
        } else {
            Affine::IDENTITY
        };
        let Ok(id) = document.insert(place.parent, None, node) else {
            self.note(
                "layer didn't fit where it was and was skipped",
                "layers didn't fit where they were and were skipped",
            );
            return None;
        };
        let figma = word(&json["id"]);
        self.ids.insert(figma, id);
        if instance {
            self.waiting
                .entry(place.owner)
                .or_default()
                .push((id, json));
            return None;
        }
        self.links.push((id, json));
        if !kind.holds_children() {
            return None;
        }
        let inside = Place {
            parent: id,
            within,
            origin: if fits { place.origin } else { corner(json) },
            flow,
            owner: if kind == Kind::Component {
                Some(figma)
            } else {
                place.owner
            },
            depth: place.depth + 1,
        };
        Some((id, inside))
    }

    fn kind(&mut self, json: &Value) -> Option<Kind> {
        Some(match word(&json["type"]) {
            "FRAME" => Kind::Frame,
            "SECTION" => Kind::Section,
            "GROUP" => Kind::Group,
            "RECTANGLE" => Kind::Rectangle,
            "ELLIPSE" if whole(&json["arcData"]) => Kind::Ellipse,
            "ELLIPSE" | "VECTOR" | "STAR" | "REGULAR_POLYGON" => Kind::Path,
            "LINE" => Kind::Line,
            "TEXT" => Kind::Text,
            "BOOLEAN_OPERATION" => Kind::Boolean,
            "COMPONENT" => Kind::Component,
            "COMPONENT_SET" => Kind::VariantSet,
            "INSTANCE" if self.components.contains_key(word(&json["componentId"])) => {
                Kind::Instance
            }
            "INSTANCE" => {
                self.note(
                    "instance of a component from another file became a frame",
                    "instances of components from other files became frames",
                );
                Kind::Frame
            }
            _ => {
                self.note(
                    "layer of a kind Newton doesn't have was skipped",
                    "layers of kinds Newton doesn't have were skipped",
                );
                return None;
            }
        })
    }

    /// Everything about a layer except its contents.
    fn node(
        &mut self,
        json: &'a Value,
        within: Affine,
        origin: Point,
        flow: Option<Direction>,
    ) -> Option<Node> {
        let kind = self.kind(json)?;
        let mut node = Node::new(kind);
        if !self.position(json, within, origin, &mut node) {
            self.note(
                "layer without a usable size or position was skipped",
                "layers without a usable size or position were skipped",
            );
            return None;
        }
        let name = word(&json["name"]);
        if !name.is_empty() {
            name.clone_into(&mut node.name);
        }
        node.visible = json["visible"].as_bool().unwrap_or(true);
        node.locked = json["locked"].as_bool().unwrap_or(false);
        node.opacity = num(&json["opacity"]).unwrap_or(1.0).clamp(0.0, 1.0) as f32;
        node.clip = !kind.fits_children() && json["clipsContent"].as_bool().unwrap_or(false);
        let corners = &json["rectangleCornerRadii"];
        node.radius = if corners.is_array() {
            [0, 1, 2, 3].map(|i| num(&corners[i]).unwrap_or(0.0).max(0.0))
        } else {
            [num(&json["cornerRadius"]).unwrap_or(0.0).max(0.0); 4]
        };
        let size = (node.width, node.height);
        node.fills = list(&json["fills"])
            .iter()
            .filter_map(|paint| self.paint(paint, size))
            .collect();
        node.stroke = self.stroke(json, size);
        node.effects = list(&json["effects"])
            .iter()
            .filter_map(|effect| self.effect(effect))
            .collect();
        match kind {
            Kind::Text => self.text(json, &mut node),
            Kind::Path if !self.outline(json, &mut node) => return None,
            Kind::Boolean => {
                node.operation = match word(&json["booleanOperation"]) {
                    "SUBTRACT" => BooleanOperation::Subtract,
                    "INTERSECT" => BooleanOperation::Intersect,
                    "EXCLUDE" => BooleanOperation::Exclude,
                    _ => BooleanOperation::Union,
                };
            }
            _ => {}
        }
        self.arrangement(json, flow, &mut node);
        if odd_blend(json) {
            self.note("blend mode was left out", "blend modes were left out");
        }
        if json["isMask"].as_bool() == Some(true) {
            node.visible = false;
            self.note(
                "mask was imported as a hidden layer",
                "masks were imported as hidden layers",
            );
        }
        Some(node)
    }

    fn position(&mut self, json: &Value, within: Affine, origin: Point, node: &mut Node) -> bool {
        let bounds = &json["absoluteBoundingBox"];
        let width = num(&json["size"]["x"]).or_else(|| num(&bounds["width"]));
        let height = num(&json["size"]["y"]).or_else(|| num(&bounds["height"]));
        let matrix = &json["relativeTransform"];
        let cell = |row: usize, column: usize| num(&matrix[row][column]);
        let matrix = if matrix.is_array() {
            (|| {
                Some(Affine::new([
                    cell(0, 0)?,
                    cell(1, 0)?,
                    cell(0, 1)?,
                    cell(1, 1)?,
                    cell(0, 2)?,
                    cell(1, 2)?,
                ]))
            })()
        } else {
            num(&bounds["x"])
                .zip(num(&bounds["y"]))
                .map(|(x, y)| Affine::translate(Point::new(x, y) - origin))
        };
        let (Some(width), Some(height), Some(matrix)) = (width, height, matrix) else {
            return false;
        };
        let own = within.inverse() * matrix;
        let center = own * Point::new(width / 2.0, height / 2.0);
        let [mut a, mut b, ..] = own.as_coeffs();
        if own.determinant() < 0.0 {
            self.note(
                "mirrored layer is shown unmirrored",
                "mirrored layers are shown unmirrored",
            );
            if a < 0.0 {
                (a, b) = (-a, -b);
            }
        }
        node.x = tidy(center.x - width / 2.0);
        node.y = tidy(center.y - height / 2.0);
        (node.width, node.height) = (tidy(width), tidy(height));
        node.rotation = tidy(b.atan2(a).to_degrees());
        width >= 0.0
            && height >= 0.0
            && [node.x, node.y, node.rotation]
                .iter()
                .all(|v| v.abs() <= FARTHEST)
    }

    fn paint(&mut self, json: &'a Value, size: (f64, f64)) -> Option<Paint> {
        if json["visible"].as_bool() == Some(false) {
            return None;
        }
        if odd_blend(json) {
            self.note("blend mode was left out", "blend modes were left out");
        }
        let opacity = num(&json["opacity"]).unwrap_or(1.0).clamp(0.0, 1.0);
        match word(&json["type"]) {
            "SOLID" => Some(Paint::Solid {
                color: color(&json["color"], opacity),
            }),
            "GRADIENT_LINEAR" => gradient(json, size, opacity, false),
            "GRADIENT_RADIAL" => gradient(json, size, opacity, true),
            "GRADIENT_ANGULAR" | "GRADIENT_DIAMOND" => {
                self.note(
                    "angular or diamond gradient became radial",
                    "angular or diamond gradients became radial",
                );
                gradient(json, size, opacity, true)
            }
            "IMAGE" => {
                let fit = match word(&json["scaleMode"]) {
                    "FIT" => ImageFit::Fit,
                    "STRETCH" => ImageFit::Stretch,
                    "TILE" => ImageFit::Tile,
                    _ => ImageFit::Fill,
                };
                if fit == ImageFit::Stretch && json["imageTransform"].is_array() {
                    self.note(
                        "cropped image shows the whole picture",
                        "cropped images show the whole picture",
                    );
                }
                let Some(asset) = self.assets.get(word(&json["imageRef"])).cloned() else {
                    self.note("image couldn't be loaded", "images couldn't be loaded");
                    return None;
                };
                Some(Paint::Image {
                    asset,
                    fit,
                    opacity: opacity as f32,
                })
            }
            _ => {
                self.note(
                    "video or pattern fill was left out",
                    "video or pattern fills were left out",
                );
                None
            }
        }
    }

    fn stroke(&mut self, json: &'a Value, size: (f64, f64)) -> Option<Stroke> {
        let mut paints = list(&json["strokes"])
            .iter()
            .filter(|paint| paint["visible"].as_bool() != Some(false));
        let paint = self.paint(paints.next()?, size)?;
        if paints.next().is_some() {
            self.note(
                "layer has several strokes; the first was used",
                "layers have several strokes; the first was used",
            );
        }
        if json["individualStrokeWeights"].is_object() {
            self.note(
                "layer has a different stroke width per side; one width was used",
                "layers have a different stroke width per side; one width was used",
            );
        }
        let cap = match word(&json["strokeCap"]) {
            "ROUND" => StrokeCap::Round,
            "SQUARE" => StrokeCap::Square,
            "" | "NONE" => StrokeCap::Butt,
            _ => {
                self.note("arrowhead was left out", "arrowheads were left out");
                StrokeCap::Butt
            }
        };
        Some(Stroke {
            paint,
            width: num(&json["strokeWeight"]).unwrap_or(1.0).max(0.0),
            align: match word(&json["strokeAlign"]) {
                "CENTER" => StrokeAlign::Center,
                "OUTSIDE" => StrokeAlign::Outside,
                _ => StrokeAlign::Inside,
            },
            cap,
            join: match word(&json["strokeJoin"]) {
                "ROUND" => StrokeJoin::Round,
                "BEVEL" => StrokeJoin::Bevel,
                _ => StrokeJoin::Miter,
            },
            dash: list(&json["strokeDashes"]).iter().filter_map(num).collect(),
        })
    }

    fn effect(&mut self, json: &Value) -> Option<Effect> {
        if json["visible"].as_bool() == Some(false) {
            return None;
        }
        let radius = num(&json["radius"]).unwrap_or(0.0).max(0.0);
        let shadow = || Shadow {
            x: num(&json["offset"]["x"]).unwrap_or(0.0),
            y: num(&json["offset"]["y"]).unwrap_or(0.0),
            blur: radius,
            spread: num(&json["spread"]).unwrap_or(0.0),
            color: color(&json["color"], 1.0),
        };
        if word(&json["blurType"]) == "PROGRESSIVE" {
            self.note(
                "progressive blur became an even blur",
                "progressive blurs became even blurs",
            );
        }
        match word(&json["type"]) {
            "DROP_SHADOW" => Some(Effect::DropShadow(shadow())),
            "INNER_SHADOW" => Some(Effect::InnerShadow(shadow())),
            "LAYER_BLUR" => Some(Effect::LayerBlur { radius }),
            "BACKGROUND_BLUR" => Some(Effect::BackgroundBlur { radius }),
            "NOISE" => {
                if odd_blend(json) {
                    self.note("blend mode was left out", "blend modes were left out");
                }
                let plain = Noise::default();
                Some(Effect::Noise(Noise {
                    colors: match word(&json["noiseType"]) {
                        "DUOTONE" => Grain::Two,
                        "MULTITONE" => Grain::Many,
                        _ => Grain::One,
                    },
                    color: color(&json["color"], 1.0),
                    second_color: color(&json["secondaryColor"], 1.0),
                    opacity: num(&json["opacity"]).unwrap_or(plain.opacity),
                    size: num(&json["noiseSize"]).unwrap_or(plain.size),
                    density: num(&json["density"]).unwrap_or(plain.density),
                }))
            }
            "TEXTURE" => Some(Effect::Texture(Texture {
                size: num(&json["noiseSize"]).unwrap_or_else(|| Texture::default().size),
                radius,
                clip: json["clipToShape"].as_bool().unwrap_or(false),
            })),
            "GLASS" => {
                let plain = Glass::default();
                let get = |key: &str, or: f64| num(&json[key]).unwrap_or(or);
                Some(Effect::Glass(Glass {
                    light_angle: get("lightAngle", plain.light_angle),
                    light_intensity: get("lightIntensity", plain.light_intensity),
                    refraction: get("refraction", plain.refraction),
                    depth: get("depth", plain.depth),
                    dispersion: get("dispersion", plain.dispersion),
                    frost: radius,
                }))
            }
            _ => {
                self.note(
                    "effect of a kind Newton doesn't have was left out",
                    "effects of kinds Newton doesn't have were left out",
                );
                None
            }
        }
    }

    fn text(&mut self, json: &Value, node: &mut Node) {
        let look = &json["style"];
        if list(&json["characterStyleOverrides"])
            .iter()
            .any(|key| key.as_u64().is_some_and(|key| key != 0))
        {
            self.note(
                "text mixes several styles; the first style was used",
                "texts mix several styles; the first style was used",
            );
        }
        if word(&look["textCase"]).starts_with("SMALL_CAPS") {
            self.note("small caps text is plain", "small caps texts are plain");
        }
        let plain = TextStyle::default();
        let size = num(&look["fontSize"])
            .filter(|s| *s > 0.0)
            .unwrap_or(plain.size);
        let family = word(&look["fontFamily"]);
        let style = TextStyle {
            family: if family.is_empty() {
                plain.family
            } else {
                family.to_owned()
            },
            size,
            weight: num(&look["fontWeight"]).map_or(400, |w| w.clamp(1.0, 1000.0) as u16),
            italic: look["italic"].as_bool().unwrap_or(false),
            line_height: num(&look["lineHeightPx"]).map_or(plain.line_height, |px| px / size),
            letter_spacing: num(&look["letterSpacing"]).unwrap_or(0.0),
            decoration: match word(&look["textDecoration"]) {
                "UNDERLINE" => Decoration::Underline,
                "STRIKETHROUGH" => Decoration::Strikethrough,
                _ => Decoration::None,
            },
        };
        node.text = Some(Text {
            content: cased(word(&json["characters"]), word(&look["textCase"])),
            saved_style: None,
            style,
            align: match word(&look["textAlignHorizontal"]) {
                "CENTER" => TextAlign::Center,
                "RIGHT" => TextAlign::Right,
                "JUSTIFIED" => TextAlign::Justify,
                _ => TextAlign::Left,
            },
            vertical: match word(&look["textAlignVertical"]) {
                "CENTER" => TextVertical::Middle,
                "BOTTOM" => TextVertical::Bottom,
                _ => TextVertical::Top,
            },
            ..Text::default()
        });
        let resize = look["textAutoResize"]
            .as_str()
            .unwrap_or_else(|| word(&json["textAutoResize"]));
        if resize == "WIDTH_AND_HEIGHT" {
            node.sizing_x = Sizing::Hug;
        }
        if matches!(resize, "WIDTH_AND_HEIGHT" | "HEIGHT") {
            node.sizing_y = Sizing::Hug;
        }
    }

    /// Takes the geometry Figma worked out; false when there is none to take.
    fn outline(&mut self, json: &Value, node: &mut Node) -> bool {
        let view = [node.width, node.height];
        let mut outline = outline(&json["fillGeometry"], view);
        if outline.is_none() {
            outline = self::outline(&json["strokeGeometry"], view);
            // That geometry is the stroke's own shape, so the stroke's paint fills it.
            if outline.is_some() {
                node.fills = node.stroke.take().map(|s| s.paint).into_iter().collect();
                self.note(
                    "open vector became a filled outline of its stroke",
                    "open vectors became filled outlines of their strokes",
                );
            }
        }
        if json["fillOverrideTable"]
            .as_object()
            .is_some_and(|table| !table.is_empty())
        {
            self.note(
                "vector with several fill colors uses one",
                "vectors with several fill colors use one",
            );
        }
        let found = outline.is_some();
        if !found {
            self.note(
                "vector without geometry was skipped",
                "vectors without geometry were skipped",
            );
        }
        node.outline = outline;
        found
    }

    /// Auto layout, sizing and constraints.
    fn arrangement(&mut self, json: &Value, flow: Option<Direction>, node: &mut Node) {
        let own = match word(&json["layoutMode"]) {
            "HORIZONTAL" => Some(Direction::Row),
            "VERTICAL" => Some(Direction::Column),
            "GRID" => {
                self.note("grid layout was left out", "grid layouts were left out");
                None
            }
            _ => None,
        };
        if node.kind.is_frame() {
            node.layout = own.map(|direction| self.auto_layout(json, direction));
        }
        let own = node.layout.map(|layout| layout.direction);
        for (axis, key, sizing) in [
            (Direction::Row, "layoutSizingHorizontal", &mut node.sizing_x),
            (
                Direction::Column,
                "layoutSizingVertical",
                &mut node.sizing_y,
            ),
        ] {
            *sizing = match word(&json[key]) {
                "FIXED" => Sizing::Fixed,
                "HUG" => Sizing::Hug,
                "FILL" => Sizing::Fill,
                // Older files say the same thing in several fields.
                _ => older_sizing(json, axis, own, flow).unwrap_or(*sizing),
            };
        }
        node.floating = word(&json["layoutPositioning"]) == "ABSOLUTE";
        let pin = |side: &str| match side {
            "RIGHT" | "BOTTOM" => Pin::End,
            "LEFT_RIGHT" | "TOP_BOTTOM" => Pin::Both,
            "CENTER" => Pin::Center,
            "SCALE" => Pin::Scale,
            _ => Pin::Start,
        };
        node.pin_x = pin(word(&json["constraints"]["horizontal"]));
        node.pin_y = pin(word(&json["constraints"]["vertical"]));
    }

    fn auto_layout(&mut self, json: &Value, direction: Direction) -> AutoLayout {
        let amount = |key: &str| num(&json[key]).unwrap_or(0.0);
        let gap = amount("itemSpacing");
        let wrap = word(&json["layoutWrap"]) == "WRAP";
        if gap < 0.0 {
            self.note(
                "layout with overlapping items lost the overlap",
                "layouts with overlapping items lost the overlap",
            );
        }
        if wrap && num(&json["counterAxisSpacing"]).is_some_and(|other| (other - gap).abs() > 0.01)
        {
            self.note(
                "wrapped layout uses one gap for items and rows",
                "wrapped layouts use one gap for items and rows",
            );
        }
        let align = match word(&json["counterAxisAlignItems"]) {
            "CENTER" => Align::Center,
            "MAX" => Align::End,
            "BASELINE" => {
                self.note(
                    "baseline alignment became bottom alignment",
                    "baseline alignments became bottom alignments",
                );
                Align::End
            }
            _ => Align::Start,
        };
        AutoLayout {
            direction,
            gap: gap.max(0.0),
            padding: ["paddingTop", "paddingRight", "paddingBottom", "paddingLeft"].map(amount),
            distribute: match word(&json["primaryAxisAlignItems"]) {
                "CENTER" => Distribute::Center,
                "MAX" => Distribute::End,
                "SPACE_BETWEEN" => Distribute::SpaceBetween,
                _ => Distribute::Start,
            },
            align,
            wrap,
        }
    }

    /// Components after the ones they use.
    fn order(
        &self,
        id: &'a str,
        depth: usize,
        seen: &mut HashSet<&'a str>,
        order: &mut Vec<&'a str>,
    ) {
        if depth >= DEEPEST || !seen.insert(id) {
            return;
        }
        let mut inside: Vec<&'a Value> = self.components.get(id).copied().into_iter().collect();
        while let Some(json) = inside.pop() {
            let used = word(&json["componentId"]);
            if self.components.contains_key(used) {
                self.order(used, depth + 1, seen, order);
            }
            inside.extend(list(&json["children"]));
        }
        order.push(id);
    }

    /// Swaps a waiting frame for a real instance, then applies what the instance changes.
    fn instantiate(&mut self, document: &mut Document, placeholder: NodeId, json: &'a Value) {
        let Some(wanted) = document.node(placeholder).cloned() else {
            return;
        };
        let Some(parent) = wanted.parent else {
            return;
        };
        let Some(&component) = self.ids.get(word(&json["componentId"])) else {
            self.note(
                "instance of a component that was skipped became an empty frame",
                "instances of components that were skipped became empty frames",
            );
            return;
        };
        let index = document
            .node(parent)
            .and_then(|p| p.children.iter().position(|c| *c == placeholder));
        let Ok(id) = document.add_instance(component, parent, index, (wanted.x, wanted.y)) else {
            // A refused instance may already be in the tree.
            let stray = index.and_then(|i| document.node(parent)?.children.get(i).copied());
            if let Some(stray) = stray.filter(|s| *s != placeholder) {
                if let Some(parent) = document.raw(parent) {
                    parent.children.retain(|child| *child != stray);
                }
                document.drop_node(stray);
            }
            self.links.push((placeholder, json));
            self.note(
                "instance that would contain itself became an empty frame",
                "instances that would contain themselves became empty frames",
            );
            return;
        };
        if let Some(parent) = document.raw(parent) {
            parent.children.retain(|child| *child != placeholder);
        }
        document.drop_node(placeholder);
        self.ids.insert(word(&json["id"]), id);
        self.apply(document, id, json, &wanted, true);
    }

    /// Records how a part of an instance differs from its component.
    fn apply(
        &mut self,
        document: &mut Document,
        id: NodeId,
        json: &'a Value,
        wanted: &Node,
        root: bool,
    ) {
        let Some(current) = document.node(id) else {
            return;
        };
        if current.kind == Kind::Instance && !root {
            let other = self.ids.get(word(&json["componentId"])).copied();
            if other.is_none() {
                self.note(
                    "swap to a component from another file was left out",
                    "swaps to components from other files were left out",
                );
                return;
            }
            let old = current.component;
            if other != old && other.is_some_and(|other| document.swap(id, other).is_err()) {
                // A refused swap has already been written down, and would never stop unfolding.
                if let Some(node) = document.raw(id) {
                    node.component = old;
                    node.overrides.remove(&Field::Component);
                }
                self.note(
                    "swap that would make a component contain itself was left out",
                    "swaps that would make components contain themselves were left out",
                );
                return;
            }
        }
        let Some(current) = document.node(id) else {
            return;
        };
        if !current.kind.fits_children() {
            let pick = |sizing, new: f64, old: f64| {
                if sizing == Sizing::Fixed && (new - old).abs() > 0.01 {
                    new
                } else {
                    old
                }
            };
            let width = pick(wanted.sizing_x, wanted.width, current.width);
            let height = pick(wanted.sizing_y, wanted.height, current.height);
            // The node was just read, so it is there to resize.
            let _ = document.resize(id, width, height);
        }
        let _ = document.update(id, |node| {
            if node.text.is_some() && wanted.text.is_some() {
                node.text.clone_from(&wanted.text);
            }
            node.fills.clone_from(&wanted.fills);
            node.stroke.clone_from(&wanted.stroke);
            node.effects.clone_from(&wanted.effects);
            node.opacity = wanted.opacity;
            node.visible = wanted.visible;
            node.radius = wanted.radius;
            node.layout = wanted.layout;
            node.sizing_x = wanted.sizing_x;
            node.sizing_y = wanted.sizing_y;
            if root {
                node.name.clone_from(&wanted.name);
                (node.x, node.y, node.rotation) = (wanted.x, wanted.y, wanted.rotation);
                (node.pin_x, node.pin_y) = (wanted.pin_x, wanted.pin_y);
                (node.locked, node.floating) = (wanted.locked, wanted.floating);
            }
        });
        self.copied_links.push((id, json));
        self.apply_inside(document, id, json);
    }

    fn apply_inside(&mut self, document: &mut Document, id: NodeId, json: &'a Value) {
        let Some(node) = document.node(id) else {
            return;
        };
        let mirrored = node.children.clone();
        let flow = node.layout.map(|layout| layout.direction);
        let children = list(&json["children"]).iter();
        for (place, child) in children.enumerate() {
            // The last part of an id such as "I12:3;4:5" is the layer in the component.
            let original = word(&child["id"]).rsplit(';').next().unwrap_or_default();
            let target = self
                .ids
                .get(original)
                .and_then(|source| mirrored.iter().find(|m| mirrors(document, **m, *source)))
                .or_else(|| mirrored.get(place))
                .copied();
            let Some(wanted) = self.node(child, Affine::IDENTITY, Point::ZERO, flow) else {
                continue;
            };
            let fits = |kind: Kind| {
                target
                    .and_then(|t| document.node(t))
                    .is_some_and(|n| n.kind == kind || (n.kind.is_frame() && kind.is_frame()))
            };
            if let Some(target) = target.filter(|_| fits(wanted.kind)) {
                self.apply(document, target, child, &wanted, false);
            } else {
                self.note(
                    "change inside an instance couldn't be matched",
                    "changes inside instances couldn't be matched",
                );
            }
        }
    }

    /// Prototype links, once every target exists.
    fn link(&mut self, document: &mut Document) {
        for (id, json) in std::mem::take(&mut self.links) {
            let links = self.interactions(json);
            let _ = document.update(id, |node| node.interactions = links);
        }
        for (id, json) in std::mem::take(&mut self.copied_links) {
            let links = self.interactions(json);
            let inherited = document
                .node(id)
                .and_then(|n| document.node(n.source.or(n.component)?))
                .is_some_and(|source| source.interactions == links);
            if !inherited {
                let _ = document.update(id, |node| node.interactions = links);
            }
        }
    }

    fn interactions(&mut self, json: &Value) -> Vec<Interaction> {
        let mut found = Vec::new();
        for entry in list(&json["interactions"]) {
            let trigger = match word(&entry["trigger"]["type"]) {
                "ON_CLICK" => Trigger::Click,
                "ON_HOVER" | "MOUSE_ENTER" => Trigger::Hover,
                "ON_PRESS" => Trigger::Press,
                "AFTER_TIMEOUT" => Trigger::Delay,
                _ => {
                    self.note(
                        "prototype trigger Newton doesn't have was left out",
                        "prototype triggers Newton doesn't have were left out",
                    );
                    continue;
                }
            };
            let mut actions = list(&entry["actions"]).iter().filter(|a| a.is_object());
            let Some(first) = actions.next() else {
                continue;
            };
            if actions.next().is_some() {
                self.note(
                    "trigger with several actions kept the first",
                    "triggers with several actions kept the first",
                );
            }
            let Some(action) = self.action(first) else {
                self.note(
                    "prototype action couldn't be imported",
                    "prototype actions couldn't be imported",
                );
                continue;
            };
            let delay = num(&entry["trigger"]["timeout"]).filter(|_| trigger == Trigger::Delay);
            found.push(Interaction {
                trigger,
                delay_ms: delay.map_or(0, |ms| ms.round() as u32),
                action,
                transition: transition(&first["transition"]),
            });
        }
        found
    }

    fn action(&self, json: &Value) -> Option<Action> {
        match word(&json["type"]) {
            "BACK" => Some(Action::Back),
            "CLOSE" => Some(Action::CloseOverlay),
            "NODE" => {
                let target = *self.ids.get(word(&json["destinationId"]))?;
                match word(&json["navigation"]) {
                    "NAVIGATE" => Some(Action::GoTo { target }),
                    "OVERLAY" => Some(Action::OpenOverlay { target }),
                    "CHANGE_TO" => Some(Action::ChangeVariant { target }),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

fn num(value: &Value) -> Option<f64> {
    value.as_f64().filter(|n| n.abs() <= FARTHEST)
}

fn word(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

/// Rounds away floating point dust from going through matrices.
fn tidy(value: f64) -> f64 {
    let rounded = (value * 1000.0).round() / 1000.0;
    if rounded == 0.0 { 0.0 } else { rounded }
}

fn corner(json: &Value) -> Point {
    let bounds = &json["absoluteBoundingBox"];
    Point::new(
        num(&bounds["x"]).unwrap_or(0.0),
        num(&bounds["y"]).unwrap_or(0.0),
    )
}

/// Components that can stay components, meaning those not inside another one.
fn find_components<'a>(json: &'a Value, depth: usize, found: &mut Vec<(&'a str, &'a Value)>) {
    if word(&json["type"]) == "COMPONENT" {
        found.push((word(&json["id"]), json));
    } else if depth <= DEEPEST {
        for child in list(&json["children"]) {
            find_components(child, depth + 1, found);
        }
    }
}

/// `State=Hover, Size=Large` as property values.
fn variant(name: &str) -> BTreeMap<String, String> {
    name.split(',')
        .map(|part| part.split_once('=').unwrap_or(("Variant", part)))
        .map(|(key, value)| (key.trim().to_owned(), value.trim().to_owned()))
        .collect()
}

/// Whether an ellipse is a full one rather than an arc or ring.
fn whole(arc: &Value) -> bool {
    let start = num(&arc["startingAngle"]).unwrap_or(0.0);
    let end = num(&arc["endingAngle"]).unwrap_or(std::f64::consts::TAU);
    num(&arc["innerRadius"]).unwrap_or(0.0) <= 0.0
        && (end - start).abs() >= std::f64::consts::TAU - 1e-3
}

fn odd_blend(json: &Value) -> bool {
    !matches!(word(&json["blendMode"]), "" | "NORMAL" | "PASS_THROUGH")
}

fn color(json: &Value, opacity: f64) -> Color {
    let channel = |value: f64| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    let part = |key: &str| channel(num(&json[key]).unwrap_or(0.0));
    let alpha = num(&json["a"]).unwrap_or(1.0) * opacity;
    Color([part("r"), part("g"), part("b"), channel(alpha)])
}

/// Figma gives three handles as fractions of the box: start, end and the width of the bands.
fn gradient(json: &Value, size: (f64, f64), opacity: f64, radial: bool) -> Option<Paint> {
    let size = Vec2::new(size.0.max(1.0), size.1.max(1.0));
    let handle = |i: usize| {
        let at = &json["gradientHandlePositions"][i];
        Some(Point::new(num(&at["x"])? * size.x, num(&at["y"])? * size.y))
    };
    let stops: Vec<Stop> = list(&json["gradientStops"])
        .iter()
        .map(|stop| Stop {
            at: num(&stop["position"]).unwrap_or(0.0).clamp(0.0, 1.0) as f32,
            color: color(&stop["color"], opacity),
        })
        .collect();
    let (from, end) = (handle(0)?, handle(1)?);
    if stops.is_empty() {
        return None;
    }
    let fraction = |p: Point| [tidy(p.x / size.x), tidy(p.y / size.y)];
    if radial {
        return Some(Paint::Radial {
            stops,
            center: fraction(from),
            radius: tidy((end - from).hypot() / size.x.max(size.y)),
        });
    }
    // Newton's bands are square to the line, so the end point moves to keep Figma's angle.
    let to = handle(2)
        .map(|width| {
            let across = (width - from).turn_90();
            from + across * ((end - from).dot(across) / across.hypot2())
        })
        .filter(|to| to.x.is_finite() && to.y.is_finite())
        .unwrap_or(end);
    Some(Paint::Linear {
        stops,
        from: fraction(from),
        to: fraction(to),
    })
}

fn outline(geometry: &Value, view: [f64; 2]) -> Option<Outline> {
    let mut path = BezPath::new();
    let mut even_odd = false;
    for part in list(geometry) {
        if let Ok(shape) = BezPath::from_svg(word(&part["path"]))
            && shape.is_finite()
        {
            path.extend(shape);
            even_odd |= word(&part["windingRule"]) == "EVENODD";
        }
    }
    (!path.elements().is_empty()).then_some(Outline {
        path,
        view,
        even_odd,
    })
}

fn cased(text: &str, case: &str) -> String {
    let text = text.replace('\u{2028}', "\n");
    match case {
        "UPPER" => text.to_uppercase(),
        "LOWER" => text.to_lowercase(),
        "TITLE" => {
            let mut starts = true;
            text.chars()
                .flat_map(|c| {
                    let first = std::mem::replace(&mut starts, c.is_whitespace());
                    let upper = first.then(|| c.to_uppercase());
                    let same = (!first).then_some(c);
                    upper.into_iter().flatten().chain(same)
                })
                .collect()
        }
        _ => text,
    }
}

fn older_sizing(
    json: &Value,
    axis: Direction,
    own: Option<Direction>,
    flow: Option<Direction>,
) -> Option<Sizing> {
    if let Some(flow) = flow {
        let grows = flow == axis && num(&json["layoutGrow"]) == Some(1.0);
        let stretches = flow != axis && word(&json["layoutAlign"]) == "STRETCH";
        if grows || stretches {
            return Some(Sizing::Fill);
        }
    }
    let mode = if own? == axis {
        "primaryAxisSizingMode"
    } else {
        "counterAxisSizingMode"
    };
    Some(if word(&json[mode]) == "FIXED" {
        Sizing::Fixed
    } else {
        Sizing::Hug
    })
}

fn mirrors(document: &Document, id: NodeId, source: NodeId) -> bool {
    std::iter::successors(document.node(id).and_then(|n| n.source), |at| {
        document.node(*at)?.source
    })
    .take(DEEPEST)
    .any(|at| at == source)
}

fn transition(json: &Value) -> Transition {
    let plain = Transition::default();
    let kind = match word(&json["type"]) {
        _ if json["matchLayers"].as_bool() == Some(true) => TransitionKind::Smart,
        "DISSOLVE" => TransitionKind::Dissolve,
        "SMART_ANIMATE" => TransitionKind::Smart,
        "MOVE_IN" | "MOVE_OUT" | "SLIDE_IN" | "SLIDE_OUT" => TransitionKind::Slide,
        "PUSH" => TransitionKind::Push,
        _ => return plain,
    };
    let easing = match word(&json["easing"]["type"]) {
        "LINEAR" => Easing::Linear,
        "EASE_IN" | "EASE_IN_BACK" => Easing::EaseIn,
        "EASE_IN_AND_OUT" | "EASE_IN_AND_OUT_BACK" => Easing::EaseInOut,
        "GENTLE" | "GENTLE_SPRING" | "QUICK" | "BOUNCY" | "SLOW" | "CUSTOM_SPRING" => {
            Easing::Spring
        }
        _ => Easing::EaseOut,
    };
    Transition {
        kind,
        // Figma names the way things move; Newton names the side they come from.
        from: match word(&json["direction"]) {
            "RIGHT" => Edge::Left,
            "TOP" => Edge::Bottom,
            "BOTTOM" => Edge::Top,
            _ => Edge::Right,
        },
        easing,
        duration_ms: num(&json["duration"]).map_or(plain.duration_ms, |ms| ms.round() as u32),
    }
}
