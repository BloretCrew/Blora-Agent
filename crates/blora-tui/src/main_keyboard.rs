// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Main-canvas keyboard arbitration across panes and dialogs.

use std::path::Path;
use std::time::Instant;

use blora_policy::PermissionMode;
use blora_runtime::Runtime;
use blora_storage::SessionSummary;
use blora_types::SessionId;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::approval_backend::{self, ApprovalSummary};
use crate::dialogs::{DialogId, DialogStack};
use crate::foreground_run::{PendingSubmit, SubmitSource};
use crate::interaction_state::{self, ScrollAnimation, TranscriptSelection};
use crate::{
    add_provider, conversation, git_dialog, input_routing, project_picker, provider_dialog,
    question, right_panel, session_lifecycle, session_picker, settings, slash, theme_dialog,
    traffic_controls, view,
};

pub(super) enum KeyboardOutcome {
    Consumed,
    Stop,
    Submit(PendingSubmit),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GlobalShortcut {
    NewSession,
    OpenSlashMenu,
    NextPermissionMode,
    ToggleInfoPanel,
    OpenSessionPicker,
}

/// Global shortcuts are resolved before dialog and composer routing.
pub(super) fn global_shortcut(
    top_dialog: Option<DialogId>,
    key: &KeyEvent,
    input: &str,
    main_owner: bool,
) -> Option<GlobalShortcut> {
    // Settings is a page rather than a modal: session-level shortcuts stay
    // available while it is open.
    let page_open = top_dialog == Some(DialogId::Settings);
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('n') {
        return (top_dialog.is_none() || page_open).then_some(GlobalShortcut::NewSession);
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('i') {
        return (top_dialog.is_none() || page_open).then_some(GlobalShortcut::ToggleInfoPanel);
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('k') {
        return (top_dialog.is_none() || page_open).then_some(GlobalShortcut::OpenSessionPicker);
    }
    if slash::open_action(
        input,
        key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('p'),
        top_dialog.is_some(),
    ) {
        return Some(GlobalShortcut::OpenSlashMenu);
    }
    if main_owner
        && top_dialog.is_none()
        && key.code == KeyCode::BackTab
        && key.modifiers.contains(KeyModifiers::SHIFT)
    {
        return Some(GlobalShortcut::NextPermissionMode);
    }
    None
}

#[cfg(test)]
pub(super) fn apply_global_shortcut(
    action: GlobalShortcut,
    top_dialog: Option<DialogId>,
    key: &KeyEvent,
    permission_mode: &mut PermissionMode,
    confirmed_permission: &mut PermissionMode,
    status: &mut String,
) -> bool {
    apply_global_shortcut_with_preferences(
        action,
        top_dialog,
        key,
        permission_mode,
        confirmed_permission,
        &traffic_controls::NoopPermissionPreferences,
        status,
    )
}

pub(super) fn apply_global_shortcut_with_preferences(
    action: GlobalShortcut,
    top_dialog: Option<DialogId>,
    key: &KeyEvent,
    permission_mode: &mut PermissionMode,
    confirmed_permission: &mut PermissionMode,
    preferences: &dyn crate::display_preferences::DisplayPreferencesBackend,
    status: &mut String,
) -> bool {
    if action != GlobalShortcut::NextPermissionMode {
        return false;
    }
    let Some(next) = input_routing::next_main_permission_mode(top_dialog, key, *permission_mode)
    else {
        return false;
    };
    let previous = *permission_mode;
    *permission_mode = next;
    *status = traffic_controls::commit_main_mode(previous, next, confirmed_permission, preferences);
    true
}

/// Application state borrowed for one main-loop key transaction.
pub(super) struct KeyboardContext<'a, 'scope, 'env> {
    pub runtime: &'scope Runtime,
    pub scope: &'scope std::thread::Scope<'scope, 'env>,
    pub key: KeyEvent,
    pub top_dialog: Option<DialogId>,
    pub active_workspace: &'a Path,
    pub sessions: &'a mut Vec<SessionSummary>,
    pub index: &'a mut usize,
    pub cached: &'a mut Option<(SessionId, blora_session::SessionProjection)>,
    pub session_id: Option<&'a SessionId>,
    pub sidebar: &'a mut view::SidebarState,
    pub drawer_animation: &'a mut interaction_state::DrawerAnimation,
    pub right_panel: &'a mut right_panel::RightPanel,
    pub notice: &'a mut Option<String>,
    pub input: &'a mut String,
    pub history: &'a mut conversation::InputHistory,
    pub paste_preview: &'a mut Option<String>,
    pub draft_attachments: &'a mut crate::clipboard::DraftAttachments,
    pub slash_selected: &'a mut usize,
    pub slash_hits: &'a [&'a slash::SlashCommand],
    pub scroll: &'a mut usize,
    pub scroll_animation: &'a mut ScrollAnimation,
    pub transcript_selection: &'a mut TranscriptSelection,
    pub pending: &'a [ApprovalSummary],
    pub modal_presence: KeyboardModalPresence<'a>,
    pub values: KeyboardValues<'a, 'scope>,
}

pub(super) struct KeyboardModalPresence<'a> {
    pub project_picker: &'a mut Option<view::ProjectPicker>,
    pub folder_picker: &'a mut Option<view::FolderPicker>,
    pub session_picker: &'a mut Option<session_picker::SessionPicker>,
    pub mode_menu: &'a mut Option<view::ModeMenu>,
    pub git_dialog: &'a mut Option<view::GitDialog>,
    pub tool_detail_dialog: &'a mut Option<view::ToolDetailDialog>,
    pub tool_dialog: &'a mut Option<view::ToolDialog>,
    pub add_provider_dialog: &'a mut Option<view::AddProviderDialog>,
    pub theme_dialog: &'a mut Option<view::ThemeDialog>,
    pub connect_dialog: &'a mut Option<view::ConnectDialog>,
    pub provider_dialog: &'a mut Option<view::ProviderDialog>,
    pub context_dialog: &'a mut Option<view::ContextDialog>,
    pub mcp_dialog: &'a mut Option<view::McpDialog>,
    pub settings_dialog: &'a mut Option<view::SettingsDialog>,
    pub question_dialog: &'a mut Option<question::QuestionForm>,
    pub harness_dialog: &'a mut Option<view::HarnessDialog>,
    pub permission_dialog: &'a mut Option<view::PermissionDialog>,
    pub passport_dialog: &'a mut Option<view::PassportDialog>,
    pub onboarding: &'a mut Option<crate::onboarding::Onboarding>,
    pub image_zoom: &'a mut Option<view::ImageZoomDialog>,
    pub dialog_stack: &'a mut DialogStack,
}

pub(super) struct KeyboardValues<'a, 'scope> {
    pub permission_mode: &'a mut PermissionMode,
    pub confirmed_permission: &'a mut PermissionMode,
    pub reduce_motion: &'a mut bool,
    pub message_roles: &'a mut bool,
    pub hide_tools: &'a mut bool,
    pub model: &'a mut String,
    pub provider: &'a mut String,
    pub status: &'a mut String,
    pub logged_in: bool,
    pub foreground_running: bool,
    pub coordinator: &'a session_picker::PickerCoordinator,
    pub provider_jobs: &'a mut crate::provider_jobs::ProviderJobs,
    pub git_jobs: &'a mut git_dialog::GitJobs<'scope>,
    pub git_status: &'a mut Option<view::GitStatusInfo>,
    pub git_file_click: &'a mut git_dialog::FileClickState,
    pub question_frame: &'a question::FrameSync,
    pub display_preferences: &'a dyn crate::display_preferences::DisplayPreferencesBackend,
    pub approvals_dirty: &'a mut bool,
}

pub(super) fn dispatch(mut context: KeyboardContext<'_, '_, '_>) -> KeyboardOutcome {
    let key = context.key;
    let top_dialog = context.top_dialog;
    let control_modified = key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);

    if traffic_controls::dispatch_harness_key(
        top_dialog,
        key.code,
        context.modal_presence.harness_dialog,
        context.runtime,
        context.session_id,
        context.values.foreground_running,
        context.values.status,
    ) {
        return KeyboardOutcome::Consumed;
    }
    if let Some(dialog) = context
        .modal_presence
        .mcp_dialog
        .as_mut()
        .filter(|_| top_dialog == Some(DialogId::Mcp))
    {
        match crate::mcp_dialog_actions::handle_key(dialog, key.code) {
            crate::mcp_dialog_actions::McpKeyOutcome::Close => {
                *context.modal_presence.mcp_dialog = None;
            }
            crate::mcp_dialog_actions::McpKeyOutcome::Consumed
            | crate::mcp_dialog_actions::McpKeyOutcome::Ignored => {}
        }
        return KeyboardOutcome::Consumed;
    }
    let permission_owner_is_main = context.right_panel.dialog_owner_is_main(top_dialog);
    if traffic_controls::dispatch_permission_picker(
        top_dialog,
        traffic_controls::PickerInput::Key(key.code),
        context.modal_presence.permission_dialog,
        context.right_panel,
        context.values.permission_mode,
        permission_owner_is_main,
        context.values.confirmed_permission,
        Some(context.values.display_preferences),
        context.values.status,
    ) {
        return KeyboardOutcome::Consumed;
    }
    let minimized = traffic_controls::MinimizedWindows {
        project: context
            .modal_presence
            .project_picker
            .as_mut()
            .map(|dialog| &mut dialog.minimized),
        folder: context
            .modal_presence
            .folder_picker
            .as_mut()
            .map(|dialog| &mut dialog.minimized),
        session: context
            .modal_presence
            .session_picker
            .as_mut()
            .map(|dialog| &mut dialog.minimized),
        mode: context
            .modal_presence
            .mode_menu
            .as_mut()
            .map(|dialog| &mut dialog.minimized),
        git: context
            .modal_presence
            .git_dialog
            .as_mut()
            .map(|dialog| &mut dialog.minimized),
        tool_detail: context
            .modal_presence
            .tool_detail_dialog
            .as_mut()
            .map(|dialog| &mut dialog.minimized),
        tool: context
            .modal_presence
            .tool_dialog
            .as_mut()
            .map(|dialog| &mut dialog.minimized),
        add_provider: context
            .modal_presence
            .add_provider_dialog
            .as_mut()
            .map(|dialog| &mut dialog.minimized),
        theme: context
            .modal_presence
            .theme_dialog
            .as_mut()
            .map(|dialog| &mut dialog.minimized),
        connect: context
            .modal_presence
            .connect_dialog
            .as_mut()
            .map(|dialog| &mut dialog.minimized),
        provider: context
            .modal_presence
            .provider_dialog
            .as_mut()
            .map(|dialog| &mut dialog.minimized),
        context: context
            .modal_presence
            .context_dialog
            .as_mut()
            .map(|dialog| &mut dialog.minimized),
        mcp: context
            .modal_presence
            .mcp_dialog
            .as_mut()
            .map(|dialog| &mut dialog.minimized),
        settings: context
            .modal_presence
            .settings_dialog
            .as_mut()
            .map(|dialog| &mut dialog.minimized),
        question: context
            .modal_presence
            .question_dialog
            .as_mut()
            .map(|dialog| &mut dialog.minimized),
    };
    if minimized.handle_key(top_dialog, key.code) {
        return KeyboardOutcome::Consumed;
    }
    if top_dialog == Some(DialogId::ImageZoom) {
        if key.code == KeyCode::Esc {
            *context.modal_presence.image_zoom = None;
        } else if key.code == KeyCode::Enter {
            crate::main_daemon::toggle_image_zoom_fullscreen(context.modal_presence.image_zoom);
        }
        return KeyboardOutcome::Consumed;
    }
    if top_dialog == Some(DialogId::Settings)
        && let Some(dialog) = context.modal_presence.settings_dialog.as_mut()
        && (dialog.page == crate::settings::CHANNELS_SETTINGS_PAGE
            || dialog.page == crate::settings::GROUP_SETTINGS_PAGE)
    {
        let outcome =
            crate::channels_wizard::handle_channels_key(dialog, key, None, context.values.status);
        match outcome {
            crate::channels_wizard::ChannelsInputOutcome::CloseSettings => {
                *context.modal_presence.settings_dialog = None;
                return KeyboardOutcome::Consumed;
            }
            crate::channels_wizard::ChannelsInputOutcome::Consumed => {
                return KeyboardOutcome::Consumed;
            }
            crate::channels_wizard::ChannelsInputOutcome::PassThrough => {}
        }
    }
    if context.values.coordinator.dispatch_edit_key(
        top_dialog,
        context.modal_presence.session_picker.as_mut(),
        context.sessions,
        key,
    ) {
        return KeyboardOutcome::Consumed;
    }
    let paste_shortcut = (key.code == KeyCode::Char('v')
        && key.modifiers.contains(KeyModifiers::CONTROL))
        || key.code == KeyCode::Insert;
    if paste_shortcut && top_dialog.is_none() {
        crate::clipboard::paste_clipboard_with_attachments(
            context.input,
            context.paste_preview,
            context.active_workspace,
            context.session_id.map(|id| id.as_str()),
            context.draft_attachments,
        );
        return KeyboardOutcome::Consumed;
    }
    if input_routing::dispatch_clipboard_key(
        key,
        top_dialog,
        crate::read_clipboard_text,
        input_routing::PasteTargets {
            input: context.input,
            history: context.history,
            preview: context.paste_preview,
            session_picker: context.modal_presence.session_picker.as_mut(),
            question: context.modal_presence.question_dialog.as_mut(),
            add_provider: context.modal_presence.add_provider_dialog.as_mut(),
            connect: context.modal_presence.connect_dialog.as_mut(),
            git: context.modal_presence.git_dialog.as_mut(),
            folder: context.modal_presence.folder_picker.as_mut(),
        },
        context.values.coordinator,
        context.sessions,
    ) {
        return KeyboardOutcome::Consumed;
    }
    if project_picker::dispatch_folder_key(
        top_dialog,
        key,
        context.modal_presence.folder_picker,
        context.runtime,
        context.sessions,
        context.index,
        context.cached,
        context.values.status,
    ) {
        return KeyboardOutcome::Consumed;
    }
    if control_modified {
        return KeyboardOutcome::Consumed;
    }
    if let Some(form) = context
        .modal_presence
        .question_dialog
        .as_mut()
        .filter(|_| question_owns_key(top_dialog, true))
    {
        let action = question::handle_key(form, key.code, &context.values.question_frame.workspace);
        question::submit_answer(
            context.runtime,
            context.values.question_frame.session.as_ref(),
            action,
            context.values.status,
        );
        return KeyboardOutcome::Consumed;
    }

    match key.code {
        code if provider_owns_key(
            top_dialog,
            context.modal_presence.provider_dialog.is_some(),
            context.modal_presence.add_provider_dialog.is_some(),
        ) == Some(DialogId::Provider) =>
        {
            dispatch_provider_key(code, &mut context);
        }
        KeyCode::Esc
            if top_dialog.is_none() && context.transcript_selection.current().is_some() =>
        {
            context.transcript_selection.cancel();
        }
        _code
            if provider_owns_key(
                top_dialog,
                context.modal_presence.provider_dialog.is_some(),
                context.modal_presence.add_provider_dialog.is_some(),
            ) == Some(DialogId::AddProvider) =>
        {
            dispatch_add_provider_key(key, &mut context);
        }
        _ if session_lifecycle::dispatch_session_navigation_key(
            key.code,
            top_dialog.is_some_and(|id| id != DialogId::Settings),
            context.input.is_empty(),
            context.modal_presence.git_dialog.is_some(),
            context.sessions.as_slice(),
            context.index,
            context.cached,
        ) => {}
        _ if interaction_state::dispatch_transcript_scroll(
            key.code,
            top_dialog.is_some(),
            context.input.is_empty(),
            context.modal_presence.git_dialog.is_some(),
            context.scroll,
            context.scroll_animation,
            Instant::now(),
        ) => {}
        code if {
            let (consumed, dirty) = approval_backend::dispatch_quick_key_and_dirty(
                context.runtime,
                top_dialog,
                code,
                context.input.is_empty(),
                context.pending,
            );
            *context.values.approvals_dirty |= dirty;
            consumed
        } => {}
        code if theme_dialog::dispatch_key(
            top_dialog,
            code,
            context.modal_presence.theme_dialog,
            context.values.status,
            context.values.display_preferences,
        ) => {}
        _ if crate::connect_wizard::dispatch_key(
            top_dialog,
            context.modal_presence.connect_dialog,
            key,
            context.values.status,
            None,
        ) =>
        {
            apply_connect_outcome(&mut context);
        }
        code if let Some(action) = settings::InputAction::key_for_dialog(
            code,
            context.modal_presence.settings_dialog.as_ref(),
        ) && {
            let was_focus = settings::focus_mode();
            let main_owner = permission_owner_is_main;
            let previous_permission = if main_owner {
                *context.values.permission_mode
            } else {
                context
                    .right_panel
                    .side_permission(*context.values.permission_mode)
                    .unwrap_or(*context.values.permission_mode)
            };
            let mut settings_permission = previous_permission;
            let handled = settings::dispatch_input(
                action,
                top_dialog,
                context.modal_presence.settings_dialog,
                context.modal_presence.dialog_stack,
                context.modal_presence.onboarding,
                context.runtime,
                settings::Values {
                    reduce_motion: context.values.reduce_motion,
                    message_roles: context.values.message_roles,
                    permission: &mut settings_permission,
                    hide_tools: context.values.hide_tools,
                    model: context.values.model,
                    provider: context.values.provider,
                },
                context.values.status,
                main_owner,
                context.values.display_preferences,
            );
            if let Some(settings) = context.modal_presence.settings_dialog.as_ref()
                && settings.new_session.picking_model
                && context.modal_presence.provider_dialog.is_none()
            {
                let provider = settings.new_session.provider.clone();
                let model = settings.new_session.model.clone();
                context
                    .modal_presence
                    .dialog_stack
                    .activate(DialogId::Provider);
                *context.modal_presence.provider_dialog =
                    Some(provider_dialog::open_provider_dialog(
                        &provider,
                        &model,
                        context.values.logged_in,
                    ));
                if let Some(dialog) = context.modal_presence.provider_dialog.as_mut() {
                    context
                        .values
                        .provider_jobs
                        .ensure_library(dialog, context.scope);
                }
            }
            if handled && settings_permission != previous_permission {
                if main_owner {
                    *context.values.permission_mode = settings_permission;
                    *context.values.status = traffic_controls::commit_main_mode(
                        previous_permission,
                        settings_permission,
                        context.values.confirmed_permission,
                        context.values.display_preferences,
                    );
                } else {
                    *context.values.status = traffic_controls::commit_side_mode(
                        previous_permission,
                        settings_permission,
                        *context.values.permission_mode,
                        context.right_panel,
                    );
                }
            }
            if let Some(dialog) = context.modal_presence.settings_dialog.as_mut()
                && dialog.page == settings::SETTINGS_DAEMON_PAGE
            {
                if let Ok(enabled) = context
                    .values
                    .display_preferences
                    .permission_shadow_evaluation()
                {
                    dialog.daemon.permission_shadow_evaluation = enabled;
                }
                if let Ok(records) = context
                    .values
                    .display_preferences
                    .permission_shadow_evaluations()
                {
                    dialog.daemon.shadow_evaluations = records;
                }
            }
            let now_focus = settings::focus_mode();
            if now_focus != was_focus {
                context.sidebar.collapsed = now_focus;
                context.right_panel.set_collapsed(now_focus);
            }
            handled
        } => {}
        KeyCode::Up | KeyCode::Down if top_dialog.is_none() => {
            conversation::dispatch_main_navigation(
                conversation::MainNavigation {
                    input: context.input,
                    history: context.history,
                    paste_preview: context.paste_preview,
                    slash_selected: context.slash_selected,
                },
                context.slash_hits,
                key.code,
                context.scroll,
                context.scroll_animation,
                Instant::now(),
            );
        }
        _ if top_dialog == Some(DialogId::Git) && context.modal_presence.git_dialog.is_some() => {
            context.values.git_jobs.key(
                context.modal_presence.git_dialog,
                key,
                git_dialog::InputContext {
                    runtime: context.runtime,
                    scope: context.scope,
                    workspace: context.active_workspace,
                    header: context.values.git_status,
                    file_click: context.values.git_file_click,
                },
            );
        }
        KeyCode::Tab
            if top_dialog.is_none()
                && slash::dispatch_keyboard(
                    slash::KeyboardInput {
                        input: context.input,
                        selected: context.slash_selected,
                    },
                    context.slash_hits,
                    key.code,
                ) => {}
        KeyCode::Enter
            if composer_enter_submits(top_dialog, context.modal_presence.mode_menu.is_some()) =>
        {
            let source = if key.modifiers.contains(KeyModifiers::ALT) {
                SubmitSource::FollowUp
            } else {
                SubmitSource::Keyboard
            };
            return KeyboardOutcome::Submit(PendingSubmit::Input(source));
        }
        KeyCode::Backspace | KeyCode::Char(_) => {
            if matches!(
                conversation::dispatch_main_edit_key(
                    top_dialog,
                    key,
                    context.input,
                    context.history,
                    context.paste_preview,
                ),
                conversation::MainEditKeyOutcome::Consumed
            ) {
                return KeyboardOutcome::Consumed;
            }
        }
        KeyCode::Esc
            if top_dialog.is_none()
                && context.values.foreground_running
                && context.sidebar.drawer() == view::MobileDrawer::None
                && context.notice.is_none()
                && !context.input.starts_with('/') =>
        {
            return KeyboardOutcome::Stop;
        }
        KeyCode::Esc if top_dialog.is_none() => {
            if slash::apply_dismiss(
                slash::dismiss_action(context.input, true),
                context.input,
                context.paste_preview,
                context.slash_selected,
            ) {
                return KeyboardOutcome::Consumed;
            }
        }
        code if top_dialog == Some(DialogId::Project)
            && context.modal_presence.project_picker.is_some()
            && let Some(action) = project_picker::ProjectInput::key(code) =>
        {
            action
                .apply(
                    context.modal_presence.project_picker,
                    context.sessions,
                    context.active_workspace,
                    context.index,
                    context.cached,
                )
                .open_folder_if_requested(
                    context.modal_presence.dialog_stack,
                    context.modal_presence.folder_picker,
                );
        }
        code if context.values.coordinator.dispatch_navigation_key(
            top_dialog,
            context.modal_presence.session_picker,
            context.sessions,
            session_picker::PickerSelection {
                index: context.index,
                cached: context.cached,
            },
            code,
        ) => {}
        code if let Some(action) = session_lifecycle::ModeInput::key(code)
            && action.dispatch(
                top_dialog,
                context.modal_presence.mode_menu,
                context.runtime,
                context.session_id,
                context.values.status,
            ) => {}
        KeyCode::Esc
            if top_dialog == Some(DialogId::Passport)
                && context.modal_presence.passport_dialog.is_some() =>
        {
            *context.modal_presence.passport_dialog = None;
        }
        code if input_routing::dispatch_context_tool_key(
            context.runtime,
            top_dialog,
            code,
            input_routing::ContextToolKeyDialogs {
                context: context.modal_presence.context_dialog,
                tool: context.modal_presence.tool_dialog,
                detail: context.modal_presence.tool_detail_dialog,
                stack: context.modal_presence.dialog_stack,
            },
        ) => {}
        KeyCode::Esc if top_dialog.is_none() => {
            if interaction_state::apply_escape_fallback(
                top_dialog,
                context.sidebar.drawer() != view::MobileDrawer::None,
                context.notice.is_some(),
                Instant::now(),
                interaction_state::EscapeTargets {
                    sidebar: context.sidebar,
                    drawer_animation: context.drawer_animation,
                    notice: context.notice,
                    input: context.input,
                    slash_selected: context.slash_selected,
                },
            ) {
                return KeyboardOutcome::Consumed;
            }
        }
        _ => {}
    }
    KeyboardOutcome::Consumed
}

/// The composer can submit only while it is the active input surface.
pub(super) fn composer_enter_submits(top_dialog: Option<DialogId>, mode_menu_open: bool) -> bool {
    top_dialog.is_none() && !mode_menu_open
}

fn dispatch_provider_key(code: KeyCode, context: &mut KeyboardContext<'_, '_, '_>) {
    let Some(dialog) = context.modal_presence.provider_dialog.as_mut() else {
        return;
    };
    let pick_target = context
        .modal_presence
        .settings_dialog
        .as_ref()
        .is_some_and(|settings| settings.new_session.picking_model);
    let display_preferences = context.values.display_preferences;
    use provider_dialog::KeyAction;
    match provider_dialog::key_action(dialog, code) {
        KeyAction::Stay => {}
        KeyAction::Close => {
            *context.modal_presence.provider_dialog = None;
            if let Some(settings) = context.modal_presence.settings_dialog.as_mut() {
                settings::cancel_new_session_model_pick(settings);
            }
        }
        KeyAction::CancelConfirmation => {
            *context.values.status = "已取消 CrewRouter 路由变更".to_owned()
        }
        KeyAction::Confirm => {
            if pick_target {
                let picked = if dialog.is_crewrouter() {
                    dialog
                        .confirmation
                        .take()
                        .map(|confirmation| ("crewrouter".to_owned(), confirmation.model_id))
                } else {
                    provider_dialog::selected_model(dialog)
                };
                if let Some((provider_id, model_id)) = picked {
                    *context.modal_presence.provider_dialog = None;
                    if let Some(settings) = context.modal_presence.settings_dialog.as_mut() {
                        settings::apply_picked_new_session_model(
                            settings,
                            display_preferences,
                            &provider_id,
                            &model_id,
                            context.values.status,
                        );
                    }
                }
                return;
            }
            let workspace =
                crate::slash_support::workspace_preference_key(context.active_workspace);
            if let Some(message) = provider_dialog::confirm_pending_route(
                context.modal_presence.provider_dialog,
                context.runtime,
                context.session_id,
                context.values.provider,
                context.values.model,
                Some(&workspace),
            ) {
                *context.values.status = message;
            }
        }
        KeyAction::LoadLibrary => {
            context
                .values
                .provider_jobs
                .ensure_library(dialog, context.scope);
        }
        KeyAction::LoadModels { team, provider } => {
            context
                .values
                .provider_jobs
                .load_models(dialog, team, provider, context.scope)
        }
        KeyAction::CommitModel | KeyAction::CommitCrewModel => {
            if pick_target {
                if let Some((provider_id, model_id)) = provider_dialog::selected_model(dialog) {
                    *context.modal_presence.provider_dialog = None;
                    if let Some(settings) = context.modal_presence.settings_dialog.as_mut() {
                        settings::apply_picked_new_session_model(
                            settings,
                            display_preferences,
                            &provider_id,
                            &model_id,
                            context.values.status,
                        );
                    }
                }
                return;
            }
            let workspace =
                crate::slash_support::workspace_preference_key(context.active_workspace);
            if let Some(message) = provider_dialog::commit_provider_dialog(
                dialog,
                context.values.provider,
                context.values.model,
                context.runtime,
                context.session_id,
                Some(&workspace),
            ) {
                *context.values.status = message;
            }
        }
        KeyAction::OpenCatalog => {
            context
                .modal_presence
                .dialog_stack
                .activate(DialogId::AddProvider);
            *context.modal_presence.add_provider_dialog =
                Some(context.values.provider_jobs.open_catalog(context.scope));
        }
        KeyAction::SetupCrew | KeyAction::Connect => {
            context
                .modal_presence
                .dialog_stack
                .activate(DialogId::Connect);
            *context.modal_presence.connect_dialog =
                Some(crate::connect_wizard::open_connect_dialog(None));
        }
        KeyAction::Login => {
            context
                .modal_presence
                .dialog_stack
                .activate(DialogId::Onboarding);
            *context.modal_presence.onboarding = Some(crate::onboarding::Onboarding::new(true));
        }
    }
}

fn apply_connect_outcome(context: &mut KeyboardContext<'_, '_, '_>) {
    let Some(outcome) = context
        .modal_presence
        .connect_dialog
        .as_mut()
        .and_then(|dialog| dialog.outcome.take())
    else {
        return;
    };
    match outcome {
        view::ConnectOutcome::OpenModelSetup { browse } => {
            context
                .modal_presence
                .dialog_stack
                .activate(DialogId::Connect);
            if browse {
                context
                    .modal_presence
                    .dialog_stack
                    .activate(DialogId::Provider);
                *context.modal_presence.provider_dialog =
                    Some(crate::provider_dialog::open_provider_dialog(
                        "crewrouter",
                        context.values.model,
                        context.values.logged_in,
                    ));
                if let Some(dialog) = context.modal_presence.provider_dialog.as_mut() {
                    context
                        .values
                        .provider_jobs
                        .ensure_library(dialog, context.scope);
                }
            } else {
                let server = context
                    .modal_presence
                    .connect_dialog
                    .as_ref()
                    .map(|dialog| dialog.server_input.clone())
                    .unwrap_or_default();
                context
                    .modal_presence
                    .dialog_stack
                    .activate(DialogId::AddProvider);
                *context.modal_presence.add_provider_dialog =
                    Some(crate::add_provider::open_crewrouter_api_key_dialog(&server));
            }
        }
        view::ConnectOutcome::Login { server } => {
            context
                .modal_presence
                .dialog_stack
                .activate(DialogId::Connect);
            context
                .modal_presence
                .dialog_stack
                .activate(DialogId::AddProvider);
            let mut dialog = crate::add_provider::open_crewrouter_login_dialog(&server);
            context
                .values
                .provider_jobs
                .start_oauth(&mut dialog, context.scope);
            *context.modal_presence.add_provider_dialog = Some(dialog);
            *context.values.status = "正在启动 CrewRouter OAuth 登录…".to_owned();
        }
    }
}

fn dispatch_add_provider_key(key: KeyEvent, context: &mut KeyboardContext<'_, '_, '_>) {
    let Some(dialog) = context.modal_presence.add_provider_dialog.as_mut() else {
        return;
    };
    match context
        .values
        .provider_jobs
        .handle_add_key(dialog, key, context.scope)
    {
        add_provider::KeyOutcome::Stay => {}
        add_provider::KeyOutcome::Close => *context.modal_presence.add_provider_dialog = None,
        add_provider::KeyOutcome::OpenBrowser(url) => blora_runtime::open_url(&url),
        add_provider::KeyOutcome::Saved(saved) => {
            let workspace =
                crate::slash_support::workspace_preference_key(context.active_workspace);
            *context.values.status = crate::accept_saved_provider(
                saved,
                context.values.provider,
                context.values.model,
                context.modal_presence.provider_dialog,
                context.values.logged_in,
                Some(context.runtime),
                context.session_id,
                Some(&workspace),
            );
            *context.modal_presence.add_provider_dialog = None;
        }
        add_provider::KeyOutcome::ModelConnected(message) => {
            *context.modal_presence.add_provider_dialog = None;
            crate::connect_wizard::refresh_model_half(context.modal_presence.connect_dialog);
            if let Some(dialog) = context.modal_presence.connect_dialog.as_mut() {
                dialog.notice = Some(message.clone());
            }
            *context.values.status = message;
        }
    }
}

/// Question rows own keys before generic application shortcuts.
fn question_owns_key(top_dialog: Option<DialogId>, question_present: bool) -> bool {
    top_dialog == Some(DialogId::Question) && question_present
}

/// Provider and add-provider keys are handled before navigation and submit fallbacks.
fn provider_owns_key(
    top_dialog: Option<DialogId>,
    provider_present: bool,
    add_provider_present: bool,
) -> Option<DialogId> {
    match top_dialog {
        Some(DialogId::Provider) if provider_present => Some(DialogId::Provider),
        Some(DialogId::AddProvider) if add_provider_present => Some(DialogId::AddProvider),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composer_enter_is_reserved_for_the_top_input_surface() {
        assert!(composer_enter_submits(None, false));
        assert!(!composer_enter_submits(Some(DialogId::Question), false));
        assert!(!composer_enter_submits(None, true));
    }

    #[test]
    fn modal_key_ownership_stays_ahead_of_composer_shortcuts() {
        assert!(question_owns_key(Some(DialogId::Question), true));
        assert!(!question_owns_key(Some(DialogId::Question), false));
        assert!(!question_owns_key(None, true));
        assert_eq!(
            provider_owns_key(Some(DialogId::Provider), true, true),
            Some(DialogId::Provider)
        );
        assert_eq!(
            provider_owns_key(Some(DialogId::AddProvider), true, true),
            Some(DialogId::AddProvider)
        );
        assert_eq!(
            provider_owns_key(Some(DialogId::Provider), false, true),
            None
        );
    }

    #[test]
    fn global_shortcuts_resolve_before_local_input_owners() {
        let key = |code, modifiers| KeyEvent::new(code, modifiers);
        assert_eq!(
            global_shortcut(
                None,
                &key(KeyCode::Char('n'), KeyModifiers::CONTROL),
                "draft",
                true
            ),
            Some(GlobalShortcut::NewSession)
        );
        assert_eq!(
            global_shortcut(
                Some(DialogId::Settings),
                &key(KeyCode::Char('n'), KeyModifiers::CONTROL),
                "draft",
                true
            ),
            Some(GlobalShortcut::NewSession)
        );
        assert_eq!(
            global_shortcut(
                None,
                &key(KeyCode::Char('p'), KeyModifiers::CONTROL),
                "",
                true
            ),
            Some(GlobalShortcut::OpenSlashMenu)
        );

        let mut permission = PermissionMode::Auto;
        let mut confirmed_permission = PermissionMode::Auto;
        let mut status = String::new();
        for expected in [
            PermissionMode::AutoEdit,
            PermissionMode::Ask,
            PermissionMode::Plan,
            PermissionMode::Yolo,
            PermissionMode::Auto,
        ] {
            assert!(apply_global_shortcut(
                GlobalShortcut::NextPermissionMode,
                None,
                &key(KeyCode::BackTab, KeyModifiers::SHIFT),
                &mut permission,
                &mut confirmed_permission,
                &mut status,
            ));
            assert_eq!(permission, expected);
            assert!(!status.is_empty());
        }
        assert_eq!(
            global_shortcut(None, &key(KeyCode::BackTab, KeyModifiers::SHIFT), "", true),
            Some(GlobalShortcut::NextPermissionMode)
        );
        assert_eq!(
            global_shortcut(None, &key(KeyCode::BackTab, KeyModifiers::SHIFT), "", false),
            None
        );
    }
}
