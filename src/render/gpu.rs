use std::fmt;

use eframe::wgpu;

pub const DEEP: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

#[derive(Debug)]
pub struct GpuError(pub String);

impl fmt::Display for GpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for GpuError {}

/// The device drawing happens on: egui's own in the app, a private one when headless.
#[derive(Clone, Debug)]
pub struct Gpu {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
}

impl Gpu {
    pub fn headless() -> Result<Self, GpuError> {
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))
        .map_err(|e| GpuError(format!("no graphics adapter: {e}")))?;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                .map_err(|e| GpuError(format!("graphics device failed: {e}")))?;
        Ok(Self { device, queue })
    }

    pub fn texture(&self, width: u32, height: u32) -> wgpu::Texture {
        self.texture_of(width, height, wgpu::TextureFormat::Rgba8Unorm)
    }

    /// Fine enough steps that soft fades don't turn into visible bands while layers pile up.
    pub fn deep_texture(&self, width: u32, height: u32) -> wgpu::Texture {
        self.texture_of(width, height, DEEP)
    }

    fn texture_of(&self, width: u32, height: u32, format: wgpu::TextureFormat) -> wgpu::Texture {
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("newton"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        })
    }

    pub fn upload(&self, pixels: &image::RgbaImage) -> wgpu::Texture {
        let texture = self.texture(pixels.width(), pixels.height());
        self.queue.write_texture(
            texture.as_image_copy(),
            pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(pixels.width() * 4),
                rows_per_image: None,
            },
            texture.size(),
        );
        texture
    }

    /// Reads a texture back as tightly packed premultiplied RGBA.
    pub fn read(&self, texture: &wgpu::Texture) -> Result<Vec<u8>, GpuError> {
        let row = (texture.width() * 4) as usize;
        let padded = (texture.width() * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("newton readback"),
            size: u64::from(padded) * u64::from(texture.height()),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: None,
                },
            },
            texture.size(),
        );
        self.queue.submit([encoder.finish()]);
        let (sender, receiver) = std::sync::mpsc::channel();
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = sender.send(result);
            });
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| GpuError(format!("graphics device stopped responding: {e}")))?;
        receiver
            .recv()
            .map_err(|e| GpuError(e.to_string()))?
            .map_err(|e| GpuError(format!("reading the image back failed: {e}")))?;
        let mapped = buffer
            .slice(..)
            .get_mapped_range()
            .map_err(|e| GpuError(format!("reading the image back failed: {e}")))?;
        Ok(mapped
            .chunks_exact(padded as usize)
            .flat_map(|line| &line[..row])
            .copied()
            .collect())
    }
}
