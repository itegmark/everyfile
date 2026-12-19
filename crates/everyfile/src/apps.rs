//! Other applications (TRD 5.14): Open with, the default app for a type, starting desktop
//! entries without a shell, and the terminal. The application database is read on a
//! thread and kept; it is read again when a window comes to the front, so apps installed
//! meanwhile appear. Launches run on threads too: a D-Bus activation can take seconds.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use everyfile_desktop::{AppDb, AppInfo, Dirs, LaunchOptions};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::explorer::Explorer;

#[derive(Default)]
pub struct AppsHub {
    pub db: Option<Arc<AppDb>>,
    loading: bool,
    loaded: Option<Instant>,
}

struct GlobalApps(Entity<AppsHub>);
impl Global for GlobalApps {}

/// Reading again sooner than this after the last read is skipped.
const FRESH: Duration = Duration::from_secs(5);

impl AppsHub {
    pub fn start(cx: &mut App) {
        let hub = cx.new(|_| AppsHub::default());
        cx.set_global(GlobalApps(hub.clone()));
        hub.update(cx, |h, cx| h.reload(cx));
    }

    pub fn global(cx: &App) -> Entity<AppsHub> {
        cx.global::<GlobalApps>().0.clone()
    }

    /// Reads the database again unless it was read a moment ago.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.loaded.is_some_and(|t| t.elapsed() < FRESH) {
            return;
        }
        self.loading = true;
        let (tx, rx) = smol::channel::bounded(1);
        std::thread::Builder::new()
            .name("everyfile-apps".into())
            .spawn(move || {
                let _ = tx.send_blocking(AppDb::load(&Dirs::from_env()));
            })
            .ok();
        cx.spawn(async move |this, cx| {
            let db = rx.recv().await.ok();
            let _ = this.update(cx, |h: &mut AppsHub, cx| {
                h.loading = false;
                if let Some(db) = db {
                    h.db = Some(Arc::new(db));
                    h.loaded = Some(Instant::now());
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// The MIME type shared by all `paths` (regular files only), if they have one.
pub fn common_mime(paths: &[PathBuf]) -> Option<String> {
    use std::os::unix::ffi::OsStrExt as _;
    let mut mime: Option<String> = None;
    for p in paths {
        let m = everyfile_fs::mime::file_type(p.file_name()?.as_bytes()).mime?;
        match &mime {
            None => mime = Some(m),
            Some(prev) if *prev == m => {}
            Some(_) => return None,
        }
    }
    mime
}

/// How long a launch waits for the compositor's activation token.
const TOKEN_WAIT: Duration = Duration::from_millis(400);

/// Asks the compositor for an activation token for a program about to start (OPN-6), so
/// its window may come to the front. Only Wayland gives one; call `token` on the launching
/// thread to wait for it.
pub fn token_request(cx: &mut App) -> Option<std::sync::mpsc::Receiver<String>> {
    std::env::var_os("WAYLAND_DISPLAY")?;
    let (url, rx) = gpui_platform_linux::activation_token_request();
    cx.open_url(&url);
    Some(rx)
}

/// The token asked for by `token_request`, if it comes in time.
pub fn token(rx: Option<std::sync::mpsc::Receiver<String>>) -> Option<String> {
    rx?.recv_timeout(TOKEN_WAIT).ok()
}

/// Starts `app` with `files` (OPN-7, OPN-3); a failure is shown in `window`.
pub fn launch(
    app: AppInfo,
    files: Vec<PathBuf>,
    terminal: String,
    window: &mut Window,
    cx: &mut App,
) {
    let (tx, rx) = smol::channel::bounded::<String>(1);
    let wanted = token_request(cx);
    std::thread::Builder::new()
        .name("everyfile-launch".into())
        .spawn(move || {
            let opts = LaunchOptions {
                activation_token: token(wanted),
                terminal,
            };
            if let Err(e) = everyfile_desktop::launch(&Dirs::from_env(), &app, &files, &opts) {
                let _ = tx.send_blocking(format!("Could not start {}: {e}", app.name));
            }
        })
        .ok();
    let handle = window.window_handle();
    cx.spawn(async move |cx| {
        if let Ok(msg) = rx.recv().await {
            let _ = handle.update(cx, |_, window, cx| window.push_notification(msg, cx));
        }
    })
    .detach();
}

/// A desktop entry the user chose to run (OPN-4), started as its own application.
pub fn run_desktop_entry(path: &Path, terminal: String, window: &mut Window, cx: &mut App) {
    let dirs = Dirs::from_env();
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let id = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    match AppInfo::parse(&text, &id, path, dirs.locale.as_deref()) {
        Ok(app) => launch(app, Vec::new(), terminal, window, cx),
        Err(e) => window.push_notification(format!("Could not start {id}: {e:?}"), cx),
    }
}

/// Open with ▸ (OPN-2): the apps registered for the type, the default first, then Choose
/// another app.
pub fn open_with_items(
    mut menu: gpui_kit::component::menu::PopupMenu,
    paths: Vec<PathBuf>,
    this: &WeakEntity<Explorer>,
    cx: &App,
) -> gpui_kit::component::menu::PopupMenu {
    let Some(mime) = common_mime(&paths) else {
        return menu.item(choose_item(paths, None, this));
    };
    let db = AppsHub::global(cx).read(cx).db.clone();
    let apps = db.as_ref().map(|d| d.apps_for(&mime)).unwrap_or_default();
    let default = db.as_ref().and_then(|d| d.default_for(&mime)).map(|a| a.id);
    if apps.is_empty() && db.is_none() {
        menu = menu.label("Loading the list of apps…");
    }
    for app in apps.into_iter().take(12) {
        let label = if Some(&app.id) == default.as_ref() {
            format!("{} (default)", app.name)
        } else {
            app.name.clone()
        };
        let (files, this) = (paths.clone(), this.clone());
        menu = menu.item(
            gpui_kit::component::menu::PopupMenuItem::new(label).on_click(move |_, window, cx| {
                let terminal = this
                    .upgrade()
                    .map(|e| e.read(cx).settings.terminal.clone())
                    .unwrap_or_default();
                launch(app.clone(), files.clone(), terminal, window, cx);
            }),
        );
    }
    menu.separator().item(choose_item(paths, Some(mime), this))
}

fn choose_item(
    paths: Vec<PathBuf>,
    mime: Option<String>,
    this: &WeakEntity<Explorer>,
) -> gpui_kit::component::menu::PopupMenuItem {
    let this = this.clone();
    gpui_kit::component::menu::PopupMenuItem::new("Choose another app…").on_click(
        move |_, window, cx| {
            if let Some(e) = this.upgrade() {
                e.update(cx, |e, cx| {
                    choose_app(e, paths.clone(), mime.clone(), window, cx)
                });
            }
        },
    )
}

/// Choose another app (OPN-2): every app, those for the type first; with "Always use this
/// app", the choice is saved in `mimeapps.list`, with a warning when a desktop-specific file
/// overrides it.
pub fn choose_app(
    e: &mut Explorer,
    paths: Vec<PathBuf>,
    mime: Option<String>,
    window: &mut Window,
    cx: &mut Context<Explorer>,
) {
    choose(e, paths, mime, false, window, cx)
}

/// Change… in Properties (OPN-5): the chosen app becomes the default for the type; nothing
/// is opened.
pub fn change_default(
    e: &mut Explorer,
    path: PathBuf,
    mime: String,
    window: &mut Window,
    cx: &mut Context<Explorer>,
) {
    choose(e, vec![path], Some(mime), true, window, cx)
}

fn choose(
    e: &mut Explorer,
    paths: Vec<PathBuf>,
    mime: Option<String>,
    set_only: bool,
    window: &mut Window,
    cx: &mut Context<Explorer>,
) {
    let Some(db) = AppsHub::global(cx).read(cx).db.clone() else {
        window.push_notification(
            "The list of apps is still loading; try again in a moment.",
            cx,
        );
        return;
    };
    let desktops = db.dirs().desktops.clone();
    let mut apps: Vec<AppInfo> = mime.as_deref().map(|m| db.apps_for(m)).unwrap_or_default();
    let recommended = apps.len();
    for a in db.all() {
        if a.should_show(&desktops) && !apps.iter().any(|x| x.id == a.id) {
            apps.push(a.clone());
        }
    }
    let type_text = paths
        .first()
        .and_then(|p| p.file_name())
        .map(|n| {
            use std::os::unix::ffi::OsStrExt as _;
            everyfile_fs::mime::file_type(n.as_bytes()).description
        })
        .unwrap_or_default();
    let always = Rc::new(Cell::new(set_only));
    let terminal = e.settings.terminal.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        let p = crate::theme::palette(cx);
        let list = div()
            .id("apps-list")
            .max_h(px(380.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .children(apps.iter().enumerate().map(|(i, app)| {
                let (app, files, always, mime, terminal) = (
                    app.clone(),
                    paths.clone(),
                    always.clone(),
                    mime.clone(),
                    terminal.clone(),
                );
                let name = app.name.clone();
                let detail = app
                    .generic_name
                    .clone()
                    .or(app.comment.clone())
                    .unwrap_or_default();
                div()
                    .id(("app", i))
                    .px_2()
                    .py_1()
                    .rounded(px(4.))
                    .hover(|s| s.bg(p.hover))
                    .when(i == recommended && recommended > 0, |d| {
                        d.mt_2().border_t_1().border_color(p.line)
                    })
                    .child(div().text_color(p.strong).child(name))
                    .when(!detail.is_empty(), |d| {
                        d.child(div().text_size(px(12.)).text_color(p.weak).child(detail))
                    })
                    .on_click(move |_, window, cx| {
                        if always.get()
                            && let Some(m) = &mime
                        {
                            match everyfile_desktop::set_default(&Dirs::from_env(), m, &app.id) {
                                Ok(Some(w)) => {
                                    window.push_notification(format!("Saved, but {w}."), cx)
                                }
                                Ok(None) => {}
                                Err(e) => window.push_notification(
                                    format!("The choice was not saved: {e}"),
                                    cx,
                                ),
                            }
                            AppsHub::global(cx).update(cx, |h, cx| {
                                h.loaded = None;
                                h.reload(cx);
                            });
                        }
                        window.close_dialog(cx);
                        if !set_only {
                            launch(app.clone(), files.clone(), terminal.clone(), window, cx);
                        }
                    })
            }));
        let always2 = always.clone();
        let title = if set_only {
            format!("Open {type_text} files with")
        } else {
            "Open with".to_string()
        };
        dialog
            .title(title)
            .w(px(460.))
            .child(div().flex().flex_col().gap_3().child(list).when(
                mime.is_some() && !set_only,
                |d| {
                    d.child(
                        Checkbox::new("always")
                            .label(format!("Always use this app for {type_text} files"))
                            .checked(always.get())
                            .on_click(move |v, window, _| {
                                always2.set(*v);
                                window.refresh();
                            }),
                    )
                },
            ))
    });
}
