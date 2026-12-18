//! Hyperlink types and helpers shared by the terminal component.

use term_grid::{CellSample, CursorSample, GridSource};
use term_vt::Modifiers;

use crate::surfaces::HostSurface;

#[derive(Clone, Debug, PartialEq, Eq)]
/// One row's fragment of a link.
pub struct LinkSpan {
    /// Viewport row.
    pub line: usize,
    /// First column of the fragment.
    pub start: usize,
    /// Last column of the fragment, inclusive.
    pub end: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
/// A link under the pointer: its URI and every visible row fragment.
pub struct HoverLink {
    /// Viewport row the pointer is on.
    pub line: usize,
    /// URI to open.
    pub uri: String,
    /// Fragments, ordered by row. A link wrapped across rows is one
    /// entry per row; an OSC 8 link groups fragments sharing its URI.
    pub spans: Vec<LinkSpan>,
}

impl HoverLink {
    /// The fragment on the pointer's row. Resolution always includes it.
    pub fn hovered(&self) -> Option<&LinkSpan> {
        self.spans.iter().find(|span| span.line == self.line)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// What to do with a link click.
pub enum OpenDecision {
    /// Open it directly.
    Open,
    /// Ask before opening it.
    Confirm,
    /// Refuse to open it.
    Refuse,
}

/// Modifier+click opens links. Plain interaction stays available for selection
/// and mouse-reporting applications.
pub fn open_mods(mods: Modifiers) -> bool {
    if cfg!(target_os = "macos") {
        mods.contains(Modifiers::SUPER)
            && !mods.intersects(Modifiers::CTRL | Modifiers::ALT | Modifiers::SHIFT)
    } else {
        mods.contains(Modifiers::CTRL)
            && !mods.intersects(Modifiers::ALT | Modifiers::SHIFT | Modifiers::SUPER)
    }
}

/// Web and mail links open, other schemes ask first. A link with no scheme, a drive letter,
/// or a file on another machine is refused: the opener would read it as a local path.
pub fn open_decision(uri: &str) -> OpenDecision {
    let Some((scheme, rest)) = uri.split_once(':') else {
        return OpenDecision::Refuse;
    };
    let valid = scheme.len() > 1
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !valid {
        return OpenDecision::Refuse;
    }
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" | "mailto" => OpenDecision::Open,
        "file" if !local_file(rest) => OpenDecision::Refuse,
        _ => OpenDecision::Confirm,
    }
}

fn local_file(rest: &str) -> bool {
    let Some(authority) = rest.strip_prefix("//") else {
        return true;
    };
    let host = authority.split('/').next().unwrap_or_default();
    host.is_empty() || host.eq_ignore_ascii_case("localhost") || this_host(host)
}

/// This machine's name, as the OS gives it (possibly fully qualified).
#[cfg(unix)]
pub fn hostname() -> Option<String> {
    let mut name = [0u8; 256];
    // SAFETY: the buffer is writable for its whole length.
    if unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) } != 0 {
        return None;
    }
    let len = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    String::from_utf8(name[..len].to_vec()).ok()
}

/// This machine's name, from the environment on platforms without one.
#[cfg(not(unix))]
pub fn hostname() -> Option<String> {
    std::env::var("COMPUTERNAME").ok()
}

fn this_host(host: &str) -> bool {
    hostname().is_some_and(|name| name.eq_ignore_ascii_case(host))
}

/// Hands a link the user confirmed to the desktop. `Tx::open_url` opens web and mail links
/// and refuses every other scheme.
pub fn open_confirmed(uri: &str) {
    let uri = uri.to_owned();
    std::thread::spawn(move || {
        // `status` over `spawn`: the thread is already detached, and a
        // waited child does not stay in the process table as a zombie.
        let result = if cfg!(target_os = "macos") {
            std::process::Command::new("open").arg(&uri).status()
        } else if cfg!(target_os = "windows") {
            // Not `cmd /C start`: cmd would split the URL at `&`.
            std::process::Command::new("rundll32")
                .args(["url.dll,FileProtocolHandler", &uri])
                .status()
        } else {
            std::process::Command::new("xdg-open").arg(&uri).status()
        };
        if let Err(err) = result {
            eprintln!("open link failed: {err}");
        }
    });
}

/// Resolve a link under a viewport cell. OSC 8 takes precedence.
pub fn resolve(host: &HostSurface, line: usize, col: usize) -> Option<HoverLink> {
    resolve_surface(&host.surface, &host.render, line, col)
}

/// The link at a viewport cell, OSC 8 before plain URLs.
pub fn resolve_surface(
    surface: &term_vt::Surface,
    render: &term_vt::RenderState,
    line: usize,
    col: usize,
) -> Option<HoverLink> {
    if let Some(uri) = render.link_at(line, col) {
        let uri = uri.to_string();
        let mut spans = Vec::new();
        // Fragments above and below, stopping at the first row without
        // the URI: soft-wrapped and app-wrapped links are contiguous.
        let mut above = Vec::new();
        for row in (0..line).rev() {
            match osc8_row_run(render, row, &uri) {
                Some(span) => above.push(span),
                None => break,
            }
        }
        above.reverse();
        spans.extend(above);
        let (start, end) = render.link_run(line, col)?;
        spans.push(LinkSpan { line, start, end });
        for row in line + 1..render.lines() {
            match osc8_row_run(render, row, &uri) {
                Some(span) => spans.push(span),
                None => break,
            }
        }
        return Some(HoverLink { line, uri, spans });
    }
    let (uri, runs) = surface.url_spans_at(u16::try_from(line).ok()?, u16::try_from(col).ok()?)?;
    let spans = runs
        .into_iter()
        .map(|span| LinkSpan {
            line: usize::from(span.line),
            start: usize::from(span.start),
            end: usize::from(span.end),
        })
        .collect();
    Some(HoverLink { line, uri, spans })
}

/// The first contiguous run of `uri` on a row, if the row carries it.
fn osc8_row_run(render: &term_vt::RenderState, line: usize, uri: &str) -> Option<LinkSpan> {
    let mut start = 0;
    while start < render.columns() && render.link_at(line, start) != Some(uri) {
        start += 1;
    }
    if start == render.columns() {
        return None;
    }
    let mut end = start;
    while end + 1 < render.columns() && render.link_at(line, end + 1) == Some(uri) {
        end += 1;
    }
    Some(LinkSpan { line, start, end })
}

/// Underlines the hovered link in the theme's accent.
pub fn tint<S: GridSource>(source: S, hover: Option<&HoverLink>, accent: u32) -> Tint<S> {
    Tint {
        source,
        hover: hover.cloned(),
        accent: solid(accent),
    }
}

/// Grid source that tints the hovered link.
pub struct Tint<S> {
    source: S,
    hover: Option<HoverLink>,
    accent: [u8; 4],
}

impl<S: GridSource> GridSource for Tint<S> {
    fn columns(&self) -> usize {
        self.source.columns()
    }

    fn lines(&self) -> usize {
        self.source.lines()
    }

    fn row_dirty(&self, line: usize) -> bool {
        self.source.row_dirty(line)
    }

    fn cell(&self, line: usize, col: usize) -> CellSample {
        let mut sample = self.source.cell(line, col);
        if let Some(hover) = &self.hover {
            if hover
                .spans
                .iter()
                .any(|span| span.line == line && col >= span.start && col <= span.end)
            {
                sample.underline = true;
                sample.fg = self.accent;
            }
        }
        sample
    }

    fn cursor(&self) -> CursorSample {
        self.source.cursor()
    }

    fn reset_dirty(&mut self) {
        self.source.reset_dirty();
    }
}

fn solid(value: u32) -> [u8; 4] {
    [
        ((value >> 16) & 0x0000_00FF) as u8,
        ((value >> 8) & 0x0000_00FF) as u8,
        (value & 0x0000_00FF) as u8,
        255,
    ]
}
