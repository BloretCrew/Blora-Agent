// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Settings dialog and command operations.

use super::*;

use std::sync::atomic::{AtomicBool, Ordering};

static FOCUS_MODE: AtomicBool = AtomicBool::new(false);
static USER_MESSAGE_TINT: AtomicBool = AtomicBool::new(true);
static MARKDOWN_BLOCK_SPACING: AtomicBool = AtomicBool::new(true);
static HIDE_EMPTY_SESSIONS: AtomicBool = AtomicBool::new(true);
static INFO_PANEL_BARS: AtomicBool = AtomicBool::new(true);

pub(crate) const SETTINGS_PAGE_COUNT: usize = 4;
pub(crate) const SETTINGS_DAEMON_PAGE: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DaemonAction {
    Refresh,
    Restart,
    Stop { stop_running: bool },
}

pub(crate) fn focus_mode() -> bool {
    FOCUS_MODE.load(Ordering::Relaxed)
}

pub(crate) fn user_message_tint() -> bool {
    USER_MESSAGE_TINT.load(Ordering::Relaxed)
}

pub(crate) fn markdown_block_spacing() -> bool {
    MARKDOWN_BLOCK_SPACING.load(Ordering::Relaxed)
}

pub(crate) fn hide_empty_sessions() -> bool {
    HIDE_EMPTY_SESSIONS.load(Ordering::Relaxed)
}

pub(crate) fn info_panel_bars() -> bool {
    INFO_PANEL_BARS.load(Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InputAction {
    Move(bool),
    NextPage,
    SelectPage(usize),
    Adjust(bool),
    SelectRow(usize),
    Confirm,
    Cancel,
}

pub(super) fn open_from_pointer(
    hit: Option<&view::Hit>,
    stack: &mut crate::dialogs::DialogStack,
    dialog: &mut Option<view::SettingsDialog>,
) -> bool {
    if !matches!(hit, Some(view::Hit::SidebarSettings)) {
        return false;
    }
    *dialog = Some(view::SettingsDialog::new(0));
    stack.activate(crate::dialogs::DialogId::Settings);
    true
}

pub(super) enum InputOutcome {
    Stay,
    Close,
    Saved,
    OpenOnboarding,
    Adjust { increase: bool },
    Daemon(DaemonAction),
}

impl InputAction {
    pub(super) fn key(key: KeyCode) -> Option<Self> {
        Some(match key {
            KeyCode::Up | KeyCode::Down => Self::Move(key == KeyCode::Down),
            KeyCode::Tab => Self::NextPage,
            KeyCode::Left | KeyCode::Right => Self::Adjust(key == KeyCode::Right),
            KeyCode::Enter => Self::Confirm,
            KeyCode::Esc => Self::Cancel,
            _ => return None,
        })
    }

    pub(super) fn hit(hit: Option<&view::Hit>) -> Option<Self> {
        Some(match hit? {
            view::Hit::SettingsTab(index) => Self::SelectPage(*index),
            view::Hit::SettingsRow(index) => Self::SelectRow(*index),
            _ => return None,
        })
    }

    fn apply(self, dialog: &mut view::SettingsDialog) -> InputOutcome {
        if dialog.page == SETTINGS_DAEMON_PAGE {
            return self.apply_daemon(dialog);
        }
        let onboarding_row = |row| dialog.page == 0 && row == 4;
        match self {
            Self::Move(down) => dialog.move_selection(down, settings_page_len(dialog.page)),
            Self::NextPage => dialog.next_page(SETTINGS_PAGE_COUNT),
            Self::SelectPage(page) => dialog.select_page(page, SETTINGS_PAGE_COUNT),
            Self::Adjust(_) | Self::Confirm if onboarding_row(dialog.selected) => {
                return InputOutcome::OpenOnboarding;
            }
            Self::SelectRow(row) if onboarding_row(row) => return InputOutcome::OpenOnboarding,
            Self::SelectRow(row) => {
                dialog.select_row(row, settings_page_len(dialog.page));
                return InputOutcome::Adjust { increase: true };
            }
            Self::Adjust(increase) => return InputOutcome::Adjust { increase },
            Self::Confirm => return InputOutcome::Saved,
            Self::Cancel => return InputOutcome::Close,
        }
        InputOutcome::Stay
    }

    fn apply_daemon(self, dialog: &mut view::SettingsDialog) -> InputOutcome {
        let count = settings_page_len(SETTINGS_DAEMON_PAGE);
        match self {
            Self::Move(down) => {
                dialog.daemon_confirm = None;
                dialog.move_selection(down, count);
                InputOutcome::Stay
            }
            Self::NextPage => {
                dialog.daemon_confirm = None;
                dialog.next_page(SETTINGS_PAGE_COUNT);
                InputOutcome::Stay
            }
            Self::SelectPage(page) => {
                dialog.daemon_confirm = None;
                dialog.select_page(page, SETTINGS_PAGE_COUNT);
                InputOutcome::Stay
            }
            Self::SelectRow(row) => {
                let armed = dialog.daemon_confirm == Some(row);
                dialog.daemon_confirm = None;
                dialog.select_row(row, count);
                if !dialog.daemon.available || dialog.daemon.loading {
                    return InputOutcome::Stay;
                }
                match row {
                    5 => InputOutcome::Daemon(DaemonAction::Refresh),
                    6..=8 if armed => InputOutcome::Daemon(daemon_action_for_row(row)),
                    6..=8 => {
                        dialog.daemon_confirm = Some(row);
                        InputOutcome::Stay
                    }
                    _ => InputOutcome::Stay,
                }
            }
            Self::Adjust(_) => InputOutcome::Stay,
            Self::Confirm if dialog.daemon.available && !dialog.daemon.loading => {
                let row = dialog.selected;
                match row {
                    5 => InputOutcome::Daemon(DaemonAction::Refresh),
                    6..=8 => confirm_daemon_action(dialog, row, daemon_action_for_row(row)),
                    _ => InputOutcome::Stay,
                }
            }
            Self::Cancel => {
                if dialog.daemon_confirm.take().is_some() {
                    InputOutcome::Stay
                } else {
                    InputOutcome::Close
                }
            }
            Self::Confirm => InputOutcome::Stay,
        }
    }
}

fn daemon_action_for_row(row: usize) -> DaemonAction {
    match row {
        6 => DaemonAction::Restart,
        8 => DaemonAction::Stop { stop_running: true },
        _ => DaemonAction::Stop {
            stop_running: false,
        },
    }
}

fn confirm_daemon_action(
    dialog: &mut view::SettingsDialog,
    row: usize,
    action: DaemonAction,
) -> InputOutcome {
    if dialog.daemon_confirm == Some(row) {
        dialog.daemon_confirm = None;
        InputOutcome::Daemon(action)
    } else {
        dialog.daemon_confirm = Some(row);
        InputOutcome::Stay
    }
}

pub(super) struct Values<'a> {
    pub reduce_motion: &'a mut bool,
    pub message_roles: &'a mut bool,
    pub permission: &'a mut PermissionMode,
    pub hide_tools: &'a mut bool,
    pub model: &'a mut String,
    pub provider: &'a mut String,
    pub sidebar: &'a mut crate::view::SidebarState,
}

pub(super) fn handle_input(
    action: InputAction,
    slot: &mut Option<view::SettingsDialog>,
    preferences: &dyn display_preferences::DisplayPreferencesBackend,
    values: Values<'_>,
    status: &mut String,
    daemon_action: &mut Option<DaemonAction>,
) -> bool {
    let Some(dialog) = slot.as_mut() else {
        return false;
    };
    match action.apply(dialog) {
        InputOutcome::Stay => {}
        InputOutcome::Close => *slot = None,
        InputOutcome::Saved => {
            *slot = None;
            *status = "设置已保存".to_owned();
        }
        InputOutcome::OpenOnboarding => return true,
        InputOutcome::Daemon(action) => *daemon_action = Some(action),
        InputOutcome::Adjust { increase } => {
            if let Err(error) = apply_settings_row(
                preferences,
                values.reduce_motion,
                values.message_roles,
                dialog.page,
                dialog.selected,
                increase,
                values.permission,
                values.hide_tools,
                values.model,
                values.provider,
                values.sidebar,
            ) {
                *status = format!("保存设置失败：{error}");
            }
        }
    }
    false
}

pub(super) fn dispatch_input(
    action: InputAction,
    top: Option<crate::dialogs::DialogId>,
    slot: &mut Option<view::SettingsDialog>,
    stack: &mut crate::dialogs::DialogStack,
    onboarding: &mut Option<crate::onboarding::Onboarding>,
    preferences: &dyn display_preferences::DisplayPreferencesBackend,
    values: Values<'_>,
    status: &mut String,
) -> bool {
    let mut daemon_action = None;
    dispatch_input_with(
        action,
        top,
        slot,
        stack,
        onboarding,
        preferences,
        values,
        status,
        &mut daemon_action,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn dispatch_input_with(
    action: InputAction,
    top: Option<crate::dialogs::DialogId>,
    slot: &mut Option<view::SettingsDialog>,
    stack: &mut crate::dialogs::DialogStack,
    onboarding: &mut Option<crate::onboarding::Onboarding>,
    preferences: &dyn display_preferences::DisplayPreferencesBackend,
    values: Values<'_>,
    status: &mut String,
    daemon_action: &mut Option<DaemonAction>,
) -> bool {
    if top != Some(crate::dialogs::DialogId::Settings) || slot.is_none() {
        return false;
    }
    if handle_input(action, slot, preferences, values, status, daemon_action) {
        stack.activate(crate::dialogs::DialogId::Onboarding);
        *onboarding = Some(crate::onboarding::Onboarding::new(false));
    }
    true
}

pub(super) fn dispatch_pointer(
    hit: Option<&view::Hit>,
    top: Option<crate::dialogs::DialogId>,
    slot: &mut Option<view::SettingsDialog>,
    stack: &mut crate::dialogs::DialogStack,
    onboarding: &mut Option<crate::onboarding::Onboarding>,
    preferences: &dyn display_preferences::DisplayPreferencesBackend,
    values: Values<'_>,
    status: &mut String,
) -> bool {
    let mut daemon_action = None;
    dispatch_pointer_with(
        hit,
        top,
        slot,
        stack,
        onboarding,
        preferences,
        values,
        status,
        &mut daemon_action,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn dispatch_pointer_with(
    hit: Option<&view::Hit>,
    top: Option<crate::dialogs::DialogId>,
    slot: &mut Option<view::SettingsDialog>,
    stack: &mut crate::dialogs::DialogStack,
    onboarding: &mut Option<crate::onboarding::Onboarding>,
    preferences: &dyn display_preferences::DisplayPreferencesBackend,
    values: Values<'_>,
    status: &mut String,
    daemon_action: &mut Option<DaemonAction>,
) -> bool {
    let Some(action) = InputAction::hit(hit) else {
        return false;
    };
    dispatch_input_with(
        action,
        top,
        slot,
        stack,
        onboarding,
        preferences,
        values,
        status,
        daemon_action,
    )
}

pub(crate) fn settings_page_len(page: usize) -> usize {
    match page {
        0 => 5,
        1 => 12,
        SETTINGS_DAEMON_PAGE => 9,
        _ => 4,
    }
}

#[cfg(test)]
mod input_tests {
    use super::*;

    #[test]
    fn sidebar_pointer_open_commits_settings_and_stack_atomically() {
        let mut stack = crate::dialogs::DialogStack::default();
        let mut dialog = None;
        assert!(!open_from_pointer(
            Some(&view::Hit::ProviderTarget),
            &mut stack,
            &mut dialog,
        ));
        assert!(dialog.is_none());
        assert_eq!(stack.top(), None);
        assert!(open_from_pointer(
            Some(&view::Hit::SidebarSettings),
            &mut stack,
            &mut dialog,
        ));
        assert_eq!(stack.top(), Some(crate::dialogs::DialogId::Settings));
        assert_eq!(dialog.unwrap().selected, 0);
    }

    #[test]
    fn onboarding_activation_does_not_change_settings_selection() {
        let mut dialog = view::SettingsDialog {
            selected: 1,
            ..view::SettingsDialog::new(0)
        };
        let action = InputAction::hit(Some(&view::Hit::SettingsRow(4))).unwrap();
        assert!(matches!(
            action.apply(&mut dialog),
            InputOutcome::OpenOnboarding
        ));
        assert_eq!(dialog.selected, 1);
        InputAction::SelectRow(3).apply(&mut dialog);
        assert_eq!(dialog.selected, 3);
        InputAction::Move(true).apply(&mut dialog);
        assert!(matches!(
            InputAction::Confirm.apply(&mut dialog),
            InputOutcome::OpenOnboarding
        ));
        assert!(matches!(
            InputAction::Adjust(false).apply(&mut dialog),
            InputOutcome::OpenOnboarding
        ));
        InputAction::NextPage.apply(&mut dialog);
        assert_eq!((dialog.page, dialog.selected), (1, 0));
        assert!(matches!(
            InputAction::Confirm.apply(&mut dialog),
            InputOutcome::Saved
        ));
    }

    #[test]
    fn settings_dispatch_gates_modal_and_commits_onboarding_transition() {
        let runtime =
            blora_runtime::Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let mut settings = Some(view::SettingsDialog::new(0));
        let mut stack = crate::dialogs::DialogStack::default();
        stack.activate(crate::dialogs::DialogId::Settings);
        let mut onboarding = None;
        let mut status = String::new();
        let mut reduce_motion = false;
        let mut message_roles = true;
        let mut permission = PermissionMode::Ask;
        let mut hide_tools = false;
        let mut model = String::new();
        let mut provider = String::new();
        assert!(!dispatch_input(
            InputAction::SelectRow(4),
            Some(crate::dialogs::DialogId::Git),
            &mut settings,
            &mut stack,
            &mut onboarding,
            &runtime,
            Values {
                reduce_motion: &mut reduce_motion,
                message_roles: &mut message_roles,
                permission: &mut permission,
                hide_tools: &mut hide_tools,
                model: &mut model,
                provider: &mut provider,
                sidebar: &mut crate::view::SidebarState::default(),
            },
            &mut status,
        ));
        assert!(onboarding.is_none());
        assert!(dispatch_input(
            InputAction::SelectRow(4),
            Some(crate::dialogs::DialogId::Settings),
            &mut settings,
            &mut stack,
            &mut onboarding,
            &runtime,
            Values {
                reduce_motion: &mut reduce_motion,
                message_roles: &mut message_roles,
                permission: &mut permission,
                hide_tools: &mut hide_tools,
                model: &mut model,
                provider: &mut provider,
                sidebar: &mut crate::view::SidebarState::default(),
            },
            &mut status,
        ));
        assert_eq!(stack.top(), Some(crate::dialogs::DialogId::Onboarding));
        assert!(onboarding.is_some());
        assert_eq!(settings.as_ref().unwrap().selected, 0);
    }

    #[test]
    fn daemon_stop_requires_a_second_enter_and_escape_cancels_it() {
        let mut dialog = view::SettingsDialog::with_daemon(3, "127.0.0.1:8787".to_owned());
        dialog.selected = 7;
        assert!(matches!(
            InputAction::Confirm.apply(&mut dialog),
            InputOutcome::Stay
        ));
        assert_eq!(dialog.daemon_confirm, Some(7));
        assert!(matches!(
            InputAction::Cancel.apply(&mut dialog),
            InputOutcome::Stay
        ));
        assert_eq!(dialog.daemon_confirm, None);
        assert!(matches!(
            InputAction::Cancel.apply(&mut dialog),
            InputOutcome::Close
        ));
        InputAction::Confirm.apply(&mut dialog);
        assert!(matches!(
            InputAction::Confirm.apply(&mut dialog),
            InputOutcome::Daemon(DaemonAction::Stop {
                stop_running: false
            })
        ));
        assert_eq!(dialog.daemon_confirm, None);
    }

    #[test]
    fn daemon_actions_are_ignored_when_the_tui_has_no_client() {
        let mut dialog = view::SettingsDialog::new(SETTINGS_DAEMON_PAGE);
        dialog.selected = 7;
        assert!(matches!(
            InputAction::Confirm.apply(&mut dialog),
            InputOutcome::Stay
        ));
        assert_eq!(dialog.daemon_confirm, None);
    }

    #[test]
    fn daemon_page_refresh_and_restart_dispatch_actions() {
        let mut dialog = view::SettingsDialog::with_daemon(SETTINGS_DAEMON_PAGE, "x".to_owned());
        dialog.selected = 5;
        assert!(matches!(
            InputAction::Confirm.apply(&mut dialog),
            InputOutcome::Daemon(DaemonAction::Refresh)
        ));
        dialog.selected = 6;
        InputAction::Confirm.apply(&mut dialog);
        assert!(matches!(
            InputAction::Confirm.apply(&mut dialog),
            InputOutcome::Daemon(DaemonAction::Restart)
        ));
        assert_eq!(settings_page_len(SETTINGS_DAEMON_PAGE), 9);
    }

    #[test]
    fn moving_selection_clears_pending_daemon_confirmation() {
        let mut dialog = view::SettingsDialog::with_daemon(SETTINGS_DAEMON_PAGE, "x".to_owned());
        dialog.selected = 8;
        InputAction::Confirm.apply(&mut dialog);
        assert_eq!(dialog.daemon_confirm, Some(8));
        InputAction::Move(false).apply(&mut dialog);
        assert_eq!(dialog.daemon_confirm, None);
        assert_eq!(dialog.selected, 7);
    }
}

#[allow(clippy::too_many_arguments)]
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
    sidebar: &mut crate::view::SidebarState,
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
        (1, 5) => {
            let next = !focus_mode();
            FOCUS_MODE.store(next, Ordering::Relaxed);
        }
        (1, 6) => {
            let next = !user_message_tint();
            USER_MESSAGE_TINT.store(next, Ordering::Relaxed);
        }
        (1, 7) => {
            let next = !markdown_block_spacing();
            MARKDOWN_BLOCK_SPACING.store(next, Ordering::Relaxed);
        }
        (1, 8) => {
            let next = !hide_empty_sessions();
            HIDE_EMPTY_SESSIONS.store(next, Ordering::Relaxed);
        }
        (1, 9) => {
            let next = !info_panel_bars();
            INFO_PANEL_BARS.store(next, Ordering::Relaxed);
        }
        (1, 10) => {
            let next = if increase {
                sidebar.mode.cycle()
            } else {
                match sidebar.mode {
                    crate::session_groups::SidebarMode::Status => {
                        crate::session_groups::SidebarMode::Tabs
                    }
                    crate::session_groups::SidebarMode::Projects => {
                        crate::session_groups::SidebarMode::Status
                    }
                    crate::session_groups::SidebarMode::Tabs => {
                        crate::session_groups::SidebarMode::Projects
                    }
                }
            };
            sidebar.mode = next;
            sidebar.sessions = 0;
            preferences
                .set_sidebar_mode(next.as_str())
                .map_err(blora_types::BloraError::Other)?;
        }
        (1, 11) => {
            let next = match sidebar.attention_scope {
                crate::session_groups::AttentionScope::All => {
                    crate::session_groups::AttentionScope::CurrentProject
                }
                crate::session_groups::AttentionScope::CurrentProject => {
                    crate::session_groups::AttentionScope::All
                }
            };
            sidebar.attention_scope = next;
            preferences
                .set_sidebar_attention_scope(next.as_str())
                .map_err(blora_types::BloraError::Other)?;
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
    sidebar: &mut crate::view::SidebarState,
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
        "sidebar" | "sidebar-mode" => {
            let mode = crate::session_groups::SidebarMode::parse(value);
            sidebar.mode = mode;
            sidebar.sessions = 0;
            match preferences.set_sidebar_mode(mode.as_str()) {
                Ok(()) => SlashOutcome::Status(format!("sidebar={}", mode.as_str())),
                Err(err) => SlashOutcome::Status(format!("保存侧边栏视图失败：{err}")),
            }
        }
        "attention-scope" | "attention" => {
            let scope = match value.to_ascii_lowercase().as_str() {
                "all" | "项目" | "跨项目" => crate::session_groups::AttentionScope::All,
                "project" | "current-project" | "当前项目" => {
                    crate::session_groups::AttentionScope::CurrentProject
                }
                _ => {
                    return SlashOutcome::Status(
                        "用法：/settings attention-scope=all|project".to_owned(),
                    );
                }
            };
            sidebar.attention_scope = scope;
            match preferences.set_sidebar_attention_scope(scope.as_str()) {
                Ok(()) => SlashOutcome::Status(format!("attention-scope={}", scope.as_str())),
                Err(err) => SlashOutcome::Status(format!("保存待处理范围失败：{err}")),
            }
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

#[cfg(test)]
mod appearance_settings_tests {
    use super::*;

    #[test]
    fn appearance_toggles_flip_ui_preferences() {
        let runtime =
            blora_runtime::Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let initial_focus = focus_mode();
        let initial_tint = user_message_tint();
        let initial_spacing = markdown_block_spacing();
        let initial_hide = hide_empty_sessions();
        let initial_bars = info_panel_bars();

        for (row, expected) in [
            (5, !initial_focus),
            (6, !initial_tint),
            (7, !initial_spacing),
            (8, !initial_hide),
            (9, !initial_bars),
        ] {
            apply_settings_row(
                &runtime,
                &mut false,
                &mut true,
                1,
                row,
                true,
                &mut PermissionMode::Ask,
                &mut false,
                &mut String::new(),
                &mut String::new(),
                &mut crate::view::SidebarState::default(),
            )
            .unwrap();
            let actual = match row {
                5 => focus_mode(),
                6 => user_message_tint(),
                7 => markdown_block_spacing(),
                8 => hide_empty_sessions(),
                9 => info_panel_bars(),
                _ => unreachable!(),
            };
            assert_eq!(actual, expected, "row {row}");
        }

        // Restore defaults so parallel tests see the standard state.
        FOCUS_MODE.store(initial_focus, Ordering::Relaxed);
        USER_MESSAGE_TINT.store(initial_tint, Ordering::Relaxed);
        MARKDOWN_BLOCK_SPACING.store(initial_spacing, Ordering::Relaxed);
        HIDE_EMPTY_SESSIONS.store(initial_hide, Ordering::Relaxed);
        INFO_PANEL_BARS.store(initial_bars, Ordering::Relaxed);
    }

    #[test]
    fn sidebar_rows_cycle_view_and_attention_scope_and_persist() {
        let runtime =
            blora_runtime::Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let mut sidebar = crate::view::SidebarState::default();
        apply_settings_row(
            &runtime,
            &mut false,
            &mut true,
            1,
            10,
            true,
            &mut PermissionMode::Ask,
            &mut false,
            &mut String::new(),
            &mut String::new(),
            &mut sidebar,
        )
        .unwrap();
        assert_eq!(sidebar.mode, crate::session_groups::SidebarMode::Projects);
        assert_eq!(
            blora_runtime::Runtime::tui_sidebar_mode(&runtime).unwrap(),
            "projects"
        );
        apply_settings_row(
            &runtime,
            &mut false,
            &mut true,
            1,
            11,
            true,
            &mut PermissionMode::Ask,
            &mut false,
            &mut String::new(),
            &mut String::new(),
            &mut sidebar,
        )
        .unwrap();
        assert_eq!(
            sidebar.attention_scope,
            crate::session_groups::AttentionScope::CurrentProject
        );
        assert_eq!(
            blora_runtime::Runtime::tui_sidebar_attention_scope(&runtime).unwrap(),
            "current-project"
        );
    }
}
