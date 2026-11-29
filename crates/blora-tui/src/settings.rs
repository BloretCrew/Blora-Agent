// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Settings dialog and command operations.

use super::*;

pub(super) fn settings_page_len(page: usize) -> usize {
    if page <= 1 { 5 } else { 4 }
}

pub(super) fn apply_settings_row(
    preferences: &dyn display_preferences::DisplayPreferencesBackend,
    reduce_motion: &mut bool,
    message_roles: &mut bool,
    page: usize,
    selected: usize,
    increase: bool,
    permission_mode: &mut PermissionMode,
    hide_tools: &mut bool,
    model: &mut String,
    provider: &mut String,
) -> Result<()> {
    match (page, selected) {
        (1, 0) => {
            let palettes = theme::Palette::ALL;
            let current = palettes
                .iter()
                .position(|item| *item == theme::palette())
                .unwrap_or(0);
            let next = if increase {
                (current + 1) % palettes.len()
            } else {
                (current + palettes.len() - 1) % palettes.len()
            };
            let _ = apply_theme_pref(theme::ThemePref {
                palette: palettes[next],
                scheme: theme::scheme(),
            });
        }
        (1, 1) => {
            let schemes = [
                theme::Scheme::Auto,
                theme::Scheme::Light,
                theme::Scheme::Dark,
                theme::Scheme::Plain,
            ];
            let current = schemes
                .iter()
                .position(|item| *item == theme::scheme())
                .unwrap_or(0);
            let next = if increase {
                (current + 1) % schemes.len()
            } else {
                (current + schemes.len() - 1) % schemes.len()
            };
            let _ = apply_theme_pref(theme::ThemePref {
                palette: theme::palette(),
                scheme: schemes[next],
            });
        }
        (1, 2) => {
            let enabled = !*reduce_motion;
            preferences
                .set_reduce_motion(enabled)
                .map_err(blora_types::BloraError::Other)?;
            *reduce_motion = enabled;
        }
        (1, 4) => {
            let enabled = !*message_roles;
            preferences
                .set_message_roles(enabled)
                .map_err(blora_types::BloraError::Other)?;
            *message_roles = enabled;
        }
        (0, 0) => {
            *permission_mode = if increase {
                permission_mode.cycle()
            } else {
                match permission_mode {
                    PermissionMode::Ask => PermissionMode::Plan,
                    PermissionMode::AutoEdit => PermissionMode::Ask,
                    _ => PermissionMode::AutoEdit,
                }
            };
        }
        (0, 1) => *hide_tools = if increase { true } else { !*hide_tools },
        (2, 0) => provider.clear(),
        (2, 1) => model.clear(),
        _ => {}
    }
    Ok(())
}

pub(super) fn apply_settings(
    preferences: &dyn display_preferences::DisplayPreferencesBackend,
    reduce_motion: &mut bool,
    message_roles: &mut bool,
    args: &str,
    permission_mode: &mut PermissionMode,
    hide_tools: &mut bool,
    model: &mut String,
    provider: &mut String,
) -> SlashOutcome {
    let args = args.trim();
    if args.is_empty() {
        return panel(
            "settings",
            settings_text(
                *message_roles,
                *reduce_motion,
                *permission_mode,
                *hide_tools,
                model,
                provider,
            ),
        );
    }
    let Some((key, value)) = args.split_once('=') else {
        return SlashOutcome::Status("用法：/settings [theme=珊瑚|scheme=dark|permission=default|auto-approve=on|hide-tools=on|message-roles=off|reduce-motion=on|provider=名称|model=名称]".to_owned());
    };
    let key = key.trim().to_ascii_lowercase();
    let value = value.trim();
    if value.is_empty() {
        return SlashOutcome::Status("设置值不能为空".to_owned());
    }
    match key.as_str() {
        "theme" | "palette" => match theme::Palette::parse(value) {
            Some(palette) => {
                let scheme = theme::scheme();
                SlashOutcome::Status(apply_theme_pref(theme::ThemePref { palette, scheme }))
            }
            None => SlashOutcome::Status(
                "可用主题：coral、indigo、graphite、mono、circuit、dusk".to_owned(),
            ),
        },
        "scheme" | "color-scheme" => match theme::Scheme::parse(value) {
            Some(scheme) => {
                let palette = theme::palette();
                SlashOutcome::Status(apply_theme_pref(theme::ThemePref { palette, scheme }))
            }
            None => SlashOutcome::Status("可用配色模式：auto、dark、light、plain".to_owned()),
        },
        "permission" | "permission-mode" => match PermissionMode::parse(value) {
            Some(mode) => {
                *permission_mode = mode;
                SlashOutcome::Status(i18n::permission_changed(mode))
            }
            None => SlashOutcome::Status(
                "权限模式：default、acceptEdits、plan、bypassPermissions".to_owned(),
            ),
        },
        "auto-approve" | "auto" => match parse_setting_bool(value) {
            Some(enabled) => {
                *permission_mode = legacy_permission(enabled);
                SlashOutcome::Status(format!("auto-approve={enabled}"))
            }
            None => SlashOutcome::Status("布尔设置使用 on 或 off".to_owned()),
        },
        "hide-tools" | "tools" => match parse_setting_bool(value) {
            Some(enabled) => {
                *hide_tools = enabled;
                SlashOutcome::Status(format!("hide-tools={enabled}"))
            }
            None => SlashOutcome::Status("布尔设置使用 on 或 off".to_owned()),
        },
        "reduce-motion" => match parse_setting_bool(value) {
            Some(enabled) => match preferences.set_reduce_motion(enabled) {
                Ok(()) => {
                    *reduce_motion = enabled;
                    SlashOutcome::Status(format!("reduce-motion={enabled}"))
                }
                Err(err) => SlashOutcome::Status(format!("保存动画设置失败：{err}")),
            },
            None => SlashOutcome::Status("布尔设置使用 on 或 off".to_owned()),
        },
        "message-roles" => match parse_setting_bool(value) {
            Some(enabled) => match preferences.set_message_roles(enabled) {
                Ok(()) => {
                    *message_roles = enabled;
                    SlashOutcome::Status(format!("message-roles={enabled}"))
                }
                Err(err) => SlashOutcome::Status(format!("保存消息角色标记失败：{err}")),
            },
            None => SlashOutcome::Status("布尔设置使用 on 或 off".to_owned()),
        },
        "provider" => {
            *provider = value.to_owned();
            SlashOutcome::Status(format!("provider={provider}"))
        }
        "model" => {
            *model = value.to_owned();
            SlashOutcome::Status(format!("model={model}"))
        }
        _ => SlashOutcome::Status(format!("未知设置：{key}")),
    }
}

pub(super) fn parse_setting_bool(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "yes" | "是" | "开启" => Some(true),
        "off" | "false" | "0" | "no" | "否" | "关闭" => Some(false),
        _ => None,
    }
}

pub(super) fn settings_text(
    message_roles: bool,
    reduce_motion: bool,
    permission_mode: PermissionMode,
    hide_tools: bool,
    model: &str,
    provider: &str,
) -> String {
    format!(
        "当前设置\ntheme={}\nscheme={}\npermission={permission_mode}\nhide-tools={hide_tools}\nmessage-roles={message_roles}\nreduce-motion={reduce_motion}\nprovider={}\nmodel={}\n\n修改示例：/settings theme=indigo、/settings permission=acceptEdits",
        theme::palette().as_str(),
        theme::scheme().as_str(),
        if provider.is_empty() {
            "(默认)"
        } else {
            provider
        },
        if model.is_empty() { "(默认)" } else { model },
    )
}
