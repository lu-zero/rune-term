//! Reusable terminal runtime state.

use rune::wgpu as wgpu;
use std::sync::Arc;
use crate::surfaces::WindowId;

use term_grid::GridRenderer;
use term_input::Mods;
use term_vt::SurfaceId;

use crate::hyperlink::HoverLink;
use crate::images::Images;
use crate::ime::Preedit;
use crate::render::{self, GridDrawStamp};
use crate::surfaces::{HostSurface, Surfaces};
use crate::theme::Palette;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
/// Result of filling the pane grids.
pub struct RenderReport {
    /// Whether any pane drew.
    pub drew: bool,
    /// Number of wakeups rearmed.
    pub rearms: usize,
}

/// A pane on screen and the grid it draws into.
pub struct PaneGrid<'a> {
    /// Surface backing a pane.
    pub surface: SurfaceId,
    /// Grid renderer for the pane.
    pub grid: &'a mut GridRenderer,
    /// The grid is new, or last drew another surface.
    pub stale: bool,
}

#[derive(Default)]
/// Terminal, input state and focus.
pub struct State {
    surfaces: Surfaces,
    preedit: Option<Preedit>,
    cursor_cell: (u16, u16),
    blink_phase_on: bool,
    held_mods: Mods,
    grid_draw: GridDrawStamp,
}

impl State {
    /// Create terminal state for a theme name.
    pub fn new(theme_name: String) -> Self {
        Self {
            surfaces: Surfaces::new(),
            preedit: None,
            cursor_cell: (0, 0),
            blink_phase_on: true,
            held_mods: Mods::default(),
            grid_draw: GridDrawStamp {
                theme: theme_name,
                ..GridDrawStamp::default()
            },
        }
    }

    /// The shown surface of `window`.
    pub fn primary(&self, window: WindowId) -> Option<&HostSurface> {
        self.surfaces.primary(window)
    }

    /// The shown surface of `window`, mutably.
    pub fn primary_mut(&mut self, window: WindowId) -> Option<&mut HostSurface> {
        self.surfaces.primary_mut(window)
    }

    /// The shown surface of the focus-reporting window. Keyboard input only
    /// arrives in that window's turn, so input paths can use this.
    pub fn focus_primary(&self) -> Option<&HostSurface> {
        self.surfaces.primary(self.surfaces.focus_window())
    }

    /// The shown surface of the focus-reporting window, mutably.
    pub fn focus_primary_mut(&mut self) -> Option<&mut HostSurface> {
        let window = self.surfaces.focus_window();
        self.surfaces.primary_mut(window)
    }

    /// A surface by its effect mark.
    pub fn by_mark(&self, mark: u32) -> Option<&HostSurface> {
        self.surfaces.by_mark(mark)
    }

    /// A mutable surface by its effect mark.
    pub fn by_mark_mut(&mut self, mark: u32) -> Option<&mut HostSurface> {
        self.surfaces.by_mark_mut(mark)
    }

    /// The shown surface id of `window`.
    pub fn shown_id(&self, window: WindowId) -> Option<SurfaceId> {
        self.surfaces.shown_id(window)
    }

    /// The shown surface id of the focus-reporting window.
    pub fn focus_shown_id(&self) -> Option<SurfaceId> {
        self.surfaces.shown_id(self.surfaces.focus_window())
    }

    /// Show a surface in `window`.
    pub fn show(&mut self, window: WindowId, id: SurfaceId) {
        self.surfaces.show(window, id);
    }

    /// Show a surface in the focus-reporting window.
    pub fn show_focus(&mut self, id: SurfaceId) {
        let window = self.surfaces.focus_window();
        self.surfaces.show(window, id);
    }

    /// Which window's shown pane reports focus to its program.
    pub fn set_focus_window(&mut self, window: WindowId) {
        self.surfaces.set_focus_window(window);
    }

    /// The focus-reporting window.
    pub fn focus_window(&self) -> WindowId {
        self.surfaces.focus_window()
    }

    /// Add a surface.
    pub fn insert(&mut self, host: HostSurface) {
        self.surfaces.insert(host);
    }

    /// Remove and return a surface by id.
    pub fn remove(&mut self, id: SurfaceId) -> Option<HostSurface> {
        self.surfaces.remove(id)
    }

    /// A surface by id.
    pub fn get(&self, id: SurfaceId) -> Option<&HostSurface> {
        self.surfaces.get(id)
    }

    /// A mutable surface by id.
    pub fn get_mut(&mut self, id: SurfaceId) -> Option<&mut HostSurface> {
        self.surfaces.get_mut(id)
    }

    /// Number of surfaces.
    pub fn len(&self) -> usize {
        self.surfaces.len()
    }

    /// Whether no surfaces remain.
    pub fn is_empty(&self) -> bool {
        self.surfaces.is_empty()
    }

    /// Iterate over all surfaces mutably.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut HostSurface> {
        self.surfaces.iter_mut()
    }

    /// Forget the cached theme colors.
    pub fn invalidate_theme(&mut self) {
        self.grid_draw.invalidate_theme();
    }

    /// Drop the preedit overlay.
    pub fn clear_preedit(&mut self) {
        self.preedit = None;
    }

    /// Set the preedit text and cursor range.
    pub fn set_preedit(&mut self, text: String, cursor: Option<(usize, usize)>) {
        crate::ime::set_preedit(&mut self.preedit, text, cursor);
    }

    /// Clears preedit and commits text to `window`'s shown surface, if any.
    pub fn commit_preedit_text(&mut self, window: WindowId, text: &str) -> bool {
        self.preedit = None;
        self.primary(window)
            .is_some_and(|host| crate::ime::commit_text(&host.surface, text))
    }

    /// Update held modifiers; true when focus should redraw.
    pub fn set_held_mods(&mut self, mods: Mods) -> bool {
        let changed = self.held_mods != mods;
        self.held_mods = mods;
        changed
    }

    /// Currently held modifiers.
    pub fn held_mods(&self) -> Mods {
        self.held_mods
    }

    /// Cursor cell in the active surface.
    pub fn cursor_cell(&self) -> (u16, u16) {
        self.cursor_cell
    }

    /// Current cursor blink phase.
    pub fn blink_phase_on(&self) -> bool {
        self.blink_phase_on
    }

    /// The active preedit, if any.
    pub fn preedit(&self) -> Option<&Preedit> {
        self.preedit.as_ref()
    }

    /// Whether any surface has a hovered link.
    pub fn any_hover_link(&mut self) -> bool {
        self.surfaces
            .iter_mut()
            .any(|host| host.hover_link.is_some())
    }

    /// The hovered link URI, if any.
    pub fn hover_for_render(&self, window: WindowId) -> Option<HoverLink> {
        self.primary(window).and_then(|host| host.hover_link.clone())
    }

    /// Fill each pane's grid from its surface. Search, hover, preedit, and
    /// images belong to the shown surface. A surface no pane shows still has
    /// its damage consumed.
    #[allow(clippy::too_many_arguments)]
    pub fn sync_render(
        &mut self,
        window: WindowId,
        panes: &mut [PaneGrid<'_>],
        images: &mut Images,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        palette: Arc<Palette>,
        face: &term_grid::Face,
        search_pattern: &str,
        hover_active_mods: bool,
    ) -> RenderReport {
        let active = self.shown_id(window);
        let hover = self.hover_for_render(window);
        let hover_active = hover.is_some() && hover_active_mods;
        let preedit = self.preedit.clone();

        let force_upload = search_pattern != self.grid_draw.search
            || hover != self.grid_draw.hover
            || hover_active != self.grid_draw.hover_active
            || preedit != self.grid_draw.preedit
            || palette.name != self.grid_draw.theme
            || self.grid_draw.shown != active;
        let theme_changed = palette.name != self.grid_draw.theme;

        let mut report = RenderReport::default();
        let mut cursor_cell = self.cursor_cell;
        for host in self.surfaces.iter_mut() {
            let id = host.surface.id();
            let Some(pane) = panes.iter_mut().find(|pane| pane.surface == id) else {
                if render::rearm_background(host) {
                    report.rearms += 1;
                }
                continue;
            };
            let result = if Some(id) == active {
                render::sync_active_host(
                    host,
                    pane.grid,
                    Some(&mut *images),
                    device,
                    queue,
                    palette.clone(),
                    face,
                    search_pattern,
                    hover.as_ref(),
                    preedit.as_ref(),
                    force_upload || pane.stale,
                )
            } else {
                render::sync_active_host(
                    host,
                    pane.grid,
                    None,
                    device,
                    queue,
                    palette.clone(),
                    face,
                    "",
                    None,
                    None,
                    theme_changed || pane.stale,
                )
            };
            if result.rearmed {
                report.rearms += 1;
            }
            if result.drew && Some(id) == active {
                cursor_cell = result.cursor_cell;
                report.drew = true;
            }
        }
        if report.drew {
            self.cursor_cell = cursor_cell;
            self.grid_draw.search = search_pattern.to_owned();
            self.grid_draw.shown = active;
            self.grid_draw.hover = hover;
            self.grid_draw.hover_active = hover_active;
            self.grid_draw.preedit = preedit;
            self.grid_draw.theme = palette.name.clone();
        } else {
            images.clear();
        }
        report
    }

    /// Set the cursor blink phase.
    pub fn set_blink_phase(&mut self, on: bool) {
        self.blink_phase_on = on;
    }

    /// The surface for a tmux pane.
    pub fn host_for_pane(
        &self,
        window: WindowId,
        pane: u32,
        shown_pane: u32,
    ) -> Option<&HostSurface> {
        if pane == shown_pane {
            self.primary(window)
        } else {
            self.by_mark(pane)
        }
    }

    /// Cell size of the first surface.
    pub fn primary_cell_px(&self, window: WindowId) -> (u16, u16) {
        self.primary(window).map(|h| h.cell_px).unwrap_or((0, 0))
    }

    /// Effect mark of the first surface.
    pub fn primary_mark(&self, window: WindowId) -> Option<u32> {
        self.primary(window).map(|h| h.mark)
    }

    /// Mutable surface for a tmux pane.
    pub fn host_for_pane_mut(
        &mut self,
        window: WindowId,
        pane: u32,
        shown_pane: u32,
    ) -> Option<&mut HostSurface> {
        if pane == shown_pane {
            self.primary_mut(window)
        } else {
            self.by_mark_mut(pane)
        }
    }
}

/// Reusable terminal component state and operations.
pub type Terminal = State;
