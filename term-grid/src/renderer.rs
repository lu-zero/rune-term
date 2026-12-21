//! Two cell-buffer copies. The CPU pack is skipped when the snapshot is clean.
//! Each draw writes the other copy, so a frame still on the GPU is left alone.

use rune::wgpu as gpu;
use crate::cell::{CellBg, CellSample, CellText, CursorSample, GridSource, GridUniforms};
use term_atlas::Atlas;
use term_atlas::Face;

const SHADER: &str = include_str!("grid.wgsl");
const FRAMES_IN_FLIGHT: usize = 2;

/// Where the grid sits in the pass, in device pixels.
#[derive(Clone, Copy, Debug)]
pub struct DrawSlot {
    /// Pane top-left in window device pixels.
    pub origin: [f32; 2],
    /// Pane size in device pixels.
    pub size: [f32; 2],
    /// Pass target size. The projection covers this.
    pub target: [u32; 2],
    /// Pass origin in window device pixels. Zero for the window target.
    pub pass_origin: [f32; 2],
}

/// Cell grid renderer for one GPU device.
pub struct GridRenderer {
    bg_pipeline: gpu::RenderPipeline,
    text_pipeline: gpu::RenderPipeline,
    bg_layout: gpu::BindGroupLayout,
    text_layout: gpu::BindGroupLayout,
    atlas_bind: gpu::BindGroup,
    gray: gpu::Texture,
    color: gpu::Texture,
    slots: [Slot; FRAMES_IN_FLIGHT],
    frame: usize,
    atlas: Atlas,
    /// Frames still to retry an upload whose glyphs failed to rasterize: a
    /// transient miss would otherwise stay blank until a full redraw.
    retry: u8,
    bg: Vec<CellBg>,
    text: Vec<CellText>,
    cols: u32,
    rows: u32,
    cell_px: (u16, u16),
    cursor: CursorSample,
    text_count: u32,
    ready: bool,
}

struct Slot {
    uniform: gpu::Buffer,
    bg: gpu::Buffer,
    text: gpu::Buffer,
    bg_bind: gpu::BindGroup,
    text_bind: gpu::BindGroup,
}

impl GridRenderer {
    /// Create the cell renderer with its textures and pipelines.
    pub fn new(device: &gpu::Device, queue: &gpu::Queue, format: gpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(gpu::ShaderModuleDescriptor {
            label: Some("grid"),
            source: gpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let bg_layout = device.create_bind_group_layout(&gpu::BindGroupLayoutDescriptor {
            label: Some("grid.bg"),
            entries: &[uniform_entry(0), storage_entry(1)],
        });
        let text_layout = device.create_bind_group_layout(&gpu::BindGroupLayoutDescriptor {
            label: Some("grid.text"),
            entries: &[uniform_entry(0)],
        });
        let atlas_layout = device.create_bind_group_layout(&gpu::BindGroupLayoutDescriptor {
            label: Some("grid.atlas"),
            entries: &[texture_entry(0), texture_entry(1)],
        });
        let atlas = Atlas::new();
        let gray = gray_texture(device);
        upload_gray(queue, &gray, &atlas);
        let gray_view = gray.create_view(&gpu::TextureViewDescriptor::default());
        let color = color_texture(device);
        clear_color(queue, &color);
        let color_view = color.create_view(&gpu::TextureViewDescriptor::default());
        let atlas_bind = device.create_bind_group(&gpu::BindGroupDescriptor {
            label: Some("grid.atlas"),
            layout: &atlas_layout,
            entries: &[
                gpu::BindGroupEntry {
                    binding: 0,
                    resource: gpu::BindingResource::TextureView(&gray_view),
                },
                gpu::BindGroupEntry {
                    binding: 1,
                    resource: gpu::BindingResource::TextureView(&color_view),
                },
            ],
        });
        let bg_pipeline = bg_pipeline(device, format, &bg_layout, &shader);
        let text_pipeline = text_pipeline(device, format, &[&text_layout, &atlas_layout], &shader);
        let slots = [0, 1].map(|_| Slot::new(device, &bg_layout, &text_layout, 16, 32));
        Self {
            bg_pipeline,
            text_pipeline,
            bg_layout,
            text_layout,
            atlas_bind,
            gray,
            color,
            slots,
            frame: 0,
            atlas,
            retry: 0,
            bg: Vec::new(),
            text: Vec::new(),
            cols: 0,
            rows: 0,
            cell_px: (0, 0),
            cursor: CursorSample {
                col: 0,
                row: 0,
                visible: false,
                color: [0.0; 4],
                bg: [0.0; 4],
            },
            text_count: 0,
            ready: false,
        }
    }

    /// Whether fallback glyphs are autohinted. The profile face always is.
    pub fn set_hint_fallback(&mut self, enabled: bool) {
        self.atlas.set_hint_fallback(enabled);
    }

    /// Pack dirty rows into the CPU cache. `force` rebuilds after a resize.
    pub fn upload(
        &mut self,
        device: &gpu::Device,
        queue: &gpu::Queue,
        source: &mut impl GridSource,
        face: &Face,
        cell_px: (u16, u16),
        force: bool,
    ) {
        let Ok(cols) = u32::try_from(source.columns()) else {
            return;
        };
        let Ok(rows) = u32::try_from(source.lines()) else {
            return;
        };
        self.cursor = source.cursor();
        if cols == 0 || rows == 0 || cell_px.0 == 0 || cell_px.1 == 0 {
            // No cells to draw. The old ones belong to the last shell, so the
            // pane must not keep them.
            self.clear();
            source.reset_dirty();
            return;
        }
        let Some(n) = cols.checked_mul(rows) else {
            source.reset_dirty();
            return;
        };
        let size_changed = !self.ready
            || self.cols != cols
            || self.rows != rows
            || self.cell_px != cell_px
            || self.atlas.face() != face;
        let reclaim = self.atlas.needs_reset();
        if reclaim {
            self.atlas.reclaim();
        }
        let retrying = self.retry > 0;
        self.retry = self.retry.saturating_sub(1);
        let dirty =
            reclaim || retrying || (0..rows as usize).any(|line| source.row_dirty(line));
        if !force && !size_changed && !dirty {
            source.reset_dirty();
            return;
        }
        let cell = (u32::from(cell_px.0), u32::from(cell_px.1));
        if self.atlas.cell() != cell || self.atlas.face() != face {
            self.atlas = Atlas::with_face(face.clone(), cell.0, cell.1);
            upload_gray(queue, &self.gray, &self.atlas);
            clear_color(queue, &self.color);
        }
        self.cols = cols;
        self.rows = rows;
        self.cell_px = cell_px;
        self.bg.clear();
        self.text.clear();
        let mut missing = Vec::new();
        for line in 0..rows as usize {
            for col in 0..cols as usize {
                let sample = source.cell(line, col);
                if sample.cluster.is_none() {
                    missing.push((sample.ch, sample.width));
                }
            }
        }
        self.atlas.warm_glyphs(missing);
        self.bg.resize(n as usize, CellBg::TRANSPARENT);
        let mut failed = false;
        for line in 0..rows as usize {
            for col in 0..cols as usize {
                let sample = source.cell(line, col);
                self.bg[line * cols as usize + col] = CellBg { rgba: sample.bg };
                failed |= !push_glyph(&mut self.text, &mut self.atlas, &sample, col, line);
            }
        }
        if failed && !retrying {
            // A miss is not cached, so a later try can succeed: keep the pane
            // uploading for a few frames. Arming only when not already
            // retrying bounds the tail on a quiet screen.
            self.retry = 3;
        }
        if self.atlas.take_dirty() {
            upload_gray(queue, &self.gray, &self.atlas);
        }
        if self.atlas.take_color_dirty() {
            upload_color(queue, &self.color, &self.atlas);
        }
        self.text_count = u32::try_from(self.text.len()).unwrap_or(u32::MAX);
        let bg_bytes = (self.bg.len() * std::mem::size_of::<CellBg>()).max(16) as u64;
        let text_bytes = (self.text.len().max(1) * std::mem::size_of::<CellText>()).max(32) as u64;
        for slot in &mut self.slots {
            if slot.bg.size() < bg_bytes || slot.text.size() < text_bytes {
                let bg_size = slot.bg.size().max(bg_bytes);
                let text_size = slot.text.size().max(text_bytes);
                *slot = Slot::new(
                    device,
                    &self.bg_layout,
                    &self.text_layout,
                    bg_size,
                    text_size,
                );
            }
        }
        self.ready = true;
        source.reset_dirty();
    }

    /// Drop the packed cells. The pane shows its background until the next
    /// upload. A shell with no size yet leaves the last shell's cells behind
    /// otherwise.
    pub fn clear(&mut self) {
        self.bg.clear();
        self.text.clear();
        self.text_count = 0;
        self.ready = false;
    }

    /// Whether any cell is packed.
    pub fn is_empty(&self) -> bool {
        self.bg.is_empty()
    }

    /// Write this frame's copy before the render pass draws it.
    pub fn publish(
        &mut self,
        queue: &gpu::Queue,
        slot: DrawSlot,
        srgb_blend: bool,
        cursor_on: bool,
    ) {
        if !self.ready || self.bg.is_empty() || slot.target[0] == 0 || slot.target[1] == 0 {
            return;
        }
        let uniforms = self.uniforms(slot, srgb_blend, cursor_on);
        self.frame = (self.frame + 1) % FRAMES_IN_FLIGHT;
        let gpu = &self.slots[self.frame];
        queue.write_buffer(&gpu.bg, 0, bytemuck::cast_slice(&self.bg));
        if !self.text.is_empty() {
            queue.write_buffer(&gpu.text, 0, bytemuck::cast_slice(&self.text));
        }
        queue.write_buffer(&gpu.uniform, 0, bytemuck::bytes_of(&uniforms));
    }

    /// Draw the background and text passes.
    pub fn draw(&self, pass: &mut gpu::RenderPass<'_>) {
        self.draw_bg(pass);
        self.draw_text(pass);
    }

    /// Draw only the background pass.
    pub fn draw_bg(&self, pass: &mut gpu::RenderPass<'_>) {
        if !self.ready || self.bg.is_empty() {
            return;
        }
        let gpu = &self.slots[self.frame];
        pass.set_pipeline(&self.bg_pipeline);
        pass.set_bind_group(0, &gpu.bg_bind, &[]);
        pass.draw(0..3, 0..1);
    }

    /// Draw only the text pass.
    pub fn draw_text(&self, pass: &mut gpu::RenderPass<'_>) {
        if !self.ready || self.bg.is_empty() || self.text_count == 0 {
            return;
        }
        let gpu = &self.slots[self.frame];
        pass.set_pipeline(&self.text_pipeline);
        pass.set_bind_group(0, &gpu.text_bind, &[]);
        pass.set_bind_group(1, &self.atlas_bind, &[]);
        pass.set_vertex_buffer(0, gpu.text.slice(..));
        pass.draw(0..4, 0..self.text_count);
    }

    fn uniforms(&self, slot: DrawSlot, srgb_blend: bool, cursor_on: bool) -> GridUniforms {
        let width = slot.target[0].max(1) as f32;
        let height = slot.target[1].max(1) as f32;
        let left = slot.origin[0] - slot.pass_origin[0];
        let top = slot.origin[1] - slot.pass_origin[1];
        let grid_w = self.cols as f32 * f32::from(self.cell_px.0);
        let grid_h = self.rows as f32 * f32::from(self.cell_px.1);
        let right = (slot.size[0] - grid_w).max(0.0);
        let bottom = (slot.size[1] - grid_h).max(0.0);
        let show = cursor_on && self.cursor.visible;
        let mut cursor_fg = self.cursor.color;
        let mut cursor_bg = self.cursor.bg;
        if !show {
            cursor_fg[3] = 0.0;
            cursor_bg[3] = 0.0;
        }
        GridUniforms {
            projection: orthographic(width, height),
            grid_padding: [top, right, bottom, left],
            cursor_color: cursor_fg,
            cursor_bg_color: cursor_bg,
            cell_size: [f32::from(self.cell_px.0), f32::from(self.cell_px.1)],
            grid_size: [self.cols, self.rows],
            cursor_pos: if show {
                [self.cursor.col, self.cursor.row]
            } else {
                [u32::MAX, u32::MAX]
            },
            _pad_cursor: [0, 0],
            min_contrast: 0.0,
            flags: if srgb_blend {
                0
            } else {
                GridUniforms::FLAG_LINEAR_BLENDING
            },
            padding_extend: 0,
            input_colorspace: 0,
        }
    }
}

impl Slot {
    fn new(
        device: &gpu::Device,
        bg_layout: &gpu::BindGroupLayout,
        text_layout: &gpu::BindGroupLayout,
        bg_size: u64,
        text_size: u64,
    ) -> Self {
        let uniform = device.create_buffer(&gpu::BufferDescriptor {
            label: Some("grid.uniform"),
            size: std::mem::size_of::<GridUniforms>() as u64,
            usage: gpu::BufferUsages::UNIFORM | gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bg = device.create_buffer(&gpu::BufferDescriptor {
            label: Some("grid.bg"),
            size: bg_size,
            usage: gpu::BufferUsages::STORAGE | gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let text = device.create_buffer(&gpu::BufferDescriptor {
            label: Some("grid.text"),
            size: text_size,
            usage: gpu::BufferUsages::VERTEX | gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bg_bind = device.create_bind_group(&gpu::BindGroupDescriptor {
            label: Some("grid.bg"),
            layout: bg_layout,
            entries: &[
                gpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform.as_entire_binding(),
                },
                gpu::BindGroupEntry {
                    binding: 1,
                    resource: bg.as_entire_binding(),
                },
            ],
        });
        let text_bind = device.create_bind_group(&gpu::BindGroupDescriptor {
            label: Some("grid.text"),
            layout: text_layout,
            entries: &[gpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            }],
        });
        Self {
            uniform,
            bg,
            text,
            bg_bind,
            text_bind,
        }
    }
}

/// Returns false when a cell with text could not be rasterized, so the upload
/// can be tried again.
fn push_glyph(
    text: &mut Vec<CellText>,
    atlas: &mut Atlas,
    sample: &CellSample,
    col: usize,
    line: usize,
) -> bool {
    if sample.width == 0 {
        return true;
    }
    let (Ok(x), Ok(y)) = (u32::try_from(col), u32::try_from(line)) else {
        return true;
    };
    // A wide glyph's bitmap already fills both cells. The spacer cell has width 0.
    let cells = if sample.width >= 2 { 2 } else { 1 };
    let underline = sample.underline.then(|| atlas.underline(cells)).flatten();
    // Control cells (rio-vt stores tab stops as '\t') and spaces have no ink.
    let glyph = if sample.ch.is_control() || sample.ch == ' ' {
        None
    } else {
        match &sample.cluster {
            Some(cluster) => atlas.ensure_str(cluster, cells),
            None => atlas.ensure(sample.ch, cells),
        }
    };
    let drawn = glyph.is_some() || sample.ch.is_control() || sample.ch == ' ';
    for rect in [glyph, underline].into_iter().flatten() {
        text.push(CellText {
            glyph_pos: [rect.x, rect.y],
            glyph_size: [rect.w, rect.h],
            bearings: [0, 0],
            grid_pos: [x, y],
            color: sample.fg,
            atlas: rect.atlas,
            bools: 0,
            page: 0,
        });
    }
    drawn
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

fn uniform_entry(binding: u32) -> gpu::BindGroupLayoutEntry {
    gpu::BindGroupLayoutEntry {
        binding,
        visibility: gpu::ShaderStages::VERTEX_FRAGMENT,
        ty: gpu::BindingType::Buffer {
            ty: gpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn storage_entry(binding: u32) -> gpu::BindGroupLayoutEntry {
    gpu::BindGroupLayoutEntry {
        binding,
        visibility: gpu::ShaderStages::FRAGMENT,
        ty: gpu::BindingType::Buffer {
            ty: gpu::BufferBindingType::Storage { read_only: true },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn texture_entry(binding: u32) -> gpu::BindGroupLayoutEntry {
    gpu::BindGroupLayoutEntry {
        binding,
        visibility: gpu::ShaderStages::FRAGMENT,
        ty: gpu::BindingType::Texture {
            sample_type: gpu::TextureSampleType::Float { filterable: false },
            view_dimension: gpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn gray_texture(device: &gpu::Device) -> gpu::Texture {
    let size = term_atlas::ATLAS_SIZE;
    device.create_texture(&gpu::TextureDescriptor {
        label: Some("grid.atlas.gray"),
        size: gpu::Extent3d {
            width: size,
            height: size,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: gpu::TextureDimension::D2,
        format: gpu::TextureFormat::R8Unorm,
        usage: gpu::TextureUsages::TEXTURE_BINDING | gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

fn upload_gray(queue: &gpu::Queue, texture: &gpu::Texture, atlas: &Atlas) {
    let size = term_atlas::ATLAS_SIZE;
    queue.write_texture(
        texture.as_image_copy(),
        atlas.pixels(),
        gpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(size),
            rows_per_image: Some(size),
        },
        texture.size(),
    );
}

fn color_texture(device: &gpu::Device) -> gpu::Texture {
    let size = term_atlas::COLOR_ATLAS_SIZE;
    device.create_texture(&gpu::TextureDescriptor {
        label: Some("grid.atlas.color"),
        size: gpu::Extent3d {
            width: size,
            height: size,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: gpu::TextureDimension::D2,
        format: gpu::TextureFormat::Rgba8Unorm,
        usage: gpu::TextureUsages::TEXTURE_BINDING | gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

fn clear_color(queue: &gpu::Queue, texture: &gpu::Texture) {
    let size = term_atlas::COLOR_ATLAS_SIZE;
    let bytes = vec![0u8; (size as usize) * (size as usize) * 4];
    queue.write_texture(
        texture.as_image_copy(),
        &bytes,
        gpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(size * 4),
            rows_per_image: Some(size),
        },
        texture.size(),
    );
}

fn upload_color(queue: &gpu::Queue, texture: &gpu::Texture, atlas: &Atlas) {
    let Some(pixels) = atlas.color_pixels() else {
        return;
    };
    let size = term_atlas::COLOR_ATLAS_SIZE;
    queue.write_texture(
        texture.as_image_copy(),
        pixels,
        gpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(size * 4),
            rows_per_image: Some(size),
        },
        texture.size(),
    );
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

fn bg_pipeline(
    device: &gpu::Device,
    format: gpu::TextureFormat,
    layout: &gpu::BindGroupLayout,
    shader: &gpu::ShaderModule,
) -> gpu::RenderPipeline {
    let pipeline_layout = device.create_pipeline_layout(&gpu::PipelineLayoutDescriptor {
        label: Some("grid.bg"),
        bind_group_layouts: &[Some(layout)],
        immediate_size: 0,
    });
    device.create_render_pipeline(&gpu::RenderPipelineDescriptor {
        label: Some("grid.bg"),
        layout: Some(&pipeline_layout),
        vertex: gpu::VertexState {
            module: shader,
            entry_point: Some("grid_bg_vertex"),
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
            module: shader,
            entry_point: Some("grid_bg_fragment"),
            compilation_options: Default::default(),
            targets: &[Some(color_target(format))],
        }),
        multiview_mask: None,
        cache: None,
    })
}

fn text_pipeline(
    device: &gpu::Device,
    format: gpu::TextureFormat,
    layouts: &[&gpu::BindGroupLayout],
    shader: &gpu::ShaderModule,
) -> gpu::RenderPipeline {
    let layouts: Vec<Option<&gpu::BindGroupLayout>> = layouts.iter().copied().map(Some).collect();
    let pipeline_layout = device.create_pipeline_layout(&gpu::PipelineLayoutDescriptor {
        label: Some("grid.text"),
        bind_group_layouts: &layouts,
        immediate_size: 0,
    });
    let attrs = [
        gpu::VertexAttribute {
            format: gpu::VertexFormat::Uint32x2,
            offset: 0,
            shader_location: 0,
        },
        gpu::VertexAttribute {
            format: gpu::VertexFormat::Uint32x2,
            offset: 8,
            shader_location: 1,
        },
        gpu::VertexAttribute {
            format: gpu::VertexFormat::Sint32x2,
            offset: 16,
            shader_location: 2,
        },
        gpu::VertexAttribute {
            format: gpu::VertexFormat::Uint32x2,
            offset: 24,
            shader_location: 3,
        },
        gpu::VertexAttribute {
            format: gpu::VertexFormat::Unorm8x4,
            offset: 32,
            shader_location: 4,
        },
        gpu::VertexAttribute {
            format: gpu::VertexFormat::Uint32,
            offset: 36,
            shader_location: 5,
        },
        gpu::VertexAttribute {
            format: gpu::VertexFormat::Uint32,
            offset: 40,
            shader_location: 6,
        },
    ];
    let buffer = gpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<CellText>() as u64,
        step_mode: gpu::VertexStepMode::Instance,
        attributes: &attrs,
    };
    device.create_render_pipeline(&gpu::RenderPipelineDescriptor {
        label: Some("grid.text"),
        layout: Some(&pipeline_layout),
        vertex: gpu::VertexState {
            module: shader,
            entry_point: Some("grid_text_vertex"),
            compilation_options: Default::default(),
            buffers: &[Some(buffer)],
        },
        primitive: gpu::PrimitiveState {
            topology: gpu::PrimitiveTopology::TriangleStrip,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(gpu::FragmentState {
            module: shader,
            entry_point: Some("grid_text_fragment"),
            compilation_options: Default::default(),
            targets: &[Some(color_target(format))],
        }),
        multiview_mask: None,
        cache: None,
    })
}

fn color_target(format: gpu::TextureFormat) -> gpu::ColorTargetState {
    gpu::ColorTargetState {
        format,
        blend: Some(premul_blend()),
        write_mask: gpu::ColorWrites::ALL,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cell::CellSample;
    use term_atlas::Atlas;

    #[test]
    fn control_and_space_cells_emit_no_glyph() {
        let mut atlas = Atlas::with_cell(18, 34);
        let mut text = Vec::new();
        let sample = |ch, underline| CellSample {
            ch,
            cluster: None,
            width: 1,
            fg: [255, 255, 255, 255],
            bg: [0, 0, 0, 0],
            underline,
        };
        for ch in ['\t', ' ', '\x1b', '\u{85}'] {
            push_glyph(&mut text, &mut atlas, &sample(ch, false), 0, 0);
        }
        assert!(text.is_empty(), "a control cell must not allocate a glyph");
        push_glyph(&mut text, &mut atlas, &sample(' ', true), 0, 0);
        assert_eq!(text.len(), 1, "an underlined space still draws its rule");
    }

    #[test]
    fn the_grid_shader_premultiplies_from_straight_color() {
        let src = include_str!("grid.wgsl");
        assert!(src.contains("FLAG_LINEAR_BLENDING"));
        assert!(src.contains("grid_bg_vertex"));
        assert!(src.contains("rgb * a"));
        assert!(!src.contains("display_p3"));
    }
}
