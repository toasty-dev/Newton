use eframe::egui;
use newton::render::{
    canvas::{Canvas, Color},
    gpu::Gpu,
};
use vello_gpu::kurbo::{Affine, RoundedRect, Shape};

struct App {
    canvas: Canvas,
    texture: egui::TextureId,
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let size = ui.available_size();
        let scale = ui.ctx().pixels_per_point();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let (w, h) = ((size.x * scale) as u16, (size.y * scale) as u16);
        self.canvas.begin(w, h, Color::from_rgb8(40, 40, 44));
        let r = RoundedRect::new(60.0, 60.0, 460.0, 260.0, 24.0).to_path(0.1);
        self.canvas
            .fill(&r, Affine::IDENTITY, Color::from_rgb8(90, 140, 255));
        self.canvas.finish().expect("draw");
        let state = frame.wgpu_render_state().expect("wgpu");
        state
            .renderer
            .write()
            .update_egui_texture_from_wgpu_texture(
                &state.device,
                &self
                    .canvas
                    .target()
                    .create_view(&eframe::wgpu::TextureViewDescriptor::default()),
                eframe::wgpu::FilterMode::Nearest,
                self.texture,
            );
        ui.image((self.texture, size));
    }
}

fn main() -> eframe::Result {
    eframe::run_native(
        "Newton",
        eframe::NativeOptions::default(),
        Box::new(|cc| {
            let state = cc.wgpu_render_state.as_ref().ok_or("no wgpu")?;
            let gpu = Gpu {
                device: state.device.clone(),
                queue: state.queue.clone(),
            };
            let canvas = Canvas::new(gpu, 64, 64);
            let texture = state.renderer.write().register_native_texture(
                &state.device,
                &canvas
                    .target()
                    .create_view(&eframe::wgpu::TextureViewDescriptor::default()),
                eframe::wgpu::FilterMode::Nearest,
            );
            Ok(Box::new(App { canvas, texture }))
        }),
    )
}
