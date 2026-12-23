//! Reset Pane, from the pane menu: wipe the visible grid and make the
//! program repaint, so a garbled pane recovers without a restart.

use term_vt::SurfaceId;

use crate::model::Model;

/// Default rendition, home, erase below. ED 2 would scroll the old screen
/// into history; ED 0 from home wipes in place. The cursor stays home so the
/// repainted prompt lands at the top, as iTerm2's user reset and `clear` do;
/// the program reasserts its position on the SIGWINCH nudge below.
const WIPE: &[u8] = b"\x1b[0m\x1b[H\x1b[J";

/// Wipe the pane and ask its program to repaint. The surface comes from the
/// caller, resolved the way the input path resolves marks (the single-pane
/// view wires the SHOWN_PANE sentinel, not a leaf mark). A session pane goes
/// through its multiplexer instead: the session repaints the program and
/// recaptures the pane, whose redraw erases the mirror itself.
pub(crate) fn pane(model: &mut Model, surface: SurfaceId) -> bool {
    if let Some((index, pane)) = crate::mux::pane_of(model, surface) {
        crate::mux::reset_pane(model, index, pane);
        return true;
    }
    let Some(host) = model.terminal.get(surface) else {
        return false;
    };
    host.surface.inject_output(WIPE);
    host.surface.scroll_to_bottom();
    // inject_output does not wake: raise the surface so the wipe is drawn.
    model.shared.raise(surface);
    #[cfg(feature = "pty")]
    model.shared.refresh_link(surface);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model() -> Model {
        let mut model = crate::model::init();
        crate::delegate::setup(&mut model, std::sync::Arc::new(|| {}));
        model
    }

    /// The wipe erases the visible grid in place: ED 2 would have scrolled
    /// the screen into history, and the view returns to the live bottom.
    #[test]
    fn the_wipe_clears_the_grid_without_pushing_history() {
        let mut model = model();
        let surface = model.terminal.focus_primary().unwrap().surface.id();
        let mut bytes = Vec::new();
        for line in 0..30 {
            bytes.extend_from_slice(format!("line{line}\r\n").as_bytes());
        }
        {
            let host = model.terminal.get(surface).unwrap();
            host.surface.inject_output(&bytes);
            host.surface.scroll(2);
        }
        let (history, offset) = {
            let host = model.terminal.get(surface).unwrap();
            (host.surface.history_size(), host.surface.display_offset())
        };
        assert!(history > 0, "no scrollback to preserve");
        assert!(offset > 0, "the view did not scroll up");
        assert!(pane(&mut model, surface));
        let host = model.terminal.get(surface).unwrap();
        assert_eq!(
            host.surface.history_size(),
            history,
            "the wipe pushed history"
        );
        assert_eq!(
            host.surface.display_offset(),
            0,
            "the view stayed scrolled up"
        );
        let dump = host.surface.serialize();
        assert!(dump.contains("line0"), "history was lost: {dump:?}");
        assert!(
            !dump.contains("line29"),
            "the screen was not wiped: {dump:?}"
        );
        assert!(
            dump.ends_with("\u{1b}[1;1H"),
            "the cursor did not go home: {dump:?}"
        );
    }
}
