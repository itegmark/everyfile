//! The window's frame: title bar with tabs (TRD 5.1), the row with Back, Forward, Up, the
//! address bar and the search box (5.3, 5.5), the command bar (WIN-4) and the status bar
//! (WIN-5).

use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Icon, Selectable as _, Sizable as _, TitleBar};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::explorer::{Explorer, Status};
use crate::format;
use crate::model::groups::GroupBy;
use crate::model::history::Location;
use crate::model::rows::{Col, ListKind, SortSpec};
use crate::model::settings::Density;
use crate::ops_ui::{DropTarget, FileDrag, HoverTarget};
use crate::theme::{self, Palette};

/// A tab being dragged to a new place (TRD TAB-4).
#[derive(Clone)]
pub struct TabDrag {
    pub ix: usize,
    pub title: SharedString,
}

impl Render for TabDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = theme::palette(cx);
        div()
            .px_3()
            .py_1()
            .rounded(px(5.))
            .bg(p.panel)
            .border_1()
            .border_color(p.accent)
            .text_color(p.strong)
            .text_size(px(12.))
            .child(self.title.clone())
    }
}

fn item(
    label: &str,
    this: &WeakEntity<Explorer>,
    f: impl Fn(&mut Explorer, &mut Window, &mut Context<Explorer>) + 'static,
) -> PopupMenuItem {
    let this = this.clone();
    PopupMenuItem::new(label.to_string()).on_click(move |_, window, cx| {
        let _ = this.update(cx, |e, cx| f(e, window, cx));
    })
}

pub fn menu_item(
    label: &str,
    this: &WeakEntity<Explorer>,
    f: impl Fn(&mut Explorer, &mut Window, &mut Context<Explorer>) + 'static,
) -> PopupMenuItem {
    item(label, this, f)
}

fn icon(name: IconName, color: Hsla) -> Icon {
    Icon::new(name).size(px(15.)).text_color(color)
}

impl Explorer {
    // -----------------------------------------------------------------------------------
    // Title bar and tabs
    // -----------------------------------------------------------------------------------

    pub fn render_title_bar(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = theme::palette(cx);
        let this = cx.entity().downgrade();
        let mut strip = div()
            .flex()
            .flex_row()
            .items_end()
            .h_full()
            .min_w_0()
            .overflow_hidden()
            .gap(px(2.));
        let n = self.tabs.len();
        for i in 0..n {
            strip = strip.child(self.render_tab(i, &p, &this, cx));
        }
        strip = strip.child(
            div().pl_1().flex().items_center().h_full().child(
                Button::new("new-tab")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Plus)
                    .tooltip("New tab (Ctrl+T)")
                    .on_click(cx.listener(|this, _, w, cx| this.new_tab(None, true, w, cx))),
            ),
        );
        TitleBar::new()
            .child(div().flex_1().min_w_0().h_full().pl(px(4.)).child(strip))
            .into_any_element()
    }

    fn render_tab(
        &self,
        i: usize,
        p: &Palette,
        this: &WeakEntity<Explorer>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tab = &self.tabs[i];
        let active = i == self.active;
        let title: SharedString = tab.title().into();
        let tab_icon = if tab.location == Location::Trash {
            IconName::Trash
        } else if tab.is_search() {
            IconName::Search
        } else {
            IconName::FolderClosed
        };
        let group: SharedString = format!("tab-{i}").into();
        let bg = if active { p.bg } else { p.panel };
        let accent = p.accent;
        let tab_folder = if tab.is_search() {
            None
        } else {
            tab.location.folder().map(Path::to_path_buf)
        };
        let el = div()
            .id(("tab", i))
            .group(group.clone())
            .h(px(30.))
            .min_w(px(90.))
            .max_w(px(230.))
            .flex_1()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .pl_3()
            .pr_1()
            .rounded_t(px(7.))
            .bg(bg)
            .when(active, |d| d.border_1().border_b_0().border_color(p.line))
            .when(!active, |d| d.hover(|s| s.bg(p.hover)))
            .text_size(px(12.5))
            .text_color(if active { p.strong } else { p.weak })
            .tooltip({
                let t = match &tab.location {
                    Location::Folder(f) => f.display().to_string(),
                    Location::Everywhere => "Everywhere".into(),
                    Location::Trash => "Trash".into(),
                };
                move |w, cx| gpui_kit::component::tooltip::Tooltip::new(t.clone()).build(w, cx)
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, w, cx| {
                    w.prevent_default();
                    this.activate_tab(i, w, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _, w, cx| this.close_tab(i, w, cx)),
            )
            .on_drag(
                TabDrag {
                    ix: i,
                    title: title.clone(),
                },
                |d, _, _, cx| cx.new(|_| d.clone()),
            )
            .drag_over::<TabDrag>(move |s, _, _, _| s.border_l_2().border_color(accent))
            .on_drop(cx.listener(move |this, d: &TabDrag, _, cx| this.move_tab(d.ix, i, cx)))
            // Files dragged over a tab switch to it after a moment; dropped on it, they go
            // to its folder (TRD TAB-7).
            .drag_over::<FileDrag>(move |s, _, _, _| s.bg(accent.opacity(0.18)))
            .on_drag_move(cx.listener({
                let (title, folder) = (title.clone(), tab_folder.clone());
                move |this, ev: &DragMoveEvent<FileDrag>, w, cx| {
                    if !ev.bounds.contains(&ev.event.position) {
                        return;
                    }
                    let drag = ev.drag(cx).clone();
                    let hover = (i != this.active).then_some(HoverTarget::Tab(i));
                    this.drag_hovering(title.to_string(), folder.clone(), hover, &drag, w, cx);
                }
            }))
            .on_drop(cx.listener({
                let folder = tab_folder.clone();
                move |this, d: &FileDrag, w, cx| {
                    cx.stop_propagation();
                    if let Some(f) = &folder {
                        let paths = d.paths.borrow().clone();
                        this.drop_paths(paths, DropTarget::Folder(f.clone()), w, cx);
                    }
                }
            }))
            // From other programs (DND-7).
            .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(accent.opacity(0.18)))
            .on_drop(cx.listener({
                let folder = tab_folder.clone();
                move |this, d: &ExternalPaths, w, cx| {
                    cx.stop_propagation();
                    if let Some(f) = &folder {
                        this.drop_external(d, DropTarget::Folder(f.clone()), w, cx);
                    }
                }
            }))
            .child(icon(tab_icon, if active { p.accent } else { p.weak }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(title),
            )
            .child(
                div()
                    .id(("tab-close", i))
                    .size(px(22.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .when(!active, |d| {
                        d.invisible().group_hover(group.clone(), |s| s.visible())
                    })
                    .hover(|s| s.bg(p.selection))
                    .on_mouse_down(MouseButton::Left, |_, w, cx| {
                        w.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |this, _, w, cx| this.close_tab(i, w, cx)))
                    .child(Icon::new(IconName::X).size(px(13.))),
            );
        let this = this.clone();
        el.context_menu(move |menu, _, _| {
            menu.item(item("New tab", &this, |e, w, cx| {
                e.new_tab(None, true, w, cx)
            }))
            .item(item("Duplicate tab", &this, move |e, w, cx| {
                e.duplicate_tab(i, w, cx)
            }))
            .separator()
            .item(item("Close tab", &this, move |e, w, cx| {
                e.close_tab(i, w, cx)
            }))
            .item(item("Close other tabs", &this, move |e, w, cx| {
                e.close_other_tabs(i, w, cx)
            }))
            .item(item("Close tabs to the right", &this, move |e, w, cx| {
                e.close_tabs_right(i, w, cx)
            }))
            .separator()
            .item(item("Reopen closed tab", &this, |e, w, cx| {
                e.reopen_tab(w, cx)
            }))
        })
        .into_any_element()
    }

    // -----------------------------------------------------------------------------------
    // Back, Forward, Up, Refresh, address bar, search box
    // -----------------------------------------------------------------------------------

    pub fn render_nav_row(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = theme::palette(cx);
        let tab = self.tab();
        let this = cx.entity().downgrade();
        let can_back = tab.history.can_back() || !tab.query.is_empty();
        let can_forward = tab.history.can_forward();
        let can_up = tab.location.up().is_some();
        let back_list: Vec<String> = tab
            .history
            .back_list()
            .take(12)
            .map(|l| l.title())
            .collect();
        let fwd_list: Vec<String> = tab
            .history
            .forward_list()
            .take(12)
            .map(|l| l.title())
            .collect();
        let back = {
            let this = this.clone();
            div()
                .id("back-wrap")
                .child(
                    Button::new("back")
                        .ghost()
                        .small()
                        .icon(IconName::ArrowLeft)
                        .disabled(!can_back)
                        .tooltip("Back (Alt+Left)")
                        .on_click(cx.listener(|this, _, w, cx| this.go_back(w, cx))),
                )
                .context_menu(move |mut menu, _, _| {
                    for (n, t) in back_list.iter().enumerate() {
                        menu = menu.item(item(t, &this, move |e, w, cx| {
                            e.history_step(true, n + 1, w, cx)
                        }));
                    }
                    menu
                })
        };
        let forward = {
            let this = this.clone();
            div()
                .id("fwd-wrap")
                .child(
                    Button::new("forward")
                        .ghost()
                        .small()
                        .icon(IconName::ArrowRight)
                        .disabled(!can_forward)
                        .tooltip("Forward (Alt+Right)")
                        .on_click(cx.listener(|this, _, w, cx| this.go_forward(w, cx))),
                )
                .context_menu(move |mut menu, _, _| {
                    for (n, t) in fwd_list.iter().enumerate() {
                        menu = menu.item(item(t, &this, move |e, w, cx| {
                            e.history_step(false, n + 1, w, cx)
                        }));
                    }
                    menu
                })
        };
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .px_2()
            .py(px(5.))
            .bg(p.bg)
            .child(back)
            .child(forward)
            .child(
                Button::new("up")
                    .ghost()
                    .small()
                    .icon(IconName::ArrowUp)
                    .disabled(!can_up)
                    .tooltip("Up (Alt+Up)")
                    .on_click(cx.listener(|this, _, w, cx| this.go_up(w, cx))),
            )
            .child(
                Button::new("refresh")
                    .ghost()
                    .small()
                    .icon(IconName::RotateCw)
                    .tooltip("Refresh (F5)")
                    .on_click(cx.listener(|this, _, w, cx| this.refresh_current(true, w, cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(self.render_address(window, cx)),
            )
            .child(
                div()
                    .w(px(330.))
                    .flex_shrink_0()
                    .child(self.render_search(window, cx)),
            )
            .into_any_element()
    }

    fn render_address(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = theme::palette(cx);
        if self.address_editing {
            let completions = self.completions.clone();
            let note = self.address_note.clone();
            return div()
                .relative()
                .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, w, cx| {
                    match ev.keystroke.key.as_str() {
                        "escape" => {
                            this.end_address_edit(cx);
                            this.list_focus.focus(w, cx);
                            cx.stop_propagation();
                        }
                        // Tab takes the first completion (TRD ADR-5).
                        "tab" if !ev.keystroke.modifiers.shift => {
                            if let Some((_, path)) = this.completions.first().cloned() {
                                let mut text = path.to_string_lossy().into_owned();
                                text.push('/');
                                this.address.update(cx, |a, cx| a.set_value(text, w, cx));
                                cx.stop_propagation();
                            }
                        }
                        _ => {}
                    }
                }))
                .child(Input::new(&self.address).small())
                .when(!completions.is_empty() || note.is_some(), |d| {
                    d.child(deferred(
                        div()
                            .id("completions")
                            .absolute()
                            .top(px(30.))
                            .left_0()
                            .w_full()
                            .max_h(px(320.))
                            .overflow_y_scroll()
                            .py_1()
                            .bg(p.panel)
                            .border_1()
                            .border_color(p.line)
                            .rounded(px(6.))
                            .shadow_md()
                            .when_some(note, |d, n| {
                                d.child(div().px_3().py_1().text_color(p.error).child(n))
                            })
                            .children(completions.into_iter().enumerate().map(
                                |(i, (name, path))| {
                                    div()
                                        .id(("completion", i))
                                        .px_3()
                                        .py(px(3.))
                                        .flex()
                                        .gap_2()
                                        .items_center()
                                        .hover(|s| s.bg(p.hover))
                                        .on_mouse_down(MouseButton::Left, |_, w, _| {
                                            w.prevent_default()
                                        })
                                        .on_click(cx.listener(move |this, _, w, cx| {
                                            this.end_address_edit(cx);
                                            this.navigate(Location::Folder(path.clone()), w, cx);
                                            this.list_focus.focus(w, cx);
                                        }))
                                        .child(icon(IconName::FolderClosed, p.folder))
                                        .child(name)
                                },
                            )),
                    ))
                })
                .into_any_element();
        }
        // Breadcrumbs (TRD ADR-1): each part opens its folder; the empty space edits.
        let crumbs = crumbs(&self.tab().location);
        let budget = f32::from(window.viewport_size().width)
            - 330.
            - 160.
            - if self.session.nav_hidden {
                0.
            } else {
                self.session.nav_width
            };
        let mut widths: Vec<f32> = crumbs
            .iter()
            .map(|(l, _)| l.chars().count() as f32 * 7.2 + 30.)
            .collect();
        let mut skip = 0;
        while skip + 1 < crumbs.len() && widths.iter().sum::<f32>() > budget {
            widths.remove(0);
            skip += 1;
        }
        let everywhere = self.tab().location == Location::Everywhere;
        let mut bar = div()
            .id("crumbs")
            .h(px(30.))
            .flex()
            .flex_row()
            .items_center()
            .overflow_hidden()
            .px_1()
            .rounded(px(5.))
            .bg(p.field)
            .border_1()
            .border_color(p.line)
            .cursor_text()
            .on_click(cx.listener(|this, _, w, cx| this.begin_address_edit(w, cx)))
            .child(div().pl_1().pr_1().child(icon(
                if everywhere {
                    IconName::Search
                } else if self.in_trash() {
                    IconName::Trash
                } else {
                    IconName::FolderClosed
                },
                if everywhere { p.accent } else { p.folder },
            )));
        if skip > 0 {
            bar = bar.child(div().px_1().text_color(p.weak).child("…"));
        }
        let count = crumbs.len();
        let show_hidden = self.session.show_hidden;
        let this = cx.entity().downgrade();
        for (k, (label, path)) in crumbs.into_iter().enumerate().skip(skip) {
            if k == skip && skip > 0 {
                bar = bar.child(
                    Icon::new(IconName::ChevronRight)
                        .size(px(12.))
                        .text_color(p.weak),
                );
            }
            // The separator after a folder lists its subfolders (ADR-8).
            let sep = match path.clone() {
                Some(dir) => {
                    let this = this.clone();
                    div()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            Button::new(("crumb-sep", k))
                                .ghost()
                                .xsmall()
                                .icon(IconName::ChevronRight)
                                .dropdown_menu(move |menu, _, _| {
                                    subfolder_menu(menu, &dir, show_hidden, &this)
                                }),
                        )
                        .into_any_element()
                }
                None if k + 1 < count => Icon::new(IconName::ChevronRight)
                    .size(px(12.))
                    .text_color(p.weak)
                    .into_any_element(),
                None => div().into_any_element(),
            };
            let target = path.clone();
            let target_mid = path.clone();
            let drop_to = path.clone();
            let accent = p.accent;
            let crumb_label = label.clone();
            bar = bar.child(
                div()
                    .id(("crumb", k))
                    .when_some(drop_to, |d, dir| {
                        let (dir2, dir3) = (dir.clone(), dir.clone());
                        d.drag_over::<FileDrag>(move |s, _, _, _| s.bg(accent.opacity(0.18)))
                            .on_drag_move(cx.listener(
                                move |this, ev: &DragMoveEvent<FileDrag>, w, cx| {
                                    if ev.bounds.contains(&ev.event.position) {
                                        let drag = ev.drag(cx).clone();
                                        this.drag_hovering(
                                            crumb_label.clone(),
                                            Some(dir.clone()),
                                            None,
                                            &drag,
                                            w,
                                            cx,
                                        );
                                    }
                                },
                            ))
                            .on_drop(cx.listener(move |this, d: &FileDrag, w, cx| {
                                cx.stop_propagation();
                                let paths = d.paths.borrow().clone();
                                this.drop_paths(paths, DropTarget::Folder(dir2.clone()), w, cx);
                            }))
                            .drag_over::<ExternalPaths>(move |s, _, _, _| {
                                s.bg(accent.opacity(0.18))
                            })
                            .on_drop(cx.listener(move |this, d: &ExternalPaths, w, cx| {
                                cx.stop_propagation();
                                this.drop_external(d, DropTarget::Folder(dir3.clone()), w, cx);
                            }))
                    })
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .whitespace_nowrap()
                    .hover(|s| s.bg(p.hover))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _, w, cx| {
                            if let Some(t) = &target_mid {
                                this.new_tab(Some(Location::Folder(t.clone())), false, w, cx);
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .on_click(cx.listener(move |this, _, w, cx| {
                        cx.stop_propagation();
                        match &target {
                            Some(t) => this.navigate(Location::Folder(t.clone()), w, cx),
                            None => {
                                let to = match this.tab().location {
                                    Location::Trash => Location::Trash,
                                    _ => Location::Everywhere,
                                };
                                this.navigate(to, w, cx)
                            }
                        }
                    }))
                    .child(label),
            );
            bar = bar.child(sep);
        }
        bar.child(div().flex_1().h_full()).into_any_element()
    }

    fn render_search(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = theme::palette(cx);
        let tab = self.tab();
        let in_folder = matches!(tab.location, Location::Folder(_));
        let scope_label = if !in_folder || tab.scope_everywhere {
            "Everywhere"
        } else {
            "This folder"
        };
        let toggle =
            |id: &'static str, label: &'static str, tip: &'static str, on: bool, which: u8| {
                Button::new(id)
                    .ghost()
                    .xsmall()
                    .label(label)
                    .selected(on)
                    .tooltip(tip)
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.toggle_search_option(which, cx)),
                    )
            };
        let suffix = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(1.))
            .child(toggle(
                "case",
                "Aa",
                "Match case",
                self.session.match_case,
                0,
            ))
            .child(toggle(
                "path",
                "/",
                "Match the full path",
                self.session.match_path,
                1,
            ))
            .child(toggle(
                "regex",
                ".*",
                "Regular expression",
                self.session.regex,
                2,
            ))
            .when(in_folder, |d| {
                d.child(
                    Button::new("scope")
                        .ghost()
                        .xsmall()
                        .label(scope_label)
                        .tooltip("Search this folder and below, or the whole index (TRD SRC-8)")
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_scope(cx))),
                )
            });
        div()
            .rounded(px(5.))
            .bg(p.field)
            .child(
                Input::new(&self.search)
                    .small()
                    .cleanable(true)
                    .prefix(Icon::new(IconName::Search).size(px(14.)).text_color(p.weak))
                    .suffix(suffix),
            )
            .into_any_element()
    }

    // -----------------------------------------------------------------------------------
    // Command bar (TRD WIN-4, CTX-9).
    // -----------------------------------------------------------------------------------

    pub fn render_command_bar(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = theme::palette(cx);
        let this = cx.entity().downgrade();
        let has_sel = !self.selected_paths().is_empty();
        let folder = self.tab().location.folder().map(Path::to_path_buf);
        let sort = self.tab().sort;
        let density = self.settings.density;
        let show_hidden = self.session.show_hidden;
        let nav_hidden = self.session.nav_hidden;
        let flat = self.tab().flat;
        let kind = self.tab().list_kind();
        let group_by = self.session.group_by;
        let sort_menu = {
            let this = this.clone();
            move |menu: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>| {
                let this2 = this.clone();
                sort_items(menu, &this, sort, kind).separator().submenu(
                    "Group by",
                    window,
                    cx,
                    move |m, _, _| group_items(m, &this2, group_by),
                )
            }
        };
        let view_menu = {
            let this = this.clone();
            move |menu: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
                menu.item(
                    item("Compact", &this, |e, w, cx| {
                        let mut s = e.settings.clone();
                        s.density = Density::Compact;
                        e.apply_settings(s, w, cx);
                    })
                    .checked(density == Density::Compact),
                )
                .item(
                    item("Comfortable", &this, |e, w, cx| {
                        let mut s = e.settings.clone();
                        s.density = Density::Comfortable;
                        e.apply_settings(s, w, cx);
                    })
                    .checked(density == Density::Comfortable),
                )
                .separator()
                .item(
                    item("Hidden items", &this, |e, _, cx| e.toggle_hidden(cx))
                        .checked(show_hidden),
                )
                .item(
                    item("Navigation pane", &this, |e, w, cx| {
                        e.toggle_nav_pane(w, cx)
                    })
                    .checked(!nav_hidden),
                )
                .item(
                    item("All files below (flat view)", &this, |e, w, cx| {
                        e.toggle_flat(w, cx)
                    })
                    .checked(flat),
                )
            }
        };
        let in_trash = self.in_trash();
        let can_paste = folder.is_some()
            && (self.jobs.read(cx).clip.is_some() || self.jobs.read(cx).system_files);
        let single = self.selected_paths().len() == 1;
        let (undo, redo) = {
            let h = &self.jobs.read(cx).history;
            (
                h.peek_undo().map(|r| r.label.clone()),
                h.peek_redo().map(|r| r.label.clone()),
            )
        };
        let focus = self.list_focus.clone();
        let more_menu = {
            let this = this.clone();
            let focus = focus.clone();
            move |menu: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
                use crate::view_list::act;
                menu.action_context(focus.clone())
                    .item(act(
                        match &undo {
                            Some(l) => format!("Undo {l}"),
                            None => "Undo".into(),
                        },
                        crate::actions::Undo,
                        undo.is_some(),
                    ))
                    .item(act(
                        match &redo {
                            Some(l) => format!("Redo {l}"),
                            None => "Redo".into(),
                        },
                        crate::actions::Redo,
                        redo.is_some(),
                    ))
                    .separator()
                    .item(act("Select all", crate::actions::SelectAll, true))
                    .item(act("Copy path", crate::actions::CopyPath, has_sel))
                    .item(item("Open in terminal", &this, |e, w, cx| {
                        if let Some(f) = e.target_dir() {
                            e.open_in_terminal(f, w, cx)
                        }
                    }))
                    .item(act("Properties", crate::actions::Properties, true))
                    .item(act("New window", crate::actions::NewWindow, true))
                    .separator()
                    .item(item("Rescan the index", &this, |e, _, cx| {
                        e.hub.update(cx, |h, cx| h.rescan(cx))
                    }))
                    .separator()
                    .item(item("Search syntax", &this, |_, w, cx| {
                        crate::dialogs::syntax(w, cx)
                    }))
                    .item(item("Keyboard shortcuts", &this, |_, w, cx| {
                        crate::dialogs::shortcuts(w, cx)
                    }))
                    .item(item("Settings", &this, |e, w, cx| {
                        crate::dialogs::settings(e, w, cx)
                    }))
                    .item(item("About Everyfile", &this, |e, w, cx| {
                        crate::dialogs::about(e, w, cx)
                    }))
            }
        };
        let new_menu = {
            let this = this.clone();
            let templates = self.templates.clone();
            let focus = focus.clone();
            move |menu: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
                crate::view_list::new_submenu(menu.action_context(focus.clone()), &templates, &this)
            }
        };
        let sep = || div().w(px(1.)).h(px(20.)).mx_1().bg(p.line);
        let tool = |id: &'static str, icon: IconName, tip: &'static str, enabled: bool| {
            Button::new(id)
                .ghost()
                .small()
                .icon(icon)
                .tooltip(tip)
                .disabled(!enabled)
        };
        let bar = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .px_2()
            .pb(px(5.))
            .bg(p.bg)
            .border_b_1()
            .border_color(p.line);
        let bar = if in_trash {
            // The Trash view's commands (TRD TRS-2).
            bar.child(
                Button::new("cmd-restore")
                    .ghost()
                    .small()
                    .icon(IconName::ArchiveRestore)
                    .label("Restore")
                    .disabled(!has_sel)
                    .on_click(cx.listener(|this, _, w, cx| this.restore_selected(w, cx))),
            )
            .child(
                Button::new("cmd-erase")
                    .ghost()
                    .small()
                    .icon(IconName::Trash)
                    .label("Delete permanently")
                    .disabled(!has_sel)
                    .on_click(cx.listener(|this, _, w, cx| this.erase_selected(w, cx))),
            )
            .child(sep())
            .child(
                Button::new("cmd-empty-trash")
                    .ghost()
                    .small()
                    .label("Empty trash")
                    .on_click(cx.listener(|this, _, w, cx| this.empty_trash(w, cx))),
            )
        } else {
            bar.child(
                Button::new("cmd-new")
                    .ghost()
                    .small()
                    .icon(IconName::Plus)
                    .label("New")
                    .disabled(folder.is_none())
                    .dropdown_menu(new_menu),
            )
            .child(sep())
            .child(
                tool("cmd-cut", IconName::Scissors, "Cut (Ctrl+X)", has_sel)
                    .on_click(cx.listener(|this, _, _, cx| this.cut_copy(true, cx))),
            )
            .child(
                tool("cmd-copy", IconName::Copy, "Copy (Ctrl+C)", has_sel)
                    .on_click(cx.listener(|this, _, _, cx| this.cut_copy(false, cx))),
            )
            .child(
                tool(
                    "cmd-paste",
                    IconName::ClipboardPaste,
                    "Paste (Ctrl+V)",
                    can_paste,
                )
                .on_click(cx.listener(|this, _, w, cx| this.paste(None, w, cx))),
            )
            .child(
                tool("cmd-rename", IconName::Pencil, "Rename (F2)", single)
                    .on_click(cx.listener(|this, _, w, cx| this.rename_selected(w, cx))),
            )
            .child(
                tool("cmd-delete", IconName::Trash, "Delete (Del)", has_sel)
                    .on_click(cx.listener(|this, _, w, cx| this.delete_selected(false, w, cx))),
            )
        };
        bar.child(sep())
            .child(
                Button::new("cmd-sort")
                    .ghost()
                    .small()
                    .icon(IconName::ArrowUpDown)
                    .label("Sort")
                    .dropdown_menu(sort_menu),
            )
            .child(
                Button::new("cmd-view")
                    .ghost()
                    .small()
                    .icon(IconName::Rows3)
                    .label("View")
                    .dropdown_menu(view_menu),
            )
            .child(sep())
            // Directly after View, where Windows 11 has "See more" (WIN-4). At the far edge
            // of the window, away from every other command, the three dots were overlooked.
            .child(
                Button::new("cmd-more")
                    .ghost()
                    .small()
                    .icon(IconName::Ellipsis)
                    .tooltip("More: undo, shortcuts, settings")
                    .dropdown_menu(more_menu),
            )
            .into_any_element()
    }

    pub fn toggle_nav_pane(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.session.nav_hidden = !self.session.nav_hidden;
        self.save_session_soon(cx);
        cx.notify();
    }

    // -----------------------------------------------------------------------------------
    // Status bar (TRD WIN-5)
    // -----------------------------------------------------------------------------------

    pub fn render_status_bar(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = theme::palette(cx);
        let tab = self.tab();
        let n = tab.rows.len();
        let mut left: Vec<String> = Vec::new();
        match &tab.status {
            Status::Loading => left.push("Loading…".into()),
            Status::Failed(_) => {}
            Status::Searching if tab.rows.is_empty() => left.push("Searching…".into()),
            _ => {
                if tab.is_search() {
                    let mut s = format!("{} results", format::count(n));
                    if let Some(t) = tab.search_elapsed {
                        s.push_str(&format!(" in {}", format::millis(t)));
                    }
                    left.push(s);
                } else {
                    left.push(format::items(n));
                }
            }
        }
        let selected: Vec<usize> = tab.sel.rows().collect();
        if !selected.is_empty() {
            let bytes: u64 = selected
                .iter()
                .filter(|&&r| !tab.rows.is_dir(r))
                .filter_map(|&r| tab.rows.view(r).size)
                .sum();
            let mut s = format!("{} selected", format::items(selected.len()));
            if bytes > 0 {
                s.push_str(&format!(", {}", format::size(bytes)));
            }
            left.push(s);
        }
        let mut right: Vec<(String, Option<Hsla>)> = Vec::new();
        if let Some(w) = &self.settings_warning {
            right.push((w.clone(), Some(p.warn)));
        }
        if let Some(w) = self.hub.read(cx).config_warning.clone() {
            right.push((format!("config.toml: {w}"), Some(p.warn)));
        }
        if self.watch_limited(cx) {
            right.push((
                "Watch limit reached; folders refresh on focus".into(),
                Some(p.warn),
            ));
        }
        right.push((self.index_status(cx), None));
        if let Some((dir, free, total)) = &self.free_space
            && Some(dir.as_path()) == tab.location.folder()
        {
            right.push((
                format!("{} free of {}", format::size(*free), format::size(*total)),
                None,
            ));
        }
        let cell = |(t, c): (String, Option<Hsla>)| {
            div()
                .px_2()
                .whitespace_nowrap()
                .text_color(c.unwrap_or(p.weak))
                .child(t)
        };
        div()
            .h(px(26.))
            .flex_shrink_0()
            .flex()
            .flex_row()
            .items_center()
            .px_2()
            .bg(p.panel)
            .border_t_1()
            .border_color(p.line)
            .text_size(px(12.))
            .children(left.into_iter().map(|t| cell((t, Some(p.text)))))
            .child(div().flex_1())
            .children(right.into_iter().map(cell))
            .into_any_element()
    }
}

/// The breadcrumb parts of a location: label and folder (None means Everywhere).
pub fn crumbs(loc: &Location) -> Vec<(String, Option<PathBuf>)> {
    let Location::Folder(path) = loc else {
        return vec![(loc.title(), None)];
    };
    let home = everyfile_fs::places::home();
    let mut out = Vec::new();
    let rest = if let Ok(rest) = path.strip_prefix(&home) {
        out.push(("Home".to_string(), Some(home.clone())));
        (home.clone(), rest.to_path_buf())
    } else {
        out.push(("/".to_string(), Some(PathBuf::from("/"))));
        (
            PathBuf::from("/"),
            path.strip_prefix("/").unwrap_or(path).to_path_buf(),
        )
    };
    let (mut acc, rest) = rest;
    for comp in rest.components() {
        acc.push(comp);
        out.push((
            comp.as_os_str().to_string_lossy().into_owned(),
            Some(acc.clone()),
        ));
    }
    out
}

/// Sort by: the columns this list can sort by, then the direction (TRD LST-3, CTX-3).
pub fn sort_items(
    mut menu: PopupMenu,
    this: &WeakEntity<Explorer>,
    sort: SortSpec,
    kind: ListKind,
) -> PopupMenu {
    let cols: &[Col] = match kind {
        ListKind::Folder => &[Col::Name, Col::Modified, Col::Type, Col::Size, Col::Created],
        ListKind::Results => &[Col::Name, Col::Modified, Col::Size, Col::Folder],
        ListKind::Trash => &[Col::Name, Col::Deleted, Col::Folder, Col::Type, Col::Size],
    };
    for &col in cols {
        menu = menu.item(
            item(col.title_in(kind), this, move |e, _, cx| {
                let s = e.tab().sort;
                let next = if s.col == col { s } else { s.clicked(col) };
                e.set_sort(next, cx);
            })
            .checked(sort.col == col),
        );
    }
    let dir = |descending: bool| {
        item(
            if descending {
                "Descending"
            } else {
                "Ascending"
            },
            this,
            move |e, _, cx| {
                let s = e.tab().sort;
                e.set_sort(SortSpec { descending, ..s }, cx);
            },
        )
        .checked(sort.descending == descending)
    };
    menu.separator().item(dir(false)).item(dir(true))
}

/// Group by ▸ (TRD LST-4, CTX-3).
pub fn group_items(
    mut menu: PopupMenu,
    this: &WeakEntity<Explorer>,
    current: GroupBy,
) -> PopupMenu {
    for by in GroupBy::ALL {
        menu = menu.item(
            item(by.title(), this, move |e, _, cx| e.set_group_by(by, cx)).checked(current == by),
        );
    }
    menu
}

/// Subfolders shown in a crumb separator's menu at most.
const SUBFOLDER_MENU_LIMIT: usize = 500;

/// A folder's subfolders, in natural order, as a menu that opens them (ADR-8). Read when
/// the menu opens; names only, so it stays quick.
fn subfolder_menu(
    mut menu: PopupMenu,
    dir: &Path,
    show_hidden: bool,
    this: &WeakEntity<Explorer>,
) -> PopupMenu {
    use std::os::unix::ffi::OsStrExt as _;
    let mut subs: Vec<std::ffi::OsString> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter(|e| show_hidden || e.file_name().as_bytes().first() != Some(&b'.'))
                .filter(|e| {
                    e.file_type()
                        .is_ok_and(|t| t.is_dir() || (t.is_symlink() && e.path().is_dir()))
                })
                .take(SUBFOLDER_MENU_LIMIT)
                .map(|e| e.file_name())
                .collect()
        })
        .unwrap_or_default();
    subs.sort_by(|a, b| everyfile_fs::natural::compare(a.as_bytes(), b.as_bytes()));
    if subs.is_empty() {
        return menu.label("No folders");
    }
    for name in subs {
        let target = dir.join(&name);
        menu = menu.item(
            item(&name.to_string_lossy(), this, move |e, w, cx| {
                e.navigate(Location::Folder(target.clone()), w, cx)
            })
            .icon(IconName::FolderClosed),
        );
    }
    menu.max_h(px(420.)).scrollable(true)
}
