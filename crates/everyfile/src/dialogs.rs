//! Dialogs: run a program (TRD OPN-4), Settings, About, Search syntax, Keyboard shortcuts
//! (WIN-7) and renaming a pin.

use std::path::PathBuf;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Disableable as _, Selectable as _, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::explorer::Explorer;
use crate::format;
use crate::model::settings::{Density, Settings, ThemeChoice};
use crate::theme;

/// Asks before running a program or desktop entry; double-click never runs one silently.
pub fn confirm_run(path: PathBuf, window: &mut Window, cx: &mut App) {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let shown = path.display().to_string();
    window.open_alert_dialog(cx, move |alert, _, _| {
        let path = path.clone();
        alert
            .title(format!("Run “{name}”?"))
            .description(format!(
                "{shown} is a program. Run it, or open it as a file?"
            ))
            .show_cancel(true)
            .ok_text("Run")
            .on_ok(move |_, window, cx| {
                // A desktop entry starts as the application it describes (OPN-7).
                if everyfile_fs::mime::is_desktop_entry(&path) {
                    crate::apps::run_desktop_entry(&path, String::new(), window, cx);
                } else if let Err(e) = crate::launch::run(&path) {
                    window.push_notification(format!("Could not run it: {e}"), cx);
                }
                true
            })
    });
}

fn row(label: &'static str, control: impl IntoElement) -> impl IntoElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_3()
        .child(div().w(px(150.)).flex_shrink_0().child(label))
        // `min_w_0`: the control may be narrower than its text, so a long line wraps
        // instead of pushing the row out of the dialog.
        .child(div().flex_1().min_w_0().child(control))
}

/// The Settings form; it keeps its own copy until Save.
struct SettingsForm {
    s: Settings,
    default_location: Entity<InputState>,
    terminal: Entity<InputState>,
    /// Whether Everyfile handles folders for other apps (CLI-4) and who answers their
    /// "Show in folder" (CLI-6); read on a thread.
    fm: Option<FmState>,
    /// What the last click on the button led to, when it needs saying.
    fm_note: Option<String>,
    /// The button's change is being made (files, the bus); the button waits for it.
    fm_busy: bool,
}

type FmState = (everyfile_desktop::FileManagerStatus, crate::fm1::Answers);

impl SettingsForm {
    /// The file manager status; it reads files and asks the session bus, so not on the UI
    /// thread.
    fn fm_state() -> FmState {
        (
            everyfile_desktop::file_manager_status(&everyfile_desktop::Dirs::from_env()),
            crate::fm1::who_answers(),
        )
    }

    /// Reads the file manager status off the UI thread.
    fn read_fm(cx: &mut Context<Self>) {
        let (tx, rx) = smol::channel::bounded(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(Self::fm_state());
        });
        cx.spawn(async move |this, cx| {
            if let Ok(st) = rx.recv().await {
                let _ = this.update(cx, |f: &mut SettingsForm, cx| {
                    f.fm = Some(st);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Makes Everyfile the default file manager, or stops it being one (CLI-4, CLI-6). The
    /// change is made on a thread; the row shows the new state when it is done.
    fn set_fm(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.fm_busy {
            return;
        }
        self.fm_busy = true;
        self.fm_note = None;
        cx.notify();
        let (tx, rx) = smol::channel::bounded(1);
        std::thread::spawn(move || {
            let note = match crate::fm1::set_default(on) {
                Ok(Some(w)) => Some(format!("Saved, but {w}.")),
                Ok(None) => None,
                Err(e) => Some(format!("Not changed: {e}")),
            };
            let _ = tx.send_blocking((note, Self::fm_state()));
        });
        cx.spawn(async move |this, cx| {
            let done = rx.recv().await.ok();
            let _ = this.update(cx, |f: &mut SettingsForm, cx| {
                if let Some((note, st)) = done {
                    f.fm_note = note;
                    f.fm = Some(st);
                }
                f.fm_busy = false;
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for SettingsForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = theme::palette(cx);
        let s = self.s.clone();
        let mut themes = div().flex().flex_row().gap_1();
        // The chosen one of a set is drawn as the primary button: the Kit's "selected" look
        // of a plain button is too close to the unselected one to tell them apart.
        for (choice, label) in ThemeChoice::ALL {
            let chosen = s.theme == choice;
            themes = themes.child(
                Button::new(label)
                    .small()
                    .label(label)
                    .selected(chosen)
                    .when(chosen, |b| b.primary())
                    .on_click(cx.listener(move |f, _, _, cx| {
                        f.s.theme = choice;
                        cx.notify();
                    })),
            );
        }
        let mut density = div().flex().flex_row().gap_1();
        for (d, label) in [
            (Density::Compact, "Compact"),
            (Density::Comfortable, "Comfortable"),
        ] {
            let chosen = s.density == d;
            density = density.child(
                Button::new(label)
                    .small()
                    .label(label)
                    .selected(chosen)
                    .when(chosen, |b| b.primary())
                    .on_click(cx.listener(move |f, _, _, cx| {
                        f.s.density = d;
                        cx.notify();
                    })),
            );
        }
        let check =
            |id: &'static str, label: &'static str, on: bool, set: fn(&mut Settings, bool)| {
                Checkbox::new(id)
                    .label(label)
                    .checked(on)
                    .on_click(cx.listener(move |f, v: &bool, _, cx| {
                        set(&mut f.s, *v);
                        cx.notify();
                    }))
            };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(row("Theme", themes))
            .child(row("Row height", density))
            .child(row("New tabs open", Input::new(&self.default_location).small()))
            .child(row("Terminal command", Input::new(&self.terminal).small()))
            .child(div().text_size(px(12.)).text_color(p.weak).child(
                "Empty: home folder; the first terminal found. In the command, {dir} stands for the folder.",
            ))
            .child(check("restore", "Reopen the last tabs at start", s.restore_tabs, |s, v| s.restore_tabs = v))
            .child(check("follow", "Navigation pane follows the current folder", s.tree_follows, |s, v| s.tree_follows = v))
            .child(check("typing", "Typing in the list starts a search", s.typing_searches, |s, v| s.typing_searches = v))
            .child(check("many", "Ask before opening more than 10 files", s.confirm_many_opens, |s, v| s.confirm_many_opens = v))
            .child(row(
                "File manager",
                {
                    use crate::fm1::Answers;
                    let is_default = self
                        .fm
                        .as_ref()
                        .is_some_and(|(f, _)| f.default_in_user_list && f.service_installed);
                    let status = match &self.fm {
                        None => "Checking…".to_string(),
                        Some((f, answers)) if f.effective_default && f.service_installed => {
                            match answers {
                                Answers::Everyfile => "Everyfile opens folders for other apps and answers their \"Show in folder\".".into(),
                                Answers::Other(program) => format!("Everyfile opens folders for other apps. \"Show in folder\" is answered by {program} until that program closes."),
                                Answers::Nobody | Answers::Unknown => "Everyfile opens folders for other apps.".into(),
                            }
                        }
                        Some((f, _)) => match &f.overridden {
                            Some(w) => format!("Another file manager is the default: {w}."),
                            None => "Another file manager opens folders for other apps.".into(),
                        },
                    };
                    div()
                        .flex()
                        .flex_col()
                        // The button keeps its own width whatever the line under it says.
                        .items_start()
                        .gap_1()
                        .child(
                            Button::new("fm-default")
                                .small()
                                .label(if is_default {
                                    "Stop being the default"
                                } else {
                                    "Make Everyfile the default"
                                })
                                .disabled(self.fm.is_none() || self.fm_busy)
                                .on_click(cx.listener(move |f, _, _, cx| f.set_fm(!is_default, cx))),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(p.weak)
                                .child(if self.fm_busy {
                                    "Working…".to_string()
                                } else {
                                    self.fm_note.clone().unwrap_or(status)
                                }),
                        )
                },
            ))
            .child(check("slowclick", "Click a selected item's name again to rename it", s.slow_click_rename, |s, v| s.slow_click_rename = v))
    }
}

pub fn settings(e: &mut Explorer, window: &mut Window, cx: &mut Context<Explorer>) {
    let s = e.settings.clone();
    let default_location = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("~")
            .default_value(s.default_location.clone())
    });
    let terminal = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("automatic")
            .default_value(s.terminal.clone())
    });
    let form = cx.new(|cx| {
        SettingsForm::read_fm(cx);
        SettingsForm {
            s,
            default_location,
            terminal,
            fm: None,
            fm_note: None,
            fm_busy: false,
        }
    });
    let this = cx.entity().downgrade();
    window.open_dialog(cx, move |dialog, _, _| {
        let form = form.clone();
        let this = this.clone();
        dialog
            .title("Settings")
            .w(px(560.))
            .child(form.clone())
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
                    .child(
                        Button::new("save")
                            .small()
                            .primary()
                            .label("Save")
                            .on_click(move |_, w, cx| {
                                let f = form.read(cx);
                                let mut s = f.s.clone();
                                s.default_location =
                                    f.default_location.read(cx).value().to_string();
                                s.terminal = f.terminal.read(cx).value().to_string();
                                let _ = this.update(cx, |e, cx| e.apply_settings(s, w, cx));
                                w.close_dialog(cx);
                            }),
                    ),
            )
    });
}

pub fn about(e: &mut Explorer, window: &mut Window, cx: &mut Context<Explorer>) {
    let hub = e.hub.read(cx);
    let mut lines = vec![
        format!("Version {}", env!("CARGO_PKG_VERSION")),
        "A file explorer for Linux with instant whole-disk search.".into(),
        "Free software under the Apache License 2.0.".into(),
        String::new(),
        format!(
            "Settings: {}",
            crate::model::settings::settings_path().display()
        ),
        format!(
            "Indexed folders: {}",
            everyfile_core::config::Config::path().display()
        ),
        format!("Index: {}", hub.cache_path().display()),
    ];
    if let Some(s) = &hub.snapshot {
        let mem = s.index.memory_bytes() + s.meta.as_ref().map_or(0, |m| m.memory_bytes());
        lines.push(format!(
            "{} entries, {} folders, {:.0} MiB in memory",
            format::count(s.index.len()),
            format::count(s.index.dir_count()),
            mem as f64 / (1 << 20) as f64
        ));
    }
    let r = &hub.report;
    if r.finished.is_some() {
        lines.push(format!(
            "Last scan: walk {}, build {}, total {}, {} unreadable",
            format::millis(r.walk),
            format::millis(r.build),
            format::millis(r.total),
            format::count(r.errors)
        ));
    }
    window.open_dialog(cx, move |dialog, _, cx| {
        let p = theme::palette(cx);
        dialog
            .title("About Everyfile")
            .w(px(560.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(lines.iter().enumerate().map(|(i, l)| {
                        div()
                            .when(i >= 3, |d| d.text_size(px(12.)).text_color(p.weak))
                            .child(l.clone())
                    })),
            )
    });
}

const SYNTAX: &[(&str, &str)] = &[
    ("report 2024", "names containing both words"),
    ("jpg | png", "either word"),
    ("!node_modules", "exclude names containing the word"),
    ("\"two words\"", "the exact text, spaces included"),
    ("src/main", "a word with / matches the full path"),
    ("*.rs   ab?.txt", "wildcards match the whole name"),
    ("ext:jpg;png", "by extension"),
    (
        "file:   folder:",
        "only files, only folders (combine: folder:src)",
    ),
    (
        "size:>100mb",
        "by size; also <, >=, 1k..5m, empty, tiny … gigantic",
    ),
    ("case:README", "this word case-sensitively"),
    ("path:docs", "this word against the full path"),
    ("wfn:Makefile", "whole file name"),
    ("regex:^\\d+\\.log$", "a regular expression"),
];

fn table(
    rows: &'static [(&'static str, &'static str)],
    window: &mut Window,
    cx: &mut App,
    title: &'static str,
) {
    window.open_dialog(cx, move |dialog, _, cx| {
        let p = theme::palette(cx);
        dialog
            .title(title)
            .w(px(620.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .children(rows.iter().enumerate().map(|(i, (a, b))| {
                        div()
                            .flex()
                            .flex_row()
                            .gap_3()
                            .px_2()
                            .py(px(3.))
                            .when(i % 2 == 0, |d| d.bg(p.panel))
                            .child(
                                div()
                                    .w(px(210.))
                                    .flex_shrink_0()
                                    .font_family("monospace")
                                    .text_color(p.strong)
                                    .child(*a),
                            )
                            .child(div().text_color(p.text).child(*b))
                    })),
            )
    });
}

pub fn syntax(window: &mut Window, cx: &mut App) {
    table(SYNTAX, window, cx, "Search syntax");
}

const SHORTCUTS: &[(&str, &str)] = &[
    ("Ctrl+T / Ctrl+W", "new tab / close tab"),
    ("Ctrl+Shift+T", "reopen the last closed tab"),
    ("Ctrl+Tab, Ctrl+PgDn / PgUp", "next / previous tab"),
    ("Ctrl+1 … Ctrl+9", "go to tab (9: the last)"),
    (
        "Alt+Left / Alt+Right",
        "back / forward (also mouse buttons)",
    ),
    ("Alt+Up, Backspace", "up / back"),
    ("Ctrl+L, Alt+D, F4", "edit the address"),
    ("Ctrl+F, Ctrl+E, F3", "search this folder"),
    ("Ctrl+Shift+F", "search everywhere"),
    (
        "Enter / Ctrl+Enter",
        "open / in a new tab (result: show in folder)",
    ),
    ("Ctrl+A, Shift+arrows, Ctrl+Space", "select"),
    ("Ctrl+Shift+C", "copy path"),
    ("Ctrl+H", "show hidden items"),
    ("F5, Ctrl+R", "refresh (in search: rescan the index)"),
    ("F6, Tab", "next pane"),
    ("Esc", "leave the address bar, clear the search"),
    ("Ctrl+, / F1", "settings / this list"),
    ("Ctrl+Q", "quit"),
];

pub fn shortcuts(window: &mut Window, cx: &mut App) {
    table(SHORTCUTS, window, cx, "Keyboard shortcuts");
}

pub fn rename_pin(e: &mut Explorer, index: usize, window: &mut Window, cx: &mut Context<Explorer>) {
    let current = e
        .session
        .pins
        .as_ref()
        .and_then(|p| p.get(index))
        .map(|p| p.label.clone())
        .unwrap_or_default();
    let input = cx.new(|cx| InputState::new(window, cx).default_value(current));
    let this = cx.entity().downgrade();
    let first = std::cell::Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if first.replace(false) {
            input.update(cx, |i, cx| {
                i.focus(window, cx);
                i.select_all(window, cx);
            });
        }
        let input = input.clone();
        let this = this.clone();
        let input2 = input.clone();
        dialog
            .title("Rename pin")
            .w(px(420.))
            .child(Input::new(&input))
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
                    .child(
                        Button::new("ok")
                            .small()
                            .primary()
                            .label("Rename")
                            .on_click(move |_, w, cx| {
                                let label = input2.read(cx).value().to_string();
                                let _ = this.update(cx, |e, cx| e.rename_pin(index, label, cx));
                                w.close_dialog(cx);
                            }),
                    ),
            )
    });
}

/// One line of the Devices overview.
#[derive(Clone)]
struct DeviceLine {
    label: String,
    detail: String,
    mount: Option<PathBuf>,
    block: Option<String>,
    ejectable: bool,
    space: Option<(u64, u64)>,
}

/// Devices overview (TRD DEV-5): each volume with a usage bar, free and total space, and
/// Open, Eject or Mount. Space is read off the UI thread; a volume that does not answer
/// within a second (a stalled network share) shows no bar.
pub fn devices(e: &mut Explorer, window: &mut Window, cx: &mut Context<Explorer>) {
    let hub = e.devices.read(cx);
    let lines: Vec<DeviceLine> = if hub.entries.is_empty() {
        e.nav
            .devices
            .iter()
            .map(|r| DeviceLine {
                label: r.label.clone(),
                detail: r
                    .path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default(),
                mount: r.path.clone(),
                block: None,
                ejectable: false,
                space: None,
            })
            .collect()
    } else {
        hub.entries
            .iter()
            .map(|d| {
                let mount = d.volume.as_ref().map(|v| v.mount_point.clone());
                let label = match (&d.volume, &d.block) {
                    (Some(v), _) => v.label.clone(),
                    (None, Some(b)) => b.display_name(),
                    _ => String::new(),
                };
                let detail = match (&mount, &d.block) {
                    (Some(m), _) => m.display().to_string(),
                    (None, Some(b)) => format!("{} · not mounted", b.device.display()),
                    _ => String::new(),
                };
                DeviceLine {
                    ejectable: mount.as_ref().is_some_and(|m| hub.can_eject(m)),
                    label,
                    detail,
                    block: d
                        .block
                        .as_ref()
                        .filter(|_| mount.is_none())
                        .map(|b| b.object_path.clone()),
                    mount,
                    space: None,
                }
            })
            .collect()
    };
    let (tx, rx) = smol::channel::unbounded::<(usize, (u64, u64))>();
    for (i, l) in lines.iter().enumerate() {
        if let Some(m) = l.mount.clone() {
            // Pictures show the demo home's space, not the machine's disk (APP-8).
            #[cfg(feature = "screenshot")]
            let m = if crate::shot::active() {
                everyfile_fs::places::home()
            } else {
                m
            };
            let tx = tx.clone();
            std::thread::Builder::new()
                .name("everyfile-statvfs".into())
                .spawn(move || {
                    if let Ok(s) = everyfile_fs::devices::space(&m) {
                        let _ = tx.send_blocking((i, s));
                    }
                })
                .ok();
        }
    }
    drop(tx);
    // The dialog opens at once; space figures fill in as each answer arrives. A stalled
    // share only leaves its line without figures.
    let lines = std::rc::Rc::new(std::cell::RefCell::new(lines));
    show_devices(lines.clone(), window, cx);
    cx.spawn_in(window, async move |_, cx| {
        while let Ok((i, s)) = rx.recv().await {
            lines.borrow_mut()[i].space = Some(s);
            let _ = cx.update(|window, _| window.refresh());
        }
    })
    .detach();
}

fn show_devices(
    lines: std::rc::Rc<std::cell::RefCell<Vec<DeviceLine>>>,
    window: &mut Window,
    cx: &mut Context<Explorer>,
) {
    let this = cx.entity().downgrade();
    window.open_dialog(cx, move |dialog, _, cx| {
        let p = theme::palette(cx);
        let lines = lines.borrow();
        let rows = lines.iter().enumerate().map(|(i, l)| {
            let used = l
                .space
                .map(|(free, total)| (total.saturating_sub(free), free, total));
            let fill = used.map_or(
                0.,
                |(u, _, t)| if t == 0 { 0. } else { u as f32 / t as f32 },
            );
            let full = fill > 0.9;
            let mut buttons = div().flex().flex_row().gap_1();
            if let Some(m) = l.mount.clone() {
                let this = this.clone();
                buttons =
                    buttons.child(Button::new(("dev-open", i)).small().label("Open").on_click(
                        move |_, window, cx| {
                            window.close_dialog(cx);
                            let _ = this.update(cx, |e, cx| {
                                e.navigate(
                                    crate::model::history::Location::Folder(m.clone()),
                                    window,
                                    cx,
                                )
                            });
                        },
                    ));
            }
            if l.ejectable
                && let Some(m) = l.mount.clone()
            {
                let this = this.clone();
                buttons = buttons.child(
                    Button::new(("dev-eject", i))
                        .small()
                        .label("Eject")
                        .on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            let _ = this.update(cx, |e, cx| e.eject(m.clone(), window, cx));
                        }),
                );
            }
            if let Some(b) = l.block.clone() {
                let this = this.clone();
                buttons = buttons.child(
                    Button::new(("dev-mount", i))
                        .small()
                        .label("Mount")
                        .on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            let _ =
                                this.update(cx, |e, cx| e.mount_and_open(b.clone(), window, cx));
                        }),
                );
            }
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .py_2()
                .border_b_1()
                .border_color(p.line)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().text_color(p.strong).child(l.label.clone()))
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(p.weak)
                                .child(l.detail.clone()),
                        )
                        .when_some(used, |d, (_, free, total)| {
                            d.child(
                                div().h(px(6.)).w_full().rounded(px(3.)).bg(p.line).child(
                                    div()
                                        .h_full()
                                        .rounded(px(3.))
                                        .w(relative(fill))
                                        .bg(if full { p.error } else { p.accent }),
                                ),
                            )
                            .child(
                                div().text_size(px(12.)).text_color(p.weak).child(format!(
                                    "{} free of {}",
                                    format::size(free),
                                    format::size(total)
                                )),
                            )
                        }),
                )
                .child(buttons)
        });
        dialog
            .title("Devices")
            .w(px(560.))
            .child(div().flex().flex_col().children(rows))
    });
}
