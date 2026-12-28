//! The GPU texture that shows the document inside the window.

use std::sync::Arc;

use eframe::egui::TextureId;
use eframe::egui_wgpu::RenderState;
use eframe::wgpu::{FilterMode, TextureViewDescriptor};
use vello_gpu::kurbo::{Affine, Point, Rect, Vec2};

use crate::document::{Color, Document, NodeId, Problem};
use crate::layout::text::TextEngine;
use crate::render::canvas::Color as Ink;
use crate::render::damage::{damage, looks_behind};
use crate::render::gpu::{Gpu, GpuError};
use crate::render::painter::Painter;

/// Drawing less than this part of the canvas again beats drawing all of it.
const WORTHWHILE: f64 = 0.6;

/// The page as the canvas should show it.
#[derive(Clone)]
pub struct Scene {
    pub document: Arc<Document>,
    pub page: NodeId,
    /// The page position at the top left.
    pub origin: Point,
    /// Pixels for each unit of the page.
    pub zoom: f64,
    pub size: (u16, u16),
}

impl Scene {
    fn view(&self) -> Affine {
        Affine::scale(self.zoom) * Affine::translate(-self.origin.to_vec2())
    }

    fn whole(&self) -> Rect {
        Rect::new(0.0, 0.0, f64::from(self.size.0), f64::from(self.size.1))
    }
}

pub struct Picture {
    state: RenderState,
    painter: Painter,
    pub texture: TextureId,
    /// What the texture shows now, so unchanged frames cost nothing.
    shown: Option<Vec<u64>>,
    /// The page shown, and whether anything on it looks at what is behind.
    scene: Option<(Scene, bool)>,
}

impl Picture {
    pub fn new(state: &RenderState) -> Self {
        let gpu = Gpu {
            device: state.device.clone(),
            queue: state.queue.clone(),
        };
        let painter = Painter::new(gpu);
        let view = painter
            .canvas
            .target()
            .create_view(&TextureViewDescriptor::default());
        let texture = state.renderer.write().register_native_texture(
            &state.device,
            &view,
            FilterMode::Nearest,
        );
        Self {
            state: state.clone(),
            painter,
            texture,
            shown: None,
            scene: None,
        }
    }

    /// Redraws only when `key` differs from last time.
    pub fn refresh(
        &mut self,
        key: Vec<u64>,
        size: (u16, u16),
        background: Ink,
        paint: impl FnOnce(&mut Painter) -> Result<(), GpuError>,
    ) -> Result<(), GpuError> {
        if self.shown.as_ref() == Some(&key) {
            return Ok(());
        }
        self.painter.begin(size.0.max(1), size.1.max(1), background);
        paint(&mut self.painter)?;
        self.painter.finish()?;
        self.present();
        self.shown = Some(key);
        Ok(())
    }

    /// Shows a page, reusing what the last picture already has of it. Returns the page position
    /// that ended up at the top left, at most half a pixel from the one asked for.
    pub fn page(&mut self, mut scene: Scene, text: &mut TextEngine) -> Result<Point, GpuError> {
        let last = self.scene.take();
        let background = backdrop(&scene.document, scene.page);
        let behind = match &last {
            Some((old, behind))
                if old.page == scene.page && Arc::ptr_eq(&old.document, &scene.document) =>
            {
                *behind
            }
            _ => looks_behind(&scene.document, scene.page),
        };
        let kept = last
            .filter(|(old, was_behind)| {
                let fits = old.page == scene.page
                    && old.size == scene.size
                    && old.zoom.to_bits() == scene.zoom.to_bits()
                    && backdrop(&old.document, old.page) == background;
                let same =
                    old.origin == scene.origin && Arc::ptr_eq(&old.document, &scene.document);
                fits && (same || !(behind || *was_behind || self.painter.is_crowded()))
            })
            .and_then(|(old, _)| reuse(&old, &mut scene, text));
        let page = scene.document.node(scene.page);
        let children = page.map_or(&[][..], |page| &page.children);
        self.painter.canvas.quick_text = true;
        if let Some((shift, areas)) = kept {
            if shift != (0, 0) || !areas.is_empty() {
                self.painter.canvas.resume(shift.0, shift.1);
                for area in areas {
                    self.painter.canvas.renew(area);
                    for child in children {
                        self.painter.draw_within(
                            &scene.document,
                            text,
                            *child,
                            scene.view(),
                            area,
                        )?;
                    }
                    self.painter.canvas.pop();
                }
                self.painter.finish_part()?;
                self.present();
            }
        } else {
            let (width, height) = scene.size;
            self.painter.begin(width, height, background);
            for child in children {
                self.painter
                    .draw(&scene.document, text, *child, scene.view())?;
            }
            self.painter.finish()?;
            self.present();
        }
        let origin = scene.origin;
        self.scene = Some((scene, behind));
        Ok(origin)
    }

    /// Hands the finished picture to egui.
    fn present(&self) {
        let view = self
            .painter
            .canvas
            .target()
            .create_view(&TextureViewDescriptor::default());
        self.state
            .renderer
            .write()
            .update_egui_texture_from_wgpu_texture(
                &self.state.device,
                &view,
                FilterMode::Nearest,
                self.texture,
            );
    }

    /// Draws some nodes to an image, leaving the picture on screen as it is.
    pub fn snapshot(
        &mut self,
        document: &Document,
        text: &mut TextEngine,
        ids: &[NodeId],
        scale: f64,
    ) -> Result<image::RgbaImage, Problem> {
        let kept = self.painter.canvas.keep();
        let drawn = self.painter.snapshot(document, text, ids, scale);
        self.painter.canvas.restore(kept);
        drawn.map_err(|e| Problem(e.0))
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        self.state.renderer.write().free_texture(&self.texture);
    }
}

pub const fn ink(color: Color) -> Ink {
    let [red, green, blue, alpha] = color.0;
    Ink::from_rgba8(red, green, blue, alpha)
}

/// The solid color behind everything on a page.
pub fn backdrop(document: &Document, page: NodeId) -> Ink {
    let fill = document.node(page).and_then(|page| page.fills.first());
    let color = fill.and_then(|paint| document.color(paint));
    ink(Color(color.map_or([24, 24, 26, 255], |c| {
        [c.0[0], c.0[1], c.0[2], 255]
    })))
}

/// Whole pixels to move by. Exactly half a pixel stays put, or the picture would move back and
/// forth on every frame.
fn steps(moved: f64) -> f64 {
    (moved.abs() - 0.5 - 1e-6).ceil().max(0.0).copysign(moved)
}

/// How far the last picture moves, and which parts of the canvas it can't provide. Moves only by
/// whole pixels, so `new` is adjusted to match. Nothing when starting over is better.
fn reuse(old: &Scene, new: &mut Scene, text: &mut TextEngine) -> Option<((i32, i32), Vec<Rect>)> {
    let whole = new.whole();
    let moved = (old.origin - new.origin) * new.zoom;
    let (across, down) = (steps(moved.x), steps(moved.y));
    if across.abs() >= whole.x1 || down.abs() >= whole.y1 {
        return None;
    }
    new.origin = old.origin - Vec2::new(across, down) / new.zoom;
    let mut areas = Vec::new();
    if across != 0.0 {
        let from = if across > 0.0 { 0.0 } else { whole.x1 + across };
        areas.push(Rect::new(from, 0.0, from + across.abs(), whole.y1));
    }
    if down != 0.0 {
        let from = if down > 0.0 { 0.0 } else { whole.y1 + down };
        areas.push(Rect::new(0.0, from, whole.x1, from + down.abs()));
    }
    if !Arc::ptr_eq(&old.document, &new.document) {
        let changed = damage(&old.document, &new.document, new.page, text)?;
        // Soft edges spill into the pixels around them.
        let area = new.view().transform_rect_bbox(changed).inflate(2.0, 2.0);
        let area = area.expand().intersect(whole);
        if changed != Rect::ZERO && !area.is_zero_area() {
            areas.push(area);
        }
    }
    let drawn: f64 = areas.iter().map(Rect::area).sum();
    (drawn <= whole.area() * WORTHWHILE).then_some(((across as i32, down as i32), areas))
}
