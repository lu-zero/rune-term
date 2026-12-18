//! Snapshot, compose, and upload the panes on screen.

use rune::wgpu as wgpu;
use std::sync::Arc;

use rune_term_core::images::Images;
use rune_term_core::terminal::PaneGrid;

use crate::model::Model;
use crate::search;

pub fn sync(
    model: &mut Model,
    window: crate::model::WindowId,
    panes: &mut [PaneGrid<'_>],
    images: &mut Images,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
) {
    let hint_fallback = model.config.settings.hint_fallback;
    for pane in panes.iter_mut() {
        pane.grid.set_hint_fallback(hint_fallback);
    }
    let shown = search::shown(model, window);
    let hover_active_mods = crate::hyperlink::open_mods(rune_term_core::input::host_modifiers(
        model.terminal.held_mods(),
    ));
    let palette = model.palette.clone();
    let report = model.terminal.sync_render(
        window as u64,
        panes,
        images,
        device,
        queue,
        palette,
        &model.face,
        &shown,
        hover_active_mods,
    );
    if report.rearms > 0 {
        let shared = Arc::clone(&model.shared);
        for _ in 0..report.rearms {
            shared.note_rearm();
        }
    }
}
