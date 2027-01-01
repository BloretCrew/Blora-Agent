// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Main-canvas left-button arbitration across panes and dialogs.

use std::path::Path;
use std::time::Instant;

use blora_policy::PermissionMode;
use blora_runtime::{CancelToken, Runtime};
use blora_storage::SessionSummary;
use blora_types::SessionId;
use crossterm::event::{Event, MouseEvent};

use crate::approval_backend::{self, ApprovalSummary};
use crate::dialogs::{DialogPresence, DialogStack};
use crate::foreground_run::{PendingSubmit, SubmitSource};
use crate::interaction_state::{
    self, ScrollAction, ScrollAnimation, ToolSummaryClick, TranscriptSelection,
};
use crate::{
    add_provider, conversation, git_dialog, input_routing, project_picker, provider_dialog,
    question, right_panel, session_lifecycle, session_picker, settings, slash, terminal_session,
    theme_dialog, traffic_controls, view,
};

pub(super) enum PointerOutcome {
    Consumed,
    Submit(PendingSubmit),
    Quit,
}

/// Apply a follow-up requested by the connection center on the local TUI
/// pointer path (the keyboard path has its own copy in `main_keyboard`).
fn apply_connect_outcome(context: &mut PointerContext<'_, '_, '_>) {
    let Some(outcome) = context
        .connect_dialog
        .as_mut()
        .and_then(|dialog| dialog.outcome.take())
    else {
        return;
    };
    match outcome {
        view::ConnectOutcome::OpenModelSetup { browse } => {
            context
                .dialog_stack
                .activate(crate::dialogs::DialogId::Connect);
            if browse {
                context
                    .dialog_stack
                    .activate(crate::dialogs::DialogId::Provider);
                *context.provider_dialog = Some(provider_dialog::open_provider_dialog(
                    "crewrouter",
                    context.settings_values.model,
                    context.dialogue.logged_in,
                ));
                if let Some(dialog) = context.provider_dialog.as_mut() {
                    context.provider_jobs.ensure_library(dialog, context.scope);
                }
            } else {
                let server = context
                    .connect_dialog
                    .as_ref()
                    .map(|dialog| dialog.server_input.clone())
                    .unwrap_or_default();
                context
                    .dialog_stack
                    .activate(crate::dialogs::DialogId::AddProvider);
                *context.add_provider_dialog =
                    Some(add_provider::open_crewrouter_api_key_dialog(&server));
            }
        }
        view::ConnectOutcome::Login { server } => {
            context
                .dialog_stack
                .activate(crate::dialogs::DialogId::Connect);
            context
                .dialog_stack
                .activate(crate::dialogs::DialogId::AddProvider);
            let mut dialog = add_provider::open_crewrouter_login_dialog(&server);
            context
                .provider_jobs
                .start_oauth(&mut dialog, context.scope);
            *context.add_provider_dialog = Some(dialog);
            *context.status = "正在启动 CrewRouter OAuth 登录…".to_owned();
        }
    }
}

/// Application state borrowed for one left-button transaction.
pub(super) struct PointerContext<'a, 'scope, 'env> {
    pub runtime: &'scope Runtime,
    pub scope: &'scope std::thread::Scope<'scope, 'env>,
    pub mouse: MouseEvent,
    pub hit: Option<view::Hit>,
    pub transcript: ratatui::layout::Rect,
    pub workspace: &'a Path,
    pub sessions: &'a mut Vec<SessionSummary>,
    pub index: &'a mut usize,
    pub sessions_refresh_pending: &'a mut bool,
    pub cached: &'a mut Option<(SessionId, blora_session::SessionProjection)>,
    pub session_id: Option<&'a SessionId>,
    pub sidebar: &'a mut view::SidebarState,
    pub drawer_animation: &'a mut interaction_state::DrawerAnimation,
    pub right_panel: &'a mut right_panel::RightPanel,
    pub dialog_stack: &'a mut DialogStack,
    pub dialog_presence: DialogPresence,
    pub dialogue: PointerDialogs,
    pub settings_values: PointerSettings<'a>,
    pub tool_summary_click: &'a mut ToolSummaryClick,
    pub transcript_selection: &'a mut TranscriptSelection,
    pub scroll: &'a mut usize,
    pub scroll_animation: &'a mut ScrollAnimation,
    pub question: &'a mut Option<question::QuestionForm>,
    pub question_frame: &'a question::FrameSync,
    pub folder_picker: &'a mut Option<view::FolderPicker>,
    pub harness_dialog: &'a mut Option<view::HarnessDialog>,
    pub permission_dialog: &'a mut Option<view::PermissionDialog>,
    pub cancel: &'a mut CancelToken,
    pub pending: &'a [ApprovalSummary],
    pub permission_mode: &'a mut PermissionMode,
    pub confirmed_permission: &'a mut PermissionMode,
    pub display_preferences: &'a dyn crate::display_preferences::DisplayPreferencesBackend,
    pub project_picker: &'a mut Option<view::ProjectPicker>,
    pub session_coordinator: &'a session_picker::PickerCoordinator,
    pub session_picker: &'a mut Option<session_picker::SessionPicker>,
    pub mode_menu: &'a mut Option<view::ModeMenu>,
    pub context_dialog: &'a mut Option<view::ContextDialog>,
    pub mcp_dialog: &'a mut Option<view::McpDialog>,
    pub settings_dialog: &'a mut Option<view::SettingsDialog>,
    pub onboarding: &'a mut Option<crate::onboarding::Onboarding>,
    pub theme_dialog: &'a mut Option<view::ThemeDialog>,
    pub connect_dialog: &'a mut Option<view::ConnectDialog>,
    pub provider_dialog: &'a mut Option<view::ProviderDialog>,
    pub add_provider_dialog: &'a mut Option<view::AddProviderDialog>,
    pub provider_jobs: &'a mut crate::provider_jobs::ProviderJobs,
    pub passport_dialog: &'a mut Option<view::PassportDialog>,
    pub passport_browser_opened: &'a mut bool,
    pub passport_url: Option<&'a str>,
    pub image_zoom: &'a mut Option<view::ImageZoomDialog>,
    pub tool_dialog: &'a mut Option<view::ToolDialog>,
    pub tool_detail_dialog: &'a mut Option<view::ToolDetailDialog>,
    pub git_dialog: &'a mut Option<view::GitDialog>,
    pub git_jobs: &'a mut git_dialog::GitJobs<'scope>,
    pub git_status: &'a mut Option<view::GitStatusInfo>,
    pub git_file_click: &'a mut git_dialog::FileClickState,
    pub input: &'a mut String,
    pub slash_selected: &'a mut usize,
    pub slash_hits: &'a [&'a slash::SlashCommand],
    pub notice: &'a mut Option<String>,
    pub status: &'a mut String,
    pub approvals_dirty: &'a mut bool,
}

pub(super) struct PointerDialogs {
    pub foreground_running: bool,
    pub logged_in: bool,
    pub current_harness: blora_types::HarnessKind,
}

pub(super) struct PointerSettings<'a> {
    pub reduce_motion: &'a mut bool,
    pub message_roles: &'a mut bool,
    pub hide_tools: &'a mut bool,
    pub model: &'a mut String,
    pub provider: &'a mut String,
    pub picker_backend: &'a dyn session_picker::SessionPickerBackend,
    pub local_backend: bool,
}

pub(super) fn dispatch(mut context: PointerContext<'_, '_, '_>) -> PointerOutcome {
    let top_dialog = context.dialog_stack.top();
    if top_dialog == Some(crate::dialogs::DialogId::ImageZoom) {
        match context.hit.as_ref() {
            Some(view::Hit::TrafficOpenBrowser | view::Hit::ImageZoomToggleFullscreen) => {
                crate::main_daemon::toggle_image_zoom_fullscreen(context.image_zoom)
            }
            Some(view::Hit::TrafficClose | view::Hit::ImageZoomClose) => {
                *context.image_zoom = None;
            }
            _ => *context.image_zoom = None,
        }
        return PointerOutcome::Consumed;
    }
    if !input_routing::pointer_hit_allowed(
        context.sidebar.drawer(),
        top_dialog,
        context.hit.as_ref(),
    ) {
        return PointerOutcome::Consumed;
    }
    if top_dialog == Some(crate::dialogs::DialogId::Mcp)
        && let Some(view::Hit::McpServerRow(index)) = context.hit.as_ref()
    {
        if let Some(dialog) = context
            .mcp_dialog
            .as_mut()
            .filter(|dialog| !dialog.minimized)
        {
            dialog.select_index(*index);
        }
        return PointerOutcome::Consumed;
    }

    let left_drawer_was_open = context.sidebar.drawer() == view::MobileDrawer::Left;
    let workspace_preference = crate::slash_support::workspace_preference_key(context.workspace);
    let drawer_action = match interaction_state::route_drawer_pointer(
        context.sidebar,
        context.drawer_animation,
        context.hit.as_ref(),
        context.right_panel,
        &Event::Mouse(context.mouse),
        context.runtime,
        context.workspace,
        Instant::now(),
    ) {
        interaction_state::DrawerPointerEvent::Consume => return PointerOutcome::Consumed,
        interaction_state::DrawerPointerEvent::Continue(action) => action,
    };
    if close_left_drawer_for_navigation(
        left_drawer_was_open,
        context.drawer_animation,
        context.hit.as_ref(),
        drawer_action,
        context.sessions.len(),
        context.index,
        context.cached,
    ) {
        return PointerOutcome::Consumed;
    }

    let open_tool_summary = register_tool_summary_click(
        context.tool_summary_click,
        context.hit.as_ref(),
        context.tool_dialog.is_some(),
        context.tool_detail_dialog.is_some(),
        Instant::now(),
    );

    if context.hit == Some(view::Hit::TranscriptJumpBottom) {
        *context.scroll = context.scroll_animation.apply(
            *context.scroll,
            ScrollAction::JumpToBottom,
            Instant::now(),
        );
        context.transcript_selection.cancel();
        return PointerOutcome::Consumed;
    }

    if question::dispatch_pointer(
        top_dialog,
        context.hit.as_ref(),
        context.question,
        &context.question_frame.workspace,
        context.runtime,
        context.question_frame.session.as_ref(),
        context.status,
    ) {
        return PointerOutcome::Consumed;
    }

    if project_picker::dispatch_folder_pointer(top_dialog) {
        project_picker::apply_folder_pointer(
            context.hit.as_ref(),
            project_picker::FolderPointerContext {
                picker: context.folder_picker,
                runtime: context.runtime,
                sessions: context.sessions,
                index: context.index,
                cached: context.cached,
                status: context.status,
            },
        );
        return PointerOutcome::Consumed;
    }

    if traffic_controls::dispatch_harness_pointer(
        top_dialog,
        context.hit.as_ref(),
        context.harness_dialog,
        context.runtime,
        context.session_id,
        context.dialogue.foreground_running,
        context.dialogue.current_harness,
        context.dialog_stack,
        context.status,
    ) {
        return PointerOutcome::Consumed;
    }
    if traffic_controls::dispatch_permission_pointer(
        top_dialog,
        context.hit.as_ref(),
        false,
        context.permission_dialog,
        context.right_panel,
        context.permission_mode,
        context.right_panel.dialog_owner_is_main(top_dialog),
        context.confirmed_permission,
        Some(context.display_preferences),
        context.dialog_stack,
        context.status,
    ) {
        return PointerOutcome::Consumed;
    }
    if let Some(view::Hit::Image(target)) = context.hit.as_ref() {
        if target.kind == view::ImageKind::Video {
            match crate::video::open_external(&target.path) {
                Ok(()) => *context.status = format!("正在打开视频：{}", target.label),
                Err(error) => *context.status = error,
            }
            context.transcript_selection.cancel();
            return PointerOutcome::Consumed;
        }
        *context.image_zoom = Some(view::ImageZoomDialog::new(target.clone()));
        context
            .dialog_stack
            .activate(crate::dialogs::DialogId::ImageZoom);
        context.transcript_selection.cancel();
        return PointerOutcome::Consumed;
    }
    if traffic_controls::handle_traffic_light(
        top_dialog,
        context.hit.as_ref(),
        context.folder_picker,
        context.settings_dialog,
        context.project_picker,
        context.session_picker,
        context.mode_menu,
        context.tool_dialog,
        context.tool_detail_dialog,
        context.git_dialog,
        context.theme_dialog,
        context.connect_dialog,
        context.add_provider_dialog,
        context.provider_dialog,
        context.context_dialog,
        context.mcp_dialog,
        context.passport_dialog,
        context.passport_browser_opened,
        context.passport_url,
        context.image_zoom,
        context.cancel,
        context.status,
    ) {
        return PointerOutcome::Consumed;
    }
    if crate::connect_wizard::dispatch_pointer(
        top_dialog,
        context.connect_dialog,
        context.hit.as_ref(),
        context.status,
        None,
    ) {
        apply_connect_outcome(&mut context);
        return PointerOutcome::Consumed;
    }
    if input_routing::dispatch_tool_detail_pointer(
        top_dialog,
        context.hit.as_ref(),
        context.tool_dialog,
        context.dialog_stack,
        context.tool_detail_dialog,
    ) {
        return PointerOutcome::Consumed;
    }
    if input_routing::dispatch_tool_summary_pointer(
        top_dialog,
        context.hit.as_ref(),
        open_tool_summary,
        context.cached.as_ref().map(|(_, projection)| projection),
        context
            .right_panel
            .chat
            .as_ref()
            .map(|chat| (&chat.id, &chat.projection)),
        context.dialog_stack,
        context.tool_dialog,
        context.tool_detail_dialog,
    ) {
        if open_tool_summary
            && matches!(
                context.hit,
                Some(view::Hit::ToolSummary(_) | view::Hit::SideToolSummary(_, _))
            )
        {
            context.transcript_selection.cancel();
        }
        return PointerOutcome::Consumed;
    }
    let model_override = context.settings_values.model.clone();
    let provider_override = context.settings_values.provider.clone();
    if context.git_jobs.dispatch_pointer(
        top_dialog,
        context.git_dialog,
        context.hit.clone(),
        git_dialog::InputContext {
            runtime: context.runtime,
            scope: context.scope,
            workspace: context.workspace,
            header: context.git_status,
            file_click: context.git_file_click,
        },
        context.runtime,
        context.dialog_stack,
        context.status,
        || {
            let selected_model = if model_override.is_empty() {
                context
                    .cached
                    .as_ref()
                    .map(|(_, projection)| projection)
                    .and_then(|item| item.model.as_deref())
                    .unwrap_or("")
            } else {
                &model_override
            };
            let selected_provider = if provider_override.is_empty() {
                context
                    .cached
                    .as_ref()
                    .map(|(_, projection)| projection)
                    .and_then(|item| item.provider.as_deref())
                    .unwrap_or("")
            } else {
                &provider_override
            };
            crate::run_policy::tui_run_options(
                *context.permission_mode,
                selected_model,
                selected_provider,
            )
        },
        Instant::now(),
    ) {
        return PointerOutcome::Consumed;
    }

    let selection_blocked = context
        .dialog_presence
        .with_question(context.question.is_some())
        .blocks_transcript_selection_with_question();
    if input_routing::open_context_from_pointer(
        context.hit.as_ref(),
        context.dialog_stack,
        context.context_dialog,
        context.runtime,
    ) {
        return PointerOutcome::Consumed;
    }
    if input_routing::open_provider_from_pointer(
        context.hit.as_ref(),
        context.dialog_stack,
        context.provider_dialog,
        context.settings_values.provider,
        context.settings_values.model,
        context.dialogue.logged_in,
    ) {
        return PointerOutcome::Consumed;
    }
    if ordinary_sidebar_session_fallback_enabled(context.sidebar.drawer())
        && let Some(view::Hit::SidebarSession(target)) = context.hit.as_ref()
    {
        session_lifecycle::commit_visible_session_selection(
            *target,
            context.sessions.len(),
            context.index,
            context.cached,
        );
        if let Some(active) = context.sessions.get(*context.index).map(|s| s.id.clone())
            && context
                .runtime
                .prune_empty_sessions(Some(&active))
                .unwrap_or(0)
                > 0
        {
            session_lifecycle::refresh_sessions_from(
                context.settings_values.picker_backend,
                context.sessions,
                context.index,
            );
        }
        return PointerOutcome::Consumed;
    }
    if settings::open_from_pointer(
        context.hit.as_ref(),
        context.dialog_stack,
        context.settings_dialog,
    ) {
        context.right_panel.control_owner = right_panel::ControlOwner::Main;
        return PointerOutcome::Consumed;
    }
    if let Some(project_index) = project_picker::project_pointer_row(context.hit.as_ref()) {
        project_picker::submit_project_pointer_row(
            project_index,
            context.project_picker,
            context.sessions,
            context.workspace,
            context.index,
            context.cached,
            context.dialog_stack,
            context.folder_picker,
        );
        return PointerOutcome::Consumed;
    }
    if context.transcript_selection.begin_for_transcript(
        (context.mouse.column, context.mouse.row),
        context.transcript,
        context.sidebar.drawer() != view::MobileDrawer::None,
        selection_blocked,
    ) {
        return PointerOutcome::Consumed;
    }
    if project_picker::open_from_pointer(
        context.hit.as_ref(),
        context.dialog_stack,
        context.project_picker,
    ) {
        return PointerOutcome::Consumed;
    }
    match context.session_coordinator.route_pointer(
        context.hit.as_ref(),
        context.dialog_stack,
        context.session_picker,
        context.sessions,
        context.index,
        context.session_id,
        |sessions, index| {
            if context.settings_values.local_backend {
                session_lifecycle::refresh_sessions_from(
                    context.settings_values.picker_backend,
                    sessions,
                    index,
                );
                *context.sessions_refresh_pending = false;
            }
        },
    ) {
        Some(session_picker::PointerRoute::Opened) => return PointerOutcome::Consumed,
        Some(session_picker::PointerRoute::Submit(row)) => {
            context.session_coordinator.submit(
                context.session_picker,
                context.sessions,
                session_picker::PickerSelection {
                    index: context.index,
                    cached: context.cached,
                },
                Some(row),
            );
            return PointerOutcome::Consumed;
        }
        None => {}
    }
    match session_lifecycle::ModeInput::route_pointer(
        context.hit.as_ref(),
        top_dialog,
        context.mode_menu,
        context.dialog_stack,
        context.cached.as_ref().map(|(_, projection)| projection),
        context.runtime,
        context.session_id,
        context.status,
    ) {
        session_lifecycle::ModePointerRoute::Continue => {}
        session_lifecycle::ModePointerRoute::Opened
        | session_lifecycle::ModePointerRoute::Submitted
        | session_lifecycle::ModePointerRoute::Consumed => return PointerOutcome::Consumed,
    }
    if input_routing::dispatch_context_pointer(
        context.hit.as_ref(),
        top_dialog,
        context.context_dialog.as_mut(),
        context.runtime,
    ) {
        return PointerOutcome::Consumed;
    }
    if top_dialog == Some(crate::dialogs::DialogId::Settings)
        && let Some(dialog) = context.settings_dialog.as_mut()
    {
        let outcome = crate::channels_wizard::handle_channels_pointer(
            dialog,
            context.hit.as_ref(),
            None,
            context.status,
        );
        if outcome == crate::channels_wizard::ChannelsInputOutcome::Consumed {
            return PointerOutcome::Consumed;
        }
    }
    let was_focus = settings::focus_mode();
    let main_owner = context.right_panel.dialog_owner_is_main(top_dialog);
    let previous_settings_permission = if main_owner {
        *context.permission_mode
    } else {
        context
            .right_panel
            .side_permission(*context.permission_mode)
            .unwrap_or(*context.permission_mode)
    };
    let mut settings_permission = previous_settings_permission;
    if settings::dispatch_pointer(
        context.hit.as_ref(),
        top_dialog,
        context.settings_dialog,
        context.dialog_stack,
        context.onboarding,
        context.runtime,
        settings::Values {
            reduce_motion: context.settings_values.reduce_motion,
            message_roles: context.settings_values.message_roles,
            permission: &mut settings_permission,
            hide_tools: context.settings_values.hide_tools,
            model: context.settings_values.model,
            provider: context.settings_values.provider,
        },
        context.status,
        main_owner,
        context.display_preferences,
    ) {
        if settings_permission != previous_settings_permission {
            if main_owner {
                *context.permission_mode = settings_permission;
                *context.status = traffic_controls::commit_main_mode(
                    previous_settings_permission,
                    settings_permission,
                    context.confirmed_permission,
                    context.display_preferences,
                );
            } else {
                *context.status = traffic_controls::commit_side_mode(
                    previous_settings_permission,
                    settings_permission,
                    *context.permission_mode,
                    context.right_panel,
                );
            }
        }
        if let Some(dialog) = context.settings_dialog.as_mut()
            && dialog.page == settings::SETTINGS_DAEMON_PAGE
        {
            if let Ok(enabled) = context.display_preferences.permission_shadow_evaluation() {
                dialog.daemon.permission_shadow_evaluation = enabled;
            }
            if let Ok(records) = context.display_preferences.permission_shadow_evaluations() {
                dialog.daemon.shadow_evaluations = records;
            }
        }
        if let Some(settings) = context.settings_dialog.as_ref()
            && settings.new_session.picking_model
            && context.provider_dialog.is_none()
        {
            let provider = settings.new_session.provider.clone();
            let model = settings.new_session.model.clone();
            context
                .dialog_stack
                .activate(crate::dialogs::DialogId::Provider);
            *context.provider_dialog = Some(provider_dialog::open_provider_dialog(
                &provider,
                &model,
                context.dialogue.logged_in,
            ));
            if let Some(dialog) = context.provider_dialog.as_mut() {
                context.provider_jobs.ensure_library(dialog, context.scope);
            }
        }
        let now_focus = settings::focus_mode();
        if now_focus != was_focus {
            context.sidebar.collapsed = now_focus;
            context.right_panel.set_collapsed(now_focus);
        }
        return PointerOutcome::Consumed;
    }
    if let Some(hit) = context.hit.as_ref()
        && context
            .settings_dialog
            .as_ref()
            .is_some_and(|settings| settings.new_session.picking_model)
        && let Some(dialog) = context.provider_dialog.as_mut()
    {
        match provider_dialog::pointer_action(dialog, hit, true) {
            Some(provider_dialog::PointerAction::CommitModel)
            | Some(provider_dialog::PointerAction::AwaitCrewConfirmation) => {
                if let Some((provider_id, model_id)) = provider_dialog::selected_model(dialog) {
                    *context.provider_dialog = None;
                    if let Some(settings) = context.settings_dialog.as_mut() {
                        settings::apply_picked_new_session_model(
                            settings,
                            context.display_preferences,
                            &provider_id,
                            &model_id,
                            context.status,
                        );
                    }
                }
                return PointerOutcome::Consumed;
            }
            Some(provider_dialog::PointerAction::ConfirmCrew) => {
                if let Some(confirmation) = dialog.confirmation.take() {
                    *context.provider_dialog = None;
                    if let Some(settings) = context.settings_dialog.as_mut() {
                        settings::apply_picked_new_session_model(
                            settings,
                            context.display_preferences,
                            "crewrouter",
                            &confirmation.model_id,
                            context.status,
                        );
                    }
                }
                return PointerOutcome::Consumed;
            }
            Some(provider_dialog::PointerAction::CancelCrew) => {
                dialog.confirmation = None;
                return PointerOutcome::Consumed;
            }
            Some(provider_dialog::PointerAction::LoadLibrary) => {
                context.provider_jobs.ensure_library(dialog, context.scope);
                return PointerOutcome::Consumed;
            }
            Some(provider_dialog::PointerAction::LoadModels { team, provider }) => {
                context
                    .provider_jobs
                    .load_models(dialog, team, provider, context.scope);
                return PointerOutcome::Consumed;
            }
            Some(provider_dialog::PointerAction::OpenCatalog)
            | Some(provider_dialog::PointerAction::SetupCrew)
            | Some(provider_dialog::PointerAction::Login)
            | Some(provider_dialog::PointerAction::Stay)
            | None => {
                // Fall through to the regular provider pointer handler below.
            }
        }
    }
    if theme_dialog::dispatch_pointer(
        top_dialog,
        context.hit.as_ref(),
        true,
        context.theme_dialog,
        context.status,
        context.display_preferences,
    ) {
        return PointerOutcome::Consumed;
    }
    if provider_dialog::dispatch_pointer(
        context.hit.as_ref(),
        provider_dialog::PointerContext {
            dialog: context.provider_dialog,
            add_dialog: context.add_provider_dialog,
            connect_dialog: context.connect_dialog,
            daemon: None,
            onboarding: context.onboarding,
            stack: context.dialog_stack,
            jobs: context.provider_jobs,
            scope: context.scope,
            panel: context.right_panel,
            provider: context.settings_values.provider,
            model: context.settings_values.model,
            runtime: context.runtime,
            session_id: context.session_id,
            workspace: Some(&workspace_preference),
            status: context.status,
        },
    ) {
        return PointerOutcome::Consumed;
    }
    if let Some(view::Hit::AddProviderAction(action)) = context.hit
        && let Some(dialog) = context.add_provider_dialog.as_mut()
    {
        match context
            .provider_jobs
            .handle_add_action(dialog, action, context.scope)
        {
            add_provider::KeyOutcome::Stay => {}
            add_provider::KeyOutcome::Close => *context.add_provider_dialog = None,
            add_provider::KeyOutcome::OpenBrowser(url) => blora_runtime::open_url(&url),
            add_provider::KeyOutcome::Saved(saved) => {
                *context.status = crate::accept_saved_provider(
                    saved,
                    context.settings_values.provider,
                    context.settings_values.model,
                    context.provider_dialog,
                    context.dialogue.logged_in,
                    Some(context.runtime),
                    context.session_id,
                    Some(&workspace_preference),
                );
                *context.add_provider_dialog = None;
            }
            add_provider::KeyOutcome::ModelConnected(message) => {
                *context.add_provider_dialog = None;
                crate::connect_wizard::refresh_model_half(context.connect_dialog);
                if let Some(dialog) = context.connect_dialog.as_mut() {
                    dialog.notice = Some(message.clone());
                }
                *context.status = message;
            }
        }
        return PointerOutcome::Consumed;
    }
    if add_provider::dispatch_pointer(
        context.hit.as_ref(),
        add_provider::PointerContext {
            dialog: context.add_provider_dialog,
            provider_override: context.settings_values.provider,
            model_override: context.settings_values.model,
            provider_dialog: context.provider_dialog,
            logged_in: context.dialogue.logged_in,
            runtime: Some(context.runtime),
            session_id: context.session_id,
            workspace: Some(&workspace_preference),
            status: context.status,
        },
    ) {
        return PointerOutcome::Consumed;
    }

    if let Some(view::Hit::Slash(index)) = context.hit {
        match slash::dispatch_pointer(
            slash::PointerInput {
                input: context.input,
                selected: context.slash_selected,
            },
            context.slash_hits,
            index,
            context.session_id.is_some(),
        ) {
            slash::PointerAction::Complete(_) => {}
            slash::PointerAction::Execute(command) => {
                return PointerOutcome::Submit(PendingSubmit::SlashCommand(command));
            }
            slash::PointerAction::Ignore => {}
        }
        return PointerOutcome::Consumed;
    }
    let (approval_consumed, approval_dirty) = approval_backend::resolve_pointer_and_dirty(
        context.runtime,
        context.hit.as_ref(),
        context.pending,
    );
    *context.approvals_dirty |= approval_dirty;
    if approval_consumed {
        return PointerOutcome::Consumed;
    }
    if session_lifecycle::dispatch_pointer_session_navigation(
        context.hit.as_ref(),
        context.index,
        context.sessions.as_slice(),
        context.cached,
    ) {
        return PointerOutcome::Consumed;
    }
    if terminal_session::request_cancel_from_pointer(
        context.hit.as_ref(),
        context.cancel,
        context.status,
    ) {
        return PointerOutcome::Consumed;
    }
    if traffic_controls::dispatch_permission_pointer(
        None,
        context.hit.as_ref(),
        true,
        context.permission_dialog,
        context.right_panel,
        context.permission_mode,
        context.right_panel.dialog_owner_is_main(top_dialog),
        context.confirmed_permission,
        Some(context.display_preferences),
        context.dialog_stack,
        context.status,
    ) {
        return PointerOutcome::Consumed;
    }
    if conversation::dismiss_notice_from_pointer(context.hit.as_ref(), context.notice) {
        return PointerOutcome::Consumed;
    }
    if context.hit == Some(view::Hit::Hint(view::HintAction::New)) {
        if view::is_empty_session(
            context.cached.as_ref().map(|(_, projection)| projection),
            context.sessions.get(*context.index),
        ) {
            *context.status = "当前已是新对话".to_owned();
        } else if let Some(next_permission) = session_lifecycle::create_new_session(
            context.runtime,
            context.settings_values.picker_backend,
            context.workspace,
            context.sessions,
            context.index,
            context.status,
        ) {
            *context.permission_mode = next_permission;
            *context.confirmed_permission = next_permission;
        }
        return PointerOutcome::Consumed;
    }
    if let Some(action) = conversation::dispatch_composer_hint(
        context.hit.as_ref(),
        context.input,
        context.slash_hits,
        context.slash_selected,
        context.notice,
    ) {
        return match action {
            conversation::ComposerHintAction::Submit => {
                PointerOutcome::Submit(PendingSubmit::Input(SubmitSource::Mouse))
            }
            _ => PointerOutcome::Consumed,
        };
    }
    if is_quit_hit(context.hit.as_ref()) {
        if !terminal_session::request_quit(context.cancel, || {
            context.right_panel.guard_file_leave()
        }) {
            return PointerOutcome::Consumed;
        }
        return PointerOutcome::Quit;
    }
    conversation::apply_non_composer_pointer_fallback(
        context.hit.as_ref(),
        context.input,
        context.slash_selected,
        context.notice,
    );
    PointerOutcome::Consumed
}

fn close_left_drawer_for_navigation(
    left_drawer_was_open: bool,
    drawer_animation: &mut interaction_state::DrawerAnimation,
    hit: Option<&view::Hit>,
    drawer_action: interaction_state::MobileDrawerMouseAction,
    session_count: usize,
    index: &mut usize,
    cached: &mut Option<(SessionId, blora_session::SessionProjection)>,
) -> bool {
    if !left_drawer_was_open {
        return false;
    }
    match hit {
        Some(view::Hit::SidebarSession(_)) => {
            session_lifecycle::commit_drawer_session_action(
                drawer_action,
                session_count,
                index,
                cached,
            );
            interaction_state::animate_drawer_close(drawer_animation, Instant::now());
            true
        }
        Some(
            view::Hit::Hint(view::HintAction::New)
            | view::Hit::SessionPicker
            | view::Hit::ProjectPicker
            | view::Hit::SidebarSettings
            | view::Hit::SettingsBack,
        ) => {
            interaction_state::animate_drawer_close(drawer_animation, Instant::now());
            false
        }
        _ => false,
    }
}

fn ordinary_sidebar_session_fallback_enabled(drawer: view::MobileDrawer) -> bool {
    drawer == view::MobileDrawer::None
}

fn is_quit_hit(hit: Option<&view::Hit>) -> bool {
    hit == Some(&view::Hit::Hint(view::HintAction::Quit))
}

/// Report whether a transcript summary click should open its tool dialog. A
/// click is ignored while a tool modal is already open.
pub(super) fn register_tool_summary_click(
    click: &mut ToolSummaryClick,
    hit: Option<&view::Hit>,
    tool_dialog_open: bool,
    detail_dialog_open: bool,
    now: Instant,
) -> bool {
    if tool_dialog_open || detail_dialog_open {
        click.register(None, now);
        false
    } else {
        click.register(hit, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drawer_navigation_commits_selection_before_closing_animation() {
        let mut sidebar = view::SidebarState::default();
        let mut animation = interaction_state::DrawerAnimation::default();
        interaction_state::apply_drawer_transition(
            &mut sidebar,
            &mut animation,
            view::MobileDrawer::Left,
            Instant::now(),
        );
        let mut index = 0;
        let mut cached = None;
        assert!(close_left_drawer_for_navigation(
            true,
            &mut animation,
            Some(&view::Hit::SidebarSession(1)),
            interaction_state::MobileDrawerMouseAction::SelectSession(1),
            2,
            &mut index,
            &mut cached,
        ));
        assert_eq!(index, 1);
        assert!(animation.active(Instant::now()));
        assert_eq!(animation.to, 0.0);
    }

    #[test]
    fn summary_clicks_open_without_a_tool_modal_and_stay_blocked_behind_one() {
        let now = Instant::now();
        let hit = view::Hit::ToolSummary(vec![0]);
        let mut click = ToolSummaryClick::default();
        assert!(register_tool_summary_click(
            &mut click,
            Some(&hit),
            false,
            false,
            now,
        ));
        assert!(!register_tool_summary_click(
            &mut click,
            Some(&hit),
            true,
            false,
            now,
        ));
        assert!(!register_tool_summary_click(
            &mut click,
            Some(&hit),
            false,
            true,
            now,
        ));
        assert!(register_tool_summary_click(
            &mut click,
            Some(&hit),
            false,
            false,
            now,
        ));
        assert!(!register_tool_summary_click(
            &mut click, None, false, false, now
        ));
    }

    #[test]
    fn ordinary_sidebar_fallback_waits_for_drawer_selection_to_finish() {
        assert!(!ordinary_sidebar_session_fallback_enabled(
            view::MobileDrawer::Left
        ));
        assert!(ordinary_sidebar_session_fallback_enabled(
            view::MobileDrawer::None
        ));
    }

    #[test]
    fn quit_fallback_is_limited_to_the_quit_hint() {
        assert!(is_quit_hit(Some(&view::Hit::Hint(view::HintAction::Quit))));
        assert!(!is_quit_hit(Some(&view::Hit::Hint(view::HintAction::Send))));
        assert!(!is_quit_hit(None));
    }
}
