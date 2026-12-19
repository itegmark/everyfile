//! The file list: details view with sortable, resizable columns, multi-selection, rubber
//! band and context menu (TRD 5.4, 5.6, 5.7). Folders and search results share it.

use std::ops::Range;
use std::path::PathBuf;

use everyfile_core::Highlight;
use everyfile_fs::mime::Category;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::actions::*;
use crate::explorer::{Explorer, Status};
use crate::format;
use crate::model::groups::Line;
use crate::model::history::Location;
use crate::model::rows::{Col, ListKind, RowView};
use crate::ops_ui::{DropTarget, FileDrag, HoverTarget};
use crate::theme::{self, Palette};
use crate::view_chrome::menu_item;

/// A column edge being dragged (TRD LST-2).
#[derive(Clone)]
pub struct ColResize(pub Col);

impl Render for ColResize {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

pub fn file_icon(v: &RowView, p: &Palette) -> (IconName, Hsla) {
    if v.is_dir {
        return (IconName::FolderClosed, p.folder);
    }
    if v.is_link && v.broken_link {
        return (IconName::FileSymlink, p.error);
    }
    match v.category {
        Category::Folder => (IconName::FolderClosed, p.folder),
        Category::Image => (IconName::FileImage, p.weak),
        Category::Video => (IconName::FileVideoCamera, p.weak),
        Category::Audio => (IconName::FileMusic, p.weak),
        Category::Archive => (IconName::FileArchive, p.weak),
        Category::Code => (IconName::FileCode, p.weak),
        Category::Spreadsheet => (IconName::FileSpreadsheet, p.weak),
        Category::Executable => (IconName::Terminal, p.weak),
        Category::Text | Category::Document | Category::Other => (IconName::FileText, p.weak),
    }
}

/// Byte ranges of `raw` to mark for the search's highlights. Case-insensitive needles are
/// found in the folded name, which has the same byte offsets (everyfile-core `fold`).
pub fn marks(raw: &str, highlights: &[Highlight]) -> Vec<Range<usize>> {
    if highlights.is_empty() {
        return Vec::new();
    }
    let folded = everyfile_core::fold::fold(raw.as_bytes());
    let mut out: Vec<Range<usize>> = Vec::new();
    for h in highlights {
        if h.needle.is_empty() {
            continue;
        }
        let hay: &[u8] = if h.match_case {
            raw.as_bytes()
        } else {
            &folded
        };
        let mut from = 0;
        while let Some(at) = find(&hay[from..], &h.needle) {
            let a = from + at;
            let b = a + h.needle.len();
            if raw.is_char_boundary(a) && raw.is_char_boundary(b) {
                out.push(a..b);
            }
            from = b;
        }
    }
    out.sort_by_key(|r| r.start);
    // Merge overlaps so the styled runs never cross.
    let mut merged: Vec<Range<usize>> = Vec::new();
    for r in out {
        match merged.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => merged.push(r),
        }
    }
    merged
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

impl Explorer {
    pub fn render_list(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = theme::palette(cx);
        let tab = self.tab();
        let results = tab.is_search();
        let kind = tab.list_kind();
        let cols = self.session.columns.visible(kind);
        let widths: Vec<f32> = cols
            .iter()
            .map(|c| self.session.columns.width(*c))
            .collect();
        let total: f32 = widths.iter().sum::<f32>() + 24.;
        let n = tab.rows.len();
        let mut banner: Option<(String, Hsla)> = None;
        if let Some(r) = &self.renaming {
            if let Some(pr) = &r.problem {
                banner = Some((pr.clone(), p.error));
            } else if let Some(nt) = &r.note {
                banner = Some((nt.clone(), p.warn));
            }
        }
        if banner.is_some() {
        } else if let Some(e) = &tab.search_error {
            banner = Some((e.clone(), p.error));
        } else if let Some(nt) = &tab.search_note {
            banner = Some((nt.clone(), p.warn));
        }
        let failed = match &tab.status {
            Status::Failed(e) => Some(e.clone()),
            _ => None,
        };
        let empty_text = match (&tab.status, results) {
            (Status::Ready, false) if n == 0 && kind == ListKind::Trash => {
                Some(if tab.query.is_empty() {
                    "The trash is empty."
                } else {
                    "No items match your search."
                })
            }
            (Status::Ready, false) if n == 0 => Some("This folder is empty."),
            (Status::Ready, true)
                if n == 0 && tab.search_note.is_none() && tab.search_error.is_none() =>
            {
                Some("No items match your search.")
            }
            _ => None,
        };
        let band = self.band.clone().filter(|b| b.active);
        let scroll_y = tab.scroll.0.borrow().base_handle.offset().y;
        let bounds_cell = self.list_bounds.clone();

        let mut list = div()
            .id("file-list")
            .key_context(FILE_LIST)
            .track_focus(&self.list_focus)
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(p.bg)
            .on_key_down(cx.listener(Self::list_key_down))
            .on_action(
                cx.listener(|this, _: &OpenSelected, w, cx| this.open_selected(false, w, cx)),
            )
            .on_action(cx.listener(|this, _: &OpenInNewTab, w, cx| this.open_selected(true, w, cx)))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                let i = this.active;
                this.tabs[i].sel.select_all();
                cx.notify();
            }));
        if let Some((text, color)) = banner {
            let show_everywhere = self.tab().search_note.is_some()
                && matches!(self.tab().location, Location::Folder(_));
            list = list.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .border_b_1()
                    .border_color(p.line)
                    .bg(p.panel)
                    .text_color(color)
                    .child(Icon::new(IconName::Info).size(px(14.)))
                    .child(div().flex_1().child(text))
                    .when(show_everywhere, |d| {
                        d.child(
                            Button::new("search-everywhere")
                                .xsmall()
                                .label("Search everywhere")
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_scope(cx))),
                        )
                    }),
            );
        }
        if let Some(err) = failed {
            return list
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap_3()
                        .text_color(p.weak)
                        .child(
                            Icon::new(IconName::FolderClosed)
                                .size(px(40.))
                                .text_color(p.line),
                        )
                        .child(err)
                        .child(Button::new("retry").small().label("Try again").on_click(
                            cx.listener(|this, _, w, cx| this.refresh_current(false, w, cx)),
                        )),
                )
                .into_any_element();
        }

        let header = self.render_header(&cols, &widths, kind, &p, cx);
        let row_h = self.settings.density.row_height();
        let rows_area = div()
            .id("rows-area")
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, w, cx| {
                    if std::mem::take(&mut this.row_clicked) {
                        return;
                    }
                    this.empty_mouse_down(ev, w, cx);
                    this.band_start(ev.position, ev.modifiers.control);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev: &MouseDownEvent, w, cx| {
                    if std::mem::take(&mut this.row_clicked) {
                        return;
                    }
                    this.empty_mouse_down(ev, w, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if this.band.is_some() {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        this.band_move(ev.position, cx);
                    } else {
                        this.band_end(cx);
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.band_end(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.band_end(cx)),
            )
            // Dropping on a folder row puts the items in it; elsewhere, in this folder
            // (TRD DND-4). One handler finds the row under the pointer.
            .on_drag_move(
                cx.listener(move |this, ev: &DragMoveEvent<FileDrag>, w, cx| {
                    if !ev.bounds.contains(&ev.event.position) {
                        return;
                    }
                    let drag = ev.drag(cx).clone();
                    let (name, dest, hover) =
                        this.list_drop_target(ev.event.position, ev.bounds, row_h);
                    this.drag_hovering(name, dest, hover, &drag, w, cx);
                }),
            )
            .on_drop(cx.listener(move |this, d: &FileDrag, w, cx| {
                let bounds = this.list_bounds.get();
                let (_, dest, _) = this.list_drop_target(w.mouse_position(), bounds, row_h);
                let paths = d.paths.borrow().clone();
                match dest {
                    Some(dest) => this.drop_paths(paths, DropTarget::Folder(dest), w, cx),
                    None => this.drag_hover = None,
                }
                cx.stop_propagation();
            }))
            // From other programs, or from here after leaving the window (DND-7, DND-10).
            .on_drop(cx.listener(move |this, d: &ExternalPaths, w, cx| {
                let bounds = this.list_bounds.get();
                let (_, dest, _) = this.list_drop_target(w.mouse_position(), bounds, row_h);
                if let Some(dest) = dest {
                    this.drop_external(d, DropTarget::Folder(dest), w, cx);
                }
                cx.stop_propagation();
            }))
            .child(
                canvas(move |bounds, _, _| bounds_cell.set(bounds), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            )
            .child(
                uniform_list(
                    "rows",
                    tab.rows.line_count(),
                    cx.processor(|this, range: Range<usize>, window, cx| {
                        this.render_rows(range, window, cx)
                    }),
                )
                .track_scroll(&self.tab().scroll)
                .size_full(),
            )
            .when_some(empty_text, |d, t| {
                d.child(
                    div()
                        .absolute()
                        .top(px(24.))
                        .w_full()
                        .flex()
                        .justify_center()
                        .text_color(p.weak)
                        .child(t),
                )
            })
            .when_some(band, |d, b| {
                let x0 = f32::from(b.start.x.min(b.current.x));
                let x1 = f32::from(b.start.x.max(b.current.x));
                let y0 = f32::from(b.start.y.min(b.current.y)) + f32::from(scroll_y);
                let y1 = f32::from(b.start.y.max(b.current.y)) + f32::from(scroll_y);
                d.child(
                    div()
                        .absolute()
                        .left(px(x0))
                        .top(px(y0))
                        .w(px(x1 - x0))
                        .h(px(y1 - y0))
                        .bg(p.accent.opacity(0.12))
                        .border_1()
                        .border_color(p.accent.opacity(0.7)),
                )
            })
            .vertical_scrollbar(&self.tab().scroll);
        let this = cx.entity().downgrade();
        let rows_area = rows_area.context_menu(move |menu, window, cx| {
            let Some(e) = this.upgrade() else { return menu };
            let info = MenuInfo::of(e.read(cx), cx);
            build_context_menu(menu, info, &this, window, cx)
        });
        let _ = window;
        list.child(
            div()
                .id("list-hscroll")
                .flex_1()
                .min_h_0()
                .overflow_x_scroll()
                .child(
                    div()
                        .w(px(total))
                        .min_w_full()
                        .h_full()
                        .flex()
                        .flex_col()
                        .child(header)
                        .child(rows_area),
                ),
        )
        .into_any_element()
    }

    fn render_header(
        &self,
        cols: &[Col],
        widths: &[f32],
        kind: ListKind,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sort = self.tab().sort;
        let results = self.tab().is_search();
        let cols_owned = cols.to_vec();
        let widths_owned = widths.to_vec();
        let mut header = div()
            .id("list-header")
            .h(px(28.))
            .flex_shrink_0()
            .flex()
            .flex_row()
            .items_center()
            .pl_2()
            .bg(p.header)
            .border_b_1()
            .border_color(p.line)
            .text_size(px(12.))
            .text_color(p.weak)
            .on_drag_move(
                cx.listener(move |this, ev: &DragMoveEvent<ColResize>, _, cx| {
                    let col = ev.drag(cx).0;
                    let Some(k) = cols_owned.iter().position(|c| *c == col) else {
                        return;
                    };
                    let left: f32 =
                        f32::from(ev.bounds.origin.x) + 8. + widths_owned[..k].iter().sum::<f32>();
                    let w = (f32::from(ev.event.position.x) - left).clamp(48., 1200.);
                    this.session.columns.widths.insert(col, w);
                    cx.notify();
                }),
            )
            .on_drop(cx.listener(|this, _: &ColResize, _, cx| this.save_session_soon(cx)));
        for (k, col) in cols.iter().copied().enumerate() {
            let sortable = !results || col.sorts_results();
            let active = sort.col == col;
            header = header.child(
                div()
                    .id(("col", k))
                    .relative()
                    .w(px(widths[k]))
                    .flex_shrink_0()
                    .h_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .when(col.right_aligned(), |d| d.justify_end())
                    .when(active, |d| d.text_color(p.strong))
                    .when(sortable, |d| {
                        d.hover(|s| s.bg(p.hover))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let next = this.tab().sort.clicked(col);
                                this.set_sort(next, cx);
                            }))
                    })
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(col.title_in(kind)),
                    )
                    .when(active, |d| {
                        d.child(
                            Icon::new(if sort.descending {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronUp
                            })
                            .size(px(12.))
                            .text_color(p.accent),
                        )
                    })
                    .child(
                        div()
                            .id(("col-edge", k))
                            .absolute()
                            .right(px(-3.))
                            .top_0()
                            .h_full()
                            .w(px(7.))
                            .cursor_col_resize()
                            .child(div().mx_auto().w(px(1.)).h(px(14.)).mt(px(7.)).bg(p.line))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_drag(ColResize(col), |d, _, _, cx| cx.new(|_| d.clone())),
                    ),
            );
        }
        let this = cx.entity().downgrade();
        header
            .context_menu(move |mut menu, _, cx| {
                let Some(e) = this.upgrade() else { return menu };
                let shown = e.read(cx).session.columns.shown.clone();
                for col in Col::ALL {
                    if col == Col::Name {
                        continue;
                    }
                    let on = shown.contains(&col);
                    menu = menu.item(
                        menu_item(col.title(), &this, move |e, _, cx| {
                            let s = &mut e.session.columns.shown;
                            if let Some(i) = s.iter().position(|c| *c == col) {
                                s.remove(i);
                            } else {
                                s.push(col);
                            }
                            e.save_session_soon(cx);
                            cx.notify();
                        })
                        .checked(on),
                    );
                }
                menu
            })
            .into_any_element()
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let p = theme::palette(cx);
        let focused = self.list_focus.is_focused(window);
        let row_h = self.settings.density.row_height();
        let tab = self.tab();

        let kind = tab.list_kind();
        let cols = self.session.columns.visible(kind);
        let widths: Vec<f32> = cols
            .iter()
            .map(|c| self.session.columns.width(*c))
            .collect();
        let highlights = tab.rows.highlights().to_vec();
        let in_trash = kind == ListKind::Trash;
        let cut: Option<std::collections::HashSet<PathBuf>> = self
            .jobs
            .read(cx)
            .clip
            .as_ref()
            .filter(|c| c.cut)
            .map(|c| c.set.clone());
        let drop_row = match self.drag_hover.as_ref().map(|h| &h.0.1) {
            Some(Some(HoverTarget::Row(p))) if cx.has_active_drag() => Some(p.clone()),
            _ => None,
        };
        let weak = cx.entity().downgrade();
        let mut out = Vec::with_capacity(range.len());
        for line in range {
            let r = match tab.rows.line(line) {
                Some(Line::Row(r)) => r,
                Some(Line::Header(g)) => {
                    out.push(self.render_group_header(g, line, row_h, &p, cx));
                    continue;
                }
                None => break,
            };
            let v = tab.rows.view(r);
            let selected = tab.sel.is_selected(r);
            let is_focus = tab.sel.focus == Some(r) && focused;
            let (icon_name, icon_color) = file_icon(&v, &p);
            let path = tab.rows.path(r);
            let is_cut = cut.as_ref().is_some_and(|c| c.contains(&path));
            let drop_here = drop_row.as_ref() == Some(&path);
            let editing = self.renaming.as_ref().filter(|rn| rn.path == path);
            let mut row = div()
                .id(("row", r))
                .h(px(row_h))
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .pl_2()
                .border_1()
                .border_color(if is_focus {
                    p.accent.opacity(0.55)
                } else {
                    transparent_black()
                })
                .when(selected, |d| {
                    d.bg(if focused {
                        p.selection
                    } else {
                        p.selection_dim
                    })
                })
                .when(!selected, |d| d.hover(|s| s.bg(p.hover)))
                .when(drop_here, |d| {
                    d.bg(p.accent.opacity(0.18)).border_color(p.accent)
                })
                .when(v.hidden, |d| d.opacity(0.62))
                .when(is_cut, |d| d.opacity(0.45))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, w, cx| {
                        this.row_clicked = true;
                        this.row_mouse_down(r, ev, w, cx);
                    }),
                )
                .when(!in_trash && editing.is_none(), |d| {
                    d.on_drag(FileDrag::new(weak.clone()), |d: &FileDrag, _, _, cx| {
                        d.start(cx)
                    })
                    // Leaving the window hands the files to the compositor (DND-8).
                    .external_drag_payload(|d: &FileDrag, _, _| {
                        let paths = d.paths.borrow();
                        (!paths.is_empty()).then(|| {
                            ExternalDragPayload::Files(FileDragPaths::new(
                                paths.iter().map(|p| (p.clone(), p.is_dir())),
                            ))
                        })
                    })
                })
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, ev: &MouseDownEvent, w, cx| {
                        this.row_clicked = true;
                        this.row_mouse_down(r, ev, w, cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, ev: &MouseDownEvent, w, cx| {
                        this.row_mouse_down(r, ev, w, cx);
                    }),
                )
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseUpEvent, _, cx| this.row_mouse_up(r, ev, cx)),
                );
            for (k, col) in cols.iter().enumerate() {
                let w = px(widths[k]);
                let cell = div()
                    .w(w)
                    .flex_shrink_0()
                    .px_2()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .when(col.right_aligned(), |d| d.flex().justify_end());
                let cell = match col {
                    Col::Name if editing.is_some() => {
                        let rn = editing.expect("checked");
                        cell.flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(
                                Icon::new(icon_name)
                                    .size(px(16.))
                                    .flex_shrink_0()
                                    .text_color(icon_color),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .child(Input::new(&rn.input).xsmall()),
                            )
                    }
                    Col::Name => {
                        let m = marks(&v.name, &highlights);
                        let text = if m.is_empty() {
                            StyledText::new(v.name.clone())
                        } else {
                            let style = HighlightStyle {
                                color: Some(p.match_fg),
                                background_color: Some(p.match_bg),
                                ..Default::default()
                            };
                            StyledText::new(v.name.clone())
                                .with_highlights(m.into_iter().map(|r| (r, style)))
                        };
                        cell.flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .text_color(if v.broken_link { p.error } else { p.strong })
                            .child(
                                Icon::new(icon_name)
                                    .size(px(16.))
                                    .flex_shrink_0()
                                    .text_color(icon_color),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(text),
                            )
                    }
                    Col::Folder => cell.text_color(p.weak).child(
                        v.folder
                            .as_deref()
                            .map(|f| crate::window::display_path(std::path::Path::new(f)))
                            .unwrap_or_default(),
                    ),
                    Col::Modified => cell.child(v.modified.map(format::date).unwrap_or_default()),
                    Col::Created => cell.child(v.created.map(format::date).unwrap_or_default()),
                    Col::Type => cell.text_color(p.weak).child(v.type_text.clone()),
                    Col::Size => cell
                        .when(v.is_dir, |d| d.text_color(p.weak))
                        .child(v.size.map(format::size).unwrap_or_default()),
                    Col::Deleted => cell.child(v.deleted.map(format::date).unwrap_or_default()),
                    Col::Permissions => cell.text_color(p.weak).child(
                        v.mode
                            .map(everyfile_fs::listing::permissions_text)
                            .unwrap_or_default(),
                    ),
                };
                row = row.child(cell);
            }
            out.push(row.into_any_element());
        }
        out
    }
}

impl Explorer {
    /// A group's header line (TRD LST-4): a chevron, the name and the count; a click folds
    /// or unfolds it.
    fn render_group_header(
        &self,
        g: usize,
        line: usize,
        row_h: f32,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let grp = &self.tab().rows.groups[g];
        let label = grp.label.clone();
        div()
            .id(("group", line))
            .h(px(row_h))
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .pl_3()
            .text_color(p.accent)
            .hover(|s| s.bg(p.hover))
            .on_mouse_down(MouseButton::Left, {
                let label = label.clone();
                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    this.row_clicked = true;
                    this.toggle_group(label.clone(), cx);
                })
            })
            .child(
                Icon::new(if grp.collapsed {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                })
                .size(px(12.)),
            )
            .child(div().font_weight(FontWeight::SEMIBOLD).child(label))
            .child(div().text_color(p.weak).child(format!("({})", grp.total)))
            .child(div().flex_1().h(px(1.)).mr_3().bg(p.line))
            .into_any_element()
    }

    /// The drop target at `pos` in the rows area: a folder row, else the current folder.
    /// Returns its name for the drag chip, the destination and what hovering opens.
    pub fn list_drop_target(
        &self,
        pos: Point<Pixels>,
        bounds: Bounds<Pixels>,
        row_h: f32,
    ) -> (String, Option<PathBuf>, Option<HoverTarget>) {
        let tab = self.tab();
        let offset = tab.scroll.0.borrow().base_handle.offset().y;
        let y = f32::from(pos.y - bounds.origin.y - offset);
        let line = (y / row_h).floor();
        let row = if line >= 0. {
            match tab.rows.line(line as usize) {
                Some(Line::Row(r)) => Some(r),
                _ => None,
            }
        } else {
            None
        };
        if let Some(r) = row.filter(|&r| tab.rows.is_dir(r)) {
            let path = tab.rows.path(r);
            let name = tab.rows.view(r).name;
            return (name, Some(path.clone()), Some(HoverTarget::Row(path)));
        }
        match self.target_dir() {
            Some(dir) => (
                dir.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| dir.display().to_string()),
                Some(dir),
                None,
            ),
            None => (String::new(), None, None),
        }
    }
}

/// What the menus need to know, read before they are built.
pub struct MenuInfo {
    pub paths: Vec<PathBuf>,
    pub trash: bool,
    pub all_dirs: bool,
    pub folder: Option<PathBuf>,
    pub is_search: bool,
    pub can_paste: bool,
    pub undo: Option<String>,
    pub redo: Option<String>,
    pub templates: Vec<PathBuf>,
    pub show_hidden: bool,
    pub focus: FocusHandle,
    pub trash_selected: bool,
    pub sort: crate::model::rows::SortSpec,
    pub kind: ListKind,
    pub group_by: crate::model::groups::GroupBy,
}

impl MenuInfo {
    pub fn of(e: &Explorer, cx: &App) -> MenuInfo {
        let tab = e.tab();
        let trash = e.in_trash();
        let paths = if trash {
            Vec::new()
        } else {
            e.selected_paths()
        };
        let mut rows: Vec<usize> = tab.sel.rows().collect();
        if rows.is_empty() {
            rows.extend(tab.sel.focus);
        }
        let h = &e.jobs.read(cx).history;
        MenuInfo {
            all_dirs: !rows.is_empty() && rows.iter().all(|&r| tab.rows.is_dir(r)),
            trash_selected: trash && !rows.is_empty(),
            paths,
            trash,
            folder: e.target_dir(),
            is_search: tab.is_search(),
            can_paste: e.jobs.read(cx).clip.is_some() || e.jobs.read(cx).system_files,
            undo: h.peek_undo().map(|r| r.label.clone()),
            redo: h.peek_redo().map(|r| r.label.clone()),
            templates: e.templates.clone(),
            show_hidden: e.session.show_hidden,
            focus: e.list_focus.clone(),
            sort: tab.sort,
            kind: tab.list_kind(),
            group_by: e.session.group_by,
        }
    }
}

/// A menu item that runs an action, showing its key (TRD CTX-1).
pub fn act(label: impl Into<SharedString>, action: impl Action, enabled: bool) -> PopupMenuItem {
    PopupMenuItem::new(label)
        .action(Box::new(action))
        .disabled(!enabled)
}

/// New ▸: folder, text document and the files in ~/Templates (TRD CTX-9).
pub fn new_submenu(
    menu: PopupMenu,
    templates: &[PathBuf],
    this: &WeakEntity<Explorer>,
) -> PopupMenu {
    let mut menu = menu.item(act("Folder", NewFolder, true)).item(menu_item(
        "Text document",
        this,
        |e, w, cx| e.new_file(None, w, cx),
    ));
    if !templates.is_empty() {
        menu = menu.separator();
        for t in templates {
            let label = t
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let t = t.clone();
            menu = menu.item(menu_item(&label, this, move |e, w, cx| {
                e.new_file(Some(t.clone()), w, cx)
            }));
        }
    }
    menu
}

/// The right-click menu (TRD CTX-1 to CTX-3, CTX-6, TRS-2): on items, on the folder's
/// empty space, or in the Trash.
fn build_context_menu(
    menu: PopupMenu,
    info: MenuInfo,
    this: &WeakEntity<Explorer>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let menu = menu.action_context(info.focus.clone());
    // Sort by ▸ and Group by ▸ head the empty-space menus (CTX-3).
    let order_menus = |menu: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>| {
        let (t1, t2) = (this.clone(), this.clone());
        let (sort, kind, by) = (info.sort, info.kind, info.group_by);
        menu.submenu("Sort by", window, cx, move |m, _, _| {
            crate::view_chrome::sort_items(m, &t1, sort, kind)
        })
        .submenu("Group by", window, cx, move |m, _, _| {
            crate::view_chrome::group_items(m, &t2, by)
        })
        .separator()
    };
    if info.trash {
        if info.trash_selected {
            return menu.item(act("Restore", RestoreFromTrash, true)).item(act(
                "Delete permanently",
                Delete,
                true,
            ));
        }
        return order_menus(menu, window, cx)
            .item(act("Empty trash", EmptyTrash, true))
            .separator()
            .item(menu_item("Refresh", this, |e, w, cx| {
                e.refresh_current(false, w, cx)
            }));
    }
    let paths = &info.paths;
    if paths.is_empty() {
        let mut menu = order_menus(menu, window, cx);
        if let Some(f) = info.folder.clone() {
            let templates = info.templates.clone();
            let this2 = this.clone();
            let (f1, f2, f3) = (f.clone(), f.clone(), f.clone());
            menu = menu
                .submenu("New", window, cx, move |m, _, _| {
                    new_submenu(m, &templates, &this2)
                })
                .separator()
                .item(act("Paste", Paste, info.can_paste))
                .item(act(
                    match &info.undo {
                        Some(l) => format!("Undo {l}"),
                        None => "Undo".into(),
                    },
                    Undo,
                    info.undo.is_some(),
                ))
                .when_some(info.redo.clone(), |m, l| {
                    m.item(act(format!("Redo {l}"), Redo, true))
                })
                .separator()
                .item(menu_item("Refresh", this, |e, w, cx| {
                    e.refresh_current(false, w, cx)
                }))
                .item(act("Select all", SelectAll, true))
                .separator()
                .item(menu_item("Copy folder path", this, move |e, _, cx| {
                    e.copy_text(f1.to_string_lossy().into_owned(), cx)
                }))
                .item(menu_item("Open in terminal", this, move |e, w, cx| {
                    e.open_in_terminal(f2.clone(), w, cx)
                }))
                .item(menu_item(
                    "Pin to navigation pane",
                    this,
                    move |e, _, cx| e.pin(f3.clone(), cx),
                ))
                .separator()
                .item(
                    menu_item("Hidden items", this, |e, _, cx| e.toggle_hidden(cx))
                        .checked(info.show_hidden),
                )
                .separator()
                .item(act("Properties", Properties, true));
        } else {
            menu = menu.item(menu_item("Rescan the index", this, |e, _, cx| {
                e.hub.update(cx, |h, cx| h.rescan(cx))
            }));
        }
        return menu;
    }
    let single = paths.len() == 1;
    let first: PathBuf = paths[0].clone();
    let mut menu = menu.item(act("Open", OpenSelected, true));
    if !info.all_dirs && paths.iter().all(|p| !p.is_dir()) {
        let (files, this2) = (paths.clone(), this.clone());
        menu = menu.submenu("Open with", window, cx, move |m, _, cx| {
            crate::apps::open_with_items(m, files.clone(), &this2, cx)
        });
    }
    if info.all_dirs {
        menu = menu.item(act("Open in new tab", OpenInNewTab, true));
        let folders = paths.clone();
        menu = menu.item(menu_item("Open in new window", this, move |_, _, cx| {
            for f in &folders {
                crate::window::open(
                    crate::explorer::Launch {
                        folders: vec![f.clone()],
                        ..Default::default()
                    },
                    cx,
                );
            }
        }));
    }
    if info.is_search && single {
        let p = first.clone();
        menu = menu.item(menu_item("Open file location", this, move |e, w, cx| {
            e.open_location_of(p.clone(), w, cx)
        }));
    }
    if single && crate::ops_ui::is_archive(&first) && !first.is_dir() {
        let (a, b) = (first.clone(), first.clone());
        let folder = everyfile_archive::suggested_folder_name(&first)
            .to_string_lossy()
            .into_owned();
        menu = menu
            .separator()
            .item(menu_item("Extract here", this, move |e, w, cx| {
                e.extract(a.clone(), true, w, cx)
            }))
            .item(menu_item(
                &format!("Extract to “{folder}/”"),
                this,
                move |e, w, cx| e.extract(b.clone(), false, w, cx),
            ));
    }
    {
        let this2 = this.clone();
        menu = menu
            .separator()
            .submenu("Compress to", window, cx, move |m, _, _| {
                use everyfile_fs::ops::CompressFormat as F;
                [
                    (F::Zip, "ZIP file"),
                    (F::TarZst, "tar.zst file"),
                    (F::TarGz, "tar.gz file"),
                ]
                .into_iter()
                .fold(m, |m, (f, label)| {
                    m.item(menu_item(label, &this2, move |e, w, cx| {
                        e.compress_selected(f, w, cx)
                    }))
                })
            });
    }
    menu = menu
        .separator()
        .item(act("Cut", Cut, true))
        .item(act("Copy", Copy, true));
    if single && info.all_dirs && info.can_paste {
        let into = first.clone();
        menu = menu.item(menu_item("Paste into folder", this, move |e, w, cx| {
            e.paste(Some(into.clone()), w, cx)
        }));
    }
    menu = menu
        .separator()
        .item(act("Rename", Rename, single))
        .item(act("Delete", Delete, true))
        .separator()
        .item(act("Copy path", CopyPath, true));
    if single {
        let name = first
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        menu = menu.item(menu_item("Copy name", this, move |e, _, cx| {
            e.copy_text(name.clone(), cx)
        }));
        let dir = if info.all_dirs {
            first.clone()
        } else {
            first.parent().map(|p| p.to_path_buf()).unwrap_or_default()
        };
        menu = menu.item(menu_item("Open in terminal", this, move |e, w, cx| {
            e.open_in_terminal(dir.clone(), w, cx)
        }));
    }
    if info.all_dirs && single {
        let p = first.clone();
        menu = menu.item(menu_item(
            "Pin to navigation pane",
            this,
            move |e, _, cx| e.pin(p.clone(), cx),
        ));
    }
    menu.separator().item(act("Properties", Properties, true))
}
