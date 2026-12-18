//! Opaque premul colour. Blend is src `One`, dst `OneMinusSrcAlpha`, so a
//! later glyph shader can premultiply and use the same pipeline state.

use rune::wgpu as gpu;

const SHADER: &str = include_str!("solid.wgsl");

/// Solid-fill pass for a compositor slot.
pub struct SolidSlot {
    pipeline: gpu::RenderPipeline,
    color: gpu::Buffer,
    bind_group: gpu::BindGroup,
    format: gpu::TextureFormat,
}

impl SolidSlot {
    /// Create the solid-fill pass for a device and format.
    pub fn new(device: &gpu::Device, format: gpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(gpu::ShaderModuleDescriptor {
            label: Some("solid-slot"),
            source: gpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let layout = device.create_bind_group_layout(&gpu::BindGroupLayoutDescriptor {
            label: Some("solid-slot"),
            entries: &[gpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: gpu::ShaderStages::FRAGMENT,
                ty: gpu::BindingType::Buffer {
                    ty: gpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let color = device.create_buffer(&gpu::BufferDescriptor {
            label: Some("solid-slot-color"),
            size: 16,
            usage: gpu::BufferUsages::UNIFORM | gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&gpu::BindGroupDescriptor {
            label: Some("solid-slot"),
            layout: &layout,
            entries: &[gpu::BindGroupEntry {
                binding: 0,
                resource: color.as_entire_binding(),
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&gpu::PipelineLayoutDescriptor {
            label: Some("solid-slot"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&gpu::RenderPipelineDescriptor {
            label: Some("solid-slot"),
            layout: Some(&pipeline_layout),
            vertex: gpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: gpu::PrimitiveState {
                topology: gpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(gpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(gpu::ColorTargetState {
                    format,
                    blend: Some(gpu::BlendState {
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
                    }),
                    write_mask: gpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        Self {
            pipeline,
            color,
            bind_group,
            format,
        }
    }

    /// The target color format this renderer draws.
    pub fn format(&self) -> gpu::TextureFormat {
        self.format
    }

    /// `rgba` is already premultiplied in the frame's encoding.
    pub fn write_color(&self, queue: &gpu::Queue, rgba: [f32; 4]) {
        let mut bytes = [0u8; 16];
        for (i, channel) in rgba.iter().enumerate() {
            bytes[i * 4..i * 4 + 4].copy_from_slice(&channel.to_ne_bytes());
        }
        queue.write_buffer(&self.color, 0, &bytes);
    }

    /// Draw the solid fill into the pass.
    pub fn draw(&self, pass: &mut gpu::RenderPass<'_>) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind_group, &[]);
        pass.draw(0..3, 0..1);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_triangle_reads_one_uniform() {
        let src = include_str!("solid.wgsl");
        assert!(src.contains("vertex_index"));
        assert!(src.contains("var<uniform> color"));
    }
}
