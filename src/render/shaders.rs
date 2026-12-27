//! Effects vello has no filter for, as small shader passes from one texture to another.

use eframe::wgpu;
use vello_gpu::kurbo::{Affine, Point};

use super::canvas::Color;
use super::gpu::{DEEP, Gpu};

#[derive(Debug)]
pub struct Shaders {
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    glass: wgpu::RenderPipeline,
    roughen: wgpu::RenderPipeline,
    halve: wgpu::RenderPipeline,
    blur: wgpu::RenderPipeline,
    settle: wgpu::RenderPipeline,
}

/// Measured in canvas pixels, except where noted.
#[derive(Clone, Copy, Debug)]
pub struct Lens {
    pub depth: f64,
    /// How far the view shifts at the very edge.
    pub shift: f64,
    /// 0 to 1.
    pub dispersion: f64,
    /// Points towards the light, one long.
    pub light: (f64, f64),
    /// 0 to 1.
    pub strength: f64,
    pub rim: f64,
    pub frost: f32,
}

/// A texture and where its top left is on the canvas.
#[derive(Clone, Copy)]
pub struct Placed<'a> {
    pub texture: &'a wgpu::Texture,
    pub origin: Point,
}

impl Shaders {
    pub fn new(gpu: &Gpu) -> Self {
        let device = &gpu.device;
        let module = device.create_shader_module(wgpu::include_wgsl!("effects.wgsl"));
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty,
            count: None,
        };
        let buffer = |ty| wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("newton effects"),
            entries: &[
                entry(0, buffer(wgpu::BufferBindingType::Uniform)),
                entry(
                    1,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                entry(
                    2,
                    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                ),
                entry(
                    3,
                    buffer(wgpu::BufferBindingType::Storage { read_only: true }),
                ),
            ],
        });
        let shared = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("newton effects"),
            bind_group_layouts: &[Some(&layout)],
            ..Default::default()
        });
        let pipeline = |name, format: wgpu::TextureFormat| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(name),
                layout: Some(&shared),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("cover"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(name),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(format.into())],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self {
            glass: pipeline("glass", DEEP),
            roughen: pipeline("roughen", DEEP),
            halve: pipeline("halve", DEEP),
            blur: pipeline("blur", DEEP),
            settle: pipeline("settle", wgpu::TextureFormat::Rgba8Unorm),
            layout,
            sampler,
        }
    }

    /// What shows through a lens whose outline is `edges`, from the point `origin`.
    pub fn glass(
        &self,
        gpu: &Gpu,
        behind: Placed,
        edges: &[[f32; 4]],
        lens: &Lens,
        (origin, width, height): (Point, u32, u32),
    ) -> wgpu::Texture {
        let mut settings = start(origin, behind.origin, Affine::IDENTITY);
        settings.extend(
            [
                lens.depth.max(0.01),
                lens.shift,
                lens.light.0,
                lens.light.1,
                lens.strength,
                lens.dispersion,
                lens.rim,
            ]
            .map(|v| (v as f32).to_bits()),
        );
        settings.push(edges.len() as u32);
        let edges: Vec<u32> = edges.iter().flatten().map(|v| v.to_bits()).collect();
        self.pass(
            gpu,
            &self.glass,
            behind.texture,
            &settings,
            &edges,
            (width, height),
        )
    }

    /// Scatters a layer's pixels up to `radius` in the layer's own units, set by `transform`.
    pub fn roughen(
        &self,
        gpu: &Gpu,
        layer: Placed,
        transform: Affine,
        (size, radius): (f64, f64),
    ) -> wgpu::Texture {
        let mut settings = start(layer.origin, layer.origin, transform);
        settings.extend([size.max(0.1) as f32, radius as f32].map(f32::to_bits));
        settings.resize(22, 0);
        let area = (layer.texture.width(), layer.texture.height());
        self.pass(gpu, &self.roughen, layer.texture, &settings, &[0; 4], area)
    }

    /// Half as large, starting from the pixel `origin`, which may lie outside.
    pub fn halve(
        &self,
        gpu: &Gpu,
        texture: &wgpu::Texture,
        origin: Point,
        size: (u32, u32),
    ) -> wgpu::Texture {
        let mut settings = start(origin, Point::ZERO, Affine::IDENTITY);
        settings.resize(22, 0);
        self.pass(gpu, &self.halve, texture, &settings, &[0; 4], size)
    }

    /// Blurs by `sigma` pixels. With a color, only the shape counts and is drawn in that color.
    pub fn blur(
        &self,
        gpu: &Gpu,
        texture: &wgpu::Texture,
        sigma: f64,
        color: Option<Color>,
    ) -> wgpu::Texture {
        let size = (texture.width(), texture.height());
        let tint = color.map_or([0.0; 4], |color| color.premultiply().components);
        let along = |texture: &wgpu::Texture, direction: [f32; 2], tinted: bool| {
            let mut settings = vec![0; 8];
            settings.extend(tint.map(f32::to_bits));
            settings.extend([0, 0]);
            settings.extend([sigma as f32, 0.0].map(f32::to_bits));
            settings.extend(direction.map(f32::to_bits));
            settings.push(f32::from(u8::from(tinted)).to_bits());
            settings.resize(22, 0);
            self.pass(gpu, &self.blur, texture, &settings, &[0; 4], size)
        };
        let half = along(texture, [1.0, 0.0], false);
        along(&half, [0.0, 1.0], color.is_some())
    }

    /// Brings a finished picture down to the 8 bits screens and files use.
    pub fn settle(&self, gpu: &Gpu, picture: &wgpu::Texture, onto: &wgpu::Texture) {
        self.draw(gpu, &self.settle, picture, &[0; 22], &[0; 4], onto);
    }

    fn pass(
        &self,
        gpu: &Gpu,
        pipeline: &wgpu::RenderPipeline,
        source: &wgpu::Texture,
        settings: &[u32],
        edges: &[u32],
        (width, height): (u32, u32),
    ) -> wgpu::Texture {
        let target = gpu.deep_texture(width, height);
        self.draw(gpu, pipeline, source, settings, edges, &target);
        target
    }

    fn draw(
        &self,
        gpu: &Gpu,
        pipeline: &wgpu::RenderPipeline,
        source: &wgpu::Texture,
        settings: &[u32],
        edges: &[u32],
        target: &wgpu::Texture,
    ) {
        let fill = |words: &[u32], usage| {
            let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_ne_bytes()).collect();
            let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("newton effects"),
                size: bytes.len() as u64,
                usage: usage | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            gpu.queue.write_buffer(&buffer, 0, &bytes);
            buffer
        };
        let settings = fill(settings, wgpu::BufferUsages::UNIFORM);
        let edges = fill(edges, wgpu::BufferUsages::STORAGE);
        let view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let entry = |binding, resource| wgpu::BindGroupEntry { binding, resource };
        let group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("newton effects"),
            layout: &self.layout,
            entries: &[
                entry(0, settings.as_entire_binding()),
                entry(1, wgpu::BindingResource::TextureView(&view)),
                entry(2, wgpu::BindingResource::Sampler(&self.sampler)),
                entry(3, edges.as_entire_binding()),
            ],
        });
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let onto = target.create_view(&wgpu::TextureViewDescriptor::default());
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("newton effects"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &onto,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);
        gpu.queue.submit([encoder.finish()]);
    }
}

/// The settings both passes begin with, in the order the shader declares them.
fn start(origin: Point, source: Point, transform: Affine) -> Vec<u32> {
    let (inward, outward) = (transform.inverse().as_coeffs(), transform.as_coeffs());
    [origin.x, origin.y, source.x, source.y]
        .iter()
        .chain(&inward[..4])
        .chain(&outward[..4])
        .chain(&inward[4..])
        .map(|v| (*v as f32).to_bits())
        .collect()
}
