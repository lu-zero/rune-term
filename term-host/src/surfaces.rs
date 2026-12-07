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
            self.set_shown(Some(id));
        }
    }

    /// The pane, the keys, and the grid follow this shell.
    pub fn show(&mut self, id: SurfaceId) {
        self.set_shown(Some(id));
    }

    /// The one place `shown` changes, so the program's focus report always
    /// matches it: the old shell is told it lost focus, the new one gained it.
    fn set_shown(&mut self, next: Option<SurfaceId>) {
        let next = next.filter(|id| self.inner.contains_key(id));
        if self.shown == next {
            return;
        }
        if let Some(old) = self.shown.and_then(|old| self.inner.get(&old)) {
            old.surface.set_focus(false);
        }
        self.shown = next;
        if let Some(new) = self.shown.and_then(|new| self.inner.get(&new)) {
            new.surface.set_focus(true);
        }
    }

    /// The surface currently shown.
    pub fn shown_id(&self) -> Option<SurfaceId> {
        self.shown.filter(|id| self.inner.contains_key(id))
    }

    /// Remove and return a surface by id.
    pub fn remove(&mut self, id: SurfaceId) -> Option<HostSurface> {
        if self.shown == Some(id) {
            self.set_shown(None);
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
}
