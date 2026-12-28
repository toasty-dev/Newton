//! The Design tab: properties of whatever is selected.

use std::sync::Arc;

use eframe::egui::{
    self, Align as Side, Button, Layout, Popup, ScrollArea, Sense, Stroke, TextEdit, Ui, vec2,
};

use super::paint::{self, Asked};
use super::pen;
use super::state::{Request, State};
use super::theme::{self, icon};
use super::widgets::{self, Range, dropdown, icon_button, number, section};
use crate::document::{
    Align, AutoLayout, Color, Decoration, Direction, Distribute, Document, Effect, Glass, Grain,
    Kind, Node, NodeId, Noise, Paint, Pin, Problem, Shadow, Sizing, Stroke as Line, StrokeAlign,
    StrokeCap, Text, TextAlign, TextStyle, TextVertical, Texture, problem,
};
use crate::mcp::workspace::Workspace;
use crate::render::painter::opaque;

const FULL: f32 = 240.0;
const HALF: f32 = 116.0;

const WEIGHTS: [(u16, &str); 9] = [
    (100, "Thin"),
    (200, "Extra light"),
    (300, "Light"),
    (400, "Regular"),
    (500, "Medium"),
    (600, "Semibold"),
    (700, "Bold"),
    (800, "Extra bold"),
    (900, "Black"),
];

struct Panel<'a> {
    state: &'a mut State,
    workspace: &'a mut Workspace,
    document: Arc<Document>,
    ids: Vec<NodeId>,
}

pub fn show(ui: &mut Ui, state: &mut State, workspace: &mut Workspace) {
    let document = Arc::clone(workspace.session.document());
    let ids = workspace.selection.clone();
    let mut panel = Panel {
        state,
        workspace,
        document,
        ids,
    };
    ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        // Fields keep their focus only while the same nodes are selected.
        ui.push_id(panel.ids.clone(), |ui| panel.show(ui));
    });
}

fn labels<T: Copy>(options: &[(T, &str)]) -> Vec<(T, String)> {
    options
        .iter()
        .map(|(value, label)| (*value, (*label).to_owned()))
        .collect()
}

impl Panel<'_> {
    fn nodes(&self) -> impl Iterator<Item = &Node> {
        self.ids.iter().filter_map(|id| self.document.node(*id))
    }

    /// The value all selected nodes have, or `None` when they differ.
    fn shared<T: PartialEq>(&self, get: impl Fn(&Node) -> T) -> Option<T> {
        let mut values = self.nodes().map(get);
        let first = values.next()?;
        values.all(|value| value == first).then_some(first)
    }

    fn shared_number(&self, get: impl Fn(&Node) -> f64) -> Option<f64> {
        self.shared(|node| (get(node) * 100.0).round())
            .map(|value| value / 100.0)
    }

    fn all(&self, check: impl Fn(&Node) -> bool) -> bool {
        self.nodes().all(check)
    }

    fn parent_of(&self, node: &Node) -> Option<&Node> {
        self.document.node(node.parent?)
    }

    /// Changes every selected node. Edits with the same key close together undo as one.
    fn change(&mut self, key: &str, change: impl Fn(&mut Node)) {
        self.edit(key, |document, id| document.update(id, &change));
    }

    fn edit(&mut self, key: &str, change: impl Fn(&mut Document, NodeId) -> Result<(), Problem>) {
        let ids = &self.ids;
        let result = self.workspace.session.edit_merged(key, |document| {
            ids.iter().try_for_each(|id| change(document, *id))
        });
        self.state.attempt(result);
    }

    fn show(&mut self, ui: &mut Ui) {
        if self.ids.is_empty() {
            self.page(ui);
            return;
        }
        self.place(ui);
        self.component(ui);
        self.auto_layout(ui);
        if self.all(|node| node.kind == Kind::Text) {
            self.text(ui);
        }
        self.appearance(ui);
        if self.all(|node| node.kind != Kind::Group && node.kind != Kind::Line) {
            self.fills(ui);
        }
        if self.all(|node| node.kind != Kind::Group) {
            self.stroke(ui);
        }
        self.effects(ui);
        self.export(ui);
    }

    fn page(&mut self, ui: &mut Ui) {
        self.ids = vec![self.workspace.page];
        section(
            ui,
            "Page",
            |_| {},
            |ui| {
                let fill = self.shared(|page| page.fills.first().cloned()).flatten();
                let paint = fill.unwrap_or(Paint::Solid {
                    color: Color([24, 24, 26, 255]),
                });
                let color = self.document.color(&paint).unwrap_or(Color::BLACK);
                ui.horizontal(|ui| {
                    let picked = paint::plain(ui, &self.document, color, "Page color")
                        .or_else(|| paint::hex(ui, color, 100.0));
                    if let Some(color) = picked {
                        self.change("page color", |page| {
                            page.fills = vec![Paint::Solid { color }];
                        });
                    }
                });
            },
        );
        self.saved_colors(ui);
        self.saved_text(ui);
        self.export(ui);
    }

    fn saved_colors(&mut self, ui: &mut Ui) {
        let document = Arc::clone(&self.document);
        let mut add = false;
        section(
            ui,
            "Colors",
            |ui| add = icon_button(ui, icon::PLUS, "Add color", false).clicked(),
            |ui| {
                for (name, color) in &document.colors {
                    ui.push_id(name, |ui| {
                        ui.horizontal(|ui| {
                            if let Some(color) = paint::plain(ui, &document, *color, name) {
                                let result = self.workspace.session.edit_merged(name, |d| {
                                    d.colors.insert(name.clone(), color);
                                    Ok(())
                                });
                                self.state.attempt(result);
                            }
                            if let Some(to) = renamed(ui, name, 172.0) {
                                let result = self
                                    .workspace
                                    .session
                                    .edit(|document| document.rename_color(name, &to));
                                self.state.attempt(result);
                            }
                            if icon_button(ui, icon::MINUS, "Remove color", false).clicked() {
                                let result = self
                                    .workspace
                                    .session
                                    .edit(|document| document.remove_color(name));
                                self.state.attempt(result);
                            }
                        });
                    });
                }
            },
        );
        if add {
            self.save_color(Color([56, 132, 255, 255]));
        }
    }

    fn save_color(&mut self, color: Color) -> Option<String> {
        let name = free_name("Color", |name| self.document.colors.contains_key(name));
        let result = self.workspace.session.edit(|document| {
            document.colors.insert(name.clone(), color);
            Ok(())
        });
        self.state.attempt(result).map(|()| name)
    }

    fn saved_text(&mut self, ui: &mut Ui) {
        let document = Arc::clone(&self.document);
        let mut add = false;
        section(
            ui,
            "Text styles",
            |ui| add = icon_button(ui, icon::PLUS, "Add text style", false).clicked(),
            |ui| {
                for (name, style) in &document.text_styles {
                    ui.push_id(name, |ui| {
                        ui.horizontal(|ui| {
                            let button = icon_button(ui, icon::TEXT, name, false);
                            Popup::from_toggle_button_response(&button)
                                .align(egui::RectAlign::LEFT_START)
                                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                                .show(|ui| {
                                    ui.set_width(FULL);
                                    let mut style = style.clone();
                                    if self.typeface(ui, Some(&style.clone()), &mut style) {
                                        let result =
                                            self.workspace.session.edit_merged(name, |d| {
                                                d.text_styles.insert(name.clone(), style);
                                                Ok(())
                                            });
                                        self.state.attempt(result);
                                    }
                                });
                            if let Some(to) = renamed(ui, name, 166.0) {
                                let result = self
                                    .workspace
                                    .session
                                    .edit(|document| rename_style(document, name, &to));
                                self.state.attempt(result);
                            }
                            if icon_button(ui, icon::MINUS, "Remove text style", false).clicked() {
                                let result = self
                                    .workspace
                                    .session
                                    .edit(|document| document.remove_text_style(name));
                                self.state.attempt(result);
                            }
                        });
                    });
                }
            },
        );
        if add {
            self.save_text(TextStyle::default());
        }
    }

    fn save_text(&mut self, style: TextStyle) -> Option<String> {
        let name = free_name("Text style", |name| {
            self.document.text_styles.contains_key(name)
        });
        let result = self.workspace.session.edit(|document| {
            document.text_styles.insert(name.clone(), style);
            Ok(())
        });
        self.state.attempt(result).map(|()| name)
    }

    fn place(&mut self, ui: &mut Ui) {
        let flows = self.nodes().any(|node| {
            !node.floating
                && self
                    .parent_of(node)
                    .is_some_and(|parent| parent.layout.is_some())
        });
        let fixed = flows || self.nodes().any(|node| node.source.is_some());
        section(
            ui,
            "Position and size",
            |_| {},
            |ui| {
                ui.add_enabled_ui(!fixed, |ui| {
                    ui.horizontal(|ui| {
                        let now = self.shared_number(|node| node.x);
                        if let Some(x) = number(ui, "X  ", "Left", HALF, now, Range::ANY) {
                            self.change("x", |node| node.x = x);
                        }
                        let now = self.shared_number(|node| node.y);
                        if let Some(y) = number(ui, "Y  ", "Top", HALF, now, Range::ANY) {
                            self.change("y", |node| node.y = y);
                        }
                    });
                });
                ui.horizontal(|ui| {
                    let now = self.shared_number(|node| node.width);
                    if let Some(width) = number(ui, "W  ", "Width", HALF, now, Range::SIZE) {
                        self.edit("width", |document, id| {
                            let height = document.get(id)?.height;
                            document.resize(id, width, height)
                        });
                    }
                    let now = self.shared_number(|node| node.height);
                    if let Some(height) = number(ui, "H  ", "Height", HALF, now, Range::SIZE) {
                        self.edit("height", |document, id| {
                            let width = document.get(id)?.width;
                            document.resize(id, width, height)
                        });
                    }
                });
                self.sizing(ui);
                ui.horizontal(|ui| {
                    let now = self.shared_number(|node| node.rotation);
                    let label = "Angle ";
                    if let Some(turn) = number(ui, label, "Rotation", HALF, now, Range::DEGREES) {
                        self.change("rotation", |node| node.rotation = turn);
                    }
                    let in_layout =
                        self.all(|node| self.parent_of(node).is_some_and(|p| p.layout.is_some()));
                    if in_layout {
                        let mut floating = self.shared(|node| node.floating).unwrap_or_default();
                        if ui.checkbox(&mut floating, "Free position").changed() {
                            self.change("floating", |node| node.floating = floating);
                        }
                    }
                });
                let pinned = !flows
                    && self.all(|node| {
                        node.source.is_none()
                            && self
                                .parent_of(node)
                                .is_some_and(|p| p.kind.is_frame() && p.kind != Kind::VariantSet)
                    });
                if pinned {
                    self.pins(ui);
                }
            },
        );
    }

    fn sizing(&mut self, ui: &mut Ui) {
        let hugs = self.all(|node| node.layout.is_some() || node.is_block_text());
        let fills = self
            .all(|node| !node.floating && self.parent_of(node).is_some_and(|p| p.layout.is_some()));
        if !hugs && !fills {
            return;
        }
        let mut options = vec![(Sizing::Fixed, "Fixed".to_owned())];
        if hugs {
            options.push((Sizing::Hug, "Fit content".to_owned()));
        }
        if fills {
            options.push((Sizing::Fill, "Fill".to_owned()));
        }
        ui.horizontal(|ui| {
            let now = self.shared(|node| node.sizing_x);
            if let Some(sizing) = dropdown(ui, "sizing x", HALF, now.as_ref(), &options) {
                self.change("sizing x", |node| node.sizing_x = sizing);
            }
            let now = self.shared(|node| node.sizing_y);
            if let Some(sizing) = dropdown(ui, "sizing y", HALF, now.as_ref(), &options) {
                self.change("sizing y", |node| node.sizing_y = sizing);
            }
        });
    }

    fn pins(&mut self, ui: &mut Ui) {
        let across = labels(&[
            (Pin::Start, "Left"),
            (Pin::End, "Right"),
            (Pin::Both, "Left and right"),
            (Pin::Center, "Center"),
            (Pin::Scale, "Scale"),
        ]);
        let down = labels(&[
            (Pin::Start, "Top"),
            (Pin::End, "Bottom"),
            (Pin::Both, "Top and bottom"),
            (Pin::Center, "Center"),
            (Pin::Scale, "Scale"),
        ]);
        ui.label(theme::muted("Stays attached to"));
        ui.horizontal(|ui| {
            let now = self.shared(|node| node.pin_x);
            if let Some(pin) = dropdown(ui, "pin x", HALF, now.as_ref(), &across) {
                self.change("pin x", |node| node.pin_x = pin);
            }
            let now = self.shared(|node| node.pin_y);
            if let Some(pin) = dropdown(ui, "pin y", HALF, now.as_ref(), &down) {
                self.change("pin y", |node| node.pin_y = pin);
            }
        });
    }

    fn component(&mut self, ui: &mut Ui) {
        let document = Arc::clone(&self.document);
        let Some(node) = self
            .ids
            .first()
            .filter(|_| self.ids.len() == 1)
            .and_then(|id| document.node(*id))
        else {
            return;
        };
        match node.kind {
            Kind::Instance => self.instance(ui, node),
            Kind::VariantSet => {
                let mut add = false;
                section(
                    ui,
                    "Variants",
                    |ui| add = icon_button(ui, icon::PLUS, "Add variant", false).clicked(),
                    |ui| {
                        for (property, values) in properties(&document, &node.children) {
                            ui.horizontal(|ui| {
                                ui.label(&property);
                                ui.label(theme::muted(values.join(", ")));
                            });
                        }
                    },
                );
                if add {
                    self.add_variant(node);
                }
            }
            Kind::Component if !node.variant.is_empty() => {
                section(
                    ui,
                    "Variant",
                    |_| {},
                    |ui| {
                        for (property, value) in &node.variant {
                            ui.push_id(property, |ui| {
                                ui.horizontal(|ui| {
                                    if let Some(to) = renamed(ui, property, HALF) {
                                        self.rename_property(node, property, &to);
                                    }
                                    if let Some(to) = renamed(ui, value, HALF) {
                                        self.change("variant", |node| {
                                            node.variant.insert(property.clone(), to.clone());
                                        });
                                    }
                                });
                            });
                        }
                        if ui.button("Add property").clicked() {
                            self.add_property(node);
                        }
                    },
                );
            }
            _ => {}
        }
    }

    fn instance(&mut self, ui: &mut Ui, node: &Node) {
        let Some(component) = node.component else {
            return;
        };
        let document = Arc::clone(&self.document);
        let mut visit = false;
        let mut swap = None;
        section(
            ui,
            "Component",
            |ui| {
                visit = icon_button(ui, icon::COMPONENT, "Go to component", false).clicked();
            },
            |ui| {
                let mut options: Vec<(NodeId, String)> = Vec::new();
                for id in document.components() {
                    let name = document.display_name(id);
                    // A set is listed once, standing for whichever variant is in use.
                    let id = if document.variants_of(component).contains(&id) {
                        component
                    } else {
                        id
                    };
                    if !options
                        .iter()
                        .any(|(known, label)| *known == id || *label == name)
                    {
                        options.push((id, name));
                    }
                }
                swap = dropdown(ui, "component", FULL, Some(&component), &options);
                let current = document.node(component).map(|node| &node.variant);
                for (property, values) in properties(&document, &document.variants_of(component)) {
                    ui.horizontal(|ui| {
                        let now = current.and_then(|variant| variant.get(&property));
                        let options: Vec<(String, String)> =
                            values.into_iter().map(|v| (v.clone(), v)).collect();
                        ui.add_sized(
                            vec2(HALF, 26.0),
                            egui::Label::new(theme::muted(&property)).truncate(),
                        );
                        if let Some(value) = dropdown(ui, &property, HALF, now, &options) {
                            swap = document.variant_with(component, &property, &value);
                        }
                    });
                }
            },
        );
        if let Some(to) = swap {
            let id = node.id;
            let result = self
                .workspace
                .session
                .edit(|document| document.swap(id, to));
            self.state.attempt(result);
        }
        if visit && let Some(page) = document.page_of(component) {
            self.workspace.page = page;
            self.state.select(self.workspace, vec![component]);
            super::commands::Command::ZoomSelection.run(self.state, self.workspace);
        }
    }

    fn add_variant(&mut self, set: &Node) {
        let Some(last) = set.children.last().copied() else {
            return;
        };
        let taken = properties(&self.document, &set.children);
        let result = self.workspace.session.edit(|document| {
            let copy = document
                .duplicate(&[last])?
                .first()
                .copied()
                .ok_or_else(|| Problem("the variant couldn't be copied".to_owned()))?;
            let below = document.get(last)?.height + 24.0;
            document.update(copy, |node| {
                node.y += below;
                if let Some((property, values)) = taken.first() {
                    let name = free_name("Variant", |name| values.iter().any(|v| v == name));
                    node.variant.insert(property.clone(), name);
                }
            })?;
            let bottom = document.get(copy).map(|node| node.y + node.height)?;
            document.update(set.id, |set| set.height = set.height.max(bottom + 24.0))?;
            Ok(copy)
        });
        if let Some(copy) = self.state.attempt(result) {
            self.state.select(self.workspace, vec![copy]);
        }
    }

    fn rename_property(&mut self, node: &Node, from: &str, to: &str) {
        let variants = self.document.variants_of(node.id);
        let result = self.workspace.session.edit(|document| {
            for id in variants {
                if document.get(id)?.variant.contains_key(to) {
                    return problem(format!("there is already a property called {to}"));
                }
                document.update(id, |node| {
                    if let Some(value) = node.variant.remove(from) {
                        node.variant.insert(to.to_owned(), value);
                    }
                })?;
            }
            Ok(())
        });
        self.state.attempt(result);
    }

    fn add_property(&mut self, node: &Node) {
        let name = free_name("Property", |name| node.variant.contains_key(name));
        let variants = self.document.variants_of(node.id);
        let result = self.workspace.session.edit(|document| {
            variants.iter().try_for_each(|id| {
                document.update(*id, |node| {
                    node.variant.insert(name.clone(), "Default".to_owned());
                })
            })
        });
        self.state.attempt(result);
    }

    fn auto_layout(&mut self, ui: &mut Ui) {
        if !self.all(|node| node.kind.is_frame() && node.kind != Kind::VariantSet) {
            return;
        }
        let has = self.all(|node| node.layout.is_some());
        let mut toggle = false;
        section(
            ui,
            "Auto layout",
            |ui| {
                toggle = if has {
                    icon_button(ui, icon::MINUS, "Remove auto layout", false).clicked()
                } else {
                    icon_button(ui, icon::PLUS, "Add auto layout", false).clicked()
                };
            },
            |ui| {
                if has {
                    self.layout_fields(ui);
                }
                let mut clip = self.shared(|node| node.clip).unwrap_or_default();
                if ui
                    .checkbox(&mut clip, "Hide content outside the frame")
                    .changed()
                {
                    self.change("clip", |node| node.clip = clip);
                }
            },
        );
        if toggle && has {
            self.change("layout", |node| {
                node.layout = None;
                (node.sizing_x, node.sizing_y) = (Sizing::Fixed, Sizing::Fixed);
            });
        } else if toggle {
            self.edit("layout", |document, id| {
                if document.get(id)?.kind == Kind::Instance {
                    return document.update(id, |node| node.layout = Some(AutoLayout::default()));
                }
                super::commands::add_layout(document, &[id]).map(|_| ())
            });
        }
    }

    fn set_layout(&mut self, key: &str, change: impl Fn(&mut AutoLayout)) {
        self.change(key, |node| {
            if let Some(layout) = &mut node.layout {
                change(layout);
            }
        });
    }

    fn layout_fields(&mut self, ui: &mut Ui) {
        let layout = |node: &Node| node.layout.unwrap_or_default();
        let direction = self.shared(|node| layout(node).direction);
        ui.horizontal(|ui| {
            let options = [
                (Direction::Row, icon::ACROSS, "Side by side"),
                (Direction::Column, icon::DOWNWARD, "Stacked"),
            ];
            if let Some(way) = widgets::choices(ui, direction, &options) {
                self.set_layout("direction", |layout| layout.direction = way);
            }
            if direction == Some(Direction::Row) {
                let wrap = self.shared(|node| layout(node).wrap).unwrap_or_default();
                if icon_button(ui, icon::WRAP, "Wrap to more rows", wrap).clicked() {
                    self.set_layout("wrap", |layout| layout.wrap = !wrap);
                }
            }
        });
        ui.horizontal(|ui| {
            let now = self
                .shared(|node| (layout(node).distribute, layout(node).align))
                .zip(direction);
            if let Some((distribute, align)) = alignment(ui, now) {
                self.set_layout("alignment", |layout| {
                    layout.align = align;
                    if layout.distribute != Distribute::SpaceBetween {
                        layout.distribute = distribute;
                    }
                });
            }
            ui.vertical(|ui| {
                let now = self.shared_number(|node| layout(node).gap);
                let spread =
                    self.shared(|node| layout(node).distribute == Distribute::SpaceBetween);
                ui.add_enabled_ui(spread != Some(true), |ui| {
                    if let Some(gap) = number(ui, "Gap ", "Gap", 148.0, now, Range::SIZE) {
                        self.set_layout("gap", |layout| layout.gap = gap);
                    }
                });
                let mut on = spread.unwrap_or_default();
                if ui.checkbox(&mut on, "Spread out").changed() {
                    self.set_layout("spread", |layout| {
                        layout.distribute = if on {
                            Distribute::SpaceBetween
                        } else {
                            Distribute::Start
                        };
                    });
                }
            });
        });
        self.padding(ui);
    }

    fn padding(&mut self, ui: &mut Ui) {
        let side = |index: usize| move |node: &Node| node.layout.unwrap_or_default().padding[index];
        let open = ui.scope_id().with("padding sides");
        let even = self.shared_number(side(0)) == self.shared_number(side(2))
            && self.shared_number(side(1)) == self.shared_number(side(3));
        let mut apart = ui.data(|data| data.get_temp::<bool>(open)).unwrap_or(!even);
        ui.horizontal(|ui| {
            ui.label(theme::muted("Padding"));
            ui.with_layout(Layout::right_to_left(Side::Center), |ui| {
                if icon_button(ui, icon::SIDES, "Each side separately", apart).clicked() {
                    apart = !apart;
                    ui.data_mut(|data| data.insert_temp(open, apart));
                }
            });
        });
        let pairs: &[[(&str, &str, &[usize]); 2]] = if apart {
            &[
                [("L  ", "Left", &[3]), ("R  ", "Right", &[1])],
                [("T  ", "Top", &[0]), ("B  ", "Bottom", &[2])],
            ]
        } else {
            &[[
                ("H  ", "Left and right", &[1, 3]),
                ("V  ", "Top and bottom", &[0, 2]),
            ]]
        };
        for pair in pairs {
            ui.horizontal(|ui| {
                for (label, name, sides) in pair {
                    let now = self.shared_number(side(sides[0]));
                    if let Some(size) = number(ui, *label, name, HALF, now, Range::SIZE) {
                        self.set_layout(name, |layout| {
                            for side in *sides {
                                layout.padding[*side] = size;
                            }
                        });
                    }
                }
            });
        }
    }

    fn appearance(&mut self, ui: &mut Ui) {
        let rounds = self.all(|node| {
            node.kind.is_frame() || matches!(node.kind, Kind::Rectangle | Kind::Section)
        });
        section(
            ui,
            "Appearance",
            |_| {},
            |ui| {
                let open = ui.scope_id().with("corners");
                let even = self.all(|node| {
                    node.radius
                        .iter()
                        .all(|r| (r - node.radius[0]).abs() < 1e-6)
                });
                let mut apart = ui.data(|data| data.get_temp::<bool>(open)).unwrap_or(!even);
                ui.horizontal(|ui| {
                    let now = self.shared_number(|node| f64::from(node.opacity) * 100.0);
                    let width = if rounds { 103.0 } else { HALF };
                    ui.spacing_mut().item_spacing.x = 5.0;
                    let label = "Opacity ";
                    if let Some(percent) = number(ui, label, "Opacity", width, now, Range::PERCENT)
                    {
                        self.change("opacity", |node| node.opacity = (percent / 100.0) as f32);
                    }
                    if rounds {
                        let now = self.shared_number(|node| node.radius[0]).filter(|_| even);
                        let label = "Radius ";
                        if let Some(radius) =
                            number(ui, label, "Corner radius", 101.0, now, Range::SIZE)
                        {
                            self.change("radius", |node| node.radius = [radius; 4]);
                        }
                        if icon_button(ui, icon::SIDES, "Each corner separately", apart).clicked() {
                            apart = !apart;
                            ui.data_mut(|data| data.insert_temp(open, apart));
                        }
                    }
                });
                if rounds && apart {
                    let corners = [
                        [(0, "TL ", "Top left"), (1, "TR ", "Top right")],
                        [(3, "BL ", "Bottom left"), (2, "BR ", "Bottom right")],
                    ];
                    for pair in corners {
                        ui.horizontal(|ui| {
                            for (index, label, name) in pair {
                                let now = self.shared_number(|node| node.radius[index]);
                                if let Some(radius) =
                                    number(ui, label, name, HALF, now, Range::SIZE)
                                {
                                    self.change(name, |node| node.radius[index] = radius);
                                }
                            }
                        });
                    }
                }
            },
        );
    }

    /// Carries out what the paint picker asked for. `put` stores a new paint in a node.
    fn answer(&mut self, asked: Asked, key: &str, put: impl Fn(&mut Node, Paint)) -> bool {
        if let Some(color) = asked.save
            && let Some(name) = self.save_color(color)
        {
            self.change(key, |node| put(node, Paint::Saved { name: name.clone() }));
        }
        if let Some(paint) = asked.paint {
            self.change(key, |node| put(node, paint.clone()));
        }
        asked.image
    }

    fn fills(&mut self, ui: &mut Ui) {
        let document = Arc::clone(&self.document);
        let fills = self.shared(|node| node.fills.clone());
        let mut add = false;
        section(
            ui,
            "Fill",
            |ui| add = icon_button(ui, icon::PLUS, "Add fill", false).clicked(),
            |ui| {
                let Some(fills) = &fills else {
                    ui.label(theme::muted("Mixed"));
                    return;
                };
                // The topmost paint is drawn last, so it is listed first.
                for (index, paint) in fills.iter().enumerate().rev() {
                    ui.push_id(index, |ui| {
                        let key = format!("fill {index}");
                        let (asked, remove) = paint_row(ui, &document, paint);
                        let image = self.answer(asked, &key, |node, paint| {
                            if let Some(slot) = node.fills.get_mut(index) {
                                *slot = paint;
                            }
                        });
                        if image {
                            self.state.requests.push(Request::FillImage(index));
                        }
                        if remove {
                            self.change("remove fill", |node| {
                                if index < node.fills.len() {
                                    node.fills.remove(index);
                                }
                            });
                        }
                    });
                }
            },
        );
        if add {
            let fresh = Paint::Solid {
                color: Color([217, 217, 217, 255]),
            };
            let mixed = fills.is_none();
            self.change("add fill", |node| {
                if mixed {
                    node.fills.clear();
                }
                node.fills.push(fresh.clone());
            });
        }
    }

    fn stroke(&mut self, ui: &mut Ui) {
        let document = Arc::clone(&self.document);
        let stroke = self.shared(|node| node.stroke.clone());
        let mut add = false;
        section(
            ui,
            "Stroke",
            |ui| {
                if !matches!(stroke, Some(Some(_))) {
                    add = icon_button(ui, icon::PLUS, "Add stroke", false).clicked();
                }
            },
            |ui| match &stroke {
                Some(Some(stroke)) => {
                    let (asked, remove) = paint_row(ui, &document, &stroke.paint);
                    if self.answer(asked, "stroke color", |node, paint| {
                        if let Some(stroke) = &mut node.stroke {
                            stroke.paint = paint;
                        }
                    }) {
                        self.state.say("Strokes can't hold images");
                    }
                    self.line(ui, stroke);
                    if remove {
                        self.change("remove stroke", |node| node.stroke = None);
                    }
                }
                Some(None) => {}
                None => {
                    ui.label(theme::muted("Mixed"));
                }
            },
        );
        if add {
            self.change("add stroke", |node| {
                node.stroke = Some(Line {
                    align: if node.kind == Kind::Line {
                        StrokeAlign::Center
                    } else {
                        StrokeAlign::Inside
                    },
                    ..Line::default()
                });
            });
        }
    }

    fn set_line(&mut self, key: &str, change: impl Fn(&mut Line)) {
        self.change(key, |node| {
            if let Some(stroke) = &mut node.stroke {
                change(stroke);
            }
        });
    }

    fn line(&mut self, ui: &mut Ui, stroke: &Line) {
        ui.horizontal(|ui| {
            let now = Some(stroke.width);
            if let Some(width) = number(ui, "Width ", "Stroke width", HALF, now, Range::SIZE) {
                self.set_line("stroke width", |stroke| stroke.width = width);
            }
            let sides = labels(&[
                (StrokeAlign::Inside, "Inside"),
                (StrokeAlign::Center, "Center"),
                (StrokeAlign::Outside, "Outside"),
            ]);
            if self.all(|node| node.kind != Kind::Line)
                && let Some(align) = dropdown(ui, "stroke align", HALF, Some(&stroke.align), &sides)
            {
                self.set_line("stroke align", |stroke| stroke.align = align);
            }
        });
        ui.horizontal(|ui| {
            let now = Some(stroke.dash.first().copied().unwrap_or_default());
            if let Some(dash) = number(ui, "Dash ", "Dash length", HALF, now, Range::SIZE) {
                self.set_line("dash", |stroke| {
                    stroke.dash = if dash > 0.0 {
                        vec![dash, stroke.dash.get(1).copied().unwrap_or(dash)]
                    } else {
                        Vec::new()
                    };
                });
            }
            let ends = labels(&[
                (StrokeCap::Butt, "Flat ends"),
                (StrokeCap::Round, "Round ends"),
                (StrokeCap::Square, "Square ends"),
            ]);
            if let Some(cap) = dropdown(ui, "stroke cap", HALF, Some(&stroke.cap), &ends) {
                self.set_line("cap", |stroke| stroke.cap = cap);
            }
        });
    }

    fn effects(&mut self, ui: &mut Ui) {
        let document = Arc::clone(&self.document);
        let effects = self.shared(|node| node.effects.clone());
        let covered = self.all(|node| opaque(&document, node));
        let mut add = false;
        section(
            ui,
            "Effects",
            |ui| add = icon_button(ui, icon::PLUS, "Add effect", false).clicked(),
            |ui| {
                let Some(effects) = &effects else {
                    ui.label(theme::muted("Mixed"));
                    return;
                };
                for (index, effect) in effects.iter().enumerate() {
                    ui.push_id(index, |ui| {
                        let (changed, remove) = effect_row(ui, &document, *effect);
                        let behind =
                            matches!(effect, Effect::BackgroundBlur { .. } | Effect::Glass(_));
                        if behind && covered {
                            ui.label(theme::muted("Hidden by the solid fill"));
                        }
                        if remove {
                            self.change("remove effect", |node| {
                                if index < node.effects.len() {
                                    node.effects.remove(index);
                                }
                            });
                        } else if let Some(effect) = changed {
                            self.change(&format!("effect {index}"), |node| {
                                if let Some(slot) = node.effects.get_mut(index) {
                                    *slot = effect;
                                }
                            });
                        }
                    });
                }
            },
        );
        if add {
            self.change("add effect", |node| {
                node.effects.push(Effect::DropShadow(Shadow::default()));
            });
        }
    }

    fn text(&mut self, ui: &mut Ui) {
        let document = Arc::clone(&self.document);
        let text = |node: &Node| node.text.clone().unwrap_or_default();
        let saved = self.shared(|node| text(node).saved_style);
        let mut keep = false;
        section(
            ui,
            "Text",
            |ui| {
                if saved == Some(None) {
                    keep = icon_button(ui, icon::PLUS, "Save as text style", false).clicked();
                }
            },
            |ui| {
                if !document.text_styles.is_empty() {
                    let mut options = vec![(None, "No saved style".to_owned())];
                    options.extend(
                        document
                            .text_styles
                            .keys()
                            .map(|name| (Some(name.clone()), name.clone())),
                    );
                    if let Some(style) = dropdown(ui, "text style", FULL, saved.as_ref(), &options)
                    {
                        self.change("text style", |node| {
                            if let Some(text) = &mut node.text {
                                // Letting go of a saved style keeps its look.
                                if style.is_none() {
                                    text.style = document.text_style(text).clone();
                                }
                                text.saved_style.clone_from(&style);
                            }
                        });
                    }
                }
                if matches!(saved, Some(None)) || saved.is_none() {
                    let now = self.shared(|node| document.text_style(&text(node)).clone());
                    let first = self
                        .nodes()
                        .next()
                        .map(|node| document.text_style(&text(node)).clone())
                        .unwrap_or_default();
                    let mut style = first.clone();
                    if self.typeface(ui, now.as_ref(), &mut style) {
                        self.change("typeface", |node| {
                            if let Some(text) = &mut node.text {
                                take_changes(&mut text.style, &first, &style);
                                text.saved_style = None;
                            }
                        });
                    }
                }
                self.text_place(ui);
            },
        );
        let first = self
            .nodes()
            .next()
            .map(|node| document.text_style(&text(node)).clone())
            .filter(|_| keep);
        if let Some(name) = first.and_then(|style| self.save_text(style)) {
            self.change("text style", |node| {
                if let Some(text) = &mut node.text {
                    text.saved_style = Some(name.clone());
                }
            });
        }
    }

    /// Font fields. `now` is `None` when the selection differs. Returns true after a change.
    fn typeface(&self, ui: &mut Ui, now: Option<&TextStyle>, style: &mut TextStyle) -> bool {
        let before = style.clone();
        let family = now.map_or("Mixed", |style| &style.family).to_owned();
        if let Some(family) = self.families(ui, &family) {
            style.family = family;
        }
        ui.horizontal(|ui| {
            let mut weights = labels(&WEIGHTS);
            let own = style.weight;
            if !weights.iter().any(|(weight, _)| *weight == own) {
                weights.push((own, own.to_string()));
            }
            let weight = now.map(|style| style.weight);
            if let Some(weight) = dropdown(ui, "weight", HALF, weight.as_ref(), &weights) {
                style.weight = weight;
            }
            let range = Range {
                least: 1.0,
                most: 2000.0,
                ..Range::ANY
            };
            let size = now.map(|style| style.size);
            if let Some(size) = number(ui, "Size ", "Font size", HALF, size, range) {
                style.size = size;
            }
        });
        ui.horizontal(|ui| {
            let range = Range {
                least: 10.0,
                most: 1000.0,
                ..Range::PERCENT
            };
            let height = now.map(|style| style.line_height * 100.0);
            if let Some(height) = number(ui, "Lines ", "Line height", HALF, height, range) {
                style.line_height = height / 100.0;
            }
            let range = Range {
                speed: 0.1,
                ..Range::ANY
            };
            let spacing = now.map(|style| style.letter_spacing);
            if let Some(space) = number(ui, "Letters ", "Letter spacing", HALF, spacing, range) {
                style.letter_spacing = space;
            }
        });
        ui.horizontal(|ui| {
            if icon_button(ui, icon::ITALIC, "Italic", style.italic).clicked() {
                style.italic = !style.italic;
            }
            for (decoration, symbol, name) in [
                (Decoration::Underline, icon::UNDERLINE, "Underline"),
                (Decoration::Strikethrough, icon::STRIKE, "Strikethrough"),
            ] {
                let on = style.decoration == decoration;
                if icon_button(ui, symbol, name, on).clicked() {
                    style.decoration = if on { Decoration::None } else { decoration };
                }
            }
        });
        *style != before
    }

    fn families(&self, ui: &mut Ui, now: &str) -> Option<String> {
        let mut picked = None;
        let button = ui.add_sized(vec2(FULL, 26.0), Button::new(now).truncate());
        let search = ui.scope_id().with("font search");
        let popup = Popup::from_toggle_button_response(&button)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_width(FULL);
                let mut query = ui
                    .data(|data| data.get_temp::<String>(search))
                    .unwrap_or_default();
                let field = TextEdit::singleline(&mut query)
                    .hint_text("Search fonts")
                    .desired_width(f32::INFINITY);
                let field = ui.add(field);
                if ui.memory(|memory| memory.focused().is_none()) {
                    field.request_focus();
                }
                let wanted = query.to_lowercase();
                ui.data_mut(|data| data.insert_temp(search, query));
                let found: Vec<&String> = self
                    .workspace
                    .session
                    .text
                    .families()
                    .iter()
                    .filter(|family| family.to_lowercase().contains(&wanted))
                    .collect();
                ScrollArea::vertical().max_height(300.0).show_rows(
                    ui,
                    22.0,
                    found.len(),
                    |ui, rows| {
                        for family in &found[rows] {
                            let row = Button::selectable(family.as_str() == now, family.as_str());
                            if ui.add_sized(vec2(FULL - 12.0, 22.0), row).clicked() {
                                picked = Some((*family).clone());
                                ui.close();
                            }
                        }
                    },
                );
            });
        if popup.is_none() {
            ui.data_mut(|data| data.remove::<String>(search));
        }
        picked
    }

    fn set_text(&mut self, key: &str, change: impl Fn(&mut Text)) {
        self.change(key, |node| {
            if let Some(text) = &mut node.text {
                change(text);
            }
        });
    }

    /// Where text sits on its path.
    fn path_place(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let now = self.shared_number(|node| {
                node.text
                    .as_ref()
                    .map_or(0.0, |text| text.path_start * 100.0)
            });
            let label = "Start  ";
            if let Some(start) = number(ui, label, "Start on path", HALF, now, Range::PERCENT) {
                self.set_text("path start", |text| text.path_start = start / 100.0);
            }
            let flip = self
                .shared(|node| node.text.as_ref().is_some_and(|text| text.path_flip))
                .unwrap_or_default();
            if icon_button(ui, icon::FLIP, "Other side of the path", flip).clicked() {
                self.set_text("path flip", |text| text.path_flip = !flip);
            }
            if let [id] = self.ids.as_slice()
                && self.nodes().all(|node| node.source.is_none())
                && icon_button(ui, icon::PEN, "Edit path", false).clicked()
            {
                pen::open(self.state, self.workspace, *id);
            }
        });
    }

    fn text_place(&mut self, ui: &mut Ui) {
        let along = self.all(|node| node.outline.is_some());
        if along {
            self.path_place(ui);
        }
        ui.horizontal(|ui| {
            let now = self.shared(|node| node.text.as_ref().map(|text| text.align));
            let options = [
                (TextAlign::Left, icon::TEXT_LEFT, "Align left"),
                (TextAlign::Center, icon::TEXT_CENTER, "Align center"),
                (TextAlign::Right, icon::TEXT_RIGHT, "Align right"),
                (TextAlign::Justify, icon::TEXT_JUSTIFY, "Justify"),
            ];
            // A single line along a path has nothing to justify.
            let options = &options[..if along { 3 } else { 4 }];
            if let Some(align) = widgets::choices(ui, now.flatten(), options) {
                self.set_text("text align", |text| text.align = align);
            }
            let now = self.shared(|node| node.text.as_ref().map(|text| text.vertical));
            let names = if along {
                ["Above path", "On path", "Below path"]
            } else {
                ["Top", "Middle", "Bottom"]
            };
            // Text above a path has the path at its bottom edge.
            let icons = if along {
                [icon::BOTTOM_EDGES, icon::CENTERS_Y, icon::TOP_EDGES]
            } else {
                [icon::TOP_EDGES, icon::CENTERS_Y, icon::BOTTOM_EDGES]
            };
            let options = [
                (TextVertical::Top, icons[0], names[0]),
                (TextVertical::Middle, icons[1], names[1]),
                (TextVertical::Bottom, icons[2], names[2]),
            ];
            if let Some(vertical) = widgets::choices(ui, now.flatten(), &options) {
                self.set_text("text vertical", |text| text.vertical = vertical);
            }
        });
    }

    fn export(&mut self, ui: &mut Ui) {
        section(
            ui,
            "Export",
            |_| {},
            |ui| {
                let id = ui.scope_id().with("export");
                let now = ui.data(|data| data.get_temp::<u8>(id)).unwrap_or(2);
                let options = labels(&[
                    (1, "PNG 1x"),
                    (2, "PNG 2x"),
                    (3, "PNG 3x"),
                    (4, "PNG 4x"),
                    (0, "SVG"),
                ]);
                ui.horizontal(|ui| {
                    if let Some(kind) = dropdown(ui, "export kind", HALF, Some(&now), &options) {
                        ui.data_mut(|data| data.insert_temp(id, kind));
                    }
                    if ui
                        .add_sized(vec2(HALF, 26.0), Button::new("Export"))
                        .clicked()
                    {
                        self.state.requests.push(Request::Export {
                            scale: f64::from(now.max(1)),
                            svg: now == 0,
                        });
                    }
                });
            },
        );
    }
}

/// Applies only what differs, so a mixed selection keeps its other differences.
fn take_changes(style: &mut TextStyle, before: &TextStyle, after: &TextStyle) {
    if after.family != before.family {
        style.family.clone_from(&after.family);
    }
    if after.size.to_bits() != before.size.to_bits() {
        style.size = after.size;
    }
    if after.weight != before.weight {
        style.weight = after.weight;
    }
    if after.italic != before.italic {
        style.italic = after.italic;
    }
    if after.line_height.to_bits() != before.line_height.to_bits() {
        style.line_height = after.line_height;
    }
    if after.letter_spacing.to_bits() != before.letter_spacing.to_bits() {
        style.letter_spacing = after.letter_spacing;
    }
    if after.decoration != before.decoration {
        style.decoration = after.decoration;
    }
}

fn paint_row(ui: &mut Ui, document: &Document, paint: &Paint) -> (Asked, bool) {
    ui.horizontal(|ui| {
        let mut asked = paint::button(ui, document, paint, "Color");
        match paint {
            Paint::Solid { color } => {
                if let Some(color) = paint::hex(ui, *color, 92.0) {
                    asked.paint = Some(Paint::Solid { color });
                }
                let [red, green, blue, alpha] = color.0;
                let now = Some((f64::from(alpha) / 2.55).round());
                if let Some(percent) = number(ui, "", "Opacity", 72.0, now, Range::PERCENT) {
                    let alpha = (percent * 2.55).round() as u8;
                    asked.paint = Some(Paint::Solid {
                        color: Color([red, green, blue, alpha]),
                    });
                }
            }
            Paint::Saved { name } => name_of(ui, name),
            Paint::Linear { .. } => name_of(ui, "Linear gradient"),
            Paint::Radial { .. } => name_of(ui, "Radial gradient"),
            Paint::Image { .. } => name_of(ui, "Image"),
        }
        let remove = icon_button(ui, icon::MINUS, "Remove", false).clicked();
        (asked, remove)
    })
    .inner
}

fn name_of(ui: &mut Ui, name: &str) {
    ui.allocate_ui_with_layout(
        vec2(172.0, 26.0),
        Layout::left_to_right(Side::Center),
        |ui| {
            ui.set_width(172.0);
            ui.add(egui::Label::new(name).truncate());
        },
    );
}

fn free_name(base: &str, taken: impl Fn(&str) -> bool) -> String {
    let mut count = 1;
    loop {
        let name = format!("{base} {count}");
        if !taken(&name) {
            return name;
        }
        count += 1;
    }
}

/// A name that can be edited in place. Returns the new name once it is confirmed.
fn renamed(ui: &mut Ui, name: &str, width: f32) -> Option<String> {
    let id = ui.scope_id().with(("rename", name));
    let mut text = ui
        .data(|data| data.get_temp::<String>(id))
        .unwrap_or_else(|| name.to_owned());
    let response = ui.add_sized(
        vec2(width, 26.0),
        TextEdit::singleline(&mut text).align(egui::Align2::LEFT_CENTER),
    );
    if response.has_focus() {
        ui.data_mut(|data| data.insert_temp(id, text));
        return None;
    }
    if !response.lost_focus() {
        return None;
    }
    ui.data_mut(|data| data.remove::<String>(id));
    let text = text.trim();
    let cancelled = ui.input(|input| input.key_pressed(egui::Key::Escape));
    (!cancelled && !text.is_empty() && text != name).then(|| text.to_owned())
}

fn rename_style(document: &mut Document, from: &str, to: &str) -> Result<(), Problem> {
    if document.text_styles.contains_key(to) {
        return problem(format!("there is already a text style called {to}"));
    }
    let Some(style) = document.text_styles.remove(from) else {
        return Ok(());
    };
    document.text_styles.insert(to.to_owned(), style);
    let users: Vec<NodeId> = document
        .ids()
        .filter(|id| {
            document
                .node(*id)
                .and_then(|node| node.text.as_ref())
                .is_some_and(|text| text.saved_style.as_deref() == Some(from))
        })
        .collect();
    for id in users {
        if let Some(text) = document.raw(id).and_then(|node| node.text.as_mut()) {
            text.saved_style = Some(to.to_owned());
        }
    }
    Ok(())
}

/// Each variant property with the values in use, in the order the variants appear.
fn properties(document: &Document, variants: &[NodeId]) -> Vec<(String, Vec<String>)> {
    let mut found: Vec<(String, Vec<String>)> = Vec::new();
    for node in variants.iter().filter_map(|id| document.node(*id)) {
        for (property, value) in &node.variant {
            let place = found.iter().position(|(known, _)| known == property);
            let place = place.unwrap_or_else(|| {
                found.push((property.clone(), Vec::new()));
                found.len() - 1
            });
            if !found[place].1.contains(value) {
                found[place].1.push(value.clone());
            }
        }
    }
    found
}

/// Nine dots, one for each way content can sit in its frame.
fn alignment(
    ui: &mut Ui,
    now: Option<((Distribute, Align), Direction)>,
) -> Option<(Distribute, Align)> {
    let (area, _) = ui.allocate_exact_size(vec2(84.0, 60.0), Sense::hover());
    ui.painter().rect_filled(area, theme::ROUND, theme::FIELD);
    let distributes = [Distribute::Start, Distribute::Center, Distribute::End];
    let aligns = [Align::Start, Align::Center, Align::End];
    let across = now.is_none_or(|(_, way)| way == Direction::Row);
    let mut picked = None;
    let cell = vec2(area.width() / 3.0, area.height() / 3.0);
    for row in 0..3_usize {
        for column in 0..3_usize {
            let corner = area.min + vec2(column as f32 * cell.x, row as f32 * cell.y);
            let place = egui::Rect::from_min_size(corner, cell);
            let (along, over) = if across { (column, row) } else { (row, column) };
            let value = (distributes[along], aligns[over]);
            let vertical = ["Top", "Middle", "Bottom"][row];
            let horizontal = ["left", "center", "right"][column];
            let name = format!("{vertical} {horizontal}");
            let id = ui.scope_id().with(("align", row, column));
            let response = ui.interact(place, id, Sense::click());
            let on = now.is_some_and(|((distribute, align), _)| {
                align == value.1
                    && (distribute == value.0 || distribute == Distribute::SpaceBetween)
            });
            let (size, color) = match (on, response.hovered()) {
                (true, _) => (4.5, theme::ACCENT),
                (_, true) => (3.5, theme::TEXT),
                _ => (1.8, theme::FAINT),
            };
            ui.painter()
                .circle(place.center(), size, color, Stroke::NONE);
            response
                .widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, &name));
            if response.on_hover_text(name).clicked() {
                picked = Some(value);
            }
        }
    }
    picked
}

const GRAIN: Range = Range {
    least: 0.1,
    most: 1000.0,
    speed: 0.1,
    suffix: "",
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Look {
    Drop,
    Inner,
    Layer,
    Background,
    Noise,
    Texture,
    Glass,
}

fn effect_row(ui: &mut Ui, document: &Document, effect: Effect) -> (Option<Effect>, bool) {
    let look = match effect {
        Effect::DropShadow(_) => Look::Drop,
        Effect::InnerShadow(_) => Look::Inner,
        Effect::LayerBlur { .. } => Look::Layer,
        Effect::BackgroundBlur { .. } => Look::Background,
        Effect::Noise(_) => Look::Noise,
        Effect::Texture(_) => Look::Texture,
        Effect::Glass(_) => Look::Glass,
    };
    let options = labels(&[
        (Look::Drop, "Drop shadow"),
        (Look::Inner, "Inner shadow"),
        (Look::Layer, "Layer blur"),
        (Look::Background, "Background blur"),
        (Look::Glass, "Glass"),
        (Look::Noise, "Noise"),
        (Look::Texture, "Texture"),
    ]);
    let shadow = match effect {
        Effect::DropShadow(shadow) | Effect::InnerShadow(shadow) => shadow,
        _ => Shadow::default(),
    };
    let radius = match effect {
        Effect::LayerBlur { radius } | Effect::BackgroundBlur { radius } => radius,
        _ => 12.0,
    };
    let mut changed = None;
    let mut remove = false;
    let wrap = |shadow| match look {
        Look::Inner => Effect::InnerShadow(shadow),
        _ => Effect::DropShadow(shadow),
    };
    ui.horizontal(|ui| {
        let is_shadow = matches!(look, Look::Drop | Look::Inner);
        if is_shadow && let Some(color) = paint::plain(ui, document, shadow.color, "Shadow color") {
            changed = Some(wrap(Shadow { color, ..shadow }));
        }
        let width = if is_shadow { 178.0 } else { 206.0 };
        if let Some(look) = dropdown(ui, "effect", width, Some(&look), &options) {
            changed = Some(match look {
                Look::Drop => Effect::DropShadow(shadow),
                Look::Inner => Effect::InnerShadow(shadow),
                Look::Layer => Effect::LayerBlur { radius },
                Look::Background => Effect::BackgroundBlur { radius },
                Look::Noise => Effect::Noise(Noise::default()),
                Look::Texture => Effect::Texture(Texture::default()),
                Look::Glass => Effect::Glass(Glass::default()),
            });
        }
        remove = icon_button(ui, icon::MINUS, "Remove effect", false).clicked();
    });
    match look {
        Look::Drop | Look::Inner => {
            ui.horizontal(|ui| {
                if let Some(x) = number(ui, "X  ", "Across", HALF, Some(shadow.x), Range::ANY) {
                    changed = Some(wrap(Shadow { x, ..shadow }));
                }
                if let Some(y) = number(ui, "Y  ", "Down", HALF, Some(shadow.y), Range::ANY) {
                    changed = Some(wrap(Shadow { y, ..shadow }));
                }
            });
            ui.horizontal(|ui| {
                let now = Some(shadow.blur);
                if let Some(blur) = number(ui, "Blur ", "Blur", HALF, now, Range::SIZE) {
                    changed = Some(wrap(Shadow { blur, ..shadow }));
                }
                let now = Some(shadow.spread);
                if let Some(spread) = number(ui, "Spread ", "Spread", HALF, now, Range::ANY) {
                    changed = Some(wrap(Shadow { spread, ..shadow }));
                }
            });
        }
        Look::Noise | Look::Texture | Look::Glass => {
            let settings = match effect {
                Effect::Noise(noise) => noise_settings(ui, document, noise).map(Effect::Noise),
                Effect::Texture(texture) => texture_settings(ui, texture).map(Effect::Texture),
                Effect::Glass(glass) => glass_settings(ui, glass).map(Effect::Glass),
                _ => None,
            };
            changed = changed.or(settings);
        }
        Look::Layer | Look::Background => {
            if let Some(radius) = number(ui, "Blur ", "Blur", HALF, Some(radius), Range::SIZE) {
                changed = Some(if look == Look::Layer {
                    Effect::LayerBlur { radius }
                } else {
                    Effect::BackgroundBlur { radius }
                });
            }
        }
    }
    (changed, remove)
}

/// A 0 to 1 value, shown as a percentage.
fn share(ui: &mut Ui, label: &str, name: &str, value: &mut f64) -> bool {
    let now = Some((*value * 100.0).round());
    number(ui, label, name, HALF, now, Range::PERCENT).is_some_and(|new| {
        *value = new / 100.0;
        true
    })
}

fn amount(ui: &mut Ui, label: &str, name: &str, value: &mut f64, range: Range) -> bool {
    number(ui, label, name, HALF, Some(*value), range).is_some_and(|new| {
        *value = new;
        true
    })
}

fn noise_settings(ui: &mut Ui, document: &Document, mut noise: Noise) -> Option<Noise> {
    let mut changed = false;
    ui.horizontal(|ui| {
        let options = labels(&[
            (Grain::One, "One color"),
            (Grain::Two, "Two colors"),
            (Grain::Many, "Many colors"),
        ]);
        if let Some(colors) = dropdown(ui, "noise colors", HALF, Some(&noise.colors), &options) {
            noise.colors = colors;
            changed = true;
        }
        if noise.colors == Grain::Many {
            changed |= share(ui, "Opacity ", "Opacity", &mut noise.opacity);
            return;
        }
        if let Some(color) = paint::plain(ui, document, noise.color, "Noise color") {
            noise.color = color;
            changed = true;
        }
        if noise.colors == Grain::Two {
            let now = noise.second_color;
            if let Some(color) = paint::plain(ui, document, now, "Second noise color") {
                noise.second_color = color;
                changed = true;
            }
        }
    });
    ui.horizontal(|ui| {
        changed |= amount(ui, "Size ", "Speck size", &mut noise.size, GRAIN);
        changed |= share(ui, "Density ", "Density", &mut noise.density);
    });
    changed.then_some(noise)
}

fn texture_settings(ui: &mut Ui, mut texture: Texture) -> Option<Texture> {
    let mut changed = false;
    ui.horizontal(|ui| {
        changed |= amount(ui, "Size ", "Grain size", &mut texture.size, GRAIN);
        changed |= amount(ui, "Radius ", "Radius", &mut texture.radius, Range::SIZE);
    });
    changed |= ui
        .checkbox(&mut texture.clip, "Keep inside the shape")
        .changed();
    changed.then_some(texture)
}

fn glass_settings(ui: &mut Ui, mut glass: Glass) -> Option<Glass> {
    let mut changed = false;
    ui.horizontal(|ui| {
        let angle = &mut glass.light_angle;
        changed |= amount(ui, "Light ", "Light angle", angle, Range::DEGREES);
        let intensity = &mut glass.light_intensity;
        changed |= share(ui, "Shine ", "Light intensity", intensity);
    });
    ui.horizontal(|ui| {
        changed |= share(ui, "Refraction ", "Refraction", &mut glass.refraction);
        changed |= amount(ui, "Depth ", "Depth", &mut glass.depth, Range::SIZE);
    });
    ui.horizontal(|ui| {
        changed |= share(ui, "Dispersion ", "Color split", &mut glass.dispersion);
        changed |= amount(ui, "Frost ", "Frost", &mut glass.frost, Range::SIZE);
    });
    changed.then_some(glass)
}
