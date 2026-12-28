//! The layer tree and the page list.

use std::collections::HashSet;
use std::sync::Arc;

use eframe::egui::text::{CCursor, CCursorRange, LayoutJob, TextWrapping};
use eframe::egui::{
    Align2, Button, Color32, CursorIcon, DragAndDrop, FontId, Id, Key, Margin, Modifiers, Painter,
    Pos2, Rect, Response, Role, ScrollArea, Sense, Stroke, StrokeKind, TextEdit, TextStyle, Ui,
    UiBuilder, WidgetInfo, pos2, vec2,
};

use super::commands::Command;
use super::state::State;
use super::{stage, theme, widgets};
use crate::document::{BooleanOperation, Document, Kind, Node, NodeId, Paint};
use crate::mcp::workspace::Workspace;

const INDENT: f32 = 14.0;
const PAGES_MOST: f32 = 180.0;
/// How close to the top or bottom a drag starts scrolling.
const EDGE: f32 = 24.0;

struct Row {
    id: NodeId,
    depth: usize,
    /// Hidden itself or through a parent.
    dim: bool,
    /// A parent is selected.
    inside: bool,
}

/// The nodes being dragged.
struct Dragged(Vec<NodeId>);

#[derive(Clone, Copy)]
enum Mark {
    Line { y: f32, depth: usize },
    Around(Rect),
}

struct Spot {
    parent: NodeId,
    index: Option<usize>,
    mark: Mark,
}

pub fn show(ui: &mut Ui, state: &mut State, workspace: &mut Workspace) {
    ui.spacing_mut().item_spacing.y = 0.0;
    let count = workspace.session.document().pages.len();
    let list = (count as f32 * theme::ROW).min(PAGES_MOST);
    // A nested bottom panel doesn't take its height from what comes after it, so split by hand.
    let all = ui.available_rect_before_wrap();
    let (above, below) = all.split_top_bottom_at_y(all.bottom() - theme::ROW - list - 12.0);
    ui.scope_builder(UiBuilder::new().max_rect(above), |ui| {
        ui.shrink_clip_rect(above);
        tree(ui, state, workspace);
    });
    let line = Stroke::new(1.0, theme::LINE);
    ui.painter().hline(below.x_range(), below.top(), line);
    let inside = below.shrink2(vec2(0.0, 6.0));
    ui.scope_builder(UiBuilder::new().max_rect(inside), |ui| {
        pages(ui, state, workspace);
    });
}

pub fn kind_icon(node: &Node) -> char {
    use theme::icon;
    if matches!(node.fills.first(), Some(Paint::Image { .. })) {
        return icon::IMAGE;
    }
    match node.kind {
        Kind::Page => icon::FILE,
        Kind::Frame => icon::FRAME,
        Kind::Section => icon::SECTION,
        Kind::Group => icon::GROUP,
        Kind::Rectangle => icon::RECTANGLE,
        Kind::Ellipse => icon::ELLIPSE,
        Kind::Line => icon::LINE,
        Kind::Text if node.outline.is_some() => icon::PATH_TEXT,
        Kind::Text => icon::TEXT,
        Kind::Path => icon::PEN,
        Kind::Boolean => match node.operation {
            BooleanOperation::Union => icon::UNITE,
            BooleanOperation::Subtract => icon::SUBTRACT,
            BooleanOperation::Intersect => icon::INTERSECT,
            BooleanOperation::Exclude => icon::EXCLUDE,
        },
        Kind::Component => icon::COMPONENT,
        Kind::VariantSet => icon::VARIANTS,
        Kind::Instance => icon::INSTANCE,
    }
}

pub const fn kind_color(kind: Kind) -> Color32 {
    match kind {
        Kind::Component | Kind::VariantSet | Kind::Instance => theme::COMPONENT,
        _ => theme::MUTED,
    }
}

/// One line of text, cut with an ellipsis. `anchor` places it around `at`.
pub fn truncated(
    painter: &Painter,
    at: Pos2,
    anchor: Align2,
    text: &str,
    font: FontId,
    color: Color32,
    width: f32,
) {
    let mut job = LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = TextWrapping::truncate_at_width(width.max(0.0));
    let galley = painter.layout_job(job);
    let area = anchor.anchor_size(at, galley.size());
    painter.galley(area.min, galley, color);
}

fn body_font(ui: &Ui) -> FontId {
    TextStyle::Body.resolve(ui.style())
}

/// The visible rows, front-most first.
fn rows(workspace: &Workspace, expanded: &HashSet<NodeId>) -> Vec<Row> {
    let document = workspace.session.document();
    let selected: HashSet<NodeId> = workspace.selection.iter().copied().collect();
    let mut found = Vec::new();
    let mut waiting = Vec::new();
    let under = |waiting: &mut Vec<Row>, node: &Node, depth, dim, inside| {
        waiting.extend(node.children.iter().map(|id| Row {
            id: *id,
            depth,
            dim,
            inside,
        }));
    };
    if let Some(page) = document.node(workspace.page) {
        under(&mut waiting, page, 0, false, false);
    }
    while let Some(mut row) = waiting.pop() {
        let Some(node) = document.node(row.id) else {
            continue;
        };
        row.dim |= !node.visible;
        if expanded.contains(&row.id) {
            let inside = row.inside || selected.contains(&row.id);
            under(&mut waiting, node, row.depth + 1, row.dim, inside);
        }
        found.push(row);
    }
    found
}

fn tree(ui: &mut Ui, state: &mut State, workspace: &mut Workspace) {
    let rows = rows(workspace, &state.expanded);
    let reveal = std::mem::take(&mut state.reveal)
        .then(|| workspace.selection.first())
        .flatten()
        .and_then(|first| rows.iter().position(|row| row.id == *first));
    ScrollArea::vertical()
        .id_salt(("layers", workspace.page))
        .auto_shrink(false)
        .show_rows(ui, theme::ROW, rows.len(), |ui, range| {
            let top = ui.max_rect().top() - range.start as f32 * theme::ROW;
            if let Some(index) = reveal {
                let at = pos2(ui.max_rect().left(), top + index as f32 * theme::ROW);
                ui.scroll_to_rect(Rect::from_min_size(at, vec2(1.0, theme::ROW)), None);
            }
            for row in &rows[range] {
                layer(ui, state, workspace, &rows, row);
            }
            drag(ui, state, workspace, &rows, top);
        });
}

fn layer(ui: &mut Ui, state: &mut State, workspace: &mut Workspace, rows: &[Row], row: &Row) {
    let document = Arc::clone(workspace.session.document());
    let Some(node) = document.node(row.id) else {
        return;
    };
    let size = vec2(ui.available_width(), theme::ROW);
    let (_, area) = ui.allocate_space(size);
    let id = Id::unique(("layer", row.id));
    let response = ui.interact(area, id, Sense::click_and_drag());
    let selected = workspace.selection.contains(&row.id);
    response.widget_info(|| WidgetInfo::selected(Role::TreeItem, true, selected, &node.name));

    let over = ui.rect_contains_pointer(area) && !DragAndDrop::has_any_payload(ui.ctx());
    if over {
        state.hovered = Some(row.id);
    }
    let fill = match (selected, row.inside, over) {
        (true, ..) => theme::ACCENT_DIM,
        (_, true, _) => theme::ACCENT_DIM.gamma_multiply(0.4),
        (.., true) => theme::HOVER.gamma_multiply(0.6),
        _ => Color32::TRANSPARENT,
    };
    ui.painter().rect_filled(area, 0, fill);

    let left = area.left() + 6.0 + row.depth as f32 * INDENT;
    let fade = if row.dim { 0.4 } else { 1.0 };
    ui.painter().text(
        pos2(left + 23.0, area.center().y),
        Align2::CENTER_CENTER,
        kind_icon(node),
        theme::icon_font(13.0),
        kind_color(node.kind).gamma_multiply(fade),
    );
    if !node.children.is_empty() {
        chevron(ui, state, &document, node, pos2(left, area.top()));
    }

    let mut right = area.right() - 6.0;
    let toggles = [(node.locked, true), (!node.visible, false)];
    for (on, lock) in toggles {
        if !(over || on) {
            continue;
        }
        let (symbol, verb) = match (lock, on) {
            (true, true) => (theme::icon::LOCK, "Unlock"),
            (true, false) => (theme::icon::LOCK_OPEN, "Lock"),
            (false, true) => (theme::icon::EYE_OFF, "Show"),
            (false, false) => (theme::icon::EYE, "Hide"),
        };
        right -= 22.0;
        let place = Rect::from_min_size(pos2(right, area.center().y - 11.0), vec2(22.0, 22.0));
        let mut child = ui.new_child(UiBuilder::new().id_salt((row.id, lock)).max_rect(place));
        let name = format!("{verb} {}", node.name);
        let button = widgets::sized_icon(&mut child, symbol, &name, false, place.size(), 13.0);
        if button.clicked() {
            let result = workspace.session.edit(|document| {
                document.update(row.id, |node| {
                    if lock {
                        node.locked = !on;
                    } else {
                        node.visible = on;
                    }
                })
            });
            state.attempt(result);
        }
    }

    let name = Rect::from_min_max(
        pos2(left + 34.0, area.top()),
        pos2(right - 4.0, area.bottom()),
    );
    if renaming(state, row.id) {
        rename_field(ui, state, workspace, row.id, name);
    } else {
        truncated(
            ui.painter(),
            name.left_center(),
            Align2::LEFT_CENTER,
            &node.name,
            body_font(ui),
            theme::TEXT.gamma_multiply(fade),
            name.width(),
        );
    }
    act(ui, state, workspace, rows, node, &response);
}

fn chevron(ui: &mut Ui, state: &mut State, document: &Document, node: &Node, at: Pos2) {
    let open = state.expanded.contains(&node.id);
    let (symbol, verb) = if open {
        (theme::icon::DOWN, "Collapse")
    } else {
        (theme::icon::RIGHT, "Expand")
    };
    let place = Rect::from_min_size(at, vec2(14.0, theme::ROW));
    let mut child = ui.new_child(UiBuilder::new().id_salt((node.id, "open")).max_rect(place));
    let name = format!("{verb} {}", node.name);
    let button = widgets::sized_icon(&mut child, symbol, &name, false, place.size(), 12.0);
    if !button.clicked() {
        return;
    }
    let deep = ui.input(|input| input.modifiers.command || input.modifiers.alt);
    let ids = if deep {
        document.subtree(node.id)
    } else {
        vec![node.id]
    };
    for id in ids {
        if open {
            state.expanded.remove(&id);
        } else {
            state.expanded.insert(id);
        }
    }
}

/// Selects from the panel, which shouldn't make the list jump.
fn pick(state: &mut State, workspace: &mut Workspace, ids: Vec<NodeId>) {
    state.select(workspace, ids);
    state.reveal = false;
}

fn act(
    ui: &Ui,
    state: &mut State,
    workspace: &mut Workspace,
    rows: &[Row],
    node: &Node,
    response: &Response,
) {
    let id = node.id;
    let selected = workspace.selection.contains(&id);
    if response.clicked() {
        click(ui, state, workspace, rows, id);
    }
    if response.double_clicked() {
        state.renaming = Some((id, node.name.clone()));
    }
    if response.secondary_clicked() && !selected {
        pick(state, workspace, vec![id]);
    }
    if response.drag_started() && !renaming(state, id) {
        let ids = if selected {
            workspace.selection.clone()
        } else {
            pick(state, workspace, vec![id]);
            vec![id]
        };
        let document = workspace.session.document();
        let ids = document.outermost(&ids);
        if ids
            .iter()
            .all(|id| document.node(*id).is_some_and(|node| node.source.is_none()))
        {
            DragAndDrop::set_payload(ui.ctx(), Dragged(ids));
        }
    }
    response.context_menu(|ui| menu(ui, state, workspace, node));
}

fn click(ui: &Ui, state: &mut State, workspace: &mut Workspace, rows: &[Row], id: NodeId) {
    let held = ui.input(|input| input.modifiers);
    let anchor_id = Id::unique("layer-anchor");
    let anchor = ui
        .data(|data| data.get_temp::<NodeId>(anchor_id))
        .or_else(|| workspace.selection.first().copied());
    let place = |wanted| rows.iter().position(|row| row.id == wanted);
    if held.shift
        && let (Some(from), Some(to)) = (anchor.and_then(place), place(id))
    {
        let range = &rows[from.min(to)..=from.max(to)];
        pick(state, workspace, range.iter().map(|row| row.id).collect());
        return;
    }
    let ids = if held.command {
        let mut ids = workspace.selection.clone();
        if ids.contains(&id) {
            ids.retain(|other| *other != id);
        } else {
            ids.push(id);
        }
        ids
    } else {
        vec![id]
    };
    pick(state, workspace, ids);
    ui.data_mut(|data| data.insert_temp(anchor_id, id));
}

fn menu(ui: &mut Ui, state: &mut State, workspace: &mut Workspace, node: &Node) {
    ui.set_min_width(200.0);
    if ui.button("Rename").clicked() {
        state.renaming = Some((node.id, node.name.clone()));
        ui.close();
    }
    for group in stage::MENU {
        let useful: Vec<Command> = group
            .iter()
            .copied()
            .filter(|command| command.applies(workspace))
            .collect();
        if !useful.is_empty() {
            ui.separator();
        }
        for command in useful {
            let button = Button::new(command.label()).shortcut_text(command.shortcut(ui.ctx()));
            if ui.add(button).clicked() {
                command.run(state, workspace);
                ui.close();
            }
        }
    }
}

fn renaming(state: &State, id: NodeId) -> bool {
    state
        .renaming
        .as_ref()
        .is_some_and(|(other, _)| *other == id)
}

fn rename_field(ui: &mut Ui, state: &mut State, workspace: &mut Workspace, id: NodeId, area: Rect) {
    let Some((_, text)) = &mut state.renaming else {
        return;
    };
    let field = Id::unique(("rename", id));
    let place = area.shrink2(vec2(0.0, 3.0));
    let mut child = ui.new_child(UiBuilder::new().max_rect(place));
    child.spacing_mut().interact_size.y = place.height();
    let mut output = TextEdit::singleline(text)
        .id(field)
        .desired_width(place.width())
        .margin(Margin::symmetric(4, 2))
        .align(Align2::LEFT_CENTER)
        .show(&mut child);
    output
        .response
        .widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Name"));
    if output.response.lost_focus() {
        // Otherwise the canvas would act on the same key.
        let cancelled = ui.input_mut(|input| {
            input.consume_key(Modifiers::NONE, Key::Enter);
            input.consume_key(Modifiers::NONE, Key::Escape)
        });
        let name = text.trim().to_owned();
        state.renaming = None;
        if !cancelled && !name.is_empty() {
            let result = workspace
                .session
                .edit(|document| document.update(id, |node| node.name = name));
            state.attempt(result);
        }
    } else if !output.response.has_focus() {
        output.response.request_focus();
        let all = CCursorRange::two(CCursor::new(0), CCursor::new(text.chars().count()));
        output.state.cursor.set_char_range(Some(all));
        output.state.store(ui.ctx(), field);
    }
}

fn drag(ui: &Ui, state: &mut State, workspace: &mut Workspace, rows: &[Row], top: f32) {
    let Some(dragged) = DragAndDrop::payload::<Dragged>(ui.ctx()) else {
        return;
    };
    let view = ui.clip_rect();
    let pointer = ui.input(|input| input.pointer.latest_pos());
    let Some(at) = pointer.filter(|at| view.contains(*at)) else {
        return;
    };
    ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
    let scroll = if at.y < view.top() + EDGE {
        8.0
    } else if at.y > view.bottom() - EDGE {
        -8.0
    } else {
        0.0
    };
    if scroll != 0.0 {
        ui.scroll_with_delta(vec2(0.0, scroll));
        ui.ctx().request_repaint();
    }
    let document = Arc::clone(workspace.session.document());
    let area = |index: usize| {
        let y = top + index as f32 * theme::ROW;
        Rect::from_x_y_ranges(ui.max_rect().x_range(), y..=y + theme::ROW)
    };
    let below = ((at.y - top) / theme::ROW).max(0.0) as usize;
    let spot = if below < rows.len() {
        spot(&document, state, &rows[below], area(below), at.y)
    } else {
        Some(Spot {
            parent: workspace.page,
            index: Some(0),
            mark: Mark::Line {
                y: area(rows.len()).top(),
                depth: 0,
            },
        })
    };
    let Some(spot) = spot.filter(|spot| {
        let inside = |id: &NodeId| document.contains(*id, spot.parent);
        !dragged.0.iter().any(inside)
    }) else {
        return;
    };
    let stroke = Stroke::new(2.0, theme::ACCENT);
    match spot.mark {
        Mark::Line { y, depth } => {
            let left = ui.max_rect().left() + 6.0 + depth as f32 * INDENT;
            ui.painter().hline(left..=view.right() - 6.0, y, stroke);
        }
        Mark::Around(row) => {
            ui.painter()
                .rect_stroke(row, theme::ROUND, stroke, StrokeKind::Inside);
        }
    }
    if ui.input(|input| input.pointer.any_released()) {
        DragAndDrop::clear_payload(ui.ctx());
        let result = workspace
            .session
            .edit(|document| document.reparent(&dragged.0, spot.parent, spot.index));
        state.attempt(result);
        workspace.tidy();
    }
}

/// Where a drop on this row goes. The list shows children back to front, so "above" is in front.
fn spot(document: &Document, state: &State, row: &Row, area: Rect, y: f32) -> Option<Spot> {
    let node = document.node(row.id)?;
    let part = (y - area.top()) / area.height();
    let holds = matches!(
        node.kind,
        Kind::Frame | Kind::Section | Kind::Group | Kind::Component | Kind::VariantSet
    ) && node.source.is_none();
    if holds && (0.25..0.75).contains(&part) {
        return Some(Spot {
            parent: node.id,
            index: None,
            mark: Mark::Around(area),
        });
    }
    let above = part < 0.5;
    if !above && state.expanded.contains(&node.id) && !node.children.is_empty() {
        return Some(Spot {
            parent: node.id,
            index: None,
            mark: Mark::Line {
                y: area.bottom(),
                depth: row.depth + 1,
            },
        });
    }
    let parent = node.parent?;
    let place = document
        .node(parent)?
        .children
        .iter()
        .position(|child| *child == node.id)?;
    Some(Spot {
        parent,
        index: Some(place + usize::from(above)),
        mark: Mark::Line {
            y: if above { area.top() } else { area.bottom() },
            depth: row.depth,
        },
    })
}

fn pages(ui: &mut Ui, state: &mut State, workspace: &mut Workspace) {
    ui.spacing_mut().item_spacing.y = 0.0;
    let document = Arc::clone(workspace.session.document());
    let (_, header) = ui.allocate_space(vec2(ui.available_width(), theme::ROW));
    ui.painter().text(
        header.left_center() + vec2(12.0, 0.0),
        Align2::LEFT_CENTER,
        "Pages",
        theme::strong(12.5),
        theme::TEXT,
    );
    let place = Rect::from_center_size(header.right_center() - vec2(19.0, 0.0), vec2(26.0, 26.0));
    let mut child = ui.new_child(UiBuilder::new().max_rect(place));
    if widgets::icon_button(&mut child, theme::icon::PLUS, "Add page", false).clicked() {
        add_page(state, workspace, &document);
    }
    ScrollArea::vertical()
        .id_salt("page-list")
        .auto_shrink(false)
        .show(ui, |ui| {
            for id in &document.pages {
                page(ui, state, workspace, &document, *id);
            }
        });
}

fn switch(state: &mut State, workspace: &mut Workspace, page: NodeId) {
    workspace.page = page;
    workspace.selection.clear();
    state.fit = true;
}

fn add_page(state: &mut State, workspace: &mut Workspace, document: &Document) {
    let taken = |name: &str| {
        document
            .pages
            .iter()
            .any(|id| document.node(*id).is_some_and(|page| page.name == name))
    };
    let mut count = document.pages.len() + 1;
    while taken(&format!("Page {count}")) {
        count += 1;
    }
    let result = workspace
        .session
        .edit(|document| Ok(document.add_page(&format!("Page {count}"))));
    if let Some(id) = state.attempt(result) {
        switch(state, workspace, id);
    }
}

fn page(
    ui: &mut Ui,
    state: &mut State,
    workspace: &mut Workspace,
    document: &Document,
    id: NodeId,
) {
    let Some(node) = document.node(id) else {
        return;
    };
    let (_, area) = ui.allocate_space(vec2(ui.available_width(), theme::ROW));
    let response = ui.interact(area, Id::unique(("page", id)), Sense::click());
    let current = workspace.page == id;
    response.widget_info(|| WidgetInfo::selected(Role::Button, true, current, &node.name));
    let fill = if current {
        theme::ACCENT_DIM
    } else if response.hovered() {
        theme::HOVER.gamma_multiply(0.6)
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(area, 0, fill);
    let name = Rect::from_min_max(area.min + vec2(12.0, 0.0), area.max - vec2(8.0, 0.0));
    if renaming(state, id) {
        rename_field(ui, state, workspace, id, name);
    } else {
        truncated(
            ui.painter(),
            name.left_center(),
            Align2::LEFT_CENTER,
            &node.name,
            body_font(ui),
            theme::TEXT,
            name.width(),
        );
    }
    if response.clicked() && !current {
        switch(state, workspace, id);
    }
    if response.double_clicked() {
        state.renaming = Some((id, node.name.clone()));
    }
    response.context_menu(|ui| {
        ui.set_min_width(140.0);
        if ui.button("Rename").clicked() {
            state.renaming = Some((id, node.name.clone()));
            ui.close();
        }
        if document.pages.len() > 1 && ui.button("Delete").clicked() {
            let result = workspace.session.edit(|document| document.remove(id));
            if state.attempt(result).is_some() && current {
                workspace.tidy();
                switch(state, workspace, workspace.page);
            }
            ui.close();
        }
    });
}
