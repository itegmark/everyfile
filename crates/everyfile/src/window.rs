//! Starting the app, opening the window, and the window's layout and commands (TRD WIN-1).

use std::path::Path;

use gpui_kit::component::TitleBar;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::actions::*;
use crate::explorer::{Explorer, Launch};
use crate::model::history::Location;
use crate::model::settings::{self, Session, Settings};
use crate::services::{IndexHub, WatchHub};
use crate::theme;

/// Once per process: components, theme, keys, the index and the watcher.
pub fn init_app(use_cache: bool, cx: &mut App) {
    gpui_kit::init(cx);
    let (s, _) = settings::load::<Settings>(&settings::settings_path());
    theme::apply(s.theme, cx.window_appearance(), cx);
    bind(cx);
    IndexHub::start(use_cache, cx);
    WatchHub::start(cx);
    crate::jobs::JobHub::start_hub(cx);
    crate::devices::DeviceHub::start(cx);
    crate::apps::AppsHub::start(cx);
    cx.on_action(|_: &Quit, cx| quit(cx));
    cx.on_app_quit(|cx| {
        IndexHub::global(cx).read(cx).cancel();
        async {}
    })
    .detach();
}

/// Asks whether to stop the running operations; if so, stops them and then quits or
/// closes the window once they have ended (what was done stays undoable).
pub fn confirm_stop_jobs(
    jobs: Entity<crate::jobs::JobHub>,
    quitting: bool,
    window: &mut Window,
    cx: &mut App,
) {
    use gpui_kit::component::WindowExt as _;
    window.open_alert_dialog(cx, move |alert, _, _| {
        let jobs = jobs.clone();
        alert
            .title("File operations are still running")
            .description("Stop them and close? What was already done stays done and can be undone.")
            .show_cancel(true)
            .ok_text("Stop and close")
            .on_ok(move |_, window, cx| {
                jobs.update(cx, |h, cx| h.cancel_all(cx));
                let jobs = jobs.clone();
                let handle = window.window_handle();
                cx.spawn(async move |cx| {
                    // Give the jobs a moment to stop cleanly (temporary files removed).
                    for _ in 0..100 {
                        if !cx.update(|cx| jobs.read(cx).busy()) {
                            break;
                        }
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(50))
                            .await;
                    }
                    cx.update(|cx| {
                        if quitting {
                            save_all_and_quit(cx);
                        } else {
                            let _ = handle.update(cx, |_, window, _| window.remove_window());
                        }
                    });
                })
                .detach();
                true
            })
    });
}

/// Saves every window's session, then quits; asks first while operations run (OPS-1).
pub fn quit(cx: &mut App) {
    let jobs = crate::jobs::JobHub::global(cx);
    if jobs.read(cx).busy()
        && let Some(w) = cx.active_window().or_else(|| cx.windows().first().copied())
    {
        let _ = w.update(cx, |_, window, cx| {
            confirm_stop_jobs(jobs, true, window, cx)
        });
        return;
    }
    save_all_and_quit(cx);
}

fn save_all_and_quit(cx: &mut App) {
    for w in cx.windows() {
        if let Some(w) = w.downcast::<gpui_kit::component::Root>() {
            let _ = w.update(cx, |root, window, cx| {
                if let Ok(view) = root.view().clone().downcast::<Explorer>() {
                    view.update(cx, |e, cx| e.save_session(window, cx));
                }
            });
        }
    }
    cx.quit();
}

/// The options for a window of the saved size (TRD WIN-3, CLI-5).
pub fn window_options(session: &Session, cx: &App) -> WindowOptions {
    let size = size(
        px(session.window_width.max(640.)),
        px(session.window_height.max(400.)),
    );
    let bounds = Bounds::centered(None, size, cx);
    WindowOptions {
        window_bounds: Some(if session.maximized {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        }),
        app_id: Some("io.github.itegmark.Everyfile".into()),
        window_min_size: Some(gpui_kit::size(px(560.), px(360.))),
        window_decorations: Some(WindowDecorations::Client),
        ..TitleBar::window_options()
    }
}

pub fn open(launch: Launch, cx: &mut App) {
    let (session, _) = settings::load::<Session>(&settings::session_path());
    let options = window_options(&session, cx);
    gpui_kit::open_window(options, cx, move |window, cx| {
        window.on_window_should_close(cx, |window, cx| {
            // Closing the last window while operations run asks first (TRD OPS-1).
            let jobs = crate::jobs::JobHub::global(cx);
            if cx.windows().len() == 1 && jobs.read(cx).busy() {
                confirm_stop_jobs(jobs, false, window, cx);
                return false;
            }
            // Record the session; then close (the last window quits the app).
            if let Some(root) = window.root::<gpui_kit::component::Root>().flatten()
                && let Ok(view) = root.read(cx).view().clone().downcast::<Explorer>()
            {
                view.update(cx, |e, cx| e.save_session(window, cx));
            }
            true
        });
        cx.new(|cx| Explorer::new(launch, window, cx))
    })
    .detach_and_log_err(cx);
    cx.on_window_closed(|cx, _| {
        if cx.windows().is_empty() {
            cx.quit();
        }
    })
    .detach();
}

impl Render for Explorer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = theme::palette(cx);
        let nav_hidden = self.session.nav_hidden;
        div()
            .id("explorer")
            .key_context(EXPLORER)
            .size_full()
            .flex()
            .flex_col()
            .bg(p.bg)
            .text_color(p.text)
            .text_size(px(13.))
            .on_action(cx.listener(|this, _: &NewTab, w, cx| this.new_tab(None, true, w, cx)))
            .on_action(cx.listener(|this, _: &CloseTab, w, cx| {
                let i = this.active;
                this.close_tab(i, w, cx)
            }))
            .on_action(cx.listener(|this, _: &ReopenTab, w, cx| this.reopen_tab(w, cx)))
            .on_action(cx.listener(|this, _: &NextTab, w, cx| {
                let i = (this.active + 1) % this.tabs.len();
                this.activate_tab(i, w, cx)
            }))
            .on_action(cx.listener(|this, _: &PrevTab, w, cx| {
                let n = this.tabs.len();
                let i = (this.active + n - 1) % n;
                this.activate_tab(i, w, cx)
            }))
            .on_action(cx.listener(|this, a: &SelectTab, w, cx| {
                let i = if a.0 >= 9 {
                    this.tabs.len() - 1
                } else {
                    a.0 - 1
                };
                this.activate_tab(i, w, cx)
            }))
            .on_action(cx.listener(|this, _: &GoBack, w, cx| this.go_back(w, cx)))
            .on_action(cx.listener(|this, _: &GoForward, w, cx| this.go_forward(w, cx)))
            .on_action(cx.listener(|this, _: &GoUp, w, cx| this.go_up(w, cx)))
            .on_action(cx.listener(|this, _: &Refresh, w, cx| this.refresh_current(true, w, cx)))
            .on_action(
                cx.listener(|this, _: &Rescan, _, cx| this.hub.update(cx, |h, cx| h.rescan(cx))),
            )
            .on_action(cx.listener(|this, _: &EditAddress, w, cx| this.begin_address_edit(w, cx)))
            .on_action(cx.listener(|this, _: &FocusSearch, w, cx| {
                this.end_address_edit(cx);
                this.search.update(cx, |s, cx| {
                    s.focus(w, cx);
                    s.select_all(w, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &SearchEverywhere, w, cx| {
                let q = this.tab().query.clone();
                if this.tab().location != Location::Everywhere {
                    this.navigate(Location::Everywhere, w, cx);
                }
                this.search.update(cx, |s, cx| {
                    s.set_value(q.clone(), w, cx);
                    s.focus(w, cx);
                    s.select_all(w, cx);
                });
                this.set_query(q, w, cx);
            }))
            .on_action(cx.listener(|this, _: &Escape, w, cx| this.escape(w, cx)))
            .on_action(cx.listener(|this, _: &CopyPath, _, cx| this.copy_paths(cx)))
            .on_action(cx.listener(|this, _: &ToggleHidden, _, cx| this.toggle_hidden(cx)))
            .on_action(cx.listener(|this, _: &ToggleFlat, w, cx| this.toggle_flat(w, cx)))
            .on_action(cx.listener(|this, _: &ToggleNavPane, _, cx| {
                this.session.nav_hidden = !this.session.nav_hidden;
                this.save_session_soon(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &CycleFocus, w, cx| this.cycle_focus(false, w, cx)))
            .on_action(cx.listener(|this, _: &CycleFocusBack, w, cx| this.cycle_focus(true, w, cx)))
            .on_action(
                cx.listener(|this, _: &ShowSettings, w, cx| crate::dialogs::settings(this, w, cx)),
            )
            .on_action(cx.listener(|this, _: &ShowAbout, w, cx| crate::dialogs::about(this, w, cx)))
            .on_action(cx.listener(|_, _: &ShowSyntax, w, cx| crate::dialogs::syntax(w, cx)))
            .on_action(cx.listener(|_, _: &ShowShortcuts, w, cx| crate::dialogs::shortcuts(w, cx)))
            // File operations (TRD 5.7); their keys are bound in the list only.
            .on_action(cx.listener(|this, _: &Cut, _, cx| this.cut_copy(true, cx)))
            .on_action(cx.listener(|this, _: &Copy, _, cx| this.cut_copy(false, cx)))
            .on_action(cx.listener(|this, _: &Paste, w, cx| this.paste(None, w, cx)))
            .on_action(cx.listener(|this, _: &Rename, w, cx| this.rename_selected(w, cx)))
            .on_action(cx.listener(|this, _: &Delete, w, cx| this.delete_selected(false, w, cx)))
            .on_action(
                cx.listener(|this, _: &DeletePermanently, w, cx| this.delete_selected(true, w, cx)),
            )
            .on_action(cx.listener(|this, _: &Undo, w, cx| this.undo(false, w, cx)))
            .on_action(cx.listener(|this, _: &Redo, w, cx| this.undo(true, w, cx)))
            .on_action(cx.listener(|this, _: &NewFolder, w, cx| this.new_folder(w, cx)))
            .on_action(cx.listener(|this, _: &Properties, w, cx| this.show_properties(w, cx)))
            .on_action(
                cx.listener(|this, _: &RestoreFromTrash, w, cx| this.restore_selected(w, cx)),
            )
            .on_action(cx.listener(|this, _: &EmptyTrash, w, cx| this.empty_trash(w, cx)))
            .on_action(cx.listener(|this, _: &NewWindow, _, cx| {
                let folders = this.target_dir().into_iter().collect();
                open(
                    Launch {
                        folders,
                        ..Default::default()
                    },
                    cx,
                );
            }))
            // Mouse back and forward buttons anywhere in the window (TRD KEY-6).
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _, w, cx| this.go_back(w, cx)),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _, w, cx| this.go_forward(w, cx)),
            )
            .child(self.render_title_bar(window, cx))
            .child(self.render_nav_row(window, cx))
            .child(self.render_command_bar(window, cx))
            .child(
                div()
                    .id("body")
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .on_drag_move(cx.listener(|this, ev: &DragMoveEvent<PaneDrag>, _, cx| {
                        let x = ev.event.position.x - ev.bounds.origin.x;
                        this.session.nav_width = f32::from(x).clamp(140., 560.);
                        cx.notify();
                    }))
                    .on_drop(cx.listener(|this, _: &PaneDrag, _, cx| this.save_session_soon(cx)))
                    .when(!nav_hidden, |d| {
                        d.child(self.render_nav_pane(window, cx)).child(
                            div()
                                .id("pane-divider")
                                .w(px(5.))
                                .h_full()
                                .flex_shrink_0()
                                .cursor_col_resize()
                                .border_l_1()
                                .border_color(p.line)
                                .bg(p.bg)
                                .on_drag(PaneDrag, |d, _, _, cx| cx.new(|_| d.clone()))
                                .on_mouse_up(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| this.save_session_soon(cx)),
                                ),
                        )
                    })
                    .child(self.render_list(window, cx)),
            )
            .when_some(crate::jobs::render_panel(&self.jobs, cx), |d, panel| {
                d.child(panel)
            })
            .child(self.render_status_bar(window, cx))
    }
}

/// The navigation pane divider being dragged (TRD WIN-2).
#[derive(Clone)]
pub struct PaneDrag;

impl Render for PaneDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// A path for display: `~` for home.
pub fn display_path(p: &Path) -> String {
    let home = everyfile_fs::places::home();
    match p.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => p.display().to_string(),
    }
}
