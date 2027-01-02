// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Terminal UI. Renders session projections, never provider payloads.

pub mod add_provider;
use add_provider::accept_saved_provider;
mod appearance_prefs;
mod approval_backend;
mod clipboard;
mod conversation;
pub(crate) use clipboard::{copy_last_assistant, copy_text_to_clipboard, read_clipboard_text};
mod crewrouter;
pub mod daemon_client;
mod daemon_projection;
pub mod daemon_ui;
mod dialogs;
pub mod display_preferences;
mod event_pump;
mod event_routing;
mod foreground_run;
mod frame_coordinator;
mod group_timeline_sync;
mod update_settings;
use foreground_run::{Draft, ForegroundRun, RunTarget, SubmitCommit, commit_submit_outcome};
mod git_dialog;
mod git_status;
mod i18n;
mod slash_outcome;
pub(crate) use git_dialog::selected_git_paths;
use git_dialog::toggle_git_file;
use git_status::parse_git_status;
use slash_outcome::{SlashOutcome, panel};
mod inbox;
mod input_routing;
mod interaction_state;
use input_routing::{PasteTargets, route_paste};
mod main_daemon;
mod main_daemon_git;
mod main_keyboard;
mod main_pointer;
mod mcp_dialog_actions;
mod media;
mod traffic_controls;
pub(crate) use interaction_state::TOOL_SUMMARY_DOUBLE_CLICK;
pub(crate) use interaction_state::global_quit;
use interaction_state::{DrawerAnimation, ScrollAnimation, ToolSummaryClick, TranscriptSelection};
mod github_settings;
mod markdown;
mod network_settings;
mod onboarding;
mod project_picker;
mod provider_dialog;
mod provider_jobs;
mod run_result;
#[cfg(test)]
pub(crate) use project_picker::project_paths;
use provider_dialog::{open_provider_dialog, startup_account};
mod question;
mod right_panel;
mod right_terminal;
mod run_policy;
mod selection;
pub mod session_actions;
mod session_lifecycle;
use session_lifecycle::initialize_sessions;
pub(crate) use session_lifecycle::{
    commit_visible_session_selection, create_session, refresh_sessions_from,
};
mod session_mentions;
mod session_picker;
pub mod session_snapshot_view;
pub mod session_usage;
mod settings;
mod side_jobs;
use settings::apply_settings;
#[cfg(test)]
use settings::apply_settings_row;
mod slash;
mod slash_commands;
mod slash_support;
pub(crate) use slash_commands::split_slash;
use slash_commands::{SlashContext, slash};
mod channels_wizard;
mod connect_wizard;
mod snowluma_wizard;
mod terminal_image;
mod terminal_session;
mod theme;
mod theme_dialog;
mod video;
use theme_dialog::{apply_theme_pref, cancel_theme_dialog, open_theme_dialog};
pub mod usage_backend;
mod usage_stats;
mod view;
mod web_access;
mod web_settings;

use dialogs::{DialogId, DialogStack};

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use blora_policy::PermissionMode;
use blora_runtime::{CancelToken, RunOptions, Runtime};
use blora_storage::CreateTask;
use blora_types::{AgentId, Mode, Result, SessionId, TaskId};
use crossterm::cursor::Hide;
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use crossterm::execute;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use terminal_session::TerminalSession;

use run_policy::tui_run_options;

pub fn run(runtime: &Runtime, workspace: &Path) -> Result<()> {
    run_main(Some(runtime), None, workspace)
}

pub fn run_daemon(client: daemon_client::DaemonClient) -> Result<()> {
    run_main(None, Some(client), Path::new("."))
}

fn run_main(
    runtime: Option<&Runtime>,
    client: Option<daemon_client::DaemonClient>,
    workspace: &Path,
) -> Result<()> {
    let _ = i18n::init();
    let mut daemon_ui = main_daemon::Ui::default();
    let event_pump = event_pump::EventPump::new();
    let background_wake_sender = event_pump.wake_sender();
    let daemon = client
        .as_ref()
        .cloned()
        .map(|client| main_daemon::MainDaemon::spawn(client, background_wake_sender.clone()));
    let passport_url: Option<String> = None;
    let mut passport_browser_opened = false;
    // Legacy dialog chrome remains available to the shared dialog helpers.
    let mut dialog_stack = DialogStack::default();
    let mut dialog_visuals = dialogs::DialogVisuals::default();
    let mut passport_dialog: Option<view::PassportDialog> = None;
    // Model-provider switch dialog opened via `/provider`.
    let mut provider_dialog: Option<view::ProviderDialog> = None;
    let mut add_provider_dialog: Option<view::AddProviderDialog> = None;
    let mut theme_dialog: Option<view::ThemeDialog> = None;
    let mut connect_dialog: Option<view::ConnectDialog> = None;
    let mut settings_dialog: Option<view::SettingsDialog> = None;
    let mut harness_dialog: Option<view::HarnessDialog> = None;
    let mut mcp_dialog: Option<view::McpDialog> = None;
    let mut permission_dialog: Option<view::PermissionDialog> = None;
    let mut context_dialog: Option<view::ContextDialog> = None;
    let mut tool_dialog: Option<view::ToolDialog> = None;
    let mut tool_detail_dialog: Option<view::ToolDetailDialog> = None;
    let mut git_dialog: Option<view::GitDialog> = None;
    let mut git_file_click = git_dialog::FileClickState::default();
    let mut mode_menu: Option<view::ModeMenu> = None;
    let mut project_picker: Option<view::ProjectPicker> = None;
    let mut folder_picker: Option<view::FolderPicker> = None;
    let mut question_dialog: Option<question::QuestionForm> = None;
    let mut session_picker: Option<view::SessionPicker> = None;
    let session_coordinator =
        session_picker::PickerCoordinator::new_with_wake(2, background_wake_sender.clone());
    let mut provider_jobs = provider_jobs::ProviderJobs::default();
    provider_jobs.attach_daemon(client.clone());
    provider_jobs.set_wake(background_wake_sender.clone());
    connect_wizard::set_connector_wake(background_wake_sender.clone());
    channels_wizard::set_channels_wake(background_wake_sender.clone());
    // CrewRouter account state drives the default provider and identity label.
    let cached_preferences: Option<display_preferences::CachedDisplayPreferences> = client
        .as_ref()
        .map(|client| display_preferences::CachedDisplayPreferences::from_client(client.clone()));
    let preferences: &dyn display_preferences::DisplayPreferencesBackend =
        match (runtime, cached_preferences.as_ref(), client.as_ref()) {
            (Some(runtime), _, _) => runtime,
            (None, Some(cached), _) => cached,
            (None, None, Some(client)) => client,
            _ => unreachable!("exactly one TUI backend is required"),
        };
    let mut reduce_motion = preferences.reduce_motion().unwrap_or(false);
    let mut message_roles = preferences.message_roles().unwrap_or(true);
    let loaded_appearance = appearance_prefs::load_and_apply(preferences);
    let startup = startup_account(workspace);
    let mut account_logged_in = startup.logged_in;
    let mut account_username = if account_logged_in {
        startup.username
    } else {
        provider_dialog::fallback_username(workspace)
    };
    let mut account_needs_login = !account_logged_in;
    let account_startup_error = startup.error;
    let mut onboarding = if let Some(runtime) = runtime {
        onboarding::initialize(runtime, account_logged_in)?
    } else {
        None
    };
    if onboarding.is_some() {
        dialog_stack.activate(DialogId::Onboarding);
    }
    if let Some(guide) = onboarding.as_mut()
        && let Some(error) = account_startup_error.as_ref()
    {
        guide.error(error.clone());
    }
    let picker_backend: &dyn session_picker::SessionPickerBackend = match (runtime, client.as_ref())
    {
        (Some(runtime), None) => runtime,
        (None, Some(client)) => client,
        _ => unreachable!("exactly one TUI backend is required"),
    };
    let (mut sessions, initial_daemon_command) =
        initialize_sessions(picker_backend, runtime, workspace)?;
    let mut index = session_lifecycle::initial_session_index(&sessions);
    let (presentation_env_model, presentation_env_provider) =
        frame_coordinator::environment_presentation();
    if let (Some(daemon), Some(command)) = (&daemon, initial_daemon_command) {
        daemon_ui
            .dispatch(daemon, command)
            .map_err(blora_types::BloraError::Other)?;
    }
    let (_terminal_session, mut stdout) =
        TerminalSession::enter().map_err(blora_types::BloraError::exec)?;
    event_pump.start_terminal_reader();
    if let Some(runtime) = runtime {
        event_pump.start_runtime_watcher(runtime);
    }
    let mut terminal_colors = theme::TerminalColorSync::default();
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend).map_err(blora_types::BloraError::exec)?;
    let (mut permission_mode, permission_load_warning) = match preferences.permission_mode() {
        Ok(Some(mode)) => (mode, None),
        Ok(None) => (PermissionMode::Auto, None),
        Err(error) => (
            PermissionMode::Auto,
            Some(format!("读取权限模式偏好失败，已回退到自动模式：{error}")),
        ),
    };
    let mut confirmed_permission = permission_mode;
    let mut input = String::new();
    let mut input_history = conversation::InputHistory::default();
    let mut paste_preview: Option<String> = None;
    let mut draft_attachments = clipboard::DraftAttachments::new();
    let mut image_zoom: Option<view::ImageZoomDialog> = None;
    let startup_warning = if let Some(warning) = permission_load_warning {
        Some(warning)
    } else if permission_mode == PermissionMode::Yolo {
        Some(format!(
            "⚠ {} · 跳过操作审批",
            i18n::permission_changed(permission_mode)
        ))
    } else {
        None
    };
    let account_status = account_needs_login.then(|| {
        account_startup_error
            .clone()
            .unwrap_or_else(|| "尚未连接 CrewRouter 账号，请执行 /login 登录".to_owned())
    });
    let mut status = if daemon.is_some() {
        if let Some(warning) = startup_warning.as_ref() {
            daemon_ui.set_permission_startup_warning(warning.clone());
        }
        if let Some(error) = account_status.as_ref() {
            daemon_ui.set_passport_startup_error(error.clone());
        }
        "Daemon 主界面 · /sessions 选择 · /new 新建 · /quit 退出".to_owned()
    } else {
        [startup_warning, account_status]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut scroll = 0usize;
    let mut scroll_animation = ScrollAnimation::default();
    let mut sidebar = view::SidebarState::default();
    sidebar.collapsed = settings::focus_mode();
    let mut drawer_animation = DrawerAnimation::default();
    let mut right_panel = right_panel::RightPanel::default();
    right_panel.set_collapsed(settings::focus_mode());
    right_panel.set_chat_wake(background_wake_sender.clone());
    let mut search: Option<String> = None;
    let mut hide_tools = loaded_appearance.hide_tools;
    let mut mentions = session_mentions::SessionMentions::default();
    let mut slash_selected = 0usize;
    let mut last_slash_token = String::new();
    let mut model_override = String::new();
    let mut provider_override = String::new();
    let mut applied_projection_routing: Option<(SessionId, String, String)> = None;
    let mut git_status: Option<view::GitStatusInfo> = None;
    let mut notice: Option<String> = None;
    let mut tick = 0u64;
    let mut window_title = terminal_session::WindowTitle::default();
    let mut last_routing_session: Option<SessionId> = None;
    let mut last_workspace: Option<String> = None;
    let mut selected_session_id: Option<SessionId> = None;
    let mut active_workspace = workspace.to_path_buf();
    let mut workspace_key = slash_support::workspace_preference_key(&active_workspace);
    let mut workspace_sync_pending = true;
    let mut sessions_refresh_pending = true;
    let mut projection_refresh_pending = true;
    let mut approvals_dirty = true;
    let mut pending_runtime_wake: Option<event_pump::RuntimeWake> = None;
    let mut approval_cache_key: Option<approval_backend::ApprovalCacheKey> = None;
    let mut pending: Vec<approval_backend::ApprovalSummary> = Vec::new();
    let mut dialog_session: Option<SessionId> = None;
    let mut mcp_session: Option<SessionId> = None;
    let mut pointer: Option<(u16, u16)> = None;
    let mut terminal_size = terminal.size().map_err(blora_types::BloraError::exec)?;
    let mut transcript_selection = TranscriptSelection::default();
    let mut divider_drag = interaction_state::DividerDrag::default();
    let mut tool_summary_click = ToolSummaryClick::default();
    let mut hits = view::HitMap::default();
    let mut transcript_cache = view::TranscriptCache::default();
    let mut content_animation = view::ContentAnimation::default();
    content_animation.start_intro(Instant::now());
    let mut cancel = CancelToken::new();
    let mut cached: Option<(SessionId, blora_session::SessionProjection)> = None;
    let mut video_playback: Option<video::VideoPlayback> = None;
    let mut gif_playback: std::collections::HashMap<PathBuf, video::GifPlayback> =
        std::collections::HashMap::new();
    let mut gif_failed: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    let mut last_media_protocol: Option<terminal_image::ImageProtocol> = None;
    let mut last_media_mode: Option<video::InlineVideoMode> = None;
    let mut last_media_session: Option<String> = None;
    let result = thread::scope(|scope| -> Result<()> {
        provider_jobs.prefetch_model_names(scope);
        let _right_cancel = right_panel.cancel_guard();
        let mut session_job = session_picker::PickerJob::new();
        let mut git_jobs = git_dialog::GitJobs::default();
        git_jobs.set_wake(background_wake_sender.clone());
        let mut foreground = ForegroundRun::default();
        foreground.set_wake(background_wake_sender.clone());
        let mut side_jobs = side_jobs::SideJobs::default();
        let mut git_frame =
            git_status::GitFrameCoordinator::new_with_wake(background_wake_sender.clone());
        let mut mcp_refresh = mcp_dialog_actions::LocalMcpRefresh::default();
        let mut group_timeline_sync = group_timeline_sync::GroupTimelineSync::start(
            scope,
            runtime,
            client.as_ref(),
            background_wake_sender.clone(),
        );
        let (update_notice_tx, update_notice_rx) =
            std::sync::mpsc::channel::<(String, Option<String>)>();
        let mut next_update_check = std::time::Instant::now() + std::time::Duration::from_secs(45);
        let mut last_announced_update: Option<String> = None;
        let mut needs_redraw = true;
        let ui_frame_interval = Duration::from_millis(16);
        let stream_frame_interval = Duration::from_millis(66);
        let mut current_frame_interval;
        let mut last_draw_at = Instant::now() - ui_frame_interval;
        if let Some(daemon) = &daemon {
            let _ = daemon_ui.dispatch(daemon, main_daemon::Command::LoadSettings);
        }
        loop {
            for (sync_session_id, maybe_records) in group_timeline_sync.poll() {
                if selected_session_id.as_ref() == Some(&sync_session_id) {
                    match maybe_records {
                        Some(records) => {
                            transcript_cache.set_group_timeline(records);
                            // Group timeline records are rendered via TranscriptCache; do not
                            // mark model projection dirty or we would thrash run transcripts.
                            needs_redraw = true;
                        }
                        None => {
                            transcript_cache.clear_group_timeline();
                            needs_redraw = true;
                        }
                    }
                }
            }
            let _ = traffic_controls::prepare_loop_permission_state_with_settings(
                permission_mode,
                &mut confirmed_permission,
                &mut right_panel,
                provider_dialog.is_some(),
                add_provider_dialog.is_some(),
                permission_dialog.is_some(),
                context_dialog.is_some(),
                settings_dialog.is_some(),
                &mut dialog_stack,
            );
            if let Some(wake) = pending_runtime_wake.take() {
                if wake.sessions_list_dirty {
                    sessions_refresh_pending = true;
                }
                let affects_selected = selected_session_id
                    .as_ref()
                    .is_none_or(|session_id| wake.affects_session(session_id));
                if wake.projection_dirty && affects_selected {
                    let applied = runtime.is_some()
                        && !wake.resync_required
                        && !wake.multiple_sessions
                        && apply_runtime_wake_directly(
                            &mut cached,
                            selected_session_id.as_ref(),
                            &wake,
                        );
                    if applied {
                        needs_redraw = true;
                    } else {
                        projection_refresh_pending = true;
                    }
                    if wake.multiple_sessions {
                        right_panel.mark_chat_projection_dirty();
                    } else if let Some(session_id) = wake.session_id.as_ref() {
                        right_panel.mark_chat_projection_dirty_for_session(session_id);
                    }
                }
                if wake.approvals_dirty {
                    approvals_dirty = true;
                    approval_cache_key = None;
                }
            }
            let mut sessions_changed = false;
            let mut drain_resync_required = false;
            if let Some(daemon) = &daemon {
                if std::time::Instant::now() >= next_update_check {
                    next_update_check =
                        std::time::Instant::now() + std::time::Duration::from_secs(5 * 60);
                    let client = daemon.client.clone();
                    let tx = update_notice_tx.clone();
                    scope.spawn(move || {
                        if let Ok(status) = client.update_status() {
                            if let Some(staged) = status.runtime.staged_version {
                                if status.config.mode.to_string() != "off" {
                                    let _ = tx.send((
                                        staged.clone(),
                                        Some(format!("新版本 {staged} 已下载校验，空闲时自动生效；输入 /update 可立即安装")),
                                    ));
                                }
                            } else if let Some(av) = status.runtime.available_version {
                                if status.config.mode.to_string() == "notify" {
                                    let _ = tx.send((
                                        av.clone(),
                                        Some(format!("发现新版本 {av}，输入 /update 查看并安装")),
                                    ));
                                }
                            }
                        }
                    });
                }
                while let Ok((version, text)) = update_notice_rx.try_recv() {
                    if last_announced_update.as_deref() != Some(version.as_str()) {
                        last_announced_update = Some(version);
                        if let Some(text) = text {
                            if notice.is_none() {
                                notice = Some(text);
                            }
                            needs_redraw = true;
                        }
                    }
                }
                let drained = daemon_ui.drain(
                    daemon,
                    &mut input,
                    &mut sessions,
                    &mut index,
                    &mut cached,
                    &mut status,
                    &mut notice,
                    &mut settings_dialog,
                    &mut mcp_dialog,
                    &mut right_panel,
                    &mut sidebar,
                    &mut context_dialog,
                    &mut git_dialog,
                    &mut git_status,
                    &mut provider_override,
                    &mut model_override,
                );
                daemon_ui.poll_side_chat_open(daemon, &mut right_panel, &sessions);
                if drained.exit {
                    break Ok(());
                }
                if drained.changed {
                    needs_redraw = true;
                }
                if drained.sessions_changed {
                    sessions_changed = true;
                }
                drain_resync_required |= drained.projection_resync_required;
                if drained.projection_resync_required {
                    let _ = daemon_ui.dispatch(daemon, main_daemon::Command::Refresh);
                }
            } else if sessions_refresh_pending {
                if let Ok(list) = picker_backend.session_summaries() {
                    sessions_changed = session_lifecycle::apply_session_refresh_if_changed(
                        &mut sessions,
                        &mut index,
                        list,
                    );
                }
                sessions_refresh_pending = false;
            }
            let provider_drain = provider_jobs.drain(
                scope,
                add_provider_dialog.as_mut(),
                provider_dialog.as_mut(),
            );
            if provider_drain.changed {
                needs_redraw = true;
            }
            if let Some(message) = provider_drain.status {
                status = message.clone();
                if let Some(dialog) = connect_dialog.as_mut() {
                    dialog.notice = Some(message);
                }
                needs_redraw = true;
            }
            if let Some(message) = provider_drain.model_connected {
                status = message.clone();
                add_provider_dialog = None;
                connect_wizard::refresh_model_half(&mut connect_dialog);
                if let Some(dialog) = connect_dialog.as_mut() {
                    dialog.notice = Some(message);
                }
                needs_redraw = true;
            }
            let connect_service =
                connect_wizard::service_connect_dialog(connect_dialog.as_mut(), client.as_ref());
            if connect_service.changed {
                needs_redraw = true;
            }
            if let Some(message) = connect_service.status {
                status = message;
                needs_redraw = true;
            }
            let group_active = settings_dialog
                .as_ref()
                .is_some_and(|d| d.page == settings::GROUP_SETTINGS_PAGE);
            let channels_active = settings_dialog.is_some();
            let channels_service = channels_wizard::service_channels_state(
                settings_dialog.as_mut().map(|d| &mut d.channels),
                client.as_ref(),
                channels_active,
                group_active,
            );
            if channels_service.changed {
                needs_redraw = true;
            }
            if let Some(message) = channels_service.status {
                status = message;
                needs_redraw = true;
            }
            if let Some(saved) = provider_drain.saved {
                let workspace_key = sessions
                    .get(index)
                    .map(|session| {
                        slash_support::workspace_preference_key(Path::new(&session.workspace_path))
                    })
                    .unwrap_or_else(|| slash_support::workspace_preference_key(workspace));
                status = accept_saved_provider(
                    saved,
                    &mut provider_override,
                    &mut model_override,
                    &mut provider_dialog,
                    account_logged_in,
                    runtime,
                    sessions.get(index).map(|s| &s.id),
                    Some(&workspace_key),
                );
                add_provider_dialog = None;
                needs_redraw = true;
            }
            session_picker::poll_picker_job(
                &session_coordinator,
                scope,
                picker_backend,
                session_picker.as_mut(),
                &sessions,
                &mut session_job,
            );
            if let Some(guide) = onboarding.as_mut() {
                onboarding::poll_and_apply_login(
                    guide,
                    onboarding::LoginState {
                        logged_in: &mut account_logged_in,
                        username: &mut account_username,
                        needs_login: &mut account_needs_login,
                        status: &mut status,
                        provider: &mut provider_dialog,
                        provider_override: &provider_override,
                        model_override: &model_override,
                    },
                );
            }
            let dialog_presence = dialogs::DialogPresence {
                project: project_picker.is_some(),
                folder: folder_picker.is_some(),
                session: session_picker.is_some(),
                mode: mode_menu.is_some(),
                git: git_dialog.is_some(),
                tool_detail: tool_detail_dialog.is_some(),
                tool: tool_dialog.is_some(),
                passport: passport_dialog.is_some(),
                add_provider: add_provider_dialog.is_some(),
                theme: theme_dialog.is_some(),
                connect: connect_dialog.is_some(),
                provider: provider_dialog.is_some(),
                context: context_dialog.is_some(),
                harness: harness_dialog.is_some(),
                mcp: mcp_dialog.is_some(),
                permission: permission_dialog.is_some(),
                settings: settings_dialog.is_some(),
                onboarding: onboarding.is_some(),
                question: false,
                image_zoom: image_zoom.is_some(),
            };
            let mut live_dialogs = dialogs::sync_live_dialogs(dialog_presence, &mut dialog_stack);
            let current_session_id = sessions.get(index).map(|item| &item.id);
            if selected_session_id.as_ref() != current_session_id {
                selected_session_id = current_session_id.cloned();
                group_timeline_sync.set_target(selected_session_id.as_ref());
                active_workspace = sessions
                    .get(index)
                    .map(|session| PathBuf::from(&session.workspace_path))
                    .unwrap_or_else(|| workspace.to_path_buf());
                let next_workspace_key = slash_support::workspace_preference_key(&active_workspace);
                if workspace_key != next_workspace_key {
                    workspace_key = next_workspace_key;
                    workspace_sync_pending = true;
                }
            }
            let size = terminal_size;
            drawer_animation.close_if_unavailable(
                &sidebar,
                size.width,
                size.height,
                Instant::now(),
            );
            let drawer_open = sidebar.drawer() != view::MobileDrawer::None;
            frame_coordinator::sync_right_panel_frame(
                &mut right_panel,
                &mut sidebar,
                &mut drawer_animation,
                frame_coordinator::RightPanelFrameInput {
                    runtime,
                    workspace: &active_workspace,
                    terminal: ratatui::layout::Rect::new(0, 0, size.width, size.height),
                    drawer_open,
                    permission: permission_mode,
                    model: &model_override,
                    provider: &provider_override,
                    reduce_motion,
                    now: Instant::now(),
                    projection: cached.as_ref().map(|(_, projection)| projection),
                },
            );
            if runtime.is_none()
                && let Some(client) = client.as_ref()
            {
                right_panel.sync_daemon(
                    client,
                    permission_mode,
                    &model_override,
                    &provider_override,
                    Some(&background_wake_sender),
                    Instant::now(),
                    right_panel.chat.is_some(),
                );
            }
            if right_panel.take_redraw_request() {
                needs_redraw = true;
            }
            if right_panel.poll_media(dialog_stack.top().is_some()) {
                needs_redraw = true;
            }
            if let Some(request) = right_panel.take_media_request() {
                match request {
                    right_panel::MediaRequest::Zoom { path, label } => {
                        image_zoom = Some(view::ImageZoomDialog::new(view::ImageTarget::image(
                            path, label,
                        )));
                        dialog_stack.activate(crate::dialogs::DialogId::ImageZoom);
                        needs_redraw = true;
                    }
                }
            }
            if let Some(zoom) = image_zoom.as_mut() {
                let area =
                    ratatui::layout::Rect::new(0, 0, terminal_size.width, terminal_size.height);
                if zoom.poll_animation(area, Instant::now(), reduce_motion) {
                    needs_redraw = true;
                }
            }
            let session_id = selected_session_id.clone();
            group_timeline_sync.set_target(session_id.as_ref());
            if mcp_session.as_ref() != session_id.as_ref() {
                mcp_session = session_id.clone();
                mcp_dialog = None;
                mcp_refresh.reset();
            }
            if mcp_dialog.is_none() {
                mcp_refresh.reset();
            }
            if let Some(dialog) = mcp_dialog.as_mut() {
                if dialog.refresh_requested {
                    if mcp_refresh.waiting() {
                        mcp_refresh.request_pending(dialog);
                    } else if let Some(runtime) = runtime {
                        mcp_refresh.start(
                            dialog,
                            runtime,
                            session_id.clone(),
                            &active_workspace,
                            &background_wake_sender,
                        );
                    } else if let Some(daemon) = &daemon {
                        dialog.refresh_requested = false;
                        dialog.begin_refresh();
                        if let Some(id) = session_id.clone()
                            && let Err(error) =
                                daemon_ui.dispatch(daemon, main_daemon::Command::McpStatus(id))
                        {
                            dialog.finish_refresh_error(error);
                        }
                    } else {
                        dialog.refresh_requested = false;
                        dialog.finish_refresh_error("未连接到执行端".into());
                    }
                }
                if dialog.open_config_requested {
                    dialog.open_config_requested = false;
                    if runtime.is_some() {
                        match right_panel.open_local_mcp_config(&active_workspace) {
                            Ok(()) => {
                                status = format!("编辑 {} · Ctrl+S 保存", view::MCP_CONFIG_PATH);
                                mcp_dialog = None;
                                mcp_refresh.reset();
                            }
                            Err(error) => status = error,
                        }
                    } else if let Some(daemon) = &daemon {
                        if let Some(id) = session_id.clone() {
                            if let Err(error) = daemon_ui.dispatch(
                                daemon,
                                main_daemon::Command::Open(id, view::MCP_CONFIG_PATH.to_owned()),
                            ) {
                                status = error;
                            }
                        } else {
                            status = "当前没有活动会话".into();
                        }
                    }
                }
            }
            if let Some(runtime) = runtime {
                foreground.recheck(scope, runtime, &cancel, &mut status);
            }
            if mcp_refresh.poll(
                &mut mcp_dialog,
                session_id.as_ref(),
                &active_workspace,
                runtime,
                &background_wake_sender,
            ) {
                needs_redraw = true;
            }
            let mut close_settings_on_session_change = false;
            if let Some(dialog) = settings_dialog.as_mut() {
                let changed = dialog.web_session != session_id;
                if changed {
                    close_settings_on_session_change =
                        dialog.web_session.is_some() && session_id.is_some();
                    dialog.web_session = session_id.clone();
                    dialog.web_status = None;
                    dialog.web_editor = Default::default();
                }
                let update = dialog.take_web_update();
                if let Some(id) = session_id.as_ref()
                    && (changed || update.is_some())
                {
                    needs_redraw = true;
                    if let Some(runtime) = runtime {
                        let result = match update {
                            Some(body) => runtime.set_web_access(id, &body),
                            None => runtime.web_access_status(id),
                        };
                        dialog.finish_web(result.map_err(|err| err.to_string()));
                    } else if let Some(daemon) = &daemon {
                        if let Err(error) = daemon_ui
                            .dispatch(daemon, main_daemon::Command::WebStatus(id.clone(), update))
                        {
                            dialog.finish_web(Err(error));
                        }
                    } else {
                        dialog.finish_web(Err("未连接到执行端".into()));
                    }
                }
                let network_action = dialog.take_network_action();
                if let Some(action) = network_action {
                    needs_redraw = true;
                    if let Some(daemon) = &daemon {
                        if let Err(error) =
                            daemon_ui.dispatch(daemon, main_daemon::Command::NetworkAction(action))
                        {
                            dialog.finish_network_action(Err(error));
                        }
                    } else {
                        dialog.finish_network_action(Err("网络操作仅支持 Daemon 模式".into()));
                    }
                }
                dialog.github_editor.sync_session(session_id.clone());
                if dialog.page == crate::github_settings::PAGE
                    && let Some(request) = dialog.github_editor.take_request()
                {
                    needs_redraw = true;
                    let kind = request.kind();
                    if let (Some(daemon), Some(id)) = (&daemon, session_id.clone()) {
                        if let Err(error) = daemon_ui
                            .dispatch(daemon, main_daemon::Command::GithubWorkflow(id, request))
                        {
                            dialog.github_editor.finish(kind, Err(error));
                        }
                    } else {
                        dialog.github_editor.finish(
                            kind,
                            Err("GitHub 工作流配置需要连接 Daemon 并打开会话".into()),
                        );
                    }
                }
                let network_reload = dialog.take_network_reload();
                let network_update = dialog.take_network_update();
                if network_reload || network_update.is_some() {
                    needs_redraw = true;
                    if let Some(daemon) = &daemon {
                        let update = if network_reload { None } else { network_update };
                        if let Err(error) =
                            daemon_ui.dispatch(daemon, main_daemon::Command::NetworkStatus(update))
                        {
                            dialog.finish_network(Err(error));
                        }
                    } else {
                        dialog.finish_network(Err("网络设置仅支持 Daemon 模式".into()));
                    }
                }
            }
            if close_settings_on_session_change {
                // Switching sessions from the settings page opens that
                // session instead of leaving the page open in front of it.
                settings_dialog = None;
            }
            session_lifecycle::reset_session_scoped_dialogs(
                &mut dialog_session,
                session_id.as_ref(),
                &mut git_dialog,
                &mut tool_dialog,
                &mut tool_detail_dialog,
                &mut context_dialog,
                &mut harness_dialog,
                &mut question_dialog,
                &mut git_file_click,
                git_jobs.coordinator(),
                &mut live_dialogs,
                &mut dialog_stack,
                &mut dialog_visuals,
            );
            let previous_projection_session = cached.as_ref().map(|(id, _)| id);
            projection_refresh_pending |= drain_resync_required;
            let refresh_projection = runtime.is_some()
                && (projection_refresh_pending
                    || previous_projection_session != session_id.as_ref());
            let session_frame = session_lifecycle::sync_selected_session_frame_detail(
                runtime,
                session_id.as_ref(),
                &mut cached,
                &mut last_routing_session,
                &mut provider_override,
                &mut model_override,
                refresh_projection,
            );
            projection_refresh_pending = false;
            let projection = cached.as_ref().map(|(_, projection)| projection);
            if session_lifecycle::sync_projection_routing(
                session_id.as_ref(),
                projection,
                &mut applied_projection_routing,
                &mut provider_override,
                &mut model_override,
            ) {
                needs_redraw = true;
            }
            if let Some(projection) = projection
                && let Some(saved) = projection.permission_mode.as_deref()
                && let Some(perm) = PermissionMode::parse(saved)
            {
                if permission_mode != perm {
                    permission_mode = perm;
                    confirmed_permission = perm;
                    needs_redraw = true;
                }
            }
            // New sessions in a workspace inherit that workspace's last
            // explicit choice. Sessions that already declare routing keep it.
            if last_workspace.as_deref() != Some(workspace_key.as_str()) {
                last_workspace = Some(workspace_key.clone());
                workspace_sync_pending = true;
            }
            if session_frame.identity_changed {
                workspace_sync_pending = true;
                sessions_changed = true;
            }
            if session_frame.projection_changed {
                needs_redraw = true;
            }
            if sessions_changed {
                sidebar.invalidate_cache();
            }
            if workspace_sync_pending {
                // Local backends read their own store; daemon backends use the
                // worker's cached answer so the UI thread never blocks on HTTP.
                let fetched = if runtime.is_some() {
                    Some(preferences.workspace_default(&workspace_key).ok().flatten())
                } else {
                    daemon_ui.workspace_default_for(&workspace_key)
                };
                if let Some(default) = fetched {
                    let outcome = session_lifecycle::apply_workspace_default(
                        session_id.as_ref(),
                        cached.as_ref(),
                        default
                            .as_ref()
                            .map(|(provider, model)| (provider.as_str(), model.as_str())),
                        &mut provider_override,
                        &mut model_override,
                    );
                    workspace_sync_pending =
                        outcome == session_lifecycle::WorkspaceDefaultApply::NotReady;
                } else {
                    // The daemon has not answered for this workspace yet.
                    workspace_sync_pending = true;
                }
            }
            let (question_opened, question_frame) = question::sync_for_frame(
                &right_panel,
                projection,
                session_id.as_ref(),
                &active_workspace,
                &mut question_dialog,
                daemon.is_some(),
                daemon_ui.interrupted,
                &mut live_dialogs,
                &mut dialog_stack,
            );
            if question_opened && let Some(form) = question_dialog.as_ref() {
                let body = form
                    .questions
                    .first()
                    .map(|item| item.question.as_str())
                    .unwrap_or("");
                let _ = write!(
                    io::stdout(),
                    "{}",
                    theme::question_notify_osc(&i18n::tr("question.title", "Blora 提问"), body)
                );
                let _ = execute!(io::stdout(), Hide);
            }
            let approval_backend: Option<&dyn approval_backend::ApprovalBackend> =
                runtime.map(|runtime| runtime as _);
            if runtime.is_some() {
                let approval_key =
                    approval_backend::ApprovalCacheKey::new(&right_panel, session_id.as_ref());
                if approvals_dirty || approval_cache_key.as_ref() != Some(&approval_key) {
                    pending = approval_backend::pending_for_frame(
                        approval_backend,
                        &[],
                        &right_panel,
                        session_id.as_ref(),
                    );
                    approval_cache_key = Some(approval_key);
                    approvals_dirty = false;
                }
            } else {
                pending.clone_from(&daemon_ui.approvals);
            }
            // `SessionMentions::sync` has its own input, cursor, owner, and
            // session-list signature cache, so gray/white-space input is never
            // rescanned and stale query state cannot survive intermediate
            // keystrokes such as `@` followed by `f`.
            mentions.sync(&input, input.len(), session_id.as_ref(), &sessions);
            if right_panel.chat.is_some() {
                right_panel.sync_mentions(&sessions);
            }
            let slash_hits = slash::matches(&input);
            slash::synchronize_selection(
                &mut last_slash_token,
                &mut slash_selected,
                &input,
                slash_hits.len(),
            );
            tick = tick.wrapping_add(1);
            git_file_click.reset_when_dialog_closed(git_dialog.is_some());
            git_frame.tick(
                scope,
                runtime,
                &active_workspace,
                &mut git_status,
                git_dialog.as_mut(),
                &mut git_jobs,
            );
            let animation_now = Instant::now();
            let (osc_sequences, terminal_color_animating) =
                terminal_colors.tick(animation_now, reduce_motion);
            if !osc_sequences.is_empty() {
                write_terminal_sequences(&[osc_sequences]);
            }
            scroll_animation.set_reduce_motion(reduce_motion);
            let presentation =
                frame_coordinator::presentation(frame_coordinator::PresentationInput {
                    model_override: &model_override,
                    provider_override: &provider_override,
                    env_model: &presentation_env_model,
                    env_provider: &presentation_env_provider,
                    account_logged_in,
                    foreground_running: foreground.running(),
                    daemon_running: daemon_ui.running,
                    base_scroll: scroll,
                    scroll_animation: &scroll_animation,
                    now: animation_now,
                    harness: projection.map(|p| p.harness).unwrap_or_default(),
                });
            let logged_in = presentation.logged_in;
            let current_harness = presentation.harness;
            let media_protocol = settings::image_protocol();
            let media_mode = settings::inline_video_mode();
            let media_modal_open = dialog_stack.top().is_some();
            let media_inner_height = (hits.transcript.height as usize).max(1);
            let media_scroll = presentation.animated_scroll;
            let current_media_session = session_id
                .as_ref()
                .map(|id| id.as_str().to_owned())
                .unwrap_or_default();
            if last_media_session.as_deref() != Some(current_media_session.as_str()) {
                if last_media_session.is_some() {
                    drop(video_playback.take());
                    gif_playback.clear();
                    gif_failed.clear();
                }
                last_media_session = Some(current_media_session);
            }
            if let Some(projection) = projection {
                let width = hits.transcript.width.saturating_sub(2).max(8) as usize;
                let media_session_id = projection
                    .session
                    .as_ref()
                    .map(|session| session.id.as_str())
                    .unwrap_or_default();
                transcript_cache.ensure_with_workspace(
                    projection,
                    &active_workspace,
                    media_session_id,
                    search.as_deref(),
                    hide_tools,
                    message_roles,
                    width,
                    &account_username,
                    &theme::Theme::current(),
                );
            }
            let visible_media =
                transcript_cache.visible_image_targets(media_inner_height, media_scroll);
            let mut media_sequences: Vec<String> = Vec::new();

            if let Some(playback) = video_playback.as_ref() {
                let visible = visible_media.iter().any(|(target, _)| {
                    target.kind == view::ImageKind::Video && target.path == playback.path
                });
                let supported = media_protocol == terminal_image::ImageProtocol::Kitty
                    && media_mode == video::InlineVideoMode::Play
                    && !reduce_motion
                    && !media_modal_open;
                if !visible || !supported {
                    if let Some(playback) = video_playback.take() {
                        media_sequences.push(playback.poster_transmit.clone());
                    }
                }
            }
            if let Some(playback) = video_playback.as_mut() {
                let mut latest = None;
                while let Some(frame) = playback.drain_latest_frame() {
                    latest = Some(frame);
                }
                if let Some(frame) = latest
                    && let Some(sequence) = playback.encode_frame(&frame)
                {
                    media_sequences.push(sequence);
                }
                if playback.is_finished() {
                    if let Some(playback) = video_playback.take() {
                        media_sequences.push(playback.poster_transmit.clone());
                    }
                }
            }

            if last_media_protocol != Some(media_protocol) || last_media_mode != Some(media_mode) {
                gif_playback.clear();
                gif_failed.clear();
                last_media_protocol = Some(media_protocol);
                last_media_mode = Some(media_mode);
            }
            if media_modal_open
                || reduce_motion
                || media_protocol == terminal_image::ImageProtocol::Off
                || media_mode == video::InlineVideoMode::Off
            {
                gif_playback.clear();
                gif_failed.clear();
            } else {
                let visible_gifs: Vec<(PathBuf, Arc<terminal_image::RenderedImage>)> =
                    visible_media
                        .iter()
                        .filter(|(target, _)| video::is_gif_path(&target.path))
                        .map(|(target, image)| (target.path.clone(), Arc::clone(image)))
                        .collect();
                gif_playback
                    .retain(|path, _| visible_gifs.iter().any(|(visible, _)| visible == path));
                gif_failed.retain(|path| visible_gifs.iter().any(|(visible, _)| visible == path));
                for (path, poster) in visible_gifs {
                    if !gif_playback.contains_key(&path) && !gif_failed.contains(&path) {
                        if let Some(playback) = video::GifPlayback::load(
                            &path,
                            poster.cols,
                            poster.rows,
                            poster.image_id,
                            media_protocol,
                        ) {
                            gif_playback.insert(path.clone(), playback);
                        } else {
                            gif_failed.insert(path.clone());
                        }
                    }
                    if let Some(playback) = gif_playback.get_mut(&path)
                        && let Some(frame) = playback.poll(animation_now)
                    {
                        match media_protocol {
                            terminal_image::ImageProtocol::Kitty => {
                                if let Some(sequence) = frame.transmit_sequence() {
                                    media_sequences.push(sequence.to_owned());
                                }
                            }
                            terminal_image::ImageProtocol::Unicode => {
                                transcript_cache.replace_image_frame(&path, frame, true);
                                needs_redraw = true;
                            }
                            terminal_image::ImageProtocol::Off => {}
                        }
                    }
                }
            }
            let media_playing = video_playback
                .as_ref()
                .is_some_and(video::VideoPlayback::is_playing)
                || !gif_playback.is_empty()
                || (right_panel.media_playing() && !media_modal_open)
                || image_zoom
                    .as_ref()
                    .is_some_and(view::ImageZoomDialog::is_animating);
            let _ = window_title.update_terminal(
                &mut io::stdout(),
                presentation.running,
                tick,
                projection,
                sessions.get(index),
            );
            frame_coordinator::sync_frame_animations(
                &mut sidebar,
                &mut drawer_animation,
                &mut dialog_visuals,
                &dialog_stack,
                animation_now,
                reduce_motion,
            );
            let stream_animating = !reduce_motion
                && (transcript_cache.reveal_active(animation_now)
                    || presentation.running
                    || right_panel.chat.as_ref().is_some_and(|chat| chat.running));
            content_animation.set_suppress_cell_transitions(stream_animating);
            let ui_animating = dialog_visuals.active(animation_now)
                || scroll_animation.active(animation_now)
                || drawer_animation.active(animation_now)
                || right_panel.motion_active(animation_now)
                || (!stream_animating && content_animation.active(animation_now))
                || terminal_color_animating;
            current_frame_interval = if ui_animating || !stream_animating {
                ui_frame_interval
            } else {
                stream_frame_interval
            };
            let subagent_running = projection.is_some_and(|projection| {
                projection
                    .subagents
                    .iter()
                    .any(|item| item.status == "running")
            });
            let active_work = presentation.running
                || subagent_running
                || right_panel.chat.as_ref().is_some_and(|chat| chat.running)
                || git_jobs.actions_pending()
                || session_job.pending()
                || provider_jobs.catalog_loading()
                || connect_dialog
                    .as_ref()
                    .is_some_and(|dialog| dialog.animating())
                || settings_dialog.as_ref().is_some_and(|d| {
                    (d.page == settings::CHANNELS_SETTINGS_PAGE
                        || d.page == settings::GROUP_SETTINGS_PAGE)
                        && d.channels.animating()
                })
                || session_picker
                    .as_ref()
                    .is_some_and(|picker| picker.searching);
            if ui_animating || active_work || transcript_cache.reveal_active(animation_now) {
                needs_redraw = true;
            }
            let draw_due = last_draw_at.elapsed() >= current_frame_interval;
            if needs_redraw && draw_due {
                media_sequences.extend(
                    transcript_cache.prepare_visible_transmits(media_inner_height, media_scroll),
                );
            }
            if !media_sequences.is_empty() {
                write_terminal_sequences(&media_sequences);
            }
            if needs_redraw && draw_due {
                terminal
                    .draw(|frame| {
                        if frame.area().width < 20 || frame.area().height < 10 {
                            hits = view::draw_animated_with_content(
                                frame,
                                None,
                                &mut transcript_cache,
                                &mut dialog_visuals,
                                animation_now,
                                onboarding.as_mut(),
                                &account_username,
                                account_logged_in,
                                &mut content_animation,
                                reduce_motion,
                            );
                            return;
                        }
                        let canvas = view::workspace_area(frame.area());
                        if view::canvas_regions(canvas).0.is_some() {
                            sidebar.sync(&sessions, index, &active_workspace, canvas.height);
                        }
                        let exit_confirm = daemon_ui.confirm_exit();
                        hits = view::draw_animated_with_content_and_exit_confirm(
                            frame,
                            Some(&view::FrameModel {
                                suppress_cursor: false,
                                dialog_stack: dialog_stack.as_slice(),
                                workspace: &active_workspace,
                                sessions: &sessions,
                                index,
                                sidebar: &sidebar,
                                right_panel: Some(&right_panel),
                                mobile_drawer: sidebar.drawer(),
                                drawer_progress: sidebar.drawer_progress(),
                                projection,
                                pending: &pending,
                                input: &input,
                                paste_preview: paste_preview.as_deref(),
                                image_attachments: &draft_attachments.image_attachments(),
                                image_zoom: image_zoom.as_ref(),
                                status: &status,
                                notice: notice.as_deref(),
                                passport_dialog: passport_dialog.as_ref(),
                                provider_dialog: provider_dialog.as_ref(),
                                add_provider_dialog: add_provider_dialog.as_ref(),
                                theme_dialog: theme_dialog.as_ref(),
                                connect_dialog: connect_dialog.as_ref(),
                                settings_dialog: settings_dialog.as_ref(),
                                harness_dialog: harness_dialog.as_ref(),
                                mcp_dialog: mcp_dialog.as_ref(),
                                permission_dialog: permission_dialog.as_ref(),
                                context_dialog: context_dialog.as_ref(),
                                tool_dialog: tool_dialog.as_ref(),
                                tool_detail_dialog: tool_detail_dialog.as_ref(),
                                git_dialog: git_dialog.as_ref(),
                                git_status: git_status.as_ref(),
                                slash_hits: &slash_hits,
                                slash_selected,
                                mentions: Some(&mentions),
                                search: search.as_deref(),
                                hide_tools,
                                message_roles,
                                reduce_motion,
                                scroll: presentation.animated_scroll,
                                permission_mode,
                                model: &presentation.model,
                                provider: &presentation.provider,
                                mode_menu: mode_menu.as_ref(),
                                project_picker: project_picker.as_ref(),
                                folder_picker: folder_picker.as_ref(),
                                question_dialog: question_dialog.as_ref(),
                                session_picker: session_picker.as_ref(),
                                user_label: &account_username,
                                running: presentation.running,
                                tick,
                                pointer,
                                text_selection: transcript_selection.current(),
                            }),
                            &mut transcript_cache,
                            &mut dialog_visuals,
                            animation_now,
                            onboarding.as_mut(),
                            &account_username,
                            account_logged_in,
                            &mut content_animation,
                            reduce_motion,
                            exit_confirm,
                        );
                    })
                    .map_err(blora_types::BloraError::exec)?;
                needs_redraw = false;
                last_draw_at = Instant::now();
            }
            let finished = frame_coordinator::finish_frame(
                scope,
                frame_coordinator::CompletionContext {
                    foreground: &mut foreground,
                    cancel: &mut cancel,
                    status: &mut status,
                    git: &mut git_frame,
                    runtime,
                    workspace: &active_workspace,
                    git_dialog: git_dialog.as_mut(),
                    git_jobs: &mut git_jobs,
                    side_jobs: &mut side_jobs,
                    right_panel: &mut right_panel,
                    permission: permission_mode,
                    external_harness: presentation.external_harness,
                    model: &model_override,
                    provider: &provider_override,
                    git_status: &mut git_status,
                },
            );
            if finished {
                // Work can finish after this frame was drawn. Request one more
                // frame so running indicators and status text stop immediately.
                needs_redraw = true;
            }
            let mut wait = frame_coordinator::poll_interval(frame_coordinator::PollStateInput {
                dialog_animation: dialog_visuals.active(animation_now),
                scroll_animation: scroll_animation.active(animation_now),
                drawer_animation: drawer_animation.active(animation_now),
                panel_motion: right_panel.motion_active(animation_now),
                content_animation: content_animation.active(animation_now),
                transcript_reveal: transcript_cache.reveal_active(animation_now),
                chat_running: right_panel.chat.as_ref().is_some_and(|chat| chat.running),
                foreground_running: foreground.running() || daemon_ui.running || subagent_running,
                git_actions_pending: git_jobs.actions_pending(),
                picker_job_pending: session_job.pending(),
                provider_catalog_loading: provider_jobs.catalog_loading(),
                picker_searching: session_picker
                    .as_ref()
                    .is_some_and(|picker| picker.searching),
            });
            if media_playing {
                wait = wait.min(Duration::from_millis(50));
            }
            if needs_redraw {
                let remaining = current_frame_interval.saturating_sub(last_draw_at.elapsed());
                if !remaining.is_zero() {
                    wait = remaining;
                }
            }
            let wake = match event_pump.recv_timeout(wait) {
                Ok(wake) => wake,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(blora_types::BloraError::exec("terminal event loop closed"));
                }
            };
            match wake {
                event_pump::Wake::Background => {
                    needs_redraw = true;
                    continue;
                }
                event_pump::Wake::Runtime(runtime_wake) => {
                    event_pump::merge_runtime_wake(&mut pending_runtime_wake, runtime_wake);
                    continue;
                }
                event_pump::Wake::Terminal(_) => {}
            }
            let mut event = match wake {
                event_pump::Wake::Terminal(event) => event,
                _ => unreachable!("non-terminal wakes continue above"),
            };
            while matches!(
                event,
                Event::Mouse(crossterm::event::MouseEvent {
                    kind: MouseEventKind::Moved,
                    ..
                })
            ) {
                match event_pump.try_recv() {
                    Ok(event_pump::Wake::Terminal(next)) => event = next,
                    Ok(event_pump::Wake::Background) => {}
                    Ok(event_pump::Wake::Runtime(runtime_wake)) => {
                        event_pump::merge_runtime_wake(&mut pending_runtime_wake, runtime_wake)
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
                }
            }
            {
                needs_redraw = true;
                if let Event::Resize(width, height) = &event {
                    terminal_size = ratatui::layout::Size {
                        width: *width,
                        height: *height,
                    };
                }
                if let Event::Mouse(mouse) = &event {
                    pointer = Some((mouse.column, mouse.row));
                }
                let top_dialog = dialog_stack.top();
                if runtime.is_some()
                    && !crate::global_quit(&event)
                    && question_dialog.is_none()
                    && let Some(close) = crate::mcp_dialog_actions::handle_event(
                        top_dialog,
                        &event,
                        &hits,
                        &mut mcp_dialog,
                    )
                {
                    if close {
                        mcp_dialog = None;
                        mcp_refresh.reset();
                    }
                    continue;
                }
                use interaction_state::Divider;
                let divider_action = divider_drag.route_with_selection(
                    &event,
                    top_dialog.is_some() || dialog_visuals.active(Instant::now()),
                    sidebar.drawer() != view::MobileDrawer::None,
                    &mut transcript_selection,
                    |column, row| {
                        if hits
                            .sidebar_divider
                            .is_some_and(|rect| rect.contains((column, row).into()))
                        {
                            (Some(Divider::Left), false)
                        } else if right_panel.resize_hit(column, row) {
                            (Some(Divider::Right), false)
                        } else {
                            (
                                None,
                                hits.hit(column, row) == Some(view::Hit::SidebarToggle),
                            )
                        }
                    },
                );
                match frame_coordinator::commit_divider_action(
                    divider_action,
                    frame_coordinator::DividerTargets {
                        sidebar: &mut sidebar,
                        right_panel: &mut right_panel,
                        screen: || {
                            Ok(ratatui::layout::Rect::new(
                                0,
                                0,
                                terminal_size.width,
                                terminal_size.height,
                            ))
                        },
                    },
                )
                .map_err(blora_types::BloraError::exec)?
                {
                    frame_coordinator::DividerCommit::Continue => {}
                    frame_coordinator::DividerCommit::ResumeLoop => continue,
                }
                if let Event::Mouse(mouse) = &event {
                    let selection_allowed = top_dialog.is_none()
                        && !dialog_visuals.active(Instant::now())
                        && sidebar.drawer() == view::MobileDrawer::None;
                    match mouse.kind {
                        MouseEventKind::Down(MouseButton::Left) => {
                            right_panel
                                .note_text_press((mouse.column, mouse.row), selection_allowed);
                        }
                        MouseEventKind::Drag(MouseButton::Left) => {
                            if right_panel.drag_text_selection((mouse.column, mouse.row)) {
                                continue;
                            }
                        }
                        MouseEventKind::Up(MouseButton::Left) => {
                            if let Some(text) = right_panel.finish_text_selection() {
                                status = copy_text_to_clipboard(&text);
                                continue;
                            }
                        }
                        _ => {}
                    }
                }
                let Some(runtime) = runtime else {
                    if let Some(daemon) = &daemon {
                        if top_dialog.is_none()
                            && right_panel.agents_focused()
                            && let Event::Key(key) = &event
                            && key.kind == KeyEventKind::Press
                        {
                            let was_capturing = right_panel.agents_capture_active();
                            let items = right_panel.agent_items(projection);
                            let route = right_panel.agents_key_route(
                                key.code,
                                items,
                                right_panel::AgentControl::Daemon(
                                    &client.as_ref().expect("daemon client"),
                                ),
                                projection
                                    .and_then(|p| p.session.as_ref()?.parent_session_id.as_ref()),
                            );
                            if let Some(target) = route.selection() {
                                if right_panel.daemon_editor_dirty() {
                                    status = "有未保存草稿；请保存或撤销修改后再切换会话".into();
                                } else {
                                    if let Err(error) = daemon_ui
                                        .dispatch(daemon, main_daemon::Command::Select(target))
                                    {
                                        status = error;
                                    } else {
                                        status = "正在切换 child session".to_owned();
                                    }
                                }
                                continue;
                            }
                            if was_capturing
                                || right_panel.agents_capture_active()
                                || key.code == KeyCode::Esc
                            {
                                continue;
                            }
                        }
                        daemon_ui.event(
                            daemon,
                            event,
                            &hits,
                            &mut input,
                            &mut status,
                            &mut notice,
                            &mut scroll,
                            &mut sidebar,
                            &mut session_picker,
                            &session_coordinator,
                            &sessions,
                            &mut mode_menu,
                            projection,
                            &mut question_dialog,
                            &active_workspace,
                            &mut permission_mode,
                            &mut right_panel,
                            &mut context_dialog,
                            &mut git_dialog,
                            &mut slash_selected,
                            main_daemon::DaemonDialogTargets {
                                top_dialog,
                                confirmed_permission: &mut confirmed_permission,
                                dialog_stack: &mut dialog_stack,
                                mcp_dialog: &mut mcp_dialog,
                                settings_dialog: &mut settings_dialog,
                                provider_dialog: &mut provider_dialog,
                                add_dialog: &mut add_provider_dialog,
                                provider_jobs: &mut provider_jobs,
                                scope,
                                theme_dialog: &mut theme_dialog,
                                connect_dialog: &mut connect_dialog,
                                permission_dialog: &mut permission_dialog,
                                display_preferences: preferences,
                                harness_dialog: &mut harness_dialog,
                                project_picker: &mut project_picker,
                                folder_picker: &mut folder_picker,
                                tool_dialog: &mut tool_dialog,
                                tool_detail_dialog: &mut tool_detail_dialog,
                                onboarding: &mut onboarding,
                                image_zoom: &mut image_zoom,
                                logged_in,
                                reduce_motion: &mut reduce_motion,
                                message_roles: &mut message_roles,
                                hide_tools: &mut hide_tools,
                                model: &mut model_override,
                                provider: &mut provider_override,
                                search: &mut search,
                            },
                        );
                    }
                    continue;
                };
                let routing = interaction_state::EventRoutingSnapshot {
                    top_dialog,
                    dialog_animating: dialog_visuals.active(Instant::now()),
                };
                match event_routing::dispatch_early(event_routing::EarlyRouteContext {
                    runtime,
                    event: &event,
                    routing,
                    visuals: &dialog_visuals,
                    pending: &pending,
                    cancel: &cancel,
                    input: &mut input,
                    history: &mut input_history,
                    mentions: &mut mentions,
                    right_panel: &mut right_panel,
                    dialog_stack: &mut dialog_stack,
                    provider_dialog: &mut provider_dialog,
                    permission_dialog: &mut permission_dialog,
                    context_dialog: &mut context_dialog,
                    model_override: &model_override,
                    provider_override: &provider_override,
                    permission_mode,
                    logged_in,
                    active_workspace: &active_workspace,
                    notice_visible: notice.is_some(),
                    notice_hit: hits.notice,
                    notice_overlay: hits.overlay,
                    sidebar: &mut sidebar,
                    drawer_animation: &mut drawer_animation,
                    hits: &hits,
                    projection,
                    approvals_dirty: &mut approvals_dirty,
                }) {
                    event_routing::EarlyRoute::Consumed => continue,
                    event_routing::EarlyRoute::SelectSession(target) => {
                        commit_visible_session_selection(
                            target,
                            sessions.len(),
                            &mut index,
                            &mut cached,
                        );
                        continue;
                    }
                    event_routing::EarlyRoute::SelectAgentSession(target) => {
                        if let Some(target) =
                            sessions.iter().position(|session| session.id == target)
                        {
                            commit_visible_session_selection(
                                target,
                                sessions.len(),
                                &mut index,
                                &mut cached,
                            );
                        } else {
                            status = "child session 不在当前会话列表中，无法切换".to_owned();
                        }
                        continue;
                    }
                    event_routing::EarlyRoute::Quit => break Ok(()),
                    event_routing::EarlyRoute::Continue => {}
                }
                if top_dialog == Some(DialogId::Onboarding) {
                    if matches!(
                        onboarding::dispatch_event(
                            event,
                            preferences,
                            &mut onboarding,
                            account_logged_in,
                            &mut status,
                        ),
                        Some(onboarding::AppliedOutcome::Quit)
                    ) {
                        if !terminal_session::request_quit(&cancel, || {
                            right_panel.guard_file_leave()
                        }) {
                            continue;
                        }
                        break Ok(());
                    }
                    continue;
                }
                let mut pending_submit = None;
                match event {
                    Event::Paste(text) => {
                        let handled_channels = settings_dialog
                            .as_mut()
                            .is_some_and(|d| channels_wizard::handle_channels_paste(d, &text));
                        if !handled_channels && top_dialog.is_none() {
                            input_history.invalidate();
                            clipboard::insert_pasted_text_with_attachments(
                                &mut input,
                                &mut paste_preview,
                                &text,
                                &active_workspace,
                                session_id.as_ref().map(|id| id.as_str()),
                                &mut draft_attachments,
                            );
                        } else if !handled_channels {
                            route_paste(
                                top_dialog,
                                &text,
                                PasteTargets {
                                    input: &mut input,
                                    history: &mut input_history,
                                    preview: &mut paste_preview,
                                    session_picker: session_picker.as_mut(),
                                    question: question_dialog.as_mut(),
                                    add_provider: add_provider_dialog.as_mut(),
                                    connect: connect_dialog.as_mut(),
                                    git: git_dialog.as_mut(),
                                    folder: folder_picker.as_mut(),
                                },
                                &session_coordinator,
                                &sessions,
                            );
                        }
                    }
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        if top_dialog.is_none() {
                            let hovered_video = hits
                                .hovered_image
                                .as_ref()
                                .filter(|target| target.kind == view::ImageKind::Video)
                                .cloned();
                            if key.code == KeyCode::Esc
                                && let Some(playback) = video_playback.take()
                            {
                                write_terminal_sequences(std::slice::from_ref(
                                    &playback.poster_transmit,
                                ));
                                status = "已停止视频播放".to_owned();
                                needs_redraw = true;
                                continue;
                            }
                            if input.is_empty()
                                && matches!(key.code, KeyCode::Enter | KeyCode::Char(' '))
                            {
                                if let Some(playback) = video_playback.as_mut() {
                                    let same = hovered_video
                                        .as_ref()
                                        .is_none_or(|target| target.path == playback.path);
                                    if same {
                                        playback.toggle_pause();
                                        status = if playback.paused {
                                            "已暂停视频".to_owned()
                                        } else {
                                            "继续播放视频".to_owned()
                                        };
                                        needs_redraw = true;
                                        continue;
                                    }
                                }
                                if let Some(target) = hovered_video {
                                    let embedded = settings::inline_video_mode()
                                        == video::InlineVideoMode::Play
                                        && settings::image_protocol()
                                            == terminal_image::ImageProtocol::Kitty
                                        && !reduce_motion;
                                    if embedded {
                                        if let Some(placement) =
                                            transcript_cache.image_placement_for_path(&target.path)
                                        {
                                            if let Some(playback) = video::VideoPlayback::start(
                                                &target.path,
                                                placement.image.image_id,
                                                placement.image.cols,
                                                placement.image.rows,
                                                placement.image.transmit.clone(),
                                            ) {
                                                if let Some(previous) =
                                                    video_playback.replace(playback)
                                                {
                                                    write_terminal_sequences(std::slice::from_ref(
                                                        &previous.poster_transmit,
                                                    ));
                                                }
                                                status = "正在内嵌播放视频（Enter 暂停，Esc 停止）"
                                                    .to_owned();
                                            } else {
                                                status =
                                                    "无法启动视频解码（需要 ffmpeg）".to_owned();
                                            }
                                        } else {
                                            status = "视频不在当前可见区域".to_owned();
                                        }
                                    } else {
                                        match video::open_external(&target.path) {
                                            Ok(()) => {
                                                status = format!("正在打开视频：{}", target.label)
                                            }
                                            Err(error) => status = error,
                                        }
                                    }
                                    needs_redraw = true;
                                    continue;
                                }
                            }
                        }
                        let panel_owns_backtab = right_panel.backtab_owned_by_panel();
                        if let Some(action) = main_keyboard::global_shortcut(
                            top_dialog,
                            &key,
                            &input,
                            right_panel.dialog_owner_is_main(top_dialog) && !panel_owns_backtab,
                        ) {
                            match action {
                                main_keyboard::GlobalShortcut::NewSession => {
                                    if view::is_empty_session(projection, sessions.get(index)) {
                                        status = "当前已是新对话".to_owned();
                                    } else {
                                        if let Some(next_permission) =
                                            session_lifecycle::create_new_session(
                                                runtime,
                                                picker_backend,
                                                &active_workspace,
                                                &mut sessions,
                                                &mut index,
                                                &mut status,
                                            )
                                        {
                                            permission_mode = next_permission;
                                            confirmed_permission = next_permission;
                                        }
                                    }
                                }
                                main_keyboard::GlobalShortcut::OpenSlashMenu => {
                                    slash::open(&mut input, &mut slash_selected);
                                }
                                main_keyboard::GlobalShortcut::NextPermissionMode => {
                                    if right_panel.dialog_owner_is_main(top_dialog) {
                                        let _ =
                                            main_keyboard::apply_global_shortcut_with_preferences(
                                                action,
                                                top_dialog,
                                                &key,
                                                &mut permission_mode,
                                                &mut confirmed_permission,
                                                preferences,
                                                &mut status,
                                            );
                                    }
                                }
                                main_keyboard::GlobalShortcut::ToggleInfoPanel => {
                                    right_panel.toggle_info_in(
                                        &sidebar,
                                        terminal_size.width,
                                        terminal_size.height,
                                    );
                                }
                                main_keyboard::GlobalShortcut::OpenSessionPicker => {
                                    if client.is_none() {
                                        refresh_sessions_from(
                                            picker_backend,
                                            &mut sessions,
                                            &mut index,
                                        );
                                        sessions_refresh_pending = false;
                                    }
                                    dialog_stack.activate(dialogs::DialogId::Session);
                                    session_picker = Some(
                                        session_coordinator.open(&sessions, session_id.as_ref()),
                                    );
                                }
                            }
                            continue;
                        }
                        let key_event = key;
                        match main_keyboard::dispatch(main_keyboard::KeyboardContext {
                            runtime,
                            scope,
                            key: key_event,
                            top_dialog,
                            active_workspace: &active_workspace,
                            sessions: &mut sessions,
                            index: &mut index,
                            cached: &mut cached,
                            session_id: session_id.as_ref(),
                            sidebar: &mut sidebar,
                            drawer_animation: &mut drawer_animation,
                            right_panel: &mut right_panel,
                            notice: &mut notice,
                            input: &mut input,
                            history: &mut input_history,
                            paste_preview: &mut paste_preview,
                            draft_attachments: &mut draft_attachments,
                            slash_selected: &mut slash_selected,
                            slash_hits: &slash_hits,
                            scroll: &mut scroll,
                            scroll_animation: &mut scroll_animation,
                            transcript_selection: &mut transcript_selection,
                            pending: &pending,
                            modal_presence: main_keyboard::KeyboardModalPresence {
                                project_picker: &mut project_picker,
                                folder_picker: &mut folder_picker,
                                session_picker: &mut session_picker,
                                mode_menu: &mut mode_menu,
                                git_dialog: &mut git_dialog,
                                tool_detail_dialog: &mut tool_detail_dialog,
                                tool_dialog: &mut tool_dialog,
                                add_provider_dialog: &mut add_provider_dialog,
                                theme_dialog: &mut theme_dialog,
                                connect_dialog: &mut connect_dialog,
                                provider_dialog: &mut provider_dialog,
                                context_dialog: &mut context_dialog,
                                mcp_dialog: &mut mcp_dialog,
                                settings_dialog: &mut settings_dialog,
                                question_dialog: &mut question_dialog,
                                harness_dialog: &mut harness_dialog,
                                permission_dialog: &mut permission_dialog,
                                passport_dialog: &mut passport_dialog,
                                onboarding: &mut onboarding,
                                image_zoom: &mut image_zoom,
                                dialog_stack: &mut dialog_stack,
                            },
                            values: main_keyboard::KeyboardValues {
                                permission_mode: &mut permission_mode,
                                confirmed_permission: &mut confirmed_permission,
                                reduce_motion: &mut reduce_motion,
                                message_roles: &mut message_roles,
                                hide_tools: &mut hide_tools,
                                model: &mut model_override,
                                provider: &mut provider_override,
                                status: &mut status,
                                logged_in,
                                foreground_running: foreground.running(),
                                coordinator: &session_coordinator,
                                provider_jobs: &mut provider_jobs,
                                git_jobs: &mut git_jobs,
                                git_status: &mut git_status,
                                git_file_click: &mut git_file_click,
                                question_frame: &question_frame,
                                display_preferences: preferences,
                                approvals_dirty: &mut approvals_dirty,
                            },
                        }) {
                            main_keyboard::KeyboardOutcome::Consumed => {}
                            main_keyboard::KeyboardOutcome::Stop => {
                                cancel.cancel();
                                status = "已请求停止".into();
                            }
                            main_keyboard::KeyboardOutcome::Submit(submit) => {
                                pending_submit = Some(submit);
                            }
                        }
                    }
                    Event::Mouse(mouse) => {
                        pointer = Some((mouse.column, mouse.row));
                        match mouse.kind {
                            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                                use input_routing::{WheelAction, WheelDialogs, route_wheel};

                                match route_wheel(
                                    top_dialog,
                                    &hits,
                                    mouse,
                                    &mut sidebar,
                                    WheelDialogs {
                                        session: session_picker.as_mut(),
                                        context: context_dialog.as_mut(),
                                        mcp: mcp_dialog.as_mut(),
                                        harness: harness_dialog.as_mut(),
                                        permission: permission_dialog.as_mut(),
                                        git: git_dialog.as_mut(),
                                        folder: folder_picker.as_mut(),
                                        question: question_dialog.as_mut(),
                                        tool: tool_dialog.as_mut(),
                                        tool_detail: tool_detail_dialog.as_mut(),
                                        project: project_picker.as_mut(),
                                        project_rows: project_picker::project_row_count(&sessions),
                                        settings: settings_dialog.as_mut(),
                                        theme: theme_dialog.as_mut(),
                                        provider: provider_dialog.as_mut(),
                                        add_provider: add_provider_dialog.as_mut(),
                                        connect: connect_dialog.as_mut(),
                                        mode: mode_menu.as_mut(),
                                    },
                                ) {
                                    WheelAction::Consumed => {}
                                    WheelAction::Slash { up } => {
                                        slash::scroll_selection(
                                            &mut slash_selected,
                                            up,
                                            slash_hits.len(),
                                        );
                                    }
                                    WheelAction::Transcript(action) => {
                                        scroll =
                                            scroll_animation.apply(scroll, action, Instant::now());
                                    }
                                }
                            }
                            MouseEventKind::Moved | MouseEventKind::Drag(MouseButton::Left) => {
                                if !transcript_selection.drag_for_layout(
                                    (mouse.column, mouse.row),
                                    sidebar.drawer() != view::MobileDrawer::None,
                                    top_dialog.is_some(),
                                ) {
                                    continue;
                                }
                                let hit = hits.hit(mouse.column, mouse.row);
                                if !input_routing::pointer_hit_allowed(
                                    sidebar.drawer(),
                                    top_dialog,
                                    hit.as_ref(),
                                ) {
                                    continue;
                                }
                                match interaction_state::route_drawer_hover(
                                    &mut sidebar,
                                    &mut drawer_animation,
                                    hit.as_ref(),
                                    &mut right_panel,
                                    &event,
                                    runtime,
                                    &active_workspace,
                                    Instant::now(),
                                ) {
                                    interaction_state::DrawerHoverEvent::Continue => {}
                                    interaction_state::DrawerHoverEvent::Consume
                                    | interaction_state::DrawerHoverEvent::DelegatePanel => {
                                        continue;
                                    }
                                }
                                match hit.clone() {
                                    Some(view::Hit::PermissionRow(index)) => {
                                        if let Some(dialog) = permission_dialog.as_mut() {
                                            dialog.hover(index);
                                        }
                                    }
                                    Some(view::Hit::Slash(idx)) => {
                                        slash::select_pointer(
                                            &mut slash_selected,
                                            idx,
                                            slash_hits.len(),
                                        );
                                    }
                                    hit if theme_dialog::dispatch_pointer(
                                        top_dialog,
                                        hit.as_ref(),
                                        false,
                                        &mut theme_dialog,
                                        &mut status,
                                        preferences,
                                    ) => {}
                                    _ => {}
                                }
                                provider_dialog::dispatch_hover(
                                    hit.as_ref(),
                                    provider_dialog::HoverTargets {
                                        dialog: &mut provider_dialog,
                                        add_dialog: &mut add_provider_dialog,
                                        jobs: &mut provider_jobs,
                                        scope,
                                    },
                                );
                            }
                            MouseEventKind::Up(MouseButton::Left) => {
                                if let Some(text) = selection::finish_transcript_selection(
                                    &mut transcript_selection,
                                    sidebar.drawer() != view::MobileDrawer::None,
                                    top_dialog.is_some(),
                                    &transcript_cache.lines,
                                    hits.transcript,
                                    scroll,
                                    // The renderer appends a spinner row while
                                    // running; count it so window origins match.
                                    usize::from(
                                        presentation.running
                                            && projection.is_some()
                                            && !transcript_cache.lines.is_empty(),
                                    ),
                                ) {
                                    status = copy_text_to_clipboard(&text);
                                }
                            }
                            MouseEventKind::Down(MouseButton::Left) => {
                                let hit = hits.hit(mouse.column, mouse.row);
                                match main_pointer::dispatch(main_pointer::PointerContext {
                                    runtime,
                                    scope,
                                    mouse,
                                    hit,
                                    transcript: hits.transcript,
                                    workspace: &active_workspace,
                                    sessions: &mut sessions,
                                    index: &mut index,
                                    sessions_refresh_pending: &mut sessions_refresh_pending,
                                    cached: &mut cached,
                                    session_id: session_id.as_ref(),
                                    sidebar: &mut sidebar,
                                    drawer_animation: &mut drawer_animation,
                                    right_panel: &mut right_panel,
                                    dialog_stack: &mut dialog_stack,
                                    dialog_presence,
                                    dialogue: main_pointer::PointerDialogs {
                                        foreground_running: foreground.running(),
                                        logged_in,
                                        current_harness,
                                    },
                                    settings_values: main_pointer::PointerSettings {
                                        reduce_motion: &mut reduce_motion,
                                        message_roles: &mut message_roles,
                                        hide_tools: &mut hide_tools,
                                        model: &mut model_override,
                                        provider: &mut provider_override,
                                        picker_backend,
                                        local_backend: client.is_none(),
                                    },
                                    permission_mode: &mut permission_mode,
                                    confirmed_permission: &mut confirmed_permission,
                                    display_preferences: preferences,
                                    tool_summary_click: &mut tool_summary_click,
                                    transcript_selection: &mut transcript_selection,
                                    scroll: &mut scroll,
                                    scroll_animation: &mut scroll_animation,
                                    question: &mut question_dialog,
                                    question_frame: &question_frame,
                                    folder_picker: &mut folder_picker,
                                    harness_dialog: &mut harness_dialog,
                                    permission_dialog: &mut permission_dialog,
                                    cancel: &mut cancel,
                                    pending: &pending,
                                    project_picker: &mut project_picker,
                                    session_coordinator: &session_coordinator,
                                    session_picker: &mut session_picker,
                                    mode_menu: &mut mode_menu,
                                    context_dialog: &mut context_dialog,
                                    mcp_dialog: &mut mcp_dialog,
                                    settings_dialog: &mut settings_dialog,
                                    onboarding: &mut onboarding,
                                    theme_dialog: &mut theme_dialog,
                                    connect_dialog: &mut connect_dialog,
                                    provider_dialog: &mut provider_dialog,
                                    add_provider_dialog: &mut add_provider_dialog,
                                    provider_jobs: &mut provider_jobs,
                                    passport_dialog: &mut passport_dialog,
                                    passport_browser_opened: &mut passport_browser_opened,
                                    passport_url: passport_url.as_deref(),
                                    image_zoom: &mut image_zoom,
                                    tool_dialog: &mut tool_dialog,
                                    tool_detail_dialog: &mut tool_detail_dialog,
                                    git_dialog: &mut git_dialog,
                                    git_jobs: &mut git_jobs,
                                    git_status: &mut git_status,
                                    git_file_click: &mut git_file_click,
                                    input: &mut input,
                                    slash_selected: &mut slash_selected,
                                    slash_hits: &slash_hits,
                                    notice: &mut notice,
                                    status: &mut status,
                                    approvals_dirty: &mut approvals_dirty,
                                }) {
                                    main_pointer::PointerOutcome::Consumed => {}
                                    main_pointer::PointerOutcome::Submit(submit) => {
                                        pending_submit = Some(submit);
                                    }
                                    main_pointer::PointerOutcome::Quit => break Ok(()),
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
                if let Some(pending_submit) = pending_submit {
                    let (source, selected_command) = pending_submit.into_parts();
                    if selected_command.is_some() || input.starts_with('/') {
                        let command = slash_outcome::prepare_selected_or_submission(
                            slash_outcome::SubmissionContext {
                                selected_command,
                                input: &mut input,
                                suggestions: &slash_hits,
                                selected: &mut slash_selected,
                                foreground_running: foreground.running(),
                                current_harness,
                                stack: &mut dialog_stack,
                                harness_dialog: &mut harness_dialog,
                                status: &mut status,
                            },
                        );
                        let Some(command) = command else { continue };
                        if let Some(id) = session_id.as_ref() {
                            let slash_main_permission_owner =
                                right_panel.dialog_owner_is_main(top_dialog);
                            let previous_side_permission =
                                right_panel.side_permission(permission_mode);
                            let mut command_side_mode =
                                previous_side_permission.unwrap_or(permission_mode);
                            let slash_main_permission = permission_mode;
                            let outcome = slash(SlashContext {
                                runtime,
                                daemon: client.as_ref(),
                                approval_backend: runtime,
                                session_usage_backend: runtime,
                                display_preferences: runtime,
                                reduce_motion: &mut reduce_motion,
                                message_roles: &mut message_roles,
                                command: &command,
                                session_id: id,
                                permission_mode: if slash_main_permission_owner {
                                    &mut permission_mode
                                } else {
                                    &mut command_side_mode
                                },
                                main_permission: slash_main_permission,
                                main_permission_owner: slash_main_permission_owner,
                                permission_panel: &mut right_panel,
                                permission_confirmation: &mut confirmed_permission,
                                sessions: &mut sessions,
                                index: &mut index,
                                workspace: &active_workspace,
                                cancel: &cancel,
                                search: &mut search,
                                hide_tools: &mut hide_tools,
                                model: &mut model_override,
                                provider: &mut provider_override,
                            });
                            if matches!(split_slash(&command).0, "queue" | "steer" | "interject")
                                && !foreground.running()
                                && (command.trim() == "/queue resume"
                                    || split_slash(&command).0 != "queue")
                            {
                                foreground.wake(
                                    id,
                                    run_policy::tui_run_options(
                                        permission_mode,
                                        &model_override,
                                        &provider_override,
                                    ),
                                );
                            }
                            if matches!(outcome, slash_outcome::SlashOutcome::SessionPicker) {
                                if client.is_none() {
                                    refresh_sessions_from(
                                        picker_backend,
                                        &mut sessions,
                                        &mut index,
                                    );
                                    sessions_refresh_pending = false;
                                }
                                dialog_stack.activate(dialogs::DialogId::Session);
                                session_picker =
                                    Some(session_coordinator.open(&sessions, session_id.as_ref()));
                                continue;
                            }
                            let guard_allowed =
                                if matches!(outcome, slash_outcome::SlashOutcome::Quit) {
                                    if matches!(source, foreground_run::SubmitSource::Mouse) {
                                        cancel.cancel();
                                    }
                                    right_panel.guard_file_leave()
                                } else {
                                    true
                                };
                            match slash_outcome::commit(
                                outcome,
                                &source,
                                slash_outcome::SlashApplyContext {
                                    right_panel: &mut right_panel,
                                    dialog_stack: &mut dialog_stack,
                                    settings_dialog: &mut settings_dialog,
                                    cancel: &cancel,
                                    notice: &mut notice,
                                    status: &mut status,
                                    provider_dialog: &mut provider_dialog,
                                    provider_override: &provider_override,
                                    model_override: &model_override,
                                    logged_in,
                                    theme_dialog: &mut theme_dialog,
                                    connect_dialog: &mut connect_dialog,
                                    account_logged_in: &mut account_logged_in,
                                    account_username: &mut account_username,
                                    account_needs_login: &mut account_needs_login,
                                    onboarding: &mut onboarding,
                                    mcp_dialog: &mut mcp_dialog,
                                },
                                || guard_allowed,
                            ) {
                                slash_outcome::CommitResult::Blocked => continue,
                                slash_outcome::CommitResult::Applied(true) => break Ok(()),
                                slash_outcome::CommitResult::Applied(false) => {}
                            }
                        }
                    } else {
                        if let Some(active_id) = session_id.as_ref()
                            && let Some(summary) = sessions.get_mut(index)
                            && summary
                                .title
                                .as_deref()
                                .is_none_or(|t| t.trim().is_empty() || t.trim() == "tui")
                            && let Some(short_title) = view::fallback_title_from_text(&input)
                        {
                            if runtime
                                .set_session_title(active_id, &short_title, true)
                                .is_ok()
                            {
                                summary.title = Some(short_title);
                            }
                        }
                        let outcome = foreground.submit(
                            scope,
                            runtime,
                            &cancel,
                            RunTarget {
                                session: session_id.as_ref(),
                                harness: current_harness,
                                permission: permission_mode,
                                model: &model_override,
                                provider: &provider_override,
                            },
                            Draft {
                                input: &mut input,
                                history: &mut input_history,
                                paste_preview: &mut paste_preview,
                                attachments: &mut draft_attachments,
                            },
                            source,
                        );
                        if matches!(
                            commit_submit_outcome(outcome, &mut status, &mut notice),
                            SubmitCommit::ResumeLoop
                        ) {
                            continue;
                        }
                    }
                }
            }
        }
    });

    drop(video_playback.take());
    let mut cleanup = Vec::new();
    for image_id in transcript_cache.kitty_image_ids() {
        cleanup.push(terminal_image::kitty_delete_image(image_id));
    }
    write_terminal_sequences(&cleanup);
    if let Some(runtime) = runtime {
        right_panel.persist_editor_workspace(runtime);
    }
    result
}

fn write_terminal_sequences(sequences: &[String]) {
    if sequences.is_empty() {
        return;
    }
    let mut out = std::io::stdout();
    for sequence in sequences {
        let _ = out.write_all(sequence.as_bytes());
    }
    let _ = out.flush();
}

fn legacy_permission(enabled: bool) -> PermissionMode {
    if enabled {
        PermissionMode::Yolo
    } else {
        PermissionMode::Auto
    }
}

/// Apply a merged runtime wake directly to the selected cached projection.
/// Returns `true` only when every event belongs to the selected session and
/// forms a contiguous sequence starting at `cached.last_sequence + 1`.
fn apply_runtime_wake_directly(
    cached: &mut Option<(SessionId, blora_session::SessionProjection)>,
    selected_session_id: Option<&SessionId>,
    wake: &event_pump::RuntimeWake,
) -> bool {
    if wake.events.is_empty() {
        return false;
    }
    let Some(selected_session_id) = selected_session_id else {
        return false;
    };
    let current_last_sequence = {
        let Some((cached_id, projection)) = cached.as_ref() else {
            return false;
        };
        if cached_id != selected_session_id {
            return false;
        }
        projection.last_sequence
    };
    let mut expected = current_last_sequence.saturating_add(1);
    for event in &wake.events {
        if &event.session_id != selected_session_id || event.sequence != expected {
            return false;
        }
        if event.validate().is_err() || event.decode_payload().is_err() {
            return false;
        }
        expected = expected.saturating_add(1);
    }
    let mut valid = true;
    {
        let Some((_, projection)) = cached.as_mut() else {
            return false;
        };
        for event in &wake.events {
            if projection.apply(event).is_err() {
                // `apply` advances `last_sequence` before decoding. Drop the
                // partially updated cache and schedule a full refresh instead
                // of ever exposing or reusing an inconsistent projection.
                valid = false;
                break;
            }
        }
    }
    if !valid {
        *cached = None;
        return false;
    }
    true
}

#[cfg(test)]
mod runtime_wake_projection_tests {
    use super::*;
    use crate::event_pump::RuntimeWake;
    use blora_events::{KnownPayload, NewEvent, SessionTitleChanged};
    use blora_types::SystemClock;

    fn title_event(session: &SessionId, sequence: u64, title: &str) -> blora_events::EventEnvelope {
        blora_events::EventEnvelope::from_new(
            NewEvent::new(
                session.clone(),
                KnownPayload::SessionTitleChanged(SessionTitleChanged {
                    title: title.to_owned(),
                    generated: false,
                }),
            ),
            sequence,
            &SystemClock,
        )
        .unwrap()
    }

    #[test]
    fn runtime_wake_applies_contiguous_events_without_cloning_projection() {
        let session = SessionId::generate();
        let projection = sample_projection(&session);
        let mut cached = Some((session.clone(), projection));
        let wake = RuntimeWake {
            session_id: Some(session.clone()),
            projection_dirty: true,
            events: vec![title_event(&session, 2, "second")],
            ..RuntimeWake::default()
        };
        assert!(apply_runtime_wake_directly(
            &mut cached,
            Some(&session),
            &wake
        ));
        let (_, applied) = cached.unwrap();
        assert_eq!(applied.last_sequence, 2);
        assert_eq!(applied.session.unwrap().title.as_deref(), Some("second"));
    }

    #[test]
    fn runtime_wake_rejects_sequence_gaps_and_wrong_sessions() {
        let session = SessionId::generate();
        let other = SessionId::generate();
        let projection = sample_projection(&session);
        let mut cached = Some((session.clone(), projection));
        let gap = RuntimeWake {
            session_id: Some(session.clone()),
            events: vec![title_event(&session, 3, "gap")],
            ..RuntimeWake::default()
        };
        assert!(!apply_runtime_wake_directly(
            &mut cached,
            Some(&session),
            &gap
        ));
        let wrong = RuntimeWake {
            session_id: Some(other.clone()),
            events: vec![title_event(&other, 2, "wrong")],
            ..RuntimeWake::default()
        };
        assert!(!apply_runtime_wake_directly(
            &mut cached,
            Some(&session),
            &wrong
        ));
        assert_eq!(cached.as_ref().unwrap().1.last_sequence, 1);
    }

    fn sample_projection(session: &SessionId) -> blora_session::SessionProjection {
        let mut projection = blora_session::SessionProjection::new();
        projection.session = Some(blora_session::SessionRecord {
            id: session.clone(),
            title: Some("first".into()),
            workspace_path: "/tmp".into(),
            mode: Mode::Code,
            status: blora_types::SessionStatus::Active,
            parent_session_id: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        });
        projection.last_sequence = 1;
        projection
    }
}

#[cfg(test)]
mod daemon_projection_update_tests {
    use super::*;
    use blora_events::{KnownPayload, NewEvent, SessionCreated, SubagentSpawned};
    use blora_types::SystemClock;

    #[test]
    fn daemon_update_always_carries_the_loaded_canonical_projection() {
        let session = SessionId::generate();
        let child = SessionId::generate();
        let agent = AgentId::generate();
        let mut projection = blora_session::SessionProjection::new();
        projection
            .apply(
                &blora_events::EventEnvelope::from_new(
                    NewEvent::new(
                        session.clone(),
                        KnownPayload::SessionCreated(SessionCreated {
                            title: None,
                            workspace_path: "/tmp".into(),
                            mode: Mode::Code,
                            parent_session_id: None,
                        }),
                    ),
                    1,
                    &SystemClock,
                )
                .unwrap(),
            )
            .unwrap();
        projection
            .apply(
                &blora_events::EventEnvelope::from_new(
                    NewEvent::new(
                        session.clone(),
                        KnownPayload::SubagentSpawned(SubagentSpawned {
                            agent_id: agent.clone(),
                            role: "worker".into(),
                            child_session_id: Some(child),
                            prompt: None,
                            depth: 1,
                        }),
                    ),
                    2,
                    &SystemClock,
                )
                .unwrap(),
            )
            .unwrap();
        let update = main_daemon::ViewUpdate {
            sessions: None,
            active: session,
            projection: Some(projection),
            projection_base: None,
            projection_events: Vec::new(),
            approvals: Vec::new(),
            interrupted: false,
            recovery_blocked: false,
            running: false,
            agent_error: None,
            sessions_dirty: false,
            workspace_default: None,
        };
        assert_eq!(update.projection.unwrap().subagents[0].id, agent);
    }
}
