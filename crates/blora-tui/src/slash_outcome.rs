// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Apply slash outcomes and manage execution-harness commands.

use super::*;

pub(super) enum SlashOutcome {
    Status(String),
    Panel {
        status: String,
        body: String,
    },
    Login,
    Onboarding,
    /// Open the model-provider switch dialog.
    ProviderDialog,
    /// Open the color-scheme picker.
    ThemeDialog,
    /// Open the settings dialog.
    SettingsDialog,
    LoggedOut(String),
    Quit,
}

pub(super) fn panel(status: impl Into<String>, body: impl Into<String>) -> SlashOutcome {
    SlashOutcome::Panel {
        status: status.into(),
        body: clipboard::clip_text(&body.into(), 40),
    }
}

pub(super) fn guard_bypass_transition(
    mode: &mut PermissionMode,
    confirmed: PermissionMode,
) -> bool {
    if *mode == PermissionMode::Yolo && confirmed != PermissionMode::Yolo {
        *mode = confirmed;
        true
    } else {
        false
    }
}

pub(super) fn apply_slash(
    dialog_stack: &mut DialogStack,
    settings_dialog: &mut Option<view::SettingsDialog>,
    outcome: SlashOutcome,
    cancel: &CancelToken,
    notice: &mut Option<String>,
    status: &mut String,
    provider_dialog: &mut Option<view::ProviderDialog>,
    provider_override: &str,
    model_override: &str,
    logged_in: bool,
    theme_dialog: &mut Option<view::ThemeDialog>,
    passport_user_token: &mut Option<String>,
    passport_username: &mut String,
    passport_needs_login: &mut bool,
    onboarding: &mut Option<onboarding::Onboarding>,
) -> bool {
    match outcome {
        SlashOutcome::Quit => {
            cancel.cancel();
            true
        }
        SlashOutcome::Status(text) => {
            *notice = None;
            *status = text;
            false
        }
        SlashOutcome::Panel { status: text, body } => {
            *status = text;
            *notice = Some(body);
            false
        }
        SlashOutcome::Login => {
            dialog_stack.activate(DialogId::Onboarding);
            *onboarding = Some(onboarding::Onboarding::new(true));
            false
        }
        SlashOutcome::Onboarding => {
            dialog_stack.activate(DialogId::Onboarding);
            *onboarding = Some(onboarding::Onboarding::new(false));
            false
        }
        SlashOutcome::ProviderDialog => {
            dialog_stack.activate(DialogId::Provider);
            *provider_dialog = Some(open_provider_dialog(
                provider_override,
                model_override,
                logged_in,
            ));
            false
        }
        SlashOutcome::ThemeDialog => {
            dialog_stack.activate(DialogId::Theme);
            *theme_dialog = Some(open_theme_dialog());
            false
        }
        SlashOutcome::SettingsDialog => {
            dialog_stack.activate(DialogId::Settings);
            *settings_dialog = Some(view::SettingsDialog {
                page: 0,
                selected: 0,
                fullscreen: false,
                minimized: false,
            });
            false
        }
        SlashOutcome::LoggedOut(text) => {
            *notice = None;
            *status = text;
            *passport_user_token = None;
            *passport_username = "you".to_owned();
            *passport_needs_login = true;
            false
        }
    }
}

pub(super) fn passport_display_name(user: &blora_storage::UserRecord) -> Option<String> {
    user.passport_nickname
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .or(user.passport_username.as_deref())
        .map(ToOwned::to_owned)
}

pub(super) fn change_harness(
    runtime: &Runtime,
    session: Option<&SessionId>,
    kind: blora_types::HarnessKind,
    running: bool,
) -> String {
    if running {
        return i18n::tr(
            "harness.running",
            "前台运行中不能切换执行内核，请先取消或等待完成",
        );
    }
    if blora_harness::detect(kind).is_none() {
        return i18n::tr("harness.missing", "未安装");
    }
    let Some(session) = session else {
        return i18n::tr("harness.no_session", "请先创建会话");
    };
    match runtime.set_session_harness(session, kind) {
        Ok(()) => format!(
            "{}: {}",
            i18n::tr("harness.title", "执行内核"),
            kind.display_name()
        ),
        Err(err) => err.to_string(),
    }
}

pub(super) fn steer_queued(kind: blora_types::HarnessKind) -> String {
    if kind == blora_types::HarnessKind::Blora {
        i18n::tr("harness.native_queue", "已排队插话，将在下一轮送达")
    } else {
        i18n::tr(
            "harness.external_queue",
            "已排队，将在当前外部请求结束后发送；不支持即时插话",
        )
    }
}

#[cfg(test)]
mod passport_login_tests {
    use super::passport_login_required;

    #[test]
    fn requires_login_for_default_passport_without_token() {
        assert!(passport_login_required("", None));
        assert!(passport_login_required("Bloret PassPort", None));
        assert!(!passport_login_required("", Some("token")));
    }

    #[test]
    fn only_usable_old_credentials_bypass_first_use() {
        let runtime =
            blora_runtime::Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let expiry = chrono::Utc::now() + chrono::Duration::hours(1);
        let user = runtime
            .upsert_passport_user("valid", None, None, None, Some("token"), None, Some(expiry))
            .unwrap();
        assert_eq!(
            super::usable_passport_token(&runtime, &user)
                .unwrap()
                .as_deref(),
            Some("token")
        );
        assert!(!super::onboarding::needs_onboarding(0, true));
        let expired = runtime
            .upsert_passport_user(
                "expired",
                None,
                None,
                None,
                Some("token"),
                None,
                Some(chrono::Utc::now() - chrono::Duration::hours(1)),
            )
            .unwrap();
        assert!(
            super::usable_passport_token(&runtime, &expired)
                .unwrap()
                .is_none()
        );
        assert!(super::onboarding::needs_onboarding(0, false));
    }

    #[test]
    fn allows_explicit_provider_without_passport_token() {
        assert!(!passport_login_required("crewrouter", None));
        assert!(!passport_login_required("mock", None));
    }
}
