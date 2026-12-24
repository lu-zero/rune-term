//! The shell keeper. Rune-term starts one at exit to own a shell's master
//! while no rune-term runs; the next instance connects to adopt it.
//!
//! Usage: `rune-term-keeper --socket PATH --shell PID [--profile NAME]`
//!
//! The master arrives on standard input as ancillary data
//! ([`rune_term_keeper::recv_master`]). The keeper binds the socket the next
//! instance scans, holds the master open, reads the output into a ring, and
//! on the connection serves the master and the ring back.

use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use libc::{poll, pollfd, POLLERR, POLLHUP, POLLIN};
use rune_term_keeper::{recv_master, send_fd};

/// The most output the keeper holds for an adoption that comes back late.
const RING: usize = 1024 * 1024;
/// The poll timeout while nobody is connected.
const POLL_MS: i32 = 500;
/// How long serving the master waits for the adoption's ack.
const ACK_TIMEOUT: Duration = Duration::from_secs(3);

fn main() {
    let socket = PathBuf::from(arg("--socket").expect("--socket PATH"));
    let shell = arg("--shell")
        .and_then(|value| value.parse().ok())
        .expect("--shell PID");
    let profile = arg("--profile");
    let title = arg("--title").unwrap_or_default();
    // The tab status as JSON (older rune-term sent plain text).
    let subtitle = arg("--subtitle").unwrap_or_default();
    let mode = arg("--mode")
        .and_then(|value| value.parse().ok())
        .unwrap_or_default();
    let active = std::env::args().any(|arg| arg == "--active");
    let index = arg("--index")
        .and_then(|value| value.parse().ok())
        .unwrap_or(usize::MAX);
    let window = arg("--window")
        .and_then(|value| value.parse().ok())
        .unwrap_or_default();
    let leaf = arg("--leaf")
        .and_then(|value| value.parse().ok())
        .unwrap_or_default();
    let tree = arg("--tree").unwrap_or_default();
    // The dimensions the handed-over dump was written at, when the app
    // sent them; an older app sends none.
    let cols = arg("--cols")
        .and_then(|value| value.parse().ok())
        .unwrap_or_default();
    let rows = arg("--rows")
        .and_then(|value| value.parse().ok())
        .unwrap_or_default();
    let master =
        unsafe { File::from_raw_fd(recv_master(0).expect("the master on standard input")) };
    let (scrollback, offset) = read_grid();
    if let Err(err) = serve(
        &socket,
        master,
        shell,
        profile,
        title,
        subtitle,
        mode,
        active,
        index,
        window,
        leaf,
        &tree,
        cols,
        rows,
        &scrollback,
        offset,
    ) {
        eprintln!("rune-term-keeper: {err}");
    }
}

/// The old grid arrives after the master, length-prefixed on standard input.
/// An older rune-term sends none, so EOF means an empty grid.
fn read_grid() -> (Vec<u8>, usize) {
    const LIMIT: usize = 64 * 1024 * 1024;
    let mut stdin = std::io::stdin().lock();
    let mut len = [0u8; 4];
    if stdin.read_exact(&mut len).is_err() {
        return (Vec::new(), 0);
    }
    let len = u32::from_ne_bytes(len) as usize;
    if len > LIMIT {
        // Past the cap the grid is refused; drain it and its offset anyway,
        // or the offset read below would eat grid bytes and go wrong.
        let _ = std::io::copy(&mut stdin.by_ref().take(len as u64), &mut std::io::sink());
        let mut raw = [0u8; 4];
        let _ = stdin.read_exact(&mut raw);
        return (Vec::new(), 0);
    }
    let mut scrollback = vec![0u8; len];
    if stdin.read_exact(&mut scrollback).is_err() {
        return (Vec::new(), 0);
    }
    let mut raw = [0u8; 4];
    let offset = stdin
        .read_exact(&mut raw)
        .map(|_| u32::from_ne_bytes(raw) as usize)
        .unwrap_or_default();
    (scrollback, offset)
}

fn arg(name: &str) -> Option<String> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == name {
            return args.next();
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn serve(
    socket: &Path,
    master: File,
    shell: u32,
    profile: Option<String>,
    title: String,
    subtitle: String,
    mode: u32,
    active: bool,
    index: usize,
    window: usize,
    leaf: u32,
    tree: &str,
    cols: u16,
    rows: u16,
    scrollback: &[u8],
    offset: usize,
) -> std::io::Result<()> {
    if let Some(dir) = socket.parent() {
        fs::create_dir_all(dir)?;
    }
    let _ = fs::remove_file(socket);
    let listener = UnixListener::bind(socket)?;
    // The socket hands the master to whoever connects; the state-dir fallback
    // is world-traversable, unlike XDG_RUNTIME_DIR.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(socket, fs::Permissions::from_mode(0o600));
    }
    // The master is read on a thread of its own: a read that blocks with no
    // data behind it (another reader took what poll reported) must not stop
    // the accept loop, or an adoption times out and the kept tabs are lost.
    let ring = Arc::new(Mutex::new(Ring {
        buf: Vec::with_capacity(RING),
        overflowed: false,
    }));
    let shell_gone = Arc::new(AtomicBool::new(false));
    let serving = Arc::new(AtomicBool::new(false));
    // A pipe wakes the reader when serving starts or ends: while a connection
    // is served the keeper must not read the master, so the output an
    // adoption triggers (a SIGWINCH redraw, say) reaches the adopter's own
    // reader instead of being swallowed into the ring.
    let mut wake_fds = [0i32; 2];
    if unsafe { libc::pipe(wake_fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let (wake_read, mut wake_write) = unsafe {
        (
            File::from_raw_fd(wake_fds[0]),
            File::from_raw_fd(wake_fds[1]),
        )
    };
    {
        let ring = Arc::clone(&ring);
        let shell_gone = Arc::clone(&shell_gone);
        let serving = Arc::clone(&serving);
        // This copy stays open so serve_connection can send its fd; the
        // reader thread reads from its own duplicate of the description.
        let reader = master.try_clone()?;
        thread::spawn(move || read_master(reader, ring, shell_gone, serving, wake_read));
    }
    let mut fds = [pollfd {
        fd: listener.as_raw_fd(),
        events: POLLIN,
        revents: 0,
    }];
    loop {
        if unsafe { poll(fds.as_mut_ptr(), fds.len() as _, POLL_MS) } < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        // The shell is gone: nothing to hold.
        if shell_gone.load(Ordering::SeqCst) {
            break;
        }
        if fds[0].revents & (POLLIN | POLLERR) != 0 {
            if let Ok((mut stream, _)) = listener.accept() {
                serving.store(true, Ordering::SeqCst);
                let _ = wake_write.write_all(&[1]);
                let acked = serve_connection(
                    &mut stream,
                    &master,
                    &ring,
                    shell,
                    &profile,
                    &title,
                    &subtitle,
                    mode,
                    active,
                    index,
                    window,
                    leaf,
                    tree,
                    cols,
                    rows,
                    scrollback,
                    offset,
                );
                // Only an adoption that acked has the master; otherwise the
                // shell is still ours and the next instance may adopt it.
                if acked {
                    break;
                }
                serving.store(false, Ordering::SeqCst);
                let _ = wake_write.write_all(&[1]);
            }
        }
    }
    let _ = fs::remove_file(socket);
    Ok(())
}

/// The output the shell produced while nobody read the master. Once the ring
/// overflows its tail starts mid-stream, so it is not replayed at all (the
/// adopter's repaint nudge is the recovery) and later output is dropped.
struct Ring {
    buf: Vec<u8>,
    overflowed: bool,
}

/// Read the master until the shell goes, pausing while a connection is
/// served. The accept loop never waits on this thread.
fn read_master(
    mut master: File,
    ring: Arc<Mutex<Ring>>,
    shell_gone: Arc<AtomicBool>,
    serving: Arc<AtomicBool>,
    mut wake: File,
) {
    let mut buf = [0u8; 8 * 1024];
    let mut woke = [0u8; 64];
    loop {
        let mut fds = [
            pollfd {
                fd: master.as_raw_fd(),
                events: POLLIN,
                revents: 0,
            },
            pollfd {
                fd: wake.as_raw_fd(),
                events: POLLIN,
                revents: 0,
            },
        ];
        if unsafe { poll(fds.as_mut_ptr(), fds.len() as _, -1) } < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if fds[1].revents != 0 {
            // The write end closed with the accept loop: nothing left to do.
            if matches!(wake.read(&mut woke), Ok(0) | Err(_)) {
                break;
            }
        }
        if fds[0].revents & (POLLIN | POLLHUP | POLLERR) == 0 || serving.load(Ordering::SeqCst) {
            continue;
        }
        match master.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let mut ring = ring.lock().expect("ring");
                if !ring.overflowed {
                    ring.buf.extend_from_slice(&buf[..n]);
                    if ring.buf.len() > RING {
                        ring.overflowed = true;
                        ring.buf.clear();
                    }
                }
            }
        }
    }
    shell_gone.store(true, Ordering::SeqCst);
}

/// Serve the master to one adopter: the master, the ring, the shell and its
/// profile, then wait for the adoption's ack so the next writer is sure the
/// master moved. False when it never came, so the keeper keeps serving.
#[allow(clippy::too_many_arguments)]
fn serve_connection(
    stream: &mut UnixStream,
    master: &File,
    ring: &Mutex<Ring>,
    shell: u32,
    profile: &Option<String>,
    title: &str,
    subtitle: &str,
    mode: u32,
    active: bool,
    index: usize,
    window: usize,
    leaf: u32,
    tree: &str,
    cols: u16,
    rows: u16,
    scrollback: &[u8],
    offset: usize,
) -> bool {
    if send_fd(stream.as_raw_fd(), master.as_raw_fd()).is_err() {
        return false;
    }
    // Snapshot under the lock, then write unlocked: a slow adopter must not
    // stop the reader thread appending to the ring.
    let captured = ring.lock().expect("ring").buf.clone();
    let _ = stream.write_all(&(captured.len() as u32).to_ne_bytes());
    let _ = stream.write_all(&captured);
    let _ = stream.write_all(&(scrollback.len() as u32).to_ne_bytes());
    let _ = stream.write_all(scrollback);
    // The dump's dimensions travel as fields, so an adopter replays at the
    // width the dump was written at rather than at the pty's winsize.
    let mut fields = format!(
        "shell={shell}\nprofile={}\ntitle={title}\nsubtitle={subtitle}\nmode={mode}\nactive={}\nindex={index}\nwindow={window}\noffset={offset}\nleaf={leaf}\ntree={tree}\n",
        profile.clone().unwrap_or_default(),
        u8::from(active)
    );
    if cols > 0 && rows > 0 {
        fields.push_str(&format!("cols={cols}\nrows={rows}\n"));
    }
    fields.push('\n');
    let _ = stream.write_all(fields.as_bytes());
    let _ = stream.set_read_timeout(Some(ACK_TIMEOUT));
    let mut ack = [0u8; 1];
    stream.read_exact(&mut ack).is_ok()
}
