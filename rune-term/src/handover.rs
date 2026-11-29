//! The keeper registry: shells that survive the app, and how the next
//! instance adopts them.
//!
//! A local shell is handed to a `rune-term-keeper` at exit, which holds the
//! master and serves it to the next instance. `adopt_all` scans the registry
//! at startup; `hand_over_fd` spawns the keeper at exit.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use etcetera::BaseStrategy;
use rune_term_keeper::{recv_master, send_fd};

use crate::chrome::PANE_MARK;
use crate::delegate;
use crate::model::Model;

/// One shell a keeper holds: `fd` is the master, `blob` the output it read
/// while waiting for the next instance.
pub(crate) struct Adopted {
    pub(crate) fd: File,
    pub(crate) shell: u32,
    pub(crate) profile: Option<String>,
    /// The tab title and subtitle the shell last showed.
    pub(crate) title: String,
    pub(crate) subtitle: String,
    /// Terminal mode bits, so mouse and scroll control survive the restart.
    pub(crate) mode: u32,
    /// Whether this pane's tab was active when the app handed over.
    pub(crate) active: bool,
    /// The tab's position in the strip when the app handed over.
    pub(crate) index: usize,
    /// The grid the old instance showed, including scrollback.
    pub(crate) scrollback: Vec<u8>,
    /// How far the viewport was scrolled back when the app handed over.
    pub(crate) offset: usize,
    pub(crate) winsize: Winsize,
    pub(crate) blob: Vec<u8>,
}

type Winsize = (u16, u16, u16, u16);

/// How long an adoption waits for the keeper to answer.
const ADOPT_TIMEOUT: Duration = Duration::from_secs(5);

/// The CLI asked for the handover (`--handover` or `rune-term-ctl handover`);
/// default off.
static REQUESTED: AtomicBool = AtomicBool::new(false);

/// Marker the flip writes so the next launch adopts the keepers; a ctl flip
/// sticks across instances.
const HANDOVER_MARKER: &str = "handover.on";

pub(crate) fn set_requested(on: bool) {
    REQUESTED.store(on, Ordering::Relaxed);
    if on {
        if !keeper_found() {
            eprintln!(
                "rune-term: the shell keeper was not found; the handover will not happen at exit"
            );
        }
        if let Some(dir) = keepers_dir() {
            let _ = fs::create_dir_all(&dir);
            let _ = File::create(dir.join(HANDOVER_MARKER));
        }
    }
}

/// Whether the keeper is findable now: a file next to the running tree, or
/// the bare name on PATH.
fn keeper_found() -> bool {
    let exe = keeper_exe();
    if exe.is_file() {
        return true;
    }
    exe.to_str() == Some("rune-term-keeper") && path_has("rune-term-keeper")
}

fn path_has(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(paths.as_os_str()).any(|dir| dir.join(name).is_file())
    })
}

pub(crate) fn requested() -> bool {
    REQUESTED.load(Ordering::Relaxed)
        || keepers_dir().is_some_and(|dir| dir.join(HANDOVER_MARKER).is_file())
}

/// The shells waiting for the next instance.
pub(crate) fn adopt_all(dir: &Path) -> Vec<Adopted> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut socks: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|sock| sock.extension().and_then(|ext| ext.to_str()) == Some("sock"))
        .collect();
    socks.sort();
    socks
        .into_iter()
        .filter_map(|sock| connect_and_adopt(&sock))
        .collect()
}

/// The shells the previous instance handed over, as panes of this one.
pub(crate) fn adopt(model: &mut Model) {
    let Some(dir) = keepers_dir() else {
        return;
    };
    let mut active_shell = None;
    let mut order = Vec::new();
    for ad in adopt_all(&dir) {
        if ad.active {
            active_shell = Some(ad.shell);
        }
        let index = ad.index;
        let shell = ad.shell;
        let profile = ad.profile.clone();
        let title = ad.title.clone();
        let subtitle = ad.subtitle.clone();
        if model.terminal.primary().is_none() {
            let id = delegate::open_adopted(model, PANE_MARK, ad);
            order.push((id, index, shell));
            crate::chrome_view::attach_initial(model, id);
            if let Some(tab) = model.tabs.get_mut(model.active) {
                if let Some(profile) = profile {
                    tab.profile = profile;
                }
                if !title.is_empty() {
                    tab.title = title;
                }
                if !subtitle.is_empty() {
                    tab.status = Some(crate::chrome::TabStatus {
                        subtitle,
                        ..crate::chrome::TabStatus::default()
                    });
                }
                tab.mru = Some(id);
            }
        } else {
            let opened = crate::tabs::open_adopted(model, ad);
            if opened {
                if let Some(tab) = model.tabs.last() {
                    if let Some(surface) = crate::tabs::surface_of(tab) {
                        order.push((surface, index, shell));
                    }
                }
            }
        }
    }
    let active_surface = model
        .tabs
        .get(model.active)
        .and_then(crate::tabs::surface_of);
    model.tabs.sort_by_key(|tab| {
        crate::tabs::surface_of(tab)
            .and_then(|surface| {
                order
                    .iter()
                    .find(|(id, _, _)| *id == surface)
                    .map(|(_, index, _)| *index)
            })
            .unwrap_or(usize::MAX)
    });
    if let Some(index) = active_surface.and_then(|surface| {
        model
            .tabs
            .iter()
            .position(|tab| crate::tabs::surface_of(tab) == Some(surface))
    }) {
        model.active = index;
    }
    let Some(shell) = active_shell else {
        return;
    };
    let active = order
        .iter()
        .find(|(_, _, pane_shell)| *pane_shell == shell)
        .and_then(|(surface, _, _)| {
            model
                .tabs
                .iter()
                .position(|tab| crate::tabs::surface_of(tab) == Some(*surface))
        });
    if let Some(index) = active {
        model.active = index;
        model
            .terminal
            .show(crate::tabs::surface_of(&model.tabs[index]).expect("adopted pane"));
    }
}

/// The longest length-prefixed payload trusted from the keeper, matching
/// its own 64 MiB write cap. A corrupt answer must not become a giant
/// allocation.
const PAYLOAD_CAP: usize = 64 * 1024 * 1024;

/// One length-prefixed payload from the keeper, refused over the cap.
fn read_capped(reader: &mut BufReader<UnixStream>) -> Option<Vec<u8>> {
    let mut len = [0u8; 4];
    reader.read_exact(&mut len).ok()?;
    let n = u32::from_ne_bytes(len) as usize;
    if n > PAYLOAD_CAP {
        return None;
    }
    let mut out = vec![0u8; n];
    reader.read_exact(&mut out).ok()?;
    Some(out)
}

fn connect_and_adopt(sock: &Path) -> Option<Adopted> {
    let stream = UnixStream::connect(sock).ok()?;
    stream.set_read_timeout(Some(ADOPT_TIMEOUT)).ok()?;
    // macOS delivers the fd only if it is queued when recv_master runs; let
    // the keeper's poll accept and send first.
    std::thread::sleep(Duration::from_millis(200));
    let fd = recv_master(stream.as_raw_fd())?;
    // Owned from here, so a failed adoption closes the master instead of
    // leaking it; the keeper's dup keeps the shell alive either way.
    let master = unsafe { File::from_raw_fd(fd) };
    let mut reader = BufReader::new(stream);
    let blob = read_capped(&mut reader)?;
    let scrollback = read_capped(&mut reader)?;
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let shell = line.strip_prefix("shell=")?.trim().parse().ok()?;
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let profile = line
        .strip_prefix("profile=")
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let title = line
        .strip_prefix("title=")
        .map(str::trim_end)
        .map(unescape)
        .unwrap_or_default();
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let subtitle = line
        .strip_prefix("subtitle=")
        .map(str::trim_end)
        .map(unescape)
        .unwrap_or_default();
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mode = line
        .strip_prefix("mode=")
        .map(str::trim)
        .and_then(|value| value.parse().ok())
        .unwrap_or_default();
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let active = line
        .strip_prefix("active=")
        .is_some_and(|value| value.trim() == "1");
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let index = line
        .strip_prefix("index=")
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(usize::MAX);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let offset = line
        .strip_prefix("offset=")
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or_default();
    reader.get_ref().write_all(&[1]).ok()?;
    Some(Adopted {
        fd: master,
        shell,
        profile,
        title,
        subtitle,
        mode,
        active,
        index,
        scrollback,
        offset,
        winsize: crate::link::winsize_of(fd),
        blob,
    })
}

/// Re-enable the modes the program had set before the handover. Mouse and
/// scroll routing depends on these; the replayed bytes alone do not carry them.
pub(crate) fn restore_mode(surface: &term_vt::Surface, mode: u32) {
    const SHOW_CURSOR: u32 = 1 << 0;
    const APP_CURSOR: u32 = 1 << 1;
    const APP_KEYPAD: u32 = 1 << 2;
    const MOUSE_CLICK: u32 = 1 << 3;
    const BRACKETED_PASTE: u32 = 1 << 4;
    const SGR_MOUSE: u32 = 1 << 5;
    const MOUSE_MOTION: u32 = 1 << 6;
    const LINE_WRAP: u32 = 1 << 7;
    const LINE_FEED_NEW_LINE: u32 = 1 << 8;
    const ORIGIN: u32 = 1 << 9;
    const INSERT: u32 = 1 << 10;
    const FOCUS_IN_OUT: u32 = 1 << 11;
    const ALT_SCREEN: u32 = 1 << 12;
    const MOUSE_DRAG: u32 = 1 << 13;
    const UTF8_MOUSE: u32 = 1 << 14;
    const ALTERNATE_SCROLL: u32 = 1 << 15;
    const URGENCY_HINTS: u32 = 1 << 17;
    const GRAPHEME_CLUSTER: u32 = 1 << 24;
    const SIXEL_DISPLAY: u32 = 1 << 28;

    let mut out = String::new();
    let mut set = |bits: u32, sequence: &str| {
        if mode & bits != 0 {
            out.push_str(sequence);
        }
    };
    set(SHOW_CURSOR, "\x1b[?25h");
    set(APP_CURSOR, "\x1b[?1h");
    set(APP_KEYPAD, "\x1b[?66h");
    set(BRACKETED_PASTE, "\x1b[?2004h");
    set(SGR_MOUSE, "\x1b[?1006h");
    set(UTF8_MOUSE, "\x1b[?1015h");
    set(ALTERNATE_SCROLL, "\x1b[?1007h");
    set(LINE_WRAP, "\x1b[?7h");
    set(LINE_FEED_NEW_LINE, "\x1b[20h");
    set(ORIGIN, "\x1b[?6h");
    set(INSERT, "\x1b[4h");
    set(FOCUS_IN_OUT, "\x1b[?1004h");
    set(ALT_SCREEN, "\x1b[?1049h");
    set(URGENCY_HINTS, "\x1b[?1043h");
    set(GRAPHEME_CLUSTER, "\x1b[?2027h");
    set(SIXEL_DISPLAY, "\x1b[?80h");
    // Mouse protocols are mutually exclusive; keep the most informative one.
    set(MOUSE_CLICK, "\x1b[?1000h");
    set(MOUSE_DRAG, "\x1b[?1002h");
    set(MOUSE_MOTION, "\x1b[?1003h");
    // Kitty keyboard flags are one `CSI = flags u`, not DECSET pairs.
    let kitty = (mode >> 18) & 0b1_1111;
    if kitty != 0 {
        out.push_str(&format!("\x1b[={kitty}u"));
    }
    if !out.is_empty() {
        surface.inject_output(out.as_bytes());
    }
}

/// Spawn the keeper for `master` at exit: the keeper holds the master while no
/// rune-term runs, and the next instance adopts it from the registry.
/// Keep line-based protocol values safe when a title or status spans lines.
fn escape(value: &str) -> String {
    value
        .replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

pub(crate) fn unescape(value: &str) -> String {
    value
        .replace("%0D", "\r")
        .replace("%0A", "\n")
        .replace("%25", "%")
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn hand_over_fd(
    master: File,
    shell: u32,
    profile: Option<String>,
    title: String,
    subtitle: String,
    mode: u32,
    active: bool,
    index: usize,
    scrollback: &[u8],
    offset: usize,
    dir: &Path,
) {
    if fs::create_dir_all(dir).is_err() {
        eprintln!(
            "rune-term: cannot create the keepers directory {}",
            dir.display()
        );
        return;
    }
    let sock = dir.join(format!("{shell}.sock"));
    let _ = fs::remove_file(&sock);
    let Some((sender, keeper_stdin)) = socketpair() else {
        return;
    };
    let mut sender = unsafe { UnixStream::from_raw_fd(sender) };
    if send_fd(sender.as_raw_fd(), master.as_raw_fd()).is_err() {
        return;
    }
    let mut command = Command::new(keeper_exe());
    command
        .arg("--socket")
        .arg(&sock)
        .arg("--shell")
        .arg(shell.to_string());
    if let Some(profile) = &profile {
        command.arg("--profile").arg(profile);
    }
    command.arg("--title").arg(escape(&title));
    command.arg("--subtitle").arg(escape(&subtitle));
    command.arg("--mode").arg(mode.to_string());
    if active {
        command.arg("--active");
    }
    command.arg("--index").arg(index.to_string());
    command
        .stdin(Stdio::from(unsafe { OwnedFd::from_raw_fd(keeper_stdin) }))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Err(err) = command.spawn() {
        eprintln!("rune-term: cannot start the shell keeper: {err}");
        return;
    }
    // The keeper reads the grid from stdin. Writing before it starts would
    // fill the socket buffer and hang fast exit on a large scrollback.
    let _ = sender.write_all(&(scrollback.len() as u32).to_ne_bytes());
    let _ = sender.write_all(scrollback);
    let _ = sender.write_all(&(offset as u32).to_ne_bytes());
    drop(sender);
}

/// The keepers directory: the user's runtime dir if it has one, else state.
pub(crate) fn keepers_dir() -> Option<PathBuf> {
    let xdg = etcetera::base_strategy::Xdg::new().ok()?;
    Some(
        xdg.runtime_dir()
            .or_else(|| xdg.state_dir())?
            .join("rune-term")
            .join("keepers"),
    )
}

fn socketpair() -> Option<(RawFd, RawFd)> {
    let mut fds = [0 as libc::c_int; 2];
    if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) } < 0 {
        return None;
    }
    Some((fds[0], fds[1]))
}

/// The sibling `rune-term-keeper`, next to the running `rune-term`; a test
/// binary walks up to `target/debug`.
fn keeper_exe() -> PathBuf {
    if let Some(path) = std::env::var_os("CARGO_BIN_EXE_rune-term-keeper") {
        return PathBuf::from(path);
    }
    let mut dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    while let Some(dir_path) = dir {
        let path = dir_path.join("rune-term-keeper");
        if path.is_file() {
            return path;
        }
        dir = dir_path.parent().map(Path::to_path_buf);
    }
    PathBuf::from("rune-term-keeper")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn within<T>(secs: u64, mut done: impl FnMut() -> Option<T>) -> Option<T> {
        let deadline = std::time::Instant::now() + Duration::from_secs(secs);
        while std::time::Instant::now() < deadline {
            if let Some(value) = done() {
                return Some(value);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }

    #[test]
    fn a_large_scrollback_does_not_block_hand_over() {
        let dir = std::env::temp_dir().join(format!("rune-term-large-grid-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let shared = delegate::Shared::new();
        let engine = term_vt::Engine::new(shared.delegate());
        let desc = term_vt::SurfaceDesc {
            shell: Some("/bin/sh".to_owned()),
            ..term_vt::SurfaceDesc::default()
        };
        let surface = std::sync::Arc::new(engine.create_surface(&desc).expect("create surface"));
        let mut link = crate::link::PtyLink::spawn(
            std::sync::Arc::clone(&surface),
            &desc,
            std::sync::Arc::clone(&shared),
        )
        .expect("spawn the shell");
        for line in 0..10_000 {
            surface.inject_output(format!("line-{line:05}-{}\r\n", "x".repeat(40)).as_bytes());
        }
        let (grid, offset) = link.snapshot();
        assert!(
            grid.len() > 64 * 1024,
            "the payload exceeds a socket buffer"
        );
        let (master, shell) = link.hand_over().expect("hand the master over");
        hand_over_fd(
            master,
            shell,
            None,
            String::new(),
            String::new(),
            0,
            false,
            0,
            grid.as_bytes(),
            offset,
            &dir,
        );
        let adopted = within(5, || adopt_all(&dir).pop());
        assert!(adopted.is_some(), "the keeper answered with a large grid");
    }

    #[test]
    fn restore_mode_reinstates_mouse_and_scroll_control() {
        let shared = delegate::Shared::new();
        let engine = term_vt::Engine::new(shared.delegate());
        let surface = engine
            .create_surface(&term_vt::SurfaceDesc::default())
            .expect("create surface");
        let want = (1 << 3) | (1 << 4) | (1 << 5) | (1 << 15) | (1 << 18);
        restore_mode(&surface, want);
        assert_eq!(
            surface.full_mode() & want,
            want,
            "mouse, SGR, alternate-scroll and kitty modes came back"
        );
    }

    #[test]
    fn the_keeper_hands_the_master_back_for_adoption() {
        let dir = std::env::temp_dir().join(format!("rune-term-keepers-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let shared = delegate::Shared::new();
        let engine = term_vt::Engine::new(shared.delegate());
        let desc = term_vt::SurfaceDesc {
            shell: Some("/bin/sh".to_owned()),
            args: vec![
                "-c".to_owned(),
                r#"read line; printf 'got:%s' "$line""#.to_owned(),
            ],
            ..term_vt::SurfaceDesc::default()
        };
        let surface = std::sync::Arc::new(engine.create_surface(&desc).expect("create surface"));
        let mut link = crate::link::PtyLink::spawn(
            std::sync::Arc::clone(&surface),
            &desc,
            std::sync::Arc::clone(&shared),
        )
        .expect("spawn the shell");
        for line in 0..30 {
            surface.inject_output(format!("line-{line:02}\r\n").as_bytes());
        }
        surface.scroll(10);
        let (grid, offset) = link.snapshot();
        let (master, shell) = link.hand_over().expect("hand the master over");
        hand_over_fd(
            master,
            shell,
            None,
            "OC | Salvage\ncodebase".to_owned(),
            "working · opencode".to_owned(),
            1 << 3 | 1 << 5,
            true,
            0,
            grid.as_bytes(),
            offset,
            &dir,
        );
        let Some(mut adopted) = within(5, || adopt_all(&dir).pop()) else {
            panic!("the keeper never answered");
        };
        assert_eq!(adopted.shell, shell);
        assert_eq!(adopted.title, "OC | Salvage\ncodebase");
        assert_eq!(adopted.subtitle, "working · opencode");
        assert_eq!(adopted.mode, 1 << 3 | 1 << 5);
        assert!(adopted.active);
        assert_eq!(adopted.index, 0);
        assert_eq!(adopted.offset, offset);
        assert!(
            String::from_utf8_lossy(&adopted.scrollback).contains("line-00"),
            "the keeper carried the old grid"
        );
        let restored = engine
            .create_surface(&term_vt::SurfaceDesc {
                cols: desc.cols,
                rows: desc.rows,
                ..term_vt::SurfaceDesc::default()
            })
            .expect("restore surface");
        restored.inject_output(&adopted.scrollback);
        restored.scroll(adopted.offset as i32);
        assert!(
            restored.display_offset().abs_diff(offset) <= 1,
            "the viewport came back"
        );
        let mut render = term_vt::RenderState::new(&restored);
        render.update();
        assert!(
            (0..render.lines()).any(|line| render.text_row(line).contains("line-00")),
            "the first scrollback line is reachable after replay"
        );
        adopted
            .fd
            .write_all(b"hi\r")
            .expect("write the adopted master");
        surface.scroll_to_bottom();
        let mut render = term_vt::RenderState::new(&surface);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            render.update();
            if (0..render.lines()).any(|line| render.text_row(line).contains("got:hi")) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the shell never answered"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
