//! Properties (TRD OPN-5, Alt+Enter): what an item is, its size with folder totals counted
//! live off the UI thread, its dates and owner; the name and permissions of a single item
//! can be changed. A rename goes through the job queue, so it can be undone.

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use everyfile_fs::ops::{Job, names};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::explorer::Explorer;
use crate::format;
use crate::jobs::Then;
use crate::theme;

/// Folder totals, counted on a thread.
#[derive(Default)]
struct Totals {
    files: AtomicU64,
    dirs: AtomicU64,
    bytes: AtomicU64,
    done: AtomicBool,
    stop: AtomicBool,
}

struct Single {
    path: PathBuf,
    meta: std::fs::Metadata,
    kind: String,
    link_target: Option<PathBuf>,
    owner: String,
    name: Entity<InputState>,
    mode: u32,
}

pub struct PropsView {
    paths: Vec<PathBuf>,
    single: Option<Single>,
    /// Sizes of the plain files among several items.
    files_bytes: u64,
    totals: Arc<Totals>,
    has_dirs: bool,
    problem: Option<String>,
    /// The window's explorer, for Change… (it opens Open with).
    owner: Option<WeakEntity<Explorer>>,
    _tick: Option<Task<()>>,
}

impl Drop for PropsView {
    fn drop(&mut self) {
        self.totals.stop.store(true, Ordering::Relaxed);
    }
}

fn count_tree(dir: &Path, dev: u64, t: &Totals) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        if t.stop.load(Ordering::Relaxed) {
            return;
        }
        let Ok(m) = e.path().symlink_metadata() else {
            continue;
        };
        if m.is_dir() {
            t.dirs.fetch_add(1, Ordering::Relaxed);
            if m.dev() == dev {
                count_tree(&e.path(), dev, t);
            }
        } else {
            t.files.fetch_add(1, Ordering::Relaxed);
            t.bytes.fetch_add(m.len(), Ordering::Relaxed);
        }
    }
}

/// The user or group name for an id, from /etc/passwd or /etc/group.
fn id_name(file: &str, id: u32) -> String {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|text| {
            text.lines().find_map(|l| {
                let mut f = l.split(':');
                let name = f.next()?;
                let _ = f.next();
                (f.next()?.parse::<u32>().ok()? == id).then(|| name.to_string())
            })
        })
        .unwrap_or_else(|| id.to_string())
}

impl PropsView {
    fn new(paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> PropsView {
        let totals = Arc::new(Totals::default());
        let mut dirs = Vec::new();
        let mut files_bytes = 0;
        for p in &paths {
            match p.symlink_metadata() {
                Ok(m) if m.is_dir() => dirs.push((p.clone(), m.dev())),
                Ok(m) => files_bytes += m.len(),
                Err(_) => {}
            }
        }
        let single = match paths.as_slice() {
            [p] => p.symlink_metadata().ok().map(|meta| {
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
                let kind = if meta.is_dir() {
                    "Folder".to_string()
                } else if meta.file_type().is_symlink() {
                    "Link".to_string()
                } else {
                    everyfile_fs::mime::file_type(
                        p.file_name()
                            .map_or(&b""[..], |n| everyfile_fs::path_bytes(Path::new(n))),
                    )
                    .description
                };
                Single {
                    path: p.clone(),
                    link_target: std::fs::read_link(p).ok(),
                    owner: format!(
                        "{} (group {})",
                        id_name("/etc/passwd", meta.uid()),
                        id_name("/etc/group", meta.gid())
                    ),
                    mode: meta.mode() & 0o777,
                    kind,
                    meta,
                    name: input,
                }
            }),
            _ => None,
        };
        let has_dirs = !dirs.is_empty();
        if has_dirs {
            let t = totals.clone();
            std::thread::Builder::new()
                .name("everyfile-props".into())
                .spawn(move || {
                    for (d, dev) in dirs {
                        count_tree(&d, dev, &t);
                    }
                    t.done.store(true, Ordering::Relaxed);
                })
                .ok();
        } else {
            totals.done.store(true, Ordering::Relaxed);
        }
        let tick = has_dirs.then(|| {
            let t = totals.clone();
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(200))
                        .await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                    if t.done.load(Ordering::Relaxed) {
                        let _ = this.update(cx, |_, cx| cx.notify());
                        break;
                    }
                }
            })
        });
        PropsView {
            owner: None,
            paths,
            single,
            files_bytes,
            totals,
            has_dirs,
            problem: None,
            _tick: tick,
        }
    }

    /// Applies a changed name (as an undoable job) and permissions. False when the name
    /// cannot be used.
    fn apply(
        &mut self,
        explorer: &WeakEntity<Explorer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(s) = &self.single else { return true };
        let new_name = s.name.read(cx).value().to_string();
        let old_name = s
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if new_name != old_name
            && let Err(p) = names::check(new_name.as_bytes())
        {
            self.problem = Some(p.message().into());
            cx.notify();
            return false;
        }
        let old_mode = s.meta.mode() & 0o777;
        if s.mode != old_mode
            && !s.meta.file_type().is_symlink()
            && let Err(e) = std::fs::set_permissions(
                &s.path,
                std::fs::Permissions::from_mode((s.meta.mode() & !0o777) | s.mode),
            )
        {
            window.push_notification(
                format!(
                    "The permissions could not be changed: {}",
                    everyfile_fs::ops::describe(&e)
                ),
                cx,
            );
        }
        if new_name != old_name {
            let job = Job::Rename {
                path: s.path.clone(),
                name: new_name.into_bytes(),
            };
            let _ = explorer.update(cx, |e, cx| e.start_job(job, Then::Nothing, window, cx));
        }
        true
    }
}

impl PropsView {
    /// "Opens with" and Change… for one regular file (OPN-5).
    fn opens_with(&self, cx: &mut Context<Self>) -> Option<Div> {
        let s = self.single.as_ref()?;
        if !s.meta.is_file() {
            return None;
        }
        let mime = crate::apps::common_mime(std::slice::from_ref(&s.path))?;
        let db = crate::apps::AppsHub::global(cx).read(cx).db.clone();
        let app = db
            .as_ref()
            .and_then(|d| d.default_for(&mime))
            .map(|a| a.name)
            .unwrap_or_else(|| "No app chosen".into());
        let (owner, path) = (self.owner.clone(), s.path.clone());
        Some(line(
            "Opens with",
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .child(app)
                .when_some(owner, |d, owner| {
                    d.child(Button::new("change-app").small().label("Change…").on_click(
                        move |_, window, cx| {
                            window.close_dialog(cx);
                            let (path, mime) = (path.clone(), mime.clone());
                            let _ = owner.update(cx, |e, cx| {
                                crate::apps::change_default(e, path, mime, window, cx)
                            });
                        },
                    ))
                }),
        ))
    }
}

fn line(label: &'static str, value: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_row()
        .items_start()
        .gap_3()
        .child(div().w(px(110.)).flex_shrink_0().child(label))
        .child(div().flex_1().min_w_0().child(value))
}

impl Render for PropsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = theme::palette(cx);
        let t = &self.totals;
        let counting = !t.done.load(Ordering::Relaxed);
        let bytes = self.files_bytes + t.bytes.load(Ordering::Relaxed);
        let files = t.files.load(Ordering::Relaxed) as usize;
        let dirs = t.dirs.load(Ordering::Relaxed) as usize;
        let size = format!(
            "{} ({} bytes){}",
            format::size(bytes),
            format::count(bytes as usize),
            if counting { " … counting" } else { "" }
        );
        let mut body = div()
            .flex()
            .flex_col()
            .gap_2()
            .text_size(px(13.))
            .text_color(p.text);
        match &self.single {
            Some(s) => {
                let folder = s
                    .path
                    .parent()
                    .map(crate::window::display_path)
                    .unwrap_or_default();
                body = body
                    .child(line("Name", Input::new(&s.name).small()))
                    .when_some(self.problem.clone(), |d, pr| {
                        d.child(line("", div().text_color(p.error).child(pr)))
                    })
                    .child(line("Type", s.kind.clone()))
                    .when_some(self.opens_with(cx), |d, row| d.child(row))
                    .child(line("Location", folder))
                    .when_some(s.link_target.clone(), |d, target| {
                        d.child(line("Points to", target.display().to_string()))
                    });
                if !s.meta.file_type().is_symlink() {
                    body = body.child(line("Size", size));
                }
                if self.has_dirs {
                    body = body.child(line(
                        "Contains",
                        format!(
                            "{} files, {} folders",
                            format::count(files),
                            format::count(dirs)
                        ),
                    ));
                }
                let when = |t: std::io::Result<std::time::SystemTime>| {
                    t.ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| format::date(d.as_secs() as i64))
                        .unwrap_or_else(|| "—".into())
                };
                body = body
                    .child(line("Created", when(s.meta.created())))
                    .child(line("Modified", when(s.meta.modified())))
                    .child(line("Accessed", when(s.meta.accessed())))
                    .child(line("Owner", s.owner.clone()));
                if !s.meta.file_type().is_symlink() {
                    let mut grid = div().flex().flex_col().gap_1();
                    for (who, shift) in [("Owner", 6u32), ("Group", 3), ("Others", 0)] {
                        let mut r = div()
                            .flex()
                            .flex_row()
                            .gap_3()
                            .child(div().w(px(56.)).text_color(p.weak).child(who));
                        for (what, bit) in [("Read", 4u32), ("Write", 2), ("Run", 1)] {
                            let mask = bit << shift;
                            r = r.child(
                                Checkbox::new(SharedString::from(format!("perm-{who}-{what}")))
                                    .label(what)
                                    .checked(s.mode & mask != 0)
                                    .on_click(cx.listener(move |v, on: &bool, _, cx| {
                                        if let Some(s) = &mut v.single {
                                            if *on {
                                                s.mode |= mask;
                                            } else {
                                                s.mode &= !mask;
                                            }
                                        }
                                        cx.notify();
                                    })),
                            );
                        }
                        grid = grid.child(r);
                    }
                    body = body.child(line("Permissions", grid));
                }
            }
            None => {
                body = body
                    .child(line("Items", format::items(self.paths.len())))
                    .child(line("Size", size));
                if self.has_dirs {
                    body = body.child(line(
                        "Contains",
                        format!(
                            "{} files, {} folders",
                            format::count(files),
                            format::count(dirs)
                        ),
                    ));
                }
                let folders: std::collections::BTreeSet<_> =
                    self.paths.iter().filter_map(|p| p.parent()).collect();
                if let [one] = folders.into_iter().collect::<Vec<_>>().as_slice() {
                    body = body.child(line("Location", crate::window::display_path(one)));
                }
            }
        }
        body
    }
}

impl Explorer {
    pub fn show_properties(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = if self.in_trash() {
            Vec::new()
        } else {
            let sel = self.selected_paths();
            if sel.is_empty() {
                self.target_dir().into_iter().collect()
            } else {
                sel
            }
        };
        self.properties_of(paths, window, cx);
    }

    /// Properties of the given items.
    pub fn properties_of(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let title = match paths.as_slice() {
            [one] => format!(
                "Properties of “{}”",
                one.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| one.display().to_string())
            ),
            _ => format!("Properties of {}", format::items(paths.len())),
        };
        let this = cx.entity().downgrade();
        let owner = this.clone();
        let view = cx.new(|cx| {
            let mut v = PropsView::new(paths, window, cx);
            v.owner = Some(owner);
            v
        });
        window.open_dialog(cx, move |dialog, _, _| {
            let (view, this) = (view.clone(), this.clone());
            dialog
                .title(title.clone())
                .w(px(520.))
                .child(view.clone())
                .footer(
                    div()
                        .flex()
                        .flex_row()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("cancel")
                                .small()
                                .label("Cancel")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(Button::new("ok").small().primary().label("OK").on_click(
                            move |_, w, cx| {
                                if view.update(cx, |v, cx| v.apply(&this, w, cx)) {
                                    w.close_dialog(cx);
                                }
                            },
                        )),
                )
        });
    }
}
