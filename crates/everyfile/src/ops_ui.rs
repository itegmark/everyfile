//! A window's file commands (TRD 5.7, 5.8, 5.12): they start jobs in the shared queue
//! ([`crate::jobs`]) and react when those jobs end. Also inline rename (OPS-16), drag and
//! drop inside the app (DND-4 to DND-6) and the Trash view's commands (TRS-2).

use std::cell::RefCell;
use std::collections::HashSet;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use everyfile_fs::ops::{Job, names};
use everyfile_fs::trash::TrashItem;
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{Icon, WindowExt as _};
use gpui_kit::*;

use crate::explorer::Explorer;
use crate::jobs::{Clip, Finished, JobEvent, JobHub, JobKind, Then};
use crate::model::history::Location;
use crate::model::nav::NodeKey;

/// An inline rename in progress (TRD OPS-16, F2).
pub struct Renaming {
    pub path: PathBuf,
    /// The name as displayed when the rename began; unchanged text renames nothing (LST-12).
    pub original: String,
    pub input: Entity<InputState>,
    pub problem: Option<String>,
    pub note: Option<String>,
    _sub: Subscription,
}

/// The hovered drop target's name and whether it is on the dragged items' drive, shared
/// between the window and the drag chip.
pub type DragLabel = Rc<RefCell<ChipState>>;

/// What the drag chip says, as set by the target under the pointer (DND-5).
#[derive(Default)]
pub struct ChipState {
    /// The hovered target's name and whether it is on the sources' drive.
    pub target: Option<(String, Option<bool>)>,
    /// The target pins folders instead of moving them (NAV-3).
    pub pin: bool,
    /// Where a target last saw the pointer: when the pointer is elsewhere, no target is
    /// under it and the chip names none.
    pub seen: Option<Point<Pixels>>,
}

/// The hovered target and the timer that opens it (DND-6).
pub type DragHover = Option<((String, Option<HoverTarget>), Option<Task<()>>)>;

/// Files dragged inside the app (TRD DND-4). The paths are taken from the source's
/// selection when the drag starts.
#[derive(Clone)]
pub struct FileDrag {
    pub source: WeakEntity<Explorer>,
    pub paths: Rc<RefCell<Vec<PathBuf>>>,
}

impl FileDrag {
    pub fn new(source: WeakEntity<Explorer>) -> FileDrag {
        FileDrag {
            source,
            paths: Rc::default(),
        }
    }

    /// The drag preview: fills the paths from the selection and builds the chip.
    pub fn start(&self, cx: &mut App) -> Entity<DragChip> {
        let (paths, label) = self
            .source
            .upgrade()
            .map(|e| {
                let e = e.read(cx);
                (e.selected_paths(), e.drag_label.clone())
            })
            .unwrap_or_default();
        let first = paths
            .first()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let count = paths.len();
        *self.paths.borrow_mut() = paths;
        *label.borrow_mut() = ChipState::default();
        cx.new(|_| DragChip {
            count,
            first,
            label,
        })
    }
}

/// What the pointer carries during a drag: the action and the target (DND-5).
pub struct DragChip {
    count: usize,
    first: String,
    /// The hovered target's name and whether it is on the sources' drive.
    pub label: DragLabel,
}

impl Render for DragChip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = crate::theme::palette(cx);
        let m = window.modifiers();
        let what = if self.count == 1 {
            format!("“{}”", self.first)
        } else {
            format!("{} items", self.count)
        };
        let state = self.label.borrow();
        let here = state.seen == Some(window.mouse_position());
        let text = match &state.target {
            Some(_) if here && state.pin => format!("Pin {what}"),
            Some(_) | None if !here => what,
            None => what,
            Some((target, same)) => {
                let action = if m.control && m.shift {
                    "Link"
                } else if m.control {
                    "Copy"
                } else if m.shift {
                    "Move"
                } else {
                    match same {
                        Some(true) => "Move",
                        Some(false) => "Copy",
                        None => "Move or copy",
                    }
                };
                format!("{action} {what} to {target}")
            }
        };
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .rounded(px(6.))
            .border_1()
            .border_color(p.accent)
            .bg(p.panel)
            .text_size(px(12.))
            .text_color(p.strong)
            .shadow_md()
            .child(
                Icon::new(if self.count == 1 {
                    IconName::File
                } else {
                    IconName::Copy
                })
                .size(px(14.))
                .text_color(p.accent),
            )
            .child(text)
    }
}

/// Where a drop lands.
#[derive(Clone, Debug, PartialEq)]
pub enum DropTarget {
    Folder(PathBuf),
    Trash,
}

/// Something that opens or expands after a drag hovers over it (DND-6, TAB-7).
#[derive(Clone, Debug, PartialEq)]
pub enum HoverTarget {
    Row(PathBuf),
    Node(NodeKey),
    Tab(usize),
}

/// How long a drag hovers before a folder opens or a tab is switched to.
const HOVER_OPEN: Duration = Duration::from_millis(900);

impl Explorer {
    fn origin(window: &Window) -> Option<AnyWindowHandle> {
        Some(window.window_handle())
    }

    pub fn start_job(&mut self, job: Job, then: Then, window: &mut Window, cx: &mut Context<Self>) {
        let origin = Self::origin(window);
        self.jobs
            .update(cx, |h, cx| h.start(job, origin, JobKind::Normal, then, cx));
    }

    /// The folder that new and pasted items go to: the current folder of a folder view.
    pub fn target_dir(&self) -> Option<PathBuf> {
        let t = self.tab();
        if t.is_search() {
            return None;
        }
        t.location.folder().map(Path::to_path_buf)
    }

    pub fn in_trash(&self) -> bool {
        self.tab().location == Location::Trash
    }

    /// Cut or copy (TRD DND-1): an in-app record, and the paths as text on the system
    /// clipboard.
    pub fn cut_copy(&mut self, cut: bool, cx: &mut Context<Self>) {
        if self.in_trash() {
            return;
        }
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        let text = crate::clipboard::text_of(&paths);
        cx.write_to_clipboard(crate::clipboard::file_item(&paths, cut));
        let set: HashSet<PathBuf> = paths.iter().cloned().collect();
        self.jobs.update(cx, |h, cx| {
            h.clip = Some(Clip {
                paths,
                cut,
                text,
                set,
            });
            cx.notify();
        });
        cx.notify();
    }

    /// Forgets the in-app record when another program has taken the clipboard, and notes
    /// whether the clipboard holds files from another program (DND-1, DND-2).
    pub fn check_clipboard(&mut self, cx: &mut Context<Self>) {
        let item = cx.read_from_clipboard();
        let files = item.as_ref().and_then(crate::clipboard::files_of);
        let text = item.and_then(|c| c.text());
        self.jobs.update(cx, |h, cx| {
            let stale = h.clip.as_ref().is_some_and(|c| match &files {
                Some((paths, _)) => paths != &c.paths,
                None => text.as_deref() != Some(c.text.as_str()),
            });
            if stale {
                h.clip = None;
            }
            let system = files.is_some() && h.clip.is_none();
            if stale || h.system_files != system {
                h.system_files = system;
                cx.notify();
            }
        });
    }

    pub fn paste(&mut self, into: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dest) = into.or_else(|| self.target_dir()) else {
            window.push_notification("Open a folder to paste into.", cx);
            return;
        };
        let item = cx.read_from_clipboard();
        let files = item.as_ref().and_then(crate::clipboard::files_of);
        let text = item.and_then(|c| c.text());
        let hub = self.jobs.read(cx);
        let ours = hub
            .clip
            .as_ref()
            .filter(|c| files.as_ref().is_some_and(|(p, _)| p == &c.paths))
            .map(|c| (c.paths.clone(), c.cut));
        let Some((sources, cut)) = ours.or(files).or_else(|| hub.paste_source(text.as_deref()))
        else {
            window.push_notification("There are no files to paste.", cx);
            return;
        };
        let (job, then) = if cut {
            (Job::Move { sources, dest }, Then::ClearClip)
        } else {
            (Job::Copy { sources, dest }, Then::Nothing)
        };
        self.start_job(job, then, window, cx);
    }

    /// Compress ▸ (OPS-18): the selection into a new archive next to the first item, named
    /// after it (or "Archive"), then renamed in place as Windows does.
    pub fn compress_selected(
        &mut self,
        format: everyfile_fs::ops::CompressFormat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.in_trash() {
            return;
        }
        let sources = self.selected_paths();
        let Some(dir) = sources
            .first()
            .and_then(|p| p.parent())
            .map(Path::to_path_buf)
        else {
            return;
        };
        let base = everyfile_archive::default_archive_name(&sources, format);
        let dest = free_path(&dir, &base);
        self.start_job(
            Job::Compress {
                sources,
                dest,
                format,
            },
            Then::Rename,
            window,
            cx,
        );
    }

    /// Extract here, or Extract to "name/" (CTX-4, OPS-18).
    pub fn extract(
        &mut self,
        archive: PathBuf,
        here: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dir) = archive.parent().map(Path::to_path_buf) else {
            return;
        };
        let new_folder = (!here).then(|| {
            let name = everyfile_archive::suggested_folder_name(&archive);
            let p = free_path(&dir, &name);
            p.file_name().unwrap_or(&name).as_bytes().to_vec()
        });
        self.start_job(
            Job::Extract {
                archive,
                dir,
                new_folder,
            },
            Then::Nothing,
            window,
            cx,
        );
    }

    /// Delete moves to the trash without asking; Shift+Delete asks and deletes for good
    /// (TRD OPS-15). In the Trash view both delete for good, after asking.
    pub fn delete_selected(
        &mut self,
        permanent: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.in_trash() {
            self.erase_selected(window, cx);
            return;
        }
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        if !permanent {
            self.start_job(Job::Trash { items: paths }, Then::Nothing, window, cx);
            return;
        }
        let what = describe_items(&paths);
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (paths, this) = (paths.clone(), this.clone());
            alert
                .title(format!("Delete {what} permanently?"))
                .description("This cannot be undone.")
                .show_cancel(true)
                .ok_text("Delete permanently")
                .on_ok(move |_, w, cx| {
                    let items = paths.clone();
                    let _ = this.update(cx, |e, cx| {
                        e.start_job(Job::Delete { items }, Then::Nothing, w, cx)
                    });
                    true
                })
        });
    }

    /// A name not used in the current folder: `base`, then `base (2)`, … (TRD 5.6).
    fn free_name(&self, base: &str, is_dir: bool) -> Vec<u8> {
        let taken: HashSet<Box<[u8]>> = self
            .listing()
            .map(|l| l.iter().map(|e| e.name.clone()).collect())
            .unwrap_or_default();
        let b = base.as_bytes();
        if !taken.contains(b) {
            return b.to_vec();
        }
        (2u32..)
            .map(|n| names::numbered(b, n, is_dir))
            .find(|c| !taken.contains(c.as_slice()))
            .expect("unbounded")
    }

    pub fn new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dir) = self.target_dir() else {
            return;
        };
        let name = self.free_name("New folder", true);
        self.start_job(Job::NewFolder { dir, name }, Then::Rename, window, cx);
    }

    pub fn new_file(
        &mut self,
        template: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dir) = self.target_dir() else {
            return;
        };
        let base = template
            .as_ref()
            .and_then(|t| t.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "New text document.txt".into());
        let name = self.free_name(&base, false);
        self.start_job(
            Job::NewFile {
                dir,
                name,
                template,
            },
            Then::Rename,
            window,
            cx,
        );
    }

    /// Undo or redo the app's latest operation, in any window (TRD OPS-13). Undoing a copy
    /// deletes the copies, so it asks first, naming how many.
    pub fn undo(&mut self, redo: bool, window: &mut Window, cx: &mut Context<Self>) {
        let hub = self.jobs.clone();
        let rec = {
            let h = hub.read(cx);
            if redo {
                h.history.peek_redo().cloned()
            } else {
                h.history.peek_undo().cloned()
            }
        };
        let Some(rec) = rec else {
            window.push_notification(
                if redo {
                    "Nothing to redo."
                } else {
                    "Nothing to undo."
                },
                cx,
            );
            return;
        };
        let origin = Self::origin(window);
        let go = move |hub: &Entity<JobHub>, cx: &mut App| {
            hub.update(cx, |h, cx| {
                let r = if redo {
                    h.history.take_redo()
                } else {
                    h.history.take_undo()
                };
                if let Some(record) = r {
                    let kind = if redo { JobKind::Redo } else { JobKind::Undo };
                    h.start(Job::Undo { record }, origin, kind, Then::Nothing, cx);
                }
            });
        };
        let copies = rec.copies();
        if copies == 0 {
            go(&hub, cx);
            return;
        }
        let verb = if redo { "Redo" } else { "Undo" };
        let what = if copies == 1 {
            "the copy".to_string()
        } else {
            format!("{copies} copies")
        };
        window.open_alert_dialog(cx, move |alert, _, _| {
            let hub = hub.clone();
            alert
                .title(format!("{verb} “{}”?", rec.label))
                .description(format!("This deletes {what} permanently."))
                .show_cancel(true)
                .ok_text(format!("{verb} and delete"))
                .on_ok(move |_, _, cx| {
                    go(&hub, cx);
                    true
                })
        });
    }

    // -----------------------------------------------------------------------------------
    // When jobs end
    // -----------------------------------------------------------------------------------

    pub fn job_event(
        &mut self,
        hub: &Entity<JobHub>,
        ev: &JobEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let me = window.window_handle();
        match ev {
            JobEvent::Asked(id) => {
                let origin = hub
                    .read(cx)
                    .jobs
                    .iter()
                    .find(|j| j.id == *id)
                    .and_then(|j| j.origin);
                let windows = cx.windows();
                let alive = origin.is_some_and(|o| windows.contains(&o));
                let mine = origin == Some(me) || (!alive && windows.first() == Some(&me));
                log::debug!(
                    "job {id} asks: origin {origin:?}, this window {me:?}, alive {alive}, windows {}",
                    windows.len()
                );
                if !mine {
                    return;
                }
                if let Some((q, tx)) = hub.update(cx, |h, _| h.take_question(*id)) {
                    crate::jobs::show_question(hub.clone(), *id, q, tx, window, cx);
                }
            }
            JobEvent::Finished(f) => {
                if self.in_trash() {
                    let ix = self.active;
                    self.load_trash(ix, cx);
                }
                if f.origin == Some(me) {
                    self.job_finished(f, window, cx);
                }
                cx.notify();
            }
        }
    }

    fn job_finished(&mut self, f: &Finished, window: &mut Window, cx: &mut Context<Self>) {
        let o = &f.outcome;
        if let Some(r) = &o.refused {
            window.push_notification(r.clone(), cx);
        }
        for w in &o.warnings {
            window.push_notification(w.clone(), cx);
        }
        match f.kind {
            JobKind::Undo if o.refused.is_none() => {
                window.push_notification(format!("Undone: {}", o.record.label), cx)
            }
            JobKind::Redo if o.refused.is_none() => {
                window.push_notification(format!("Redone: {}", o.record.label), cx)
            }
            JobKind::Normal if o.cancelled => window.push_notification(
                format!("Stopped: {}. What was done can be undone.", f.title),
                cx,
            ),
            JobKind::Normal if f.took > Duration::from_secs(3) => {
                window.push_notification(format!("Done: {}", f.title), cx)
            }
            _ => {}
        }
        self.select_results(&o.results, cx);
        if f.then == Then::Rename
            && !o.cancelled
            && let Some(p) = o.results.first()
        {
            let is_dir = matches!(
                o.record.steps.first(),
                Some(everyfile_fs::ops::Step::Created { dir: true, .. })
            );
            self.begin_rename(p.clone(), is_dir, window, cx);
        }
    }

    /// OPS-17: the items an operation made are selected and scrolled to where they show.
    pub fn select_results(&mut self, results: &[PathBuf], cx: &mut Context<Self>) {
        let ix = self.active;
        let Some(dir) = self.tabs[ix].location.folder().map(Path::to_path_buf) else {
            return;
        };
        if self.tabs[ix].is_search() {
            return;
        }
        let names: Vec<Vec<u8>> = results
            .iter()
            .filter(|p| p.parent() == Some(dir.as_path()))
            .filter_map(|p| p.file_name())
            .map(|n| everyfile_fs::path_bytes(Path::new(n)).to_vec())
            .collect();
        if names.is_empty() {
            return;
        }
        self.tabs[ix].pending_select = names;
        self.reload_tab(ix, cx);
    }

    // -----------------------------------------------------------------------------------
    // Inline rename
    // -----------------------------------------------------------------------------------

    pub fn rename_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_trash() {
            return;
        }
        let tab = self.tab();
        let mut rows: Vec<usize> = tab.sel.rows().collect();
        if rows.is_empty() {
            rows.extend(tab.sel.focus);
        }
        match rows.as_slice() {
            [r] => {
                let (path, is_dir) = (tab.rows.path(*r), tab.rows.is_dir(*r));
                self.begin_rename(path, is_dir, window, cx);
            }
            [] => {}
            _ => window.push_notification("Select one item to rename it.", cx),
        }
    }

    pub fn begin_rename(
        &mut self,
        path: PathBuf,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            return;
        };
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name.clone()));
        // F2 selects the name without its extension (TRD 5.6).
        let chars = names::rename_selection(&name, is_dir);
        let byte = |c: usize| {
            name.char_indices()
                .nth(c)
                .map(|(b, _)| b)
                .unwrap_or(name.len())
        };
        let range = byte(chars.start)..byte(chars.end);
        input.update(cx, |i, cx| {
            i.focus(window, cx);
            i.set_selected_range(range, cx);
        });
        let sub = cx.subscribe_in(&input, window, Self::rename_event);
        self.renaming = Some(Renaming {
            path: path.clone(),
            original: name,
            input,
            problem: None,
            note: None,
            _sub: sub,
        });
        let tab = self.tab();
        if let Some(r) = (0..tab.rows.len()).find(|&r| tab.rows.path(r) == path) {
            tab.scroll_to_row(r);
        }
        cx.notify();
    }

    fn rename_event(
        &mut self,
        input: &Entity<InputState>,
        ev: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            InputEvent::Change => {
                let text = input.read(cx).value().to_string();
                let (problem, note) = self.check_new_name(&text);
                if let Some(r) = &mut self.renaming {
                    r.problem = problem;
                    r.note = note;
                }
                cx.notify();
            }
            InputEvent::PressEnter { .. } => self.commit_rename(0, window, cx),
            InputEvent::Blur => self.commit_rename(0, window, cx),
            _ => {}
        }
    }

    /// OPS-16: what is wrong with a new name, and a note (hidden).
    fn check_new_name(&self, text: &str) -> (Option<String>, Option<String>) {
        let Some(r) = &self.renaming else {
            return (None, None);
        };
        if text == r.original {
            return (None, None);
        }
        if let Err(p) = names::check(text.as_bytes()) {
            return (Some(p.message().into()), None);
        }
        let same_folder = r.path.parent() == self.tab().location.folder();
        if same_folder
            && self
                .listing()
                .is_some_and(|l| l.iter().any(|e| &*e.name == text.as_bytes()))
        {
            return (Some(names::NameProblem::Exists.message().into()), None);
        }
        let note = (names::is_hidden(text.as_bytes()) && !names::is_hidden(r.original.as_bytes()))
            .then(|| "A name that starts with a dot makes the item hidden.".to_string());
        (None, note)
    }

    /// Ends the rename: renames if the name changed and is valid. `step` 1 or -1 goes on
    /// to rename the next or previous item (Tab, Shift+Tab).
    pub fn commit_rename(&mut self, step: i32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(r) = self.renaming.take() else {
            return;
        };
        let text = r.input.read(cx).value().to_string();
        self.renaming = Some(r);
        let (problem, note) = self.check_new_name(&text);
        if problem.is_some() {
            if let Some(r) = &mut self.renaming {
                r.problem = problem;
                r.note = note;
            }
            cx.notify();
            return;
        }
        let r = self.renaming.take().expect("set above");
        if text != r.original {
            self.start_job(
                Job::Rename {
                    path: r.path.clone(),
                    name: text.into_bytes(),
                },
                Then::Nothing,
                window,
                cx,
            );
        }
        self.list_focus.focus(window, cx);
        if step != 0 {
            let tab = self.tab();
            if let Some(cur) = (0..tab.rows.len()).find(|&i| tab.rows.path(i) == r.path) {
                let next = cur as i64 + step as i64;
                if next >= 0 && (next as usize) < tab.rows.len() {
                    let n = next as usize;
                    let (path, is_dir) = (tab.rows.path(n), tab.rows.is_dir(n));
                    let ix = self.active;
                    self.tabs[ix].sel.select_only(n);
                    self.begin_rename(path, is_dir, window, cx);
                }
            }
        }
        cx.notify();
    }

    pub fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.renaming.take().is_some() {
            self.list_focus.focus(window, cx);
            cx.notify();
        }
    }

    // -----------------------------------------------------------------------------------
    // Trash view (TRD TRS-2)
    // -----------------------------------------------------------------------------------

    pub fn selected_trash(&self) -> Vec<TrashItem> {
        let tab = self.tab();
        let mut rows: Vec<usize> = tab.sel.rows().collect();
        if rows.is_empty() {
            rows.extend(tab.sel.focus);
        }
        rows.into_iter()
            .filter_map(|r| tab.rows.trash_item(r).cloned())
            .collect()
    }

    pub fn restore_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.selected_trash();
        if !items.is_empty() {
            self.start_job(Job::Restore { items }, Then::Nothing, window, cx);
        }
    }

    pub fn erase_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.selected_trash();
        if items.is_empty() {
            return;
        }
        self.confirm_erase(items, false, window, cx);
    }

    /// Empty trash: every item in every trash folder, after asking.
    pub fn empty_trash(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = crate::services::read_trash(self.jobs.read(cx).trash_cfg());
        cx.spawn_in(window, async move |this, cx| {
            let Ok(rows) = rx.recv().await else { return };
            let items: Vec<TrashItem> = rows.into_iter().map(|r| r.item).collect();
            let _ = this.update_in(cx, |e, window, cx| {
                if items.is_empty() {
                    window.push_notification("The trash is empty.", cx);
                } else {
                    e.confirm_erase(items, true, window, cx);
                }
            });
        })
        .detach();
    }

    fn confirm_erase(
        &mut self,
        items: Vec<TrashItem>,
        all: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let n = items.len();
        let title = if all {
            "Empty the trash?".to_string()
        } else if n == 1 {
            let name = items[0]
                .original
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            format!("Delete “{name}” permanently?")
        } else {
            format!("Delete {n} items permanently?")
        };
        let desc = if all {
            format!(
                "{} will be deleted permanently. This cannot be undone.",
                crate::format::items(n)
            )
        } else {
            "This cannot be undone.".into()
        };
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (items, this) = (items.clone(), this.clone());
            alert
                .title(title.clone())
                .description(desc.clone())
                .show_cancel(true)
                .ok_text(if all {
                    "Empty trash"
                } else {
                    "Delete permanently"
                })
                .on_ok(move |_, w, cx| {
                    let items = items.clone();
                    let _ = this.update(cx, |e, cx| {
                        e.start_job(Job::Erase { items }, Then::Nothing, w, cx)
                    });
                    true
                })
        });
    }

    // -----------------------------------------------------------------------------------
    // Drag and drop inside the app (TRD DND-4 to DND-6)
    // -----------------------------------------------------------------------------------

    /// Drops dragged files on a target. Ctrl copies, Shift moves, Ctrl+Shift links; else
    /// move on the same drive and copy to another (DND-5).
    pub fn drop_paths(
        &mut self,
        paths: Vec<PathBuf>,
        target: DropTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drop_with(paths, target, true, window, cx);
    }

    /// Files dropped from another program, or from this one after the drag left the
    /// window (DND-7, DND-10). Modifiers do not apply: the drive decides.
    pub fn drop_external(
        &mut self,
        paths: &ExternalPaths,
        target: DropTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paths: Vec<PathBuf> = paths
            .paths()
            .iter()
            .filter(|p| p.is_absolute())
            .cloned()
            .collect();
        self.drop_with(paths, target, false, window, cx);
    }

    fn drop_with(
        &mut self,
        mut paths: Vec<PathBuf>,
        target: DropTarget,
        use_keys: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drag_hover = None;
        let dest = match target {
            DropTarget::Trash => {
                if !paths.is_empty() {
                    self.start_job(Job::Trash { items: paths }, Then::Nothing, window, cx);
                }
                return;
            }
            DropTarget::Folder(d) => d,
        };
        // Onto one of the dragged folders itself: nothing to do.
        paths.retain(|p| p != &dest);
        if paths.is_empty() {
            return;
        }
        let m = if use_keys {
            window.modifiers()
        } else {
            Modifiers::default()
        };
        let job = if m.control && m.shift {
            Some(Job::Link {
                sources: paths.clone(),
                dest: dest.clone(),
            })
        } else if m.control {
            Some(Job::Copy {
                sources: paths.clone(),
                dest: dest.clone(),
            })
        } else if m.shift {
            Some(Job::Move {
                sources: paths.clone(),
                dest: dest.clone(),
            })
        } else {
            None
        };
        if let Some(job) = job {
            self.start_job(job, Then::Nothing, window, cx);
            return;
        }
        // Default: decided by the drive, which is checked off the UI thread.
        if paths.iter().all(|p| p.parent() == Some(dest.as_path())) {
            return; // moving onto their own folder
        }
        let rx = crate::services::same_device(paths.clone(), dest.clone());
        cx.spawn_in(window, async move |this, cx| {
            let same = rx.recv().await.unwrap_or(false);
            let _ = this.update_in(cx, |e, window, cx| {
                let job = if same {
                    Job::Move {
                        sources: paths,
                        dest,
                    }
                } else {
                    Job::Copy {
                        sources: paths,
                        dest,
                    }
                };
                e.start_job(job, Then::Nothing, window, cx);
            });
        })
        .detach();
    }

    /// A drag is over a target: names it on the pointer and, for folders, tree nodes and
    /// tabs, opens it after a moment (DND-6, TAB-7).
    pub fn drag_hovering(
        &mut self,
        name: String,
        dest: Option<PathBuf>,
        hover: Option<HoverTarget>,
        drag: &FileDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A drag is not a slow click (KEY-9).
        self.slow_click = None;
        {
            let mut l = self.drag_label.borrow_mut();
            l.seen = Some(window.mouse_position());
            l.pin = false;
        }
        let same_target =
            self.drag_hover.as_ref().map(|h| &h.0) == Some(&(name.clone(), hover.clone()));
        if same_target {
            return;
        }
        // No destination folder means the Trash, which always moves.
        let same = dest.is_none().then_some(true);
        self.drag_label.borrow_mut().target = Some((name.clone(), same));
        if let Some(dest) = dest {
            let rx = crate::services::same_device(drag.paths.borrow().clone(), dest);
            let label = self.drag_label.clone();
            let n2 = name.clone();
            cx.spawn(async move |_, _| {
                if let Ok(same) = rx.recv().await {
                    let mut l = label.borrow_mut();
                    if l.target.as_ref().is_some_and(|(n, _)| n == &n2) {
                        l.target = Some((n2, Some(same)));
                    }
                }
            })
            .detach();
        }
        let key = (name, hover.clone());
        let task = hover.map(|h| {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(HOVER_OPEN).await;
                let _ = this.update_in(cx, |e, window, cx| e.hover_open(h, window, cx));
            })
        });
        self.drag_hover = Some((key, task));
        window.refresh();
    }

    /// The pointer is over the Pinned section with a drag (NAV-3).
    pub fn drag_over_pins(&mut self, window: &mut Window) {
        self.slow_click = None;
        self.drag_hover = None;
        let mut l = self.drag_label.borrow_mut();
        l.seen = Some(window.mouse_position());
        l.pin = true;
        l.target = Some(("Pinned".into(), None));
        drop(l);
        window.refresh();
    }

    /// Folders dropped on the Pinned section are pinned; files are ignored (NAV-3).
    pub fn drop_pins(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let dirs: Vec<PathBuf> = paths.into_iter().filter(|p| p.is_dir()).collect();
        if dirs.is_empty() {
            window.push_notification("Only folders can be pinned.", cx);
        }
        for d in dirs {
            self.pin(d, cx);
        }
    }

    fn hover_open(&mut self, h: HoverTarget, window: &mut Window, cx: &mut Context<Self>) {
        if !cx.has_active_drag() {
            return;
        }
        match h {
            HoverTarget::Row(dir) => self.navigate(Location::Folder(dir), window, cx),
            HoverTarget::Node(key) => {
                if !self.nav.expanded.contains(&key) {
                    self.toggle_tree(key, cx);
                }
            }
            HoverTarget::Tab(ix) => self.activate_tab(ix, window, cx),
        }
        self.drag_hover = None;
    }
}

fn describe_items(paths: &[PathBuf]) -> String {
    match paths {
        [one] => format!(
            "“{}”",
            one.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        ),
        _ => crate::format::items(paths.len()),
    }
}

/// `dir/name`, or `dir/name (2)`… when that is taken.
fn free_path(dir: &Path, name: &std::ffi::OsStr) -> PathBuf {
    let first = dir.join(name);
    if std::fs::symlink_metadata(&first).is_err() {
        return first;
    }
    (2..10_000)
        .map(|n| dir.join(everyfile_archive::keep_both_name(name, n)))
        .find(|p| std::fs::symlink_metadata(p).is_err())
        .unwrap_or(first)
}

/// Whether the file looks like an archive Everyfile extracts, by its name.
pub fn is_archive(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|n| everyfile_archive::format_from_name(n).is_some())
}
