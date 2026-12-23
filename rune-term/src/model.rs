use std::collections::HashMap;
use std::sync::Arc;

use rune::{AppHandle, PopupMenuRequest};
use term_vt::Engine;

use crate::chrome::{Leaf, LeafId, Node, Tab, TabGroup, LEAF, PANE_MARK};
use crate::delegate::{self, Shared};
use crate::metrics;
use crate::search::SearchUi;
use crate::settings::ConfigFile;
use crate::settings_ui::SettingsModel;
use crate::theme::Palette;
use rune_term_core::hyperlink::HoverLink;

/// One OS window's terminal state: its tabs, the selected one, and the strip
/// height it was last laid out at. It lives in [`Shared`], so a second window
/// is another of these rather than another process; a [`Model`] is the view of
/// one.
pub struct Window {
    pub tabs: Vec<Tab>,
    pub tab_groups: Vec<TabGroup>,
    /// The selected tab's index. `set_active` does not clamp: callers keep
    /// it below `tabs.len()` (0 when the strip is empty).
    pub active: usize,
    pub titlebar_h: f32,
    /// The window's own overlay and input state: each is drawn and answered in
    /// the window that set it, not in whichever window renders next.
    pub(crate) search: SearchUi,
    pub(crate) pending_link_open: Option<String>,
    pub(crate) menu_link: Option<HoverLink>,
    pub(crate) name_prompt: Option<crate::mux::NamePrompt>,
    pub(crate) popup: Option<PopupMenuRequest>,
    pub(crate) notices: Vec<crate::chrome::Notice>,
    pub(crate) closing: Option<crate::closing::PendingClose>,
    pub(crate) pending_paste: Option<(u32, String)>,
    pub(crate) strip: crate::tabs::StripGesture,
    pub(crate) menu_shape: Option<(crate::menu::Shape, Vec<crate::mux::MenuTree>)>,
    pub(crate) menu_built: Option<std::time::Instant>,
    /// Restored tabs by their first surface, with the index each had before
    /// the restart, until the strip settles.
    pub(crate) restore: Vec<(term_vt::SurfaceId, usize)>,
    /// Scroll the strip to the active tab on the next poll: set by restore
    /// paths that move the active tab without a tx, so the tab comes back
    /// into view as a vertical-list selection would.
    pub(crate) reveal_active: bool,
    /// The caret's vertical tab panel is open in this window.
    pub vertical_tabs_open: bool,
    /// The panel's search field, filtering its rows by title and caption.
    pub tab_search: rune::TextEdit,
}

impl Window {
    pub fn new(tabs: Vec<Tab>, tab_groups: Vec<TabGroup>, active: usize, titlebar_h: f32) -> Self {
        Self {
            tabs,
            tab_groups,
            active,
            titlebar_h,
            search: SearchUi::default(),
            pending_link_open: None,
            menu_link: None,
            name_prompt: None,
            popup: None,
            notices: Vec::new(),
            closing: None,
            pending_paste: None,
            strip: crate::tabs::StripGesture::Idle,
            menu_shape: None,
            menu_built: None,
            restore: Vec::new(),
            reveal_active: false,
            vertical_tabs_open: false,
            tab_search: rune::TextEdit::new(""),
        }
    }
}

/// The window id a Rune key names, None for a key no window has.
pub fn window_id(key: Option<&str>) -> Option<WindowId> {
    match key? {
        MAIN_WINDOW => Some(0),
        key => key.strip_prefix("window-")?.parse().ok(),
    }
}

/// A window's id. The primary window is 0; each opened one takes the next.
pub type WindowId = usize;

/// The key Rune gives the primary window, and the prefix of every other.
pub const MAIN_WINDOW: &str = "main";

/// What one pane's program reported about itself: its OSC 7501 records, its
/// OSC 7577 resume record, and whether it exited. One per surface, so a
/// pane's program state is answered in one place.
#[derive(Default)]
pub(crate) struct PaneProgram {
    /// The pane's root OSC 7501 record.
    pub(crate) status: Option<crate::chrome::TabStatus>,
    /// The latest nested record (its id and status), shown while no root exists.
    pub(crate) nested: Option<(String, crate::chrome::TabStatus)>,
    /// The latest OSC 7577 program resume record.
    pub(crate) resume: Option<term_vt::ProgramResume>,
    /// A 7577 `clear` (user exit) came: later 7501 reports are stale until a
    /// prompt or a new record.
    pub(crate) exited: bool,
}

/// What an OSC 7577 record did to a pane's program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResumeChange {
    /// The record was already the one kept.
    Same,
    /// A new record is kept; the program's text stays.
    Kept,
    /// The program ended or was replaced: its text records are gone.
    Gone,
}

impl PaneProgram {
    /// Fold one OSC 7501 report into the records. A report after the program's
    /// 7577 clear is stale: it is dropped and this returns false.
    pub(crate) fn report(&mut self, report: &term_vt::ProgramStatus) -> bool {
        if self.exited {
            return false;
        }
        if report.state == term_vt::ProgramState::Clear {
            match &report.id {
                None => {
                    self.status = None;
                    self.nested = None;
                }
                Some(record) => {
                    if self
                        .nested
                        .as_ref()
                        .is_some_and(|(nested, _)| beneath(nested, record))
                    {
                        self.nested = None;
                    }
                }
            }
        } else if let Some(record) = &report.id {
            self.nested = Some((record.clone(), tab_status(report)));
        } else {
            self.status = Some(tab_status(report));
        }
        true
    }

    /// A new prompt: the program that reported is gone, so its text goes and
    /// a 7577 exit mark no longer hides what runs next.
    pub(crate) fn prompt_start(&mut self) -> bool {
        self.exited = false;
        self.reset()
    }

    /// Drop the reported text, keeping the resume record and exit mark.
    pub(crate) fn reset(&mut self) -> bool {
        let had = self.status.is_some() || self.nested.is_some();
        self.status = None;
        self.nested = None;
        had
    }

    /// Fold one OSC 7577 record in, and say what it did to the pane.
    pub(crate) fn resume(&mut self, record: term_vt::ProgramResume) -> ResumeChange {
        let replaced = self
            .resume
            .as_ref()
            .is_some_and(|old| !old.clear && old.pid != record.pid);
        if record.clear || replaced {
            // The program that owned the status record is gone: a user exit
            // clears it, and a record from another pid means it was replaced.
            self.resume = None;
            self.exited = record.clear;
            self.reset();
            return ResumeChange::Gone;
        }
        if self.resume.as_ref() == Some(&record) {
            return ResumeChange::Same;
        }
        self.resume = Some(record);
        ResumeChange::Kept
    }

    /// The status the pane shows: its root record, or the latest nested one
    /// while no root exists.
    pub(crate) fn shown_status(&self) -> Option<crate::chrome::TabStatus> {
        self.status
            .clone()
            .or_else(|| self.nested.as_ref().map(|(_, status)| status.clone()))
    }
}

/// Whether `nested` is `record` or one of its descendants.
fn beneath(nested: &str, record: &str) -> bool {
    nested == record
        || nested
            .strip_prefix(record)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Map a root OSC 7501 report to what the tab strip draws.
fn tab_status(report: &term_vt::ProgramStatus) -> crate::chrome::TabStatus {
    let (indicator, color) = match report.state {
        term_vt::ProgramState::Idle => ("idle", 0x00_D7_5F),
        term_vt::ProgramState::Working => ("working", 0xFF_95_00),
        term_vt::ProgramState::Done => ("done", 0x00_D7_5F),
        term_vt::ProgramState::Blocked => ("blocked", 0x5F_87_FF),
        term_vt::ProgramState::Error => ("error", 0xFF_3B_30),
        term_vt::ProgramState::Clear => ("", 0),
    };
    let title = report.title.clone().unwrap_or_default();
    // The program's `title` is the tab's name when it sends one, so the
    // subtitle would repeat it; it carries the message instead. Either way the
    // message stays the tooltip's detail.
    let short = match report.app.as_deref().filter(|app| !app.is_empty()) {
        Some(app) => format!("{indicator} · {app}"),
        None => indicator.to_owned(),
    };
    let subtitle = match report.msg.as_deref().filter(|msg| !msg.is_empty()) {
        Some(msg) if !title.is_empty() => format!("{indicator} · {msg}"),
        _ => short,
    };
    let detail = report.msg.clone().unwrap_or_default();
    crate::chrome::TabStatus {
        title,
        subtitle,
        indicator: indicator.to_owned(),
        color: Some(color),
        detail,
    }
}

pub struct Model {
    pub engine: Engine,
    /// Every open window's state, by id. Rune runs them as shared windows over
    /// this one `Model`, handing out `&mut` one window at a time, so the map
    /// needs no lock of its own: each view draws the window its key names.
    pub windows: std::collections::BTreeMap<WindowId, Window>,
    /// The id the next opened window takes.
    pub(crate) next_window: WindowId,
    /// The OS window handle of each opened window, so control can close it;
    /// the primary window is closed by the app, not by a handle.
    pub(crate) window_handles: HashMap<WindowId, rune::WindowHandle>,
    pub terminal: rune_term_core::terminal::Terminal,
    pub cell_points: (f32, f32),
    pub scale: f32,
    pub config: ConfigFile,
    pub font_size: f32,
    pub face: term_grid::Face,
    pub palette: Arc<Palette>,
    /// The last notification each pane sent, keyed by surface, so it stays with its tab.
    pub(crate) notifications: HashMap<term_vt::SurfaceId, (String, String)>,
    /// What each pane's program reported about itself, keyed by surface.
    pub(crate) pane_program: HashMap<term_vt::SurfaceId, PaneProgram>,
    /// A paste event's grant, by surface: the password a program may read the
    /// pasted data with, and that data by MIME type.
    pub(crate) paste_grant: HashMap<term_vt::SurfaceId, crate::selection::PasteGrant>,
    /// The cwd last shown in a tab's caption, so a change redraws the strip.
    pub(crate) cwd_seen: HashMap<term_vt::SurfaceId, String>,
    /// The settings window. It is the terminal's to open.
    pub settings: Option<AppHandle<SettingsModel>>,
    /// This window's own app, for its menu bar.
    pub(crate) terminal_handle: Option<AppHandle<Model>>,
    pub(crate) shared: Arc<Shared>,
    pub(crate) pending_inject: Option<Vec<u8>>,
    /// Child output from `RUNE_TERM_INJECT`, held until the pane has a size so a line is not wrapped at the default 80 columns.
    pub(crate) inject_when_sized: Option<Vec<u8>>,
    pub(crate) _ipc: Option<crate::ipc::Server>,
    pub(crate) muxes: Vec<crate::mux::Mux>,
    /// The hosts Connect to Host named this run, which the menu lists with a profile's.
    pub(crate) hosts: Vec<crate::mux::Target>,
}

/// Which window an event is for: the one that shows `surface`, the one
/// attached to a multiplexer `group`, or the one an answer names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Surface(term_vt::SurfaceId),
    Group(crate::chrome::TabGroupId),
    Window(WindowId),
}

impl Model {
    /// The window this view draws, from the key Rune gave it. A runtime with
    /// no key (a test, a headless run) draws the primary one.
    pub fn view_window(&self, cx: &rune::Cx<Model>) -> WindowId {
        window_id(cx.window_key()).unwrap_or(0)
    }

    /// Window `id`, None when it is not open: an event for a closed window is
    /// dropped at the routing boundary, not applied to another one.
    pub fn window(&self, id: WindowId) -> Option<&Window> {
        self.windows.get(&id)
    }

    /// Window `id` for a write, None when it is not open.
    pub fn window_mut(&mut self, id: WindowId) -> Option<&mut Window> {
        self.windows.get_mut(&id)
    }

    /// Show or hide window `id`'s vertical tab panel.
    pub fn set_vertical_tabs(&mut self, id: WindowId, open: bool) {
        if let Some(window) = self.window_mut(id) {
            window.vertical_tabs_open = open;
        }
    }

    /// Every open window id, in order.
    pub fn window_ids(&self) -> Vec<WindowId> {
        self.windows.keys().copied().collect()
    }

    /// Add a window, with the tabs it starts from, and return its id.
    pub fn open_window(&mut self, tab: Tab, titlebar_h: f32) -> WindowId {
        let id = self.next_window;
        self.next_window += 1;
        self.windows
            .insert(id, Window::new(vec![tab], Vec::new(), 0, titlebar_h));
        id
    }

    /// The window holding `surface`, by tab tree.
    pub fn window_of_surface(&self, surface: term_vt::SurfaceId) -> Option<WindowId> {
        self.windows.iter().find_map(|(id, window)| {
            window
                .tabs
                .iter()
                .any(|tab| crate::tabs::surfaces_of(&tab.root).contains(&surface))
                .then_some(*id)
        })
    }

    /// The window attached to or showing multiplexer `group`.
    pub fn window_of_group(&self, group: crate::chrome::TabGroupId) -> Option<WindowId> {
        self.windows.iter().find_map(|(id, window)| {
            let shows = window.tabs.iter().any(|tab| tab.group == Some(group))
                || window.tab_groups.iter().any(|entry| entry.id == group);
            shows.then_some(*id)
        })
    }

    /// Which window `route` names, if one is open.
    pub fn route_window(&self, route: Route) -> Option<WindowId> {
        match route {
            Route::Surface(surface) => self.window_of_surface(surface),
            Route::Group(group) => self.window_of_group(group),
            Route::Window(window) => self.windows.contains_key(&window).then_some(window),
        }
    }

    /// Whether any open window owns `route`.
    pub fn routes(&self, route: Route) -> bool {
        self.route_window(route).is_some()
    }

    /// The tab at `index` of window `id`, copied out.
    pub fn tab(&self, id: WindowId, index: usize) -> Option<Tab> {
        self.window(id)?.tabs.get(index).cloned()
    }

    /// The selected tab of window `id`, copied out.
    pub fn active_tab(&self, id: WindowId) -> Option<Tab> {
        let active = self.active(id);
        self.tab(id, active)
    }

    /// The group with `id`, copied out.
    pub fn tab_group(&self, window: WindowId, id: crate::chrome::TabGroupId) -> Option<TabGroup> {
        self.window(window)?
            .tab_groups
            .iter()
            .find(|group| group.id == id)
            .cloned()
    }

    pub fn active(&self, id: WindowId) -> usize {
        self.window(id).map_or(0, |window| window.active)
    }

    pub fn set_active(&mut self, id: WindowId, active: usize) {
        if let Some(window) = self.window_mut(id) {
            window.active = active;
        }
    }

    pub fn titlebar_h(&self, id: WindowId) -> f32 {
        self.window(id).map_or(0.0, |window| window.titlebar_h)
    }

    pub fn set_titlebar_h(&mut self, id: WindowId, height: f32) {
        if let Some(window) = self.window_mut(id) {
            window.titlebar_h = height;
        }
    }
}

pub fn init() -> Model {
    let pending_inject = delegate::take_inject();
    let inject_when_sized = match pending_inject {
        Some(_) => None,
        None => delegate::read_inject_file(),
    };
    let shared = Shared::new();
    delegate::publish(&shared);
    let engine = Engine::new(shared.delegate());
    #[cfg(test)]
    let config = ConfigFile::default();
    #[cfg(not(test))]
    let config = ConfigFile::load();
    let resolved = config.resolve();
    let font_size = resolved.font_size;
    let face = term_grid::Face::load(&resolved.font_family);
    let palette = config.resolve_palette();
    let profile = config.default_profile_name().to_owned();
    let tabs = vec![Tab {
        title: "rune-term".to_string(),
        profile,
        root: Node::Leaf(Leaf {
            id: LEAF,
            surface: 0,
            mark: PANE_MARK,
            cols: 80,
            rows: 24,
        }),
        focused: LeafId(LEAF.0),
        group: None,
        window: None,
        window_name: None,
        fit: None,
        status: None,
        mru: None,
    }];
    let window = Window::new(tabs, Vec::new(), 0, crate::chrome::TITLEBAR_H);
    Model {
        engine,
        windows: std::collections::BTreeMap::from([(0, window)]),
        next_window: 1,
        window_handles: HashMap::new(),
        terminal: rune_term_core::terminal::Terminal::new(palette.name.clone()),
        cell_points: metrics::cell_points_for(&face, font_size),
        scale: 1.0,
        config,
        font_size,
        face,
        palette,
        notifications: HashMap::new(),
        pane_program: HashMap::new(),
        paste_grant: HashMap::new(),
        cwd_seen: HashMap::new(),
        settings: None,
        terminal_handle: None,
        shared: std::sync::Arc::clone(&shared),
        pending_inject,
        inject_when_sized,
        _ipc: Some(crate::ipc::start(shared)),
        muxes: Vec::new(),
        hosts: Vec::new(),
    }
}

#[cfg(all(test, not(feature = "pty")))]
mod tests {
    use super::*;

    fn host() -> Model {
        let mut model = init();
        crate::delegate::setup(&mut model, std::sync::Arc::new(|| {}));
        model
    }

    /// The event's owner is the window whose tab tree shows its surface, or
    /// which is attached to its multiplexer group; one with neither is not.
    #[test]
    fn a_window_owns_only_the_surfaces_and_groups_it_shows() {
        let mut model = host();
        crate::tabs::open(&mut model, 0);
        let shown = model
            .active_tab(0)
            .and_then(|tab| crate::tabs::surface_of(&tab));
        let shown = shown.expect("the active tab's surface");
        assert!(model.routes(Route::Surface(shown)));
        assert!(
            !model.routes(Route::Surface(shown + 1000)),
            "a surface no tab shows is no window's"
        );
        let group = crate::chrome::TabGroupId(42);
        assert!(!model.routes(Route::Group(group)), "no such group yet");
        model
            .window_mut(0)
            .unwrap()
            .tab_groups
            .push(crate::chrome::TabGroup {
                id: group,
                label: "dev".to_owned(),
                collapsed: false,
                lost: false,
            });
        assert!(
            model.routes(Route::Group(group)),
            "a window attached to the group owns its events"
        );
    }

    /// A closed window is gone, not the primary one: its last events must not
    /// be applied to window 0's state.
    #[test]
    fn a_closed_window_is_none_not_window_zero() {
        let mut model = host();
        let other = model.open_window(model.tab(0, 0).expect("the tab"), 38.0);
        assert_eq!(other, 1);
        assert!(model.window(other).is_some());
        model.windows.remove(&other);
        assert!(model.window(other).is_none(), "no fallback to window 0");
        assert!(model.window_mut(other).is_none());
    }

    /// One pane's program records move together: a report shows, a 7577 clear
    /// ends it and silences the late report, and a prompt reopens it.
    #[test]
    fn a_panes_program_records_follow_its_reports() {
        use term_vt::{ProgramResume, ProgramState, ProgramStatus};

        fn working() -> ProgramStatus {
            ProgramStatus {
                state: ProgramState::Working,
                kind: None,
                app: Some("maki".to_owned()),
                msg: None,
                title: None,
                progress: None,
                id: None,
            }
        }

        let mut program = PaneProgram::default();
        assert!(program.report(&working()));
        assert_eq!(program.shown_status().unwrap().indicator, "working");

        let clear = ProgramResume {
            pid: Some(1),
            time: None,
            argv: vec![],
            cwd: None,
            mac: None,
            clear: true,
        };
        assert_eq!(program.resume(clear), ResumeChange::Gone);
        assert!(program.shown_status().is_none());
        assert!(
            !program.report(&working()),
            "a late report after the clear is stale"
        );
        assert!(program.shown_status().is_none());

        assert!(!program.prompt_start(), "the clear left no text to drop");
        assert!(program.report(&working()));
        assert_eq!(program.shown_status().unwrap().indicator, "working");
    }

    /// Each window shows its own surface; the focus-reporting window is the
    /// only one whose shell sees set_focus.
    #[test]
    fn each_window_shows_its_own_surface() {
        let mut model = host();
        let first = model.terminal.focus_shown_id().expect("window 0's pane");
        let other = model.open_window(model.tab(0, 0).expect("the tab"), 38.0);
        let second = crate::delegate::open_host(&mut model, 99, 80, 24, None, None);
        {
            let window = model.window_mut(other).unwrap();
            window.tabs[0].root = crate::chrome::Node::Leaf(crate::chrome::Leaf {
                id: crate::chrome::LeafId(99),
                surface: second,
                mark: 99,
                cols: 80,
                rows: 24,
            });
        }
        model.terminal.show(other as u64, second);
        assert_eq!(model.terminal.shown_id(0), Some(first));
        assert_eq!(model.terminal.shown_id(other as u64), Some(second));
        // Window 1's shown pane is not window 0's, and window 0 stays primary
        // for the focus window.
        assert_eq!(model.terminal.primary(0).unwrap().surface.id(), first);
        assert_eq!(
            model.terminal.primary(other as u64).unwrap().surface.id(),
            second
        );
    }
}
