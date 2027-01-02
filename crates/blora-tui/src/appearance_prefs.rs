// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Persistence of Appearance settings (palette, scheme and visual toggles).

use std::collections::BTreeMap;

use crate::display_preferences::DisplayPreferencesBackend;
use crate::settings;
use crate::theme;

pub(crate) struct LoadedAppearance {
    pub hide_tools: bool,
}

pub(crate) fn load_and_apply(preferences: &dyn DisplayPreferencesBackend) -> LoadedAppearance {
    let stored = preferences.appearance().unwrap_or_default();
    let theme_stored = stored
        .get("theme_palette")
        .or_else(|| stored.get("theme_scheme"))
        .is_some();
    if theme_stored {
        let palette = stored
            .get("theme_palette")
            .and_then(|value| theme::Palette::parse(value))
            .unwrap_or_else(theme::palette);
        let scheme = stored
            .get("theme_scheme")
            .and_then(|value| theme::Scheme::parse(value))
            .unwrap_or_else(theme::scheme);
        theme::set_pref(theme::ThemePref { palette, scheme });
    }
    if let Some(value) = stored.get("focus_mode").and_then(|v| parse_bool(v)) {
        settings::set_focus_mode(value);
    }
    if let Some(value) = stored
        .get("hide_empty_sessions")
        .and_then(|v| parse_bool(v))
    {
        settings::set_hide_empty_sessions(value);
    }
    if let Some(mode) = stored
        .get("image_protocol")
        .and_then(|v| settings::image_protocol_index(v))
    {
        settings::set_image_protocol_index(mode);
    }
    if let Some(mode) = stored
        .get("inline_video")
        .and_then(|v| inline_video_index(v))
    {
        settings::set_inline_video_index(mode);
    }
    let hide_tools = stored
        .get("hide_tools")
        .and_then(|v| parse_bool(v))
        .unwrap_or(false);
    LoadedAppearance { hide_tools }
}

pub(crate) fn save_kv(
    preferences: &dyn DisplayPreferencesBackend,
    key: &str,
    value: &str,
) -> Result<(), String> {
    let fields = BTreeMap::from([(key.to_owned(), value.to_owned())]);
    preferences.set_appearance(&fields)
}

pub(crate) fn save_theme(
    preferences: &dyn DisplayPreferencesBackend,
    pref: theme::ThemePref,
) -> Result<(), String> {
    let fields = BTreeMap::from([
        ("theme_palette".to_owned(), pref.palette.as_str().to_owned()),
        ("theme_scheme".to_owned(), pref.scheme.as_str().to_owned()),
    ]);
    preferences.set_appearance(&fields)
}

fn parse_bool(value: &str) -> Option<bool> {
    match value.trim() {
        "true" | "1" | "on" => Some(true),
        "false" | "0" | "off" => Some(false),
        _ => None,
    }
}

fn inline_video_index(value: &str) -> Option<u8> {
    match value.trim() {
        "poster" => Some(1),
        "play" => Some(2),
        "off" => Some(3),
        _ => None,
    }
}
