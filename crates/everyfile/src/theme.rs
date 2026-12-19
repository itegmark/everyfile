//! The two themes carried over from the old app (TRD APP-1): Palenight (dark) and Blueberry
//! (light). Each is one palette: quiet neutral surfaces and one accent for selection, focus
//! and primary actions (TRD APP-2). The palette is installed as a global for Everyfile's
//! own views and written into GPUI Kit's theme so its components match.

use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::*;

use crate::model::settings::ThemeChoice;

#[derive(Clone, Copy)]
pub struct Palette {
    /// The file list.
    pub bg: Hsla,
    /// Title bar, toolbars, navigation pane, status bar.
    pub panel: Hsla,
    /// Text fields.
    pub field: Hsla,
    pub header: Hsla,
    pub line: Hsla,
    pub text: Hsla,
    pub strong: Hsla,
    pub weak: Hsla,
    pub accent: Hsla,
    pub on_accent: Hsla,
    pub selection: Hsla,
    /// Selection while the list does not have focus.
    pub selection_dim: Hsla,
    pub hover: Hsla,
    pub match_fg: Hsla,
    pub match_bg: Hsla,
    pub warn: Hsla,
    pub error: Hsla,
    pub folder: Hsla,
}

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

/// Material Palenight: deep blue-grey with lavender text and a purple accent.
pub fn palenight() -> Palette {
    Palette {
        bg: c(0x292D3E),
        panel: c(0x232635),
        field: c(0x1B1E2B),
        header: c(0x262A3A),
        line: c(0x363B52),
        text: c(0xA6ACCD),
        strong: c(0xEEFFFF),
        weak: c(0x676E95),
        accent: c(0xC792EA),
        on_accent: c(0x1B1E2B),
        selection: c(0x444267),
        selection_dim: c(0x363952),
        hover: c(0x31354A),
        match_fg: c(0xFFCB6B),
        match_bg: c(0x4A4535),
        warn: c(0xFFCB6B),
        error: c(0xFF5370),
        folder: c(0xE0B860),
    }
}

/// Blueberry: cool blue-white surfaces, ink-blue text and a blueberry-indigo accent.
pub fn blueberry() -> Palette {
    Palette {
        bg: c(0xFBFBFE),
        panel: c(0xF0F2F9),
        field: c(0xFFFFFF),
        header: c(0xF4F5FB),
        line: c(0xDDE1EF),
        text: c(0x2E3352),
        strong: c(0x12163A),
        weak: c(0x767C9F),
        accent: c(0x4F46E5),
        on_accent: c(0xFFFFFF),
        selection: c(0xD9DDF8),
        selection_dim: c(0xE6E8F4),
        hover: c(0xEDEFF9),
        match_fg: c(0x1B1F4B),
        match_bg: c(0xFFE59A),
        warn: c(0xB76E00),
        error: c(0xD23F4F),
        folder: c(0xD9A235),
    }
}

pub struct ActivePalette(pub Palette);

impl Global for ActivePalette {}

/// The palette in use.
pub fn palette(cx: &App) -> Palette {
    cx.global::<ActivePalette>().0
}

/// Whether the desktop prefers dark.
pub fn system_is_dark(appearance: WindowAppearance) -> bool {
    matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

/// Installs the theme for `choice`, given the desktop's appearance.
pub fn apply(choice: ThemeChoice, appearance: WindowAppearance, cx: &mut App) {
    let dark = match choice {
        ThemeChoice::System => system_is_dark(appearance),
        ThemeChoice::Palenight => true,
        ThemeChoice::Blueberry => false,
    };
    let p = if dark { palenight() } else { blueberry() };
    Theme::change(
        if dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        },
        None,
        cx,
    );
    Theme::update(cx, |t| {
        t.background = p.bg;
        t.foreground = p.text;
        t.border = p.line;
        t.input = p.line;
        t.ring = p.accent;
        t.caret = p.accent;
        t.selection = p.selection;
        t.muted = p.panel;
        t.muted_foreground = p.weak;
        t.accent = p.hover;
        t.accent_foreground = p.strong;
        t.primary = p.accent;
        t.primary_foreground = p.on_accent;
        t.primary_hover = p.accent.opacity(0.9);
        t.primary_active = p.accent.opacity(0.8);
        t.secondary = p.panel;
        t.secondary_foreground = p.text;
        t.secondary_hover = p.hover;
        t.secondary_active = p.selection;
        t.popover = p.panel;
        t.popover_foreground = p.text;
        t.title_bar = p.panel;
        t.title_bar_border = p.line;
        t.status_bar = p.panel;
        t.status_bar_border = p.line;
        t.sidebar = p.panel;
        t.sidebar_border = p.line;
        t.sidebar_foreground = p.text;
        t.sidebar_accent = p.hover;
        t.sidebar_accent_foreground = p.strong;
        t.colors.list = p.bg;
        t.list_hover = p.hover;
        t.list_active = p.selection;
        t.list_active_border = p.accent;
        t.tab_bar = p.panel;
        t.tab = p.panel;
        t.tab_active = p.bg;
        t.tab_foreground = p.weak;
        t.tab_active_foreground = p.strong;
        t.drag_border = p.accent;
        t.drop_target = p.accent.opacity(0.15);
        t.danger = p.error;
        t.warning = p.warn;
        t.link = p.accent;
        t.window_border = p.line;
        t.overlay = if dark {
            hsla(0., 0., 0., 0.45)
        } else {
            hsla(0., 0., 0., 0.25)
        };
        t.radius = px(5.);
        t.radius_lg = px(8.);
        t.shadow = true;
        t.font_size = px(13.);
    });
    cx.set_global(ActivePalette(p));
    cx.refresh_windows();
}
