// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Dialog hit filtering, question responses, and paste routing.

use super::*;

pub(super) fn refresh_context_activity<B: usage_backend::UsageActivityBackend + ?Sized>(
    backend: &B,
    dialog: &mut view::ContextDialog,
) {
    if let Ok(activity) = backend.usage_activity(100_000) {
        dialog.activity = activity;
    }
}

pub(super) fn dialog_accepts_hit(top: Option<DialogId>, hit: Option<&view::Hit>) -> bool {
    use view::Hit;
    if top.is_none() {
        return true;
    }
    if matches!(
        hit,
        Some(Hit::TrafficClose | Hit::TrafficMinimize | Hit::TrafficOpenBrowser)
    ) {
        return true;
    }
    matches!(
        (top, hit),
        (Some(DialogId::Project), Some(Hit::ProjectPickerRow(_)))
            | (
                Some(DialogId::Folder),
                Some(Hit::FolderPickerRow(_) | Hit::FolderPickerOpen)
            )
            | (Some(DialogId::Session), Some(Hit::SessionPickerRow(_)))
            | (Some(DialogId::Session), Some(Hit::SessionSearch))
            | (Some(DialogId::Mode), Some(Hit::ModeRow(_)))
            | (Some(DialogId::Permission), Some(Hit::PermissionRow(_)))
            | (Some(DialogId::Harness), Some(Hit::HarnessRow(_)))
            | (
                Some(DialogId::Git),
                Some(
                    Hit::GitTab(_)
                        | Hit::GitMessage
                        | Hit::GitGenerate
                        | Hit::GitPrimary
                        | Hit::GitFile(_)
                        | Hit::GitRow(_)
                        | Hit::GitAction(_)
                )
            )
            | (Some(DialogId::Tool), Some(Hit::ToolDetailRow(_)))
            | (
                Some(DialogId::Provider),
                Some(Hit::ProviderRow(_) | Hit::ProviderModelRow(_))
            )
            | (
                Some(DialogId::AddProvider),
                Some(Hit::AddProviderRow(_) | Hit::AddProviderFormat(_))
            )
            | (
                Some(DialogId::Theme),
                Some(Hit::ThemeRow(_) | Hit::ThemeTab(_))
            )
            | (
                Some(DialogId::Settings),
                Some(Hit::SettingsRow(_) | Hit::SettingsTab(_))
            )
            | (
                Some(DialogId::Context),
                Some(Hit::ContextTab(_) | Hit::ContextRange(_))
            )
            | (
                Some(DialogId::Question),
                Some(Hit::QuestionOption(_, _) | Hit::QuestionRow(_) | Hit::QuestionTab(_))
            )
    )
}

pub(super) fn answer_question(
    backend: &dyn session_actions::SessionInputBackend,
    session_id: Option<&SessionId>,
    request_id: &str,
    answer: Option<String>,
    status: &mut String,
) {
    let Some(id) = session_id else {
        *status = i18n::tr("harness.no_session", "请先创建会话");
        return;
    };
    *status = match backend.submit_answer(id.as_str(), request_id, answer.as_deref()) {
        Ok(()) => i18n::tr("question.sent", "已回答"),
        Err(err) => err,
    };
}

pub(super) fn paste_into_dialog(
    top: Option<DialogId>,
    text: &str,
    add_provider: &mut Option<view::AddProviderDialog>,
    git: &mut Option<view::GitDialog>,
    input: &mut String,
    preview: &mut Option<String>,
) {
    match top {
        None => {
            if text.is_empty() {
                paste_clipboard(input, preview);
            } else {
                insert_pasted_text(input, preview, text);
            }
        }
        Some(DialogId::Git) => {
            if let Some(dialog) = git.as_mut()
                && !dialog.minimized
                && dialog.editing_message
            {
                dialog.message.push_str(text.trim_end_matches(['\r', '\n']));
            }
        }
        Some(DialogId::AddProvider) => {
            if let Some(dialog) = add_provider.as_mut()
                && !dialog.minimized
                && matches!(
                    dialog.step,
                    view::AddProviderStep::Catalog
                        | view::AddProviderStep::CustomId
                        | view::AddProviderStep::CustomBase
                        | view::AddProviderStep::ApiKey
                )
            {
                add_step_buffer(dialog).push_str(text.trim_end_matches(['\r', '\n']));
                if dialog.step == view::AddProviderStep::Catalog {
                    dialog.clamp_catalog_selected();
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialogs::DialogId;

    #[test]
    fn model_commands_open_picker_and_preserve_explicit_override() {
        let runtime = Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let mut model = "existing-model".to_owned();
        let mut provider = "existing-provider".to_owned();
        for command in ["/model", "/m", "/provider", "/model chosen-model"] {
            let result = slash(
                &runtime,
                &runtime,
                &runtime,
                &runtime,
                &mut false,
                &mut true,
                command,
                &SessionId::generate(),
                &mut PermissionMode::Ask,
                &mut Vec::new(),
                &mut 0,
                Path::new("."),
                &CancelToken::new(),
                &mut None,
                &mut false,
                &mut model,
                &mut provider,
            );
            if command == "/model chosen-model" {
                assert!(
                    matches!(result, SlashOutcome::Status(ref text) if text.contains("chosen-model") && text.contains(&i18n::tr("harness.native_settings", "Blora 原生设置")))
                );
                assert_eq!(model, "chosen-model");
            } else {
                assert!(matches!(result, SlashOutcome::ProviderDialog));
                assert_eq!(model, "existing-model");
            }
            assert_eq!(provider, "existing-provider");
        }
    }

    #[test]
    fn modal_hits_do_not_reach_background_or_other_dialogs() {
        for id in [
            DialogId::Project,
            DialogId::Folder,
            DialogId::Session,
            DialogId::Mode,
            DialogId::Git,
            DialogId::ToolDetail,
            DialogId::Tool,
            DialogId::Passport,
            DialogId::AddProvider,
            DialogId::Theme,
            DialogId::Provider,
            DialogId::Context,
            DialogId::Settings,
            DialogId::Onboarding,
            DialogId::Question,
        ] {
            assert!(!dialog_accepts_hit(Some(id), Some(&view::Hit::Composer)));
            assert!(!dialog_accepts_hit(
                Some(id),
                Some(&view::Hit::SidebarSession(0))
            ));
            assert!(!dialog_accepts_hit(
                Some(id),
                Some(&view::Hit::SidebarSettings)
            ));
            assert!(!dialog_accepts_hit(Some(id), Some(&view::Hit::Allow)));
            assert!(!dialog_accepts_hit(Some(id), None));
            assert!(dialog_accepts_hit(Some(id), Some(&view::Hit::TrafficClose)));
        }
        assert!(dialog_accepts_hit(
            Some(DialogId::Provider),
            Some(&view::Hit::ProviderRow(0))
        ));
        assert!(dialog_accepts_hit(
            Some(DialogId::Question),
            Some(&view::Hit::QuestionOption(0, 1))
        ));
        assert!(dialog_accepts_hit(
            Some(DialogId::Question),
            Some(&view::Hit::QuestionRow(0))
        ));
        assert!(dialog_accepts_hit(
            Some(DialogId::Question),
            Some(&view::Hit::QuestionTab(1))
        ));
        assert!(!dialog_accepts_hit(
            Some(DialogId::Theme),
            Some(&view::Hit::ProviderRow(0))
        ));
    }

    #[test]
    fn traffic_controls_only_mutate_top_and_preserve_parent() {
        let mut folder = None;
        let mut settings = Some(view::SettingsDialog {
            page: 2,
            selected: 3,
            fullscreen: false,
            minimized: false,
        });
        let mut project = Some(view::ProjectPicker {
            selected: 4,
            fullscreen: false,
            minimized: false,
        });
        let mut session = None;
        let mut mode = None;
        let mut tool = None;
        let mut detail = None;
        let mut git = None;
        let mut theme = None;
        let mut add_provider = None;
        let mut provider = None;
        let mut context = None;
        let mut passport = None;
        let mut browser = false;
        let mut cancel = CancelToken::new();
        let mut status = String::new();
        for hit in [
            view::Hit::TrafficMinimize,
            view::Hit::TrafficOpenBrowser,
            view::Hit::TrafficOpenBrowser,
            view::Hit::TrafficClose,
        ] {
            handle_traffic_light(
                Some(DialogId::Settings),
                Some(hit.clone()),
                &mut folder,
                &mut settings,
                &mut project,
                &mut session,
                &mut mode,
                &mut tool,
                &mut detail,
                &mut git,
                &mut theme,
                &mut add_provider,
                &mut provider,
                &mut context,
                &mut passport,
                &mut browser,
                None,
                &mut cancel,
                &mut status,
            );
            let parent = project.as_ref().unwrap();
            assert_eq!(parent.selected, 4);
            assert!(!parent.minimized && !parent.fullscreen);
            match hit {
                view::Hit::TrafficMinimize => assert!(settings.as_ref().unwrap().minimized),
                view::Hit::TrafficOpenBrowser => {
                    let child = settings.as_ref().unwrap();
                    assert!(!child.minimized);
                    assert_eq!((child.page, child.selected), (2, 3));
                }
                view::Hit::TrafficClose => assert!(settings.is_none()),
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn paste_is_isolated_and_targets_only_active_editable_field() {
        let mut input = "draft".to_owned();
        let mut preview = None;
        let mut provider = Some(view::AddProviderDialog {
            step: view::AddProviderStep::Catalog,
            catalog: Vec::new(),
            selected: 0,
            filter: String::new(),
            custom_id: String::new(),
            custom_base: String::new(),
            api_key: String::new(),
            auth_mode: view::CrewAuthMode::Choose,
            cancel_token: None,
            device_code: None,
            oauth_waiting: false,
            format: blora_catalog::MessageFormat::Openai,
            preview_models: Vec::new(),
            resolved_base: String::new(),
            error: None,
            loading: false,
            fullscreen: false,
            minimized: false,
        });
        provider.as_mut().unwrap().step = view::AddProviderStep::ApiKey;
        let mut git = None;
        paste_into_dialog(
            Some(DialogId::Theme),
            "secret",
            &mut provider,
            &mut git,
            &mut input,
            &mut preview,
        );
        assert_eq!(input, "draft");
        assert!(provider.as_ref().unwrap().api_key.is_empty());
        paste_into_dialog(
            Some(DialogId::AddProvider),
            "secret\r\n",
            &mut provider,
            &mut git,
            &mut input,
            &mut preview,
        );
        assert_eq!(provider.as_ref().unwrap().api_key, "secret");
        assert_eq!(input, "draft");
        provider.as_mut().unwrap().minimized = true;
        paste_into_dialog(
            Some(DialogId::AddProvider),
            "ignored",
            &mut provider,
            &mut git,
            &mut input,
            &mut preview,
        );
        assert_eq!(provider.as_ref().unwrap().api_key, "secret");
    }
}
