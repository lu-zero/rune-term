//! Terminal host surfaces.

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use term_vt::{RenderState, Surface, SurfaceId};

use crate::hyperlink::HoverLink;
use crate::scrollback::ScrollbarState;

/// Default pane mark used when no shown/focused surface is selected.
pub const DEFAULT_PANE_MARK: u32 = 1;

/// The pane mark that means the shell the window shows.
pub const SHOWN_PANE: u32 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// OSC 9;4 progress state.
pub struct Progress {
    /// Progress state code.
    pub state: u8,
    /// Progress value.
    pub value: u8,
}

/// The pointer's state on one surface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pointer {
    /// No button held: motion is bare.
    #[default]
    Idle,
    /// A button is held: 0 left, 1 middle, 2 right. `selecting` when the
    /// press started a local selection instead of going to the program.
    Held { button: u8, selecting: bool },
}

/// A surface and everything drawn for it.
pub struct HostSurface {
    /// Terminal surface.
    pub surface: Arc<Surface>,
    /// Rendered snapshot.
    pub render: RenderState,
    /// Effect mark.
    pub mark: u32,
    /// Window title.
    pub title: String,
    /// Bell pending.
    pub bell: bool,
    /// Progress indicator.
    pub progress: Option<Progress>,
    /// Cursor blink pending.
    pub blink: bool,
    /// Damage flag for the compositor.
    pub frame_flag: Arc<AtomicBool>,
    /// Whether a layout resize changed the grid.
    pub resized: AtomicBool,
    /// Grid columns.
    pub cols: u16,
    /// Grid rows.
    pub rows: u16,
    /// Cell size in device pixels.
    pub cell_px: (u16, u16),
    /// Unconsumed wheel motion.
    pub wheel_remainder: f32,
    /// What the pointer is doing: nothing, or a button held for a drag.
    pub pointer: Pointer,
    /// Scrollbar state.
    pub scrollbar: ScrollbarState,
    /// Hovered link.
    pub hover_link: Option<HoverLink>,
    /// Last hit-tested cell and link.
    pub hover_probe: Option<(usize, usize, Option<HoverLink>)>,
}

/// Identifies the window a surface is shown in. The host process owns the
/// mapping from its own window keys; the primary window is 0.
pub type WindowId = u64;

/// Surfaces and their per-window focus state.
pub struct Surfaces {
    inner: HashMap<SurfaceId, HostSurface>,
    /// The shell each window shows. A new tab replaces its window's entry.
    shown: HashMap<WindowId, SurfaceId>,
    /// The window whose shown pane reports focus to its program. Only the
    /// foreground window's shell should see focus gain/loss.
    focus_window: WindowId,
}

impl Default for Surfaces {
    fn default() -> Self {
        Self::new()
    }
}

impl Surfaces {
    /// Create an empty surface set.
    pub fn new() -> Self {
        Self {
            inner: HashMap::new(),
            shown: HashMap::new(),
            focus_window: 0,
        }
    }

    /// Add a surface. The first surface becomes the shown one of window 0.
    pub fn insert(&mut self, host: HostSurface) {
        let id = host.surface.id();
        self.inner.insert(id, host);
        if self.shown.is_empty() {
            self.set_shown(0, Some(id));
        }
    }

    /// The pane, the keys, and the grid of `window` follow this shell.
    pub fn show(&mut self, window: WindowId, id: SurfaceId) {
        self.set_shown(window, Some(id));
    }

    /// Which window's shown pane reports focus, so the program's focus report
    /// matches the window the user is in.
    pub fn set_focus_window(&mut self, window: WindowId) {
        if self.focus_window == window {
            return;
        }
        if let Some(old) = self.shown.get(&self.focus_window).and_then(|id| self.inner.get(id)) {
            old.surface.set_focus(false);
        }
        self.focus_window = window;
        if let Some(new) = self.shown.get(&window).and_then(|id| self.inner.get(id)) {
            new.surface.set_focus(true);
        }
    }

    /// The one place `shown` changes, so the program's focus report always
    /// matches it: the old shell is told it lost focus, the new one gained it.
    fn set_shown(&mut self, window: WindowId, next: Option<SurfaceId>) {
        let next = next.filter(|id| self.inner.contains_key(id));
        if self.shown.get(&window) == next.as_ref() {
            return;
        }
        if window == self.focus_window {
            if let Some(old) = self.shown.get(&window).and_then(|id| self.inner.get(id)) {
                old.surface.set_focus(false);
            }
        }
        match next {
            Some(id) => self.shown.insert(window, id),
            None => self.shown.remove(&window),
        };
        if window == self.focus_window {
            if let Some(new) = self.shown.get(&window).and_then(|id| self.inner.get(id)) {
                new.surface.set_focus(true);
            }
        }
    }

    /// The window whose shown pane reports focus.
    pub fn focus_window(&self) -> WindowId {
        self.focus_window
    }

    /// The surface `window` currently shows.
    pub fn shown_id(&self, window: WindowId) -> Option<SurfaceId> {
        self.shown
            .get(&window)
            .filter(|id| self.inner.contains_key(id))
            .copied()
    }

    /// Remove and return a surface by id.
    pub fn remove(&mut self, id: SurfaceId) -> Option<HostSurface> {
        if self.shown.values().any(|shown| *shown == id) {
            let windows: Vec<WindowId> = self
                .shown
                .iter()
                .filter(|(_, shown)| **shown == id)
                .map(|(window, _)| *window)
                .collect();
            for window in windows {
                self.set_shown(window, None);
            }
        }
        self.inner.remove(&id)
    }

    /// A surface by id.
    pub fn get(&self, id: SurfaceId) -> Option<&HostSurface> {
        self.inner.get(&id)
    }

    /// A mutable surface by id.
    pub fn get_mut(&mut self, id: SurfaceId) -> Option<&mut HostSurface> {
        self.inner.get_mut(&id)
    }

    /// Number of surfaces.
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// Whether no surfaces remain.
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// Iterate over all surfaces mutably.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut HostSurface> {
        self.inner.values_mut()
    }

    /// The selected tab's shell of `window`. The first pane, when nothing has
    /// selected one.
    pub fn primary(&self, window: WindowId) -> Option<&HostSurface> {
        self.resolve(window).and_then(|id| self.inner.get(&id))
    }

    /// The shown surface of `window`, mutably.
    pub fn primary_mut(&mut self, window: WindowId) -> Option<&mut HostSurface> {
        let id = self.resolve(window)?;
        self.inner.get_mut(&id)
    }

    fn resolve(&self, window: WindowId) -> Option<SurfaceId> {
        self.shown_id(window)
            .or_else(|| {
                self.inner
                    .iter()
                    .find(|(_, host)| host.mark == DEFAULT_PANE_MARK)
                    .map(|(id, _)| *id)
            })
            .or_else(|| self.inner.keys().next().copied())
    }

    /// A surface by its effect mark.
    pub fn by_mark(&self, mark: u32) -> Option<&HostSurface> {
        self.inner.values().find(|host| host.mark == mark)
    }

    /// A mutable surface by its effect mark.
    pub fn by_mark_mut(&mut self, mark: u32) -> Option<&mut HostSurface> {
        self.inner.values_mut().find(|host| host.mark == mark)
    }
}
