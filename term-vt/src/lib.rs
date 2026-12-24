//! Terminal state and host transport, extracted from Rio's `librio`.
//! The C ABI stays in Rio; key events come from `term-input`.
//! Copyright (c) 2022-present Raphael Amorim. MIT licensed; see
//! `THIRD-PARTY-NOTICES.md`.

mod render_state;

pub mod paste;

pub use render_state::{ImageLayer, ImagePlacement, ImageProtocol, RenderState, ViewportSelection};
/// What a host that draws Glyph Protocol glyphs needs: the registry's
/// entries, their placement (§8.5), and the `glyf` and `vg` decoders.
#[cfg(feature = "graphics")]
pub use rio_graphics::{
    glyph::{glyf_decode, glyph_registry},
    glyph_layout, glyph_vector,
};
pub use rio_vt::ansi::glyph_protocol::GlyphFormat;
pub use rio_vt::clipboard::ClipboardType;
pub use rio_vt::config::colors::term::TermColors;
pub use rio_vt::config::colors::{AnsiColor, ColorRgb, NamedColor};
pub use rio_vt::crosswords::grid::row::Row;
pub use rio_vt::crosswords::pos::Column;
pub use rio_vt::crosswords::square::{Extras, Square};
pub use rio_vt::crosswords::style::{Style, StyleFlags};
pub use rio_vt::event::{
    BlockedKind, ClipboardRead, ProgramResume, ProgramState, ProgramStatus, ProgramStatusEvent,
};
pub use rio_vt::grapheme_lut::cluster_width;
pub use rio_vt::selection::SelectionRange;
pub use term_input::{
    EncodeContext, Key, KeyAction, KeyEvent, Keypad, KittyFlags, Modifiers, NamedKey,
};

pub use rio_vt::ansi::CursorShape;
pub use rio_vt::crosswords::pos::Side;
use rio_vt::crosswords::pos::{Column as PosColumn, Line, Pos};
use rio_vt::crosswords::{Crosswords, Mode};
use rio_vt::event::sync::TerminalLock;
#[cfg(feature = "pty")]
use rio_vt::event::Msg;
#[cfg(feature = "pty")]
use rio_vt::event::WindowSize;
use rio_vt::event::{EventListener, RioEvent, WindowId};
#[cfg(feature = "pty")]
use rio_vt::performer::Machine;
use rio_vt::selection::{Selection, SelectionType};
use std::borrow::Cow;
use std::error::Error;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
#[cfg(feature = "pty")]
use std::sync::Mutex;
#[cfg(all(feature = "pty", target_os = "windows"))]
use teletypewriter::create_pty;
#[cfg(all(feature = "pty", not(target_os = "windows")))]
use teletypewriter::create_pty_with_spawn;

/// Identity of a surface within an [`Engine`].
pub type SurfaceId = usize;

/// Granularity of a terminal selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionKind {
    /// Character-by-character selection.
    Simple,
    /// Select a whole word.
    Word,
    /// Select a whole line.
    Line,
    /// Select a rectangle of cells.
    Block,
}

impl SelectionKind {
    fn to_type(self) -> SelectionType {
        match self {
            SelectionKind::Simple => SelectionType::Simple,
            SelectionKind::Word => SelectionType::Semantic,
            SelectionKind::Line => SelectionType::Lines,
            SelectionKind::Block => SelectionType::Block,
        }
    }
}

struct GridSize {
    rows: usize,
    cols: usize,
    cell_width: f32,
    cell_height: f32,
}

impl GridSize {
    /// Cell metrics come from the host's pixel size; graphics protocols
    /// (kitty image placements) need them to map pixels onto cells, so a
    /// zero pixel size would silently drop every placement.
    fn new(cols: usize, rows: usize, pixel_width: u16, pixel_height: u16) -> Self {
        let cell = |pixels: u16, cells: usize| {
            if pixels == 0 || cells == 0 {
                0.
            } else {
                pixels as f32 / cells as f32
            }
        };
        Self {
            rows,
            cols,
            cell_width: cell(pixel_width, cols),
            cell_height: cell(pixel_height, rows),
        }
    }
}

impl rio_vt::crosswords::grid::Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }

    fn square_width(&self) -> f32 {
        self.cell_width
    }

    fn square_height(&self) -> f32 {
        self.cell_height
    }
}

/// Terminal facts the host must react to.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// OSC title, with an optional subtitle.
    SetTitle {
        /// Window title.
        title: String,
        /// Subtitle, when the program sent one.
        subtitle: Option<String>,
    },
    /// OSC bell.
    RingBell,
    /// OSC 9 or OSC 777 desktop notification, with the title and body.
    Notification {
        /// Notification title, empty for a bare OSC 9 body.
        title: String,
        /// Notification body.
        body: String,
    },
    /// The cursor's blink mode changed.
    CursorBlinkingChange,
    /// OSC 9;4 progress (ConEmu numbering): 0 remove, 1 set, 2 error,
    /// 3 indeterminate, 4 paused. `value` is 0-100 where the state
    /// carries one.
    Progress {
        /// Progress state code.
        state: u8,
        /// Completion percentage when the state carries one.
        value: u8,
    },
    /// OSC 7501 program status: a validated report, or a lifecycle event
    /// (new prompt, full reset) after which the embedder must drop
    /// records. Records themselves live in the embedder.
    ProgramStatus(ProgramStatusEvent),
    /// OSC 7577 program resume: the command to reopen this program's
    /// session in a fresh pane, or `clear` to drop the embedder's record.
    ProgramResume(ProgramResume),
    /// A shell command finished (OSC 133 `D` after a `C`). `exit_status`
    /// is `None` when the shell sent none; `duration` runs from the
    /// start of the command's output.
    CommandFinished {
        /// Exit code the shell reported.
        exit_status: Option<i32>,
        /// Time from the command's output to its end.
        duration: std::time::Duration,
    },
}

/// `Send + Sync` everywhere threads exist. On wasm there is one thread and
/// delegates hold JS callbacks (which are `!Send`), so the bound relaxes to
/// nothing rather than forcing unsafe impls on the embedder.
#[cfg(not(target_arch = "wasm32"))]
pub trait MaybeSendSync: Send + Sync {}
#[cfg(not(target_arch = "wasm32"))]
impl<T: Send + Sync> MaybeSendSync for T {}
#[cfg(target_arch = "wasm32")]
pub trait MaybeSendSync {}
#[cfg(target_arch = "wasm32")]
impl<T> MaybeSendSync for T {}

/// Host callbacks for one surface.
pub trait SurfaceDelegate: MaybeSendSync + 'static {
    /// The surface changed, and a [`RenderState::update`] would show it.
    ///
    /// It may not be repeated for later output until the next `update` of
    /// the surface. A host that keeps its own "needs render" flag clears it
    /// before calling `update`, not after: a wakeup that lands between the
    /// update and the clear would otherwise be lost, and with it the output
    /// that follows.
    ///
    /// Called with the surface's terminal locked, on the reader thread
    /// or from inside any surface call that changes what is shown, such as
    /// [`Surface::inject_output`], [`Surface::resize`] or [`Surface::scroll`].
    /// Only flag or schedule work here; calling back into the surface
    /// deadlocks.
    fn wakeup(&self, surface: SurfaceId);
    /// Receive a terminal action for this surface.
    fn action(&self, _surface: SurfaceId, _action: Action) {}
    /// Receive OSC 52 clipboard text for this surface.
    fn clipboard_write(&self, _surface: SurfaceId, _kind: ClipboardType, _text: String) {}
    /// A program's kitty clipboard read (OSC 5522), after a paste event.
    fn clipboard_read(&self, _surface: SurfaceId, _read: ClipboardRead) {}
    /// The terminal session for this surface ended.
    fn close_surface(&self, _surface: SurfaceId) {}
    /// Whether this delegate acts on `Action::ProgramStatus` (OSC 7501).
    /// Read once per surface at creation. While false, the terminal
    /// leaves the support query unanswered, so programs don't report to
    /// a terminal that ignores them, and no program-status actions are
    /// sent.
    fn handles_program_status(&self) -> bool {
        false
    }
    /// The Glyph Protocol payload formats this delegate draws. Read once
    /// per surface at creation. Programs are offered exactly these, and
    /// what they register is read with [`RenderState::glyph_version`]
    /// and [`Surface::glyph`]. None by default, which leaves the
    /// protocol off: a program probing for it gets no answer, as from a
    /// terminal without it. Needs the `graphics` feature, which stores
    /// registrations.
    fn glyph_formats(&self) -> &'static [GlyphFormat] {
        &[]
    }
    /// A program asked what draws `cp` (Glyph Protocol `q`). Only called
    /// for a delegate that draws some format, and like [`Self::wakeup`]
    /// with the terminal locked, so the only surface call allowed here is
    /// [`Surface::glyph_query_reply`]. Answer with it once per query, in
    /// order: right here, or later from any thread when looking the
    /// codepoint up in the fonts is slow. Replies the terminal makes
    /// after the query wait for that answer, so the program gets them in
    /// the order it asked; a query never answered holds them forever.
    fn glyph_query(&self, _surface: SurfaceId, _cp: u32) {}
    /// Bytes the terminal wants delivered to the child process. Only called
    /// on non-`pty` builds, where the host owns the transport (a WebSocket
    /// to a real shell, an in-page demo interpreter, ...); with a PTY the
    /// bytes go straight to it and this never fires. Called with the
    /// terminal locked, or from inside [`Surface::glyph_query_reply`]
    /// while it keeps the replies in order, so only hand the bytes on
    /// here; calling back into the surface deadlocks.
    fn output(&self, _surface: SurfaceId, _bytes: &[u8]) {}
}

/// The pixels of the sixel/iTerm2 images on screen, by image key. The
/// terminal hands new pixels to its renderer once, through its upload
/// queues; here that renderer is the host, so the surface keeps them
/// (kitty images stay in the terminal's own store) until the terminal
/// says an image's last placement is gone. The listener applies each
/// queue as it arrives, and every render state of the surface reads it.
pub(crate) struct InlineImageStore {
    images: std::sync::Mutex<rustc_hash::FxHashMap<u64, Arc<rio_graphics::GraphicData>>>,
    /// Baseline for image change stamps (Instants aren't representable
    /// over the C ABI; nanoseconds relative to this are). One per
    /// surface, so all of its render states give an image the same
    /// stamp.
    epoch: rio_vt::time::Instant,
}

impl Default for InlineImageStore {
    fn default() -> Self {
        Self {
            images: std::sync::Mutex::default(),
            epoch: rio_vt::time::Instant::now(),
        }
    }
}

impl InlineImageStore {
    /// Every write is one insert or remove, so a thread that panicked
    /// while holding the lock left the map whole: a poisoned lock is
    /// taken all the same rather than taking a PTY thread down.
    pub(crate) fn lock(
        &self,
    ) -> std::sync::MutexGuard<'_, rustc_hash::FxHashMap<u64, Arc<rio_graphics::GraphicData>>> {
        self.images
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn epoch(&self) -> rio_vt::time::Instant {
        self.epoch
    }
}

pub(crate) type InlineImages = Arc<InlineImageStore>;

/// What goes to the terminal behind a glyph query the host has yet to
/// answer, in request order. The front is always a query.
#[cfg(feature = "graphics")]
enum Held {
    Query(u32),
    Reply(Cow<'static, [u8]>),
}

#[cfg(feature = "graphics")]
type HeldReplies = Arc<std::sync::Mutex<std::collections::VecDeque<Held>>>;

#[derive(Clone)]
pub(crate) struct Listener {
    surface_id: SurfaceId,
    delegate: Arc<dyn SurfaceDelegate>,
    inline_images: InlineImages,
    /// The delegate answers glyph queries: it draws some format.
    #[cfg(feature = "graphics")]
    glyph_queries: bool,
    #[cfg(feature = "graphics")]
    held: HeldReplies,
    #[cfg(feature = "pty")]
    pty_writer: Arc<Mutex<Option<corcovado::channel::Sender<Msg>>>>,
    /// The surface's, shared with its reply sink: a mux pane's answers stay
    /// with the multiplexer.
    answers_off: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Listener {
    fn dispatch(&self, event: RioEvent) {
        match event {
            RioEvent::TerminalDamaged(_) | RioEvent::Render | RioEvent::RenderRoute(_) => {
                self.delegate.wakeup(self.surface_id);
            }
            RioEvent::Title(_, title) => {
                self.delegate.action(
                    self.surface_id,
                    Action::SetTitle {
                        title,
                        subtitle: None,
                    },
                );
            }
            RioEvent::TitleWithSubtitle(title, subtitle) => {
                self.delegate.action(
                    self.surface_id,
                    Action::SetTitle {
                        title,
                        subtitle: Some(subtitle),
                    },
                );
            }
            RioEvent::Bell(_) => {
                self.delegate.action(self.surface_id, Action::RingBell);
            }
            RioEvent::DesktopNotification { title, body } => {
                self.delegate
                    .action(self.surface_id, Action::Notification { title, body });
            }
            RioEvent::CursorBlinkingChange | RioEvent::CursorBlinkingChangeOnRoute(_) => {
                self.delegate
                    .action(self.surface_id, Action::CursorBlinkingChange);
            }
            RioEvent::ClipboardStore(kind, text) => {
                self.delegate.clipboard_write(self.surface_id, kind, text);
            }
            RioEvent::ClipboardRead(_, read) => {
                self.delegate.clipboard_read(self.surface_id, read);
            }
            // A reply the terminal routed through here, behind a query
            // only the owner answers; passed back as an answer so the
            // terminal knows when it has every one of them.
            RioEvent::PtyWrite(_, text) => {
                self.pass_back(Cow::Owned(text.into_bytes()));
            }
            #[cfg(feature = "graphics")]
            RioEvent::GlyphProtocolQuery { cp, .. } if self.glyph_queries => {
                self.held.lock().unwrap().push_back(Held::Query(cp));
                self.delegate.glyph_query(self.surface_id, cp);
            }
            // Not answered here. The terminal is told the query is
            // settled, so the replies behind it take the direct path.
            RioEvent::ColorRequest(..)
            | RioEvent::TextAreaSizeRequest(..)
            | RioEvent::ClipboardLoad(..)
            | RioEvent::GlyphProtocolQuery { .. }
            | RioEvent::GlyphProtocolGraphemeQuery { .. } => {
                self.pass_back(Cow::Borrowed(&[]));
            }
            // Delivered under the terminal lock, from the parser, so the
            // state is current and this orders with `Surface::set_focus`,
            // which also writes under the lock.
            RioEvent::FocusReport(_, focused) => {
                self.write_to_child(Cow::Borrowed(
                    rio_vt::crosswords::focus_report(focused).as_bytes(),
                ));
            }
            RioEvent::CloseTerminal(_) | RioEvent::Exit => {
                self.delegate.close_surface(self.surface_id);
            }
            RioEvent::ProgressReport(report) => {
                use rio_vt::event::ProgressState;
                let state = match report.state {
                    ProgressState::Remove => 0,
                    ProgressState::Set => 1,
                    ProgressState::Error => 2,
                    ProgressState::Indeterminate => 3,
                    ProgressState::Pause => 4,
                };
                self.delegate.action(
                    self.surface_id,
                    Action::Progress {
                        state,
                        value: report.progress.unwrap_or(0),
                    },
                );
            }
            RioEvent::ProgramStatus(event) => {
                self.delegate
                    .action(self.surface_id, Action::ProgramStatus(event));
            }
            RioEvent::ProgramResume(record) => {
                self.delegate
                    .action(self.surface_id, Action::ProgramResume(record));
            }
            RioEvent::UpdateGraphics { queues, .. } => {
                render_state::apply_graphics_updates(&self.inline_images, queues);
                self.delegate.wakeup(self.surface_id);
            }
            RioEvent::CommandFinished {
                exit_status,
                duration,
                ..
            } => {
                self.delegate.action(
                    self.surface_id,
                    Action::CommandFinished {
                        exit_status,
                        duration,
                    },
                );
            }
            _ => {}
        }
    }
}

impl Listener {
    /// Bytes the terminal wants the child to see: the PTY on `pty` builds,
    /// the delegate otherwise.
    fn write_to_child(&self, bytes: Cow<'static, [u8]>) {
        #[cfg(feature = "pty")]
        if let Some(channel) = self.pty_writer.lock().unwrap().as_ref() {
            let _ = channel.send(Msg::Input(bytes));
        }
        #[cfg(not(feature = "pty"))]
        self.delegate.output(self.surface_id, &bytes);
    }

    /// A query from the program that this embedding does not answer.
    /// An answer, a decline (no bytes) or a routed reply going back to
    /// the terminal: the PTY's writer settles one fenced item with it
    /// on `pty` builds, the delegate gets the bytes otherwise.
    fn pass_back(&self, bytes: Cow<'static, [u8]>) {
        #[cfg(feature = "graphics")]
        {
            let mut held = self.held.lock().unwrap();
            if !held.is_empty() {
                held.push_back(Held::Reply(bytes));
                return;
            }
            self.deliver(bytes);
        }
        #[cfg(not(feature = "graphics"))]
        self.deliver(bytes);
    }

    /// Hand one answer or reply to the terminal, now. Callers hold
    /// `held`, so a reply can't overtake one held behind a query.
    fn deliver(&self, bytes: Cow<'static, [u8]>) {
        // The multiplexer answered already, on either build.
        if self.answers_off.load(Ordering::Relaxed) {
            return;
        }
        #[cfg(feature = "pty")]
        if let Some(channel) = self.pty_writer.lock().unwrap().as_ref() {
            let _ = channel.send(Msg::Reply(bytes));
        }
        #[cfg(not(feature = "pty"))]
        if !bytes.is_empty() {
            self.delegate.output(self.surface_id, &bytes);
        }
    }
}

impl EventListener for Listener {
    fn send_event(&self, event: RioEvent, _id: WindowId) {
        self.dispatch(event);
    }

    fn send_event_with_high_priority(&self, event: RioEvent, _id: WindowId) {
        self.dispatch(event);
    }
}

/// How to create a surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// One row's fragment of a plain-text URL match, viewport coordinates.
pub struct UrlSpan {
    /// Viewport row.
    pub line: u16,
    /// First column of the fragment.
    pub start: u16,
    /// Last column of the fragment, inclusive.
    pub end: u16,
}

#[derive(Debug, Clone)]
pub struct SurfaceDesc {
    /// Shell program, or the platform default.
    pub shell: Option<String>,
    /// Arguments passed to the shell.
    pub args: Vec<String>,
    /// Starting directory.
    pub working_dir: Option<String>,
    /// Initial grid columns.
    pub cols: u16,
    /// Initial grid rows.
    pub rows: u16,
    /// Initial winsize width.
    pub pixel_width: u16,
    /// Initial winsize height.
    pub pixel_height: u16,
    /// Lines of history to keep.
    pub scrollback: usize,
}

impl Default for SurfaceDesc {
    fn default() -> Self {
        Self {
            shell: None,
            args: Vec::new(),
            working_dir: None,
            cols: 80,
            rows: 24,
            pixel_width: 720,
            pixel_height: 432,
            scrollback: 10_000,
        }
    }
}

/// Creates surfaces and shares their delegate.
pub struct Engine {
    delegate: Arc<dyn SurfaceDelegate>,
    next_surface_id: AtomicUsize,
}

impl Engine {
    /// Create an engine that numbers surfaces from one.
    pub fn new(delegate: Arc<dyn SurfaceDelegate>) -> Self {
        Self {
            delegate,
            next_surface_id: AtomicUsize::new(1),
        }
    }

    /// A surface running the shell `desc` names, or the user's login
    /// shell, on a new pty. Without the `pty` feature the host carries
    /// the bytes instead, and `desc`'s shell, args and working_dir are
    /// unused.
    pub fn create_surface(
        &self,
        desc: &SurfaceDesc,
    ) -> Result<Surface, Box<dyn Error + Send + Sync>> {
        #[cfg(feature = "pty")]
        return Surface::new(self, desc, spawn_pty(desc)?);
        #[cfg(not(feature = "pty"))]
        Surface::new(self, desc)
    }

    /// A surface over a pty master the host already holds, instead of a
    /// spawned shell, like foot's `--pty`. `desc`'s shell, args and
    /// working_dir are unused. Nothing of ours runs on it, so nothing is
    /// signaled or reaped and [`Surface::child_pid`] is 0, and the
    /// surface ends when the other side closes: once no process holds
    /// the slave, which on Linux includes one that has never been
    /// opened. Anything but a pty master is refused. The descriptor is
    /// made nonblocking, which a duplicate the host keeps shares, and
    /// closed on failure.
    #[cfg(all(feature = "pty", not(target_os = "windows")))]
    pub fn adopt_surface(
        &self,
        desc: &SurfaceDesc,
        main: std::os::fd::OwnedFd,
    ) -> Result<Surface, Box<dyn Error + Send + Sync>> {
        let pty = teletypewriter::create_pty_from_fd(
            main,
            desc.cols,
            desc.rows,
            desc.pixel_width,
            desc.pixel_height,
        )?;
        Surface::new(self, desc, pty)
    }
}

/// Translate the terminal's kitty keyboard flags into the encoder's own set.
fn kitty_flags(modes: rio_vt::ansi::KeyboardModes) -> KittyFlags {
    use rio_vt::ansi::KeyboardModes;
    let mut flags = KittyFlags::empty();
    if modes.contains(KeyboardModes::DISAMBIGUATE_ESC_CODES) {
        flags |= KittyFlags::DISAMBIGUATE;
    }
    if modes.contains(KeyboardModes::REPORT_EVENT_TYPES) {
        flags |= KittyFlags::REPORT_EVENT_TYPES;
    }
    if modes.contains(KeyboardModes::REPORT_ALL_KEYS_AS_ESC) {
        flags |= KittyFlags::REPORT_ALL_AS_ESC;
    }
    if modes.contains(KeyboardModes::REPORT_ALTERNATE_KEYS) {
        flags |= KittyFlags::REPORT_ALTERNATE_KEYS;
    }
    if modes.contains(KeyboardModes::REPORT_ASSOCIATED_TEXT) {
        flags |= KittyFlags::REPORT_ASSOCIATED_TEXT;
    }
    flags
}

/// Scheme-prefixed URL pattern for plain-text link detection. The engine
/// is regex-automata (no lookbehind), so trailing prose punctuation is
/// trimmed afterwards by `trailing_url_punctuation`.
const URL_REGEX: &str = "(?:https://|http://|mailto:|ftp://|file:|ssh://|ssh:|git://|tel:|magnet:|ipfs://|ipns://|gemini://|gopher://|news:)[^\u{0000}-\u{001F}\u{007F}-\u{009F}<>\"\\s{|}\\^⟨⟩`]+";

/// How many trailing characters of a URL match are prose punctuation
/// rather than URL: `.,;:!?'"` always, and a closing paren/bracket only
/// when its opener is not part of the match.
fn trailing_url_punctuation(text: &str) -> usize {
    let mut len = text.len();
    let mut trimmed = 0;
    while let Some(c) = text[..len].chars().last() {
        let cut = match c {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' => true,
            ')' => text[..len].matches('(').count() < text[..len].matches(')').count(),
            ']' => text[..len].matches('[').count() < text[..len].matches(']').count(),
            _ => false,
        };
        if !cut {
            break;
        }
        len -= c.len_utf8();
        trimmed += 1;
    }
    trimmed
}

/// One terminal surface and its transport.
pub struct Surface {
    id: SurfaceId,
    /// The terminal's glyph registry, when the delegate draws glyphs;
    /// see [`Surface::glyph`].
    #[cfg(feature = "graphics")]
    glyphs: Option<rio_graphics::glyph::glyph_registry::GlyphRegistry>,
    /// Delivers the glyph query answers and the replies held behind them.
    #[cfg(feature = "graphics")]
    replies: Listener,
    alt_is_meta: std::sync::atomic::AtomicBool,
    legacy_ctrl: std::sync::atomic::AtomicBool,
    /// The terminal's own answers stay here: a multiplexer owns this pane's
    /// terminal and has already answered the program.
    answers_off: std::sync::Arc<std::sync::atomic::AtomicBool>,
    terminal: Arc<TerminalLock<Crosswords<Listener>>>,
    /// Compiled URL detector, built on first hover. Hit-testing runs per
    /// pointer event, so the four lazy DFAs must not be rebuilt each time.
    url_regex: std::sync::Mutex<Option<rio_vt::crosswords::search::RegexSearch>>,
    /// VT parser for host-injected output. Persistent so escape sequences
    /// split across `inject_output` calls resume mid-sequence instead of
    /// mis-parsing (and so its sync buffer is allocated once, not per
    /// write).
    processor: std::sync::Mutex<Option<rio_vt::performer::handler::Processor>>,
    /// Sixel/iTerm2 pixels for the render states to read.
    inline_images: InlineImages,
    /// Whether the host breaks shaping runs at the cursor cell; read by
    /// the render states to mark the rows a cursor move reshapes.
    cursor_shaping_break: Arc<std::sync::atomic::AtomicBool>,
    /// Non-pty transport: `write` hands the bytes to the delegate instead
    /// of a PTY channel.
    #[cfg(not(feature = "pty"))]
    delegate: Arc<dyn SurfaceDelegate>,
    #[cfg(feature = "pty")]
    channel: corcovado::channel::Sender<Msg>,
    #[cfg(feature = "pty")]
    shell_pid: u32,
    #[cfg(all(feature = "pty", not(target_os = "windows")))]
    main_fd: std::os::fd::RawFd,
    #[cfg(all(feature = "pty", not(target_os = "windows")))]
    child_terminator: teletypewriter::ChildTerminator,
    #[cfg(feature = "pty")]
    _io_thread: std::thread::JoinHandle<(
        Machine<teletypewriter::Pty, Listener>,
        rio_vt::performer::State,
    )>,
}

/// Encode one mouse report. SGR (`CSI < b ; x ; y M`) when the program
/// asked for it, else the original X10 form, whose coordinates are
/// offset by 32 and cannot exceed 223 without the UTF-8 extension.
fn mouse_report(button: u8, col: u16, row: u16, pressed: bool, sgr: bool, utf8: bool) -> Vec<u8> {
    let x = col.saturating_add(1);
    let y = row.saturating_add(1);
    if sgr {
        // SGR keeps the real button and marks a release with lowercase `m`.
        let end = if pressed { 'M' } else { 'm' };
        return format!("\x1b[<{button};{x};{y}{end}").into_bytes();
    }
    // The X10/normal form has no release code: the button field collapses to
    // 3, but the modifier/motion bits (bit 3 and up) are kept, matching xterm.
    let encoded = if pressed { button } else { button | 3 };
    let mut out = vec![0x1b, b'[', b'M', 32u8.saturating_add(encoded)];
    for value in [x, y] {
        if utf8 && value >= 95 {
            // Two-byte UTF-8 for the extended range.
            let encoded = char::from_u32(32 + value as u32).unwrap_or('\u{20}');
            let mut buffer = [0u8; 4];
            out.extend_from_slice(encoded.encode_utf8(&mut buffer).as_bytes());
        } else {
            out.push(32u8.saturating_add(value.min(223) as u8));
        }
    }
    out
}

/// A pty with the shell `desc` names, or the user's login shell.
#[cfg(feature = "pty")]
fn spawn_pty(desc: &SurfaceDesc) -> std::io::Result<teletypewriter::Pty> {
    // No shell in the descriptor means "whatever the user's default is",
    // which teletypewriter resolves (and starts as a login shell).
    let shell = desc.shell.as_deref();

    // The child inherits the host process's environment, which for GUI
    // hosts has no TERM at all (or a stale one). Resolve it the way rio
    // does: prefer rio's terminfo when it's installed, else fall back to
    // the universally known xterm-256color so local prompts and remote
    // ssh sessions both keep working.
    #[cfg(not(target_os = "windows"))]
    {
        let terminfo = match (
            teletypewriter::terminfo_exists("xterm-rio"),
            teletypewriter::terminfo_exists("rio"),
        ) {
            (true, _) => "xterm-rio",
            (false, true) => "rio",
            (false, false) => "xterm-256color",
        };
        let env = vec![
            ("TERM".to_string(), terminfo.to_string()),
            ("COLORTERM".to_string(), "truecolor".to_string()),
        ];
        create_pty_with_spawn(
            shell,
            desc.args.clone(),
            &desc.working_dir,
            Some(env),
            desc.cols,
            desc.rows,
            desc.pixel_width,
            desc.pixel_height,
        )
    }

    #[cfg(target_os = "windows")]
    create_pty(
        shell,
        desc.args.clone(),
        &desc.working_dir,
        None,
        desc.cols,
        desc.rows,
    )
}

/// The escape that turns each mode a program may leave set back on, in replay
/// order. Keyed by `Mode`, never a raw bit position, so an upstream reorder
/// follows the names instead of silently replaying another mode. The mouse
/// protocols come last, most informative last.
const MODE_REPLAY: &[(Mode, &str)] = &[
    (Mode::SHOW_CURSOR, "\x1b[?25h"),
    (Mode::APP_CURSOR, "\x1b[?1h"),
    (Mode::APP_KEYPAD, "\x1b="),
    (Mode::BRACKETED_PASTE, "\x1b[?2004h"),
    (Mode::ALTERNATE_SCROLL, "\x1b[?1007h"),
    (Mode::LINE_WRAP, "\x1b[?7h"),
    (Mode::LINE_FEED_NEW_LINE, "\x1b[20h"),
    (Mode::ORIGIN, "\x1b[?6h"),
    (Mode::INSERT, "\x1b[4h"),
    (Mode::FOCUS_IN_OUT, "\x1b[?1004h"),
    (Mode::ALT_SCREEN, "\x1b[?1049h"),
    (Mode::URGENCY_HINTS, "\x1b[?1042h"),
    (Mode::GRAPHEME_CLUSTER, "\x1b[?2027h"),
    (Mode::SIXEL_DISPLAY, "\x1b[?80h"),
];

/// Modes a fresh surface already has on, with the sequence that turns one
/// off: a program that had turned it off must not get it back.
const MODE_RESET: &[(Mode, &str)] = &[
    (Mode::SHOW_CURSOR, "\x1b[?25l"),
    (Mode::LINE_WRAP, "\x1b[?7l"),
    (Mode::ALTERNATE_SCROLL, "\x1b[?1007l"),
    (Mode::URGENCY_HINTS, "\x1b[?1042l"),
];

/// Mouse tracking is exclusive, the most informative first.
const MOUSE_REPLAY: &[(Mode, &str)] = &[
    (Mode::MOUSE_MOTION, "\x1b[?1003h"),
    (Mode::MOUSE_DRAG, "\x1b[?1002h"),
    (Mode::MOUSE_REPORT_CLICK, "\x1b[?1000h"),
    (Mode::MOUSE_REPORT_X10, "\x1b[?9h"),
];

/// The kitty keyboard flags `mode` carries. `Mode` mirrors `KeyboardModes`
/// bit for bit but not at a fixed position, so each is matched by name.
fn mode_kitty_flags(mode: Mode) -> u8 {
    use rio_vt::ansi::KeyboardModes;
    let mut flags = KeyboardModes::NO_MODE;
    for (flag, bit) in [
        (
            KeyboardModes::DISAMBIGUATE_ESC_CODES,
            Mode::DISAMBIGUATE_ESC_CODES,
        ),
        (KeyboardModes::REPORT_EVENT_TYPES, Mode::REPORT_EVENT_TYPES),
        (
            KeyboardModes::REPORT_ALTERNATE_KEYS,
            Mode::REPORT_ALTERNATE_KEYS,
        ),
        (
            KeyboardModes::REPORT_ALL_KEYS_AS_ESC,
            Mode::REPORT_ALL_KEYS_AS_ESC,
        ),
        (
            KeyboardModes::REPORT_ASSOCIATED_TEXT,
            Mode::REPORT_ASSOCIATED_TEXT,
        ),
    ] {
        if mode.contains(bit) {
            flags |= flag;
        }
    }
    flags.bits()
}

/// Appends `grid`'s history and screen rows to `out`, from its first row
/// with content to its last, styles and links included.
fn dump_grid(
    grid: &rio_vt::crosswords::grid::Grid<Square>,
    history: i32,
    rows: i32,
    cursor_row: i32,
    out: &mut String,
) {
    use rio_vt::crosswords::grid::{Dimensions, GridSquare};
    use rio_vt::crosswords::square::{CellFlags, Wide};

    let cols = grid.columns();
    out.push_str("\x1b[0m");
    let mut style = Style::default();
    let mut link: Option<String> = None;

    // The first row with content, over the whole grid: blank rows before it
    // are nothing to restore, so the replay starts at the first line that
    // has something.
    let first = (-history..rows).find(|&line| {
        let row = &grid[Line(line)];
        (0..cols).any(|col| !row[PosColumn(col)].is_empty())
    });

    // Trailing all-empty screen rows are dropped only when the replay can
    // still place the rows that remain. With history content above, the
    // replay counts newlines from the top, so each dropped row would shift
    // the content up by one and pull history rows onto the screen (a cleared
    // screen would replay its pre-clear rows): the dump then writes down to
    // the bottom row. Without history content the rows land where they are
    // written, so trailing blanks are safe to drop - never the row the
    // cursor rests on, which the final CUP places against the written rows.
    let mut last = rows - 1;
    if first.is_none_or(|first| first >= 0) {
        'trim: while last > -history && last > cursor_row {
            let row = &grid[Line(last)];
            for col in 0..cols {
                if !row[PosColumn(col)].is_empty() {
                    break 'trim;
                }
            }
            last -= 1;
        }
    }
    let first = first.unwrap_or(last);
    // A screen whose content starts below the top is written from its own
    // row, or the replay would shift it up. With history above it, the rows
    // are written in order and scroll in as they did.
    if first > 0 {
        out.push_str(&format!("\x1b[{};1H", first + 1));
    }
    for line in first..=last {
        let row = &grid[Line(line)];
        let wrapped = row[PosColumn(cols - 1)]
            .cell_flags()
            .contains(CellFlags::WRAPLINE);

        // Within a row, drop the trailing run of default empty cells
        // (unless the row wraps, where every cell is content).
        let mut end = cols;
        if !wrapped {
            while end > 0 {
                if !row[PosColumn(end - 1)].is_empty() {
                    break;
                }
                end -= 1;
            }
        }

        for col in 0..end {
            let square = row[PosColumn(col)];
            match square.wide() {
                Wide::Spacer | Wide::LeadingSpacer => continue,
                _ => {}
            }

            let cell_style = grid.style_of(&square);
            if cell_style != style {
                rio_vt::crosswords::formatter::write_sgr(out, &cell_style);
                style = cell_style;
            }

            let cell_link = square
                .extras_id_checked()
                .and_then(|id| grid.extras_table.get(id))
                .and_then(|extras| extras.hyperlink.as_ref())
                .map(|h| h.uri().to_string());
            if cell_link != link {
                match &cell_link {
                    Some(uri) => {
                        out.push_str("\x1b]8;;");
                        out.push_str(uri);
                        out.push_str("\x1b\\");
                    }
                    None => out.push_str("\x1b]8;;\x1b\\"),
                }
                link = cell_link;
            }

            let c = square.c();
            // A tab stop is stored as '\t' and is a blank in its column, not a
            // tab for the replay to re-expand.
            out.push(if c == '\0' || c == '\t' { ' ' } else { c });
            for z in row.marks.get(col) {
                out.push(*z);
            }
        }

        if !wrapped && line < last {
            out.push_str("\r\n");
        }
    }

    if link.is_some() {
        out.push_str("\x1b]8;;\x1b\\");
    }
    out.push_str("\x1b[0m");
}

impl Surface {
    /// A surface over `pty`, which this crate reads and writes on its own
    /// threads: [`Engine::create_surface`] spawns it and
    /// [`Engine::adopt_surface`] wraps the host's. Without the `pty`
    /// feature the host carries the bytes: it feeds the program's output
    /// with [`Surface::inject_output`] and gets the terminal's through
    /// [`SurfaceDelegate::output`].
    fn new(
        engine: &Engine,
        desc: &SurfaceDesc,
        #[cfg(feature = "pty")] pty: teletypewriter::Pty,
    ) -> Result<Surface, Box<dyn Error + Send + Sync>> {
        let id = engine.next_surface_id.fetch_add(1, Ordering::SeqCst);
        #[cfg(feature = "pty")]
        let pty_writer = Arc::new(Mutex::new(None));
        let answers_off = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let inline_images = InlineImages::default();
        // Without `graphics` nothing stores a registration to draw.
        let glyph_formats = if cfg!(feature = "graphics") {
            engine.delegate.glyph_formats()
        } else {
            &[]
        };
        let listener = Listener {
            surface_id: id,
            delegate: engine.delegate.clone(),
            inline_images: inline_images.clone(),
            #[cfg(feature = "graphics")]
            glyph_queries: !glyph_formats.is_empty(),
            #[cfg(feature = "graphics")]
            held: HeldReplies::default(),
            #[cfg(feature = "pty")]
            pty_writer: pty_writer.clone(),
            answers_off: answers_off.clone(),
        };
        #[cfg(feature = "graphics")]
        let replies = listener.clone();

        let mut terminal = Crosswords::new(
            GridSize::new(
                desc.cols as usize,
                desc.rows as usize,
                desc.pixel_width,
                desc.pixel_height,
            ),
            CursorShape::Block,
            listener.clone(),
            WindowId::from(id as u64),
            id,
            desc.scrollback,
        );
        terminal.set_program_status_enabled(engine.delegate.handles_program_status());
        terminal.set_glyph_formats(glyph_formats);
        // Made now so the surface holds it; a full reset empties it in
        // place.
        #[cfg(feature = "graphics")]
        let glyphs = (!glyph_formats.is_empty()).then(|| {
            terminal
                .glyph_registry
                .get_or_insert_with(Default::default)
                .clone()
        });
        // On wasm the delegate (and so the whole graph) is single-threaded
        // by design; Arc stays because the pty build shares it with the IO
        // thread and the API is one type on every target.
        #[allow(clippy::arc_with_non_send_sync)]
        let terminal = Arc::new(TerminalLock::new(terminal));

        #[cfg(not(feature = "pty"))]
        {
            Ok(Surface {
                id,
                #[cfg(feature = "graphics")]
                glyphs,
                #[cfg(feature = "graphics")]
                replies,
                // Terminals default alt to meta; the host may override it.
                alt_is_meta: std::sync::atomic::AtomicBool::new(true),
                legacy_ctrl: std::sync::atomic::AtomicBool::new(false),
                answers_off: answers_off.clone(),
                terminal,
                url_regex: std::sync::Mutex::new(None),
                processor: std::sync::Mutex::new(None),
                inline_images,
                cursor_shaping_break: Arc::new(std::sync::atomic::AtomicBool::new(true)),
                delegate: engine.delegate.clone(),
            })
        }

        #[cfg(feature = "pty")]
        {
            #[cfg(not(target_os = "windows"))]
            let shell_pid = *pty.child.pid.clone() as u32;
            #[cfg(target_os = "windows")]
            let shell_pid = pty.child_watcher().pid().map(|pid| pid.get()).unwrap_or(0);
            #[cfg(not(target_os = "windows"))]
            let main_fd = *pty.child.id;
            #[cfg(not(target_os = "windows"))]
            let child_terminator = pty.child.terminator();

            let machine = Machine::new(
                Arc::clone(&terminal),
                pty,
                listener,
                WindowId::from(id as u64),
                id,
            )
            .map_err(|err| std::io::Error::other(err.to_string()))?;
            let channel = machine.channel();
            *pty_writer.lock().unwrap() = Some(channel.clone());
            // Answer queries the parser can answer itself straight onto
            // the PTY's channel, from the parse thread: a program that
            // queries DA and exits before reading must not leave the
            // reply in the queue for the shell to echo.
            let sink_answers_off = answers_off.clone();
            terminal.set_reply_sink(Some(rio_vt::crosswords::ReplySink(Box::new(
                move |text| {
                    if sink_answers_off.load(Ordering::Relaxed) {
                        return;
                    }
                    let _ = channel.send(Msg::Reply(text.into_bytes().into()));
                },
            ))));
            let io_thread = machine.spawn();

            Ok(Surface {
                id,
                #[cfg(feature = "graphics")]
                glyphs,
                #[cfg(feature = "graphics")]
                replies,
                // Terminals default alt to meta; the host may override it.
                alt_is_meta: std::sync::atomic::AtomicBool::new(true),
                legacy_ctrl: std::sync::atomic::AtomicBool::new(false),
                answers_off: answers_off.clone(),
                terminal,
                url_regex: std::sync::Mutex::new(None),
                processor: std::sync::Mutex::new(None),
                inline_images,
                cursor_shaping_break: Arc::new(std::sync::atomic::AtomicBool::new(true)),
                channel,
                shell_pid,
                #[cfg(not(target_os = "windows"))]
                main_fd,
                #[cfg(not(target_os = "windows"))]
                child_terminator,
                _io_thread: io_thread,
            })
        }
    }

    /// This surface's id.
    pub fn id(&self) -> SurfaceId {
        self.id
    }

    /// Send bytes to the child as terminal input.
    pub fn write<B: Into<Cow<'static, [u8]>>>(&self, bytes: B) {
        self.fix_scroll();
        self.send(bytes);
    }

    /// Input snaps the view back to the live screen and drops any selection,
    /// the scroll-to-bottom / clear-on-typing convention. Answers get it too,
    /// so a reply never misses on a scrolled view, but the bytes it is called
    /// for are the caller's to send.
    fn fix_scroll(&self) {
        use rio_vt::crosswords::grid::Scroll;
        let mut term = self.terminal.lock();
        if term.display_offset() != 0 {
            term.scroll_display(Scroll::Bottom);
        }
        if term.selection.is_some() {
            term.selection = None;
        }
    }

    /// The Glyph Protocol registration a cell was printed with, by the
    /// version [`RenderState::glyph_version`] gives for it. A cell keeps
    /// that registration (spec §6.3): registering or clearing the
    /// codepoint again changes only text printed afterwards, and doesn't
    /// damage the screen. A version always means the same glyph, so it
    /// can key a raster cache; versions are unique within one surface.
    /// `None` without a delegate that draws glyphs, or once no cell
    /// shows the registration any more. This reads the registry under
    /// its lock and clones the entry, so look a version up once and
    /// cache what it draws, not once per cell and frame.
    #[cfg(feature = "graphics")]
    pub fn glyph(
        &self,
        version: u32,
    ) -> Option<rio_graphics::glyph::glyph_registry::RegisteredGlyph> {
        self.glyphs.as_ref()?.get_version(version)
    }

    /// Answer the oldest unanswered [`SurfaceDelegate::glyph_query`]:
    /// `system` says whether the host's fonts cover its codepoint, and
    /// whether a program registered it is filled in here. The replies
    /// the terminal made after the query follow it. Returns `false`, and
    /// sends nothing, when no query is waiting.
    #[cfg(feature = "graphics")]
    pub fn glyph_query_reply(&self, system: bool) -> bool {
        use rio_vt::ansi::glyph_protocol::{format_query_response, QueryStatus};
        let Some(glyphs) = &self.glyphs else {
            return false;
        };
        let mut held = self.replies.held.lock().unwrap();
        let Some(&Held::Query(cp)) = held.front() else {
            return false;
        };
        held.pop_front();
        let status = QueryStatus::new(glyphs.contains(cp), system);
        let answer = format_query_response(cp, status).into_bytes();
        self.replies.deliver(Cow::Owned(answer));
        while let Some(Held::Reply(_)) = held.front() {
            if let Some(Held::Reply(bytes)) = held.pop_front() {
                self.replies.deliver(bytes);
            }
        }
        true
    }

    /// Bytes for the child, as they are: the PTY on `pty` builds, the
    /// delegate otherwise.
    fn send<B: Into<Cow<'static, [u8]>>>(&self, bytes: B) {
        #[cfg(feature = "pty")]
        let _ = self.channel.send(Msg::Input(bytes.into()));
        #[cfg(not(feature = "pty"))]
        self.delegate.output(self.id, &bytes.into());
    }

    /// Send text to the child as terminal input.
    pub fn text(&self, text: &str) {
        self.write(text.as_bytes().to_vec());
    }

    /// Paste text the way xterm does. Control bytes that the tty treats as
    /// signals or line editing become spaces, so a paste cannot act as typed
    /// input or end its own bracket. Unbracketed, LF becomes CR, what Enter
    /// sends; CRLF is two CRs. An owned `String` is encoded in place and sent
    /// as the text plus the two bracket markers, without a copy.
    pub fn paste(&self, text: impl Into<String>) {
        let text = text.into();
        if text.is_empty() {
            return;
        }
        let bracketed = self.terminal.lock().mode().contains(Mode::BRACKETED_PASTE);
        let encoded = paste::encode_owned(text, bracketed);
        if bracketed {
            self.write(paste::BRACKETED_START);
            self.send(encoded.text);
            self.send(paste::BRACKETED_END);
        } else {
            self.write(encoded.text);
        }
    }

    /// Whether a paste can be sent without asking first: no line break when
    /// unbracketed, and no bracket-end sequence in either mode. The host can
    /// confirm an unsafe paste before calling [`Self::paste`].
    pub fn paste_is_safe(&self, text: &str) -> bool {
        let bracketed = self.terminal.lock().mode().contains(Mode::BRACKETED_PASTE);
        paste::is_safe_with(text, bracketed)
    }

    /// Whether the program asked for bracketed paste, so pasted text arrives
    /// as one paste rather than as keys.
    pub fn bracketed_paste(&self) -> bool {
        self.terminal.lock().mode().contains(Mode::BRACKETED_PASTE)
    }

    /// Whether the program asked for paste events in the kitty clipboard
    /// protocol (mode 5522): a paste then announces MIME types, not text.
    pub fn paste_events(&self) -> bool {
        self.terminal.lock().mode().contains(Mode::PASTE_EVENTS)
    }

    /// Whether the program is inside a synchronized update (DEC 2026), whose
    /// half-drawn frame would be captured torn.
    pub fn synchronized_output(&self) -> bool {
        self.terminal.lock().synchronized_output()
    }

    /// All terminal mode bits, for a host that has to restore a session later.
    pub fn full_mode(&self) -> u32 {
        self.terminal.lock().mode().bits()
    }

    /// The mode bits and kitty keyboard flags that decide how keys encode, for
    /// a host that reattaches to a pane later: the pane's escape history is
    /// not replayed on reattach, only its current cells are.
    pub fn input_modes(&self) -> (u32, u8) {
        let terminal = self.terminal.lock();
        (terminal.mode().bits(), terminal.keyboard_mode().bits())
    }

    /// Re-enable the modes a program had set before a handover: the replayed
    /// bytes alone do not carry them, and mouse and scroll routing depend on
    /// them. Focus events (DECSET 1004) become CSI I / CSI O.
    pub fn restore_modes(&self, mode: u32) {
        let mode = Mode::from_bits_truncate(mode);
        let mut out = String::new();
        for (bit, reset) in MODE_RESET {
            if !mode.contains(*bit) {
                out.push_str(reset);
            }
        }
        for (bit, sequence) in MODE_REPLAY {
            if mode.contains(*bit) {
                out.push_str(sequence);
            }
        }
        // One tracking mode, and the encoding that carries the most.
        if let Some((_, sequence)) = MOUSE_REPLAY.iter().find(|(bit, _)| mode.contains(*bit)) {
            out.push_str(sequence);
        }
        if mode.contains(Mode::SGR_MOUSE) {
            out.push_str("\x1b[?1006h");
        } else if mode.contains(Mode::UTF8_MOUSE) {
            out.push_str("\x1b[?1005h");
        }
        let kitty = mode_kitty_flags(mode);
        if kitty != 0 {
            out.push_str(&format!("\x1b[={kitty}u"));
        }
        if !out.is_empty() {
            self.inject_output(out.as_bytes());
        }
    }

    /// Replay `mode` except the alternate screen, which [`Self::serialize`]
    /// carries itself: both screens, and the switch between them.
    pub fn restore_modes_without_alt(&self, mode: u32) {
        self.restore_modes(mode & !Mode::ALT_SCREEN.bits());
    }

    /// Replay modes saved by [`Self::input_modes`] into a fresh surface.
    pub fn restore_input_modes(&self, mode: u32, kitty: u8) {
        let mode = Mode::from_bits_truncate(mode);
        // The table's kitty form is the handover's `CSI = u`; a reattach
        // pushes with `CSI > u`, so a later pop finds the entry.
        self.restore_modes((mode - Mode::KITTY_KEYBOARD_PROTOCOL).bits());
        let mut extra = String::new();
        if kitty != 0 {
            extra.push_str(&format!("\x1b[>{kitty}u"));
        }
        if !extra.is_empty() {
            self.inject_output(extra.as_bytes());
        }
    }

    /// Whether the cursor blinks now (DECSCUSR or `?12`), as the last
    /// [`Action::CursorBlinkingChange`] saw it. The host reads it on that
    /// event rather than toggling its own copy.
    pub fn cursor_blinks(&self) -> bool {
        self.terminal.lock().blinking_cursor
    }

    /// A stable, C-friendly view of the terminal modes an embedder needs
    /// for input decisions it makes on its own (touch scrolling, key bars).
    /// Bit 0 mouse reporting, bit 1 application cursor keys, bit 2
    /// alternate screen, bit 3 bracketed paste.
    pub fn mode_bits(&self) -> u32 {
        let mode = self.terminal.lock().mode();
        let mut bits = 0;
        if mode.intersects(Mode::MOUSE_MODE) {
            bits |= 1;
        }
        if mode.contains(Mode::APP_CURSOR) {
            bits |= 1 << 1;
        }
        if mode.contains(Mode::ALT_SCREEN) {
            bits |= 1 << 2;
        }
        if mode.contains(Mode::BRACKETED_PASTE) {
            bits |= 1 << 3;
        }
        bits
    }

    /// Whether alt acts as meta, prefixing with ESC, instead of letting the
    /// platform's text through. See [`EncodeContext::alt_is_meta`].
    pub fn set_alt_is_meta(&self, enabled: bool) {
        self.alt_is_meta.store(enabled, Ordering::Relaxed);
    }

    /// Send ctrl chords in their legacy C0 form even when the pane turned
    /// kitty mode on, for a pane a multiplexer relays to: tmux without
    /// extended-keys does not pass `CSI u` through. See
    /// [`EncodeContext::legacy_ctrl`].
    pub fn set_legacy_ctrl(&self, enabled: bool) {
        self.legacy_ctrl.store(enabled, Ordering::Relaxed);
    }

    /// Drop the terminal's answers to the program, for a pane a multiplexer
    /// relays to: the multiplexer owns the pane's terminal and answers DA,
    /// color and the other queries itself, so a second answer here reaches
    /// the program as extra input. Typed input still goes through.
    pub fn set_answers_off(&self, off: bool) {
        self.answers_off.store(off, Ordering::Relaxed);
    }

    /// The colors the parser reports for `OSC 10`/`11` queries, so a
    /// program's query burst is answered on the parse thread, in order,
    /// without the UI round trip. Colors are `0xRRGGBB`.
    pub fn set_query_palette(&self, foreground: u32, background: u32) {
        use rio_vt::config::colors::{ColorRgb, NamedColor};
        let to_arr = |c: u32| {
            ColorRgb {
                r: ((c >> 16) & 0xff) as u8,
                g: ((c >> 8) & 0xff) as u8,
                b: (c & 0xff) as u8,
            }
            .to_arr()
        };
        let mut list = rio_vt::config::colors::term::List::default();
        list[NamedColor::Foreground] = to_arr(foreground);
        list[NamedColor::Background] = to_arr(background);
        self.terminal().lock().set_default_colors(list);
    }

    /// Whether alt prefixes with ESC instead of sending platform text.
    pub fn alt_is_meta(&self) -> bool {
        self.alt_is_meta.load(Ordering::Relaxed)
    }

    /// Tell the terminal whether this surface has keyboard focus. A change
    /// is reported to a program that asked for focus events (DECSET 1004)
    /// as CSI I or CSI O, and a program that enables them is told the
    /// current state right away; nothing else is sent. A surface starts
    /// unfocused, and a repeated value is ignored. Call it for window focus
    /// and for the host's own tab or split switches alike: to the program,
    /// a surface in a background tab is unfocused. Unlike [`Surface::write`]
    /// this leaves the view and the selection alone; losing focus must not
    /// scroll or deselect.
    pub fn set_focus(&self, focused: bool) {
        // Written under the lock, like the reply to a program enabling
        // focus events, so the two cannot cross.
        let mut terminal = self.terminal.lock();
        if let Some(report) = terminal.set_focus(focused) {
            self.send(report.as_bytes());
        }
    }

    /// Configure the default for grapheme cluster processing (DEC
    /// private mode 2027). On by default; embedders whose renderers
    /// assume legacy wcwidth cell layout can turn it off. Applied
    /// immediately and restored by RIS; a program's DECSET/DECRST
    /// still wins at runtime.
    pub fn set_grapheme_clustering(&self, enabled: bool) {
        self.terminal.lock().set_grapheme_clustering(enabled);
    }

    /// Whether the host breaks shaping runs around the cursor cell, as
    /// a renderer does so a ligature under the cursor shows its
    /// characters one by one. When it does, a render state update marks
    /// the row the cursor left and the row it is on dirty on a cursor
    /// move, without copying either from the terminal, since neither
    /// changed. A host that shapes rows the same wherever the cursor is
    /// turns this off and a cursor move marks no row. On by default.
    pub fn set_cursor_shaping_break(&self, enabled: bool) {
        self.cursor_shaping_break
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
    }

    /// The kitty keyboard flags the running program has enabled.
    pub fn kitty_flags(&self) -> term_input::KittyFlags {
        kitty_flags(self.terminal.lock().keyboard_mode())
    }

    /// Encode and send a key event; false when it sends nothing.
    pub fn key(&self, event: &KeyEvent) -> bool {
        // The encoding depends on terminal state the embedder does not track,
        // which is the reason this lives here and not in the host.
        let ctx = {
            let terminal = self.terminal.lock();
            EncodeContext {
                app_cursor: terminal.mode().contains(Mode::APP_CURSOR),
                app_keypad: terminal.mode().contains(Mode::APP_KEYPAD),
                kitty: kitty_flags(terminal.keyboard_mode()),
                modify_other_keys: terminal.modify_other_keys(),
                alt_is_meta: self.alt_is_meta.load(Ordering::Relaxed),
                legacy_ctrl: self.legacy_ctrl.load(Ordering::Relaxed),
            }
        };
        match term_input::key::encode(event, &ctx) {
            Some(bytes) => {
                self.write(bytes);
                true
            }
            None => false,
        }
    }

    /// Resize the grid and its pixel metrics.
    pub fn resize(&self, cols: u16, rows: u16, pixel_width: u16, pixel_height: u16) {
        self.terminal.lock().resize(GridSize::new(
            cols as usize,
            rows as usize,
            pixel_width,
            pixel_height,
        ));
        #[cfg(feature = "pty")]
        let _ = self.channel.send(Msg::Resize(WindowSize {
            rows,
            cols,
            width: pixel_width,
            height: pixel_height,
        }));
    }

    /// A wheel scroll, dispatched the way terminals do it: the program
    /// running in the terminal gets first claim.
    ///
    /// Three cases, in order:
    /// mouse reporting on, so the wheel is a mouse event; the alternate
    /// screen with alternate-scroll on, where there is no scrollback to
    /// move so the wheel becomes cursor keys and pagers scroll; and
    /// otherwise the host's scrollback view. Holding shift always means
    /// "give me the scrollback", overriding the first two.
    ///
    /// `lines` is positive for scrolling up (towards history). `col` and
    /// `row` are the cell under the pointer, needed by mouse reports.
    /// Returns true when the program consumed it, false when the
    /// scrollback moved instead.
    pub fn scroll_wheel(&self, lines: i32, col: u16, row: u16, mods: Modifiers) -> bool {
        if lines == 0 {
            return false;
        }
        let (mouse_mode, alt_screen, alt_scroll, app_cursor, sgr, utf8) = {
            let terminal = self.terminal.lock();
            let mode = terminal.mode();
            (
                mode.intersects(Mode::MOUSE_MODE),
                mode.contains(Mode::ALT_SCREEN),
                mode.contains(Mode::ALTERNATE_SCROLL),
                mode.contains(Mode::APP_CURSOR),
                mode.contains(Mode::SGR_MOUSE),
                mode.contains(Mode::UTF8_MOUSE),
            )
        };
        let shift = mods.contains(Modifiers::SHIFT);

        if mouse_mode && !shift {
            // Wheel buttons are 64 (up) and 65 (down), with the modifier
            // bits every mouse report carries.
            let mut button = if lines > 0 { 64 } else { 65 };
            if mods.contains(Modifiers::SHIFT) {
                button += 4;
            }
            if mods.contains(Modifiers::ALT) {
                button += 8;
            }
            if mods.contains(Modifiers::CTRL) {
                button += 16;
            }
            let mut out = Vec::new();
            for _ in 0..lines.abs() {
                out.extend_from_slice(&mouse_report(button, col, row, true, sgr, utf8));
            }
            self.write(out);
            return true;
        }

        if alt_screen && alt_scroll && !shift {
            let up = lines > 0;
            let seq: &[u8] = match (app_cursor, up) {
                (true, true) => b"\x1bOA",
                (true, false) => b"\x1bOB",
                (false, true) => b"\x1b[A",
                (false, false) => b"\x1b[B",
            };
            let mut out = Vec::with_capacity(seq.len() * lines.unsigned_abs() as usize);
            for _ in 0..lines.abs() {
                out.extend_from_slice(seq);
            }
            self.write(out);
            return true;
        }

        self.scroll(lines);
        false
    }

    /// Report a mouse button press/release to the program when it asked for
    /// mouse events (DEC 1000/1002/1003, or X10/9). `button` is 0=left,
    /// 1=middle, 2=right. Returns true when a report was written, so the host
    /// should not start a local selection. Returns false when no program
    /// is grabbing the mouse, or shift is held to force a local selection
    /// (shift-to-bypass).
    pub fn mouse_button(
        &self,
        col: u16,
        row: u16,
        button: u8,
        pressed: bool,
        mods: Modifiers,
    ) -> bool {
        let (mouse_mode, x10, sgr, utf8) = {
            let mode = self.terminal.lock().mode();
            (
                mode.intersects(Mode::MOUSE_MODE),
                mode.contains(Mode::MOUSE_REPORT_X10),
                mode.contains(Mode::SGR_MOUSE),
                mode.contains(Mode::UTF8_MOUSE),
            )
        };
        if !mouse_mode || mods.contains(Modifiers::SHIFT) {
            return false;
        }
        // X10 (mode 9) reports only presses of the three main buttons, with
        // no modifiers and no release.
        if x10 && (!pressed || button > 2) {
            return false;
        }
        let mut encoded = button;
        if !x10 {
            if mods.contains(Modifiers::ALT) {
                encoded += 8;
            }
            if mods.contains(Modifiers::CTRL) {
                encoded += 16;
            }
        }
        self.write(mouse_report(encoded, col, row, pressed, sgr, utf8));
        true
    }

    /// Report pointer motion for button-event (1002, a button held) and
    /// any-event (1003, bare motion) modes. `button` is 0/1/2 for the button
    /// held during a drag, or 3 when none is held. Returns true when a report
    /// was written.
    pub fn mouse_motion(&self, col: u16, row: u16, button: u8, mods: Modifiers) -> bool {
        let (drag, motion, sgr, utf8) = {
            let mode = self.terminal.lock().mode();
            (
                mode.contains(Mode::MOUSE_DRAG),
                mode.contains(Mode::MOUSE_MOTION),
                mode.contains(Mode::SGR_MOUSE),
                mode.contains(Mode::UTF8_MOUSE),
            )
        };
        if mods.contains(Modifiers::SHIFT) {
            return false;
        }
        // 1002 reports motion only while a button is down; 1003 reports all.
        let wanted = if button >= 3 { motion } else { drag || motion };
        if !wanted {
            return false;
        }
        // The motion bit (32) rides on top of the button.
        let mut encoded = button.saturating_add(32);
        if mods.contains(Modifiers::ALT) {
            encoded += 8;
        }
        if mods.contains(Modifiers::CTRL) {
            encoded += 16;
        }
        self.write(mouse_report(encoded, col, row, true, sgr, utf8));
        true
    }

    /// How far the viewport is from the live bottom, in lines.
    pub fn display_offset(&self) -> usize {
        self.terminal.lock().display_offset()
    }

    /// Move the viewport by `delta_lines`.
    pub fn scroll(&self, delta_lines: i32) {
        use rio_vt::crosswords::grid::Scroll;
        self.terminal
            .lock()
            .scroll_display(Scroll::Delta(delta_lines));
    }

    /// Bring the viewport back to the live bottom.
    pub fn scroll_to_bottom(&self) {
        use rio_vt::crosswords::grid::Scroll;
        self.terminal.lock().scroll_display(Scroll::Bottom);
    }

    /// Begin a selection. `side` says which half of the cell the pointer
    /// is on, which is what decides whether that cell is inside the
    /// selection; assuming a side makes cells at the ends of a drag
    /// unreachable in one direction.
    pub fn selection_begin(&self, viewport_line: i32, col: usize, kind: SelectionKind, side: Side) {
        let mut term = self.terminal.lock();
        let offset = term.display_offset() as i32;
        let pos = Pos::new(Line(viewport_line - offset), PosColumn(col));
        term.selection = Some(Selection::new(kind.to_type(), pos, side));
        term.mark_fully_damaged();
        term.request_render();
    }

    /// Extend a selection to a viewport cell.
    pub fn selection_update(&self, viewport_line: i32, col: usize, side: Side) {
        let mut term = self.terminal.lock();
        let offset = term.display_offset() as i32;
        let pos = Pos::new(Line(viewport_line - offset), PosColumn(col));
        if let Some(selection) = &mut term.selection {
            selection.update(pos, side);
            term.mark_fully_damaged();
            term.request_render();
        }
    }

    /// Drop the selection.
    pub fn selection_clear(&self) {
        let mut term = self.terminal.lock();
        if term.selection.take().is_some() {
            term.mark_fully_damaged();
            term.request_render();
        }
    }

    /// The selected text, if any.
    pub fn selection_text(&self) -> Option<String> {
        self.terminal.lock().selection_to_string()
    }

    /// The shell's current working directory, from OSC 7 when the shell
    /// integration reports it. Used by session persistence to restore each
    /// surface in the directory it was left in.
    pub fn working_dir(&self) -> Option<String> {
        let reported = self
            .terminal
            .lock()
            .current_directory
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned());
        if reported.is_some() {
            return reported;
        }
        #[cfg(all(feature = "pty", not(target_os = "windows")))]
        {
            teletypewriter::foreground_process_path(self.main_fd, self.shell_pid)
                .ok()
                .map(|path| path.to_string_lossy().into_owned())
        }
        #[cfg(any(not(feature = "pty"), target_os = "windows"))]
        None
    }

    /// Lines currently held in scrollback (the ring, not counting
    /// eviction). Search coordinates are relative to the top of this ring.
    pub fn history_size(&self) -> usize {
        self.terminal.lock().history_size()
    }

    /// The grid's columns and screen rows: the dimensions a serialize()
    /// dump was written at, which the replay must match.
    pub fn grid_dims(&self) -> (u16, u16) {
        use rio_vt::crosswords::grid::Dimensions as _;
        let term = self.terminal.lock();
        (term.grid.columns() as u16, term.screen_lines() as u16)
    }

    /// Serialize scrollback + screen to a byte stream that reconstructs
    /// content, SGR styling, and OSC 8 hyperlinks when replayed into a
    /// same-width terminal (`inject_output`). The style state machine is
    /// reset-then-set per change: verbose but unambiguous.
    pub fn serialize(&self) -> String {
        let term = self.terminal.lock();
        let alt = term.mode().contains(Mode::ALT_SCREEN);
        let rows = term.screen_lines() as i32;
        let mut out = String::new();
        if alt {
            use rio_vt::crosswords::grid::Dimensions as _;
            // Inject this before the alternate-screen mode is replayed: the
            // switch below is this dump's own, and a second one would swap
            // back and clear it.
            // The screen behind is written while it is still the one shown:
            // the switch to the alternate screen clears it, and a program
            // that leaves it later must find its content again.
            let behind = term.inactive_grid();
            let history = behind.history_size() as i32;
            dump_grid(behind, history, rows, behind.cursor.pos.row.0, &mut out);
            let cursor = behind.cursor.pos;
            out.push_str(&format!("\x1b[{};{}H", cursor.row.0 + 1, cursor.col.0 + 1));
            out.push_str("\x1b[?1049h");
        }
        // A full-screen program's history is not the console's to scroll:
        // only the visible screen comes back, so a restored pane has nothing
        // to scroll behind the program's screen.
        let history = if alt { 0 } else { term.history_size() as i32 };
        dump_grid(
            &term.grid,
            history,
            rows,
            term.grid.cursor.pos.row.0,
            &mut out,
        );

        // State the rows do not carry.
        use rio_vt::crosswords::pos::{CharsetIndex, StandardCharset};
        let region = term.scroll_region();
        if region != (Line(0)..Line(rows)) {
            out.push_str(&format!("\x1b[{};{}r", region.start.0 + 1, region.end.0));
        }
        let charsets = term.grid.cursor.charsets;
        for (index, designator) in [
            (CharsetIndex::G0, '('),
            (CharsetIndex::G1, ')'),
            (CharsetIndex::G2, '*'),
            (CharsetIndex::G3, '+'),
        ] {
            let code = match charsets[index] {
                StandardCharset::Ascii => 'B',
                StandardCharset::SpecialCharacterAndLineDrawing => '0',
            };
            out.push_str(&format!("\x1b{designator}{code}"));
        }
        match term.active_charset() {
            CharsetIndex::G0 => out.push('\x0f'),
            CharsetIndex::G1 => out.push('\x0e'),
            CharsetIndex::G2 => out.push_str("\x1bn"),
            CharsetIndex::G3 => out.push_str("\x1bo"),
        }
        // The kitty stack: Rune restores its current flags, this rebuilds what
        // is under them so a later pop finds the right entry.
        let stack = term.keyboard_mode_stack();
        if let Some((top, below)) = stack.split_last() {
            for flags in below {
                out.push_str(&format!("\x1b[>{flags}u"));
            }
            out.push_str(&format!("\x1b[={top}u"));
        }

        // The dump leaves the cursor after the last written row; put it back
        // where the program believes it is, or the next line typed appends to
        // the previous output and a TUI's relative motions start from nowhere.
        let cursor = term.grid.cursor.pos;
        out.push_str(&format!("\x1b[{};{}H", cursor.row.0 + 1, cursor.col.0 + 1));
        out
    }

    /// All regex matches across scrollback + screen, top to bottom, as
    /// `(start_line, start_col, end_line, end_col)` with lines relative to
    /// the top of the scrollback ring. `None` when the pattern is invalid.
    pub fn search(&self, pattern: &str, max: usize) -> Option<Vec<(u32, u16, u32, u16)>> {
        use rio_vt::crosswords::pos::Direction;
        use rio_vt::crosswords::search::{RegexIter, RegexSearch};

        let mut regex = RegexSearch::new(pattern).ok()?;
        let term = self.terminal.lock();
        let history = term.history_size() as i32;
        let rows = term.screen_lines() as i32;
        let cols = term.columns();
        let start = Pos::new(Line(-history), PosColumn(0));
        let end = Pos::new(Line(rows - 1), PosColumn(cols - 1));

        let mut matches = Vec::new();
        for m in RegexIter::new(start, end, Direction::Right, &term, &mut regex) {
            let (s, e) = (m.start(), m.end());
            matches.push((
                (s.row.0 + history) as u32,
                s.col.0 as u16,
                (e.row.0 + history) as u32,
                e.col.0 as u16,
            ));
            if matches.len() >= max {
                break;
            }
        }
        Some(matches)
    }

    /// The pid of the program this surface spawned (the shell, or the
    /// configured `shell` program), for identity and diagnostics. Do not
    /// signal it on teardown: dropping the surface already hangs up the
    /// process group, and the reader thread escalates to SIGKILL and
    /// reaps, so a host-side killpg would race that escalation and can
    /// hit a recycled pid; a host that wants an extra signal must use
    /// [`Surface::hangup_child`], which goes through the lifecycle
    /// guard. On Windows it is the conpty child's process id; 0 if the
    /// pid was unavailable.
    #[cfg(feature = "pty")]
    pub fn child_pid(&self) -> u32 {
        self.shell_pid
    }

    /// Hang up the child's process group through the lifecycle guard:
    /// a no-op once the child was reaped, so a host can signal on its
    /// own teardown without racing the reader thread's escalation or
    /// hitting a recycled pid. Returns false when delivery failed.
    #[cfg(all(feature = "pty", not(target_os = "windows")))]
    pub fn hangup_child(&self) -> bool {
        self.child_terminator.hangup().is_ok()
    }

    /// The foreground process's name (the program the user is running
    /// right now: `claude`, `vim`, or the shell itself), from the kernel.
    /// Hosts use it to tell what a pane is running without any shell
    /// integration.
    #[cfg(feature = "pty")]
    pub fn foreground_process_name(&self) -> String {
        #[cfg(target_os = "windows")]
        return String::new();

        #[cfg(not(target_os = "windows"))]
        teletypewriter::foreground_process_name(self.main_fd, self.shell_pid)
    }

    /// Inject bytes into the terminal's DISPLAY (the VT parser), as if they
    /// came from the child process — NOT into the PTY input. Used to replay
    /// saved scrollback on restore; the shell never sees these bytes, so it
    /// can't execute them. Bytes are plain output (convert `\n` to `\r\n`
    /// upstream if you want proper line starts).
    ///
    /// The parser is persistent: an escape sequence split across two
    /// calls resumes where it left off, exactly like PTY chunking.
    pub fn inject_output(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let mut guard = self.processor.lock().unwrap();
        let processor = guard.get_or_insert_with(Default::default);
        let mut term = self.terminal.lock();
        processor.advance(&mut *term, bytes);
        // With a PTY, the replies these bytes produce go to its writer
        // thread as the parser produces them, in their place among
        // everything else bound for it; without one they are events.
        // No PTY thread announces injected bytes; the host that
        // injected them is told what the reader thread would tell it.
        if term.peek_damage_event().is_some() {
            term.request_render();
        }
    }

    /// Plain-text URL under a viewport cell, with the runs to underline,
    /// hovered row first. Detection is regex over the logical (unwrapped)
    /// line containing the cell, so wrapped URLs resolve whole. Hit-test
    /// shaped: call it from pointer events; OSC 8 links should be checked
    /// first, they are explicit.
    pub fn url_spans_at(&self, viewport_line: u16, col: u16) -> Option<(String, Vec<UrlSpan>)> {
        use rio_vt::crosswords::pos::Direction;
        use rio_vt::crosswords::search::{RegexIter, RegexSearch};
        use rio_vt::crosswords::square::CellFlags;

        // A fully wrapped scrollback (one endless logical line) must not
        // turn a hover into a whole-buffer regex scan.
        const MAX_WRAP_SCAN: i32 = 100;

        let mut guard = self.url_regex.lock().unwrap();
        let regex = match guard.as_mut() {
            Some(regex) => regex,
            None => guard.insert(RegexSearch::new(URL_REGEX).expect("static URL pattern compiles")),
        };

        let term = self.terminal.lock();
        let cols = term.columns();
        let rows = term.screen_lines() as i32;
        let history = term.history_size() as i32;
        let display_offset = term.display_offset() as i32;
        let grid_line = viewport_line as i32 - display_offset;
        if grid_line >= rows || col as usize >= cols {
            return None;
        }
        let point = Pos::new(Line(grid_line), PosColumn(col as usize));

        let wraps = |line: i32| {
            term.grid[Line(line)][PosColumn(cols - 1)]
                .cell_flags()
                .contains(CellFlags::WRAPLINE)
        };
        let mut start_line = grid_line;
        while start_line > -history
            && grid_line - start_line < MAX_WRAP_SCAN
            && wraps(start_line - 1)
        {
            start_line -= 1;
        }
        let mut end_line = grid_line;
        while end_line < rows - 1 && end_line - grid_line < MAX_WRAP_SCAN && wraps(end_line) {
            end_line += 1;
        }

        let from = Pos::new(Line(start_line), PosColumn(0));
        let to = Pos::new(Line(end_line), PosColumn(cols - 1));
        for m in RegexIter::new(from, to, Direction::Right, &term, regex) {
            let (s, mut e) = (*m.start(), *m.end());
            if point < s {
                break;
            }
            let text = term.bounds_to_string(s, e);
            // The pattern is greedy about trailing punctuation; prose is
            // not: `https://rio.dev,` links without the comma, and a paren
            // only belongs to the URL when it was opened inside it.
            let trim = trailing_url_punctuation(&text);
            for _ in 0..trim {
                if e.col.0 == 0 {
                    e.row.0 -= 1;
                    e.col = PosColumn(cols - 1);
                } else {
                    e.col.0 -= 1;
                }
            }
            if point > e {
                continue;
            }
            let uri: String = {
                let chars = text.chars().count() - trim;
                text.chars().take(chars).collect()
            };
            let mut spans = Vec::with_capacity((e.row.0 - s.row.0 + 1) as usize);
            for row in s.row.0..=e.row.0 {
                spans.push(UrlSpan {
                    line: (row + display_offset) as u16,
                    start: if row == s.row.0 { s.col.0 as u16 } else { 0 },
                    end: if row == e.row.0 {
                        e.col.0 as u16
                    } else {
                        (cols - 1) as u16
                    },
                });
            }
            return Some((uri, spans));
        }
        None
    }

    /// Dump the whole buffer (scrollback + screen) to plain text, so a
    /// frontend can persist it and replay it as inert scrollback on
    /// restore. Trailing blank rows are trimmed by `bounds_to_string`.
    pub fn dump(&self) -> String {
        let term = self.terminal.lock();
        let rows = term.screen_lines() as i32;
        let cols = term.columns();
        if rows == 0 || cols == 0 {
            return String::new();
        }
        let history = term.history_size() as i32;
        // Scrollback lives in negative line coordinates above the screen.
        let start = Pos::new(Line(-history), PosColumn(0));
        let end = Pos::new(Line(rows - 1), PosColumn(cols - 1));
        term.bounds_to_string(start, end)
    }

    pub(crate) fn terminal(&self) -> Arc<TerminalLock<Crosswords<Listener>>> {
        self.terminal.clone()
    }

    pub(crate) fn inline_images(&self) -> InlineImages {
        self.inline_images.clone()
    }

    pub(crate) fn cursor_shaping_break(&self) -> Arc<std::sync::atomic::AtomicBool> {
        self.cursor_shaping_break.clone()
    }
}

#[cfg(feature = "pty")]
impl Drop for Surface {
    fn drop(&mut self) {
        let _ = self.channel.send(Msg::Shutdown);
        // Also hang up synchronously: an embedder may exit the process
        // right after dropping the surface, before the reader thread can
        // run its shutdown escalation. The handle is a no-op once the
        // child was reaped, so no stale PID is ever signaled.
        #[cfg(not(target_os = "windows"))]
        let _ = self.child_terminator.hangup();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Quiet;

    impl SurfaceDelegate for Quiet {
        fn wakeup(&self, _: SurfaceId) {}
    }

    #[test]
    fn a_replayed_dump_brings_both_screens_back() {
        let engine = Engine::new(Arc::new(Quiet));
        let desc = SurfaceDesc::default();
        let a = engine.create_surface(&desc).expect("surface");
        a.inject_output(b"primary text\r\n");
        a.inject_output(b"\x1b[?1049h");
        a.inject_output(b"alt text");
        let dump = a.serialize();
        let b = engine.create_surface(&desc).expect("surface");
        b.inject_output(dump.as_bytes());
        let row = |surface: &Surface, line: usize| {
            let mut render = RenderState::new(surface);
            render.update();
            render.text_row(line)
        };
        // `1049h` keeps the cursor's row, so the alt text sits one row down.
        assert!(row(&b, 1).contains("alt text"), "{:?}", row(&b, 1));
        b.inject_output(b"\x1b[?1049l");
        assert!(row(&b, 0).contains("primary text"), "{:?}", row(&b, 0));
    }

    #[test]
    fn a_replayed_dump_keeps_rows_where_they_were() {
        let engine = Engine::new(Arc::new(Quiet));
        let desc = SurfaceDesc {
            cols: 20,
            rows: 6,
            ..SurfaceDesc::default()
        };
        let a = engine.create_surface(&desc).expect("surface");
        a.inject_output(b"\r\n\r\nhello");
        let shown = |surface: &Surface| {
            let mut render = RenderState::new(surface);
            render.update();
            let rows: Vec<String> = (0..render.lines()).map(|line| render.text_row(line)).collect();
            (rows, render.cursor())
        };
        let was = shown(&a);
        let b = engine.create_surface(&desc).expect("surface");
        b.inject_output(a.serialize().as_bytes());
        assert_eq!(shown(&b), was, "rows and cursor replay where they were");
    }

    #[test]
    fn a_replayed_dump_keeps_history() {
        let engine = Engine::new(Arc::new(Quiet));
        let desc = SurfaceDesc {
            cols: 10,
            rows: 3,
            ..SurfaceDesc::default()
        };
        let a = engine.create_surface(&desc).expect("surface");
        a.inject_output(b"one\r\ntwo\r\nthree\r\nfour\r\nfive");
        let shown = |surface: &Surface| {
            let mut render = RenderState::new(surface);
            render.update();
            let rows: Vec<String> = (0..render.lines()).map(|line| render.text_row(line)).collect();
            (rows, render.cursor())
        };
        let was = shown(&a);
        let b = engine.create_surface(&desc).expect("surface");
        b.inject_output(a.serialize().as_bytes());
        assert_eq!(shown(&b), was, "the visible rows come back over the history");
    }

    #[test]
    fn a_replayed_dump_puts_the_cursor_back() {
        let engine = Engine::new(Arc::new(Quiet));
        let desc = SurfaceDesc::default();
        let a = engine.create_surface(&desc).expect("surface");
        a.inject_output(b"one\r\ntwo\r\nthree");
        let cursor = |surface: &Surface| {
            let mut render = RenderState::new(surface);
            render.update();
            render.cursor()
        };
        let was = cursor(&a);
        let b = engine.create_surface(&desc).expect("surface");
        b.inject_output(a.serialize().as_bytes());
        assert_eq!(cursor(&b), was, "the cursor survives the replay");
    }

    #[test]
    fn a_synchronized_update_is_visible_then_clear() {
        let engine = Engine::new(Arc::new(Quiet));
        let surface = engine
            .create_surface(&SurfaceDesc::default())
            .expect("create surface");
        assert!(!surface.synchronized_output());
        surface.inject_output(b"\x1b[?2026h");
        assert!(surface.synchronized_output(), "the frame is open");
        surface.inject_output(b"\x1b[?2026l");
        assert!(!surface.synchronized_output(), "and closed");
    }

    #[test]
    fn mouse_modes_follow_the_program() {
        let engine = Engine::new(Arc::new(Quiet));
        let surface = engine
            .create_surface(&SurfaceDesc::default())
            .expect("create surface");
        surface.inject_output(b"\x1b[?1000h\x1b[?1006h");
        assert_ne!(surface.mode_bits() & 1, 0, "mouse reporting is on");
        surface.inject_output(b"\x1b[?1000l\x1b[?1006l");
        assert_eq!(
            surface.mode_bits() & 1,
            0,
            "and the program's reset turns it off"
        );
    }

    #[test]
    fn the_replay_picks_one_mouse_mode_and_the_best_encoding() {
        let engine = Engine::new(Arc::new(Quiet));
        let surface = engine
            .create_surface(&SurfaceDesc::default())
            .expect("create surface");
        let all = Mode::MOUSE_MODE.bits() | Mode::SGR_MOUSE.bits() | Mode::UTF8_MOUSE.bits();
        surface.restore_modes(all);
        let mode = Mode::from_bits_truncate(surface.full_mode());
        assert!(mode.contains(Mode::MOUSE_MOTION), "{mode:?}");
        assert!(
            !mode.contains(Mode::MOUSE_REPORT_CLICK) && !mode.contains(Mode::MOUSE_REPORT_X10),
            "only one tracking mode: {mode:?}"
        );
        assert!(
            mode.contains(Mode::SGR_MOUSE) && !mode.contains(Mode::UTF8_MOUSE),
            "SGR is the most informative: {mode:?}"
        );
    }

    #[test]
    fn the_replay_carries_x10_and_turns_off_default_modes_the_program_had_off() {
        let engine = Engine::new(Arc::new(Quiet));
        let surface = engine
            .create_surface(&SurfaceDesc::default())
            .expect("create surface");
        surface.restore_modes(Mode::MOUSE_REPORT_X10.bits());
        let mode = Mode::from_bits_truncate(surface.full_mode());
        assert!(mode.contains(Mode::MOUSE_REPORT_X10), "{mode:?}");
        assert!(
            !mode.contains(Mode::SHOW_CURSOR)
                && !mode.contains(Mode::LINE_WRAP)
                && !mode.contains(Mode::ALTERNATE_SCROLL),
            "a fresh surface's default modes come back off: {mode:?}"
        );
    }

    #[test]
    fn every_replayed_sequence_sets_the_mode_it_names() {
        let engine = Engine::new(Arc::new(Quiet));
        for (bit, sequence) in MODE_REPLAY {
            let surface = engine
                .create_surface(&SurfaceDesc::default())
                .expect("create surface");
            surface.inject_output(sequence.as_bytes());
            assert!(
                Mode::from_bits_truncate(surface.full_mode()).contains(*bit),
                "{sequence:?} does not set {bit:?}"
            );
        }
    }
}

#[cfg(test)]
mod serialize_round_trip {
    use super::*;
    use std::sync::Arc;

    struct Quiet;

    impl SurfaceDelegate for Quiet {
        fn wakeup(&self, _: SurfaceId) {}
    }

    fn shown(surface: &Surface) -> (Vec<String>, (usize, usize)) {
        let mut render = RenderState::new(surface);
        render.update();
        let rows: Vec<String> = (0..render.lines()).map(|line| render.text_row(line)).collect();
        (rows, render.cursor())
    }

    /// Prompt lines plus columnar rows, some longer than the width so they
    /// wrap, enough rounds to build history. `trailing_newline` leaves the
    /// cursor on an empty row below the last content, the shape every
    /// command prompt has.
    fn columnar_input(rounds: usize, trailing_newline: bool) -> String {
        let mut input = String::new();
        for i in 0..rounds {
            input.push_str(
                "lu_zero in mneme in rune-term on master is \u{1f4e6} v0.1.0 via \u{1f980} v1.100.1\r\n",
            );
            for row in 0..8 {
                for col in 0..6 {
                    input.push_str(&format!("{:<30}", format!("entry-{}-{}.md", i, col * 8 + row)));
                }
                if row == 3 {
                    input.push_str(&"x".repeat(120));
                }
                input.push_str("\r\n");
            }
        }
        if !trailing_newline {
            input.truncate(input.len() - 2);
        }
        input
    }

    fn round_trip(trailing_newline: bool) {
        let engine = Engine::new(Arc::new(Quiet));
        let desc = SurfaceDesc {
            cols: 200,
            rows: 40,
            ..SurfaceDesc::default()
        };
        let a = engine.create_surface(&desc).expect("surface");
        a.inject_output(columnar_input(60, trailing_newline).as_bytes());
        let was = shown(&a);
        let b = engine.create_surface(&desc).expect("surface");
        b.inject_output(a.serialize().as_bytes());
        assert_eq!(
            shown(&b),
            was,
            "replay at the dump width (trailing_newline={trailing_newline})"
        );
    }

    #[test]
    fn replay_keeps_cursor_on_content_row() {
        round_trip(false);
    }

    #[test]
    fn replay_keeps_cursor_on_empty_row_below_content() {
        round_trip(true);
    }

    /// `ls` separates its columns with tabs: the grid stores a tab stop as a
    /// '\t' cell and leaves the cells after it empty. The dump must write both
    /// as blanks in their own columns, or the replay re-expands the tab and the
    /// columns drift a different amount on every row.
    #[test]
    fn replay_keeps_tabbed_columns_in_place() {
        let engine = Engine::new(Arc::new(Quiet));
        let desc = SurfaceDesc {
            cols: 120,
            rows: 10,
            ..SurfaceDesc::default()
        };
        let a = engine.create_surface(&desc).expect("surface");
        a.inject_output(
            b"AGENTS.md\t\tfont-picker\t\trune-term\t\tsite\r\nCargo.lock\t\tjustfile\t\trune-term-agent\t\ttarget\r\n",
        );
        let was = shown(&a);
        let b = engine.create_surface(&desc).expect("surface");
        b.inject_output(a.serialize().as_bytes());
        let blank = |shown: (Vec<String>, (usize, usize))| {
            (
                shown
                    .0
                    .into_iter()
                    .map(|row| row.replace('\t', " "))
                    .collect::<Vec<_>>(),
                shown.1,
            )
        };
        assert_eq!(
            blank(shown(&b)),
            blank(was),
            "tab-separated columns survive the replay"
        );
    }

    /// A window that changes width between quit and relaunch reflows the
    /// replayed grid. The reflow must land where a fresh feed at the new
    /// width would, history included, or every restore after a resize
    /// garbles and the garbled grid then persists across handovers.
    #[test]
    fn reflow_after_replay_matches_a_fresh_feed() {
        let engine = Engine::new(Arc::new(Quiet));
        let desc = |cols: u16| SurfaceDesc {
            cols,
            rows: 40,
            ..SurfaceDesc::default()
        };
        let input = columnar_input(60, true);
        for (from, to) in [(200u16, 170u16), (170, 200)] {
            let src = engine.create_surface(&desc(from)).expect("surface");
            src.inject_output(input.as_bytes());
            let blob = src.serialize();
            // Replay at the dump width, then reflow to the new width.
            let replayed = engine.create_surface(&desc(from)).expect("surface");
            replayed.inject_output(blob.as_bytes());
            replayed.resize(to, 40, to * 8, 40 * 16);
            // The same bytes fed at the new width directly.
            let fresh = engine.create_surface(&desc(to)).expect("surface");
            fresh.inject_output(input.as_bytes());
            assert_eq!(
                replayed.serialize(),
                fresh.serialize(),
                "reflow {from} -> {to} matches a fresh feed"
            );
        }
    }

    /// A cleared screen: `clear` homes the cursor and rio scrolls the
    /// viewport into history, so the grid is history above a blank screen
    /// with the cursor on its top row. The dump must replay that shape
    /// rather than pull the pre-clear rows back onto the screen.
    #[test]
    fn replay_keeps_a_cleared_screen_cleared() {
        let engine = Engine::new(Arc::new(Quiet));
        let desc = SurfaceDesc {
            cols: 200,
            rows: 40,
            ..SurfaceDesc::default()
        };
        let a = engine.create_surface(&desc).expect("surface");
        a.inject_output(columnar_input(60, true).as_bytes());
        a.inject_output(b"\x1b[H\x1b[2J");
        a.inject_output(b"prompt> ");
        let was = shown(&a);
        let b = engine.create_surface(&desc).expect("surface");
        b.inject_output(a.serialize().as_bytes());
        assert_eq!(shown(&b), was, "a cleared screen replays cleared");
    }
}
