//! Terminal grid/image rendering composition.

use rune::wgpu as wgpu;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use term_grid::{Face, GridRenderer};
use term_vt::SurfaceId;

use crate::grid_source::SurfaceGrid;
use crate::hyperlink::{self, HoverLink};
use crate::images::Images;
use crate::ime::{self, Preedit};
use crate::search;
use crate::selection;
use crate::surfaces::HostSurface;
use crate::theme::Palette;

#[derive(Clone, Debug, Default)]
/// What one render pass did.
pub struct SyncResult {
    /// Whether a pane was drawn.
    pub drew: bool,
    /// Whether a wakeup was rearmed.
    pub rearmed: bool,
    /// Cursor position for the pass.
    pub cursor_cell: (u16, u16),
}

#[allow(clippy::too_many_arguments)]
/// Fill one pane's grid from its surface.
pub fn sync_active_host(
    host: &mut HostSurface,
    grid: &mut GridRenderer,
    images: Option<&mut Images>,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    palette: Arc<Palette>,
    face: &Face,
    search_pattern: &str,
    hover: Option<&HoverLink>,
    preedit: Option<&Preedit>,
    force_upload: bool,
) -> SyncResult {
    let resized = host.resized.swap(false, Ordering::AcqRel);
    let flagged = host.frame_flag.load(Ordering::Acquire);
    let rearmed = flagged || resized;
    if rearmed {
        host.frame_flag.store(false, Ordering::Release);
        host.render.update();
        host.hover_probe = None;
    }
    if host.cell_px.0 == 0 || host.cell_px.1 == 0 {
        // The shell has no size yet, so it has no cells. The pane must not
        // keep the last shell's cells.
        grid.clear();
        return SyncResult {
            drew: false,
            rearmed,
            cursor_cell: (0, 0),
        };
    }
    let hits = search::collect(&host.surface, &host.render, search_pattern);
    let (cursor_row, cursor_col) = host.render.cursor();
    let source = SurfaceGrid {
        render: &mut host.render,
        palette: palette.clone(),
    };
    let source = selection::tint(source);
    let accent = palette.accent;
    let source = search::tint(source, &hits, palette);
    let source = hyperlink::tint(source, hover, accent);
    let mut source = ime::overlay(
        source,
        preedit,
        (
            u16::try_from(cursor_col).unwrap_or(0),
            u16::try_from(cursor_row).unwrap_or(0),
        ),
    );
    grid.upload(
        device,
        queue,
        &mut source,
        face,
        host.cell_px,
        resized || flagged || force_upload,
    );
    if let Some(images) = images {
        images.sync(device, queue, host.surface.id(), &host.render, host.cell_px);
    }
    SyncResult {
        drew: true,
        rearmed,
        cursor_cell: (
            u16::try_from(cursor_col).unwrap_or(0),
            u16::try_from(cursor_row).unwrap_or(0),
        ),
    }
}

/// Rearm non-active surfaces so damage flags are consumed.
pub fn rearm_background(host: &mut HostSurface) -> bool {
    let resized = host.resized.swap(false, Ordering::AcqRel);
    let flagged = host.frame_flag.load(Ordering::Acquire);
    if flagged || resized {
        host.frame_flag.store(false, Ordering::Release);
        host.render.update();
        host.hover_probe = None;
        true
    } else {
        false
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
/// State that forces a grid repack.
pub struct GridDrawStamp {
    /// Shown surface id.
    pub shown: Option<SurfaceId>,
    /// Search pattern.
    pub search: String,
    /// Hovered link.
    pub hover: Option<HoverLink>,
    /// Whether the open modifier was held.
    pub hover_active: bool,
    /// Preedit text.
    pub preedit: Option<Preedit>,
    /// Palette name.
    pub theme: String,
}

impl GridDrawStamp {
    /// Forget the cached theme colors.
    pub fn invalidate_theme(&mut self) {
        self.theme.clear();
    }
}
