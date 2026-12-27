//! The bar across the top. Its middle follows the tool and selection.

use eframe::egui::{Align, Button, Layout, Ui, containers::menu};

use super::commands::{Command, Side};
use super::state::{Request, State, Tool};
use super::theme::{self, icon};
use super::widgets::{icon_button, menu_button, sized_icon};
use crate::document::{BooleanOperation, Direction, Kind, Node};
use crate::mcp::workspace::Workspace;

/// Common screens, with their names and sizes.
pub const SCREENS: [(&str, char, f64, f64); 6] = [
    ("iPhone 16 Pro", icon::PHONE, 402.0, 874.0),
    ("Android", icon::PHONE, 412.0, 915.0),
    ("iPad", icon::TABLET, 834.0, 1194.0),
    ("Laptop", icon::DESKTOP, 1440.0, 900.0),
    ("Desktop", icon::DESKTOP, 1920.0, 1080.0),
    ("Watch", icon::PHONE, 208.0, 248.0),
];

pub fn show(ui: &mut Ui, state: &mut State, workspace: &mut Workspace) {
    ui.horizontal_centered(|ui| {
        if sized_icon(ui, icon::HOME, "Home", false, theme::TOOL, 16.0).clicked() {
            state.requests.push(Request::Home);
        }
        file_menu(ui, state, workspace);
        ui.add_space(4.0);
        command(ui, state, workspace, icon::UNDO, Command::Undo);
        command(ui, state, workspace, icon::REDO, Command::Redo);
        ui.separator();
        if state.tool == Tool::Frame {
            screens(ui, state, workspace);
        } else {
            options(ui, state, workspace);
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if sized_icon(ui, icon::PLAY, "Play prototype", false, theme::TOOL, 16.0).clicked() {
                state.requests.push(Request::Play);
            }
            zoom(ui, state, workspace);
        });
    });
}

fn entry(ui: &mut Ui, state: &mut State, workspace: &mut Workspace, command: Command) {
    let button = Button::new(command.label()).shortcut_text(command.shortcut(ui.ctx()));
    if ui.add_enabled(command.applies(workspace), button).clicked() {
        command.run(state, workspace);
        ui.close();
    }
}

fn file_menu(ui: &mut Ui, state: &mut State, workspace: &mut Workspace) {
    let name = theme::title(workspace.name(), 13.0);
    let button = menu_button(name);
    menu::MenuButton::from_button(button).ui(ui, |ui| {
        ui.set_min_width(200.0);
        entry(ui, state, workspace, Command::Open);
        entry(ui, state, workspace, Command::Save);
        entry(ui, state, workspace, Command::SaveAs);
        ui.separator();
        if ui.button("Import SVG").clicked() {
            state.requests.push(Request::ImportSvg);
            ui.close();
        }
        ui.separator();
        entry(ui, state, workspace, Command::SelectAll);
        entry(ui, state, workspace, Command::Paste);
    });
}

fn command(
    ui: &mut Ui,
    state: &mut State,
    workspace: &mut Workspace,
    symbol: char,
    command: Command,
) {
    let keys = command.shortcut(ui.ctx());
    let name = format!("{}  {keys}", command.label());
    let clicked = ui
        .add_enabled_ui(command.applies(workspace), |ui| {
            icon_button(ui, symbol, name.trim_end(), false).clicked()
        })
        .inner;
    if clicked {
        command.run(state, workspace);
    }
}

fn options(ui: &mut Ui, state: &mut State, workspace: &mut Workspace) {
    ui.spacing_mut().item_spacing.x = 2.0;
    let groups: [&[(char, Command)]; 5] = [
        &[
            (icon::LEFT_EDGES, Command::Align(Side::Left)),
            (icon::CENTERS_X, Command::Align(Side::CenterX)),
            (icon::RIGHT_EDGES, Command::Align(Side::Right)),
            (icon::TOP_EDGES, Command::Align(Side::Top)),
            (icon::CENTERS_Y, Command::Align(Side::CenterY)),
            (icon::BOTTOM_EDGES, Command::Align(Side::Bottom)),
        ],
        &[
            (icon::SPREAD_X, Command::Distribute(Direction::Row)),
            (icon::SPREAD_Y, Command::Distribute(Direction::Column)),
        ],
        &[
            (icon::GROUP, Command::Group),
            (icon::LAYOUT, Command::AutoLayout),
            (icon::COMPONENT, Command::Component),
            (icon::VARIANTS, Command::Variants),
        ],
        &[
            (icon::UNITE, Command::Combine(BooleanOperation::Union)),
            (icon::SUBTRACT, Command::Combine(BooleanOperation::Subtract)),
            (
                icon::INTERSECT,
                Command::Combine(BooleanOperation::Intersect),
            ),
            (icon::EXCLUDE, Command::Combine(BooleanOperation::Exclude)),
        ],
        &[(icon::UNLINK, Command::Detach)],
    ];
    for group in groups {
        if !group.iter().any(|(_, entry)| entry.applies(workspace)) {
            continue;
        }
        for (symbol, entry) in group {
            command(ui, state, workspace, *symbol, *entry);
        }
        ui.add_space(8.0);
    }
}

fn screens(ui: &mut Ui, state: &mut State, workspace: &mut Workspace) {
    for (name, symbol, width, height) in SCREENS {
        let label = eframe::egui::RichText::new(symbol)
            .font(theme::icon_font(13.0))
            .color(theme::MUTED);
        let button = Button::new((label, name)).frame_when_inactive(false);
        let tip = format!("{width} × {height}");
        if ui.add(button).on_hover_text(tip).clicked() {
            add_screen(state, workspace, name, width, height);
        }
    }
}

/// Puts a new screen to the right of everything on the page.
fn add_screen(state: &mut State, workspace: &mut Workspace, name: &str, width: f64, height: f64) {
    let page = workspace.page;
    let result = workspace.session.edit(|document| {
        let taken = document
            .node(page)
            .and_then(|page| document.bounds_of(&page.children));
        let (x, y) = taken.map_or((0.0, 0.0), |area| (area.x1 + 80.0, area.y0));
        document.insert(
            page,
            None,
            Node {
                name: name.to_owned(),
                x: x.round(),
                y: y.round(),
                width,
                height,
                ..Node::starter(Kind::Frame)
            },
        )
    });
    state.tool = Tool::Select;
    if let Some(id) = state.attempt(result) {
        state.select(workspace, vec![id]);
        state.fit = true;
    }
}

fn zoom(ui: &mut Ui, state: &mut State, workspace: &mut Workspace) {
    let percent = format!("{:.0}%", state.view.zoom * 100.0);
    let button = menu_button(percent.into());
    menu::MenuButton::from_button(button).ui(ui, |ui| {
        ui.set_min_width(190.0);
        for command in [
            Command::ZoomIn,
            Command::ZoomOut,
            Command::ZoomActual,
            Command::ZoomFit,
            Command::ZoomSelection,
        ] {
            entry(ui, state, workspace, command);
        }
    });
}
