//! The document's components, ready to be placed.

use std::sync::Arc;

use eframe::egui::{
    Align2, Button, CursorIcon, Frame, Id, Image, Margin, Pos2, Rect, Response, Role, ScrollArea,
    Sense, Stroke, StrokeKind, TextEdit, Ui, WidgetInfo, pos2, vec2,
};

use super::commands::Command;
use super::layers::{kind_color, kind_icon, truncated};
use super::pick::{chain_at, container_at};
use super::state::{State, Tool};
use super::theme;
use crate::document::{Document, Kind, NodeId, Paint};
use crate::mcp::workspace::Workspace;
use crate::starters;

const GAP: f32 = 8.0;

struct Entry {
    /// What an instance is made of: the component, or a set's first variant.
    source: NodeId,
    /// What is shown, found and deleted: the set, or the component itself.
    target: NodeId,
    page: NodeId,
    name: String,
}

pub fn show(ui: &mut Ui, state: &mut State, workspace: &mut Workspace) {
    let document = Arc::clone(workspace.session.document());
    let mut entries = entries(&document);
    let edges = Margin::symmetric(12, 4);
    if entries.is_empty() {
        Frame::new().inner_margin(edges).show(ui, |ui| {
            ui.label(theme::muted("No components yet"));
            ui.add_space(8.0);
            let add = Button::new("Add starter kit").fill(theme::RAISED);
            if ui
                .add_sized(vec2(ui.available_width(), theme::ROW), add)
                .clicked()
            {
                let added = workspace.session.edit(starters::add_kit);
                state.attempt(added);
            }
        });
        return;
    }
    let id = Id::unique("component-search");
    let mut query: String = ui.data(|data| data.get_temp(id)).unwrap_or_default();
    Frame::new().inner_margin(edges).show(ui, |ui| {
        let field = TextEdit::singleline(&mut query)
            .hint_text("Search")
            .desired_width(f32::INFINITY)
            .margin(Margin::symmetric(8, 5));
        ui.add(field)
            .widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Search components"));
    });
    ui.data_mut(|data| data.insert_temp(id, query.clone()));
    let wanted = query.trim().to_lowercase();
    entries.retain(|entry| entry.name.to_lowercase().contains(&wanted));
    let several = entries.windows(2).any(|pair| pair[0].page != pair[1].page);
    ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        Frame::new().inner_margin(edges).show(ui, |ui| {
            if entries.is_empty() {
                ui.label(theme::muted("No matches"));
            }
            for page in &document.pages {
                let here: Vec<&Entry> = entries.iter().filter(|e| e.page == *page).collect();
                if here.is_empty() {
                    continue;
                }
                if several && let Some(node) = document.node(*page) {
                    ui.label(theme::title(&node.name, 12.0));
                }
                grid(ui, state, workspace, &document, &here);
            }
        });
    });
}

/// Sorted by page, then by name.
fn entries(document: &Document) -> Vec<Entry> {
    let mut entries: Vec<Entry> = Vec::new();
    for source in document.components() {
        let set = document
            .node(source)
            .and_then(|node| node.parent)
            .filter(|parent| {
                document
                    .node(*parent)
                    .is_some_and(|node| node.kind == Kind::VariantSet)
            });
        let target = set.unwrap_or(source);
        if entries.iter().any(|entry| entry.target == target) {
            continue;
        }
        let Some(page) = document.page_of(source) else {
            continue;
        };
        entries.push(Entry {
            source,
            target,
            page,
            name: document.display_name(source),
        });
    }
    entries.sort_by_cached_key(|entry| entry.name.to_lowercase());
    entries
}

fn grid(
    ui: &mut Ui,
    state: &mut State,
    workspace: &mut Workspace,
    document: &Document,
    entries: &[&Entry],
) {
    let width = ((ui.available_width() - GAP) / 2.0).floor();
    for pair in entries.chunks(2) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            for entry in pair {
                card(ui, state, workspace, document, entry, width);
            }
        });
    }
}

fn card(
    ui: &mut Ui,
    state: &mut State,
    workspace: &mut Workspace,
    document: &Document,
    entry: &Entry,
    width: f32,
) {
    let Some(node) = document.node(entry.target) else {
        return;
    };
    let preview = (width * 0.7).round();
    let (_, area) = ui.allocate_space(vec2(width, preview + 22.0));
    let id = Id::unique(("component", entry.target));
    let response = ui.interact(area, id, Sense::click_and_drag());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, &entry.name));
    let picture = Rect::from_min_size(area.min, vec2(width, preview));
    // Components are drawn to be seen on their page's color.
    let page = document
        .node(entry.page)
        .and_then(|page| page.fills.first());
    let back = match page {
        Some(Paint::Solid { color }) => super::paint::shade(*color),
        _ => theme::FIELD,
    };
    ui.painter().rect_filled(picture, theme::ROUND, back);
    if response.hovered() {
        let ring = Stroke::new(1.0, theme::ACCENT);
        ui.painter()
            .rect_stroke(picture, theme::ROUND, ring, StrokeKind::Inside);
    }
    // A set shows its first variant; all of them would be too small to tell apart.
    let now = workspace.session.document();
    let mut shown = state.previews.get_mut(&entry.source);
    if ui.is_rect_visible(picture) {
        match &mut shown {
            Some((drawn, _)) if Arc::ptr_eq(drawn, now) => {}
            Some((drawn, _)) if now.looks_same(drawn, entry.source) => {
                drawn.clone_from(now);
            }
            _ => state.outdated.push(entry.source),
        }
    }
    if let Some((_, texture)) = shown {
        let have = texture.resolution_vec2();
        let room = picture.shrink(10.0);
        let fit = (room.size() / have).min_elem().min(1.0);
        Image::from_texture(&*texture)
            .paint_at(ui, Rect::from_center_size(room.center(), have * fit));
    } else {
        ui.painter().text(
            picture.center(),
            Align2::CENTER_CENTER,
            kind_icon(node),
            theme::icon_font(22.0),
            kind_color(node.kind),
        );
    }
    truncated(
        ui.painter(),
        pos2(area.left() + 2.0, area.bottom() - 9.0),
        Align2::LEFT_CENTER,
        &entry.name,
        theme::strong(11.5),
        theme::TEXT,
        width - 4.0,
    );
    act(ui, state, workspace, entry, &response);
}

fn act(ui: &Ui, state: &mut State, workspace: &mut Workspace, entry: &Entry, response: &Response) {
    if response.dragged() {
        ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
    }
    if response.clicked() {
        place(state, workspace, entry, state.view.area.center());
    }
    if response.drag_stopped()
        && let Some(at) = ui.input(|input| input.pointer.latest_pos())
        && state.view.area.contains(at)
    {
        place(state, workspace, entry, at);
    }
    response.context_menu(|ui| {
        ui.set_min_width(160.0);
        if ui.button("Go to component").clicked() {
            if let Some(page) = workspace.session.document().page_of(entry.target) {
                workspace.page = page;
                state.select(workspace, vec![entry.target]);
                state.fit = false;
                Command::ZoomSelection.run(state, workspace);
            }
            ui.close();
        }
        if ui.button("Delete").clicked() {
            let result = workspace
                .session
                .edit(|document| document.remove(entry.target));
            state.attempt(result);
            workspace.tidy();
            ui.close();
        }
    });
}

/// Puts an instance centered on a screen position, inside the frame found there.
fn place(state: &mut State, workspace: &mut Workspace, entry: &Entry, at: Pos2) {
    let at = state.view.to_page(at);
    let document = Arc::clone(workspace.session.document());
    // Skipping the component itself keeps it from landing inside its own definition.
    let chain = chain_at(
        &document,
        &mut workspace.session.text,
        workspace.page,
        at,
        0.0,
        &[entry.target],
    );
    let parent = container_at(&document, &chain, workspace.page, &[]);
    let Some(source) = document.node(entry.source) else {
        return;
    };
    let inside = document.world(parent).inverse() * at;
    let corner = (
        (inside.x - source.width / 2.0).round(),
        (inside.y - source.height / 2.0).round(),
    );
    let result = workspace
        .session
        .edit(|document| document.add_instance(entry.source, parent, None, corner));
    if let Some(id) = state.attempt(result) {
        state.tool = Tool::Select;
        state.select(workspace, vec![id]);
    }
}
