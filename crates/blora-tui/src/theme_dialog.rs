// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Theme dialog state, previews, and terminal palette application.

use crate::theme;
use crate::view;
use std::io::{self, Write};

pub(super) fn open_theme_dialog() -> view::ThemeDialog {
    let current_palette = theme::palette();
    let current_scheme = match theme::scheme() {
        theme::Scheme::Plain => theme::Scheme::Auto,
        other => other,
    };
    let original = theme::ThemePref {
        palette: current_palette,
        scheme: theme::scheme(),
    };
    let options = theme::Palette::ALL
        .into_iter()
        .map(|palette| {
            let hint = if palette == current_palette {
                format!("当前 · {}", palette.about_zh())
            } else {
                palette.about_zh().to_owned()
            };
            view::ThemeOption {
                id: palette.as_str().to_owned(),
                display: palette.name_zh().to_owned(),
                hint,
                swatches: palette.swatches().to_vec(),
            }
        })
        .collect::<Vec<_>>();
    let selected = options
        .iter()
        .position(|option| option.id == current_palette.as_str())
        .unwrap_or(0);
    view::ThemeDialog {
        options,
        selected,
        scheme: current_scheme,
        original,
        fullscreen: false,
        minimized: false,
    }
}

pub(super) fn scheme_from_tab(index: usize) -> theme::Scheme {
    match index {
        1 => theme::Scheme::Light,
        2 => theme::Scheme::Dark,
        _ => theme::Scheme::Auto,
    }
}

pub(super) fn cycle_scheme(current: theme::Scheme, delta: i8) -> theme::Scheme {
    let tabs = [
        theme::Scheme::Auto,
        theme::Scheme::Light,
        theme::Scheme::Dark,
    ];
    let idx = tabs
        .iter()
        .position(|scheme| *scheme == current)
        .unwrap_or(0) as i8;
    let next = (idx + delta).rem_euclid(3) as usize;
    tabs[next]
}

pub(super) fn preview_theme_dialog(dialog: &view::ThemeDialog) {
    let palette = dialog
        .options
        .get(dialog.selected)
        .and_then(|option| theme::Palette::parse(&option.id))
        .unwrap_or(theme::Palette::Coral);
    theme::set_pref(theme::ThemePref {
        palette,
        scheme: dialog.scheme,
    });
    write_cursor();
}

pub(super) fn commit_theme_dialog(dialog: &view::ThemeDialog) -> String {
    preview_theme_dialog(dialog);
    apply_theme_pref(theme::ThemePref {
        palette: dialog
            .options
            .get(dialog.selected)
            .and_then(|option| theme::Palette::parse(&option.id))
            .unwrap_or(theme::Palette::Coral),
        scheme: dialog.scheme,
    })
}

pub(super) fn cancel_theme_dialog(dialog: &view::ThemeDialog) {
    theme::set_pref(dialog.original);
    write_cursor();
}

pub(super) fn apply_theme_pref(pref: theme::ThemePref) -> String {
    theme::set_pref(pref);
    write_cursor();
    let resolved = if theme::Theme::current().is_dark() {
        "dark"
    } else if theme::scheme() == theme::Scheme::Plain {
        "plain"
    } else {
        "light"
    };
    format!(
        "theme={} scheme={} (resolved {resolved})",
        pref.palette.as_str(),
        pref.scheme.as_str()
    )
}

pub(super) fn write_cursor() {
    let _ = write!(io::stdout(), "{}", theme::Theme::current().terminal_osc());
    let _ = io::stdout().flush();
}
