//! The window: tabs, each showing a folder or a search, and everything that moves between
//! them. Drawing lives in the `view_*` modules; this file holds state and behaviour.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use everyfile_core::{Scope, SearchOptions};
use everyfile_fs::address::{self, Typed};
use everyfile_fs::listing::Entry;
use everyfile_fs::places;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;

use crate::jobs::JobHub;
use crate::model::groups::GroupBy;
use crate::model::history::{History, Location};
use crate::model::nav::{Children, NavRoot, NavTree, RootKind};
use crate::model::rows::{ListKind, RowKey, Rows, SortSpec, TrashRow, index_dir_sizes};
use crate::model::selection::Selection;
use crate::model::settings::{self, Pin, SavedTab, Session, Settings};
use crate::ops_ui::{DragHover, DragLabel, Renaming};
use crate::services::{self, DirsChanged, IndexHub, IndexState, ListingMsg, Probe, WatchHub};

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Loading,
    Ready,
    Failed(String),
    Searching,
}

struct FolderData {
    entries: Arc<Vec<Entry>>,
    resolved: Option<PathBuf>,
}

pub struct Tab {
    pub location: Location,
    pub history: History,
    pub query: String,
    /// Search the whole index from a folder tab instead of the folder (TRD SRC-8).
    pub scope_everywhere: bool,
    pub flat: bool,
    pub sort: SortSpec,
    pub rows: Rows,
    pub status: Status,
    pub sel: Selection,
    pub scroll: UniformListScrollHandle,
    generation: u64,
    cancel: Arc<AtomicBool>,
    folder: Option<FolderData>,
    /// Select these names once the folder lists them (address bar file paths, Open file
    /// location, the items an operation made, OPS-17).
    pub pending_select: Vec<Vec<u8>>,
    /// Group headers the user folded in this tab (TRD LST-4).
    pub collapsed: HashSet<String>,
    /// The Trash view's items (TRD TRS-2).
    trash: Option<Arc<Vec<TrashRow>>>,
    /// The folder view's selection and scroll, kept while a search is shown (TRD SRC-9).
    saved_folder: Option<(Vec<RowKey>, Option<usize>, usize)>,
    pub search_elapsed: Option<Duration>,
    pub search_error: Option<String>,
    pub search_note: Option<String>,
    watched: Option<PathBuf>,
    /// When the watcher last saw a change in this folder (TRD IDX-1 dimming).
    pub changed_at: Option<SystemTime>,
    _task: Option<Task<()>>,
}

impl Tab {
    /// Scrolls so row `r` is on screen (rows and lines differ when grouped).
    pub fn scroll_to_row(&self, r: usize) {
        self.scroll
            .scroll_to_item(self.rows.line_of(r), ScrollStrategy::Nearest);
    }

    fn new(location: Location, sort: SortSpec) -> Tab {
        Tab {
            location,
            history: History::default(),
            query: String::new(),
            scope_everywhere: false,
            flat: false,
            sort,
            rows: Rows::default(),
            status: Status::Loading,
            sel: Selection::new(0),
            scroll: UniformListScrollHandle::new(),
            generation: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            folder: None,
            pending_select: Vec::new(),
            collapsed: HashSet::new(),
            trash: None,
            saved_folder: None,
            search_elapsed: None,
            search_error: None,
            search_note: None,
            watched: None,
            changed_at: None,
            _task: None,
        }
    }

    /// Whether the tab shows search results rather than a folder.
    pub fn is_search(&self) -> bool {
        match self.location {
            // The Trash view's search box filters its items.
            Location::Trash => false,
            Location::Everywhere => true,
            Location::Folder(_) => !self.query.is_empty() || self.flat,
        }
    }

    /// What the list shows, which decides its columns.
    pub fn list_kind(&self) -> ListKind {
        if self.location == Location::Trash {
            ListKind::Trash
        } else if self.is_search() {
            ListKind::Results
        } else {
            ListKind::Folder
        }
    }

    pub fn title(&self) -> String {
        if !self.query.is_empty() && self.location != Location::Trash {
            format!("Search: {}", self.query)
        } else {
            self.location.title()
        }
    }

    fn bump(&mut self) -> (u64, Arc<AtomicBool>) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.generation += 1;
        (self.generation, self.cancel.clone())
    }

    fn saved(&self) -> SavedTab {
        SavedTab {
            location: Some(self.location.clone()),
            query: self.query.clone(),
            sort: self.sort,
        }
    }
}

/// A rubber-band selection in progress (TRD KEY-2), in list content coordinates.
#[derive(Clone)]
pub struct Band {
    pub start: Point<Pixels>,
    pub current: Point<Pixels>,
    pub base: Option<Selection>,
    pub active: bool,
}

pub struct Explorer {
    pub tabs: Vec<Tab>,
    pub active: usize,
    closed: Vec<(Tab, usize)>,
    pub list_focus: FocusHandle,
    pub nav_focus: FocusHandle,
    pub address: Entity<InputState>,
    pub address_editing: bool,
    pub address_note: Option<String>,
    pub completions: Vec<(String, PathBuf)>,
    completion_task: Option<Task<()>>,
    pub search: Entity<InputState>,
    /// Set while the app itself writes the search box, so its events are not user input.
    quiet_search: bool,
    pub nav: NavTree,
    pub nav_scroll: UniformListScrollHandle,
    pub nav_selected: Option<(usize, PathBuf)>,
    pub settings: Settings,
    pub settings_warning: Option<String>,
    pub session: Session,
    pub hub: Entity<IndexHub>,
    watch: Entity<WatchHub>,
    pub free_space: Option<(PathBuf, u64, u64)>,
    free_task: Option<Task<()>>,
    type_ahead: (String, Instant),
    pub band: Option<Band>,
    /// The list body's bounds on screen, from the last paint.
    pub list_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Set by a row's mouse-down so the list's empty-space handler leaves it alone.
    pub row_clicked: bool,
    /// A click on the name of the only selected item: renaming starts if no second click
    /// follows (TRD KEY-9).
    pub(crate) slow_click: Option<(PathBuf, Task<()>)>,
    save_task: Option<Task<()>>,
    tree_tasks: HashMap<PathBuf, Task<()>>,
    /// The app's job queue, undo history and in-app clipboard (TRD 5.7).
    pub jobs: Entity<JobHub>,
    pub devices: Entity<crate::devices::DeviceHub>,
    pub renaming: Option<Renaming>,
    /// Files in ~/Templates, for New ▸ (TRD CTX-9).
    pub templates: Vec<PathBuf>,
    /// The drag target under the pointer and the timer that opens it (DND-6).
    pub drag_hover: DragHover,
    /// Shared with the drag chip: the target's name and whether it is on the same drive.
    pub drag_label: DragLabel,
    _subs: Vec<Subscription>,
}

/// How the window was asked to start.
#[derive(Clone, Debug, Default)]
pub struct Launch {
    pub folders: Vec<PathBuf>,
    /// Files to show selected in their folders.
    pub select: Vec<PathBuf>,
    pub query: Option<String>,
    /// Open Properties for `select` (FileManager1's ShowItemProperties).
    pub properties: bool,
}

impl Explorer {
    pub fn new(launch: Launch, window: &mut Window, cx: &mut Context<Self>) -> Explorer {
        let (settings, settings_warning) = settings::load::<Settings>(&settings::settings_path());
        let (mut session, session_warning) = settings::load::<Session>(&settings::session_path());
        if let Some(w) = session_warning {
            log::warn!("{w}; using the defaults");
        }
        if session.pins.is_none() {
            let mut pins = vec![Pin {
                label: "Home".into(),
                path: places::home(),
            }];
            pins.extend(places::user_dirs().into_iter().map(|d| Pin {
                label: d.label,
                path: d.path,
            }));
            session.pins = Some(pins);
        }
        let hub = IndexHub::global(cx);
        let watch = WatchHub::global(cx);
        let jobs = JobHub::global(cx);
        let devices = crate::devices::DeviceHub::global(cx);
        let address =
            cx.new(|cx| InputState::new(window, cx).placeholder("Type a path or a search"));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let mut subs = vec![
            cx.observe(&hub, |this, _, cx| this.index_changed(cx)),
            cx.subscribe(&watch, |this, _, ev: &DirsChanged, cx| {
                this.dirs_changed(&ev.0, cx)
            }),
            cx.subscribe_in(&search, window, Self::search_event),
            cx.subscribe_in(&address, window, Self::address_event),
            cx.subscribe_in(&jobs, window, Self::job_event),
            cx.observe(&jobs, |_, _, cx| cx.notify()),
            // Drives plugged in, mounted or removed (DEV-2).
            cx.observe(&devices, |this, _, cx| {
                this.load_nav_roots(cx);
                cx.notify();
            }),
        ];
        subs.push(cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.check_clipboard(cx);
                crate::apps::AppsHub::global(cx).update(cx, |h, cx| h.reload(cx));
                this.hub.update(cx, |h, cx| h.rescan_if_stale(cx));
                // Network folders do not report changes; refresh on focus (TRD 7.4).
                let watch_limited = this.watch.read(cx).limited;
                if watch_limited {
                    this.refresh_current(false, window, cx);
                }
            }
        }));
        subs.push(cx.observe_window_appearance(window, |this, window, cx| {
            crate::theme::apply(this.settings.theme, window.appearance(), cx);
        }));

        let mut this = Explorer {
            tabs: Vec::new(),
            active: 0,
            closed: Vec::new(),
            list_focus: cx.focus_handle(),
            nav_focus: cx.focus_handle(),
            address,
            address_editing: false,
            address_note: None,
            completions: Vec::new(),
            completion_task: None,
            search,
            quiet_search: false,
            nav: NavTree::default(),
            nav_scroll: UniformListScrollHandle::new(),
            nav_selected: None,
            settings,
            settings_warning,
            session,
            hub,
            watch,
            free_space: None,
            free_task: None,
            type_ahead: (String::new(), Instant::now()),
            band: None,
            list_bounds: Rc::new(Cell::new(Bounds::default())),
            row_clicked: false,
            slow_click: None,
            save_task: None,
            tree_tasks: HashMap::new(),
            jobs,
            devices: devices.clone(),
            renaming: None,
            templates: Vec::new(),
            drag_hover: None,
            drag_label: Rc::default(),
            _subs: subs,
        };
        this.load_nav_roots(cx);
        let templates = services::read_templates();
        cx.spawn(async move |this, cx| {
            if let Ok(t) = templates.recv().await {
                let _ = this.update(cx, |e, _| e.templates = t);
            }
        })
        .detach();

        // Tabs: the launch request, else the saved session, else the default location.
        let mut opened = false;
        for f in &launch.folders {
            this.add_tab(Location::Folder(f.clone()), window, cx);
            opened = true;
        }
        for f in &launch.select {
            if let (Some(dir), Some(name)) = (f.parent(), f.file_name()) {
                this.add_tab(Location::Folder(dir.to_path_buf()), window, cx);
                let i = this.tabs.len() - 1;
                this.tabs[i].pending_select =
                    vec![everyfile_fs::path_bytes(Path::new(name)).to_vec()];
                opened = true;
            }
        }
        if let Some(q) = &launch.query {
            this.add_tab(Location::Everywhere, window, cx);
            let i = this.tabs.len() - 1;
            this.tabs[i].query = q.clone();
            opened = true;
        }
        if !opened && this.settings.restore_tabs {
            let saved = this.session.tabs.clone();
            for t in saved {
                let Some(loc) = t.location else { continue };
                this.add_tab(loc, window, cx);
                let i = this.tabs.len() - 1;
                this.tabs[i].sort = t.sort;
                this.tabs[i].query = t.query;
            }
            if !this.tabs.is_empty() {
                this.active = this.session.active_tab.min(this.tabs.len() - 1);
            }
        }
        if this.tabs.is_empty() {
            let loc = this.default_location();
            this.add_tab(loc, window, cx);
        }
        if launch.query.is_some() {
            this.active = this.tabs.len() - 1;
        }
        for i in 0..this.tabs.len() {
            this.load(i, cx);
        }
        this.tab_switched(window, cx);
        this.list_focus.focus(window, cx);
        if launch.properties && !launch.select.is_empty() {
            let paths = launch.select.clone();
            // Once the window's dialog layer exists.
            cx.defer_in(window, move |this, window, cx| {
                this.properties_of(paths, window, cx)
            });
        }
        this
    }

    // -----------------------------------------------------------------------------------
    // Tabs
    // -----------------------------------------------------------------------------------

    pub fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    fn default_location(&self) -> Location {
        let d = self.settings.default_location.trim();
        if d.is_empty() {
            Location::Folder(places::home())
        } else {
            match address::interpret(d, None, &places::home(), |_| false) {
                Typed::Path(p) => Location::Folder(p),
                Typed::Search(_) => Location::Folder(places::home()),
            }
        }
    }

    fn add_tab(&mut self, location: Location, _window: &mut Window, _cx: &mut Context<Self>) {
        let sort = SortSpec::default();
        self.tabs.push(Tab::new(location, sort));
    }

    pub fn new_tab(
        &mut self,
        location: Option<Location>,
        activate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let loc = location.unwrap_or_else(|| self.default_location());
        let at = (self.active + 1).min(self.tabs.len());
        self.tabs.insert(at, Tab::new(loc, SortSpec::default()));
        self.load(at, cx);
        if activate {
            self.active = at;
            self.tab_switched(window, cx);
            self.list_focus.focus(window, cx);
        } else if at <= self.active {
            self.active += 1;
        }
        self.save_session_soon(cx);
        cx.notify();
    }

    pub fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        if self.tabs.len() == 1 {
            // Closing the last tab closes the window (TRD TAB-2).
            self.save_session(window, cx);
            window.remove_window();
            return;
        }
        let mut tab = self.tabs.remove(ix);
        tab.cancel.store(true, Ordering::Relaxed);
        if let Some(w) = tab.watched.take() {
            self.watch.update(cx, |h, _| h.unwatch(&w));
        }
        tab._task = None;
        self.closed.push((tab, ix));
        if self.closed.len() > 20 {
            self.closed.remove(0);
        }
        if self.active > ix || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        self.tab_switched(window, cx);
        self.save_session_soon(cx);
        cx.notify();
    }

    pub fn close_other_tabs(&mut self, keep: usize, window: &mut Window, cx: &mut Context<Self>) {
        let mut i = self.tabs.len();
        while i > 0 {
            i -= 1;
            if i != keep {
                let keep_now = if i < keep { keep - 1 } else { keep };
                self.close_tab(i, window, cx);
                let _ = keep_now;
            }
        }
    }

    pub fn close_tabs_right(&mut self, of: usize, window: &mut Window, cx: &mut Context<Self>) {
        while self.tabs.len() > of + 1 {
            let last = self.tabs.len() - 1;
            self.close_tab(last, window, cx);
        }
    }

    pub fn duplicate_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let src = &self.tabs[ix];
        let mut t = Tab::new(src.location.clone(), src.sort);
        t.history = src.history.clone();
        t.query = src.query.clone();
        t.flat = src.flat;
        self.tabs.insert(ix + 1, t);
        self.load(ix + 1, cx);
        self.active = ix + 1;
        self.tab_switched(window, cx);
        cx.notify();
    }

    pub fn reopen_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((mut tab, at)) = self.closed.pop() else {
            return;
        };
        tab.cancel = Arc::new(AtomicBool::new(false));
        let at = at.min(self.tabs.len());
        self.tabs.insert(at, tab);
        self.active = at;
        self.load(at, cx);
        self.tab_switched(window, cx);
        cx.notify();
    }

    pub fn activate_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix < self.tabs.len() && ix != self.active {
            self.active = ix;
            self.tab_switched(window, cx);
            self.save_session_soon(cx);
            cx.notify();
        }
    }

    pub fn move_tab(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if from == to || from >= self.tabs.len() || to >= self.tabs.len() {
            return;
        }
        let active_loc = self.active;
        let t = self.tabs.remove(from);
        self.tabs.insert(to, t);
        self.active = if active_loc == from {
            to
        } else if from < active_loc && to >= active_loc {
            active_loc - 1
        } else if from > active_loc && to <= active_loc {
            active_loc + 1
        } else {
            active_loc
        };
        self.save_session_soon(cx);
        cx.notify();
    }

    /// Puts the active tab's text into the address bar and search box.
    fn tab_switched(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.address_editing = false;
        self.address_note = None;
        self.completions.clear();
        let q = self.tab().query.clone();
        self.set_search_text(&q, window, cx);
        self.update_window_title(window);
        self.reveal_in_tree(cx);
        self.update_free_space(cx);
    }

    fn update_window_title(&self, window: &mut Window) {
        window.set_window_title(&format!("{} — Everyfile", self.tab().title()));
    }

    fn set_search_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.quiet_search = true;
        let text = text.to_string();
        self.search
            .update(cx, |s, cx| s.set_value(text, window, cx));
        self.quiet_search = false;
    }

    // -----------------------------------------------------------------------------------
    // Navigation
    // -----------------------------------------------------------------------------------

    /// Opens `loc` in the active tab, recording history.
    pub fn navigate(&mut self, loc: Location, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.tab_mut();
        if tab.location == loc && tab.query.is_empty() && !tab.flat {
            return;
        }
        let from = tab.location.clone();
        tab.history.leave(from);
        self.go_to(loc, window, cx);
    }

    /// Moves the active tab to `loc` without touching history.
    fn go_to(&mut self, loc: Location, window: &mut Window, cx: &mut Context<Self>) {
        let ix = self.active;
        let tab = &mut self.tabs[ix];
        let previous = tab.location.clone();
        tab.location = loc;
        tab.query.clear();
        tab.flat = false;
        tab.scope_everywhere = false;
        tab.saved_folder = None;
        tab.folder = None;
        tab.rows = Rows::default();
        tab.sel = Selection::new(0);
        tab.scroll = UniformListScrollHandle::new();
        // Coming back up selects the folder we came from, as Windows does.
        if let (Location::Folder(prev), Location::Folder(now)) = (&previous, &tab.location)
            && prev.parent() == Some(now.as_path())
            && let Some(name) = prev.file_name()
        {
            tab.pending_select = vec![everyfile_fs::path_bytes(Path::new(name)).to_vec()];
        }
        tab.trash = None;
        tab.collapsed.clear();
        self.renaming = None;
        self.set_search_text("", window, cx);
        self.address_editing = false;
        self.address_note = None;
        self.load(ix, cx);
        self.update_window_title(window);
        self.reveal_in_tree(cx);
        self.update_free_space(cx);
        self.save_session_soon(cx);
        cx.notify();
    }

    pub fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.history_step(true, 1, window, cx);
    }

    pub fn go_forward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.history_step(false, 1, window, cx);
    }

    pub fn history_step(
        &mut self,
        back: bool,
        steps: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = self.tab_mut();
        // In a search, Back first returns to the folder (TRD SRC-9).
        if back && !tab.query.is_empty() && steps == 1 {
            self.clear_search(window, cx);
            return;
        }
        let cur = tab.location.clone();
        let to = if back {
            tab.history.back_by(cur, steps)
        } else {
            tab.history.forward_by(cur, steps)
        };
        if let Some(to) = to {
            self.go_to(to, window, cx);
        }
    }

    pub fn go_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(up) = self.tab().location.up() {
            self.navigate(up, window, cx);
        }
    }

    /// Re-reads the folder, or reruns the search (and rescans the index on F5, TRD 5.6).
    pub fn refresh_current(&mut self, rescan: bool, _window: &mut Window, cx: &mut Context<Self>) {
        let ix = self.active;
        if self.tabs[ix].is_search() && rescan {
            self.hub.update(cx, |h, cx| h.rescan(cx));
        }
        self.load(ix, cx);
        self.update_free_space(cx);
    }

    /// Starts reading the tab's folder or running its search.
    fn load(&mut self, ix: usize, cx: &mut Context<Self>) {
        // Keep the folder watched while it is any tab's location; the Trash view watches
        // the home trash's info folder.
        let want = match &self.tabs[ix].location {
            Location::Trash => Some(self.jobs.read(cx).trash_cfg().home.join("info")),
            l => l.folder().map(Path::to_path_buf),
        };
        if self.tabs[ix].watched != want {
            if let Some(old) = self.tabs[ix].watched.take() {
                self.watch.update(cx, |h, _| h.unwatch(&old));
            }
            if let Some(new) = &want {
                self.watch.update(cx, |h, _| h.watch(new));
            }
            self.tabs[ix].watched = want;
        }
        if self.tabs[ix].location == Location::Trash {
            self.load_trash(ix, cx);
        } else if self.tabs[ix].is_search() {
            self.run_search(ix, cx);
        } else {
            self.load_folder(ix, cx);
        }
    }

    /// Re-reads a tab's folder, search or trash.
    pub fn reload_tab(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.load(ix, cx);
    }

    /// The active folder tab's listing.
    pub fn listing(&self) -> Option<&Arc<Vec<Entry>>> {
        let tab = self.tab();
        if tab.is_search() {
            return None;
        }
        tab.folder.as_ref().map(|f| &f.entries)
    }

    /// Lists every trash folder (TRD TRS-2).
    pub fn load_trash(&mut self, ix: usize, cx: &mut Context<Self>) {
        let tab = &mut self.tabs[ix];
        let (generation, _) = tab.bump();
        if tab.trash.is_none() {
            tab.status = Status::Loading;
        }
        let rx = services::read_trash(self.jobs.read(cx).trash_cfg());
        self.tabs[ix]._task = Some(cx.spawn(async move |this, cx| {
            let Ok(items) = rx.recv().await else { return };
            let _ = this.update(cx, |this, cx| {
                let Some(ix) = this.tabs.iter().position(|t| t.generation == generation) else {
                    return;
                };
                this.tabs[ix].trash = Some(Arc::new(items));
                this.tabs[ix].status = Status::Ready;
                this.rebuild_trash_rows(ix);
                cx.notify();
            });
        }));
    }

    fn rebuild_trash_rows(&mut self, ix: usize) {
        let by = self.session.group_by;
        let tab = &mut self.tabs[ix];
        if let Some(items) = tab.trash.clone() {
            let rows = Rows::trash(items, &tab.query, tab.sort).grouped(by, &tab.collapsed);
            Self::replace_rows(tab, rows);
        }
    }

    fn load_folder(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(dir) = self.tabs[ix].location.folder().map(Path::to_path_buf) else {
            return;
        };
        let tab = &mut self.tabs[ix];
        let (generation, cancel) = tab.bump();
        if tab.folder.is_none() {
            tab.status = Status::Loading;
        }
        let rx = services::read_folder(dir.clone(), cancel);
        tab._task = Some(cx.spawn(async move |this, cx| {
            while let Ok(msg) = rx.recv().await {
                let done = matches!(msg, ListingMsg::Full { .. } | ListingMsg::Failed(_));
                let ok = this.update(cx, |this, cx| {
                    let Some(ix) = this.tabs.iter().position(|t| t.generation == generation) else {
                        return;
                    };
                    this.folder_arrived(ix, msg, cx);
                });
                if ok.is_err() || done {
                    break;
                }
            }
        }));
    }

    fn folder_arrived(&mut self, ix: usize, msg: ListingMsg, cx: &mut Context<Self>) {
        let tab = &mut self.tabs[ix];
        match msg {
            ListingMsg::Failed(e) => {
                tab.status = Status::Failed(e);
                tab.folder = None;
                tab.rows = Rows::default();
                tab.sel = Selection::new(0);
            }
            ListingMsg::Names(entries) => {
                tab.folder = Some(FolderData {
                    entries: Arc::new(entries),
                    resolved: None,
                });
                tab.status = Status::Ready;
                self.rebuild_folder_rows(ix, cx);
            }
            ListingMsg::Full { entries, resolved } => {
                tab.folder = Some(FolderData {
                    entries: Arc::new(entries),
                    resolved,
                });
                tab.status = Status::Ready;
                self.rebuild_folder_rows(ix, cx);
            }
        }
        cx.notify();
    }

    /// Rebuilds a folder tab's rows from its listing, keeping the selection.
    fn rebuild_folder_rows(&mut self, ix: usize, cx: &mut Context<Self>) {
        let show_hidden = self.session.show_hidden;
        let by = self.session.group_by;
        let snap = self.hub.read(cx).snapshot.clone();
        let tab = &mut self.tabs[ix];
        if tab.is_search() {
            return;
        }
        let (Some(folder), Some(dir)) = (&tab.folder, tab.location.folder()) else {
            return;
        };
        let sizes = match (&snap, &folder.resolved) {
            (Some(s), Some(r)) => index_dir_sizes(s, r),
            _ => HashMap::new(),
        };
        let rows = Rows::folder(
            dir.to_path_buf(),
            folder.entries.clone(),
            show_hidden,
            tab.sort,
            Arc::new(sizes),
        )
        .grouped(by, &tab.collapsed);
        Self::replace_rows(tab, rows);
    }

    /// Swaps in new rows, carrying the selection and focus over by key.
    fn replace_rows(tab: &mut Tab, rows: Rows) {
        let keys = tab.rows.keys(tab.sel.rows());
        let focus_key = tab
            .sel
            .focus
            .filter(|&f| f < tab.rows.len())
            .map(|f| tab.rows.key(f));
        let anchor_key = tab
            .sel
            .anchor
            .filter(|&f| f < tab.rows.len())
            .map(|f| tab.rows.key(f));
        let mut sel = Selection::new(rows.len());
        for r in rows.positions(&keys) {
            sel.toggle(r);
        }
        sel.focus = focus_key.and_then(|k| rows.find(&k));
        sel.anchor = anchor_key.and_then(|k| rows.find(&k)).or(sel.focus);
        if !tab.pending_select.is_empty() {
            let found: Vec<usize> = tab
                .pending_select
                .iter()
                .filter_map(|n| rows.find(&RowKey::Name(n.clone().into())))
                .collect();
            // Not listed yet (names arrive before metadata): try again next time.
            if !found.is_empty() {
                tab.pending_select.clear();
                sel = Selection::new(rows.len());
                for &r in &found {
                    sel.toggle(r);
                }
                let first = *found.iter().min().expect("not empty");
                sel.focus = Some(first);
                sel.anchor = Some(first);
                tab.scroll
                    .scroll_to_item(rows.line_of(first), ScrollStrategy::Center);
            }
        }
        tab.rows = rows;
        tab.sel = sel;
    }

    // -----------------------------------------------------------------------------------
    // Search
    // -----------------------------------------------------------------------------------

    fn search_event(
        &mut self,
        input: &Entity<InputState>,
        ev: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.quiet_search {
            return;
        }
        match ev {
            InputEvent::Change => {
                let text = input.read(cx).value().to_string();
                self.set_query(text, window, cx);
            }
            InputEvent::PressEnter { .. } => {
                // Enter moves into the results, the first one selected.
                let tab = self.tab_mut();
                if !tab.rows.is_empty() && tab.sel.is_empty() {
                    tab.sel.select_only(0);
                }
                self.list_focus.focus(window, cx);
                cx.notify();
            }
            _ => {}
        }
    }

    /// Sets the active tab's query and runs it, or returns to the folder when empty.
    pub fn set_query(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let ix = self.active;
        if self.tabs[ix].location == Location::Trash {
            self.tabs[ix].query = text;
            self.rebuild_trash_rows(ix);
            self.update_window_title(window);
            cx.notify();
            return;
        }
        let tab = &mut self.tabs[ix];
        let was_search = tab.is_search();
        if !was_search && !text.is_empty() {
            // Remember the folder view to come back to (TRD SRC-9).
            tab.saved_folder = Some((
                tab.rows.keys(tab.sel.rows()),
                tab.sel.focus,
                top_index(&tab.scroll),
            ));
        }
        tab.query = text;
        if tab.is_search() {
            self.run_search(ix, cx);
        } else {
            self.restore_folder_view(ix, cx);
        }
        self.update_window_title(window);
        cx.notify();
    }

    fn restore_folder_view(&mut self, ix: usize, cx: &mut Context<Self>) {
        let tab = &mut self.tabs[ix];
        tab.bump();
        tab.search_elapsed = None;
        tab.search_error = None;
        tab.search_note = None;
        tab.status = if tab.folder.is_some() {
            Status::Ready
        } else {
            Status::Loading
        };
        tab.rows = Rows::default();
        tab.sel = Selection::new(0);
        if tab.folder.is_none() {
            self.load_folder(ix, cx);
            return;
        }
        self.rebuild_folder_rows(ix, cx);
        let tab = &mut self.tabs[ix];
        if let Some((keys, focus, top)) = tab.saved_folder.take() {
            let mut sel = Selection::new(tab.rows.len());
            for r in tab.rows.positions(&keys) {
                sel.toggle(r);
            }
            sel.focus = focus.filter(|&f| f < tab.rows.len());
            tab.sel = sel;
            tab.scroll.scroll_to_item_strict(top, ScrollStrategy::Top);
        }
    }

    pub fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_search_text("", window, cx);
        self.tabs[self.active].flat = false;
        self.set_query(String::new(), window, cx);
    }

    /// The search options from the toggles (TRD SRC-2).
    pub fn search_options(&self) -> SearchOptions {
        SearchOptions {
            match_case: self.session.match_case,
            match_path: self.session.match_path,
            regex: self.session.regex,
        }
    }

    fn run_search(&mut self, ix: usize, cx: &mut Context<Self>) {
        let hub = self.hub.read(cx);
        let Some(snap) = hub.snapshot.clone() else {
            let tab = &mut self.tabs[ix];
            tab.status = Status::Searching;
            tab.search_note =
                Some("The index is still loading; results appear when it is ready.".into());
            return;
        };
        let pool = hub.search_pool.clone();
        let opts = self.search_options();
        let tab = &mut self.tabs[ix];
        // Scope: the folder and below, or everything (TRD SRC-8). Trash is left out (SRC-15).
        let mut scope = Scope::everything();
        tab.search_note = None;
        if let (Location::Folder(dir), false) = (&tab.location, tab.scope_everywhere) {
            let resolved = tab
                .folder
                .as_ref()
                .and_then(|f| f.resolved.clone())
                .or_else(|| std::fs::canonicalize(dir).ok());
            match resolved.and_then(|r| snap.index.lookup(everyfile_fs::path_bytes(&r))) {
                Some(id) => scope.within = Some(snap.index.subtree_ranks(id)),
                None => {
                    tab.search_note = Some("This folder is not in the index. Search everywhere instead, or add it to the indexed folders in Settings.".into());
                    tab.status = Status::Ready;
                    tab.rows = Rows::default();
                    tab.sel = Selection::new(0);
                    return;
                }
            }
        }
        let trash = places::home_trash();
        if let Some(t) = std::fs::canonicalize(&trash)
            .ok()
            .and_then(|t| snap.index.lookup(everyfile_fs::path_bytes(&t)))
        {
            scope.exclude.push(snap.index.subtree_ranks(t));
        }
        let (generation, cancel) = tab.bump();
        tab.status = Status::Searching;
        let sort = tab.sort;
        let rx = services::search(
            &pool,
            snap,
            tab.query.clone(),
            opts,
            sort.engine(),
            scope,
            cancel,
        );
        tab._task = Some(cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else { return };
            let _ = this.update(cx, |this, cx| {
                let Some(ix) = this.tabs.iter().position(|t| t.generation == generation) else {
                    return;
                };
                let by = this.session.group_by;
                let tab = &mut this.tabs[ix];
                match result {
                    Ok(Some(found)) => {
                        let rows = Rows::results(found.snap, found.ids, found.highlights, tab.sort)
                            .grouped(by, &tab.collapsed);
                        tab.search_elapsed = Some(found.elapsed);
                        tab.search_error = None;
                        Self::replace_rows(tab, rows);
                        tab.status = Status::Ready;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        tab.search_error = Some(e);
                        tab.status = Status::Ready;
                    }
                }
                cx.notify();
            });
        }));
    }

    fn index_changed(&mut self, cx: &mut Context<Self>) {
        let has_meta = self
            .hub
            .read(cx)
            .snapshot
            .as_ref()
            .is_some_and(|s| s.meta.is_some());
        for ix in 0..self.tabs.len() {
            if self.tabs[ix].is_search() {
                // Rerun on a new snapshot; ids from the old one mean nothing now.
                let current = match &self.tabs[ix].rows.source {
                    crate::model::rows::Source::Results { snap, .. } => Some(snap.scanned_at),
                    _ => None,
                };
                let newest = self
                    .hub
                    .read(cx)
                    .snapshot
                    .as_ref()
                    .map(|s| (s.scanned_at, s.meta.is_some()));
                if current.is_none() || newest.map(|n| n.0) != current || has_meta {
                    self.run_search(ix, cx);
                }
            } else if has_meta {
                self.rebuild_folder_rows(ix, cx);
            }
        }
        cx.notify();
    }

    /// Folders changed on disk: re-read the tabs and tree nodes that show them (TRD LST-7).
    fn dirs_changed(&mut self, dirs: &[PathBuf], cx: &mut Context<Self>) {
        let now = SystemTime::now();
        for ix in 0..self.tabs.len() {
            let hit = self.tabs[ix]
                .watched
                .as_ref()
                .is_some_and(|f| dirs.iter().any(|d| d == f));
            if hit {
                self.tabs[ix].changed_at = Some(now);
                if self.tabs[ix].location == Location::Trash {
                    self.load_trash(ix, cx);
                } else if !self.tabs[ix].is_search() {
                    self.load_folder(ix, cx);
                }
            }
        }
        for d in dirs {
            if self.nav.children.contains_key(d) && self.nav.shown_dirs().contains(d) {
                self.load_tree_children(d.clone(), cx);
            }
        }
        cx.notify();
    }

    pub fn toggle_hidden(&mut self, cx: &mut Context<Self>) {
        self.session.show_hidden = !self.session.show_hidden;
        for ix in 0..self.tabs.len() {
            self.rebuild_folder_rows(ix, cx);
        }
        // The tree shows hidden folders by the same rule.
        let expanded: Vec<PathBuf> = self.nav.children.keys().cloned().collect();
        for d in expanded {
            self.load_tree_children(d, cx);
        }
        self.save_session_soon(cx);
        cx.notify();
    }

    pub fn toggle_flat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ix = self.active;
        if self.tabs[ix].location == Location::Everywhere {
            return;
        }
        let tab = &mut self.tabs[ix];
        tab.flat = !tab.flat;
        if tab.flat {
            tab.saved_folder = Some((
                tab.rows.keys(tab.sel.rows()),
                tab.sel.focus,
                top_index(&tab.scroll),
            ));
            self.run_search(ix, cx);
        } else if tab.query.is_empty() {
            self.restore_folder_view(ix, cx);
        } else {
            self.run_search(ix, cx);
        }
        self.update_window_title(window);
        cx.notify();
    }

    pub fn set_sort(&mut self, sort: SortSpec, cx: &mut Context<Self>) {
        let ix = self.active;
        let tab = &mut self.tabs[ix];
        if tab.is_search() && !sort.col.sorts_results() {
            return;
        }
        tab.sort = sort;
        self.rebuild_rows(ix, cx);
        self.save_session_soon(cx);
        cx.notify();
    }

    /// Rebuilds a tab's rows after a change of order or grouping.
    fn rebuild_rows(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.tabs[ix].location == Location::Trash {
            self.rebuild_trash_rows(ix);
        } else if self.tabs[ix].is_search() {
            self.run_search(ix, cx);
        } else {
            self.rebuild_folder_rows(ix, cx);
        }
    }

    /// Group by for every list (TRD LST-4).
    pub fn set_group_by(&mut self, by: GroupBy, cx: &mut Context<Self>) {
        self.session.group_by = by;
        for ix in 0..self.tabs.len() {
            self.tabs[ix].collapsed.clear();
            self.rebuild_rows(ix, cx);
        }
        self.save_session_soon(cx);
        cx.notify();
    }

    /// Folds or unfolds a group's rows.
    pub fn toggle_group(&mut self, label: String, cx: &mut Context<Self>) {
        let ix = self.active;
        let tab = &mut self.tabs[ix];
        if !tab.collapsed.remove(&label) {
            tab.collapsed.insert(label);
        }
        self.rebuild_rows(ix, cx);
        cx.notify();
    }

    pub fn toggle_search_option(&mut self, which: u8, cx: &mut Context<Self>) {
        match which {
            0 => self.session.match_case = !self.session.match_case,
            1 => self.session.match_path = !self.session.match_path,
            _ => self.session.regex = !self.session.regex,
        }
        for ix in 0..self.tabs.len() {
            if self.tabs[ix].is_search() {
                self.run_search(ix, cx);
            }
        }
        self.save_session_soon(cx);
        cx.notify();
    }

    pub fn toggle_scope(&mut self, cx: &mut Context<Self>) {
        let ix = self.active;
        let tab = &mut self.tabs[ix];
        if tab.location == Location::Everywhere {
            return;
        }
        tab.scope_everywhere = !tab.scope_everywhere;
        if tab.is_search() {
            self.run_search(ix, cx);
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------------------
    // Address bar
    // -----------------------------------------------------------------------------------

    pub fn begin_address_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = match &self.tab().location {
            Location::Folder(p) => p.to_string_lossy().into_owned(),
            Location::Everywhere | Location::Trash => String::new(),
        };
        self.address_editing = true;
        self.address_note = None;
        self.completions.clear();
        self.address.update(cx, |a, cx| {
            a.set_value(text, window, cx);
            a.focus(window, cx);
            a.select_all(window, cx);
        });
        cx.notify();
    }

    pub fn end_address_edit(&mut self, cx: &mut Context<Self>) {
        self.address_editing = false;
        self.completions.clear();
        cx.notify();
    }

    fn address_event(
        &mut self,
        input: &Entity<InputState>,
        ev: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            InputEvent::PressEnter { .. } => {
                let text = input.read(cx).value().to_string();
                self.submit_address(text, window, cx);
            }
            InputEvent::Blur => {
                // Keep the bar open while the user picks a completion with the mouse.
                if self.completions.is_empty() {
                    self.end_address_edit(cx);
                }
            }
            InputEvent::Change if self.address_editing => {
                let text = input.read(cx).value().to_string();
                self.address_note = None;
                self.complete(text, cx);
            }
            _ => {}
        }
    }

    /// Opens what was typed: a folder, a file's folder with the file selected, or a search
    /// (TRD ADR-3, ADR-4, ADR-6).
    pub fn submit_address(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.tab().location.folder().map(Path::to_path_buf);
        let typed = address::interpret(&text, current.as_deref(), &places::home(), |p| {
            // Relative names are rare; a quick check of the current folder's listing.
            self.tab().folder.as_ref().is_some_and(|f| {
                p.file_name().is_some_and(|n| {
                    f.entries
                        .iter()
                        .any(|e| &*e.name == everyfile_fs::path_bytes(Path::new(n)))
                })
            })
        });
        match typed {
            Typed::Search(q) => {
                self.end_address_edit(cx);
                self.set_search_text(&q, window, cx);
                self.set_query(q, window, cx);
                self.list_focus.focus(window, cx);
            }
            Typed::Path(p) => {
                let rx = services::probe(p.clone());
                cx.spawn_in(window, async move |this, cx| {
                    let Ok(probe) = rx.recv().await else { return };
                    let _ = this.update_in(cx, |this, window, cx| match probe {
                        Probe::Folder => {
                            this.end_address_edit(cx);
                            this.navigate(Location::Folder(p.clone()), window, cx);
                            this.list_focus.focus(window, cx);
                        }
                        Probe::File => {
                            this.end_address_edit(cx);
                            if let (Some(dir), Some(name)) = (p.parent(), p.file_name()) {
                                this.navigate(Location::Folder(dir.to_path_buf()), window, cx);
                                let i = this.active;
                                this.tabs[i].pending_select =
                                    vec![everyfile_fs::path_bytes(Path::new(name)).to_vec()];
                                this.rebuild_folder_rows(i, cx);
                            }
                            this.list_focus.focus(window, cx);
                        }
                        Probe::Missing(why) => {
                            this.address_note = Some(format!("{}: {why}", p.display()));
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
        }
    }

    /// Folder completions for the typed text (TRD ADR-5).
    fn complete(&mut self, text: String, cx: &mut Context<Self>) {
        let current = self.tab().location.folder().map(Path::to_path_buf);
        let Some((dir, prefix)) =
            address::completion_parts(&text, &places::home(), current.as_deref())
        else {
            self.completions.clear();
            return;
        };
        if text.is_empty() || !(text.starts_with('/') || text.starts_with('~')) {
            self.completions.clear();
            cx.notify();
            return;
        }
        let rx = services::read_subfolders(dir, prefix.starts_with('.'));
        self.completion_task = Some(cx.spawn(async move |this, cx| {
            let Ok(Some(dirs)) = rx.recv().await else {
                return;
            };
            let p = prefix.to_lowercase();
            let _ = this.update(cx, |this, cx| {
                if !this.address_editing {
                    return;
                }
                this.completions = dirs
                    .into_iter()
                    .filter(|(n, _)| n.to_lowercase().starts_with(&p))
                    .take(12)
                    .collect();
                cx.notify();
            });
        }));
    }

    // -----------------------------------------------------------------------------------
    // The list: clicks and keys
    // -----------------------------------------------------------------------------------

    pub fn row_mouse_down(
        &mut self,
        row: usize,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let was_focused = self.list_focus.is_focused(window);
        self.list_focus.focus(window, cx);
        self.slow_click = None;
        let on_name = {
            let b = self.list_bounds.get();
            let name_w = self.session.columns.width(crate::model::rows::Col::Name);
            ev.position.x >= b.origin.x + px(32.) && ev.position.x <= b.origin.x + px(8. + name_w)
        };
        let tab = self.tab_mut();
        let m = ev.modifiers;
        let arm = ev.button == MouseButton::Left
            && ev.click_count == 1
            && !m.control
            && !m.shift
            && !m.alt
            && was_focused
            && on_name
            && tab.sel.count() == 1
            && tab.sel.is_selected(row);
        match ev.button {
            MouseButton::Left => {
                if ev.click_count >= 2 && !m.control && !m.shift {
                    tab.sel.select_only(row);
                    self.open_rows(vec![row], false, window, cx);
                    return;
                }
                if m.shift {
                    tab.sel.extend_to(row, m.control);
                } else if m.control {
                    tab.sel.toggle(row);
                } else if !tab.sel.is_selected(row) {
                    tab.sel.select_only(row);
                } else {
                    // Keep a multi-selection until release, so it can be dragged later.
                    tab.sel.focus = Some(row);
                    tab.sel.anchor = Some(row);
                }
            }
            MouseButton::Right => {
                if !tab.sel.is_selected(row) {
                    tab.sel.select_only(row);
                }
            }
            MouseButton::Middle => {
                if tab.rows.is_dir(row) {
                    let p = tab.rows.path(row);
                    self.new_tab(Some(Location::Folder(p)), false, window, cx);
                }
            }
            MouseButton::Navigate(NavigationDirection::Back) => self.go_back(window, cx),
            MouseButton::Navigate(NavigationDirection::Forward) => self.go_forward(window, cx),
        }
        if arm && self.settings.slow_click_rename && self.renaming.is_none() {
            self.arm_slow_click(row, window, cx);
        }
        cx.notify();
    }

    /// Starts renaming `row` after the double-click time unless something else happens
    /// first: another click, a drag, a selection change (TRD KEY-9).
    fn arm_slow_click(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.tab().rows.path(row);
        let wait = cx.background_executor().timer(Duration::from_millis(550));
        let task = cx.spawn_in(window, async move |this, cx| {
            wait.await;
            let _ = this.update_in(cx, |e, window, cx| {
                let Some((armed, _)) = e.slow_click.take() else {
                    return;
                };
                let tab = e.tab();
                let still = tab.sel.count() == 1
                    && tab
                        .sel
                        .rows()
                        .next()
                        .is_some_and(|r| tab.rows.path(r) == armed);
                if still && !cx.has_active_drag() && e.renaming.is_none() {
                    e.rename_selected(window, cx);
                }
            });
        });
        self.slow_click = Some((path, task));
    }

    pub fn row_mouse_up(&mut self, row: usize, ev: &MouseUpEvent, cx: &mut Context<Self>) {
        // A plain click on an item of a multi-selection selects just it, on release.
        let band_moved = self.band.as_ref().is_some_and(|b| b.active);
        let tab = self.tab_mut();
        if ev.button == MouseButton::Left
            && !ev.modifiers.control
            && !ev.modifiers.shift
            && !band_moved
            && tab.sel.count() > 1
            && tab.sel.is_selected(row)
        {
            tab.sel.select_only(row);
            cx.notify();
        }
    }

    pub fn empty_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.list_focus.focus(window, cx);
        match ev.button {
            MouseButton::Left | MouseButton::Right => {
                if !ev.modifiers.control && !ev.modifiers.shift {
                    self.tab_mut().sel.clear();
                }
            }
            MouseButton::Navigate(NavigationDirection::Back) => self.go_back(window, cx),
            MouseButton::Navigate(NavigationDirection::Forward) => self.go_forward(window, cx),
            _ => {}
        }
        cx.notify();
    }

    /// Keys in the list that are not bound actions: arrows, paging, type-ahead.
    pub fn list_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.slow_click = None;
        let k = &ev.keystroke;
        let m = k.modifiers;
        let rows_on_screen = (self.list_bounds.get().size.height
            / px(self.settings.density.row_height()))
        .floor()
        .max(1.) as usize;
        let tab = self.tab_mut();
        let n = tab.rows.len();
        if n == 0 {
            return;
        }
        let cur = tab.sel.focus.unwrap_or(0);
        let target = match k.key.as_str() {
            "down" => Some(if tab.sel.focus.is_none() {
                0
            } else {
                (cur + 1).min(n - 1)
            }),
            "up" => Some(cur.saturating_sub(1)),
            "home" => Some(0),
            "end" => Some(n - 1),
            "pagedown" => Some((cur + rows_on_screen.saturating_sub(1)).min(n - 1)),
            "pageup" => Some(cur.saturating_sub(rows_on_screen.saturating_sub(1))),
            "space" if m.control => {
                if let Some(f) = tab.sel.focus {
                    tab.sel.toggle(f);
                    cx.notify();
                }
                cx.stop_propagation();
                return;
            }
            _ => None,
        };
        if let Some(t) = target {
            if m.alt || m.platform {
                return;
            }
            tab.sel.move_to(t, m.shift, m.control);
            tab.scroll_to_row(t);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        // Type-ahead (TRD KEY-7): letters jump to a name, or start a search if so set.
        if m.control || m.alt || m.platform {
            return;
        }
        let Some(ch) = k
            .key_char
            .clone()
            .filter(|c| !c.is_empty() && !c.chars().any(char::is_control))
        else {
            return;
        };
        if self.settings.typing_searches {
            self.search.update(cx, |s, cx| {
                s.set_value(ch.clone(), window, cx);
                s.focus(window, cx);
            });
            self.set_query(ch, window, cx);
            cx.stop_propagation();
            return;
        }
        if self.type_ahead.1.elapsed() > Duration::from_secs(1) {
            self.type_ahead.0.clear();
        }
        self.type_ahead.0.push_str(&ch.to_lowercase());
        self.type_ahead.1 = Instant::now();
        let typed = self.type_ahead.0.clone();
        let tab = self.tab_mut();
        // Repeating one letter cycles through names starting with it, as Windows does.
        let cycling = typed.chars().count() > 1 && typed.chars().all(|c| typed.starts_with(c));
        let (needle, start) = if cycling {
            (typed.chars().next().unwrap().to_string(), cur + 1)
        } else {
            (typed, cur)
        };
        let found = (0..n).map(|i| (start + i) % n).find(|&r| {
            String::from_utf8_lossy(tab.rows.name_bytes(r))
                .to_lowercase()
                .starts_with(&needle)
        });
        if let Some(r) = found {
            tab.sel.select_only(r);
            tab.scroll_to_row(r);
            cx.notify();
        }
        cx.stop_propagation();
    }

    /// Opens rows: folders navigate (one) or open in tabs; files open in their default
    /// apps; programs ask first (TRD KEY-4, OPN-1, OPN-4).
    pub fn open_rows(
        &mut self,
        rows: Vec<usize>,
        new_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = self.tab();
        let dirs: Vec<PathBuf> = rows
            .iter()
            .filter(|&&r| tab.rows.is_dir(r))
            .map(|&r| tab.rows.path(r))
            .collect();
        let files: Vec<(PathBuf, bool)> = rows
            .iter()
            .filter(|&&r| !tab.rows.is_dir(r))
            .map(|&r| {
                (
                    tab.rows.path(r),
                    tab.rows.entry(r).is_some_and(|e| e.is_executable()),
                )
            })
            .collect();
        if dirs.len() == 1 && files.is_empty() && !new_tab {
            self.navigate(Location::Folder(dirs[0].clone()), window, cx);
            return;
        }
        for d in dirs {
            self.new_tab(Some(Location::Folder(d)), false, window, cx);
        }
        if files.is_empty() {
            return;
        }
        if files.len() > 10 && self.settings.confirm_many_opens {
            let n = files.len();
            let paths: Vec<PathBuf> = files.into_iter().map(|f| f.0).collect();
            window.open_alert_dialog(cx, move |alert, _, _| {
                let paths = paths.clone();
                alert
                    .title(format!("Open {n} files?"))
                    .description("Each file opens in its default app.")
                    .show_cancel(true)
                    .ok_text("Open all")
                    .on_ok(move |_, _, cx| {
                        for p in &paths {
                            cx.open_with_system(p);
                        }
                        true
                    })
            });
            return;
        }
        for (path, exec) in files {
            if exec || everyfile_fs::mime::is_desktop_entry(&path) {
                crate::dialogs::confirm_run(path, window, cx);
            } else if !self.check_exists(&path, cx) {
                continue;
            } else {
                cx.open_with_system(&path);
            }
        }
    }

    /// A search result is checked on disk before acting on it (TRD ARCH-6, SRC-11).
    fn check_exists(&mut self, path: &Path, cx: &mut Context<Self>) -> bool {
        if !self.tab().is_search() || std::fs::symlink_metadata(path).is_ok() {
            return true;
        }
        let ix = self.active;
        let tab = &mut self.tabs[ix];
        tab.search_error = Some(format!(
            "{} no longer exists; the index is being refreshed.",
            path.display()
        ));
        self.hub.update(cx, |h, cx| h.rescan(cx));
        false
    }

    pub fn open_selected(&mut self, new_tab: bool, window: &mut Window, cx: &mut Context<Self>) {
        let rows: Vec<usize> = self.tab().sel.rows().collect();
        let rows = if rows.is_empty() {
            self.tab().sel.focus.into_iter().collect()
        } else {
            rows
        };
        if rows.is_empty() {
            return;
        }
        // Ctrl+Enter on a search result opens its folder with the item selected.
        if new_tab && self.tab().is_search() && rows.len() == 1 && !self.tab().rows.is_dir(rows[0])
        {
            let p = self.tab().rows.path(rows[0]);
            self.open_location_of(p, window, cx);
            return;
        }
        self.open_rows(rows, new_tab, window, cx);
    }

    /// Open file location: the item's folder in a new tab, the item selected (TRD CTX-5).
    pub fn open_location_of(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
            return;
        };
        self.new_tab(Some(Location::Folder(dir.to_path_buf())), true, window, cx);
        let i = self.active;
        self.tabs[i].pending_select = vec![everyfile_fs::path_bytes(Path::new(name)).to_vec()];
    }

    pub fn selected_paths(&self) -> Vec<PathBuf> {
        let tab = self.tab();
        let mut rows: Vec<usize> = tab.sel.rows().collect();
        if rows.is_empty() {
            rows.extend(tab.sel.focus);
        }
        rows.into_iter().map(|r| tab.rows.path(r)).collect()
    }

    /// Copies text to the clipboard (Copy path: one absolute path per line, TRD 5.6).
    pub fn copy_text(&self, text: String, cx: &mut Context<Self>) {
        if !text.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    pub fn copy_paths(&self, cx: &mut Context<Self>) {
        let text = self
            .selected_paths()
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("\n");
        self.copy_text(text, cx);
    }

    // -----------------------------------------------------------------------------------
    // Rubber band (TRD KEY-2)
    // -----------------------------------------------------------------------------------

    /// Converts a window position to list content coordinates (scroll included).
    pub fn to_content(&self, pos: Point<Pixels>) -> Point<Pixels> {
        let b = self.list_bounds.get();
        let offset = self.tab().scroll.0.borrow().base_handle.offset();
        point(pos.x - b.origin.x, pos.y - b.origin.y - offset.y)
    }

    pub fn band_start(&mut self, pos: Point<Pixels>, ctrl: bool) {
        let p = self.to_content(pos);
        let base = ctrl.then(|| self.tab().sel.clone());
        self.band = Some(Band {
            start: p,
            current: p,
            base,
            active: false,
        });
    }

    pub fn band_move(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(mut band) = self.band.clone() else {
            return;
        };
        let p = self.to_content(pos);
        band.current = p;
        if !band.active
            && ((p.x - band.start.x).abs() > px(4.) || (p.y - band.start.y).abs() > px(4.))
        {
            band.active = true;
        }
        if band.active {
            let h = self.settings.density.row_height();
            let top = f32::from(band.start.y.min(band.current.y)).max(0.);
            let bottom = f32::from(band.start.y.max(band.current.y)).max(0.);
            let lines = self.tab().rows.line_count();
            let first = ((top / h).floor() as usize).min(lines);
            let last = ((bottom / h).floor() as usize + 1).min(lines);
            let base = band.base.clone();
            let tab = self.tab_mut();
            let rows = tab.rows.rows_on_lines(first, last);
            tab.sel.set_rows(base.as_ref(), rows);
            // Scroll when the pointer nears an edge.
            let b = self.list_bounds.get();
            let tab = self.tab_mut();
            if pos.y < b.origin.y + px(12.) {
                let t = top_index(&tab.scroll).saturating_sub(1);
                tab.scroll.scroll_to_item(t, ScrollStrategy::Top);
            } else if pos.y > b.origin.y + b.size.height - px(12.) && last < lines {
                tab.scroll.scroll_to_item(last, ScrollStrategy::Nearest);
            }
        }
        self.band = Some(band);
        cx.notify();
    }

    pub fn band_end(&mut self, cx: &mut Context<Self>) {
        if self.band.take().is_some() {
            cx.notify();
        }
    }

    // -----------------------------------------------------------------------------------
    // Navigation pane
    // -----------------------------------------------------------------------------------

    fn load_nav_roots(&mut self, cx: &App) {
        self.nav.pins = self
            .session
            .pins
            .clone()
            .unwrap_or_default()
            .into_iter()
            .map(|p| NavRoot {
                label: p.label,
                path: Some(p.path),
                kind: RootKind::Pin,
            })
            .collect();
        #[cfg(feature = "screenshot")]
        if crate::shot::active() {
            // A stand-in, so no real volume name appears in a picture (TRD APP-8).
            self.nav.devices = vec![NavRoot {
                label: "Local disk".into(),
                path: Some(PathBuf::from("/")),
                kind: RootKind::Device(everyfile_fs::devices::VolumeKind::Root),
            }];
            return;
        }
        let entries = &self.devices.read(cx).entries;
        self.nav.devices = if entries.is_empty() {
            // Before the devices thread's first answer: the mount table alone.
            everyfile_fs::devices::volumes()
                .unwrap_or_default()
                .into_iter()
                .map(|v| NavRoot {
                    label: v.label,
                    path: Some(v.mount_point),
                    kind: RootKind::Device(v.kind),
                })
                .collect()
        } else {
            entries
                .iter()
                .filter_map(|e| match (&e.volume, &e.block) {
                    (Some(v), _) => Some(NavRoot {
                        label: v.label.clone(),
                        path: Some(v.mount_point.clone()),
                        kind: RootKind::Device(v.kind),
                    }),
                    (None, Some(b)) => Some(NavRoot {
                        label: b.display_name(),
                        path: None,
                        kind: RootKind::Unmounted(b.object_path.clone()),
                    }),
                    _ => None,
                })
                .collect()
        };
    }

    /// Mounts a drive listed in the navigation pane and opens it (DEV-3).
    pub fn mount_and_open(&mut self, block: String, window: &mut Window, cx: &mut Context<Self>) {
        let rx = self.devices.read(cx).mount(block);
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = rx.recv().await else { return };
            let _ = this.update_in(cx, |e, window, cx| match result {
                Ok(path) => e.navigate(Location::Folder(path), window, cx),
                Err(msg) => {
                    window.push_notification(format!("Could not open the drive. {msg}"), cx)
                }
            });
        })
        .detach();
    }

    /// Ejects the volume at `path` (DEV-4). Tabs showing it move to the home folder first,
    /// so nothing in the app keeps it busy.
    pub fn eject(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let busy = self.jobs.read(cx).jobs.iter().any(|j| j.touches(&path));
        if busy {
            window.push_notification(
                "A file operation on this drive is still running. Wait for it to finish, or stop it, then eject.",
                cx,
            );
            return;
        }
        let home = places::home();
        for ix in 0..self.tabs.len() {
            let on_it = self.tabs[ix]
                .location
                .folder()
                .is_some_and(|f| f.starts_with(&path));
            if on_it {
                let active = self.active;
                self.active = ix;
                self.navigate(Location::Folder(home.clone()), window, cx);
                self.active = active;
            }
        }
        let rx = self.devices.read(cx).eject(path.clone());
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        cx.spawn_in(window, async move |_, cx| {
            let Ok(result) = rx.recv().await else { return };
            let _ = cx.update(|window, cx| match result {
                Ok(()) => window.push_notification(format!("“{name}” can be removed safely."), cx),
                Err(msg) => {
                    window.push_notification(format!("“{name}” was not ejected. {msg}"), cx)
                }
            });
        })
        .detach();
    }

    pub fn toggle_tree(&mut self, key: (usize, PathBuf), cx: &mut Context<Self>) {
        let was_shown = self.nav.shown_dirs();
        if let Some(load) = self.nav.toggle(key) {
            self.load_tree_children(load, cx);
        }
        self.sync_tree_watches(was_shown, cx);
        cx.notify();
    }

    fn sync_tree_watches(
        &mut self,
        before: std::collections::HashSet<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let after = self.nav.shown_dirs();
        self.watch.update(cx, |w, _| {
            for d in after.difference(&before) {
                w.watch(d);
            }
            for d in before.difference(&after) {
                w.unwatch(d);
            }
        });
    }

    fn load_tree_children(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        let rx = services::read_subfolders(dir.clone(), self.session.show_hidden);
        let key = dir.clone();
        let task = cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else { return };
            let _ = this.update(cx, |this, cx| {
                this.nav.children.insert(
                    dir.clone(),
                    match result {
                        Some(k) => Children::Loaded(k),
                        None => Children::Failed,
                    },
                );
                this.tree_tasks.remove(&dir);
                cx.notify();
            });
        });
        self.tree_tasks.insert(key, task);
    }

    /// Expands the tree to the current folder and highlights it (TRD NAV-6).
    fn reveal_in_tree(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.tab().location.folder().map(Path::to_path_buf) else {
            self.nav_selected = None;
            return;
        };
        if !self.settings.tree_follows {
            self.nav_selected = None;
            return;
        }
        let before = self.nav.shown_dirs();
        let (load, root) = self.nav.reveal(&dir);
        for d in load {
            self.load_tree_children(d, cx);
        }
        self.sync_tree_watches(before, cx);
        self.nav_selected = root.map(|r| (r, dir));
        if let Some(sel) = &self.nav_selected {
            let rows = self.nav.rows();
            if let Some(i) = rows
                .iter()
                .position(|r| r.root == sel.0 && r.path.as_ref() == Some(&sel.1))
            {
                self.nav_scroll.scroll_to_item(i, ScrollStrategy::Nearest);
            }
        }
    }

    pub fn pin(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let pins = self.session.pins.get_or_insert_with(Vec::new);
        if pins.iter().any(|p| p.path == path) {
            return;
        }
        let label = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        pins.push(Pin { label, path });
        self.load_nav_roots(cx);
        self.save_session_soon(cx);
        cx.notify();
    }

    pub fn unpin(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(pins) = &mut self.session.pins
            && index < pins.len()
        {
            pins.remove(index);
        }
        self.nav.expanded.clear();
        self.load_nav_roots(cx);
        self.save_session_soon(cx);
        cx.notify();
    }

    pub fn move_pin(&mut self, index: usize, up: bool, cx: &mut Context<Self>) {
        if let Some(pins) = &mut self.session.pins {
            let to = if up {
                index.checked_sub(1)
            } else {
                Some(index + 1)
            };
            if let Some(to) = to.filter(|&t| t < pins.len()) {
                pins.swap(index, to);
            }
        }
        self.nav.expanded.clear();
        self.load_nav_roots(cx);
        self.save_session_soon(cx);
        cx.notify();
    }

    pub fn rename_pin(&mut self, index: usize, label: String, cx: &mut Context<Self>) {
        if let Some(p) = self.session.pins.as_mut().and_then(|p| p.get_mut(index))
            && !label.trim().is_empty()
        {
            p.label = label.trim().to_string();
        }
        self.load_nav_roots(cx);
        self.save_session_soon(cx);
        cx.notify();
    }

    // -----------------------------------------------------------------------------------
    // Status, settings, session
    // -----------------------------------------------------------------------------------

    fn update_free_space(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.tab().location.folder().map(Path::to_path_buf) else {
            self.free_space = None;
            return;
        };
        let rx = services::free_space(dir.clone());
        self.free_task = Some(cx.spawn(async move |this, cx| {
            let Ok(Some((free, total))) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.free_space = Some((dir, free, total));
                cx.notify();
            });
        }));
    }

    pub fn watch_limited(&self, cx: &App) -> bool {
        self.watch.read(cx).limited
    }

    pub fn index_status(&self, cx: &App) -> String {
        let hub = self.hub.read(cx);
        match &hub.state {
            IndexState::Loading => "Loading the index…".into(),
            IndexState::Scanning => format!(
                "Indexing… {} entries",
                crate::format::count(hub.progress.entries.load(Ordering::Relaxed) as usize)
            ),
            IndexState::Measuring => "Reading sizes and dates…".into(),
            IndexState::Ready => match hub.snapshot.as_ref() {
                // With the change service the index is kept current (ENG-5).
                Some(s) if hub.watching => {
                    format!(
                        "Index: {} entries, live",
                        crate::format::count(s.index.len())
                    )
                }
                Some(s) => {
                    let at = hub
                        .live_at
                        .filter(|t| *t > s.scanned_at)
                        .unwrap_or(s.scanned_at);
                    format!(
                        "Index: {} entries, {}",
                        crate::format::count(s.index.len()),
                        crate::format::ago(at.elapsed().unwrap_or_default())
                    )
                }
                None => "Index ready".into(),
            },
            IndexState::Failed(e) => format!("Indexing failed: {e}"),
        }
    }

    pub fn apply_settings(&mut self, s: Settings, window: &mut Window, cx: &mut Context<Self>) {
        let theme_changed = s.theme != self.settings.theme;
        self.settings = s;
        if let Err(e) = settings::save(&settings::settings_path(), &self.settings) {
            self.settings_warning = Some(format!("Settings could not be saved: {e}"));
        } else {
            self.settings_warning = None;
        }
        if theme_changed {
            crate::theme::apply(self.settings.theme, window.appearance(), cx);
        }
        self.reveal_in_tree(cx);
        cx.notify();
    }

    pub fn save_session_soon(&mut self, cx: &mut Context<Self>) {
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(800))
                .await;
            let _ = this.update(cx, |this, _| this.write_session());
        }));
    }

    fn write_session(&mut self) {
        self.session.tabs = self.tabs.iter().map(Tab::saved).collect();
        self.session.active_tab = self.active;
        let session = self.session.clone();
        // Written off the UI thread (TRD ROB-1).
        std::thread::spawn(move || {
            if let Err(e) = settings::save(&settings::session_path(), &session) {
                log::warn!("could not save the session: {e}");
            }
        });
    }

    /// Records window size and tabs now (on close and quit).
    pub fn save_session(&mut self, window: &mut Window, _cx: &mut Context<Self>) {
        let b = window.window_bounds();
        self.session.maximized = matches!(b, WindowBounds::Maximized(_));
        let size = b.get_bounds().size;
        if !self.session.maximized {
            self.session.window_width = f32::from(size.width);
            self.session.window_height = f32::from(size.height);
        }
        self.session.tabs = self.tabs.iter().map(Tab::saved).collect();
        self.session.active_tab = self.active;
        if let Err(e) = settings::save(&settings::session_path(), &self.session) {
            log::warn!("could not save the session: {e}");
        }
    }

    pub fn open_in_terminal(&mut self, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        // On a thread: it waits a moment for the activation token (OPN-6).
        let wanted = crate::apps::token_request(cx);
        let configured = self.settings.terminal.clone();
        let (tx, rx) = smol::channel::bounded::<String>(1);
        std::thread::Builder::new()
            .name("everyfile-terminal".into())
            .spawn(move || {
                let dirs = everyfile_desktop::Dirs::from_env();
                let token = crate::apps::token(wanted);
                if let Err(e) =
                    everyfile_desktop::open_terminal(&dirs, &configured, &dir, token.as_deref())
                {
                    let _ = tx.send_blocking(format!("Could not open a terminal: {e}"));
                }
            })
            .ok();
        cx.spawn_in(window, async move |_, cx| {
            if let Ok(msg) = rx.recv().await {
                let _ = cx.update(|window, cx| window.push_notification(msg, cx));
            }
        })
        .detach();
    }

    /// Escape: leave the address bar, stop a band, or clear the search (TRD 5.6).
    pub fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.renaming.is_some() {
            self.cancel_rename(window, cx);
        } else if cx.has_active_drag() {
            cx.stop_active_drag(window);
            self.drag_hover = None;
        } else if self.address_editing {
            self.end_address_edit(cx);
            self.list_focus.focus(window, cx);
        } else if self.band.is_some() {
            self.band_end(cx);
        } else if self.tab().is_search() && self.tab().location != Location::Everywhere {
            self.clear_search(window, cx);
            self.list_focus.focus(window, cx);
        } else if !self.tab().query.is_empty() {
            self.clear_search(window, cx);
        }
    }

    pub fn cycle_focus(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        // While renaming, Tab and Shift+Tab commit and rename the next or previous item.
        if self.renaming.is_some() {
            self.commit_rename(if back { -1 } else { 1 }, window, cx);
            return;
        }
        // Order: navigation pane, address bar, search box, list (TRD KEY-10).
        let search_focus = self.search.read(cx).focus_handle(cx);
        let order = [0usize, 1, 2, 3];
        let current = if self.nav_focus.is_focused(window) {
            0
        } else if self.address_editing {
            1
        } else if search_focus.is_focused(window) {
            2
        } else {
            3
        };
        let pos = order.iter().position(|&x| x == current).unwrap_or(3);
        let next = if back { (pos + 3) % 4 } else { (pos + 1) % 4 };
        if current == 1 {
            self.end_address_edit(cx);
        }
        match next {
            0 => self.nav_focus.focus(window, cx),
            1 => self.begin_address_edit(window, cx),
            2 => self.search.update(cx, |s, cx| s.focus(window, cx)),
            _ => self.list_focus.focus(window, cx),
        }
        cx.notify();
    }
}

/// The index of the first row on screen.
pub fn top_index(scroll: &UniformListScrollHandle) -> usize {
    let s = scroll.0.borrow();
    s.deferred_scroll_to_item
        .as_ref()
        .map(|d| d.item_index)
        .unwrap_or_else(|| s.base_handle.logical_scroll_top().0)
}
