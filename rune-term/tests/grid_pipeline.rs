//! Headless grid pass. Opaque gray stays gray in both blend modes. An
//! alpha-128 cell is premultiplied once: about 64 on an sRGB target, and the
//! linear value re-encoded by an sRGB view in the other mode.

use rune::wgpu as gpu;
use term_grid::{CellSample, CursorSample, DrawSlot, GridRenderer, GridSource};

/// The bare GPU has no compositor, so the WGSL compiler is not installed.
fn gpu() -> rune::render::Gpu {
    rune::gpu::register_wgsl_compiler();
    let gpu = rune::render::Gpu::headless();
    assert_eq!(
        gpu.adapter.get_info().backend,
        gpu::Backend::Metal,
        "the pixels need a real backend, not the noop one"
    );
    gpu
}

/// Runs `build` under a validation error scope: a pipeline that fails to
/// compile would otherwise be a silent no-op.
fn scoped<T>(gpu: &rune::render::Gpu, build: impl FnOnce() -> T) -> T {
    use std::task::{Context, Poll, Waker};
    let scope = gpu
        .device
        .push_error_scope(gpu::ErrorFilter::Validation);
    let value = build();
    let mut popped = scope.pop();
    let mut cx = Context::from_waker(Waker::noop());
    let error = match std::future::Future::poll(std::pin::Pin::new(&mut popped), &mut cx) {
        Poll::Ready(error) => error,
        Poll::Pending => unreachable!("a popped scope is ready"),
    };
    assert!(error.is_none(), "GPU validation: {error:?}");
    value
}

#[test]
fn premul_gray_survives_both_blends() {
    let gpu = gpu();
    let srgb = scoped(&gpu, || render(&gpu, true));
    let linear = scoped(&gpu, || render(&gpu, false));
    assert_near("srgb opaque", srgb.0, [128, 128, 128, 255], 3);
    assert_near("srgb alpha", srgb.1, [64, 64, 64, 128], 3);
    assert_near("linear opaque", linear.0, [128, 128, 128, 255], 3);
    let encoded = linear_alpha_byte();
    assert_near(
        "linear alpha",
        linear.1,
        [encoded, encoded, encoded, 128],
        4,
    );
}

#[test]
fn an_unsized_upload_leaves_no_cells_behind() {
    let gpu = gpu();
    let format = gpu::TextureFormat::Rgba8Unorm;
    let mut grid = scoped(&gpu, || GridRenderer::new(&gpu.device, &gpu.queue, format));
    let mut source = GrayGrid::new();
    grid.upload(
        &gpu.device,
        &gpu.queue,
        &mut source,
        &term_grid::Face::bundled(),
        (16, 16),
        true,
    );
    assert!(!grid.is_empty(), "the grid holds the first shell's cells");
    // A shell with no size yet has no cells. The old ones belong to the last
    // shell, so the pane must not keep them.
    grid.upload(
        &gpu.device,
        &gpu.queue,
        &mut source,
        &term_grid::Face::bundled(),
        (0, 0),
        true,
    );
    assert!(grid.is_empty(), "the pane kept the last shell's cells");
}

fn render(gpu: &rune::render::Gpu, srgb_blend: bool) -> ([u8; 4], [u8; 4]) {
    let format = if srgb_blend {
        gpu::TextureFormat::Rgba8Unorm
    } else {
        gpu::TextureFormat::Rgba8UnormSrgb
    };
    let mut grid = GridRenderer::new(&gpu.device, &gpu.queue, format);
    let mut source = GrayGrid::new();
    grid.upload(
        &gpu.device,
        &gpu.queue,
        &mut source,
        &term_grid::Face::bundled(),
        (16, 16),
        true,
    );
    grid.publish(
        &gpu.queue,
        DrawSlot {
            origin: [0.0, 0.0],
            size: [32.0, 16.0],
            target: [32, 16],
            pass_origin: [0.0, 0.0],
        },
        srgb_blend,
        true,
    );
    let texture = gpu.device.create_texture(&gpu::TextureDescriptor {
        label: Some("grid-readback"),
        size: gpu::Extent3d {
            width: 32,
            height: 16,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: gpu::TextureDimension::D2,
        format,
        usage: gpu::TextureUsages::RENDER_ATTACHMENT | gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&gpu::RenderPassDescriptor {
            label: Some("grid-readback"),
            color_attachments: &[Some(gpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: gpu::Operations {
                    load: gpu::LoadOp::Clear(gpu::Color::TRANSPARENT),
                    store: gpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        grid.draw(&mut pass);
    }
    let readback = gpu.device.create_buffer(&gpu::BufferDescriptor {
        label: Some("grid-readback"),
        size: 256 * 16,
        usage: gpu::BufferUsages::COPY_DST | gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        gpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: gpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: Some(16),
            },
        },
        texture.size(),
    );
    gpu.queue.submit([encoder.finish()]);
    let slice = readback.slice(..);
    slice.map_async(gpu::MapMode::Read, |result| result.expect("map readback"));
    gpu.device
        .poll(gpu::PollType::wait_indefinitely())
        .expect("poll readback");
    let bytes = slice.get_mapped_range().expect("mapped range").to_vec();
    readback.unmap();
    (pixel(&bytes, 8, 8), pixel(&bytes, 24, 8))
}

fn pixel(bytes: &[u8], x: u32, y: u32) -> [u8; 4] {
    let i = (y * 256 + x * 4) as usize;
    [bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]
}

fn assert_near(label: &str, got: [u8; 4], expect: [u8; 4], tol: u8) {
    for (g, e) in got.iter().zip(expect) {
        assert!(g.abs_diff(e) <= tol, "{label} {got:?} expected {expect:?}");
    }
}

/// sRGB 128/255 converted to linear, scaled by alpha 128/255, then encoded.
fn linear_alpha_byte() -> u8 {
    let srgb = 128.0_f32 / 255.0;
    let linear = if srgb <= 0.04045 {
        srgb / 12.92
    } else {
        ((srgb + 0.055) / 1.055).powf(2.4)
    };
    let premul = linear * srgb;
    let encoded = if premul <= 0.0031308 {
        premul * 12.92
    } else {
        1.055 * premul.powf(1.0 / 2.4) - 0.055
    };
    (encoded * 255.0).round() as u8
}

struct GrayGrid {
    cells: [CellSample; 2],
}

impl GrayGrid {
    fn new() -> Self {
        let cell = |alpha| CellSample {
            ch: ' ',
            cluster: None,
            width: 0,
            fg: [0, 0, 0, 0],
            bg: [128, 128, 128, alpha],
            underline: false,
        };
        Self {
            cells: [cell(255), cell(128)],
        }
    }
}

impl GridSource for GrayGrid {
    fn columns(&self) -> usize {
        2
    }
    fn lines(&self) -> usize {
        1
    }
    fn row_dirty(&self, _: usize) -> bool {
        true
    }
    fn cell(&self, _: usize, col: usize) -> CellSample {
        self.cells[col].clone()
    }
    fn cursor(&self) -> CursorSample {
        CursorSample {
            col: 0,
            row: 0,
            visible: false,
            color: [0.0; 4],
            bg: [0.0; 4],
        }
    }
    fn reset_dirty(&mut self) {}
}

/// A quiet delegate: the test surface's output goes nowhere.
struct Quiet;

impl term_vt::SurfaceDelegate for Quiet {
    fn wakeup(&self, _: term_vt::SurfaceId) {}
}

/// A surface showing an emoji line, either as printed or after the handover
/// round trip (serialize, then restore into a fresh surface).
fn emoji_surface(replayed: bool) -> std::sync::Arc<term_vt::Surface> {
    let engine = term_vt::Engine::new(std::sync::Arc::new(Quiet));
    let desc = term_vt::SurfaceDesc::default();
    let direct = std::sync::Arc::new(engine.create_surface(&desc).expect("surface"));
    direct.inject_output("\u{1f310}\u{1f995}\r\n".as_bytes());
    direct.inject_output(b"\x1b[?25l");
    if !replayed {
        return direct;
    }
    let blob = direct.serialize();
    let replay = std::sync::Arc::new(engine.create_surface(&desc).expect("surface"));
    replay.inject_output(blob.as_bytes());
    replay.inject_output(b"\x1b[?25l");
    replay
}

const EMOJI_CELL: f32 = 16.0;
const EMOJI_COLS: usize = 4;
const EMOJI_ROWS: usize = 1;

/// One frame of the emoji line, as RGBA rows of `EMOJI_COLS * 16` pixels.
fn emoji_frame(gpu: &rune::render::Gpu, replayed: bool) -> Vec<u8> {
    let surface = emoji_surface(replayed);
    let mut render = term_vt::RenderState::new(&surface);
    render.update();
    let mut source = rune_term_core::grid_source::SurfaceGrid {
        render: &mut render,
        palette: rune_term_core::theme::default_palette(),
    };
    let width = EMOJI_COLS as u32 * EMOJI_CELL as u32;
    let height = EMOJI_ROWS as u32 * EMOJI_CELL as u32;
    let format = gpu::TextureFormat::Rgba8UnormSrgb;
    let mut grid = scoped(gpu, || GridRenderer::new(&gpu.device, &gpu.queue, format));
    grid.upload(
        &gpu.device,
        &gpu.queue,
        &mut source,
        &term_grid::Face::bundled(),
        (EMOJI_CELL as u16, EMOJI_CELL as u16),
        true,
    );
    grid.publish(
        &gpu.queue,
        DrawSlot {
            origin: [0.0, 0.0],
            size: [width as f32, height as f32],
            target: [width, height],
            pass_origin: [0.0, 0.0],
        },
        false,
        true,
    );
    let texture = gpu.device.create_texture(&gpu::TextureDescriptor {
        label: Some("emoji-readback"),
        size: gpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: gpu::TextureDimension::D2,
        format,
        usage: gpu::TextureUsages::RENDER_ATTACHMENT | gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&gpu::RenderPassDescriptor {
            label: Some("emoji-readback"),
            color_attachments: &[Some(gpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: gpu::Operations {
                    load: gpu::LoadOp::Clear(gpu::Color::TRANSPARENT),
                    store: gpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        grid.draw(&mut pass);
    }
    let row = width * 4;
    let padded = row.div_ceil(256) * 256;
    let readback = gpu.device.create_buffer(&gpu::BufferDescriptor {
        label: Some("emoji-readback"),
        size: (padded * height) as u64,
        usage: gpu::BufferUsages::COPY_DST | gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        gpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: gpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded),
                rows_per_image: Some(height),
            },
        },
        texture.size(),
    );
    gpu.queue.submit([encoder.finish()]);
    let slice = readback.slice(..);
    slice.map_async(gpu::MapMode::Read, |result| result.expect("map readback"));
    gpu.device
        .poll(gpu::PollType::wait_indefinitely())
        .expect("poll readback");
    let bytes = slice.get_mapped_range().expect("mapped range").to_vec();
    readback.unmap();
    // Drop the row padding so the two frames compare as pixels.
    let mut tight = Vec::with_capacity((row * height) as usize);
    for y in 0..height {
        let start = (y * padded) as usize;
        tight.extend_from_slice(&bytes[start..start + row as usize]);
    }
    tight
}

/// The emoji face draws the same pixels whether the cells were printed or
/// replayed from the handover snapshot.
#[test]
fn emoji_pixels_survive_a_replay() {
    let gpu = gpu();
    let lit = |buf: &[u8]| buf.as_chunks::<4>().0.iter().filter(|px| px[3] > 0).count();
    let direct = emoji_frame(&gpu, false);
    let replayed = emoji_frame(&gpu, true);
    assert!(lit(&direct) > 20, "the emoji draws: {} pixels", lit(&direct));
    assert_eq!(
        lit(&direct),
        lit(&replayed),
        "the replay lights the same pixels"
    );
    assert_eq!(direct, replayed, "pixel for pixel");
}

/// A one-cell grid whose only glyph never rasterizes, counting the cell
/// reads: a retry that re-arms itself would keep a quiet screen repacking
/// forever.
struct MissingGrid {
    calls: std::cell::Cell<usize>,
    dirty: std::cell::Cell<bool>,
}

impl GridSource for MissingGrid {
    fn columns(&self) -> usize {
        1
    }
    fn lines(&self) -> usize {
        1
    }
    fn row_dirty(&self, _: usize) -> bool {
        self.dirty.get()
    }
    fn cell(&self, _: usize, _: usize) -> CellSample {
        self.calls.set(self.calls.get() + 1);
        CellSample {
            ch: '\u{0378}',
            cluster: None,
            width: 1,
            fg: [255, 255, 255, 255],
            bg: [0, 0, 0, 0],
            underline: false,
        }
    }
    fn cursor(&self) -> CursorSample {
        CursorSample {
            col: 0,
            row: 0,
            visible: false,
            color: [0.0; 4],
            bg: [0.0; 4],
        }
    }
    fn reset_dirty(&mut self) {
        self.dirty.set(false);
    }
}

#[test]
fn a_glyph_that_never_rasterizes_bounds_the_retry_tail() {
    let gpu = gpu();
    let format = gpu::TextureFormat::Rgba8Unorm;
    let mut grid = scoped(&gpu, || GridRenderer::new(&gpu.device, &gpu.queue, format));
    let mut source = MissingGrid {
        calls: std::cell::Cell::new(0),
        dirty: std::cell::Cell::new(true),
    };
    let face = term_grid::Face::bundled();
    grid.upload(&gpu.device, &gpu.queue, &mut source, &face, (16, 16), true);
    let after_first = source.calls.get();
    assert!(after_first > 0, "the first upload packs the cell");
    for _ in 0..10 {
        grid.upload(&gpu.device, &gpu.queue, &mut source, &face, (16, 16), false);
    }
    // Two reads per packed cell; the retry tail is a few frames, not one
    // repack per upload forever.
    assert!(
        source.calls.get() <= after_first + 8,
        "repacks did not stop: {} cell reads, {} after the first upload",
        source.calls.get(),
        after_first
    );
}
