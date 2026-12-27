//! The GPU texture that shows the document inside the window.

use eframe::egui::TextureId;
use eframe::egui_wgpu::RenderState;
use eframe::wgpu::{FilterMode, TextureViewDescriptor};
use vello_gpu::kurbo::Affine;

use crate::document::{Color, Document, Kind, NodeId, Problem};
use crate::layout::text::TextEngine;
use crate::render::canvas::Color as Ink;
use crate::render::gpu::{Gpu, GpuError};
use crate::render::painter::Painter;

pub struct Picture {
    state: RenderState,
    painter: Painter,
    pub texture: TextureId,
    /// What the texture shows now, so unchanged frames cost nothing.
    shown: Option<Vec<u64>>,
}

impl Picture {
    pub const fn gpu(&self) -> &Gpu {
        self.painter.canvas.gpu()
    }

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
        self.shown = Some(key);
        Ok(())
    }

    /// Draws some nodes to an image. This borrows the texture, so the next frame redraws it.
    pub fn snapshot(
        &mut self,
        document: &Document,
        text: &mut TextEngine,
        ids: &[NodeId],
        scale: f64,
    ) -> Result<image::RgbaImage, Problem> {
        self.shown = None;
        self.painter
            .snapshot(document, text, ids, scale)
            .map_err(|e| Problem(e.0))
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

/// Draws everything on a page, back to front.
pub fn page(
    painter: &mut Painter,
    document: &Document,
    text: &mut TextEngine,
    page: NodeId,
    view: Affine,
) -> Result<(), GpuError> {
    let Some(page) = document.node(page).filter(|node| node.kind == Kind::Page) else {
        return Ok(());
    };
    for child in &page.children {
        painter.draw(document, text, *child, view)?;
    }
    Ok(())
}
