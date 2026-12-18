//! `cargo test -p rune-term --no-default-features`
//! Injects display bytes, raises the damage flag, and expects one
//! `update_rearm` plus a PNG of the tab strip and the solid slot.
//! Does not inject DEC 2026, and does not spawn a shell.

#![cfg(not(feature = "pty"))]

use rune::wgpu as gpu;
use std::path::PathBuf;
use std::sync::Mutex;

use rune::color::srgb_encode;
use rune::Color;

static LOCK: Mutex<()> = Mutex::new(());

#[test]
fn chrome_and_a_solid_slot() {
    let _guard = LOCK.lock().expect("headless lock");
    let path =
        std::env::temp_dir().join(format!("rune-term-foundation-{}.png", std::process::id()));
    let _ = std::fs::remove_file(&path);
    rune_term::queue_inject(b"hi\r\n");
    rune_term::app()
        .args([
            "--snap".to_string(),
            path.display().to_string(),
            "--scale".to_string(),
            "1".to_string(),
            "--frames".to_string(),
            "1".to_string(),
            "--size".to_string(),
            "800x500".to_string(),
        ])
        .run();

    let report = rune_term::harness().expect("harness published by init");
    assert_eq!(report.rearms, 1, "one update_rearm for the injected frame");
    assert!(
        !report.frame_flag,
        "update_rearm clears the flag inside the terminal lock"
    );
    assert_eq!(
        report.output_len, 0,
        "inject_output is display bytes, not child output"
    );

    let (width, height, pixels) = read_png(&path);
    assert_eq!((width, height), (800, 500));
    let mut tab = 0;
    let mut slot_bytes = [0u8; 3];
    let mut slot = 0;
    for palette in [
        &rune_term::theme::resolve("Flexoki Black"),
        &rune_term::theme::resolve("Flexoki Dark"),
    ] {
        let t = count_near(&pixels, bytes(rune_term::tab(palette)), 2);
        let s_bytes = bytes(rune_term::slot(palette));
        let s = count_near(&pixels, s_bytes, 2);
        if s > slot {
            tab = t;
            slot_bytes = s_bytes;
            slot = s;
        }
    }
    let center = at(&pixels, width, width / 2, height / 2);
    let top = at(&pixels, width, width - 8, 8);
    // First row only, under the 28px tab. "hi" is the first two cells.
    // The cursor sits on the next row.
    let (pitch_x, pitch_y) = rune_term::cell_points();
    let cell_w = pitch_x.round() as u32;
    let cell_h = pitch_y.round() as u32;
    let ink = count_lighter(&pixels, width, slot_bytes, 0, cell_w * 2, 28, 28 + cell_h);
    assert!(
        tab > 1_000 && slot > 10_000,
        "tab {tab} slot {slot} top {top:?} center {center:?} ({})",
        path.display()
    );
    assert!(
        ink > 4,
        "glyph ink {ink} in the first cells, top {top:?} center {center:?} ({})",
        path.display()
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn an_unsized_shell_leaves_the_pane_empty() {
    let gpu = rune::render::Gpu::headless();
    let format = gpu::TextureFormat::Rgba8Unorm;
    let mut grid = term_grid::GridRenderer::new(&gpu.device, &gpu.queue, format);
    let mut images = rune_term_core::images::Images::new(&gpu.device, format);
    let palette = rune_term_core::theme::default_palette();

    let engine = term_vt::Engine::new(std::sync::Arc::new(NullDelegate));
    let surface = engine
        .create_surface(&term_vt::SurfaceDesc::default())
        .expect("surface");
    let render = term_vt::RenderState::new(&surface);
    let mut host = rune_term_core::surfaces::HostSurface {
        surface: std::sync::Arc::new(surface),
        render,
        mark: 1,
        title: String::new(),
        bell: false,
        progress: None,
        blink: true,
        frame_flag: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        resized: std::sync::atomic::AtomicBool::new(false),
        cols: 80,
        rows: 24,
        cell_px: (10, 20),
        wheel_remainder: 0.0,
        pointer: rune_term_core::surfaces::Pointer::Idle,
        scrollbar: rune_term_core::scrollback::ScrollbarState::default(),
        hover_link: None,
        hover_probe: None,
    };

    host.render.update();
    rune_term_core::render::sync_active_host(
        &mut host,
        &mut grid,
        Some(&mut images),
        &gpu.device,
        &gpu.queue,
        palette.clone(),
        &term_grid::Face::bundled(),
        "",
        None,
        None,
        true,
    );
    assert!(!grid.is_empty(), "the shell's cells are in the pane");

    // A shell with no size yet has no cells. The pane must not keep the last
    // shell's cells.
    host.cell_px = (0, 0);
    rune_term_core::render::sync_active_host(
        &mut host,
        &mut grid,
        Some(&mut images),
        &gpu.device,
        &gpu.queue,
        palette,
        &term_grid::Face::bundled(),
        "",
        None,
        None,
        true,
    );
    assert!(grid.is_empty(), "the pane kept the last shell's cells");
}

#[test]
fn every_pane_on_screen_fills_its_own_grid() {
    let gpu = rune::render::Gpu::headless();
    let format = gpu::TextureFormat::Rgba8Unorm;
    let mut images = rune_term_core::images::Images::new(&gpu.device, format);
    let engine = term_vt::Engine::new(std::sync::Arc::new(NullDelegate));
    let mut terminal = rune_term_core::terminal::Terminal::new(String::new());
    let mut ids = Vec::new();
    for mark in 1..=2 {
        let surface = engine
            .create_surface(&term_vt::SurfaceDesc::default())
            .expect("surface");
        surface.inject_output(b"pane");
        let render = term_vt::RenderState::new(&surface);
        ids.push(surface.id());
        terminal.insert(rune_term_core::surfaces::HostSurface {
            surface: std::sync::Arc::new(surface),
            render,
            mark,
            title: String::new(),
            bell: false,
            progress: None,
            blink: true,
            frame_flag: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
            resized: std::sync::atomic::AtomicBool::new(false),
            cols: 80,
            rows: 24,
            cell_px: (10, 20),
            wheel_remainder: 0.0,
            pointer: rune_term_core::surfaces::Pointer::Idle,
            scrollbar: rune_term_core::scrollback::ScrollbarState::default(),
            hover_link: None,
            hover_probe: None,
        });
    }
    terminal.show(0, ids[0]);
    let mut shown = term_grid::GridRenderer::new(&gpu.device, &gpu.queue, format);
    let mut beside = term_grid::GridRenderer::new(&gpu.device, &gpu.queue, format);
    let mut panes = [
        rune_term_core::terminal::PaneGrid {
            surface: ids[0],
            grid: &mut shown,
            stale: true,
        },
        rune_term_core::terminal::PaneGrid {
            surface: ids[1],
            grid: &mut beside,
            stale: true,
        },
    ];
    terminal.sync_render(
        0,
        &mut panes,
        &mut images,
        &gpu.device,
        &gpu.queue,
        rune_term_core::theme::default_palette(),
        &term_grid::Face::bundled(),
        "",
        false,
    );
    assert!(!shown.is_empty(), "the shown pane has its cells");
    assert!(!beside.is_empty(), "the pane beside it has its own");
}

struct NullDelegate;

impl term_vt::SurfaceDelegate for NullDelegate {
    fn wakeup(&self, _surface: term_vt::SurfaceId) {}
    fn action(&self, _surface: term_vt::SurfaceId, _action: term_vt::Action) {}
    fn clipboard_write(
        &self,
        _surface: term_vt::SurfaceId,
        _kind: term_vt::ClipboardType,
        _text: String,
    ) {
    }
    fn close_surface(&self, _surface: term_vt::SurfaceId) {}
}

fn bytes(color: Color) -> [u8; 3] {
    [
        (srgb_encode(color.r) * 255.0).round() as u8,
        (srgb_encode(color.g) * 255.0).round() as u8,
        (srgb_encode(color.b) * 255.0).round() as u8,
    ]
}

fn count_near(pixels: &[u8], expected: [u8; 3], tol: u8) -> usize {
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| {
            px[0].abs_diff(expected[0]) <= tol
                && px[1].abs_diff(expected[1]) <= tol
                && px[2].abs_diff(expected[2]) <= tol
                && px[3] >= 250
        })
        .count()
}

fn count_lighter(
    pixels: &[u8],
    width: u32,
    floor: [u8; 3],
    x0: u32,
    x1: u32,
    y0: u32,
    y1: u32,
) -> usize {
    let base = [floor[0].min(8), floor[1].min(8), floor[2].min(8)];
    let mut n = 0;
    for y in y0..y1 {
        for x in x0..x1 {
            let px = at(pixels, width, x, y);
            if px[3] >= 250
                && px[0] > base[0].saturating_add(24)
                && px[1] > base[1].saturating_add(24)
                && px[2] > base[2].saturating_add(24)
            {
                n += 1;
            }
        }
    }
    n
}

#[cfg(feature = "graphics")]
fn is_red(px: [u8; 4]) -> bool {
    px[0] >= 220 && px[1] <= 40 && px[2] <= 40 && px[3] >= 250
}

#[cfg(feature = "graphics")]
fn is_green(px: [u8; 4]) -> bool {
    px[1] >= 220 && px[0] <= 40 && px[2] <= 40 && px[3] >= 250
}

#[cfg(feature = "graphics")]
fn count(pixels: &[u8], keep: impl Fn([u8; 4]) -> bool) -> usize {
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| keep(**px))
        .count()
}

/// Inclusive bounds of the pixels `keep` accepts.
#[cfg(feature = "graphics")]
fn bbox(
    pixels: &[u8],
    width: u32,
    height: u32,
    keep: impl Fn([u8; 4]) -> bool,
) -> Option<(u32, u32, u32, u32)> {
    let mut found: Option<(u32, u32, u32, u32)> = None;
    for y in 0..height {
        for x in 0..width {
            if keep(at(pixels, width, x, y)) {
                found = Some(match found {
                    None => (x, y, x, y),
                    Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x), y1.max(y)),
                });
            }
        }
    }
    found
}

/// Top-left of the cell grid: below the tab strip, inset by the 2 point
/// content margin at scale 1.
#[cfg(feature = "graphics")]
fn image_origin(pixels: &[u8], width: u32, height: u32) -> (u32, u32) {
    let strip = at(pixels, width, 0, 0);
    let top = (0..height)
        .find(|&y| at(pixels, width, 0, y) != strip)
        .expect("a pane below the tab strip");
    (2, top + 2)
}

fn at(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * width + x) * 4) as usize;
    [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
}

fn read_png(path: &PathBuf) -> (u32, u32, Vec<u8>) {
    let file = std::fs::File::open(path).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
    let decoder = png::Decoder::new(std::io::BufReader::new(file));
    let mut reader = decoder
        .read_info()
        .unwrap_or_else(|err| panic!("{}: {err}", path.display()));
    let mut buf = vec![
        0;
        reader
            .output_buffer_size()
            .expect("png frame fits in memory")
    ];
    let info = reader
        .next_frame(&mut buf)
        .unwrap_or_else(|err| panic!("{}: {err}", path.display()));
    buf.truncate(info.buffer_size());
    (info.width, info.height, buf)
}

#[cfg(feature = "graphics")]
#[test]
fn kitty_image_pixels_appear() {
    let _guard = LOCK.lock().expect("headless lock");
    let path = std::env::temp_dir().join(format!("rune-term-kitty-{}.png", std::process::id()));
    let _ = std::fs::remove_file(&path);
    // 2x2 solid red RGBA image, displayed over 4 columns and 2 rows.
    let seq = b"\x1b_Ga=T,f=32,s=2,v=2,c=4,r=2,i=1,q=2;/wAA//8AAP//AAD//wAA/w==\x1b\\";
    rune_term::queue_inject(seq);
    rune_term::app()
        .args([
            "--snap".to_string(),
            path.display().to_string(),
            "--scale".to_string(),
            "1".to_string(),
            "--frames".to_string(),
            "1".to_string(),
            "--size".to_string(),
            "800x500".to_string(),
        ])
        .run();

    let (width, height, pixels) = read_png(&path);
    assert_eq!((width, height), (800, 500));
    let red = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] >= 220 && px[1] <= 40 && px[2] <= 40 && px[3] >= 250)
        .count();
    assert!(
        red > 20,
        "expected kitty image pixels, got {red} red pixels ({})",
        path.display()
    );
    let _ = std::fs::remove_file(&path);
}

#[cfg(feature = "graphics")]
#[test]
fn sixel_image_pixels_appear() {
    let _guard = LOCK.lock().expect("headless lock");
    let path = std::env::temp_dir().join(format!("rune-term-sixel-{}.png", std::process::id()));
    let _ = std::fs::remove_file(&path);
    // Red on a transparent background: 16 sixel columns over two six-row bands.
    let mut seq = b"\x1bP1;1q#1;2;100;0;0#1".to_vec();
    seq.extend(std::iter::repeat_n(b'~', 16));
    seq.push(b'-');
    seq.extend(std::iter::repeat_n(b'~', 16));
    seq.extend_from_slice(b"\x1b\\");
    // Park the cursor off the image so its block does not cover it.
    seq.extend_from_slice(b"\x1b[10;10H");
    rune_term::queue_inject(&seq);
    rune_term::app()
        .args([
            "--snap".to_string(),
            path.display().to_string(),
            "--scale".to_string(),
            "1".to_string(),
            "--frames".to_string(),
            "1".to_string(),
            "--size".to_string(),
            "800x500".to_string(),
        ])
        .run();

    let (width, height, pixels) = read_png(&path);
    assert_eq!((width, height), (800, 500));
    let origin = image_origin(&pixels, width, height);
    assert!(
        is_red(at(&pixels, width, origin.0, origin.1)),
        "no sixel red at {origin:?} ({})",
        path.display()
    );
    let (x0, y0, x1, y1) = bbox(&pixels, width, height, is_red).expect("sixel pixels");
    assert_eq!(
        (x0, y0),
        origin,
        "sixel at the first cell ({})",
        path.display()
    );
    assert_eq!(
        count(&pixels, is_red),
        ((x1 - x0 + 1) * (y1 - y0 + 1)) as usize,
        "the sixel quad is not filled ({})",
        path.display()
    );
    let _ = std::fs::remove_file(&path);
}

#[cfg(feature = "graphics")]
#[test]
fn iterm2_image_pixels_appear() {
    use base64::Engine as _;

    let _guard = LOCK.lock().expect("headless lock");
    let path = std::env::temp_dir().join(format!("rune-term-iterm2-{}.png", std::process::id()));
    let _ = std::fs::remove_file(&path);
    // 16x12 solid red RGBA PNG, in iTerm2's inline file envelope.
    let png = {
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, 16, 12);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().expect("png header");
            let pixels: Vec<u8> = (0..16 * 12).flat_map(|_| [255, 0, 0, 255]).collect();
            writer.write_image_data(&pixels).expect("png data");
        }
        out
    };
    let encoded = base64::engine::general_purpose::STANDARD.encode(png);
    rune_term::queue_inject(format!("\x1b]1337;File=inline=1:{encoded}\x07\x1b[10;10H").as_bytes());
    rune_term::app()
        .args([
            "--snap".to_string(),
            path.display().to_string(),
            "--scale".to_string(),
            "1".to_string(),
            "--frames".to_string(),
            "1".to_string(),
            "--size".to_string(),
            "800x500".to_string(),
        ])
        .run();

    let (width, height, pixels) = read_png(&path);
    assert_eq!((width, height), (800, 500));
    let origin = image_origin(&pixels, width, height);
    assert!(
        is_red(at(&pixels, width, origin.0, origin.1)),
        "no iTerm2 red at {origin:?} ({})",
        path.display()
    );
    let (x0, y0, x1, y1) = bbox(&pixels, width, height, is_red).expect("iTerm2 pixels");
    assert_eq!(
        (x0, y0),
        origin,
        "iTerm2 image at the first cell ({})",
        path.display()
    );
    assert_eq!(
        count(&pixels, is_red),
        ((x1 - x0 + 1) * (y1 - y0 + 1)) as usize,
        "the iTerm2 quad is not filled ({})",
        path.display()
    );
    let _ = std::fs::remove_file(&path);
}

#[cfg(feature = "graphics")]
#[test]
fn inline_under_and_kitty_over_draw_from_their_own_buckets() {
    let _guard = LOCK.lock().expect("headless lock");
    let path = std::env::temp_dir().join(format!("rune-term-buckets-{}.png", std::process::id()));
    let _ = std::fs::remove_file(&path);
    // A red sixel under the text at the first cell...
    let mut seq = b"\x1bP1;1q#1;2;100;0;0#1".to_vec();
    seq.extend(std::iter::repeat_n(b'~', 16));
    seq.push(b'-');
    seq.extend(std::iter::repeat_n(b'~', 16));
    seq.extend_from_slice(b"\x1b\\");
    // ...and a green kitty overlay at cell (5, 5), then park the cursor.
    seq.extend_from_slice(b"\x1b[6;6H");
    seq.extend_from_slice(b"\x1b_Ga=T,f=32,s=2,v=2,c=4,r=2,i=1,q=2;AP8A/wD/AP8A/wD/AP8A/w==\x1b\\");
    seq.extend_from_slice(b"\x1b[20;1H");
    rune_term::queue_inject(&seq);
    rune_term::app()
        .args([
            "--snap".to_string(),
            path.display().to_string(),
            "--scale".to_string(),
            "1".to_string(),
            "--frames".to_string(),
            "1".to_string(),
            "--size".to_string(),
            "800x500".to_string(),
        ])
        .run();

    let (width, height, pixels) = read_png(&path);
    assert_eq!((width, height), (800, 500));
    let origin = image_origin(&pixels, width, height);
    assert!(
        is_red(at(&pixels, width, origin.0, origin.1)),
        "no sixel red at {origin:?} ({})",
        path.display()
    );
    let (x0, y0, x1, y1) = bbox(&pixels, width, height, is_red).expect("sixel pixels");
    assert_eq!(
        (x0, y0),
        origin,
        "the under-text sixel keeps its cell ({})",
        path.display()
    );
    assert_eq!(
        count(&pixels, is_red),
        ((x1 - x0 + 1) * (y1 - y0 + 1)) as usize,
        "the sixel quad is not filled ({})",
        path.display()
    );
    let (gx0, gy0, gx1, gy1) = bbox(&pixels, width, height, is_green).expect("kitty pixels");
    assert_eq!(
        count(&pixels, is_green),
        ((gx1 - gx0 + 1) * (gy1 - gy0 + 1)) as usize,
        "the kitty quad is not filled ({})",
        path.display()
    );
    // The kitty image is four columns by two rows at cell (5, 5).
    let (cw, ch) = ((gx1 - gx0 + 1) / 4, (gy1 - gy0 + 1) / 2);
    assert_eq!(
        (gx0, gy0),
        (x0 + 5 * cw, y0 + 5 * ch),
        "the over-text kitty image ({})",
        path.display()
    );
    let _ = std::fs::remove_file(&path);
}
