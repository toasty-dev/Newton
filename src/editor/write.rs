//! Typing directly into text on the canvas.

use std::ops::Range;
use std::sync::Arc;

use eframe::egui::{
    Event, EventFilter, Id, ImeEvent, Key, Modifiers, Painter, PointerButton, Rect as Area, Shape,
    Stroke, Ui, output::IMEOutput,
};
use parley::{Affinity, BoundingBox, Cursor, Layout, Selection};
use vello_gpu::kurbo::{Affine, Point};

use super::state::State;
use super::theme;
use crate::document::{NodeId, Text};
use crate::geometry::{Along, overhang, text_layout};
use crate::layout::text::Shaped;
use crate::mcp::workspace::Workspace;

#[derive(Debug)]
pub struct Writing {
    pub id: NodeId,
    selection: Selection,
    dragging: bool,
}

/// Where the text's own coordinates sit on the page.
struct Placing {
    world: Affine,
    along: Option<Along>,
    size: (f64, f64),
    /// How far letters reach from their path.
    overhang: f64,
}

impl Placing {
    fn on_page(&self, at: Point) -> Point {
        let bend = self
            .along
            .as_ref()
            .map_or(Affine::IDENTITY, |a| a.place(at.x));
        self.world * bend * at
    }

    /// A page point in the text's own coordinates, and whether it is on the text.
    fn in_text(&self, at: Point, slack: f64) -> (Point, bool) {
        let local = self.world.inverse() * at;
        if let Some(along) = &self.along {
            let (inside, away) = along.locate(local);
            return (inside, away <= self.overhang + slack);
        }
        let near = |at: f64, size: f64| at >= -slack && at <= size + slack;
        (
            local,
            near(local.x, self.size.0) && near(local.y, self.size.1),
        )
    }
}

fn placed(workspace: &mut Workspace, id: NodeId) -> Option<(Arc<Shaped>, Placing, String)> {
    let document = Arc::clone(workspace.session.document());
    let node = document.node(id)?;
    let content = node.text.as_ref()?.content.clone();
    let (layout, shift) = text_layout(&document, node, &mut workspace.session.text);
    let placing = Placing {
        world: document.world(id) * Affine::translate((0.0, shift)),
        along: Along::new(node, &layout),
        size: (node.width, node.height),
        overhang: overhang(&document, node),
    };
    Some((layout, placing, content))
}

pub fn start(state: &mut State, workspace: &mut Workspace, id: NodeId) {
    let Some((layout, _, content)) = placed(workspace, id) else {
        return;
    };
    state.select(workspace, vec![id]);
    let end = Cursor::from_byte_index(&layout, content.len(), Affinity::Upstream);
    let begin = Cursor::from_byte_index(&layout, 0, Affinity::Downstream);
    state.writing = Some(Writing {
        id,
        selection: Selection::new(begin, end),
        dragging: false,
    });
}

/// Leaves text editing. Text without any letters is removed, since nothing would show it exists.
pub fn stop(state: &mut State, workspace: &mut Workspace) {
    let Some(writing) = state.writing.take() else {
        return;
    };
    let document = workspace.session.document();
    let is_empty = document.node(writing.id).is_some_and(|node| {
        node.source.is_none() && node.text.as_ref().is_some_and(|t| t.content.is_empty())
    });
    if is_empty {
        let result = workspace
            .session
            .edit_merged("write", |document| document.remove(writing.id));
        state.attempt(result);
        workspace.tidy();
    }
    workspace.session.end_merge();
}

pub fn input(ui: &Ui, canvas: Id, state: &mut State, workspace: &mut Workspace) {
    let Some(id) = state.writing.as_ref().map(|writing| writing.id) else {
        return;
    };
    if placed(workspace, id).is_none() || workspace.selection != [id] {
        stop(state, workspace);
        return;
    }
    if !ui.ctx().text_edit_focused() {
        ui.memory_mut(|memory| {
            memory.request_focus(canvas);
            memory.set_focus_lock_filter(
                canvas,
                EventFilter {
                    tab: true,
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    escape: true,
                },
            );
        });
    }
    let has_focus = ui.memory(|memory| memory.has_focus(canvas));
    let events = ui.input(|input| input.events.clone());
    for event in events {
        let done = match event {
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers,
            } => {
                let over = ui.ctx().layer_id_at(pos) == Some(ui.layer_id());
                press(state, workspace, pos, pressed && over, modifiers.shift)
            }
            Event::PointerMoved(pos) => {
                drag(state, workspace, pos);
                false
            }
            event if has_focus => handle(ui, state, workspace, event),
            _ => false,
        };
        if done {
            stop(state, workspace);
            return;
        }
    }
    place_ime(ui, state, workspace);
}

/// Returns true when the press landed outside the text, which ends editing.
fn press(
    state: &mut State,
    workspace: &mut Workspace,
    at: eframe::egui::Pos2,
    pressed: bool,
    extend: bool,
) -> bool {
    let place = state.view.to_page(at);
    let inside_canvas = state.view.area.contains(at);
    let Some(writing) = state.writing.as_mut() else {
        return false;
    };
    writing.dragging = false;
    if !pressed || !inside_canvas {
        return false;
    }
    let Some((layout, placing, _)) = placed(workspace, writing.id) else {
        return true;
    };
    let (local, on_text) = placing.in_text(place, 6.0 / state.view.zoom);
    if !on_text {
        return true;
    }
    let (x, y) = (local.x as f32, local.y as f32);
    writing.selection = if extend {
        writing.selection.extend_to_point(&layout, x, y)
    } else {
        Selection::from_point(&layout, x, y)
    };
    writing.dragging = true;
    false
}

fn drag(state: &mut State, workspace: &mut Workspace, at: eframe::egui::Pos2) {
    let place = state.view.to_page(at);
    let Some(writing) = state.writing.as_mut().filter(|writing| writing.dragging) else {
        return;
    };
    if let Some((layout, placing, _)) = placed(workspace, writing.id) {
        let (local, _) = placing.in_text(place, 0.0);
        writing.selection =
            writing
                .selection
                .extend_to_point(&layout, local.x as f32, local.y as f32);
    }
}

fn handle(ui: &Ui, state: &mut State, workspace: &mut Workspace, event: Event) -> bool {
    let Some(writing) = state.writing.as_ref() else {
        return false;
    };
    let Some((layout, placing, content)) = placed(workspace, writing.id) else {
        return true;
    };
    let range = clamp(&content, writing.selection.text_range());
    match event {
        Event::Text(text) | Event::Paste(text) | Event::Ime(ImeEvent::Commit(text)) => {
            replace(state, workspace, range, &text);
        }
        Event::Copy | Event::Cut if !range.is_empty() => {
            ui.ctx().copy_text(content[range.clone()].to_owned());
            if event == Event::Cut {
                replace(state, workspace, range, "");
            }
        }
        // Text along a path is a single line.
        Event::Key {
            key: Key::Enter,
            pressed: true,
            ..
        } if placing.along.is_some() => return true,
        Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } => return key_down(state, workspace, &layout, &content, key, modifiers),
        _ => {}
    }
    false
}

fn clamp(content: &str, range: Range<usize>) -> Range<usize> {
    let fit = |index: usize| {
        let index = index.min(content.len());
        (0..=index)
            .rev()
            .find(|at| content.is_char_boundary(*at))
            .unwrap_or_default()
    };
    fit(range.start)..fit(range.end)
}

fn key_down(
    state: &mut State,
    workspace: &mut Workspace,
    layout: &Layout<()>,
    content: &str,
    key: Key,
    held: Modifiers,
) -> bool {
    let Some(writing) = state.writing.as_mut() else {
        return false;
    };
    let now = writing.selection;
    let (extend, word) = (held.shift, held.command);
    let moved = match key {
        Key::Escape => return true,
        Key::Enter if held.command => return true,
        Key::ArrowLeft if word => now.previous_visual_word(layout, extend),
        Key::ArrowLeft => now.previous_visual(layout, extend),
        Key::ArrowRight if word => now.next_visual_word(layout, extend),
        Key::ArrowRight => now.next_visual(layout, extend),
        Key::ArrowUp => now.previous_line(layout, extend),
        Key::ArrowDown => now.next_line(layout, extend),
        Key::Home => now.line_start(layout, extend),
        Key::End => now.line_end(layout, extend),
        Key::A if held.command => Selection::new(
            Cursor::from_byte_index(layout, 0, Affinity::Downstream),
            Cursor::from_byte_index(layout, content.len(), Affinity::Upstream),
        ),
        Key::Z if held.command => {
            if extend {
                workspace.session.redo();
            } else {
                workspace.session.undo();
            }
            workspace.tidy();
            return workspace.selection.is_empty();
        }
        Key::Backspace | Key::Delete => {
            let mut range = clamp(content, now.text_range());
            if range.is_empty() {
                let grown = match (key, word) {
                    (Key::Backspace, false) => now.previous_visual(layout, true),
                    (Key::Backspace, true) => now.previous_visual_word(layout, true),
                    (_, false) => now.next_visual(layout, true),
                    (_, true) => now.next_visual_word(layout, true),
                };
                range = clamp(content, grown.text_range());
            }
            replace(state, workspace, range, "");
            return false;
        }
        Key::Enter => {
            let range = clamp(content, now.text_range());
            replace(state, workspace, range, "\n");
            return false;
        }
        _ => now,
    };
    writing.selection = moved;
    false
}

fn first_line(content: &str) -> String {
    let line = content.lines().next().unwrap_or_default().trim();
    line.chars().take(40).collect()
}

fn replace(state: &mut State, workspace: &mut Workspace, range: Range<usize>, with: &str) {
    let Some(id) = state.writing.as_ref().map(|writing| writing.id) else {
        return;
    };
    let with: String = with
        .replace("\r\n", "\n")
        .chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .collect();
    let caret = range.start + with.len();
    let result = workspace.session.edit_merged("write", |document| {
        document.update(id, |node| {
            let text = node.text.get_or_insert_with(Text::default);
            let auto_named = node.name == "Text" || node.name == first_line(&text.content);
            text.content.replace_range(range, &with);
            // Layers follow their text until someone names them.
            if auto_named && node.source.is_none() {
                let line = first_line(&text.content);
                node.name = if line.is_empty() {
                    "Text".to_owned()
                } else {
                    line
                };
            }
        })
    });
    state.attempt(result);
    if let Some((layout, ..)) = placed(workspace, id)
        && let Some(writing) = state.writing.as_mut()
    {
        writing.selection = Selection::from_byte_index(&layout, caret, Affinity::Downstream);
    }
}

fn caret(state: &State, workspace: &mut Workspace) -> Option<[eframe::egui::Pos2; 2]> {
    let writing = state.writing.as_ref()?;
    let (layout, placing, _) = placed(workspace, writing.id)?;
    let area = writing.selection.focus().geometry(&layout, 1.0);
    Some(
        [(area.x0, area.y0), (area.x0, area.y1)]
            .map(|at| state.view.to_screen(placing.on_page(Point::from(at)))),
    )
}

fn place_ime(ui: &Ui, state: &State, workspace: &mut Workspace) {
    let Some([top, bottom]) = caret(state, workspace) else {
        return;
    };
    ui.output_mut(|output| {
        output.ime = Some(IMEOutput {
            purpose: eframe::egui::IMEPurpose::Normal,
            rect: state.view.area,
            cursor_rect: Area::from_two_pos(top, bottom),
            should_interrupt_composition: false,
        });
    });
}

fn pieces((area, line): (BoundingBox, usize)) -> Vec<(BoundingBox, usize)> {
    let count = (area.width() / 4.0).ceil().clamp(1.0, 500.0) as u32;
    let edge = |step: u32| {
        area.width()
            .mul_add(f64::from(step) / f64::from(count), area.x0)
    };
    (0..count)
        .map(|step| {
            let piece = BoundingBox::new(edge(step), area.y0, edge(step + 1), area.y1);
            (piece, line)
        })
        .collect()
}

pub fn overlay(painter: &Painter, state: &State, workspace: &mut Workspace) {
    let Some(writing) = state.writing.as_ref() else {
        return;
    };
    let Some((layout, placing, _)) = placed(workspace, writing.id) else {
        return;
    };
    let mut areas: Vec<_> = writing.selection.geometry(&layout);
    if placing.along.is_some() {
        // Short pieces follow the curve.
        areas = areas.into_iter().flat_map(pieces).collect();
    }
    for (area, _) in areas {
        let corners = [
            (area.x0, area.y0),
            (area.x1, area.y0),
            (area.x1, area.y1),
            (area.x0, area.y1),
        ]
        .map(|at| state.view.to_screen(placing.on_page(Point::from(at))));
        painter.add(Shape::convex_polygon(
            corners.to_vec(),
            theme::ACCENT.gamma_multiply(0.35),
            Stroke::NONE,
        ));
    }
    if let Some(caret) = caret(state, workspace) {
        painter.line_segment(caret, Stroke::new(1.5, theme::ACCENT));
    }
}
