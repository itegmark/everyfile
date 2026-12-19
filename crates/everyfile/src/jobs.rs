//! The one operation queue of the process (TRD OPS-1, WIN-6): every file operation runs as
//! a job on its own thread, shared by all windows, with one undo history (OPS-13) and one
//! in-app clipboard (DND-1). Jobs ask the user through dialogs in the window that started
//! them; a progress panel lists the jobs that take longer than half a second (OPS-2).

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use everyfile_fs::ops::{self, Answer, Control, Job, Outcome, Progress, Question, Reply};
use everyfile_fs::trash::TrashCfg;
use gpui_kit::*;

use crate::services::IndexHub;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobKind {
    Normal,
    Undo,
    Redo,
}

/// What the window that started a job does when it ends.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Then {
    #[default]
    Nothing,
    /// Rename the first result (a new folder, TRD 5.6 Ctrl+Shift+N).
    Rename,
    /// A cut was pasted: the clipboard record is used up.
    ClearClip,
}

/// A question waiting for its answer.
pub struct Asked {
    pub question: Question,
    pub reply: Option<mpsc::Sender<Reply>>,
}

pub struct JobEntry {
    pub id: u64,
    pub title: String,
    pub progress: Arc<Progress>,
    pub control: Arc<Control>,
    pub started: Instant,
    pub kind: JobKind,
    pub origin: Option<AnyWindowHandle>,
    pub asked: Option<Asked>,
    pub then: Then,
    /// The paths the job works on (DEV-4).
    pub paths: Vec<PathBuf>,
    samples: VecDeque<(Instant, u64)>,
}

impl JobEntry {
    /// Whether the job works on something inside `dir`.
    pub fn touches(&self, dir: &Path) -> bool {
        self.paths.iter().any(|p| p.starts_with(dir))
    }

    /// Bytes per second over the last few seconds.
    pub fn speed(&self) -> Option<f64> {
        let (a, b) = (self.samples.front()?, self.samples.back()?);
        let dt = b.0.duration_since(a.0).as_secs_f64();
        (dt > 0.5).then(|| (b.1.saturating_sub(a.1)) as f64 / dt)
    }
}

/// The in-app clipboard record (TRD DND-1).
#[derive(Clone, Debug)]
pub struct Clip {
    pub paths: Vec<PathBuf>,
    pub cut: bool,
    /// What was put on the system clipboard; while it is still there, Paste uses this record.
    pub text: String,
    pub set: HashSet<PathBuf>,
}

pub struct Finished {
    pub origin: Option<AnyWindowHandle>,
    pub kind: JobKind,
    pub title: String,
    pub outcome: Outcome,
    pub then: Then,
    pub took: Duration,
}

pub enum JobEvent {
    Asked(u64),
    Finished(Arc<Finished>),
}

enum HubMsg {
    Ask {
        id: u64,
        question: Question,
        reply: mpsc::Sender<Reply>,
    },
    Done {
        id: u64,
        outcome: Outcome,
    },
}

pub struct JobHub {
    pub jobs: Vec<JobEntry>,
    pub history: ops::History,
    pub clip: Option<Clip>,
    /// The system clipboard holds files from another program (DND-2), as last checked.
    pub system_files: bool,
    next_id: u64,
    tx: smol::channel::Sender<HubMsg>,
    trash: Arc<TrashCfg>,
    tick: Option<Task<()>>,
    _events: Task<()>,
}

impl EventEmitter<JobEvent> for JobHub {}

pub struct GlobalJobs(pub Entity<JobHub>);
impl Global for GlobalJobs {}

/// A job that ends within this time shows no panel (OPS-2).
pub const PANEL_DELAY: Duration = Duration::from_millis(500);

impl JobHub {
    pub fn start_hub(cx: &mut App) -> Entity<JobHub> {
        #[allow(unused_mut)]
        let mut trash_cfg = TrashCfg::system();
        // Screenshots show only the demo home's trash, never a real drive's (TRD APP-8).
        #[cfg(feature = "screenshot")]
        if crate::shot::active() {
            trash_cfg.mounts.clear();
        }
        let (tx, rx) = smol::channel::unbounded();
        let hub = cx.new(|cx| JobHub {
            jobs: Vec::new(),
            history: ops::History::default(),
            clip: None,
            system_files: false,
            next_id: 1,
            tx,
            trash: Arc::new(trash_cfg),
            tick: None,
            _events: cx.spawn(async move |this, cx| {
                while let Ok(msg) = rx.recv().await {
                    if this
                        .update(cx, |hub: &mut JobHub, cx| hub.apply(msg, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            }),
        });
        cx.set_global(GlobalJobs(hub.clone()));
        hub
    }

    pub fn global(cx: &App) -> Entity<JobHub> {
        cx.global::<GlobalJobs>().0.clone()
    }

    pub fn trash_cfg(&self) -> Arc<TrashCfg> {
        self.trash.clone()
    }

    /// Starts a job on its own thread (TRD 7.5).
    pub fn start(
        &mut self,
        job: Job,
        origin: Option<AnyWindowHandle>,
        kind: JobKind,
        then: Then,
        cx: &mut Context<Self>,
    ) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let title = job.describe();
        let paths = job.paths();
        let progress = Arc::new(Progress::default());
        let control = Arc::new(Control::default());
        let tx = self.tx.clone();
        let trash = self.trash.clone();
        let (p, c) = (progress.clone(), control.clone());
        let spawned = std::thread::Builder::new()
            .name("everyfile-job".into())
            .spawn(move || {
                let ask = |question: Question| -> Reply {
                    let (rtx, rrx) = mpsc::channel();
                    if tx
                        .send_blocking(HubMsg::Ask {
                            id,
                            question,
                            reply: rtx,
                        })
                        .is_err()
                    {
                        return Answer::Cancel.into();
                    }
                    // A dialog closed without an answer drops the sender: that cancels.
                    rrx.recv().unwrap_or(Answer::Cancel.into())
                };
                // A panic is reported in the job's place and never closes the app (ROB-2).
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    ops::run(job, &p, &c, &ask, &trash)
                }))
                .unwrap_or_else(|e| {
                    let why = e
                        .downcast_ref::<&str>()
                        .map(|s| s.to_string())
                        .or_else(|| e.downcast_ref::<String>().cloned())
                        .unwrap_or_default();
                    log::error!("job {id} panicked: {why}");
                    Outcome {
                        refused: Some(format!(
                            "The operation stopped because of an internal error: {why}"
                        )),
                        ..Outcome::default()
                    }
                });
                let _ = tx.send_blocking(HubMsg::Done { id, outcome });
            });
        if let Err(e) = spawned {
            log::error!("could not start a job: {e}");
            return id;
        }
        self.jobs.push(JobEntry {
            id,
            title,
            progress,
            control,
            started: Instant::now(),
            kind,
            origin,
            asked: None,
            then,
            paths,
            samples: VecDeque::new(),
        });
        self.ensure_tick(cx);
        cx.notify();
        id
    }

    /// Repaints the panel while jobs run; stops when none do (PERF-8).
    fn ensure_tick(&mut self, cx: &mut Context<Self>) {
        if self.tick.is_some() {
            return;
        }
        self.tick =
            Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(250))
                        .await;
                    let go_on = this
                        .update(cx, |hub, cx| {
                            let now = Instant::now();
                            for j in &mut hub.jobs {
                                j.samples.push_back((
                                    now,
                                    j.progress
                                        .bytes_done
                                        .load(std::sync::atomic::Ordering::Relaxed),
                                ));
                                while j.samples.front().is_some_and(|s| {
                                    now.duration_since(s.0) > Duration::from_secs(4)
                                }) {
                                    j.samples.pop_front();
                                }
                            }
                            cx.notify();
                            if hub.jobs.is_empty() {
                                hub.tick = None;
                                false
                            } else {
                                true
                            }
                        })
                        .unwrap_or(false);
                    if !go_on {
                        break;
                    }
                }
            }));
    }

    fn apply(&mut self, msg: HubMsg, cx: &mut Context<Self>) {
        match msg {
            HubMsg::Ask {
                id,
                question,
                reply,
            } => {
                if let Some(j) = self.jobs.iter_mut().find(|j| j.id == id) {
                    j.asked = Some(Asked {
                        question,
                        reply: Some(reply),
                    });
                    cx.emit(JobEvent::Asked(id));
                }
            }
            HubMsg::Done { id, outcome } => {
                let Some(ix) = self.jobs.iter().position(|j| j.id == id) else {
                    return;
                };
                let j = self.jobs.remove(ix);
                let record = outcome.record.clone();
                match j.kind {
                    JobKind::Normal => self.history.push(record),
                    JobKind::Undo if outcome.refused.is_none() => self.history.undone(record),
                    JobKind::Redo if outcome.refused.is_none() => self.history.redone(record),
                    _ => {}
                }
                // An undo or redo stopped part way: what it did not reach stays available.
                if let Some(rest) = outcome.remaining.clone() {
                    self.history.unfinished(rest, j.kind == JobKind::Redo);
                }
                if j.then == Then::ClearClip && !outcome.cancelled {
                    self.clip = None;
                    // Cut files were moved: the clipboard no longer names them, as other
                    // file managers do after a cut and paste.
                    self.system_files = false;
                    cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
                }
                // IDX-5: the folders the job changed go straight into the index (ENG-5).
                IndexHub::global(cx)
                    .read(cx)
                    .touched(outcome.dirs.iter().cloned());
                cx.emit(JobEvent::Finished(Arc::new(Finished {
                    origin: j.origin,
                    kind: j.kind,
                    title: j.title,
                    outcome,
                    then: j.then,
                    took: j.started.elapsed(),
                })));
            }
        }
        cx.notify();
    }

    /// Takes a waiting question to show it (once, in one window).
    pub fn take_question(&mut self, id: u64) -> Option<(Question, mpsc::Sender<Reply>)> {
        let j = self.jobs.iter_mut().find(|j| j.id == id)?;
        let a = j.asked.as_mut()?;
        let reply = a.reply.take()?;
        Some((a.question.clone(), reply))
    }

    pub fn answered(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(j) = self.jobs.iter_mut().find(|j| j.id == id) {
            j.asked = None;
        }
        cx.notify();
    }

    pub fn cancel(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(j) = self.jobs.iter_mut().find(|j| j.id == id) {
            j.control.cancel();
            if let Some(tx) = j.asked.as_mut().and_then(|a| a.reply.take()) {
                let _ = tx.send(Answer::Cancel.into());
            }
        }
        cx.notify();
    }

    pub fn toggle_pause(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(j) = self.jobs.iter().find(|j| j.id == id) {
            j.control.set_paused(!j.control.is_paused());
        }
        cx.notify();
    }

    pub fn cancel_all(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<u64> = self.jobs.iter().map(|j| j.id).collect();
        for id in ids {
            self.cancel(id, cx);
        }
    }

    pub fn busy(&self) -> bool {
        !self.jobs.is_empty()
    }

    /// The paths a Paste would use: the in-app record while the system clipboard still
    /// holds its text, else absolute paths or `file://` URIs pasted from elsewhere.
    pub fn paste_source(&self, system_text: Option<&str>) -> Option<(Vec<PathBuf>, bool)> {
        if let Some(c) = &self.clip
            && system_text.is_none_or(|t| t == c.text)
        {
            return Some((c.paths.clone(), c.cut));
        }
        let text = system_text?;
        let paths: Vec<PathBuf> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .filter_map(|l| {
                if let Some(rest) = l.strip_prefix("file://") {
                    everyfile_fs::address::uri_to_path(&format!("file://{rest}"))
                } else if l.starts_with('/') {
                    Some(PathBuf::from(l))
                } else {
                    None
                }
            })
            .collect();
        let all = !paths.is_empty()
            && paths.len() == text.lines().filter(|l| !l.trim().is_empty()).count();
        all.then_some((paths, false))
    }
}

// ---------------------------------------------------------------------------------------
// The progress panel (OPS-2)
// ---------------------------------------------------------------------------------------

pub fn render_panel(hub: &Entity<JobHub>, cx: &App) -> Option<AnyElement> {
    use gpui_kit::assets::IconName;
    use gpui_kit::component::button::{Button, ButtonVariants as _};
    use gpui_kit::component::{Sizable as _, progress::Progress as Bar};

    let p = crate::theme::palette(cx);
    let h = hub.read(cx);
    let shown: Vec<&JobEntry> = h
        .jobs
        .iter()
        .filter(|j| j.started.elapsed() >= PANEL_DELAY || j.control.is_paused())
        .collect();
    if shown.is_empty() {
        return None;
    }
    let mut panel = div()
        .absolute()
        .right(px(16.))
        .bottom(px(36.))
        .w(px(400.))
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded(px(8.))
        .border_1()
        .border_color(p.line)
        .bg(p.panel)
        .shadow_lg()
        .text_size(px(12.))
        .occlude();
    for j in shown {
        use std::sync::atomic::Ordering::Relaxed;
        let pr = &j.progress;
        let (bd, bt) = (pr.bytes_done.load(Relaxed), pr.bytes_total.load(Relaxed));
        let (id_, it) = (pr.items_done.load(Relaxed), pr.items_total.load(Relaxed));
        let counted = pr.counted.load(Relaxed);
        let frac = if bt > 0 {
            bd as f32 / bt as f32
        } else if it > 0 {
            id_ as f32 / it as f32
        } else {
            0.
        }
        .clamp(0., 1.);
        let paused = j.control.is_paused();
        let mut detail = if bt > 0 {
            format!(
                "{} of {}{}",
                crate::format::size(bd),
                crate::format::size(bt),
                if counted { "" } else { " (counting…)" }
            )
        } else {
            format!(
                "{} of {} items{}",
                crate::format::count(id_.min(it.max(id_)) as usize),
                crate::format::count(it as usize),
                if counted { "" } else { " (counting…)" }
            )
        };
        if let Some(s) = j.speed().filter(|_| !paused)
            && s > 0.
        {
            detail.push_str(&format!(" · {}/s", crate::format::size(s as u64)));
            if counted && bt > bd {
                let left = Duration::from_secs_f64((bt - bd) as f64 / s);
                detail.push_str(&format!(" · {} left", crate::format::duration(left)));
            }
        }
        if paused {
            detail.push_str(" · paused");
        }
        if j.asked.is_some() {
            detail.push_str(" · waiting for an answer");
        }
        let current = pr.current();
        let current = current
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let id = j.id;
        let (hub1, hub2) = (hub.clone(), hub.clone());
        panel = panel.child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_color(p.strong)
                                .child(j.title.clone()),
                        )
                        .child(
                            Button::new(("pause", id))
                                .ghost()
                                .xsmall()
                                .icon(if paused {
                                    IconName::Play
                                } else {
                                    IconName::Pause
                                })
                                .tooltip(if paused { "Resume" } else { "Pause" })
                                .on_click(move |_, _, cx| {
                                    hub1.update(cx, |h, cx| h.toggle_pause(id, cx))
                                }),
                        )
                        .child(
                            Button::new(("cancel", id))
                                .ghost()
                                .xsmall()
                                .icon(IconName::X)
                                .tooltip("Cancel")
                                .on_click(move |_, _, cx| {
                                    hub2.update(cx, |h, cx| h.cancel(id, cx))
                                }),
                        ),
                )
                .child(Bar::new(("bar", id)).value(frac * 100.))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .text_color(p.weak)
                        .child(div().flex_shrink_0().child(detail))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(current),
                        ),
                ),
        );
    }
    Some(panel.into_any_element())
}

// ---------------------------------------------------------------------------------------
// Questions (OPS-3, OPS-4, OPS-5, OPS-15)
// ---------------------------------------------------------------------------------------

/// Shows a job's question in `window`. Closing the dialog without an answer cancels the
/// job (its reply sender is dropped).
pub fn show_question(
    hub: Entity<JobHub>,
    id: u64,
    question: Question,
    reply: mpsc::Sender<Reply>,
    window: &mut Window,
    cx: &mut App,
) {
    use gpui_kit::component::Sizable as _;
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::component::button::{Button, ButtonVariants as _};
    use gpui_kit::component::checkbox::Checkbox;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    let reply = Rc::new(RefCell::new(Some(reply)));
    let for_all = Rc::new(Cell::new(false));
    type Choices = Vec<(Answer, &'static str, bool)>;
    let (title, body, choices): (String, Vec<String>, Choices) = match &question {
        Question::Conflict {
            source,
            dest,
            source_info,
            dest_info,
            replace_allowed,
        } => {
            let name = dest
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let where_ = dest
                .parent()
                .map(crate::window::display_path)
                .unwrap_or_default();
            let brief = |b: &ops::Brief| {
                if b.size == u64::MAX {
                    "From the archive".to_string()
                } else if b.is_dir {
                    format!("Folder, modified {}", crate::format::date(b.modified))
                } else {
                    format!(
                        "{}, modified {}",
                        crate::format::size(b.size),
                        crate::format::date(b.modified)
                    )
                }
            };
            let mut body = vec![
                format!("“{name}” already exists in {where_}."),
                format!(
                    "New: {}  ({})",
                    brief(source_info),
                    crate::window::display_path(source)
                ),
                format!("Existing: {}", brief(dest_info)),
            ];
            if !replace_allowed {
                body.push("A file cannot replace a folder, or a folder a file.".into());
            }
            let mut c = Vec::new();
            if *replace_allowed {
                c.push((Answer::Replace, "Replace", false));
            }
            c.push((Answer::KeepBoth, "Keep both", false));
            c.push((Answer::Skip, "Skip", true));
            (format!("Replace or skip “{name}”?"), body, c)
        }
        Question::Error {
            path,
            action,
            message,
            ..
        } => (
            format!("Could not {action} an item"),
            vec![crate::window::display_path(path), message.clone()],
            vec![
                (Answer::Retry, "Try again", true),
                (Answer::Skip, "Skip", false),
                (Answer::SkipAll, "Skip all like this", false),
            ],
        ),
        Question::NoSpace { dest, needed, free } => (
            "Not enough free space".into(),
            vec![format!(
                "{} needs about {} more, but only {} is free there.",
                crate::window::display_path(dest),
                crate::format::size(*needed),
                crate::format::size(*free)
            )],
            vec![(Answer::Continue, "Continue anyway", false)],
        ),
        Question::CannotTrash { paths, reason } => {
            let n = paths.len();
            let what = if n == 1 {
                format!(
                    "“{}”",
                    paths[0]
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default()
                )
            } else {
                format!("{n} items")
            };
            (
                format!("{what} cannot go to the trash"),
                vec![
                    reason.clone(),
                    "Delete permanently instead? This cannot be undone.".into(),
                ],
                vec![(Answer::DeletePermanently, "Delete permanently", false)],
            )
        }
    };
    let is_conflict = matches!(question, Question::Conflict { .. });
    let is_error = matches!(question, Question::Error { .. });
    let danger = matches!(question, Question::CannotTrash { .. });
    window.open_dialog(cx, move |dialog, _, cx| {
        let p = crate::theme::palette(cx);
        let mut content = div().flex().flex_col().gap_2();
        for (i, line) in body.iter().enumerate() {
            content = content.child(
                div()
                    .text_color(if i == 0 { p.strong } else { p.weak })
                    .child(line.clone()),
            );
        }
        if is_conflict {
            let fa = for_all.clone();
            content = content.child(
                Checkbox::new("for-all")
                    .label("Do this for all conflicts in this job")
                    .checked(fa.get())
                    .on_click(move |v: &bool, w, _| {
                        fa.set(*v);
                        w.refresh();
                    }),
            );
        }
        let mut footer = div().flex().flex_row().justify_end().gap_2();
        let answer = {
            let reply = reply.clone();
            let for_all = for_all.clone();
            let hub = hub.clone();
            move |a: Answer, w: &mut Window, cx: &mut App| {
                if let Some(tx) = reply.borrow_mut().take() {
                    let _ = tx.send(Reply {
                        answer: a,
                        for_all: for_all.get() && is_conflict,
                    });
                }
                hub.update(cx, |h, cx| h.answered(id, cx));
                w.close_dialog(cx);
            }
        };
        let answer = Rc::new(answer);
        let a = answer.clone();
        footer = footer.child(
            Button::new("q-cancel")
                .small()
                .label(if is_error || is_conflict {
                    "Cancel the operation"
                } else {
                    "Cancel"
                })
                .on_click(move |_, w, cx| a(Answer::Cancel, w, cx)),
        );
        for (k, (ans, label, primary)) in choices.iter().copied().enumerate() {
            let a = answer.clone();
            let mut b = Button::new(("q", k)).small().label(label);
            if primary {
                b = b.primary();
            }
            if danger {
                b = b.danger();
            }
            footer = footer.child(b.on_click(move |_, w, cx| a(ans, w, cx)));
        }
        dialog
            .title(title.clone())
            .w(px(520.))
            .child(content)
            .footer(footer)
    });
}
