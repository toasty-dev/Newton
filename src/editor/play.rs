//! The window that plays a prototype.

use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{
    self, Align, CentralPanel, Context, CursorIcon, Frame, Key, Layout, Panel, Rect as Area, Sense,
    Ui, ViewportBuilder, ViewportCommand, ViewportId, pos2, vec2,
};
use eframe::egui::emath::GuiRounding;
use eframe::egui_wgpu::RenderState;
use vello_gpu::kurbo::{Affine, Point, Vec2};
use vello_gpu::peniko::BlendMode;

use super::picture::Picture;
use super::theme::{self, icon};
use super::widgets::icon_button;
use crate::document::{Document, NodeId, Problem};
use crate::mcp::workspace::Workspace;
use crate::prototype::{Layer, Player, Pointer};
use crate::render::canvas::Color as Ink;

const BAR: f32 = 40.0;

pub struct Play {
    player: Player,
    picture: Picture,
    /// What was drawn last. Holding on to it also keeps comparing by address safe.
    drawn: Vec<Layer>,
    count: u64,
    size: egui::Vec2,
    /// The last thing that went wrong while drawing.
    problem: Option<String>,
}

/// The screen the selection is on, else the marked start, else the first one on the page.
fn first_screen(workspace: &Workspace) -> Option<NodeId> {
    let document = workspace.session.document();
    let is_screen = |id: &NodeId| document.node(*id).is_some_and(|node| node.kind.is_frame());
    let children = &document.node(workspace.page)?.children;
    let selected = workspace.selection.first().and_then(|id| {
        std::iter::once(*id)
            .chain(document.ancestors(*id).map(|node| node.id))
            .find(|id| children.contains(id))
    });
    let start = document.start.filter(|id| document.node(*id).is_some());
    selected
        .filter(is_screen)
        .or(start)
        .or_else(|| children.iter().copied().find(is_screen))
}

fn same(a: &[Layer], b: &[Layer]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| {
            Arc::ptr_eq(&a.document, &b.document)
                && a.root == b.root
                && a.offset == b.offset
                && a.opacity.to_bits() == b.opacity.to_bits()
        })
}

impl Play {
    pub fn start(
        render: &RenderState,
        workspace: &Workspace,
        ctx: &Context,
    ) -> Result<Self, Problem> {
        let start = first_screen(workspace)
            .ok_or_else(|| Problem("there is no frame on this page to play".to_owned()))?;
        let document: &Document = workspace.session.document();
        let player = Player::new(document, start, ctx.input(|input| input.time))?;
        let (width, height) = player.size();
        Ok(Self {
            player,
            picture: Picture::new(render),
            drawn: Vec::new(),
            count: 0,
            size: vec2(
                (width as f32).clamp(320.0, 1280.0),
                (height as f32).clamp(320.0, 860.0) + BAR,
            ),
            problem: None,
        })
    }

    /// Returns false once the window was closed.
    pub fn show(&mut self, ctx: &Context) -> bool {
        let builder = ViewportBuilder::default()
            .with_title("Newton prototype")
            .with_app_id("newton")
            .with_inner_size(self.size)
            .with_min_inner_size([280.0, 280.0]);
        ctx.show_viewport_immediate(ViewportId::from_hash_of("play"), builder, |ui, _| {
            let ctx = ui.ctx().clone();
            let mut open = !ctx.input(|input| {
                input.viewport().close_requested() || input.key_pressed(Key::Escape)
            });
            let bar = Frame::new()
                .fill(theme::PANEL)
                .inner_margin(egui::Margin::symmetric(8, 6));
            Panel::top("play bar")
                .exact_size(BAR)
                .frame(bar)
                .show(ui, |ui| open &= self.bar(ui));
            CentralPanel::default()
                .frame(Frame::new().fill(theme::BACKDROP))
                .show(ui, |ui| self.screen(ui));
            if !open {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            open
        })
    }

    fn bar(&mut self, ui: &mut Ui) -> bool {
        let now = ui.input(|input| input.time);
        ui.horizontal_centered(|ui| {
            let back = ui
                .add_enabled_ui(self.player.can_go_back(), |ui| {
                    icon_button(ui, icon::BACK, "Back", false).clicked()
                })
                .inner;
            if back {
                self.player.back(now);
            }
            if icon_button(ui, icon::RESTART, "Start over", false).clicked() {
                self.player.restart(now);
            }
            ui.label(theme::title(self.player.screen_name(), 12.5));
            if let Some(problem) = &self.problem {
                ui.colored_label(theme::DANGER, problem);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                !icon_button(ui, icon::CLOSE, "Close", false).clicked()
            })
            .inner
        })
        .inner
    }

    fn screen(&mut self, ui: &mut Ui) {
        let now = ui.input(|input| input.time);
        self.player.advance(now);
        let (width, height) = self.player.size();
        let room = ui.max_rect();
        let zoom = (room.width() / width.max(1.0) as f32)
            .min(room.height() / height.max(1.0) as f32)
            .min(1.0);
        let size = vec2(width as f32, height as f32) * zoom;
        let area =
            Area::from_center_size(room.center(), size).round_to_pixels(ui.pixels_per_point());
        let response = ui.interact(room, ui.scope_id().with("screen"), Sense::click_and_drag());
        let place = |at: egui::Pos2| {
            let at = (at - area.min) / zoom;
            Point::new(f64::from(at.x), f64::from(at.y))
        };
        for event in ui.input(|input| input.events.clone()) {
            match event {
                egui::Event::PointerMoved(at) => self.player.pointer(Pointer::Move(place(at)), now),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    ..
                } if response.contains_pointer() || !pressed => {
                    let event = if pressed {
                        Pointer::Press(place(pos))
                    } else {
                        Pointer::Release(place(pos))
                    };
                    self.player.pointer(event, now);
                }
                egui::Event::PointerGone => self.player.pointer(Pointer::Leave, now),
                _ => {}
            }
        }
        if response.hovered() && self.player.is_over_hotspot() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        self.draw(ui, area, f64::from(zoom * ui.pixels_per_point()));
        if let Some(wake) = self.player.next_wake() {
            let wait = Duration::from_secs_f64((wake - now).max(0.0));
            ui.ctx().request_repaint_after(wait);
        }
    }

    fn draw(&mut self, ui: &Ui, area: Area, scale: f64) {
        let layers = self.player.layers();
        if !same(&layers, &self.drawn) {
            self.count += 1;
        }
        let pixels = area.size() * ui.pixels_per_point();
        let size = (pixels.x.round() as u16, pixels.y.round() as u16);
        let key = vec![
            self.count,
            u64::from(size.0),
            u64::from(size.1),
            scale.to_bits(),
        ];
        let text = self.player.text();
        let clear = Ink::from_rgba8(0, 0, 0, 0);
        let result = self.picture.refresh(key, size, clear, |painter| {
            for layer in &layers {
                let Some(root) = layer.document.node(layer.root) else {
                    continue;
                };
                // The root's own place on the page doesn't matter here.
                let shift = layer.offset - Vec2::new(root.x, root.y);
                let view = Affine::scale(scale) * Affine::translate(shift);
                let faded = layer.opacity < 1.0;
                if faded {
                    painter
                        .canvas
                        .push_blend(BlendMode::default(), layer.opacity);
                }
                painter.draw(&layer.document, text, layer.root, view)?;
                if faded {
                    painter.canvas.pop();
                }
            }
            Ok(())
        });
        self.problem = result.err().map(|problem| problem.0);
        self.drawn = layers;
        ui.painter().image(
            self.picture.texture,
            area,
            Area::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    }
}
