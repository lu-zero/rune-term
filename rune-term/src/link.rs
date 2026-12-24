//! A local shell on a PTY. The terminal is built without its own PTY, so the
//! shell's output is read here into `inject_output`, and `SurfaceDelegate::output` is
//! written back to it. A shell that outlived the app, adopted from a keeper,
//! is the same over the keeper's master.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

use teletypewriter::Pty;
use term_vt::{Surface, SurfaceDesc, SurfaceId};

use crate::delegate::Shared;

pub(crate) type Winsize = (u16, u16, u16, u16);

/// Where the master lives: the spawned shell, or a keeper-held shell.
enum Core {
    /// The spawned shell. `None` once a hand-over took the master.
    Spawned(Option<Pty>),
    /// A shell a keeper holds. The link's fd is closed on drop.
    Adopted { fd: Option<File>, shell: u32 },
}

pub struct PtyLink {
    core: Core,
    surface: Arc<Surface>,
    input: mpsc::Sender<Vec<u8>>,
    sizes: mpsc::Sender<Winsize>,
    winsize: Winsize,
    /// The reader, stopped before a hand-over.
    stop: Option<ReaderStop>,
}

impl PtyLink {
    #[cfg(test)]
    pub fn spawn(
        surface: Arc<Surface>,
        desc: &SurfaceDesc,
        shared: Arc<Shared>,
    ) -> io::Result<Self> {
        Self::spawn_with_env(surface, desc, shared, Vec::new())
    }

    /// Spawn with extra environment entries, such as a terminal link helper.
    pub fn spawn_with_env(
        surface: Arc<Surface>,
        desc: &SurfaceDesc,
        shared: Arc<Shared>,
        extra: Vec<(String, String)>,
    ) -> io::Result<Self> {
        let mut child_env = env();
        child_env.extend(extra);
        let pty = teletypewriter::create_pty_with_spawn(
            desc.shell.as_deref(),
            desc.args.clone(),
            &desc.working_dir,
            Some(child_env),
            desc.cols,
            desc.rows,
            desc.pixel_width,
            desc.pixel_height,
        )?;
        let fd = *pty.child.id;
        // teletypewriter opens the main side non-blocking for its poll loop.
        // These two threads block on it instead.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK);
        }
        let id = surface.id();
        let reader = dup(fd)?;
        let writer = dup(fd)?;
        let sized = dup(fd)?;
        let stop = reader_thread(reader, Arc::clone(&surface), shared, id)?;
        let (input, queued) = mpsc::channel::<Vec<u8>>();
        writer_thread(writer, id, queued)?;
        let (sizes, pending) = mpsc::channel::<Winsize>();
        size_thread(sized, id, pending)?;
        Ok(Self {
            core: Core::Spawned(Some(pty)),
            surface,
            input,
            sizes,
            winsize: (desc.cols, desc.rows, desc.pixel_width, desc.pixel_height),
            stop: Some(stop),
        })
    }

    /// A shell a keeper holds: `fd` is the master it handed back, `shell` its
    /// pid. The link reads and writes the master; dropping it closes the fd.
    pub(crate) fn adopted(
        surface: Arc<Surface>,
        shared: Arc<Shared>,
        fd: File,
        shell: u32,
        winsize: Winsize,
    ) -> io::Result<Self> {
        let id = surface.id();
        let reader = dup(fd.as_raw_fd())?;
        let writer = dup(fd.as_raw_fd())?;
        let sized = dup(fd.as_raw_fd())?;
        let stop = reader_thread(reader, Arc::clone(&surface), shared, id)?;
        let (input, queued) = mpsc::channel::<Vec<u8>>();
        writer_thread(writer, id, queued)?;
        let (sizes, pending) = mpsc::channel::<Winsize>();
        size_thread(sized, id, pending)?;
        Ok(Self {
            core: Core::Adopted {
                fd: Some(fd),
                shell,
            },
            surface,
            input,
            sizes,
            winsize,
            stop: Some(stop),
        })
    }

    /// Ask the program in front of an adopted shell to redraw. TIOCSWINSZ
    /// raises SIGWINCH only when the size changes, and programs that compare
    /// sizes ignore a bare signal. Widen by one column, then put the original
    /// size back shortly after; leaving the wider size in place would drift
    /// the saved geometry by a column on every reload.
    pub(crate) fn refresh(&self) {
        let fd = match &self.core {
            Core::Spawned(Some(pty)) => *pty.child.id,
            Core::Adopted { fd: Some(fd), .. } => fd.as_raw_fd(),
            _ => return,
        };
        let size @ (cols, rows, width, height) = self.winsize;
        if cols == 0 || rows == 0 {
            return;
        }
        let changed = libc::winsize {
            ws_row: rows,
            ws_col: cols + 1,
            ws_xpixel: width,
            ws_ypixel: height,
        };
        unsafe {
            libc::ioctl(fd, libc::TIOCSWINSZ, &changed);
        }
        let copy = unsafe { libc::dup(fd) };
        if copy >= 0 {
            thread::spawn(move || {
                // Wide enough that a loaded shell's WINCH trap sees the
                // wider size before it goes back.
                thread::sleep(Duration::from_millis(500));
                let file = unsafe { File::from_raw_fd(copy) };
                // A real resize landed meanwhile and already told the
                // program; only the wider nudge is ours to undo.
                if winsize_of(file.as_raw_fd()) == (cols + 1, rows, width, height) {
                    set_winsize(file.as_raw_fd(), size);
                }
            });
        }
    }

    /// Whether the shell has a synchronized frame open.
    pub(crate) fn synchronized_output(&self) -> bool {
        self.surface.synchronized_output()
    }

    /// The grid and viewport to carry to the next instance, before handing
    /// the master over.
    pub(crate) fn snapshot(&self) -> (String, usize) {
        (self.surface.serialize(), self.surface.display_offset())
    }

    /// Stops reading the master: after this no byte reaches the surface from
    /// here, so a snapshot and the keeper's ring see every later one.
    pub(crate) fn stop_reader(&mut self) {
        if let Some(stop) = &mut self.stop {
            stop.stop();
        }
    }

    /// Take the master, so a keeper can hold it: the next instance adopts it.
    pub(crate) fn hand_over(&mut self) -> Option<(File, u32)> {
        match &mut self.core {
            Core::Spawned(slot) => {
                let pty = slot.take()?;
                let master = dup(*pty.child.id).ok()?;
                let shell = u32::try_from(*pty.child.pid).ok()?;
                // The link drops without hanging up: the keeper holds the master.
                std::mem::forget(pty);
                Some((master, shell))
            }
            Core::Adopted { fd, shell } => Some((dup(fd.as_ref()?.as_raw_fd()).ok()?, *shell)),
        }
    }

    pub(crate) fn is_adopted(&self) -> bool {
        matches!(self.core, Core::Adopted { .. })
    }

    /// The program in the foreground, unless it is the shell itself.
    /// The foreground process's cwd on this pty: the local shell's
    /// working directory without needing OSC 7 from it.
    #[cfg(all(unix, not(target_os = "windows")))]
    pub fn cwd(&self) -> Option<String> {
        let (fd, pid) = match &self.core {
            Core::Spawned(Some(pty)) => (*pty.child.id, *pty.child.pid.clone() as u32),
            Core::Adopted {
                fd: Some(fd),
                shell,
            } => (fd.as_raw_fd(), *shell),
            _ => return None,
        };
        teletypewriter::foreground_process_path(fd, pid)
            .ok()
            .map(|path| path.to_string_lossy().into_owned())
    }

    pub fn running(&self) -> Option<String> {
        let (fd, shell) = match &self.core {
            Core::Spawned(Some(pty)) => (*pty.child.id, *pty.child.pid),
            Core::Spawned(None) => return None,
            Core::Adopted {
                fd: Some(fd),
                shell,
            } => (fd.as_raw_fd(), *shell as libc::pid_t),
            Core::Adopted { fd: None, .. } => return None,
        };
        let group = unsafe { libc::tcgetpgrp(fd) };
        let shell_group = unsafe { libc::getpgid(shell as libc::pid_t) };
        if group <= 0 || group == shell as libc::pid_t || group == shell_group {
            return None;
        }
        Some(teletypewriter::foreground_process_name(fd, shell as u32))
            .filter(|name| !name.is_empty() && !crate::closing::is_shell(name))
    }

    pub fn write(&self, bytes: &[u8]) {
        let _ = self.input.send(bytes.to_vec());
    }

    /// The grid has already reflowed; the shell hears of it once resizes settle.
    pub fn resize(&mut self, winsize: Winsize) {
        if winsize == self.winsize {
            return;
        }
        self.winsize = winsize;
        let _ = self.sizes.send(winsize);
    }

    /// Write the current winsize to the pty now rather than after the
    /// resize settle. A handover snapshots the grid at its own dimensions
    /// and the next instance replays the dump into a surface created at
    /// those dimensions, so the pty must agree with the grid, not with
    /// this link's cached copy of it.
    pub(crate) fn flush_size(&self) {
        let fd = match &self.core {
            Core::Spawned(Some(pty)) => *pty.child.id,
            Core::Adopted { fd: Some(fd), .. } => fd.as_raw_fd(),
            _ => return,
        };
        let (cols, rows) = self.surface.grid_dims();
        set_winsize(fd, (cols, rows, self.winsize.2, self.winsize.3));
    }

    /// The grid's dimensions, which a handover dump is written at.
    pub(crate) fn grid_dims(&self) -> (u16, u16) {
        self.surface.grid_dims()
    }
}

impl Drop for PtyLink {
    fn drop(&mut self) {
        match &mut self.core {
            // Dropping the Pty hangs up and reaps the shell.
            Core::Spawned(slot) => drop(slot.take()),
            Core::Adopted { fd, .. } => drop(fd.take()),
        }
    }
}

/// New output can pull a viewport that is in history back to the live row.
fn snap_to_bottom(shared: &Shared, surface: &Surface) {
    if shared.scroll_to_bottom() && surface.display_offset() > 0 {
        surface.scroll_to_bottom();
    }
}

/// The reader's end: ask it to stop, and wait for it.
struct ReaderStop {
    stop: Option<File>,
    handle: Option<thread::JoinHandle<()>>,
}

impl ReaderStop {
    fn stop(&mut self) {
        if let Some(mut stop) = self.stop.take() {
            let _ = stop.write_all(&[1]);
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn reader_thread(
    mut reader: File,
    surface: Arc<Surface>,
    shared: Arc<Shared>,
    id: SurfaceId,
) -> io::Result<ReaderStop> {
    let mut fds = [0i32; 2];
    // SAFETY: fds has room for the two descriptors a pipe makes.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both are fresh descriptors, owned here from now on.
    let (wake, stop) = unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) };
    let handle = thread::Builder::new()
        .name(format!("pty-read-{id}"))
        .spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let mut poll = [
                    libc::pollfd {
                        fd: reader.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: wake.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                // SAFETY: two live descriptors in a pollfd array of two.
                let ready = unsafe { libc::poll(poll.as_mut_ptr(), 2, -1) };
                if ready < 0 {
                    if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                if poll[1].revents != 0 {
                    // Handed over: the keeper reads from here, so no Close.
                    return;
                }
                if poll[0].revents == 0 {
                    continue;
                }
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let chunk = &buf[..n];
                        if let Some((_, url)) = crate::delegate::open_url_request(chunk) {
                            shared.push(crate::delegate::HostEvent::OpenUrl { url });
                        }
                        surface.inject_output(chunk);
                        snap_to_bottom(&shared, &surface);
                        shared.raise(id);
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                    // macOS reports the shell's exit as EIO.
                    Err(_) => break,
                }
            }
            shared.closed(id);
        })?;
    Ok(ReaderStop {
        stop: Some(stop),
        handle: Some(handle),
    })
}

fn writer_thread(
    mut writer: File,
    id: SurfaceId,
    queued: mpsc::Receiver<Vec<u8>>,
) -> io::Result<()> {
    thread::Builder::new()
        .name(format!("pty-write-{id}"))
        .spawn(move || {
            for bytes in queued {
                if writer.write_all(&bytes).is_err() {
                    break;
                }
            }
        })
        .map(|_| ())
}

fn size_thread(sized: File, id: SurfaceId, pending: mpsc::Receiver<Winsize>) -> io::Result<()> {
    thread::Builder::new()
        .name(format!("pty-size-{id}"))
        .spawn(move || {
            while let Ok(first) = pending.recv() {
                set_winsize(sized.as_raw_fd(), settle(&pending, first, RESIZE_SETTLE));
            }
        })
        .map(|_| ())
}

/// A drag resizes on every frame. A shell redraws its line on each SIGWINCH,
/// and one that has not caught up with the reflow redraws over the line above.
const RESIZE_SETTLE: Duration = Duration::from_millis(100);

/// The last size sent before `wait` passes with no other.
fn settle(pending: &mpsc::Receiver<Winsize>, mut size: Winsize, wait: Duration) -> Winsize {
    while let Ok(next) = pending.recv_timeout(wait) {
        size = next;
    }
    size
}

pub(crate) fn winsize_of(fd: libc::c_int) -> Winsize {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    if unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws as *mut _) } == 0 {
        (ws.ws_col, ws.ws_row, ws.ws_xpixel, ws.ws_ypixel)
    } else {
        (0, 0, 0, 0)
    }
}

pub(crate) fn set_winsize(fd: libc::c_int, (cols, rows, width, height): Winsize) {
    let size = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: width,
        ws_ypixel: height,
    };
    unsafe {
        libc::ioctl(fd, libc::TIOCSWINSZ, &size);
    }
}

fn dup(fd: libc::c_int) -> io::Result<File> {
    let copy = unsafe { libc::dup(fd) };
    if copy < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(copy) })
}

/// A GUI host inherits no TERM, or a stale one.
fn env() -> Vec<(String, String)> {
    vec![
        ("TERM".to_owned(), crate::term_name().to_owned()),
        ("COLORTERM".to_owned(), "truecolor".to_owned()),
        // How programs like maki, opencode or Vibe name the terminal they
        // run in; WezTerm, iTerm2, Ghostty and kitty set the same kind of
        // variable. A multiplexer overwrites it for its own panes.
        ("TERM_PROGRAM".to_owned(), "rune-term".to_owned()),
        (
            "TERM_PROGRAM_VERSION".to_owned(),
            env!("CARGO_PKG_VERSION").to_owned(),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn within(secs: u64, mut done: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < deadline {
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn a_shell_at_its_prompt_does_not_count_as_running() {
        let shared = Shared::new();
        let engine = term_vt::Engine::new(shared.delegate());
        let desc = SurfaceDesc {
            shell: Some("/bin/sh".to_owned()),
            args: vec!["-i".to_owned()],
            ..SurfaceDesc::default()
        };
        let surface = Arc::new(engine.create_surface(&desc).expect("create surface"));
        let link = PtyLink::spawn(Arc::clone(&surface), &desc, Arc::clone(&shared))
            .expect("spawn the shell");
        link.write(b"echo ready\n");
        let mut render = term_vt::RenderState::new(&surface);
        assert!(within(5, || {
            render.update();
            (0..render.lines()).any(|line| render.text_row(line).contains("ready"))
        }));
        assert_eq!(
            link.running(),
            None,
            "the shell at its prompt is not a program"
        );

        link.write(b"sleep 5\n");
        assert!(within(5, || link
            .running()
            .as_deref()
            .is_some_and(|name| name.contains("sleep"))));
    }

    #[test]
    fn a_nested_shell_in_its_own_group_does_not_count_as_running() {
        let shared = Shared::new();
        let engine = term_vt::Engine::new(shared.delegate());
        let desc = SurfaceDesc {
            shell: Some("/bin/sh".to_owned()),
            args: vec!["-c".to_owned(), "set -m; /bin/sh -i".to_owned()],
            ..SurfaceDesc::default()
        };
        let surface = Arc::new(engine.create_surface(&desc).expect("create surface"));
        let link = PtyLink::spawn(Arc::clone(&surface), &desc, Arc::clone(&shared))
            .expect("spawn the shells");
        link.write(b"echo nested-ready\n");
        let mut render = term_vt::RenderState::new(&surface);
        assert!(within(5, || {
            render.update();
            (0..render.lines()).any(|line| render.text_row(line).contains("nested-ready"))
        }));
        assert_eq!(
            link.running(),
            None,
            "the nested shell at its prompt is not a program"
        );

        link.write(b"sleep 5\n");
        assert!(
            within(5, || link.running().as_deref() == Some("sleep")),
            "{:?}",
            link.running()
        );
    }

    /// After the stop no byte from the master reaches the surface: the keeper
    /// reads them instead.
    #[test]
    fn a_stopped_reader_takes_no_more_output() {
        let shared = Shared::new();
        let engine = term_vt::Engine::new(shared.delegate());
        let desc = SurfaceDesc {
            shell: Some("/bin/sh".to_owned()),
            cols: 40,
            rows: 12,
            ..SurfaceDesc::default()
        };
        let surface = Arc::new(engine.create_surface(&desc).expect("create surface"));
        let mut link = PtyLink::spawn(Arc::clone(&surface), &desc, shared).expect("spawn");
        let shown = |surface: &term_vt::Surface| {
            let mut render = term_vt::RenderState::new(surface);
            render.update();
            (0..render.lines())
                .map(|line| render.text_row(line))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let wait_for = |needle: &str| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !shown(&surface).contains(needle) {
                assert!(
                    std::time::Instant::now() < deadline,
                    "{needle:?} never reached the surface: {:?}",
                    shown(&surface)
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        link.input
            .send(b"echo $((6*7))\r".to_vec())
            .expect("write");
        wait_for("42");
        link.stop_reader();
        link.input
            .send(b"echo $((6*7+1))\r".to_vec())
            .expect("write");
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(
            !shown(&surface).contains("43"),
            "a stopped reader took output: {:?}",
            shown(&surface)
        );
    }

    #[test]
    fn refresh_changes_the_winsize_before_restoring_it() {
        let path = std::env::temp_dir().join(format!("rune-term-winsize-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let shared = Shared::new();
        let engine = term_vt::Engine::new(shared.delegate());
        let script = format!(
            "trap 'stty size >> {}' WINCH; while true; do sleep 0.1; done",
            path.display()
        );
        let desc = SurfaceDesc {
            shell: Some("/bin/sh".to_owned()),
            args: vec!["-c".to_owned(), script],
            cols: 40,
            rows: 12,
            ..SurfaceDesc::default()
        };
        let surface = Arc::new(engine.create_surface(&desc).expect("create surface"));
        let mut link = PtyLink::spawn(Arc::clone(&surface), &desc, Arc::clone(&shared))
            .expect("spawn the shell");
        std::thread::sleep(std::time::Duration::from_millis(250));
        link.stop_reader();
        let (master, shell) = link.hand_over().expect("hand the master over");
        let winsize = winsize_of(master.as_raw_fd());
        let adopted =
            PtyLink::adopted(surface, shared, master, shell, winsize).expect("the adopted link");
        adopted.refresh();
        assert!(within(5, || {
            std::fs::read_to_string(&path)
                .is_ok_and(|s| s.lines().any(|line| line.trim() == "12 41"))
        }));
        assert!(
            within(5, || {
                std::fs::read_to_string(&path)
                    .is_ok_and(|s| s.lines().rev().any(|line| line.trim() == "12 40"))
            }),
            "the original size comes back"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn output_can_pull_the_view_out_of_scrollback() {
        let shared = Shared::new();
        let engine = term_vt::Engine::new(shared.delegate());
        let surface = Arc::new(
            engine
                .create_surface(&SurfaceDesc {
                    cols: 20,
                    rows: 4,
                    ..SurfaceDesc::default()
                })
                .expect("create surface"),
        );
        surface.inject_output(b"1\r\n2\r\n3\r\n4\r\n5\r\n");
        surface.scroll(2);
        assert!(surface.display_offset() > 0);

        shared.set_scroll_to_bottom(false);
        snap_to_bottom(&shared, &surface);
        assert!(surface.display_offset() > 0, "the default pins the view");

        shared.set_scroll_to_bottom(true);
        snap_to_bottom(&shared, &surface);
        assert_eq!(surface.display_offset(), 0);
    }

    #[test]
    fn an_adopted_link_answers_a_shell_line_through_the_adopted_master() {
        let shared = Shared::new();
        let engine = term_vt::Engine::new(shared.delegate());
        let desc = SurfaceDesc {
            shell: Some("/bin/sh".to_owned()),
            args: vec![
                "-c".to_owned(),
                r#"read line; printf 'got:%s' "$line""#.to_owned(),
            ],
            ..SurfaceDesc::default()
        };
        let surface = Arc::new(engine.create_surface(&desc).expect("create surface"));
        let mut link = PtyLink::spawn(Arc::clone(&surface), &desc, Arc::clone(&shared))
            .expect("spawn the shell");
        link.stop_reader();
        let (master, shell) = link.hand_over().expect("hand the master over");
        assert!(
            link.hand_over().is_none(),
            "a second hand-over finds nothing"
        );
        let winsize = winsize_of(master.as_raw_fd());
        let adopted = PtyLink::adopted(surface.clone(), shared, master, shell, winsize)
            .expect("the adopted link");
        assert!(adopted.is_adopted());
        adopted.write(b"hi\r");
        let mut render = term_vt::RenderState::new(&surface);
        assert!(within(5, || {
            render.update();
            (0..render.lines()).any(|line| render.text_row(line).contains("got:hi"))
        }));
    }
}
