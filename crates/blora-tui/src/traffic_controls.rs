// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Traffic-light controls for stacked TUI dialogs.

use super::*;

pub(super) fn handle_traffic_light(
    top: Option<DialogId>,
    hit: Option<view::Hit>,
    folder_picker: &mut Option<view::FolderPicker>,
    settings_dialog: &mut Option<view::SettingsDialog>,
    project_picker: &mut Option<view::ProjectPicker>,
    session_picker: &mut Option<view::SessionPicker>,
    mode_menu: &mut Option<view::ModeMenu>,
    tool_dialog: &mut Option<view::ToolDialog>,
    tool_detail_dialog: &mut Option<view::ToolDetailDialog>,
    git_dialog: &mut Option<view::GitDialog>,
    theme_dialog: &mut Option<view::ThemeDialog>,
    add_provider_dialog: &mut Option<view::AddProviderDialog>,
    provider_dialog: &mut Option<view::ProviderDialog>,
    context_dialog: &mut Option<view::ContextDialog>,
    passport_dialog: &mut Option<view::PassportDialog>,
    passport_browser_opened: &mut bool,
    passport_url: Option<&str>,
    cancel: &mut CancelToken,
    status: &mut String,
) {
    macro_rules! control {
        ($dialog:expr) => {
            match hit {
                Some(view::Hit::TrafficClose) => {
                    *$dialog = None;
                }
                Some(view::Hit::TrafficMinimize) => {
                    if let Some(dialog) = $dialog.as_mut() {
                        dialog.minimized = true;
                        dialog.fullscreen = false;
                    }
                }
                Some(view::Hit::TrafficOpenBrowser) => {
                    if let Some(dialog) = $dialog.as_mut() {
                        if dialog.minimized {
                            dialog.minimized = false;
                        } else {
                            dialog.fullscreen = !dialog.fullscreen;
                        }
                    }
                }
                _ => {}
            }
        };
    }
    match top {
        Some(DialogId::Project) => control!(project_picker),
        Some(DialogId::Folder) => control!(folder_picker),
        Some(DialogId::Session) => control!(session_picker),
        Some(DialogId::Mode) => control!(mode_menu),
        Some(DialogId::Git) => control!(git_dialog),
        Some(DialogId::ToolDetail) => control!(tool_detail_dialog),
        Some(DialogId::Tool) => control!(tool_dialog),
        Some(DialogId::AddProvider) => control!(add_provider_dialog),
        Some(DialogId::Provider) => control!(provider_dialog),
        Some(DialogId::Context) => control!(context_dialog),
        Some(DialogId::Settings) => control!(settings_dialog),
        Some(DialogId::Theme) => {
            if matches!(hit, Some(view::Hit::TrafficClose)) {
                if let Some(dialog) = theme_dialog.take() {
                    cancel_theme_dialog(&dialog);
                }
            } else {
                control!(theme_dialog);
            }
        }
        Some(DialogId::Passport) => match hit {
            Some(view::Hit::TrafficClose) => {
                *passport_dialog = None;
            }
            Some(view::Hit::TrafficOpenBrowser) => {
                if let Some(url) = passport_url {
                    blora_runtime::open_url(url);
                    *passport_browser_opened = true;
                    if let Some(dialog) = passport_dialog.as_mut() {
                        dialog.opened_browser = true;
                    }
                    *status = format!("已打开 {url}");
                }
            }
            _ => {}
        },
        None if matches!(hit, Some(view::Hit::TrafficClose)) => cancel.cancel(),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialogs::{DialogId, DialogStack};

    #[test]
    fn harness_window_isolates_hits_and_switches_while_idle_only() {
        let top = Some(DialogId::Harness);
        assert!(dialog_accepts_hit(top, Some(&view::Hit::HarnessRow(1))));
        for hit in [
            view::Hit::Composer,
            view::Hit::Harness,
            view::Hit::ProviderTarget,
            view::Hit::ToggleApprove,
            view::Hit::Hint(view::HintAction::Send),
        ] {
            assert!(!dialog_accepts_hit(top, Some(&hit)));
        }
        let mut input = "draft".to_owned();
        let mut preview = None;
        paste_into_dialog(
            top,
            "ignored",
            &mut None,
            &mut None,
            &mut input,
            &mut preview,
        );
        assert_eq!(input, "draft");
        assert!(preview.is_none());
        let runtime = Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let status = change_harness(&runtime, None, blora_types::HarnessKind::Blora, true);
        assert_eq!(
            status,
            i18n::tr(
                "harness.running",
                "前台运行中不能切换执行内核，请先取消或等待完成"
            )
        );
        let mut stack = DialogStack::default();
        stack.activate(DialogId::Settings);
        stack.activate(DialogId::Harness);
        stack.sync(&[DialogId::Settings, DialogId::Harness]);
        assert_eq!(stack.top(), top);
        stack.sync(&[DialogId::Settings]);
        assert_eq!(stack.top(), Some(DialogId::Settings));
    }

    #[test]
    fn legacy_commands_and_settings_update_the_canonical_mode() {
        let runtime = Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        for (command, expected) in [
            ("/yes on", PermissionMode::Yolo),
            ("/yes off", PermissionMode::Ask),
            ("/yes", PermissionMode::Yolo),
            ("/no", PermissionMode::Ask),
            ("/settings auto-approve=on", PermissionMode::Yolo),
            ("/settings auto-approve=off", PermissionMode::Ask),
            ("/settings permission=acceptEdits", PermissionMode::AutoEdit),
            ("/settings permission=plan", PermissionMode::Plan),
            (
                "/settings permission=bypassPermissions",
                PermissionMode::Yolo,
            ),
        ] {
            let mut mode = PermissionMode::AutoEdit;
            let mut reduce_motion = false;
            let mut message_roles = true;
            let outcome = slash(
                &runtime,
                &runtime,
                &runtime,
                &runtime,
                &mut reduce_motion,
                &mut message_roles,
                command,
                &SessionId::generate(),
                &mut mode,
                &mut Vec::new(),
                &mut 0,
                Path::new("."),
                &CancelToken::new(),
                &mut None,
                &mut false,
                &mut String::new(),
                &mut String::new(),
            );
            assert!(matches!(outcome, SlashOutcome::Status(_)));
            assert_eq!(mode, expected, "{command}");
            let requires_confirmation =
                guard_bypass_transition(&mut mode, PermissionMode::AutoEdit);
            assert_eq!(
                requires_confirmation,
                expected == PermissionMode::Yolo,
                "{command}"
            );
            if requires_confirmation {
                assert_eq!(mode, PermissionMode::AutoEdit, "{command}");
            }
        }
        for initial in PermissionMode::ALL {
            let mut mode = initial;
            apply_settings_row(
                &runtime,
                &mut false,
                &mut true,
                0,
                0,
                false,
                &mut mode,
                &mut false,
                &mut String::new(),
                &mut String::new(),
            )
            .unwrap();
            assert_eq!(
                mode,
                match initial {
                    PermissionMode::Ask => PermissionMode::Plan,
                    PermissionMode::AutoEdit => PermissionMode::Ask,
                    _ => PermissionMode::AutoEdit,
                }
            );
        }
    }

    #[test]
    fn bypass_requests_restore_previous_mode_until_confirmed() {
        for initial in [
            PermissionMode::Ask,
            PermissionMode::AutoEdit,
            PermissionMode::Plan,
        ] {
            let mut requested = PermissionMode::Yolo;
            assert!(guard_bypass_transition(&mut requested, initial));
            assert_eq!(requested, initial);
        }
        let mut confirmed = PermissionMode::Yolo;
        assert!(!guard_bypass_transition(
            &mut confirmed,
            PermissionMode::Yolo
        ));
    }

    #[test]
    fn all_foreground_run_options_keep_explicit_permission() {
        for mode in PermissionMode::ALL {
            let options = tui_run_options(mode, "model", "mock", None);
            assert_eq!(options.permission, Some(mode));
            assert_eq!(options.permission_mode(), mode);
            assert_eq!(options.auto_approve, mode == PermissionMode::Yolo);
            assert!(options.interactive);
        }
    }

    #[test]
    fn legacy_switches_map_only_to_ask_and_yolo() {
        assert_eq!(legacy_permission(false), PermissionMode::Ask);
        assert_eq!(legacy_permission(true), PermissionMode::Yolo);
        for mode in PermissionMode::ALL {
            assert_eq!(
                legacy_permission(mode.auto_approve()),
                if mode == PermissionMode::Yolo {
                    PermissionMode::Yolo
                } else {
                    PermissionMode::Ask
                }
            );
        }
    }

    #[test]
    fn permission_window_isolates_background_hits_and_paste() {
        let top = Some(DialogId::Permission);
        assert!(dialog_accepts_hit(top, Some(&view::Hit::PermissionRow(2))));
        assert!(dialog_accepts_hit(top, Some(&view::Hit::TrafficClose)));
        for hit in [
            view::Hit::ToggleApprove,
            view::Hit::Composer,
            view::Hit::Allow,
            view::Hit::SettingsRow(0),
            view::Hit::ProviderRow(0),
        ] {
            assert!(!dialog_accepts_hit(top, Some(&hit)));
        }
        let mut input = "draft".to_owned();
        let mut preview = None;
        paste_into_dialog(top, "paste", &mut None, &mut None, &mut input, &mut preview);
        assert_eq!(input, "draft");
        assert!(preview.is_none());
        let mut stack = DialogStack::default();
        stack.activate(DialogId::Settings);
        stack.activate(DialogId::Permission);
        stack.sync(&[DialogId::Settings, DialogId::Permission]);
        assert_eq!(stack.top(), top);
        stack.sync(&[DialogId::Settings]);
        assert_eq!(stack.top(), Some(DialogId::Settings));
    }
}
