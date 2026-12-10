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

pub struct Model {
    pub engine: Engine,
    pub tabs: Vec<Tab>,
    pub tab_groups: Vec<TabGroup>,
    pub active: usize,
    pub terminal: rune_term_core::terminal::Terminal,
    pub cell_points: (f32, f32),
    pub scale: f32,
    pub config: ConfigFile,
    pub font_size: f32,
    pub face: term_grid::Face,
    pub palette: Arc<Palette>,
    pub search: SearchUi,
    pub pending_link_open: Option<String>,
    /// The link under the right-click the pane menu is answering.
    pub(crate) menu_link: Option<HoverLink>,
    /// The name prompt for a new session or a saved one, while it is open.
    pub(crate) name_prompt: Option<crate::mux::NamePrompt>,
    /// A pop-up menu the platform cannot open natively, drawn in the window until resolved.
    pub(crate) popup: Option<PopupMenuRequest>,
    /// Notices shown in the window until closed: session errors and pane notifications.
    pub(crate) notices: Vec<crate::chrome::Notice>,
    pub(crate) closing: Option<crate::closing::Closing>,
    /// An unsafe paste waiting for confirmation: the pane's effect mark and the text.
    pub(crate) pending_paste: Option<(u32, String)>,
    /// The last notification each pane sent, keyed by surface, so it stays with its tab.
    pub(crate) notifications: HashMap<term_vt::SurfaceId, (String, String)>,
    /// The last status each pane reported, keyed by surface.
    pub(crate) pane_status: HashMap<term_vt::SurfaceId, crate::chrome::TabStatus>,
    /// The latest nested record of a pane with no root record, keyed by
    /// surface: a program that reports only details still has a status.
    pub(crate) pane_nested: HashMap<term_vt::SurfaceId, (String, crate::chrome::TabStatus)>,
    /// The latest OSC 7577 program resume record each pane reported,
    /// keyed by surface; a `clear=1` report removes the entry.
    pub(crate) pane_resume: HashMap<term_vt::SurfaceId, term_vt::ProgramResume>,
    /// Panes whose program sent a 7577 `clear` (user exit): their later 7501
    /// reports are stale and ignored until a prompt or a new record.
    pub(crate) pane_exited: std::collections::HashSet<term_vt::SurfaceId>,
    /// The cwd last shown in a tab's caption, so a change redraws the strip.
    pub(crate) cwd_seen: HashMap<term_vt::SurfaceId, String>,
    /// The titlebar height the window was last set to.
    pub(crate) titlebar_h: f32,
    pub(crate) strip_drag: Option<crate::tabs::StripDrag>,
    /// A drop just ended on the strip. Rune runs the press its release also makes after it.
    pub(crate) strip_dropped: bool,
    /// The settings window. It is the terminal's to open.
    pub settings: Option<AppHandle<SettingsModel>>,
    /// This window's own app, for its menu bar.
    pub(crate) terminal_handle: Option<AppHandle<Model>>,
    /// The Session menu the menu bar holds, until the selected tab or the
    /// session listings need another.
    pub(crate) menu_shape: Option<(crate::menu::Shape, Vec<crate::mux::MenuTree>)>,
    /// When the menu bar's Session menu last rebuilt its tree.
    pub(crate) menu_built: Option<std::time::Instant>,
    pub(crate) shared: Arc<Shared>,
    pub(crate) pending_inject: Option<Vec<u8>>,
    /// Child output from `RUNE_TERM_INJECT`, held until the pane has a size so a line is not wrapped at the default 80 columns.
    pub(crate) inject_when_sized: Option<Vec<u8>>,
    pub(crate) _ipc: Option<crate::ipc::Server>,
    pub(crate) muxes: Vec<crate::mux::Mux>,
    /// The hosts Connect to Host named this run, which the menu lists with a profile's.
    pub(crate) hosts: Vec<crate::mux::Target>,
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
    Model {
        engine,
        tabs: vec![Tab {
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
            fit: None,
            status: None,
            mru: None,
        }],
        tab_groups: Vec::new(),
        active: 0,
        terminal: rune_term_core::terminal::Terminal::new(palette.name.clone()),
        cell_points: metrics::cell_points_for(&face, font_size),
        scale: 1.0,
        config,
        font_size,
        face,
        palette,
        search: SearchUi::default(),
        pending_link_open: None,
        menu_link: None,
        name_prompt: None,
        popup: None,
        notices: Vec::new(),
        closing: None,
        pending_paste: None,
        notifications: HashMap::new(),
        pane_status: HashMap::new(),
        pane_nested: HashMap::new(),
        pane_resume: HashMap::new(),
        pane_exited: std::collections::HashSet::new(),
        cwd_seen: HashMap::new(),
        titlebar_h: crate::chrome::TITLEBAR_H,
        strip_drag: None,
        strip_dropped: false,
        settings: None,
        terminal_handle: None,
        menu_shape: None,
        menu_built: None,
        shared: std::sync::Arc::clone(&shared),
        pending_inject,
        inject_when_sized,
        _ipc: Some(crate::ipc::start(shared)),
        muxes: Vec::new(),
        hosts: Vec::new(),
    }
}
