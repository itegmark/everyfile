//! The navigation pane (TRD 5.2): pinned folders, Everywhere, devices, each a tree of
//! folders that expands on demand.

use everyfile_fs::devices::VolumeKind;
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::explorer::Explorer;
use crate::model::history::Location;
use crate::model::nav::{NavRow, RootKind, RowKind};
use crate::ops_ui::{DropTarget, FileDrag, HoverTarget};
use crate::theme::{self, Palette};
use crate::view_chrome::menu_item;

fn root_icon(kind: &RootKind, label: &str) -> IconName {
    match kind {
        RootKind::Everywhere => IconName::Search,
        RootKind::Trash => IconName::Trash,
        RootKind::Device(VolumeKind::Root) => IconName::HardDrive,
        RootKind::Device(VolumeKind::Home) => IconName::House,
        RootKind::Device(VolumeKind::Removable) => IconName::Usb,
        RootKind::Device(VolumeKind::Network) => IconName::Network,
        RootKind::Device(VolumeKind::Other) => IconName::HardDrive,
        RootKind::Unmounted(_) => IconName::Usb,
        RootKind::Pin => match label {
            "Home" => IconName::House,
            "Desktop" => IconName::Monitor,
            "Downloads" => IconName::Download,
            "Documents" => IconName::FileText,
            "Pictures" => IconName::Image,
            "Music" => IconName::Music,
            "Videos" => IconName::Video,
            _ => IconName::FolderClosed,
        },
    }
}

impl Explorer {
    pub fn render_nav_pane(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = theme::palette(cx);
        let rows = self.nav.rows();
        let n = rows.len();
        div()
            .id("nav-pane")
            .key_context("NavPane")
            .track_focus(&self.nav_focus)
            .w(px(self.session.nav_width))
            .flex_shrink_0()
            .h_full()
            .relative()
            .bg(p.panel)
            .on_key_down(cx.listener(Self::nav_key_down))
            .child(
                uniform_list(
                    "nav-rows",
                    n,
                    cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                        let rows = this.nav.rows();
                        let p = theme::palette(cx);
                        let focused = this.nav_focus.is_focused(window);
                        range
                            .filter_map(|i| rows.get(i).cloned().map(|r| (i, r)))
                            .map(|(i, r)| {
                                this.render_nav_row_item(i, r, &p, focused, cx)
                                    .into_any_element()
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.nav_scroll)
                .size_full()
                .py_1(),
            )
            .vertical_scrollbar(&self.nav_scroll)
            .into_any_element()
    }

    fn render_nav_row_item(
        &self,
        i: usize,
        row: NavRow,
        p: &Palette,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let h = px(self.settings.density.row_height() + 2.);
        if let RowKind::Section(name) = &row.kind {
            let accent = p.accent;
            let pins = *name == "Pinned";
            return div()
                .id(("nav", i))
                .when(pins, |d| {
                    d.drag_over::<FileDrag>(move |s, _, _, _| s.bg(accent.opacity(0.18)))
                        .on_drag_move(cx.listener(|this, ev: &DragMoveEvent<FileDrag>, w, _| {
                            if ev.bounds.contains(&ev.event.position) {
                                this.drag_over_pins(w);
                            }
                        }))
                        .on_drop(cx.listener(|this, d: &FileDrag, w, cx| {
                            cx.stop_propagation();
                            let paths = d.paths.borrow().clone();
                            this.drop_pins(paths, w, cx);
                        }))
                        .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(accent.opacity(0.18)))
                        .on_drop(cx.listener(|this, d: &ExternalPaths, w, cx| {
                            cx.stop_propagation();
                            this.drop_pins(d.paths().to_vec(), w, cx);
                        }))
                })
                .h(h)
                .pl_3()
                .pt_2()
                .flex()
                .items_center()
                .text_size(px(11.))
                .text_color(p.weak)
                .child(name.to_uppercase())
                .into_any_element();
        }
        if let RowKind::Note(text) = &row.kind {
            return div()
                .id(("nav", i))
                .h(h)
                .pl(px(14. + 16. * row.depth as f32 + 18.))
                .flex()
                .items_center()
                .text_color(p.weak)
                .text_size(px(12.))
                .child(*text)
                .into_any_element();
        }
        let selected = self
            .nav_selected
            .as_ref()
            .is_some_and(|(r, path)| *r == row.root && row.path.as_ref() == Some(path))
            || (row.kind == RowKind::Root(RootKind::Everywhere)
                && self.tab().location == Location::Everywhere)
            || (row.kind == RowKind::Root(RootKind::Trash)
                && self.tab().location == Location::Trash);
        let (icon_name, icon_color) = match &row.kind {
            RowKind::Root(kind) => (
                root_icon(kind, &row.label),
                if *kind == RootKind::Everywhere {
                    p.accent
                } else {
                    p.text
                },
            ),
            _ => (
                if row.expanded {
                    IconName::FolderOpen
                } else {
                    IconName::FolderClosed
                },
                p.folder,
            ),
        };
        let key = row.path.clone().map(|path| (row.root, path));
        let toggle_key = key.clone();
        let path = row.path.clone();
        let mid_path = row.path.clone();
        let is_everywhere = row.kind == RowKind::Root(RootKind::Everywhere);
        let is_trash = row.kind == RowKind::Root(RootKind::Trash);
        let unmounted = match &row.kind {
            RowKind::Root(RootKind::Unmounted(b)) => Some(b.clone()),
            _ => None,
        };
        let unmounted_menu = unmounted.clone();
        let chevron = div()
            .id(("nav-chev", i))
            .size(px(16.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(3.))
            .when(row.expandable, |d| {
                d.hover(|s| s.bg(p.selection))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if let Some(k) = &toggle_key {
                            this.toggle_tree(k.clone(), cx);
                        }
                    }))
                    .child(
                        Icon::new(if row.expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(px(12.))
                        .text_color(p.weak),
                    )
            });
        let el = div()
            .id(("nav", i))
            .h(h)
            .mx_1()
            .pl(px(4. + 16. * row.depth as f32))
            .pr_2()
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .rounded(px(5.))
            .when(selected, |d| {
                d.bg(if focused {
                    p.selection
                } else {
                    p.selection_dim
                })
                .text_color(p.strong)
            })
            .when(!selected, |d| d.hover(|s| s.bg(p.hover)))
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _, w, cx| {
                    if let Some(pth) = &mid_path {
                        this.new_tab(Some(Location::Folder(pth.clone())), false, w, cx);
                    }
                }),
            )
            .on_click(cx.listener(move |this, ev: &ClickEvent, w, cx| {
                if ev.modifiers().control {
                    if let Some(pth) = &path {
                        this.new_tab(Some(Location::Folder(pth.clone())), false, w, cx);
                    }
                    return;
                }
                match &path {
                    Some(pth) => this.navigate(Location::Folder(pth.clone()), w, cx),
                    None if is_everywhere => this.navigate(Location::Everywhere, w, cx),
                    None if is_trash => this.navigate(Location::Trash, w, cx),
                    None => {
                        if let Some(block) = &unmounted {
                            this.mount_and_open(block.clone(), w, cx);
                        }
                    }
                }
            }))
            .child(chevron)
            .child(Icon::new(icon_name).size(px(15.)).text_color(icon_color))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .pl_1()
                    .child(row.label.clone()),
            );
        // A drop target (TRD DND-4): folders take the items, Trash trashes them; hovering
        // a collapsed folder expands it (DND-6).
        let drop_target = if is_trash {
            Some(DropTarget::Trash)
        } else {
            row.path.clone().map(DropTarget::Folder)
        };
        let hover = key
            .clone()
            .filter(|_| row.expandable && !row.expanded)
            .map(HoverTarget::Node);
        let label = row.label.clone();
        let drop_bg = p.accent.opacity(0.18);
        let el = el.when_some(drop_target, |el, target| {
            let (t2, t3) = (target.clone(), target.clone());
            el.drag_over::<FileDrag>(move |s, _, _, _| s.bg(drop_bg))
                .on_drag_move(
                    cx.listener(move |this, ev: &DragMoveEvent<FileDrag>, w, cx| {
                        if !ev.bounds.contains(&ev.event.position) {
                            return;
                        }
                        let drag = ev.drag(cx).clone();
                        let dest = match &target {
                            DropTarget::Folder(p) => Some(p.clone()),
                            DropTarget::Trash => None,
                        };
                        this.drag_hovering(label.to_string(), dest, hover.clone(), &drag, w, cx);
                    }),
                )
                .on_drop(cx.listener(move |this, d: &FileDrag, w, cx| {
                    cx.stop_propagation();
                    let paths = d.paths.borrow().clone();
                    this.drop_paths(paths, t2.clone(), w, cx);
                }))
                .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_bg))
                .on_drop(cx.listener(move |this, d: &ExternalPaths, w, cx| {
                    cx.stop_propagation();
                    this.drop_external(d, t3.clone(), w, cx);
                }))
        });
        let this = cx.entity().downgrade();
        let pin_index = match row.kind {
            RowKind::Root(RootKind::Pin) => Some(row.root),
            _ => None,
        };
        let path = row.path.clone();
        let is_device = matches!(row.kind, RowKind::Root(RootKind::Device(_)));
        el.context_menu(move |menu, _, cx| {
            if let Some(block) = unmounted_menu.clone() {
                return menu
                    .item(menu_item("Open", &this, move |e, w, cx| {
                        e.mount_and_open(block.clone(), w, cx)
                    }))
                    .item(menu_item("Devices…", &this, |e, w, cx| {
                        crate::dialogs::devices(e, w, cx)
                    }));
            }
            let ejectable = is_device
                && path
                    .as_ref()
                    .is_some_and(|p| crate::devices::DeviceHub::global(cx).read(cx).can_eject(p));
            if is_trash {
                return menu
                    .item(menu_item("Open in new tab", &this, |e, w, cx| {
                        e.new_tab(Some(Location::Trash), true, w, cx)
                    }))
                    .item(menu_item("Empty trash", &this, |e, w, cx| {
                        e.empty_trash(w, cx)
                    }));
            }
            let Some(path) = path.clone() else {
                return menu.item(menu_item("Open in new tab", &this, |e, w, cx| {
                    e.new_tab(Some(Location::Everywhere), true, w, cx)
                }));
            };
            let p1 = path.clone();
            let p2 = path.clone();
            let p3 = path.clone();
            let p4 = path.clone();
            let mut menu = menu
                .item(menu_item("Open in new tab", &this, move |e, w, cx| {
                    e.new_tab(Some(Location::Folder(p1.clone())), true, w, cx)
                }))
                .item(menu_item("Copy path", &this, move |e, _, cx| {
                    e.copy_text(p2.to_string_lossy().into_owned(), cx)
                }))
                .item(menu_item("Open in terminal", &this, move |e, w, cx| {
                    e.open_in_terminal(p3.clone(), w, cx)
                }))
                .separator();
            menu = match pin_index {
                Some(ix) => menu
                    .item(menu_item("Unpin", &this, move |e, _, cx| e.unpin(ix, cx)))
                    .item(menu_item("Move up", &this, move |e, _, cx| {
                        e.move_pin(ix, true, cx)
                    }))
                    .item(menu_item("Move down", &this, move |e, _, cx| {
                        e.move_pin(ix, false, cx)
                    }))
                    .item(menu_item("Rename pin…", &this, move |e, w, cx| {
                        crate::dialogs::rename_pin(e, ix, w, cx)
                    })),
                None => menu.item(menu_item(
                    "Pin to navigation pane",
                    &this,
                    move |e, _, cx| e.pin(p4.clone(), cx),
                )),
            };
            if is_device {
                let p5 = path.clone();
                menu = menu.separator();
                if ejectable {
                    menu = menu.item(menu_item("Eject", &this, move |e, w, cx| {
                        e.eject(p5.clone(), w, cx)
                    }));
                }
                menu = menu.item(menu_item("Devices…", &this, |e, w, cx| {
                    crate::dialogs::devices(e, w, cx)
                }));
            }
            menu
        })
        .into_any_element()
    }

    /// Up, Down, Left, Right and Enter in the tree (TRD KEY-10).
    fn nav_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.nav.rows();
        let selectable = |r: &NavRow| matches!(r.kind, RowKind::Root(_) | RowKind::Folder);
        let cur = self
            .nav_selected
            .as_ref()
            .and_then(|(root, path)| {
                rows.iter()
                    .position(|r| r.root == *root && r.path.as_ref() == Some(path))
            })
            .or_else(|| {
                (self.tab().location == Location::Everywhere)
                    .then(|| {
                        rows.iter()
                            .position(|r| r.kind == RowKind::Root(RootKind::Everywhere))
                    })
                    .flatten()
            });
        let pick = |from: Option<usize>, down: bool| -> Option<usize> {
            let n = rows.len();
            let mut i = from
                .map(|f| f as isize)
                .unwrap_or(if down { -1 } else { n as isize });
            loop {
                i += if down { 1 } else { -1 };
                if i < 0 || i >= n as isize {
                    return None;
                }
                if selectable(&rows[i as usize]) {
                    return Some(i as usize);
                }
            }
        };
        let target = match ev.keystroke.key.as_str() {
            "down" => pick(cur, true),
            "up" => pick(cur, false),
            "right" | "left" => {
                if let Some(c) = cur {
                    let r = &rows[c];
                    let want_open = ev.keystroke.key == "right";
                    if r.expandable
                        && r.expanded != want_open
                        && let Some(path) = r.path.clone()
                    {
                        self.toggle_tree((r.root, path), cx);
                    } else if want_open && r.expanded {
                        if let Some(n) = pick(Some(c), true) {
                            self.select_nav_row(&rows[n], window, cx);
                        }
                    } else if !want_open && r.depth > 0 {
                        // To the parent row.
                        if let Some(pi) = (0..c)
                            .rev()
                            .find(|&k| rows[k].depth + 1 == r.depth && selectable(&rows[k]))
                        {
                            self.select_nav_row(&rows[pi], window, cx);
                        }
                    }
                }
                cx.stop_propagation();
                return;
            }
            "enter" => {
                self.list_focus.focus(window, cx);
                cx.stop_propagation();
                return;
            }
            _ => return,
        };
        if let Some(t) = target {
            self.select_nav_row(&rows[t], window, cx);
            self.nav_scroll.scroll_to_item(t, ScrollStrategy::Nearest);
        }
        cx.stop_propagation();
    }

    /// Selecting a tree row opens it, as in Windows.
    fn select_nav_row(&mut self, row: &NavRow, window: &mut Window, cx: &mut Context<Self>) {
        let focus_back = self.nav_focus.is_focused(window);
        match (&row.path, &row.kind) {
            (Some(p), _) => {
                self.navigate(Location::Folder(p.clone()), window, cx);
                self.nav_selected = Some((row.root, p.clone()));
            }
            (None, RowKind::Root(RootKind::Everywhere)) => {
                self.navigate(Location::Everywhere, window, cx)
            }
            (None, RowKind::Root(RootKind::Trash)) => self.navigate(Location::Trash, window, cx),
            _ => {}
        }
        if focus_back {
            self.nav_focus.focus(window, cx);
        }
        cx.notify();
    }
}
