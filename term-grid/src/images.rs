//! Terminal image quads. The caller provides the terminal state.

use rune::wgpu as gpu;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

use bytemuck::{Pod, Zeroable};

const IMAGE_SHADER: &str = include_str!("image.wgsl");

/// Which protocol an image came from. Ids are only unique within one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ImageProtocol {
    /// Kitty graphics.
    Kitty,
    /// Sixel and iTerm2 inline images, which share one store.
    Inline,
}

/// Identity of one image: its surface, protocol and id within it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageKey {
    /// Surface (route) the image belongs to; ids restart per terminal.
    pub route: u64,
    /// Protocol the image came from.
    pub protocol: ImageProtocol,
    /// Image id within that protocol.
    pub id: u64,
}

#[derive(Clone, Copy, Debug)]
/// Where one image quad goes.
pub struct ImagePlacement {
    /// Image identity.
    pub image: ImageKey,
    /// Draw order; negative is under text.
    pub z_index: i32,
    /// Left edge in cell pixels.
    pub x: f32,
    /// Top edge in cell pixels.
    pub y: f32,
    /// Width in cell pixels.
    pub width: f32,
    /// Height in cell pixels.
    pub height: f32,
    /// Normalized [u0, v0, u1, v1].
    pub source_rect: [f32; 4],
}

#[derive(Clone, Copy, Debug)]
/// Decoded image metadata.
pub struct ImageInfo {
    /// Image width in pixels.
    pub width: usize,
    /// Image height in pixels.
    pub height: usize,
    /// Stamp of the decoded bytes.
    pub stamp: u64,
}

/// Supplies image pixels to the compositor.
pub trait ImageProvider {
    /// Placement and size metadata for an image.
    fn image_info(&self, image: ImageKey) -> Option<ImageInfo>;
    /// Copy an image's RGBA pixels into `buf`; returns the byte count.
    fn image_rgba(&self, image: ImageKey, buf: &mut [u8]) -> usize;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Draw order around the text.
pub enum ImageBucket {
    /// Behind the text.
    UnderText,
    /// Above the text.
    OverText,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct ImageUniforms {
    projection: [f32; 16],
    flags: u32,
    _pad: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct Quad {
    rect: [f32; 4],
    uv: [f32; 4],
}

struct CachedImage {
    stamp: u64,
    _texture: gpu::Texture,
    bind: gpu::BindGroup,
}

/// Compositor pass for terminal images.
pub struct ImagePass {
    pipeline: gpu::RenderPipeline,
    _uniform_layout: gpu::BindGroupLayout,
    image_layout: gpu::BindGroupLayout,
    sampler: gpu::Sampler,
    uniform: gpu::Buffer,
    uniform_bind: gpu::BindGroup,
    vertex: gpu::Buffer,
    vertex_cap: u64,
    images: HashMap<ImageKey, CachedImage>,
    quads: Vec<Quad>,
    draw_ids: Vec<ImageKey>,
    under: Range<u32>,
    over: Range<u32>,
    prepared: bool,
}

impl ImagePass {
    /// Create the image pass for a device and target format.
    pub fn new(device: &gpu::Device, format: gpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(gpu::ShaderModuleDescriptor {
            label: Some("images"),
            source: gpu::ShaderSource::Wgsl(IMAGE_SHADER.into()),
        });
        let uniform_layout = device.create_bind_group_layout(&gpu::BindGroupLayoutDescriptor {
            label: Some("images.uniform"),
            entries: &[gpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: gpu::ShaderStages::VERTEX_FRAGMENT,
                ty: gpu::BindingType::Buffer {
                    ty: gpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let image_layout = device.create_bind_group_layout(&gpu::BindGroupLayoutDescriptor {
            label: Some("images.tex"),
            entries: &[
                gpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: gpu::ShaderStages::FRAGMENT,
                    ty: gpu::BindingType::Texture {
                        sample_type: gpu::TextureSampleType::Float { filterable: true },
                        view_dimension: gpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                gpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: gpu::ShaderStages::FRAGMENT,
                    ty: gpu::BindingType::Sampler(gpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let sampler = device.create_sampler(&gpu::SamplerDescriptor {
            label: Some("images"),
            mag_filter: gpu::FilterMode::Linear,
            min_filter: gpu::FilterMode::Linear,
            ..Default::default()
        });
        let pipeline_layout = device.create_pipeline_layout(&gpu::PipelineLayoutDescriptor {
            label: Some("images"),
            bind_group_layouts: &[Some(&uniform_layout), Some(&image_layout)],
            immediate_size: 0,
        });
        let attrs = [
            gpu::VertexAttribute {
                format: gpu::VertexFormat::Float32x4,
                offset: 0,
                shader_location: 0,
            },
            gpu::VertexAttribute {
                format: gpu::VertexFormat::Float32x4,
                offset: 16,
                shader_location: 1,
            },
        ];
        let pipeline = device.create_render_pipeline(&gpu::RenderPipelineDescriptor {
            label: Some("images"),
            layout: Some(&pipeline_layout),
            vertex: gpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(gpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Quad>() as u64,
                    step_mode: gpu::VertexStepMode::Instance,
                    attributes: &attrs,
                })],
            },
            primitive: gpu::PrimitiveState {
                topology: gpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(gpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(gpu::ColorTargetState {
                    format,
                    blend: Some(premul_blend()),
                    write_mask: gpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let uniform = device.create_buffer(&gpu::BufferDescriptor {
            label: Some("images.uniform"),
            size: std::mem::size_of::<ImageUniforms>() as u64,
            usage: gpu::BufferUsages::UNIFORM | gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let uniform_bind = device.create_bind_group(&gpu::BindGroupDescriptor {
            label: Some("images.uniform"),
            layout: &uniform_layout,
            entries: &[gpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            }],
        });
        let vertex_cap = (std::mem::size_of::<Quad>() * 8) as u64;
        let vertex = device.create_buffer(&gpu::BufferDescriptor {
            label: Some("images.quads"),
            size: vertex_cap,
            usage: gpu::BufferUsages::VERTEX | gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            pipeline,
            _uniform_layout: uniform_layout,
            image_layout,
            sampler,
            uniform,
            uniform_bind,
            vertex,
            vertex_cap,
            images: HashMap::new(),
            quads: Vec::new(),
            draw_ids: Vec::new(),
            under: 0..0,
            over: 0..0,
            prepared: false,
        }
    }

    /// Ensure textures exist for placements and upload image data when stamps change.
    pub fn sync(
        &mut self,
        device: &gpu::Device,
        queue: &gpu::Queue,
        placements: &[ImagePlacement],
        provider: &impl ImageProvider,
    ) {
        for placement in placements {
            let Some(info) = provider.image_info(placement.image) else {
                continue;
            };
            let fresh = self
                .images
                .get(&placement.image)
                .is_none_or(|cached| cached.stamp != info.stamp);
            if !fresh {
                continue;
            }
            let expected = info.width.saturating_mul(info.height).saturating_mul(4);
            let mut rgba = vec![0u8; expected];
            let written = provider.image_rgba(placement.image, &mut rgba);
            if written < expected || info.width == 0 || info.height == 0 {
                continue;
            }
            let texture = device.create_texture(&gpu::TextureDescriptor {
                label: Some("images.tex"),
                size: gpu::Extent3d {
                    width: info.width as u32,
                    height: info.height as u32,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: gpu::TextureDimension::D2,
                format: gpu::TextureFormat::Rgba8Unorm,
                usage: gpu::TextureUsages::TEXTURE_BINDING | gpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            queue.write_texture(
                texture.as_image_copy(),
                &rgba,
                gpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some((info.width * 4) as u32),
                    rows_per_image: Some(info.height as u32),
                },
                texture.size(),
            );
            let view = texture.create_view(&gpu::TextureViewDescriptor::default());
            let bind = device.create_bind_group(&gpu::BindGroupDescriptor {
                label: Some("images.tex"),
                layout: &self.image_layout,
                entries: &[
                    gpu::BindGroupEntry {
                        binding: 0,
                        resource: gpu::BindingResource::TextureView(&view),
                    },
                    gpu::BindGroupEntry {
                        binding: 1,
                        resource: gpu::BindingResource::Sampler(&self.sampler),
                    },
                ],
            });
            self.images.insert(
                placement.image,
                CachedImage {
                    stamp: info.stamp,
                    _texture: texture,
                    bind,
                },
            );
        }
        let live: HashSet<ImageKey> = placements.iter().map(|placement| placement.image).collect();
        self.images.retain(|key, _| live.contains(key));
        self.prepared = false;
    }

    /// Drop every cached image.
    pub fn clear(&mut self) {
        self.images.clear();
        self.prepared = false;
    }

    #[allow(clippy::too_many_arguments)]
    /// Draw one z-bucket of image quads into the pass.
    pub fn draw(
        &mut self,
        device: &gpu::Device,
        queue: &gpu::Queue,
        pass: &mut gpu::RenderPass<'_>,
        placements: &[ImagePlacement],
        bucket: ImageBucket,
        origin: [f32; 2],
        pass_origin: [f32; 2],
        target: [u32; 2],
        srgb_blend: bool,
    ) {
        if target[0] == 0 || target[1] == 0 {
            return;
        }
        if !self.prepared {
            // Both bucket draws of a frame share one preparation.
            self.prepare(
                device,
                queue,
                placements,
                origin,
                pass_origin,
                target,
                srgb_blend,
            );
        }
        let range = match bucket {
            ImageBucket::UnderText => self.under.clone(),
            ImageBucket::OverText => self.over.clone(),
        };
        if range.is_empty() {
            return;
        }
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.uniform_bind, &[]);
        pass.set_vertex_buffer(0, self.vertex.slice(..));
        for qi in range {
            if let Some(cached) = self.images.get(&self.draw_ids[qi as usize]) {
                pass.set_bind_group(1, &cached.bind, &[]);
                pass.draw(0..4, qi..qi + 1);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare(
        &mut self,
        device: &gpu::Device,
        queue: &gpu::Queue,
        placements: &[ImagePlacement],
        origin: [f32; 2],
        pass_origin: [f32; 2],
        target: [u32; 2],
        srgb_blend: bool,
    ) {
        self.prepared = true;
        self.quads.clear();
        self.draw_ids.clear();
        for bucket in [ImageBucket::UnderText, ImageBucket::OverText] {
            let start = self.quads.len() as u32;
            for placement in placements {
                let is_under = placement.z_index < 0;
                if (bucket == ImageBucket::UnderText) != is_under {
                    continue;
                }
                if !self.images.contains_key(&placement.image) {
                    continue;
                }
                let x = placement.x + origin[0] - pass_origin[0];
                let y = placement.y + origin[1] - pass_origin[1];
                self.quads.push(Quad {
                    rect: [x, y, placement.width, placement.height],
                    uv: placement.source_rect,
                });
                self.draw_ids.push(placement.image);
            }
            let end = self.quads.len() as u32;
            match bucket {
                ImageBucket::UnderText => self.under = start..end,
                ImageBucket::OverText => self.over = start..end,
            }
        }
        if self.quads.is_empty() {
            return;
        }
        let bytes = bytemuck::cast_slice(&self.quads);
        let needed = bytes.len() as u64;
        if needed > self.vertex_cap {
            self.vertex_cap = needed.next_power_of_two();
            self.vertex = device.create_buffer(&gpu::BufferDescriptor {
                label: Some("images.quads"),
                size: self.vertex_cap,
                usage: gpu::BufferUsages::VERTEX | gpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        queue.write_buffer(&self.vertex, 0, bytes);
        let uniforms = ImageUniforms {
            projection: orthographic(target[0] as f32, target[1] as f32),
            flags: if srgb_blend { 0 } else { 2 },
            _pad: [0; 3],
        };
        queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&uniforms));
    }
}

fn premul_blend() -> gpu::BlendState {
    gpu::BlendState {
        color: gpu::BlendComponent {
            src_factor: gpu::BlendFactor::One,
            dst_factor: gpu::BlendFactor::OneMinusSrcAlpha,
            operation: gpu::BlendOperation::Add,
        },
        alpha: gpu::BlendComponent {
            src_factor: gpu::BlendFactor::One,
            dst_factor: gpu::BlendFactor::OneMinusSrcAlpha,
            operation: gpu::BlendOperation::Add,
        },
    }
}

fn orthographic(width: f32, height: f32) -> [f32; 16] {
    [
        2.0 / width,
        0.0,
        0.0,
        0.0,
        0.0,
        -2.0 / height,
        0.0,
        0.0,
        0.0,
        0.0,
        1.0,
        0.0,
        -1.0,
        1.0,
        0.0,
        1.0,
    ]
}
