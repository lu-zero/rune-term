//! Scrollback geometry and scrollbar state/behavior shared by the terminal component.

use crate::surfaces::HostSurface;

/// Shortest draggable thumb.
pub const MIN_THUMB: f32 = 24.0;
/// Idle time before hiding the bar.
pub const HIDE_DELAY_SECS: f64 = 0.4;
/// Fade duration.
pub const FADE_DUR_SECS: f64 = 0.18;

#[derive(Clone, Copy, Debug)]
/// Visibility state of the scrollbar.
pub struct ScrollbarState {
    /// Whether the pointer is over it.
    pub hover: bool,
    /// Time it stays visible.
    pub active_until: f64,
    /// Current opacity.
    pub opacity: f32,
    /// Start of the current fade.
    pub fade_start: f64,
    /// Opacity at fade start.
    pub fade_from: f32,
}

impl Default for ScrollbarState {
    fn default() -> Self {
        Self {
            hover: false,
            active_until: 0.0,
            opacity: 0.0,
            fade_start: 0.0,
            fade_from: 0.0,
        }
    }
}

impl ScrollbarState {
    /// Mark the viewport as recently used.
    pub fn note_activity(&mut self) {
        self.active_until = f64::INFINITY;
        self.opacity = 1.0;
        self.fade_start = 0.0;
        self.fade_from = 1.0;
    }

    /// Show the bar without fading in.
    pub fn show_immediate(&mut self) {
        self.active_until = 0.0;
        self.opacity = 1.0;
        self.fade_start = 0.0;
        self.fade_from = 1.0;
    }

    /// The phase the visibility fields are in: hidden at zero opacity, fading
    /// while a fade is in progress, shown otherwise. Only `opacity` and
    /// `fade_start` decide; `active_until` is the hide timer.
    fn phase(&self) -> Phase {
        if self.opacity <= 0.0 {
            Phase::Hidden
        } else if self.fade_start == 0.0 {
            Phase::Shown
        } else {
            Phase::Fading {
                start: self.fade_start,
                from: self.fade_from,
            }
        }
    }
}

/// Which of the three visibility states the bar is in.
enum Phase {
    Hidden,
    Shown,
    Fading { start: f64, from: f32 },
}

/// Thumb position in bar points.
pub struct Thumb {
    /// Top edge.
    pub top: f32,
    /// Height.
    pub height: f32,
}

/// `track`, `top`, and `height` share one unit. Offset 0 sits on the bottom.
pub fn thumb(track: f32, history: usize, rows: usize, offset: usize, min_thumb: f32) -> Thumb {
    if track.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) || rows == 0 {
        return Thumb {
            top: 0.0,
            height: 0.0,
        };
    }
    if history == 0 {
        return Thumb {
            top: 0.0,
            height: track,
        };
    }
    let total = history + rows;
    let height = (track * rows as f32 / total as f32)
        .max(min_thumb)
        .min(track);
    let travel = (track - height).max(0.0);
    let ratio = (offset as f32 / history as f32).clamp(0.0, 1.0);
    Thumb {
        top: (1.0 - ratio) * travel,
        height,
    }
}

/// `pointer_y` and `grab` are in the same unit as `track`. `grab` is the
/// distance from the thumb's top to the pointer.
pub fn offset_at(
    track: f32,
    history: usize,
    rows: usize,
    pointer_y: f32,
    grab: f32,
    min_thumb: f32,
) -> usize {
    if history == 0 {
        return 0;
    }
    let height = thumb(track, history, rows, 0, min_thumb).height;
    let travel = (track - height).max(0.0);
    if travel <= 0.0 {
        return 0;
    }
    let top = (pointer_y - grab).clamp(0.0, travel);
    let ratio = 1.0 - top / travel;
    ((ratio * history as f32).round() as usize).min(history)
}

/// When a pane's scrollbar is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScrollbarPolicy {
    /// Show it while there is history or the view is in it, then fade it.
    #[default]
    Auto,
    /// Keep it visible even without history.
    Always,
    /// Never draw it; the wheel and keyboard still scroll.
    Never,
}

/// Refresh scrollbar visibility/opacity for one host. Returns true if animation wake is needed.
pub fn refresh_host(host: &mut HostSurface, now: f64, policy: ScrollbarPolicy) -> bool {
    let hover = host.scrollbar.hover;
    let sb = &mut host.scrollbar;
    if policy == ScrollbarPolicy::Never {
        sb.active_until = 0.0;
        return fade_opacity(sb, now);
    }
    if policy == ScrollbarPolicy::Always {
        sb.show_immediate();
        return false;
    }
    let mouse_owned = host.surface.mode_bits() & 1 != 0 && host.render.display_offset() == 0;
    let scrollable = (host.surface.history_size() > 0 || host.render.display_offset() > 0)
        && !(mouse_owned && !hover);
    if !scrollable {
        return fade_opacity(sb, now);
    }
    if sb.hover || host.render.display_offset() > 0 {
        sb.show_immediate();
        return false;
    }
    match sb.active_until {
        until if until.is_infinite() => {
            sb.active_until = now + HIDE_DELAY_SECS;
            sb.opacity = 1.0;
            sb.fade_start = 0.0;
            true
        }
        until if until > now => {
            sb.opacity = 1.0;
            sb.fade_start = 0.0;
            true
        }
        _ => {
            sb.active_until = 0.0;
            fade_opacity(sb, now)
        }
    }
}

fn fade_opacity(sb: &mut ScrollbarState, now: f64) -> bool {
    let (start, from) = match sb.phase() {
        Phase::Hidden => {
            sb.opacity = 0.0;
            sb.fade_start = 0.0;
            return false;
        }
        Phase::Shown => (now, sb.opacity),
        Phase::Fading { start, from } => (start, from),
    };
    sb.fade_start = start;
    sb.fade_from = from;
    let t = ((now - start) / FADE_DUR_SECS).clamp(0.0, 1.0);
    let inv = 1.0 - t;
    sb.opacity = from * (inv * inv * inv) as f32;
    if sb.opacity <= 0.0005 {
        sb.opacity = 0.0;
        sb.fade_start = 0.0;
        false
    } else {
        true
    }
}

/// Apply a scrollbar drag/pointer interaction to a host. Returns the grab to keep.
pub fn pointer_scroll(
    host: &mut HostSurface,
    phase_down: bool,
    y: f32,
    track: f32,
    grab: f32,
) -> f32 {
    host.scrollbar.note_activity();
    host.render.update();
    let history = host.surface.history_size();
    let rows = host.render.lines();
    let offset = host.render.display_offset();
    if history == 0 || rows == 0 || track.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
        return grab;
    }
    let geom = thumb(track, history, rows, offset, MIN_THUMB);
    let grab = if phase_down {
        if y >= geom.top && y <= geom.top + geom.height {
            y - geom.top
        } else {
            geom.height * 0.5
        }
    } else {
        grab
    };
    let target = offset_at(track, history, rows, y, grab, MIN_THUMB);
    let delta = target as i32 - offset as i32;
    if delta != 0 {
        host.surface.scroll(delta);
        host.render.update();
    }
    grab
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    use term_vt::{RenderState, SurfaceDesc, SurfaceDelegate, SurfaceId};

    use super::*;

    struct Quiet;

    impl SurfaceDelegate for Quiet {
        fn wakeup(&self, _: SurfaceId) {}
    }

    fn host() -> HostSurface {
        let engine = term_vt::Engine::new(Arc::new(Quiet));
        let desc = SurfaceDesc {
            cols: 20,
            rows: 4,
            ..SurfaceDesc::default()
        };
        let surface = engine.create_surface(&desc).expect("surface");
        let render = RenderState::new(&surface);
        HostSurface {
            surface: Arc::new(surface),
            render,
            mark: 1,
            title: String::new(),
            bell: false,
            progress: None,
            blink: true,
            frame_flag: Arc::new(AtomicBool::new(false)),
            resized: AtomicBool::new(false),
            cols: 20,
            rows: 4,
            cell_px: (10, 20),
            wheel_remainder: 0.0,
            pointer: Default::default(),
            scrollbar: ScrollbarState::default(),
            hover_link: None,
            hover_probe: None,
        }
    }

    #[test]
    fn the_thumb_sits_on_the_bottom_at_the_live_screen() {
        let geom = thumb(100.0, 50, 25, 0, 10.0);
        assert!((geom.top + geom.height - 100.0).abs() < 1e-3);
    }

    #[test]
    fn the_thumb_sits_on_the_top_at_the_oldest_line() {
        let geom = thumb(100.0, 50, 25, 50, 10.0);
        assert!(geom.top.abs() < 1e-3);
    }

    #[test]
    fn no_history_fills_the_track() {
        let geom = thumb(100.0, 0, 25, 0, 10.0);
        assert_eq!(geom.top, 0.0);
        assert_eq!(geom.height, 100.0);
    }

    #[test]
    fn a_thumb_position_rounds_back_to_its_offset() {
        for offset in [0, 1, 10, 49, 50] {
            let geom = thumb(400.0, 50, 20, offset, 24.0);
            let back = offset_at(400.0, 50, 20, geom.top, 0.0, 24.0);
            assert_eq!(back, offset, "offset {offset} top {}", geom.top);
        }
    }

    #[test]
    fn activity_during_a_fade_shows_the_bar_again() {
        let mut sb = ScrollbarState::default();
        sb.show_immediate();
        assert!(matches!(sb.phase(), Phase::Shown));
        assert!(fade_opacity(&mut sb, 0.05));
        assert!(matches!(sb.phase(), Phase::Fading { .. }));
        sb.note_activity();
        assert!(matches!(sb.phase(), Phase::Shown));
        assert_eq!(sb.opacity, 1.0);
    }

    #[test]
    fn a_fade_while_not_scrollable_gives_way_to_activity() {
        let mut host = host();
        host.surface.inject_output(b"\x1b[?1000h");
        host.surface
            .inject_output(b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\n");
        host.render.update();
        host.scrollbar.note_activity();
        assert!(refresh_host(&mut host, 1.0, ScrollbarPolicy::Auto));
        assert!(matches!(host.scrollbar.phase(), Phase::Fading { .. }));
        host.surface.inject_output(b"\x1b[?1000l");
        host.render.update();
        refresh_host(&mut host, 1.05, ScrollbarPolicy::Auto);
        assert_eq!(host.scrollbar.opacity, 1.0);
    }

    #[test]
    fn history_after_a_finished_fade_shows_the_bar() {
        let mut host = host();
        host.scrollbar.note_activity();
        refresh_host(&mut host, 1.0, ScrollbarPolicy::Auto);
        refresh_host(&mut host, 2.0, ScrollbarPolicy::Auto);
        assert_eq!(host.scrollbar.opacity, 0.0);
        assert!(host.scrollbar.active_until.is_infinite());
        host.surface
            .inject_output(b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\n");
        host.render.update();
        assert!(refresh_host(&mut host, 3.0, ScrollbarPolicy::Auto));
        assert_eq!(host.scrollbar.opacity, 1.0);
    }
}
