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
    /// Button held for a drag: 0 left, 1 middle, 2 right. `None` is bare motion.
    pub pointer_button: Option<u8>,
    /// A local selection is tracking the pointer. The program did not take the press.
    pub selecting: bool,
    /// Scrollbar state.
    pub scrollbar: ScrollbarState,
    /// Hovered link.
    pub hover_link: Option<HoverLink>,
    /// Last hit-tested cell and link.
    pub hover_probe: Option<(usize, usize, Option<HoverLink>)>,
}

/// Surfaces and their focus state.
pub struct Surfaces {
    inner: HashMap<SurfaceId, HostSurface>,
    /// The shell the pane follows. A new tab replaces it.
    shown: Option<SurfaceId>,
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
            shown: None,
        }
    }

    /// Add a surface.
    pub fn insert(&mut self, host: HostSurface) {
        let id = host.surface.id();
        self.inner.insert(id, host);
        if self.shown.is_none() {
            self.shown = Some(id);
        }
    }

    /// The pane, the keys, and the grid follow this shell.
    pub fn show(&mut self, id: SurfaceId) {
        if !self.inner.contains_key(&id) || self.shown == Some(id) {
            return;
        }
        if let Some(old) = self.shown.and_then(|old| self.inner.get(&old)) {
            old.surface.set_focus(false);
        }
        self.shown = Some(id);
        if let Some(new) = self.inner.get(&id) {
            new.surface.set_focus(true);
        }
    }

    /// The surface currently shown.
    pub fn shown_id(&self) -> Option<SurfaceId> {
        self.shown.filter(|id| self.inner.contains_key(id))
    }

    /// Remove and return a surface by id.
    pub fn remove(&mut self, id: SurfaceId) -> Option<HostSurface> {
        let host = self.inner.remove(&id)?;
        if self.shown == Some(id) {
            self.shown = None;
        }
        Some(host)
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

    /// The selected tab's shell. The first pane, when nothing has selected one.
    pub fn primary(&self) -> Option<&HostSurface> {
        self.resolve().and_then(|id| self.inner.get(&id))
    }

    /// The first surface, mutably.
    pub fn primary_mut(&mut self) -> Option<&mut HostSurface> {
        let id = self.resolve()?;
        self.inner.get_mut(&id)
    }

    fn resolve(&self) -> Option<SurfaceId> {
        self.shown_id()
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

    /// Whether the surface with this mark is focused.
    pub fn focus(&self, mark: u32) -> bool {
        if let Some(host) = self.by_mark(mark) {
            host.surface.set_focus(true);
            true
        } else {
            false
        }
    }
}
