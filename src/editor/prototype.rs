//! The Prototype tab: what happens when someone uses the design.

use std::sync::Arc;

use eframe::egui::{Checkbox, ScrollArea, Ui};

use super::state::State;
use super::theme::{self, icon};
use super::widgets::{Range, dropdown, icon_button, number, section};
use crate::document::{
    Action, Document, Easing, Edge, Interaction, Kind, Node, NodeId, Transition, TransitionKind,
    Trigger,
};
use crate::mcp::workspace::Workspace;

const FULL: f32 = 240.0;
const HALF: f32 = 116.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Does {
    GoTo,
    Back,
    Open,
    Close,
    Change,
}

const fn does(action: Action) -> Does {
    match action {
        Action::GoTo { .. } => Does::GoTo,
        Action::Back => Does::Back,
        Action::OpenOverlay { .. } => Does::Open,
        Action::CloseOverlay => Does::Close,
        Action::ChangeVariant { .. } => Does::Change,
    }
}

fn labels<T: Copy>(options: &[(T, &str)]) -> Vec<(T, String)> {
    options
        .iter()
        .map(|(value, label)| (*value, (*label).to_owned()))
        .collect()
}

pub fn show(ui: &mut Ui, state: &mut State, workspace: &mut Workspace) {
    let document = Arc::clone(workspace.session.document());
    let selected = match workspace.selection.as_slice() {
        [id] => document.node(*id),
        _ => None,
    };
    ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        let Some(node) = selected else {
            section(
                ui,
                "Interactions",
                |_| {},
                |ui| {
                    ui.label(theme::muted("Nothing selected"));
                },
            );
            return;
        };
        ui.push_id(node.id, |ui| {
            let on_page = node
                .parent
                .and_then(|id| document.node(id))
                .is_some_and(|parent| parent.kind == Kind::Page);
            if on_page && node.kind.is_frame() {
                start(ui, state, workspace, &document, node);
            }
            interactions(ui, state, workspace, &document, node);
        });
    });
}

fn start(
    ui: &mut Ui,
    state: &mut State,
    workspace: &mut Workspace,
    document: &Document,
    node: &Node,
) {
    section(
        ui,
        "Start",
        |_| {},
        |ui| {
            let mut on = document.start == Some(node.id);
            if ui
                .add(Checkbox::new(&mut on, "Play from this screen"))
                .changed()
            {
                let id = node.id;
                let result = workspace.session.edit(|document| {
                    document.start = on.then_some(id);
                    Ok(())
                });
                state.attempt(result);
            }
        },
    );
}

/// Frames that can be shown as a screen, apart from the one the node is on.
fn screens(document: &Document, node: &Node) -> Vec<(NodeId, String)> {
    let own: Vec<NodeId> = document
        .ancestors(node.id)
        .map(|parent| parent.id)
        .collect();
    document
        .pages
        .iter()
        .filter_map(|page| document.node(*page))
        .flat_map(|page| &page.children)
        .filter(|id| **id != node.id && !own.contains(id))
        .filter_map(|id| document.node(*id))
        .filter(|screen| screen.kind.is_frame() && screen.kind != Kind::VariantSet)
        .map(|screen| (screen.id, screen.name.clone()))
        .collect()
}

/// Other variants of the component this node shows or belongs to.
fn variants(document: &Document, node: &Node) -> Vec<(NodeId, String)> {
    let component = std::iter::once(node)
        .chain(document.ancestors(node.id))
        .find_map(|node| match node.kind {
            Kind::Instance => node.component,
            Kind::Component => Some(node.id),
            _ => None,
        });
    let Some(component) = component else {
        return Vec::new();
    };
    document
        .variants_of(component)
        .into_iter()
        .filter(|id| *id != component)
        .filter_map(|id| {
            let values: Vec<&str> = document
                .node(id)?
                .variant
                .values()
                .map(String::as_str)
                .collect();
            Some((id, values.join(", ")))
        })
        .collect()
}

fn interactions(
    ui: &mut Ui,
    state: &mut State,
    workspace: &mut Workspace,
    document: &Document,
    node: &Node,
) {
    let screens = screens(document, node);
    let variants = variants(document, node);
    let mut list = node.interactions.clone();
    section(
        ui,
        "Interactions",
        |ui| {
            if icon_button(ui, icon::PLUS, "Add interaction", false).clicked() {
                let action = screens
                    .first()
                    .map_or(Action::Back, |(target, _)| Action::GoTo { target: *target });
                list.push(Interaction {
                    trigger: Trigger::Click,
                    delay_ms: 0,
                    action,
                    transition: Transition::default(),
                });
            }
        },
        |ui| {
            if node.interactions.is_empty() {
                ui.label(theme::muted("None"));
            }
        },
    );
    let mut removed = None;
    for (index, interaction) in list.iter_mut().enumerate() {
        ui.push_id(index, |ui| {
            let mut remove = false;
            section(
                ui,
                match interaction.trigger {
                    Trigger::Click => "On click",
                    Trigger::Hover => "While hovering",
                    Trigger::Press => "While pressing",
                    Trigger::Delay => "After a delay",
                },
                |ui| {
                    remove = icon_button(ui, icon::MINUS, "Remove interaction", false).clicked();
                },
                |ui| edit(ui, interaction, &screens, &variants),
            );
            if remove {
                removed = Some(index);
            }
        });
    }
    if let Some(index) = removed {
        list.remove(index);
    }
    if list != node.interactions {
        let id = node.id;
        let result = workspace.session.edit_merged("interactions", |document| {
            document.update(id, |node| node.interactions.clone_from(&list))
        });
        state.attempt(result);
    }
}

fn edit(
    ui: &mut Ui,
    interaction: &mut Interaction,
    screens: &[(NodeId, String)],
    variants: &[(NodeId, String)],
) {
    let triggers = labels(&[
        (Trigger::Click, "On click"),
        (Trigger::Hover, "While hovering"),
        (Trigger::Press, "While pressing"),
        (Trigger::Delay, "After a delay"),
    ]);
    let time = Range {
        least: 0.0,
        most: 60_000.0,
        speed: 5.0,
        suffix: " ms",
    };
    ui.horizontal(|ui| {
        let delayed = interaction.trigger == Trigger::Delay;
        let width = if delayed { HALF } else { FULL };
        if let Some(trigger) = dropdown(ui, "trigger", width, Some(&interaction.trigger), &triggers)
        {
            interaction.trigger = trigger;
        }
        if delayed {
            let now = Some(f64::from(interaction.delay_ms));
            if let Some(delay) = number(ui, "", "Delay", HALF, now, time) {
                interaction.delay_ms = delay as u32;
            }
        }
    });
    let mut actions = Vec::new();
    if !screens.is_empty() {
        actions.push((Does::GoTo, "Go to"));
        actions.push((Does::Open, "Open on top"));
    }
    if !variants.is_empty() {
        actions.push((Does::Change, "Change variant"));
    }
    actions.push((Does::Back, "Go back"));
    actions.push((Does::Close, "Close what is on top"));
    let now = does(interaction.action);
    if let Some(next) = dropdown(ui, "action", FULL, Some(&now), &labels(&actions)) {
        let screen = interaction
            .action
            .target()
            .filter(|target| screens.iter().any(|(id, _)| id == target))
            .or_else(|| screens.first().map(|(id, _)| *id));
        let variant = variants.first().map(|(id, _)| *id);
        interaction.action = match (next, screen, variant) {
            (Does::GoTo, Some(target), _) => Action::GoTo { target },
            (Does::Open, Some(target), _) => Action::OpenOverlay { target },
            (Does::Change, _, Some(target)) => Action::ChangeVariant { target },
            (Does::Close, ..) => Action::CloseOverlay,
            _ => Action::Back,
        };
    }
    let targets = if now == Does::Change {
        variants
    } else {
        screens
    };
    if let Some(target) = interaction.action.target()
        && let Some(target) = dropdown(ui, "target", FULL, Some(&target), targets)
    {
        interaction.action = match interaction.action {
            Action::OpenOverlay { .. } => Action::OpenOverlay { target },
            Action::ChangeVariant { .. } => Action::ChangeVariant { target },
            _ => Action::GoTo { target },
        };
    }
    transition(ui, &mut interaction.transition, time);
}

fn transition(ui: &mut Ui, transition: &mut Transition, time: Range) {
    let kinds = labels(&[
        (TransitionKind::Instant, "Instant"),
        (TransitionKind::Dissolve, "Dissolve"),
        (TransitionKind::Slide, "Slide in"),
        (TransitionKind::Push, "Push"),
        (TransitionKind::Smart, "Smart animate"),
    ]);
    ui.add_space(2.0);
    ui.label(theme::muted("Animation"));
    ui.horizontal(|ui| {
        let moves = matches!(
            transition.kind,
            TransitionKind::Slide | TransitionKind::Push
        );
        let width = if moves { HALF } else { FULL };
        if let Some(kind) = dropdown(ui, "kind", width, Some(&transition.kind), &kinds) {
            transition.kind = kind;
        }
        let edges = labels(&[
            (Edge::Right, "From right"),
            (Edge::Left, "From left"),
            (Edge::Top, "From top"),
            (Edge::Bottom, "From bottom"),
        ]);
        if moves && let Some(edge) = dropdown(ui, "from", HALF, Some(&transition.from), &edges) {
            transition.from = edge;
        }
    });
    if transition.kind == TransitionKind::Instant {
        return;
    }
    ui.horizontal(|ui| {
        let easings = labels(&[
            (Easing::EaseOut, "Ease out"),
            (Easing::EaseIn, "Ease in"),
            (Easing::EaseInOut, "Ease in and out"),
            (Easing::Linear, "Linear"),
            (Easing::Spring, "Spring"),
        ]);
        if let Some(easing) = dropdown(ui, "easing", HALF, Some(&transition.easing), &easings) {
            transition.easing = easing;
        }
        let now = Some(f64::from(transition.duration_ms));
        if let Some(duration) = number(ui, "", "Duration", HALF, now, time) {
            transition.duration_ms = duration as u32;
        }
    });
}
