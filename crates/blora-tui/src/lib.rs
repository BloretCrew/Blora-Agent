// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Terminal UI. Renders session projections, never provider payloads.

pub mod approval_backend;
mod conversation;
mod crewrouter;
pub mod daemon_client;
mod daemon_projection;
pub mod daemon_ui;
mod dialogs;
pub mod display_preferences;
mod i18n;
mod main_daemon;
mod main_daemon_git;
mod markdown;
mod onboarding;
mod question;
mod right_panel;
mod right_terminal;
mod selection;
pub mod session_actions;
mod session_mentions;
mod session_picker;
pub mod session_snapshot_view;
pub mod session_usage;
mod slash;
mod theme;
pub mod usage_backend;
mod usage_stats;
mod view;

use dialogs::{DialogId, DialogStack};

use std::io::{self, Write, stdout};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use blora_policy::PermissionMode;
use blora_runtime::{CancelToken, RunOptions, Runtime};
use blora_session::TranscriptItem;
use blora_storage::{CreateSession, CreateTask};
use blora_types::{AgentId, Mode, Result, SessionId, TaskId};
use crossterm::cursor::{Hide, Show};
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers,
    MouseButton, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

const TOOL_SUMMARY_DOUBLE_CLICK: Duration = Duration::from_millis(500);
const SCROLL_ANIMATION_DURATION: Duration = Duration::from_millis(180);
const DRAWER_ANIMATION_DURATION: Duration = Duration::from_millis(280);

#[derive(Default)]
struct ScrollAnimation {
    from: usize,
    to: usize,
    started: Option<Instant>,
}

#[derive(Default)]
struct DrawerAnimation {
    from: f64,
    to: f64,
    started: Option<Instant>,
}

impl DrawerAnimation {
    fn set(&mut self, target: f64, now: Instant) {
        if self.to == target {
            return;
        }
        self.from = self.value(now);
        self.to = target;
        self.started = Some(now);
    }
    fn value(&self, now: Instant) -> f64 {
        let Some(started) = self.started else {
            return self.to;
        };
        let t = now.saturating_duration_since(started).as_secs_f64()
            / DRAWER_ANIMATION_DURATION.as_secs_f64();
        let t = t.clamp(0.0, 1.0);
        let eased = t * t * (3.0 - 2.0 * t);
        self.from + (self.to - self.from) * eased
    }
    fn active(&self, now: Instant) -> bool {
        self.started.is_some_and(|at| {
            now.saturating_duration_since(at) < DRAWER_ANIMATION_DURATION && self.from != self.to
        })
    }
}

impl ScrollAnimation {
    fn set_target(&mut self, current: usize, target: usize, now: Instant) {
        self.from = self.value(current, now);
        self.to = target;
        self.started = Some(now);
    }

    fn value(&self, fallback: usize, now: Instant) -> usize {
        let Some(started) = self.started else {
            return fallback;
        };
        let t = (now.saturating_duration_since(started).as_secs_f64()
            / SCROLL_ANIMATION_DURATION.as_secs_f64())
        .clamp(0.0, 1.0);
        let eased = 1.0 - (1.0 - t).powi(3);
        (self.from as f64 + (self.to as f64 - self.from as f64) * eased)
            .round()
            .max(0.0) as usize
    }

    fn active(&self, now: Instant) -> bool {
        self.started.is_some_and(|started| {
            now.saturating_duration_since(started) < SCROLL_ANIMATION_DURATION
                && self.from != self.to
        })
    }
}

#[derive(Default)]
struct ToolSummaryClick {
    pending: Option<(view::Hit, Instant)>,
}

impl ToolSummaryClick {
    fn register(&mut self, hit: Option<&view::Hit>, now: Instant) -> bool {
        let Some(hit @ (view::Hit::ToolSummary(_) | view::Hit::SideToolSummary(_, _))) = hit else {
            self.pending = None;
            return false;
        };
        if self.pending.as_ref().is_some_and(|(previous, time)| {
            previous == hit && now.saturating_duration_since(*time) <= TOOL_SUMMARY_DOUBLE_CLICK
        }) {
            self.pending = None;
            return true;
        }
        self.pending = Some((hit.clone(), now));
        false
    }
}

fn git_file_double_click(
    pending: &mut Option<(String, Instant)>,
    path: &str,
    now: Instant,
) -> bool {
    if pending.as_ref().is_some_and(|(previous, at)| {
        previous == path && now.saturating_duration_since(*at) <= Duration::from_millis(500)
    }) {
        *pending = None;
        true
    } else {
        *pending = Some((path.to_owned(), now));
        false
    }
}

#[cfg(test)]
mod scroll_animation_tests {
    use super::{SCROLL_ANIMATION_DURATION, ScrollAnimation};
    use std::time::{Duration, Instant};

    #[test]
    fn scroll_interpolates_and_finishes_at_target() {
        let start = Instant::now();
        let mut animation = ScrollAnimation::default();
        animation.set_target(0, 12, start);
        assert_eq!(animation.value(12, start), 0);
        assert!(animation.value(12, start + SCROLL_ANIMATION_DURATION / 2) > 0);
        assert_eq!(animation.value(12, start + SCROLL_ANIMATION_DURATION), 12);
        assert!(!animation.active(start + SCROLL_ANIMATION_DURATION));
    }

    #[test]
    fn retarget_starts_from_current_interpolated_position() {
        let start = Instant::now();
        let mut animation = ScrollAnimation::default();
        animation.set_target(0, 12, start);
        let mid = start + SCROLL_ANIMATION_DURATION / 2;
        let current = animation.value(12, mid);
        animation.set_target(current, 0, mid);
        assert_eq!(animation.value(0, mid), current);
        assert!(animation.value(0, mid + Duration::from_millis(30)) < current);
    }
}

fn global_quit(event: &Event) -> bool {
    matches!(event, Event::Key(key)
        if key.kind == KeyEventKind::Press
            && key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c' | 'q')))
}

fn closing_consumes_input(visuals: &dialogs::DialogVisuals, event: &Event) -> bool {
    visuals.closing_barrier() && !global_quit(event)
}

use conversation::browse_input_history;

#[cfg(test)]
mod input_history_tests {
    use super::{
        DialogId, Instant, browse_input_history, closing_consumes_input, dialogs, global_quit,
    };
    use crossterm::event::{Event, KeyCode, KeyModifiers, MouseButton};
    #[test]
    fn closing_animation_consumes_keyboard_mouse_scroll_and_paste_but_not_quit() {
        use crossterm::event::{KeyEvent, MouseEvent, MouseEventKind};
        let start = Instant::now();
        let mut visuals = dialogs::DialogVisuals::default();
        visuals.sync(&[DialogId::Settings], start);
        visuals.sync(&[], start + dialogs::TRANSITION_DURATION);
        for event in [
            Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL)),
            Event::Paste("should not reach draft".into()),
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: 1,
                row: 1,
                modifiers: KeyModifiers::NONE,
            }),
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 1,
                row: 1,
                modifiers: KeyModifiers::NONE,
            }),
        ] {
            assert!(closing_consumes_input(&visuals, &event));
            assert!(!global_quit(&event));
        }
        for code in ['c', 'q'] {
            let event = Event::Key(KeyEvent::new(KeyCode::Char(code), KeyModifiers::CONTROL));
            assert!(!closing_consumes_input(&visuals, &event));
            assert!(global_quit(&event));
        }
        visuals.sync(&[], start + dialogs::TRANSITION_DURATION * 2);
        assert!(!closing_consumes_input(
            &visuals,
            &Event::Paste("draft".into())
        ));
    }

    #[test]
    fn arrows_browse_history_and_restore_unsubmitted_draft() {
        let history = vec!["first".into(), "second".into()];
        let mut index = None;
        let mut draft = String::new();
        let mut input = "unfinished".to_owned();
        for expected in ["second", "first", "first"] {
            browse_input_history(&history, &mut index, &mut draft, &mut input, true);
            assert_eq!(input, expected);
        }
        for expected in ["second", "unfinished", "unfinished"] {
            browse_input_history(&history, &mut index, &mut draft, &mut input, false);
            assert_eq!(input, expected);
        }
        assert!(index.is_none());
    }
    #[test]
    fn empty_history_preserves_input_and_editing_starts_new_draft() {
        let mut index = None;
        let mut draft = String::new();
        let mut input = "draft".to_owned();
        browse_input_history(&[], &mut index, &mut draft, &mut input, true);
        assert_eq!(input, "draft");
        let history = vec!["old".into()];
        browse_input_history(&history, &mut index, &mut draft, &mut input, true);
        input.push_str(" edited");
        index = None;
        browse_input_history(&history, &mut index, &mut draft, &mut input, true);
        browse_input_history(&history, &mut index, &mut draft, &mut input, false);
        assert_eq!(input, "old edited");
    }
}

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
    let daemon = client.as_ref().cloned().map(main_daemon::MainDaemon::spawn);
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
    let mut settings_dialog: Option<view::SettingsDialog> = None;
    let mut harness_dialog: Option<view::HarnessDialog> = None;
    let mut permission_dialog: Option<view::PermissionDialog> = None;
    let mut context_dialog: Option<view::ContextDialog> = None;
    let mut tool_dialog: Option<view::ToolDialog> = None;
    let mut tool_detail_dialog: Option<view::ToolDetailDialog> = None;
    let mut git_dialog: Option<view::GitDialog> = None;
    let mut git_file_click: Option<(String, Instant)> = None;
    let (git_diff_tx, git_diff_rx) =
        std::sync::mpsc::channel::<(u64, PathBuf, String, Result<String>)>();
    let mut git_diff_generation = 0u64;
    let mut git_diff_requested: Option<(PathBuf, String, String)> = None;
    let (git_generation_tx, git_generation_rx) =
        std::sync::mpsc::channel::<(u64, String, Result<String>)>();
    let mut git_generation_id = 0u64;
    let (git_sync_tx, git_sync_rx) = std::sync::mpsc::channel::<(u64, Result<String>)>();
    let mut git_sync_id = 0u64;
    let mut mode_menu: Option<view::ModeMenu> = None;
    let mut project_picker: Option<view::ProjectPicker> = None;
    let mut folder_picker: Option<view::FolderPicker> = None;
    let mut question_dialog: Option<question::QuestionForm> = None;
    let mut session_picker: Option<view::SessionPicker> = None;
    let mut session_generation = 0u64;
    let session_coordinator = session_picker::PickerCoordinator::new(2);
    let (catalog_tx, catalog_rx) =
        std::sync::mpsc::channel::<(Vec<blora_catalog::CatalogEntry>, Option<String>)>();
    let mut catalog_loading = false;
    let (crew_oauth_tx, crew_oauth_rx) =
        std::sync::mpsc::channel::<(usize, Result<blora_crewrouter::OAuthCredential>)>();
    let (crew_tree_tx, crew_tree_rx) =
        std::sync::mpsc::channel::<(u64, Result<blora_crewrouter::ModelLibrary>)>();
    let (crew_provider_models_tx, crew_provider_models_rx) =
        std::sync::mpsc::channel::<(u64, usize, usize, Result<Vec<blora_crewrouter::CrewModel>>)>();
    let mut crew_tree_generation = 0u64;
    let mut crew_provider_generation = 0u64;
    let mut crew_oauth_generation = 0usize;
    // PassPort user token of the logged-in user; drives the default provider.
    let mut passport_user_token: Option<String> = None;
    let mut passport_username = String::from("you");
    let mut passport_needs_login = true;
    let mut passport_startup_error = None;
    let preferences: &dyn display_preferences::DisplayPreferencesBackend =
        match (runtime, client.as_ref()) {
            (Some(runtime), None) => runtime,
            (None, Some(client)) => client,
            _ => unreachable!("exactly one TUI backend is required"),
        };
    let mut reduce_motion = preferences.reduce_motion().unwrap_or(false);
    let mut message_roles = preferences.message_roles().unwrap_or(true);
    if let Some(runtime) = runtime
        && let Ok(users) = runtime.list_users()
    {
        for user in &users {
            match usable_passport_token(runtime, user) {
                Ok(Some(token)) => {
                    passport_user_token = Some(token);
                    passport_needs_login = false;
                    passport_username =
                        passport_display_name(user).unwrap_or_else(|| "you".to_owned());
                    break;
                }
                Ok(None) => {}
                Err(err) => {
                    passport_startup_error = Some(format!("检查账号失败：{err}；请重试登录"))
                }
            }
        }
        // Do not start an interactive login on every TUI launch. An expired
        // access token is reported as unavailable; the user can run /login.
        if passport_user_token.is_none() {
            passport_needs_login = true;
        }
    }
    let mut onboarding = if let Some(runtime) = runtime {
        let onboarding_version = runtime.tui_onboarding_version()?;
        if onboarding_version < onboarding::VERSION && passport_user_token.is_some() {
            runtime.complete_tui_onboarding(onboarding::VERSION)?;
        }
        onboarding::needs_onboarding(onboarding_version, passport_user_token.is_some())
            .then(|| onboarding::Onboarding::new(false))
    } else {
        passport_username = "daemon".to_owned();
        None
    };
    if onboarding.is_some() {
        dialog_stack.activate(DialogId::Onboarding);
    }
    if let Some(guide) = onboarding.as_mut()
        && let Some(error) = passport_startup_error.as_ref()
    {
        guide.error(error.clone());
    }
    let picker_backend: &dyn session_picker::SessionPickerBackend = match (runtime, client.as_ref())
    {
        (Some(runtime), None) => runtime,
        (None, Some(client)) => client,
        _ => unreachable!("exactly one TUI backend is required"),
    };
    let mut sessions = picker_backend
        .session_summaries()
        .map_err(blora_types::BloraError::Other)?;
    let mut index = 0usize;
    if let Some(daemon) = &daemon {
        let command = sessions
            .iter()
            .find(|row| row.status != blora_types::SessionStatus::Archived)
            .map_or(main_daemon::Command::Create(None, Mode::Code), |row| {
                main_daemon::Command::Select(row.id.clone())
            });
        daemon_ui
            .dispatch(daemon, command)
            .map_err(blora_types::BloraError::Other)?;
    } else if let Some(runtime) = runtime
        && sessions.is_empty()
    {
        create_session(runtime, workspace, Mode::Code, None)?;
        sessions = runtime.list_sessions()?;
    }
    enable_raw_mode().map_err(blora_types::BloraError::exec)?;
    let mut stdout = stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture, Hide)
        .map_err(blora_types::BloraError::exec)?;
    if std::env::var_os("NO_COLOR").is_none() {
        let _ = write!(stdout, "{}", theme::Theme::current().terminal_osc());
        let _ = stdout.flush();
    }
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend).map_err(blora_types::BloraError::exec)?;
    let mut input = String::new();
    let mut input_history: Vec<String> = Vec::new();
    let mut history_index: Option<usize> = None;
    let mut history_draft = String::new();
    let mut paste_preview: Option<String> = None;
    let mut status = if daemon.is_some() {
        "Daemon 主界面 · /sessions 选择 · /new 新建 · /quit 退出".to_owned()
    } else if passport_needs_login {
        passport_startup_error
            .unwrap_or_else(|| "PassPort 未登录或令牌已过期，请执行 /login".to_owned())
    } else {
        String::new()
    };
    let mut permission_mode = PermissionMode::Ask;
    let mut confirmed_permission = permission_mode;
    let mut scroll = 0usize;
    let mut scroll_animation = ScrollAnimation::default();
    let mut sidebar = view::SidebarState::default();
    let mut drawer_animation = DrawerAnimation::default();
    let mut right_panel = right_panel::RightPanel::default();
    let mut search: Option<String> = None;
    let mut hide_tools = false;
    let mut mentions = session_mentions::SessionMentions::default();
    let mut slash_selected = 0usize;
    let mut last_slash_token = String::new();
    let mut model_override = String::new();
    let mut provider_override = String::new();
    let mut git_status: Option<view::GitStatusInfo> = None;
    let mut git_status_workspace: Option<PathBuf> = None;
    let mut notice: Option<String> = None;
    let mut tick = 0u64;
    let mut last_window_title = String::new();
    let mut last_routing_session: Option<SessionId> = None;
    let mut dialog_session: Option<SessionId> = None;
    let mut pointer: Option<(u16, u16)> = None;
    let mut text_selection: Option<selection::Selection> = None;
    let mut selecting_text = false;
    // True selects the left divider; false selects the right divider.
    let mut resizing_sidebar: Option<bool> = None;
    let mut tool_summary_click = ToolSummaryClick::default();
    let mut hits = view::HitMap::default();
    let mut transcript_cache = view::TranscriptCache::default();
    let mut cancel = CancelToken::new();
    let mut cached: Option<(SessionId, blora_session::SessionProjection)> = None;
    let result = thread::scope(|scope| -> Result<()> {
        let _right_cancel = right_panel.cancel_guard();
        let mut session_job: Option<thread::ScopedJoinHandle<'_, ()>> = None;
        let mut git_diff_job: Option<thread::ScopedJoinHandle<'_, ()>> = None;
        let mut job: Option<thread::ScopedJoinHandle<'_, Result<blora_types::RunId>>> = None;
        let mut git_generation: Option<thread::ScopedJoinHandle<'_, ()>> = None;
        let mut side_jobs: Vec<thread::ScopedJoinHandle<'_, ()>> = Vec::new();
        let mut git_sync: Option<thread::ScopedJoinHandle<'_, ()>> = None;
        let mut git_header: Option<
            thread::ScopedJoinHandle<'_, (PathBuf, Option<view::GitStatusInfo>)>,
        > = None;
        let mut git_header_after = Instant::now() - Duration::from_secs(1);
        loop {
            if provider_dialog.is_none()
                && add_provider_dialog.is_none()
                && permission_dialog.is_none()
                && context_dialog.is_none()
            {
                right_panel.control_owner = right_panel::ControlOwner::Main;
            }
            if guard_bypass_transition(&mut permission_mode, confirmed_permission) {
                right_panel.control_owner = right_panel::ControlOwner::Main;
                permission_dialog = Some(view::PermissionDialog::bypass_warning());
                dialog_stack.activate(DialogId::Permission);
            } else {
                confirmed_permission = permission_mode;
            }
            if let Ok((catalog, error)) = catalog_rx.try_recv() {
                catalog_loading = false;
                if let Some(dialog) = add_provider_dialog.as_mut() {
                    dialog.catalog = catalog;
                    dialog.error = error;
                    dialog.loading = false;
                    dialog.clamp_catalog_selected();
                }
            }
            if let Some(daemon) = &daemon {
                if daemon_ui.drain(
                    daemon,
                    &mut sessions,
                    &mut index,
                    &mut cached,
                    &mut status,
                    &mut notice,
                    &mut right_panel,
                    &mut sidebar,
                    &mut context_dialog,
                    &mut git_dialog,
                    &mut git_status,
                ) {
                    break Ok(());
                }
            } else {
                refresh_sessions_from(picker_backend, &mut sessions, &mut index);
            }
            if session_job.as_ref().is_some_and(|job| job.is_finished()) {
                if let Some(job) = session_job.take() {
                    let _ = job.join();
                }
            }
            if let Ok((generation, result)) = crew_oauth_rx.try_recv() {
                if generation == crew_oauth_generation {
                    match result {
                        Ok(credential) => {
                            if let Some(dialog) = add_provider_dialog.as_mut() {
                                if let Some(cancel) = dialog.cancel_token.take() {
                                    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                                }
                                let connection = blora_crewrouter::Connection {
                                    base_url: dialog.custom_base.clone(),
                                    api_key: String::new(),
                                    key_id: None,
                                    oauth: Some(credential),
                                };
                                match blora_crewrouter::save_connection(&connection) {
                                    Ok(()) => {
                                        dialog.oauth_waiting = false;
                                        dialog.error = Some(
                                            "OAuth 已连接并安全保存。Enter 载入模型库并完成设置。"
                                                .into(),
                                        );
                                        dialog.device_code = None;
                                        if let Ok(connection) = blora_crewrouter::load_connection()
                                        {
                                            if let Some(connection) = connection {
                                                let tx = crew_tree_tx.clone();
                                                let generation =
                                                    crew_tree_generation.wrapping_add(1);
                                                crew_tree_generation = generation;
                                                scope.spawn(move || {
                                                    let result =
                                                        blora_crewrouter::Client::new(connection)
                                                            .model_library_tree()
                                                            .map_err(|e| {
                                                                blora_types::BloraError::provider(
                                                                    e.to_string(),
                                                                )
                                                            });
                                                    let _ = tx.send((generation, result));
                                                });
                                            }
                                        }
                                    }
                                    Err(e) => dialog.error = Some(e.to_string()),
                                }
                            }
                        }
                        Err(e) => {
                            if let Some(dialog) = add_provider_dialog.as_mut() {
                                dialog.oauth_waiting = false;
                                dialog.error = Some(format!("OAuth 授权失败：{e}"));
                            }
                        }
                    }
                }
            }
            if let Ok((generation, result)) = crew_tree_rx.try_recv() {
                if generation == crew_tree_generation {
                    if let Some(dialog) = provider_dialog.as_mut() {
                        match result {
                            Ok(library) => {
                                dialog.crew_library = Some(library);
                                dialog.loading = false;
                                dialog.error = None;
                                dialog.crew_team_selected = 0;
                                dialog.crew_provider_selected = 0;
                                dialog.crew_model_selected = 0;
                            }
                            Err(error) => {
                                dialog.loading = false;
                                dialog.error =
                                    Some(format!("CrewRouter Team 目录载入失败：{error}"));
                            }
                        }
                    }
                }
            }
            if let Ok((generation, team_index, provider_index, result)) =
                crew_provider_models_rx.try_recv()
            {
                if generation == crew_provider_generation {
                    if let Some(dialog) = provider_dialog.as_mut() {
                        match result {
                            Ok(models) => {
                                if let Some(provider) = dialog
                                    .crew_library
                                    .as_mut()
                                    .and_then(|l| l.teams.get_mut(team_index))
                                    .and_then(|t| t.providers.get_mut(provider_index))
                                {
                                    provider.models = models;
                                    provider.models_loaded = true;
                                }
                                dialog.loading = false;
                                dialog.error = None
                            }
                            Err(error) => {
                                dialog.loading = false;
                                dialog.error = Some(error.to_string())
                            }
                        }
                    }
                }
            }
            for update in session_coordinator.drain() {
                if let Some(picker) = session_picker.as_mut() {
                    picker.apply(update, &sessions);
                }
            }
            if let Some(picker) = session_picker.as_mut() {
                picker.refresh(&sessions);
                if session_job.is_none() && picker.ready() {
                    let request = picker.request(&sessions);
                    session_job = Some(session_coordinator.spawn(scope, picker_backend, request));
                }
            } else {
                session_coordinator.invalidate();
            }
            if let Some(runtime) = runtime
                && let Some(guide) = onboarding.as_mut()
                && let Some(user) = guide.poll()
            {
                match runtime.upsert_passport_user(
                    &user.username,
                    user.nickname.as_deref(),
                    user.avatar.as_deref(),
                    user.email.as_deref(),
                    user.apptoken.as_deref(),
                    user.refresh_token.as_deref(),
                    Some(
                        chrono::Utc::now()
                            + chrono::Duration::seconds(user.expires_in.unwrap_or(3600) as i64),
                    ),
                ) {
                    Ok(_) => {
                        passport_user_token = user
                            .apptoken
                            .clone()
                            .filter(|token| !token.trim().is_empty());
                        passport_needs_login = passport_user_token.is_none();
                        passport_username = user.display_name().to_owned();
                        status = format!("PassPort 登录成功：{}", user.display_name());
                        if let Some(dialog) = provider_dialog.as_mut() {
                            let mut updated = open_provider_dialog(
                                &provider_override,
                                &model_override,
                                passport_user_token.is_some(),
                            );
                            if let Some(current) = dialog.current()
                                && let Some(selected) = updated
                                    .options
                                    .iter()
                                    .position(|option| option.id == current.id)
                            {
                                updated.selected = selected;
                            }
                            updated.pane = dialog.pane;
                            updated.model_selected = dialog
                                .model_selected
                                .min(updated.current_models().len().saturating_sub(1));
                            updated.fullscreen = dialog.fullscreen;
                            updated.minimized = dialog.minimized;
                            *dialog = updated;
                        }
                        if passport_needs_login {
                            guide.error("账号未返回可用令牌，请重新登录".to_owned());
                        }
                    }
                    Err(err) => guide.error(format!("保存账号失败：{err}，请重试")),
                }
            }
            let mut live_dialogs = Vec::new();
            if project_picker.is_some() {
                live_dialogs.push(DialogId::Project);
            }
            if folder_picker.is_some() {
                live_dialogs.push(DialogId::Folder);
            }
            if session_picker.is_some() {
                live_dialogs.push(DialogId::Session);
            }
            if mode_menu.is_some() {
                live_dialogs.push(DialogId::Mode);
            }
            if git_dialog.is_some() {
                live_dialogs.push(DialogId::Git);
            }
            if tool_detail_dialog.is_some() {
                live_dialogs.push(DialogId::ToolDetail);
            }
            if tool_dialog.is_some() {
                live_dialogs.push(DialogId::Tool);
            }
            if passport_dialog.is_some() {
                live_dialogs.push(DialogId::Passport);
            }
            if add_provider_dialog.is_some() {
                live_dialogs.push(DialogId::AddProvider);
            }
            if theme_dialog.is_some() {
                live_dialogs.push(DialogId::Theme);
            }
            if provider_dialog.is_some() {
                live_dialogs.push(DialogId::Provider);
            }
            if context_dialog.is_some() {
                live_dialogs.push(DialogId::Context);
            }
            if harness_dialog.is_some() {
                live_dialogs.push(DialogId::Harness);
            }
            if permission_dialog.is_some() {
                live_dialogs.push(DialogId::Permission);
            }
            if settings_dialog.is_some() {
                live_dialogs.push(DialogId::Settings);
            }
            if onboarding.is_some() {
                live_dialogs.push(DialogId::Onboarding);
            }
            dialog_stack.sync(&live_dialogs);
            let active_workspace = sessions
                .get(index)
                .map(|session| PathBuf::from(&session.workspace_path))
                .unwrap_or_else(|| workspace.to_path_buf());
            let size = terminal.size().map_err(blora_types::BloraError::exec)?;
            let drawer_available = match sidebar.drawer() {
                view::MobileDrawer::Left => size.width < 100 || size.height < 18,
                view::MobileDrawer::Right => size.width < 124 || size.height < 18,
                view::MobileDrawer::None => true,
            };
            if !drawer_available {
                sidebar.set_drawer(view::MobileDrawer::None);
                drawer_animation.set(0.0, Instant::now());
            }
            if let Some(runtime) = runtime {
                right_panel.sync(
                    runtime,
                    &active_workspace,
                    ratatui::layout::Rect::new(0, 0, size.width, size.height),
                );
            } else {
                right_panel.sync_daemon_geometry(ratatui::layout::Rect::new(
                    0,
                    0,
                    size.width,
                    size.height,
                ));
                drawer_animation.set(
                    f64::from(sidebar.drawer() != view::MobileDrawer::None),
                    Instant::now(),
                );
            }
            if right_panel.file_confirmation_pending() && (size.width < 124 || size.height < 18) {
                sidebar.set_drawer(view::MobileDrawer::Right);
                drawer_animation.set(1.0, Instant::now());
                right_panel.focused = true;
            }
            right_panel.sync_mobile_area(
                ratatui::layout::Rect::new(0, 0, size.width, size.height),
                sidebar.drawer() == view::MobileDrawer::Right,
            );
            right_panel.inherit_controls(permission_mode, &model_override, &provider_override);
            right_panel.reduce_motion = reduce_motion;
            let session_id = sessions.get(index).map(|item| item.id.clone());
            if dialog_session != session_id {
                git_dialog = None;
                tool_dialog = None;
                tool_detail_dialog = None;
                context_dialog = None;
                harness_dialog = None;
                question_dialog = None;
                git_file_click = None;
                git_diff_requested = None;
                git_diff_generation = git_diff_generation.wrapping_add(1);
                git_generation_id = git_generation_id.wrapping_add(1);
                git_sync_id = git_sync_id.wrapping_add(1);
                dialog_session.clone_from(&session_id);
                dialog_visuals.clear();
                live_dialogs.retain(|id| {
                    !matches!(
                        id,
                        DialogId::Git
                            | DialogId::Tool
                            | DialogId::ToolDetail
                            | DialogId::Context
                            | DialogId::Harness
                    )
                });
                dialog_stack.sync(&live_dialogs);
            }
            // Keep one projection per selected session and apply only new events.
            if let Some(runtime) = runtime
                && let Some(id) = session_id.as_ref()
            {
                if cached.as_ref().map(|(cached_id, _)| cached_id) != Some(id) {
                    cached = Some((id.clone(), blora_session::SessionProjection::new()));
                }
                if let Some((_, projection)) = cached.as_mut()
                    && runtime.refresh_projection(id, projection).is_err()
                {
                    cached = None;
                }
            } else if runtime.is_some() {
                cached = None;
            }
            let projection = cached.as_ref().map(|(_, projection)| projection);
            let (side_question, question_session, question_workspace, pending_question) =
                right_panel.question_target(
                    projection,
                    question_dialog.as_ref(),
                    session_id.as_ref(),
                    &active_workspace,
                );
            let pending_question = if daemon.is_some() {
                pending_question.filter(|pending| {
                    !daemon_ui.interrupted
                        && !pending
                            .questions
                            .iter()
                            .any(|question| matches!(question.kind.as_str(), "file" | "folder"))
                })
            } else {
                pending_question
            };
            let question_opened =
                question::sync(&mut question_dialog, pending_question, &question_workspace);
            if let Some(form) = question_dialog.as_mut() {
                form.owner_label = side_question.then(|| {
                    right_panel
                        .chat
                        .as_ref()
                        .map(|chat| chat.title())
                        .unwrap_or_default()
                });
            }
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
            if question_dialog.is_some() {
                live_dialogs.push(DialogId::Question);
            }
            dialog_stack.sync(&live_dialogs);
            let current_harness = projection.map(|p| p.harness).unwrap_or_default();
            if session_id.as_ref() != last_routing_session.as_ref() {
                last_routing_session = session_id.clone();
                if let Some(projection) = projection {
                    provider_override = projection.provider.clone().unwrap_or_default();
                    model_override = projection.model.clone().unwrap_or_default();
                } else {
                    provider_override.clear();
                    model_override.clear();
                }
            }
            let pending = runtime.map_or_else(
                || daemon_ui.approvals.clone(),
                |runtime| right_panel.approvals(runtime, session_id.as_ref()),
            );
            mentions.sync(&input, input.len(), session_id.as_ref(), &sessions);
            right_panel.sync_mentions(&sessions);
            let slash_hits = slash::matches(&input);
            if slash::command_token(&input).unwrap_or("") != last_slash_token {
                last_slash_token = slash::command_token(&input).unwrap_or("").to_owned();
                slash_selected = 0;
            }
            if !slash_hits.is_empty() {
                slash_selected = slash_selected.min(slash_hits.len() - 1);
            }
            tick = tick.wrapping_add(1);
            let env_model = std::env::var("BLORA_MODEL").unwrap_or_default();
            let env_provider = std::env::var("BLORA_PROVIDER").unwrap_or_default();
            if runtime.is_some() && git_status_workspace.as_ref() != Some(&active_workspace) {
                git_status_workspace = Some(active_workspace.clone());
                git_status = None;
                git_header_after = Instant::now() - Duration::from_secs(1);
            }
            if let Some(handle) = git_header.take_if(|handle| handle.is_finished()) {
                if let Ok((path, info)) = handle.join()
                    && path == active_workspace
                {
                    git_status = info;
                }
            }
            if let Some(runtime) = runtime
                && git_header.is_none()
                && git_header_after.elapsed() >= Duration::from_secs(1)
            {
                git_header_after = Instant::now();
                let workspace = active_workspace.clone();
                git_header = Some(scope.spawn(move || {
                    let info = runtime
                        .git_indicator(&workspace)
                        .ok()
                        .map(git_status_from_indicator);
                    (workspace, info)
                }));
            }
            if let Some(job) = git_diff_job.take_if(|job| job.is_finished()) {
                let _ = job.join();
            }
            if git_dialog.is_none() {
                if git_diff_requested.take().is_some() {
                    git_diff_generation = git_diff_generation.wrapping_add(1);
                }
                git_file_click = None;
            }
            if let Some(runtime) = runtime
                && let Some(dialog) = git_dialog.as_mut()
                && dialog.page == 0
            {
                let file = dialog
                    .info
                    .changed_files()
                    .get(dialog.selected)
                    .map(|file| file.path.clone());
                if let Some(file) = file {
                    if dialog.diff_path.as_ref() != Some(&file) {
                        git_diff_requested = None;
                        git_diff_generation = git_diff_generation.wrapping_add(1);
                        dialog.diff_path = Some(file.clone());
                        dialog.diff_text = "正在读取差异…".to_owned();
                        dialog.diff_scroll = 0;
                    }
                    let fingerprint = format!("{}{}", dialog.info.raw, dialog.info.diff);
                    let key = (active_workspace.clone(), file.clone(), fingerprint);
                    if git_diff_requested.as_ref() != Some(&key) && git_diff_job.is_none() {
                        git_diff_generation = git_diff_generation.wrapping_add(1);
                        let generation = git_diff_generation;
                        dialog.diff_path = Some(file.clone());
                        dialog.diff_text = "正在读取差异…".to_owned();
                        dialog.diff_scroll = 0;
                        git_diff_requested = Some(key);
                        let sender = git_diff_tx.clone();
                        let path = active_workspace.clone();
                        git_diff_job = Some(scope.spawn(move || {
                            let result = if let Some((old, new)) = file.split_once(" -> ") {
                                runtime.git_file_diff(&path, old).and_then(|mut diff| {
                                    diff.push_str(&runtime.git_file_diff(&path, new)?);
                                    Ok(diff)
                                })
                            } else {
                                runtime.git_file_diff(&path, &file)
                            };
                            let _ = sender.send((generation, path, file, result));
                        }));
                    }
                } else {
                    dialog.diff_path = None;
                    dialog.diff_text.clear();
                }
            }
            while let Ok((generation, path, file, result)) = git_diff_rx.try_recv() {
                if generation == git_diff_generation
                    && path == active_workspace
                    && let Some(dialog) = git_dialog.as_mut()
                    && dialog
                        .info
                        .changed_files()
                        .get(dialog.selected)
                        .is_some_and(|selected| selected.path == file)
                {
                    dialog.diff_text = match result {
                        Ok(text) if text.is_empty() => "没有代码差异".to_owned(),
                        Ok(text) => text,
                        Err(err) => format!("读取差异失败：{err}"),
                    };
                }
            }
            let logged_in = passport_user_token.is_some();
            let model = if model_override.is_empty() {
                env_model.as_str()
            } else {
                model_override.as_str()
            };
            let provider = if provider_override.is_empty() {
                if env_provider.is_empty() {
                    "Bloret PassPort"
                } else {
                    env_provider.as_str()
                }
            } else {
                provider_override.as_str()
            };
            let running = job.is_some() || daemon_ui.running;
            let mode = projection
                .and_then(|projection| projection.session.as_ref())
                .map(|session| session.mode.as_str())
                .or_else(|| sessions.get(index).map(|session| session.mode.as_str()))
                .unwrap_or("code");
            let session_title = projection
                .and_then(|projection| projection.session.as_ref())
                .and_then(|session| session.title.as_deref())
                .or_else(|| {
                    sessions
                        .get(index)
                        .and_then(|session| session.title.as_deref())
                });
            let label = view::title_label(projection, session_title);
            let title = view::window_title(running, tick, mode, &label);
            if title != last_window_title {
                last_window_title.clone_from(&title);
                let _ = write!(io::stdout(), "{}", theme::title_osc(&title));
                let _ = execute!(io::stdout(), Hide);
            }
            let animation_now = Instant::now();
            let animated_scroll = scroll_animation.value(scroll, animation_now);
            sidebar.set_drawer_progress(drawer_animation.value(animation_now));
            if sidebar.drawer() != view::MobileDrawer::None
                && !drawer_animation.active(animation_now)
                && drawer_animation.to == 0.0
            {
                sidebar.set_drawer(view::MobileDrawer::None);
            }
            dialog_visuals.sync(dialog_stack.as_slice(), animation_now);
            terminal
                .draw(|frame| {
                    if frame.area().width < 20 || frame.area().height < 10 {
                        hits = view::draw_animated(
                            frame,
                            None,
                            &mut transcript_cache,
                            &mut dialog_visuals,
                            animation_now,
                            onboarding.as_mut(),
                            &passport_username,
                            passport_user_token.is_some(),
                        );
                        return;
                    }
                    if view::canvas_regions(frame.area()).0.is_some() {
                        sidebar.sync(&sessions, index, &active_workspace, frame.area().height);
                    }
                    hits = view::draw_animated(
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
                            status: &status,
                            notice: notice.as_deref(),
                            passport_dialog: passport_dialog.as_ref(),
                            provider_dialog: provider_dialog.as_ref(),
                            add_provider_dialog: add_provider_dialog.as_ref(),
                            theme_dialog: theme_dialog.as_ref(),
                            settings_dialog: settings_dialog.as_ref(),
                            harness_dialog: harness_dialog.as_ref(),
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
                            scroll: animated_scroll,
                            permission_mode,
                            model,
                            provider,
                            mode_menu: mode_menu.as_ref(),
                            project_picker: project_picker.as_ref(),
                            folder_picker: folder_picker.as_ref(),
                            question_dialog: question_dialog.as_ref(),
                            session_picker: session_picker.as_ref(),
                            user_label: &passport_username,
                            running,
                            tick,
                            pointer,
                            text_selection,
                        }),
                        &mut transcript_cache,
                        &mut dialog_visuals,
                        animation_now,
                        onboarding.as_mut(),
                        &passport_username,
                        passport_user_token.is_some(),
                    );
                })
                .map_err(blora_types::BloraError::exec)?;
            if let Some(handle) =
                job.take_if(|handle: &mut thread::ScopedJoinHandle<'_, _>| handle.is_finished())
            {
                match handle.join() {
                    Ok(Ok(_)) => status = "done".to_owned(),
                    Ok(Err(err)) => status = err.to_string(),
                    Err(_) => status = "run thread panicked".to_owned(),
                }
                cancel = CancelToken::new();
            }

            while let Ok((generation, original_message, result)) = git_generation_rx.try_recv() {
                if generation != git_generation_id {
                    continue;
                }
                if let Some(dialog) = git_dialog.as_mut()
                    && dialog.generating_message
                {
                    dialog.generating_message = false;
                    match result {
                        Ok(message) if dialog.message == original_message => {
                            dialog.message = message;
                            dialog.feedback = None;
                        }
                        Ok(_) => dialog.feedback = Some("已保留手动编辑的提交消息".to_owned()),
                        Err(error) => dialog.feedback = Some(error.to_string()),
                    }
                }
            }
            if git_generation
                .as_ref()
                .is_some_and(|handle| handle.is_finished())
            {
                if let Some(handle) = git_generation.take() {
                    let _ = handle.join();
                }
            }
            while let Ok((operation, result)) = git_sync_rx.try_recv() {
                if operation != git_sync_id {
                    continue;
                }
                if let Some(runtime) = runtime
                    && let Some(dialog) = git_dialog.as_mut()
                {
                    dialog.syncing = false;
                    dialog.feedback = Some(match result {
                        Ok(_) => {
                            if let Ok(info) = runtime.workspace_info(&active_workspace) {
                                dialog.info = parse_git_status(&info);
                                git_status = Some(dialog.info.clone());
                            }
                            "同步完成".to_owned()
                        }
                        Err(error) => error.to_string(),
                    });
                }
            }
            if git_sync.as_ref().is_some_and(|handle| handle.is_finished()) {
                if let Some(handle) = git_sync.take() {
                    let _ = handle.join();
                }
            }
            let mut remaining = Vec::new();
            for handle in side_jobs.drain(..) {
                if handle.is_finished() {
                    let _ = handle.join();
                } else {
                    remaining.push(handle);
                }
            }
            side_jobs = remaining;
            if let Some(runtime) = runtime
                && let Some(request) = right_panel.request(
                    permission_mode,
                    if projection.is_some_and(|p| p.harness != blora_types::HarnessKind::Blora) {
                        ""
                    } else {
                        &model_override
                    },
                    if projection.is_some_and(|p| p.harness != blora_types::HarnessKind::Blora) {
                        ""
                    } else {
                        &provider_override
                    },
                    passport_user_token.clone(),
                )
            {
                let tx = right_panel.completions();
                side_jobs.push(scope.spawn(move || {
                    let result = runtime.run(
                        &request.id,
                        &request.prompt,
                        &request.cancel,
                        &request.options,
                    );
                    let status = result
                        .map(|_| i18n::tr("right.done", "已完成"))
                        .unwrap_or_else(|error| error.to_string());
                    let _ = tx.send((request.id, status));
                }));
            }
            let wait_ms = if dialog_visuals.active(animation_now)
                || scroll_animation.active(animation_now)
                || drawer_animation.active(animation_now)
                || right_panel.motion_active(animation_now)
            {
                dialogs::ANIMATION_FRAME.as_millis() as u64
            } else if right_panel.chat.as_ref().is_some_and(|chat| chat.running)
                || job.is_some()
                || git_generation.is_some()
                || git_sync.is_some()
                || session_job.is_some()
                || catalog_loading
                || session_picker
                    .as_ref()
                    .is_some_and(|picker| picker.searching)
            {
                50
            } else {
                200
            };
            if event::poll(Duration::from_millis(wait_ms)).map_err(blora_types::BloraError::exec)? {
                let event = event::read().map_err(blora_types::BloraError::exec)?;
                let top_dialog = dialog_stack.top();
                if top_dialog.is_some()
                    || dialog_visuals.active(Instant::now())
                    || matches!(&event, Event::Resize(_, _))
                {
                    resizing_sidebar = None;
                }
                if let Event::Mouse(mouse) = &event {
                    if mouse.kind == MouseEventKind::Up(MouseButton::Left)
                        && resizing_sidebar.take().is_some()
                    {
                        continue;
                    }
                    if top_dialog.is_none()
                        && !dialog_visuals.active(Instant::now())
                        && sidebar.drawer() == view::MobileDrawer::None
                    {
                        if mouse.kind == MouseEventKind::Drag(MouseButton::Left)
                            && let Some(left) = resizing_sidebar
                        {
                            let screen = terminal.size().map_err(blora_types::BloraError::exec)?;
                            let screen =
                                ratatui::layout::Rect::new(0, 0, screen.width, screen.height);
                            if left {
                                sidebar.resize(right_panel.regions(screen).0, mouse.column);
                            } else {
                                right_panel.resize(screen, mouse.column);
                            }
                            continue;
                        }
                        if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                            let point = (mouse.column, mouse.row).into();
                            if hits
                                .sidebar_divider
                                .is_some_and(|rect| rect.contains(point))
                            {
                                resizing_sidebar = Some(true);
                                selecting_text = false;
                                continue;
                            }
                            if right_panel.resize_hit(mouse.column, mouse.row) {
                                resizing_sidebar = Some(false);
                                selecting_text = false;
                                continue;
                            }
                            if hits.hit(mouse.column, mouse.row) == Some(view::Hit::SidebarToggle) {
                                sidebar.collapsed = !sidebar.collapsed;
                                continue;
                            }
                        }
                    }
                }
                let Some(runtime) = runtime else {
                    if let Some(daemon) = &daemon {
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
                        );
                    }
                    continue;
                };
                if top_dialog.is_none() && !dialog_visuals.active(Instant::now()) {
                    if let Event::Key(key) = &event {
                        if key.kind == KeyEventKind::Press
                            && key.code == KeyCode::Esc
                            && (sidebar.drawer() == view::MobileDrawer::Left
                                || (sidebar.drawer() == view::MobileDrawer::Right
                                    && !right_panel.file_overlay_open()))
                        {
                            sidebar.set_drawer(view::MobileDrawer::None);
                            drawer_animation.set(0.0, Instant::now());
                            continue;
                        }
                    }
                    if let Event::Mouse(mouse) = &event {
                        if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                            let hit = hits.hit(mouse.column, mouse.row);
                            match hit.as_ref() {
                                Some(
                                    view::Hit::MobileDrawerDismiss | view::Hit::MobileDrawerClose,
                                ) => {
                                    drawer_animation.set(0.0, Instant::now());
                                    continue;
                                }
                                Some(view::Hit::MobileLeftToggle) => {
                                    sidebar.set_drawer(view::MobileDrawer::Left);
                                    drawer_animation.set(1.0, Instant::now());
                                    continue;
                                }
                                Some(view::Hit::MobileRightToggle) => {
                                    sidebar.set_drawer(view::MobileDrawer::Right);
                                    drawer_animation.set(1.0, Instant::now());
                                    continue;
                                }
                                Some(view::Hit::MobilePanelTab(_)) => {
                                    right_panel.event(&event, runtime, &active_workspace);
                                    continue;
                                }
                                _ => {}
                            }
                            if sidebar.drawer() == view::MobileDrawer::Left {
                                match hit {
                                    Some(view::Hit::SidebarSession(target)) => {
                                        if target < sessions.len() {
                                            index = target;
                                            cached = None;
                                        }
                                        drawer_animation.set(0.0, Instant::now());
                                    }
                                    Some(
                                        view::Hit::Hint(view::HintAction::New)
                                        | view::Hit::SessionPicker
                                        | view::Hit::ProjectPicker
                                        | view::Hit::SidebarSettings,
                                    ) => {
                                        sidebar.set_drawer(view::MobileDrawer::None);
                                        drawer_animation.set(0.0, Instant::now());
                                    }
                                    _ => {}
                                }
                                continue;
                            }
                            if sidebar.drawer() == view::MobileDrawer::Right {
                                if matches!(
                                    hit,
                                    Some(
                                        view::Hit::MobilePanelClose(_)
                                            | view::Hit::MobilePanelAction
                                    )
                                ) {
                                    right_panel.event(&event, runtime, &active_workspace);
                                }
                                continue;
                            }
                        }
                    }
                }
                if closing_consumes_input(&dialog_visuals, &event) {
                    continue;
                }
                if dialog_visuals.closing_barrier() && global_quit(&event) {
                    if right_panel.focused
                        && matches!(&event, Event::Key(key) if key.code == KeyCode::Char('c'))
                    {
                        continue;
                    }
                    if !right_panel.guard_file_leave() {
                        continue;
                    }
                    cancel.cancel();
                    break Ok(());
                }
                if top_dialog.is_none()
                    && !dialog_visuals.active(Instant::now())
                    && !pending.is_empty()
                    && (if right_panel.chat_focused() {
                        right_panel.draft_empty()
                    } else {
                        !right_panel.focused && input.is_empty()
                    })
                    && let Event::Key(key) = &event
                    && key.modifiers.is_empty()
                    && matches!(key.code, KeyCode::Char('y' | 'n'))
                {
                    let _ = approval_backend::ApprovalBackend::resolve_approval(
                        runtime,
                        pending[0].id.as_str(),
                        key.code == KeyCode::Char('y'),
                    );
                    continue;
                }
                if top_dialog.is_none() && !dialog_visuals.active(Instant::now()) {
                    if right_panel.mention_event(&event) {
                        continue;
                    }
                    if !right_panel.focused || matches!(&event, Event::Mouse(_)) {
                        let mut cursor = input.len();
                        if mentions.event(&event, &mut input, &mut cursor) {
                            history_index = None;
                            right_panel.focused = false;
                            continue;
                        }
                    }
                }
                if top_dialog.is_none() && !dialog_visuals.active(Instant::now()) {
                    let control = match &event {
                        Event::Mouse(mouse)
                            if mouse.kind == MouseEventKind::Down(MouseButton::Left) =>
                        {
                            right_panel.control_hit(mouse.column, mouse.row)
                        }
                        Event::Key(key)
                            if key.code == KeyCode::BackTab && right_panel.chat_focused() =>
                        {
                            Some(right_panel::Control::Permission)
                        }
                        _ => None,
                    };
                    if let Some(control) = control {
                        if let Some(chat) = right_panel.chat.as_ref() {
                            right_panel.control_owner =
                                right_panel::ControlOwner::Side(chat.id.clone());
                            match control {
                                right_panel::Control::Provider => {
                                    let (model, provider) = chat
                                        .route()
                                        .unwrap_or((&model_override, &provider_override));
                                    provider_dialog =
                                        Some(open_provider_dialog(provider, model, logged_in));
                                    dialog_stack.activate(DialogId::Provider);
                                }
                                right_panel::Control::Permission => {
                                    permission_dialog = Some(view::PermissionDialog::new(
                                        chat.permission(permission_mode),
                                    ));
                                    dialog_stack.activate(DialogId::Permission);
                                }
                                right_panel::Control::Context => {
                                    context_dialog = Some(view::ContextDialog {
                                        scroll: 0,
                                        page: 0,
                                        range: 0,
                                        fullscreen: false,
                                        minimized: false,
                                        activity:
                                            usage_backend::UsageActivityBackend::usage_activity(
                                                runtime, 100_000,
                                            )
                                            .unwrap_or_default(),
                                    });
                                    dialog_stack.activate(DialogId::Context);
                                }
                            }
                        }
                        continue;
                    }
                }
                if top_dialog.is_none()
                    && !dialog_visuals.active(Instant::now())
                    && right_panel.chat_focused()
                    && matches!(&event, Event::Key(key) if key.code == KeyCode::Insert || (key.code == KeyCode::Char('v') && key.modifiers.contains(KeyModifiers::CONTROL)))
                {
                    if let Some(text) = read_clipboard_text() {
                        right_panel.event(&Event::Paste(text), runtime, &active_workspace);
                    }
                    continue;
                }
                if top_dialog.is_none()
                    && !dialog_visuals.active(Instant::now())
                    && right_panel.event(&event, runtime, &active_workspace)
                {
                    continue;
                }
                if top_dialog.is_none() && notice.is_some() && hits.notice {
                    let delta = match &event {
                        Event::Key(key)
                            if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) =>
                        {
                            match key.code {
                                KeyCode::PageUp => Some(-4isize),
                                KeyCode::PageDown => Some(4),
                                _ => None,
                            }
                        }
                        Event::Mouse(mouse)
                            if hits.overlay.is_some_and(|area| {
                                area.contains((mouse.column, mouse.row).into())
                            }) =>
                        {
                            match mouse.kind {
                                MouseEventKind::ScrollUp => Some(-3),
                                MouseEventKind::ScrollDown => Some(3),
                                _ => None,
                            }
                        }
                        _ => None,
                    };
                    if let Some(delta) = delta {
                        sidebar.notice_scroll.set(
                            sidebar
                                .notice_scroll
                                .get()
                                .saturating_add_signed(delta)
                                .min(sidebar.notice_max.get()),
                        );
                        continue;
                    }
                }
                if top_dialog == Some(DialogId::Onboarding)
                    && let Some(guide) = onboarding.as_mut()
                {
                    match guide.event(event, passport_user_token.is_some()) {
                        onboarding::Outcome::Stay => {}
                        onboarding::Outcome::Close => {
                            onboarding = None;
                            status = "引导已关闭，未保存完成状态；/onboarding 可重开".to_owned();
                        }
                        onboarding::Outcome::Finish => {
                            match runtime.complete_tui_onboarding(onboarding::VERSION) {
                                Ok(()) => {
                                    onboarding = None;
                                    status = "引导完成".to_owned();
                                }
                                Err(err) => guide.error(format!("保存引导失败：{err}")),
                            }
                        }
                        onboarding::Outcome::Quit => {
                            if !right_panel.guard_file_leave() {
                                continue;
                            }
                            cancel.cancel();
                            break Ok(());
                        }
                    }
                    continue;
                }
                match event {
                    Event::Paste(text) => {
                        if top_dialog == Some(DialogId::Session) {
                            if let Some(picker) = session_picker.as_mut()
                                && !picker.minimized
                            {
                                picker.query.push_str(&text.replace(['\r', '\n'], " "));
                                session_generation = session_coordinator.next_generation();
                                picker.edit(&sessions, session_generation);
                            }
                        } else if top_dialog == Some(DialogId::Question) {
                            if let Some(form) = question_dialog.as_mut()
                                && !form.minimized
                            {
                                form.paste(&text);
                            }
                        } else {
                            paste_into_dialog(
                                top_dialog,
                                &text,
                                &mut add_provider_dialog,
                                &mut git_dialog,
                                &mut input,
                                &mut paste_preview,
                            );
                            if top_dialog.is_none() {
                                history_index = None;
                            }
                        }
                    }
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        if key.modifiers.contains(KeyModifiers::CONTROL)
                            && (key.code == KeyCode::Char('c') || key.code == KeyCode::Char('q'))
                        {
                            if !right_panel.guard_file_leave() {
                                continue;
                            }
                            cancel.cancel();
                            break Ok(());
                        }
                        if key.modifiers.contains(KeyModifiers::CONTROL)
                            && key.code == KeyCode::Char('n')
                            && top_dialog.is_none()
                        {
                            match create_session(
                                runtime,
                                &active_workspace,
                                blora_types::Mode::Code,
                                None,
                            ) {
                                Ok(id) => {
                                    refresh_sessions_from(
                                        picker_backend,
                                        &mut sessions,
                                        &mut index,
                                    );
                                    if let Some(found) =
                                        sessions.iter().position(|item| item.id == id)
                                    {
                                        index = found;
                                    }
                                    status = format!("session {id}");
                                }
                                Err(err) => status = err.to_string(),
                            }
                            continue;
                        }
                        if key.modifiers.contains(KeyModifiers::CONTROL)
                            && key.code == KeyCode::Char('p')
                            && top_dialog.is_none()
                            && input.is_empty()
                        {
                            input.push('/');
                            slash_selected = 0;
                            continue;
                        }
                        if top_dialog.is_none() && key.code == KeyCode::BackTab {
                            permission_mode = permission_mode.cycle();
                            status = i18n::permission_changed(permission_mode);
                            continue;
                        }
                        if top_dialog == Some(DialogId::Harness) {
                            if key.code == KeyCode::Esc {
                                harness_dialog = None;
                            } else if let Some(dialog) = harness_dialog.as_mut() {
                                if let Some(kind) = dialog.key(key.code) {
                                    status = change_harness(
                                        runtime,
                                        session_id.as_ref(),
                                        kind,
                                        job.is_some(),
                                    );
                                    harness_dialog = None;
                                }
                            }
                            continue;
                        }
                        if top_dialog == Some(DialogId::Permission) {
                            if let Some(dialog) = permission_dialog.as_mut() {
                                match dialog.key(key.code) {
                                    view::PermissionAction::Apply(mode) => {
                                        right_panel.apply_permission(mode, &mut permission_mode);
                                        confirmed_permission = permission_mode;
                                        status = i18n::permission_changed(mode);
                                        permission_dialog = None;
                                    }
                                    view::PermissionAction::Close => permission_dialog = None,
                                    view::PermissionAction::None => {}
                                }
                            }
                            continue;
                        }
                        let minimized = match top_dialog {
                            Some(DialogId::Project) => project_picker
                                .as_ref()
                                .is_some_and(|dialog| dialog.minimized),
                            Some(DialogId::Folder) => folder_picker
                                .as_ref()
                                .is_some_and(|dialog| dialog.minimized),
                            Some(DialogId::Session) => session_picker
                                .as_ref()
                                .is_some_and(|dialog| dialog.minimized),
                            Some(DialogId::Mode) => {
                                mode_menu.as_ref().is_some_and(|dialog| dialog.minimized)
                            }
                            Some(DialogId::Git) => {
                                git_dialog.as_ref().is_some_and(|dialog| dialog.minimized)
                            }
                            Some(DialogId::ToolDetail) => tool_detail_dialog
                                .as_ref()
                                .is_some_and(|dialog| dialog.minimized),
                            Some(DialogId::Tool) => {
                                tool_dialog.as_ref().is_some_and(|dialog| dialog.minimized)
                            }
                            Some(DialogId::AddProvider) => add_provider_dialog
                                .as_ref()
                                .is_some_and(|dialog| dialog.minimized),
                            Some(DialogId::Theme) => {
                                theme_dialog.as_ref().is_some_and(|dialog| dialog.minimized)
                            }
                            Some(DialogId::Provider) => provider_dialog
                                .as_ref()
                                .is_some_and(|dialog| dialog.minimized),
                            Some(DialogId::Context) => context_dialog
                                .as_ref()
                                .is_some_and(|dialog| dialog.minimized),
                            Some(DialogId::Settings) => settings_dialog
                                .as_ref()
                                .is_some_and(|dialog| dialog.minimized),
                            Some(DialogId::Question) => question_dialog
                                .as_ref()
                                .is_some_and(|dialog| dialog.minimized),
                            _ => false,
                        };
                        if minimized && key.code != KeyCode::Esc {
                            if key.code == KeyCode::Enter {
                                match top_dialog {
                                    Some(DialogId::Project) => {
                                        if let Some(dialog) = project_picker.as_mut() {
                                            dialog.minimized = false;
                                        }
                                    }
                                    Some(DialogId::Folder) => {
                                        if let Some(dialog) = folder_picker.as_mut() {
                                            dialog.minimized = false;
                                        }
                                    }
                                    Some(DialogId::Session) => {
                                        if let Some(dialog) = session_picker.as_mut() {
                                            dialog.minimized = false;
                                        }
                                    }
                                    Some(DialogId::Mode) => {
                                        if let Some(dialog) = mode_menu.as_mut() {
                                            dialog.minimized = false;
                                        }
                                    }
                                    Some(DialogId::Git) => {
                                        if let Some(dialog) = git_dialog.as_mut() {
                                            dialog.minimized = false;
                                        }
                                    }
                                    Some(DialogId::ToolDetail) => {
                                        if let Some(dialog) = tool_detail_dialog.as_mut() {
                                            dialog.minimized = false;
                                        }
                                    }
                                    Some(DialogId::Tool) => {
                                        if let Some(dialog) = tool_dialog.as_mut() {
                                            dialog.minimized = false;
                                        }
                                    }
                                    Some(DialogId::AddProvider) => {
                                        if let Some(dialog) = add_provider_dialog.as_mut() {
                                            dialog.minimized = false;
                                        }
                                    }
                                    Some(DialogId::Theme) => {
                                        if let Some(dialog) = theme_dialog.as_mut() {
                                            dialog.minimized = false;
                                        }
                                    }
                                    Some(DialogId::Provider) => {
                                        if let Some(dialog) = provider_dialog.as_mut() {
                                            dialog.minimized = false;
                                        }
                                    }
                                    Some(DialogId::Context) => {
                                        if let Some(dialog) = context_dialog.as_mut() {
                                            dialog.minimized = false;
                                        }
                                    }
                                    Some(DialogId::Settings) => {
                                        if let Some(dialog) = settings_dialog.as_mut() {
                                            dialog.minimized = false;
                                        }
                                    }
                                    Some(DialogId::Question) => {
                                        if let Some(dialog) = question_dialog.as_mut() {
                                            dialog.minimized = false;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            continue;
                        }
                        if top_dialog == Some(DialogId::Session) && !minimized {
                            if let Some(picker) = session_picker.as_mut() {
                                let edited = match key.code {
                                    KeyCode::Char(ch)
                                        if !key.modifiers.intersects(
                                            KeyModifiers::CONTROL | KeyModifiers::ALT,
                                        ) =>
                                    {
                                        picker.query.push(ch);
                                        true
                                    }
                                    KeyCode::Backspace => {
                                        picker.query.pop();
                                        true
                                    }
                                    _ => false,
                                };
                                if edited {
                                    session_generation = session_coordinator.next_generation();
                                    picker.edit(&sessions, session_generation);
                                    continue;
                                }
                            }
                        }
                        if top_dialog == Some(DialogId::Folder)
                            && key
                                .modifiers
                                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                        {
                            continue;
                        }
                        if top_dialog == Some(DialogId::Folder)
                            && let Some(picker) = folder_picker.as_mut()
                        {
                            match key.code {
                                KeyCode::Esc => folder_picker = None,
                                KeyCode::Up => {
                                    picker.selected = picker.selected.saturating_sub(1);
                                    picker.scroll = picker.scroll.min(picker.selected);
                                }
                                KeyCode::Down => {
                                    picker.selected = (picker.selected + 1)
                                        .min(picker.entries.len().saturating_sub(1));
                                    picker.scroll =
                                        picker.scroll.max(picker.selected.saturating_sub(9));
                                }
                                KeyCode::Enter => enter_folder(picker, picker.selected),
                                KeyCode::Left => enter_folder(picker, 0),
                                KeyCode::Char('o' | 'O') => {
                                    if let Some(picker) = folder_picker.take() {
                                        open_project(
                                            runtime,
                                            &picker.path,
                                            &mut sessions,
                                            &mut index,
                                            &mut cached,
                                            &mut status,
                                        );
                                    }
                                }
                                _ => {}
                            }
                            continue;
                        }
                        if (key.code == KeyCode::Char('v')
                            && key.modifiers.contains(KeyModifiers::CONTROL))
                            || key.code == KeyCode::Insert
                        {
                            if top_dialog == Some(DialogId::Session) {
                                if let Some(text) = read_clipboard_text()
                                    && let Some(picker) = session_picker.as_mut()
                                    && !picker.minimized
                                {
                                    picker.query.push_str(&text.replace(['\r', '\n'], " "));
                                    session_generation = session_coordinator.next_generation();
                                    picker.edit(&sessions, session_generation);
                                }
                            } else if top_dialog == Some(DialogId::Question) {
                                if let Some(text) = read_clipboard_text()
                                    && let Some(form) = question_dialog.as_mut()
                                    && !form.minimized
                                {
                                    form.paste(&text);
                                }
                            } else if top_dialog.is_none() {
                                paste_clipboard(&mut input, &mut paste_preview);
                                history_index = None;
                            } else if let Some(text) = read_clipboard_text() {
                                paste_into_dialog(
                                    top_dialog,
                                    &text,
                                    &mut add_provider_dialog,
                                    &mut git_dialog,
                                    &mut input,
                                    &mut paste_preview,
                                );
                            }
                            continue;
                        }
                        if key
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                        {
                            continue;
                        }
                        if top_dialog == Some(DialogId::Question)
                            && let Some(form) = question_dialog.as_mut()
                        {
                            if form.minimized {
                                if key.code == KeyCode::Esc {
                                    let request_id = form.request_id.clone();
                                    answer_question(
                                        runtime,
                                        question_session.as_ref(),
                                        &request_id,
                                        None,
                                        &mut status,
                                    );
                                }
                            } else {
                                let action = form.on_key(key.code, &question_workspace);
                                if !matches!(action, question::QuestionAction::None) {
                                    let request_id = form.request_id.clone();
                                    let answer = match action {
                                        question::QuestionAction::Submit(text) => Some(text),
                                        _ => None,
                                    };
                                    answer_question(
                                        runtime,
                                        question_session.as_ref(),
                                        &request_id,
                                        answer,
                                        &mut status,
                                    );
                                }
                            }
                            continue;
                        }
                        match key.code {
                            KeyCode::Esc
                                if top_dialog == Some(DialogId::Provider)
                                    && provider_dialog.as_ref().is_some_and(|d| {
                                        d.confirmation.is_none()
                                            && d.current().is_some_and(|o| o.id == "crewrouter")
                                            && d.crew_nav != view::CrewNav::Teams
                                    }) =>
                            {
                                if let Some(d) = provider_dialog.as_mut() {
                                    if d.crew_nav == view::CrewNav::Models {
                                        d.crew_filter.clear();
                                        d.crew_nav = view::CrewNav::Providers;
                                    } else {
                                        d.crew_nav = view::CrewNav::Teams;
                                    }
                                }
                            }
                            KeyCode::Esc
                                if top_dialog == Some(DialogId::Provider)
                                    && provider_dialog
                                        .as_ref()
                                        .is_some_and(|dialog| dialog.confirmation.is_some()) =>
                            {
                                if let Some(dialog) = provider_dialog.as_mut() {
                                    dialog.confirmation = None;
                                    status = "已取消 CrewRouter 路由变更".to_owned();
                                }
                            }
                            KeyCode::Esc if top_dialog.is_none() && text_selection.is_some() => {
                                text_selection = None;
                                selecting_text = false;
                            }
                            KeyCode::Enter
                                if top_dialog == Some(DialogId::AddProvider)
                                    && add_provider_dialog.as_ref().is_some_and(|d| {
                                        d.custom_id == "crewrouter"
                                            && d.step == view::AddProviderStep::ApiKey
                                            && d.auth_mode == view::CrewAuthMode::OAuthDevice
                                            && d.device_code.is_some()
                                            && !d.oauth_waiting
                                    }) =>
                            {
                                if let Some(d) = add_provider_dialog.as_mut() {
                                    if let Some(device) = d.device_code.clone() {
                                        match blora_crewrouter::poll_device_code(
                                            &d.custom_base,
                                            &device,
                                        ) {
                                            Ok(blora_crewrouter::DevicePoll::Pending) => {
                                                d.error = Some("Authorization pending…".into())
                                            }
                                            Ok(blora_crewrouter::DevicePoll::SlowDown) => {
                                                d.error =
                                                    Some("Please wait before polling again.".into())
                                            }
                                            Ok(blora_crewrouter::DevicePoll::Authorized(
                                                credential,
                                            )) => {
                                                let connection = blora_crewrouter::Connection {
                                                    base_url: d.custom_base.clone(),
                                                    api_key: String::new(),
                                                    key_id: None,
                                                    oauth: Some(credential),
                                                };
                                                match blora_crewrouter::save_connection(&connection)
                                                {
                                                    Ok(()) => {
                                                        if let Some(cancel) = d.cancel_token.take()
                                                        {
                                                            cancel.store(true,std::sync::atomic::Ordering::Relaxed);
                                                            crew_oauth_generation =
                                                                crew_oauth_generation
                                                                    .wrapping_add(1);
                                                        }
                                                        d.oauth_waiting = false;
                                                        d.device_code = None;
                                                        d.auth_mode = view::CrewAuthMode::Choose;
                                                        d.error = Some(
                                                            "OAuth authorization saved.".into(),
                                                        );
                                                    }
                                                    Err(e) => d.error = Some(e.to_string()),
                                                }
                                            }
                                            Err(e) => d.error = Some(e.to_string()),
                                        }
                                    }
                                }
                            }
                            KeyCode::Esc
                                if top_dialog == Some(DialogId::AddProvider)
                                    && add_provider_dialog.as_ref().is_some_and(|d| {
                                        d.custom_id == "crewrouter"
                                            && d.auth_mode == view::CrewAuthMode::OAuthDevice
                                            && d.oauth_waiting
                                    }) =>
                            {
                                if let Some(d) = add_provider_dialog.as_mut() {
                                    if let Some(cancel) = d.cancel_token.take() {
                                        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                                        crew_oauth_generation =
                                            crew_oauth_generation.wrapping_add(1);
                                    }
                                    d.oauth_waiting = false;
                                    d.device_code = None;
                                    d.auth_mode = view::CrewAuthMode::Choose;
                                    d.error = Some("OAuth device authorization cancelled.".into());
                                }
                            }
                            KeyCode::Esc
                                if top_dialog == Some(DialogId::AddProvider)
                                    && add_provider_dialog.is_some() =>
                            {
                                if let Some(dialog) = add_provider_dialog.as_mut() {
                                    if let Some(cancel) = dialog.cancel_token.take() {
                                        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                                        crew_oauth_generation =
                                            crew_oauth_generation.wrapping_add(1);
                                    }
                                    dialog.oauth_waiting = false;
                                    dialog.device_code = None;
                                    dialog.auth_mode = view::CrewAuthMode::Choose;
                                    dialog.error = None;
                                    match dialog.step {
                                        view::AddProviderStep::Catalog => {
                                            add_provider_dialog = None;
                                        }
                                        view::AddProviderStep::CustomId => {
                                            if dialog.custom_id == "crewrouter" {
                                                add_provider_dialog = None;
                                            } else {
                                                dialog.step = view::AddProviderStep::Catalog;
                                            }
                                        }
                                        view::AddProviderStep::CustomBase => {
                                            dialog.step = if dialog.custom_id == "crewrouter" {
                                                view::AddProviderStep::CustomId
                                            } else if dialog.is_custom() {
                                                view::AddProviderStep::CustomId
                                            } else {
                                                view::AddProviderStep::Catalog
                                            };
                                        }
                                        view::AddProviderStep::ApiKey
                                            if dialog.custom_id == "crewrouter" =>
                                        {
                                            dialog.auth_mode = view::CrewAuthMode::Choose;
                                            dialog.api_key.clear();
                                        }
                                        view::AddProviderStep::ApiKey => {
                                            dialog.step = if dialog.needs_base_step() {
                                                view::AddProviderStep::CustomBase
                                            } else {
                                                view::AddProviderStep::Catalog
                                            };
                                        }
                                        view::AddProviderStep::Review => {
                                            dialog.step = view::AddProviderStep::ApiKey;
                                        }
                                    }
                                }
                            }
                            KeyCode::Up
                                if top_dialog == Some(DialogId::AddProvider)
                                    && add_provider_dialog.is_some() =>
                            {
                                if let Some(dialog) = add_provider_dialog.as_mut() {
                                    if dialog.step == view::AddProviderStep::Catalog {
                                        dialog.selected = dialog.selected.saturating_sub(1);
                                    }
                                }
                            }
                            KeyCode::Down
                                if top_dialog == Some(DialogId::AddProvider)
                                    && add_provider_dialog.is_some() =>
                            {
                                if let Some(dialog) = add_provider_dialog.as_mut() {
                                    if dialog.step == view::AddProviderStep::Catalog {
                                        let max = dialog.catalog_len().saturating_sub(1);
                                        dialog.selected = (dialog.selected + 1).min(max);
                                    }
                                }
                            }
                            KeyCode::Left
                                if top_dialog == Some(DialogId::AddProvider)
                                    && (add_provider_dialog.as_ref().is_some_and(|dialog| {
                                        dialog.step == view::AddProviderStep::Review
                                    })) =>
                            {
                                if let Some(dialog) = add_provider_dialog.as_mut() {
                                    dialog.format = cycle_format(dialog.format, -1);
                                    refresh_add_preview(dialog);
                                }
                            }
                            KeyCode::Right
                                if top_dialog == Some(DialogId::AddProvider)
                                    && (add_provider_dialog.as_ref().is_some_and(|dialog| {
                                        dialog.step == view::AddProviderStep::Review
                                    })) =>
                            {
                                if let Some(dialog) = add_provider_dialog.as_mut() {
                                    dialog.format = cycle_format(dialog.format, 1);
                                    refresh_add_preview(dialog);
                                }
                            }
                            KeyCode::Tab
                                if top_dialog == Some(DialogId::AddProvider)
                                    && add_provider_dialog.as_ref().is_some_and(|d| {
                                        d.custom_id == "crewrouter"
                                            && d.step == view::AddProviderStep::ApiKey
                                    }) =>
                            {
                                if let Some(dialog) = add_provider_dialog.as_mut() {
                                    if let Some(flag) = dialog.cancel_token.take() {
                                        flag.store(true, std::sync::atomic::Ordering::Relaxed);
                                        crew_oauth_generation =
                                            crew_oauth_generation.wrapping_add(1);
                                    }
                                    dialog.auth_mode = view::CrewAuthMode::ApiKey;
                                    dialog.device_code = None;
                                    dialog.oauth_waiting = false;
                                    dialog.api_key.clear();
                                    dialog.error = Some(
                                        "API Key 方式已选。输入完整 Key 后按 Enter 验证并保存。"
                                            .into(),
                                    );
                                }
                            }
                            KeyCode::Enter
                                if top_dialog == Some(DialogId::AddProvider)
                                    && add_provider_dialog.as_ref().is_some_and(|d| {
                                        d.custom_id == "crewrouter"
                                            && d.step == view::AddProviderStep::ApiKey
                                            && d.auth_mode == view::CrewAuthMode::ApiKey
                                    }) =>
                            {
                                if let Some(dialog) = add_provider_dialog.as_mut() {
                                    let base = dialog.custom_base.clone();
                                    if dialog.api_key.trim().is_empty() {
                                        dialog.error = Some("API Key 不能为空。".into());
                                    } else {
                                        match crewrouter::connect(&base, &dialog.api_key) {
                                            crewrouter::ConnectResult::Connected {
                                                model_count,
                                            } => {
                                                let connection =
                                                    blora_crewrouter::load_connection()
                                                        .ok()
                                                        .flatten();
                                                if let Some(connection) = connection {
                                                    if let Some(dialog) = provider_dialog.as_mut() {
                                                        dialog.selected = dialog
                                                            .options
                                                            .iter()
                                                            .position(|x| x.id == "crewrouter")
                                                            .unwrap_or(0);
                                                        dialog.crew_library = None;
                                                    }
                                                    let saved = blora_catalog::SavedProvider {
                                                        id: "crewrouter".into(),
                                                        name: "CrewRouter".into(),
                                                        api_key: String::new(),
                                                        base_url: connection.base_url,
                                                        format:
                                                            blora_catalog::MessageFormat::Openai,
                                                        models: vec![blora_catalog::CatalogModel {
                                                            id: "auto".into(),
                                                            name: format!(
                                                                "Connected · {model_count} available models"
                                                            ),
                                                            context: None,
                                                        }],
                                                    };
                                                    status = accept_saved_provider(
                                                        saved,
                                                        &mut provider_override,
                                                        &mut model_override,
                                                        &mut provider_dialog,
                                                        logged_in,
                                                        runtime,
                                                        session_id.as_ref(),
                                                    );
                                                    add_provider_dialog = None;
                                                }
                                            }
                                            crewrouter::ConnectResult::Failed(error) => {
                                                dialog.error = Some(error)
                                            }
                                        }
                                    }
                                }
                            }

                            KeyCode::Enter
                                if top_dialog == Some(DialogId::AddProvider)
                                    && add_provider_dialog.as_ref().is_some_and(|d| {
                                        d.custom_id == "crewrouter"
                                            && d.step == view::AddProviderStep::ApiKey
                                            && d.auth_mode == view::CrewAuthMode::OAuthDevice
                                            && d.device_code.is_some()
                                            && !d.oauth_waiting
                                    }) =>
                            {
                                if let Some(dialog) = add_provider_dialog.as_mut() {
                                    if let Some(device) = dialog.device_code.clone() {
                                        match blora_crewrouter::poll_device_code(
                                            &dialog.custom_base,
                                            &device,
                                        ) {
                                            Ok(blora_crewrouter::DevicePoll::Pending) => {
                                                dialog.error = Some("等待浏览器授权…".into())
                                            }
                                            Ok(blora_crewrouter::DevicePoll::SlowDown) => {
                                                dialog.error =
                                                    Some("请求过快，请稍候再按 Enter。".into())
                                            }
                                            Ok(blora_crewrouter::DevicePoll::Authorized(token)) => {
                                                let connection = blora_crewrouter::Connection {
                                                    base_url: dialog.custom_base.clone(),
                                                    api_key: String::new(),
                                                    key_id: None,
                                                    oauth: Some(token),
                                                };
                                                match blora_crewrouter::save_connection(&connection)
                                                {
                                                    Ok(()) => {
                                                        if let Some(cancel) =
                                                            dialog.cancel_token.take()
                                                        {
                                                            cancel.store(true,std::sync::atomic::Ordering::Relaxed);
                                                        }
                                                        dialog.oauth_waiting = false;
                                                        dialog.auth_mode =
                                                            view::CrewAuthMode::Choose;
                                                        dialog.error=Some("OAuth saved securely; authorization is bound to the selected API Key.".into());
                                                        dialog.device_code = None;
                                                    }
                                                    Err(e) => dialog.error = Some(e.to_string()),
                                                }
                                            }
                                            Err(e) => {
                                                dialog.error = Some(format!("OAuth 轮询失败：{e}"))
                                            }
                                        }
                                    }
                                }
                            }
                            KeyCode::Enter
                                if top_dialog == Some(DialogId::AddProvider)
                                    && add_provider_dialog.as_ref().is_some_and(|d| {
                                        d.custom_id == "crewrouter"
                                            && d.step == view::AddProviderStep::ApiKey
                                            && d.auth_mode == view::CrewAuthMode::Choose
                                    }) =>
                            {
                                if let Some(d) = add_provider_dialog.as_mut() {
                                    d.auth_mode = view::CrewAuthMode::OAuthDevice;
                                    let base = if d.custom_base.is_empty() {
                                        "https://crewrouter.com".to_owned()
                                    } else {
                                        d.custom_base.clone()
                                    };
                                    d.custom_base = base.clone();
                                    d.error = Some("Requesting OAuth device code…".into());
                                    match blora_crewrouter::request_device_code(&base) {
                                        Ok(device) => {
                                            let url = device.verification_uri_complete.clone();
                                            d.device_code = Some(device.clone());
                                            d.oauth_waiting = true;
                                            let cancel =
                                                Arc::new(std::sync::atomic::AtomicBool::new(false));
                                            d.cancel_token = Some(cancel.clone());
                                            crew_oauth_generation =
                                                crew_oauth_generation.wrapping_add(1);
                                            let generation = crew_oauth_generation;
                                            let tx = crew_oauth_tx.clone();
                                            blora_runtime::open_url(&url);
                                            scope.spawn(move || {
                                                let result =
                                                    blora_crewrouter::poll_until_authorized(
                                                        &base, &device, &cancel,
                                                    )
                                                    .map_err(|e| {
                                                        blora_types::BloraError::provider(
                                                            e.to_string(),
                                                        )
                                                    });
                                                let _ = tx.send((generation, result));
                                            });
                                        }
                                        Err(error) => {
                                            d.auth_mode = view::CrewAuthMode::Choose;
                                            d.oauth_waiting = false;
                                            d.error =
                                                Some(format!("CrewRouter OAuth failed: {error}"));
                                        }
                                    }
                                }
                            }
                            KeyCode::Enter
                                if top_dialog == Some(DialogId::AddProvider)
                                    && add_provider_dialog.is_some() =>
                            {
                                if let Some(dialog) = add_provider_dialog.as_mut() {
                                    match advance_add_provider(dialog) {
                                        AddAdvance::Stay => {}
                                        AddAdvance::Saved(saved) => {
                                            status = accept_saved_provider(
                                                saved,
                                                &mut provider_override,
                                                &mut model_override,
                                                &mut provider_dialog,
                                                logged_in,
                                                runtime,
                                                session_id.as_ref(),
                                            );
                                            add_provider_dialog = None;
                                        }
                                        AddAdvance::Fail(err) => {
                                            dialog.error = Some(err);
                                        }
                                    }
                                }
                            }
                            KeyCode::Backspace
                                if top_dialog == Some(DialogId::AddProvider)
                                    && add_provider_dialog.as_ref().is_some_and(|d| {
                                        d.custom_id == "crewrouter"
                                            && d.step == view::AddProviderStep::ApiKey
                                            && d.auth_mode == view::CrewAuthMode::ApiKey
                                    }) =>
                            {
                                if let Some(d) = add_provider_dialog.as_mut() {
                                    d.api_key.pop();
                                }
                            }
                            KeyCode::Backspace
                                if top_dialog == Some(DialogId::AddProvider)
                                    && (add_provider_dialog.as_ref().is_some_and(|dialog| {
                                        matches!(
                                            dialog.step,
                                            view::AddProviderStep::Catalog
                                                | view::AddProviderStep::CustomId
                                                | view::AddProviderStep::CustomBase
                                                | view::AddProviderStep::ApiKey
                                        )
                                    })) =>
                            {
                                if let Some(dialog) = add_provider_dialog.as_mut() {
                                    add_step_buffer(dialog).pop();
                                    if dialog.step == view::AddProviderStep::Catalog {
                                        dialog.clamp_catalog_selected();
                                    }
                                }
                            }
                            KeyCode::Char(ch)
                                if top_dialog == Some(DialogId::AddProvider)
                                    && add_provider_dialog.as_ref().is_some_and(|d| {
                                        d.custom_id == "crewrouter"
                                            && d.step == view::AddProviderStep::ApiKey
                                            && d.auth_mode == view::CrewAuthMode::ApiKey
                                    })
                                    && !key.modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                if let Some(d) = add_provider_dialog.as_mut() {
                                    d.api_key.push(ch);
                                }
                            }
                            KeyCode::Char(ch)
                                if top_dialog == Some(DialogId::AddProvider)
                                    && (add_provider_dialog.as_ref().is_some_and(|dialog| {
                                        matches!(
                                            dialog.step,
                                            view::AddProviderStep::Catalog
                                                | view::AddProviderStep::CustomId
                                                | view::AddProviderStep::CustomBase
                                                | view::AddProviderStep::ApiKey
                                        )
                                    }) && !key.modifiers.contains(KeyModifiers::CONTROL)) =>
                            {
                                if let Some(dialog) = add_provider_dialog.as_mut() {
                                    add_step_buffer(dialog).push(ch);
                                    if dialog.step == view::AddProviderStep::Catalog {
                                        dialog.clamp_catalog_selected();
                                    }
                                }
                            }
                            KeyCode::Backspace
                                if top_dialog == Some(DialogId::Provider)
                                    && provider_dialog.as_ref().is_some_and(|d| {
                                        d.confirmation.is_none()
                                            && d.crew_nav == view::CrewNav::Models
                                            && d.current().is_some_and(|o| o.id == "crewrouter")
                                    }) =>
                            {
                                if let Some(dialog) = provider_dialog.as_mut() {
                                    dialog.crew_filter.pop();
                                    dialog.crew_model_selected = 0;
                                }
                            }
                            KeyCode::Char(ch)
                                if top_dialog == Some(DialogId::Provider)
                                    && provider_dialog.as_ref().is_some_and(|dialog| {
                                        dialog.confirmation.is_none()
                                            && dialog.crew_nav == view::CrewNav::Models
                                            && dialog
                                                .current()
                                                .is_some_and(|option| option.id == "crewrouter")
                                    })
                                    && !key.modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                if let Some(dialog) = provider_dialog.as_mut() {
                                    dialog.crew_filter.push(ch);
                                    dialog.crew_model_selected = 0;
                                }
                            }
                            KeyCode::Left
                                if top_dialog == Some(DialogId::Provider)
                                    && provider_dialog.as_ref().is_some_and(|d| {
                                        d.current().is_some_and(|o| o.id == "crewrouter")
                                            && d.confirmation.is_none()
                                    }) =>
                            {
                                if let Some(d) = provider_dialog.as_mut() {
                                    match d.crew_nav {
                                        view::CrewNav::Models => {
                                            d.crew_nav = view::CrewNav::Providers
                                        }
                                        view::CrewNav::Providers => {
                                            d.crew_nav = view::CrewNav::Teams
                                        }
                                        view::CrewNav::Teams => {
                                            d.pane = view::ProviderPane::Providers
                                        }
                                    }
                                }
                            }
                            KeyCode::Left
                                if top_dialog == Some(DialogId::Provider)
                                    && provider_dialog.as_ref().is_some_and(|dialog| {
                                        dialog.confirmation.is_none()
                                            && !dialog
                                                .current()
                                                .is_some_and(|o| o.id == "crewrouter")
                                    }) =>
                            {
                                if let Some(dialog) = provider_dialog.as_mut() {
                                    dialog.pane = view::ProviderPane::Providers;
                                }
                            }
                            KeyCode::Enter
                                if top_dialog == Some(DialogId::Provider)
                                    && provider_dialog.as_ref().is_some_and(|d| {
                                        d.crew_nav == view::CrewNav::Models
                                            && !d.crew_filter.is_empty()
                                            && d.current().is_some_and(|o| o.id == "crewrouter")
                                            && d.confirmation.is_none()
                                    }) =>
                            {
                                if let Some(d) = provider_dialog.as_mut() {
                                    d.crew_model_selected = 0;
                                    d.search.clear();
                                }
                            }
                            KeyCode::Right
                                if top_dialog == Some(DialogId::Provider)
                                    && provider_dialog.as_ref().is_some_and(|d| {
                                        d.current().is_some_and(|o| o.id == "crewrouter")
                                            && d.confirmation.is_none()
                                    }) =>
                            {
                                if let Some(d) = provider_dialog.as_mut() {
                                    match d.crew_nav {
                                        view::CrewNav::Teams => {
                                            d.crew_nav = view::CrewNav::Providers
                                        }
                                        view::CrewNav::Providers => {
                                            d.crew_nav = view::CrewNav::Models
                                        }
                                        view::CrewNav::Models => {}
                                    }
                                }
                            }
                            KeyCode::Right
                                if top_dialog == Some(DialogId::Provider)
                                    && provider_dialog.as_ref().is_some_and(|d| {
                                        d.confirmation.is_none()
                                            && !d.current().is_some_and(|o| o.id == "crewrouter")
                                    }) =>
                            {
                                if let Some(d) = provider_dialog.as_mut()
                                    && !d.is_add()
                                    && !d.current_models().is_empty()
                                {
                                    d.pane = view::ProviderPane::Models;
                                }
                            }
                            KeyCode::Left | KeyCode::Char('[')
                                if top_dialog.is_none()
                                    && (input.is_empty() && git_dialog.is_none()) =>
                            {
                                index = index.saturating_sub(1);
                            }
                            KeyCode::Right | KeyCode::Char(']')
                                if top_dialog.is_none()
                                    && (input.is_empty() && git_dialog.is_none()) =>
                            {
                                if index + 1 < sessions.len() {
                                    index += 1;
                                }
                            }
                            KeyCode::PageUp
                                if top_dialog.is_none()
                                    && (input.is_empty() && git_dialog.is_none()) =>
                            {
                                scroll_animation.set_target(
                                    scroll,
                                    scroll.saturating_add(8),
                                    Instant::now(),
                                );
                                scroll = scroll_animation.to;
                            }
                            KeyCode::PageDown
                                if top_dialog.is_none()
                                    && (input.is_empty() && git_dialog.is_none()) =>
                            {
                                scroll_animation.set_target(
                                    scroll,
                                    scroll.saturating_sub(8),
                                    Instant::now(),
                                );
                                scroll = scroll_animation.to;
                            }
                            KeyCode::Home if top_dialog.is_none() && (input.is_empty()) => {
                                scroll_animation.set_target(scroll, usize::MAX / 4, Instant::now());
                                scroll = scroll_animation.to;
                            }
                            KeyCode::End if top_dialog.is_none() && (input.is_empty()) => {
                                scroll_animation.set_target(scroll, 0, Instant::now());
                                scroll = 0;
                            }
                            KeyCode::Char('y')
                                if top_dialog.is_none()
                                    && (input.is_empty() && !pending.is_empty()) =>
                            {
                                let _ = approval_backend::ApprovalBackend::resolve_approval(
                                    runtime,
                                    pending[0].id.as_str(),
                                    true,
                                );
                            }
                            KeyCode::Char('n')
                                if top_dialog.is_none()
                                    && (input.is_empty() && !pending.is_empty()) =>
                            {
                                let _ = approval_backend::ApprovalBackend::resolve_approval(
                                    runtime,
                                    pending[0].id.as_str(),
                                    false,
                                );
                            }
                            KeyCode::Left
                                if top_dialog == Some(DialogId::Theme)
                                    && theme_dialog.is_some() =>
                            {
                                if let Some(dialog) = theme_dialog.as_mut() {
                                    dialog.scheme = cycle_scheme(dialog.scheme, -1);
                                    preview_theme_dialog(dialog);
                                }
                            }
                            KeyCode::Right
                                if top_dialog == Some(DialogId::Theme)
                                    && theme_dialog.is_some() =>
                            {
                                if let Some(dialog) = theme_dialog.as_mut() {
                                    dialog.scheme = cycle_scheme(dialog.scheme, 1);
                                    preview_theme_dialog(dialog);
                                }
                            }
                            KeyCode::Up
                                if top_dialog == Some(DialogId::Theme)
                                    && theme_dialog.is_some() =>
                            {
                                if let Some(dialog) = theme_dialog.as_mut() {
                                    dialog.selected = dialog.selected.saturating_sub(1);
                                    preview_theme_dialog(dialog);
                                }
                            }
                            KeyCode::Down
                                if top_dialog == Some(DialogId::Theme)
                                    && theme_dialog.is_some() =>
                            {
                                if let Some(dialog) = theme_dialog.as_mut() {
                                    dialog.selected =
                                        (dialog.selected + 1).min(dialog.options.len() - 1);
                                    preview_theme_dialog(dialog);
                                }
                            }
                            KeyCode::Enter
                                if top_dialog == Some(DialogId::Theme)
                                    && theme_dialog.is_some() =>
                            {
                                if let Some(dialog) = theme_dialog.take() {
                                    status = commit_theme_dialog(&dialog);
                                }
                            }
                            KeyCode::Up
                                if top_dialog == Some(DialogId::Settings)
                                    && settings_dialog.is_some() =>
                            {
                                if let Some(dialog) = settings_dialog.as_mut() {
                                    dialog.selected = dialog.selected.saturating_sub(1);
                                }
                            }
                            KeyCode::Down
                                if top_dialog == Some(DialogId::Settings)
                                    && settings_dialog.is_some() =>
                            {
                                if let Some(dialog) = settings_dialog.as_mut() {
                                    dialog.selected = (dialog.selected + 1)
                                        .min(settings_page_len(dialog.page).saturating_sub(1));
                                }
                            }
                            KeyCode::Tab
                                if top_dialog == Some(DialogId::Settings)
                                    && settings_dialog.is_some() =>
                            {
                                if let Some(dialog) = settings_dialog.as_mut() {
                                    dialog.page = (dialog.page + 1) % 3;
                                    dialog.selected = 0;
                                }
                            }
                            KeyCode::Left | KeyCode::Right
                                if top_dialog == Some(DialogId::Settings)
                                    && settings_dialog.is_some() =>
                            {
                                if settings_dialog
                                    .as_ref()
                                    .is_some_and(|dialog| dialog.page == 0 && dialog.selected == 4)
                                {
                                    dialog_stack.activate(DialogId::Onboarding);
                                    onboarding = Some(onboarding::Onboarding::new(false));
                                    continue;
                                }
                                if let Some(dialog) = settings_dialog.as_mut() {
                                    let increase = key.code == KeyCode::Right;
                                    if let Err(err) = apply_settings_row(
                                        runtime,
                                        &mut reduce_motion,
                                        &mut message_roles,
                                        dialog.page,
                                        dialog.selected,
                                        increase,
                                        &mut permission_mode,
                                        &mut hide_tools,
                                        &mut model_override,
                                        &mut provider_override,
                                    ) {
                                        status = format!("保存设置失败：{err}");
                                    }
                                }
                            }
                            KeyCode::Enter
                                if top_dialog == Some(DialogId::Settings)
                                    && (settings_dialog.as_ref().is_some_and(|dialog| {
                                        dialog.page == 0 && dialog.selected == 4
                                    })) =>
                            {
                                dialog_stack.activate(DialogId::Onboarding);
                                onboarding = Some(onboarding::Onboarding::new(false));
                            }
                            KeyCode::Enter
                                if top_dialog == Some(DialogId::Settings)
                                    && settings_dialog.is_some() =>
                            {
                                settings_dialog = None;
                                status = "设置已保存".to_owned();
                            }
                            KeyCode::Char(ch)
                                if top_dialog == Some(DialogId::Provider)
                                    && provider_dialog.as_ref().is_some_and(|d| {
                                        d.confirmation.is_none()
                                            && d.current().is_some_and(|o| o.id == "crewrouter")
                                            && d.crew_nav == view::CrewNav::Models
                                    })
                                    && !key.modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                if let Some(d) = provider_dialog.as_mut() {
                                    d.crew_filter.push(ch);
                                    d.crew_model_selected = 0;
                                }
                            }
                            KeyCode::Backspace
                                if top_dialog == Some(DialogId::Provider)
                                    && provider_dialog.as_ref().is_some_and(|d| {
                                        d.confirmation.is_none()
                                            && d.current().is_some_and(|o| o.id == "crewrouter")
                                            && d.crew_nav == view::CrewNav::Models
                                    }) =>
                            {
                                if let Some(d) = provider_dialog.as_mut() {
                                    d.crew_filter.pop();
                                    d.crew_model_selected = 0;
                                }
                            }
                            KeyCode::Left
                                if top_dialog == Some(DialogId::Provider)
                                    && provider_dialog.as_ref().is_some_and(|d| {
                                        d.current().is_some_and(|o| o.id == "crewrouter")
                                            && d.confirmation.is_none()
                                    }) =>
                            {
                                if let Some(d) = provider_dialog.as_mut() {
                                    match d.crew_nav {
                                        view::CrewNav::Models => {
                                            d.crew_nav = view::CrewNav::Providers
                                        }
                                        view::CrewNav::Providers => {
                                            d.crew_nav = view::CrewNav::Teams
                                        }
                                        view::CrewNav::Teams => {
                                            d.pane = view::ProviderPane::Providers
                                        }
                                    }
                                }
                            }
                            KeyCode::Right
                                if top_dialog == Some(DialogId::Provider)
                                    && provider_dialog.as_ref().is_some_and(|d| {
                                        d.current().is_some_and(|o| o.id == "crewrouter")
                                            && d.confirmation.is_none()
                                    }) =>
                            {
                                if let Some(d) = provider_dialog.as_mut() {
                                    match d.crew_nav {
                                        view::CrewNav::Teams => {
                                            d.crew_nav = view::CrewNav::Providers
                                        }
                                        view::CrewNav::Providers => {
                                            d.crew_nav = view::CrewNav::Models
                                        }
                                        view::CrewNav::Models => {}
                                    }
                                }
                            }
                            KeyCode::Up
                                if top_dialog == Some(DialogId::Provider)
                                    && provider_dialog.as_ref().is_some_and(|d| {
                                        d.confirmation.is_none()
                                            && d.current().is_some_and(|o| o.id == "crewrouter")
                                    }) =>
                            {
                                if let Some(d) = provider_dialog.as_mut() {
                                    match d.crew_nav {
                                        view::CrewNav::Teams => {
                                            d.crew_team_selected =
                                                d.crew_team_selected.saturating_sub(1)
                                        }
                                        view::CrewNav::Providers => {
                                            d.crew_provider_selected =
                                                d.crew_provider_selected.saturating_sub(1)
                                        }
                                        view::CrewNav::Models => {
                                            d.crew_model_selected =
                                                d.crew_model_selected.saturating_sub(1)
                                        }
                                    }
                                }
                            }
                            KeyCode::Down
                                if top_dialog == Some(DialogId::Provider)
                                    && provider_dialog.as_ref().is_some_and(|d| {
                                        d.confirmation.is_none()
                                            && d.current().is_some_and(|o| o.id == "crewrouter")
                                    }) =>
                            {
                                if let Some(d) = provider_dialog.as_mut() {
                                    match d.crew_nav {
                                        view::CrewNav::Teams => {
                                            d.crew_team_selected = (d.crew_team_selected + 1).min(
                                                d.crew_library
                                                    .as_ref()
                                                    .map(|l| l.teams.len().saturating_sub(1))
                                                    .unwrap_or(0),
                                            )
                                        }
                                        view::CrewNav::Providers => {
                                            d.crew_provider_selected = (d.crew_provider_selected
                                                + 1)
                                            .min(
                                                d.crew_library
                                                    .as_ref()
                                                    .and_then(|l| l.teams.get(d.crew_team_selected))
                                                    .map(|t| t.providers.len().saturating_sub(1))
                                                    .unwrap_or(0),
                                            )
                                        }
                                        view::CrewNav::Models => {
                                            let max = d
                                                .crew_library
                                                .as_ref()
                                                .and_then(|l| l.teams.get(d.crew_team_selected))
                                                .and_then(|t| {
                                                    t.providers.get(d.crew_provider_selected)
                                                })
                                                .map(|p| {
                                                    p.models
                                                        .iter()
                                                        .filter(|m| {
                                                            d.crew_filter.is_empty()
                                                                || m.model_id
                                                                    .to_lowercase()
                                                                    .contains(
                                                                        &d.crew_filter
                                                                            .to_lowercase(),
                                                                    )
                                                                || m.name.to_lowercase().contains(
                                                                    &d.crew_filter.to_lowercase(),
                                                                )
                                                                || m.alias.to_lowercase().contains(
                                                                    &d.crew_filter.to_lowercase(),
                                                                )
                                                        })
                                                        .count()
                                                        .saturating_sub(1)
                                                })
                                                .unwrap_or(0);
                                            d.crew_model_selected =
                                                (d.crew_model_selected + 1).min(max);
                                        }
                                    }
                                }
                            }
                            KeyCode::Up
                                if top_dialog == Some(DialogId::Provider)
                                    && provider_dialog.as_ref().is_some_and(|d| {
                                        !d.current().is_some_and(|o| o.id == "crewrouter")
                                            && d.confirmation.is_none()
                                    }) =>
                            {
                                if let Some(d) = provider_dialog.as_mut() {
                                    match d.pane {
                                        view::ProviderPane::Providers => {
                                            d.selected = d.selected.saturating_sub(1);
                                            d.model_selected = 0
                                        }
                                        view::ProviderPane::Models => {
                                            d.model_selected = d.model_selected.saturating_sub(1)
                                        }
                                    }
                                }
                            }
                            KeyCode::Down
                                if top_dialog == Some(DialogId::Provider)
                                    && provider_dialog.as_ref().is_some_and(|d| {
                                        !d.current().is_some_and(|o| o.id == "crewrouter")
                                            && d.confirmation.is_none()
                                    }) =>
                            {
                                if let Some(d) = provider_dialog.as_mut() {
                                    match d.pane {
                                        view::ProviderPane::Providers => {
                                            d.selected = (d.selected + 1)
                                                .min(d.options.len().saturating_sub(1));
                                            d.model_selected = 0
                                        }
                                        view::ProviderPane::Models => {
                                            let max = d.current_models().len().saturating_sub(1);
                                            d.model_selected = (d.model_selected + 1).min(max)
                                        }
                                    }
                                }
                            }
                            KeyCode::Enter
                                if top_dialog == Some(DialogId::Provider)
                                    && provider_dialog
                                        .as_ref()
                                        .is_some_and(|dialog| dialog.confirmation.is_some()) =>
                            {
                                if let Some(dialog) = provider_dialog.as_mut() {
                                    if let Some(confirm) = dialog.confirmation.take() {
                                        match blora_crewrouter::load_connection()
                                            .map_err(|e| e.to_string())
                                        {
                                            Ok(Some(mut connection)) => {
                                                let client = blora_crewrouter::Client::new(
                                                    connection.clone(),
                                                );
                                                let fresh =
                                                    client.list_keys().ok().and_then(|keys| {
                                                        keys.into_iter().find(|key| {
                                                            key.id == confirm.key_id && key.is_owner
                                                        })
                                                    });
                                                let Some(fresh) = fresh else {
                                                    status = "目标 CrewRouter Key 已不可访问或不再属于当前账户；未更新队列".to_owned();
                                                    continue;
                                                };
                                                let oauth_binding = connection
                                                    .oauth
                                                    .as_ref()
                                                    .and_then(|o| o.api_key_id.as_deref())
                                                    == Some(confirm.key_id.as_str());
                                                let direct_key_match = fresh.key_value.as_deref()
                                                    == Some(connection.api_key.as_str());
                                                let harness_binding = confirm.harness.is_some()
                                                    && connection.key_id.as_deref()
                                                        == Some(confirm.key_id.as_str());
                                                if !direct_key_match
                                                    && !harness_binding
                                                    && !oauth_binding
                                                {
                                                    status = "当前凭据与确认的 CrewRouter Key 不匹配；未更新路由".to_owned();
                                                    continue;
                                                }
                                                if confirm.harness.is_none() {
                                                    if let Some(found) =
                                                        connection.key_id.as_deref().or_else(|| {
                                                            connection.oauth.as_ref().and_then(
                                                                |o| o.api_key_id.as_deref(),
                                                            )
                                                        })
                                                    {
                                                        if found != confirm.key_id {
                                                            status =
                                                                "连接绑定的 Key 已变化；未更新路由"
                                                                    .to_owned();
                                                            continue;
                                                        }
                                                    }
                                                }
                                                let update = if let Some(harness) =
                                                    confirm.harness.as_deref()
                                                {
                                                    client.set_harness_model(
                                                        &confirm.key_id,
                                                        harness,
                                                        Some(&confirm.model_id),
                                                    )
                                                } else if oauth_binding {
                                                    client.set_harness_model(
                                                        &confirm.key_id,
                                                        "deepseek_harness",
                                                        Some(&confirm.model_id),
                                                    )
                                                } else {
                                                    client.set_key_models(
                                                        &confirm.key_id,
                                                        &confirm.queue,
                                                    )
                                                };
                                                match update {
                                                    Ok(()) => {
                                                        if confirm.harness.is_none() {
                                                            connection.key_id =
                                                                Some(confirm.key_id.clone());
                                                        }
                                                        if let Err(error) =
                                                            blora_crewrouter::save_connection(
                                                                &connection,
                                                            )
                                                        {
                                                            status = format!(
                                                                "模型路由已更新，但无法保存连接配置：{error}"
                                                            );
                                                        } else {
                                                            let routing_error = session_id
                                                                .as_ref()
                                                                .and_then(|session_id| {
                                                                    runtime
                                                                        .set_session_routing(
                                                                            session_id,
                                                                            "crewrouter",
                                                                            confirm
                                                                                .model_id
                                                                                .clone(),
                                                                        )
                                                                        .err()
                                                                });
                                                            provider_dialog = None;
                                                            let scope = if confirm.harness.is_some()
                                                            {
                                                                "DeepSeek Harness 专属模型绑定"
                                                            } else {
                                                                "默认模型队列"
                                                            };
                                                            status = routing_error.map(|error| format!("Key 路由已更新，但会话路由更新失败：{error}")).unwrap_or_else(|| format!("已更新 CrewRouter Key「{}」的{scope}", confirm.key_name));
                                                        }
                                                    }
                                                    Err(error) => {
                                                        status = format!(
                                                            "CrewRouter 模型队列更新失败（需 keys.write）：{error}"
                                                        )
                                                    }
                                                }
                                            }
                                            Ok(None) => status = "CrewRouter 连接已删除".to_owned(),
                                            Err(error) => status = error,
                                        }
                                    }
                                }
                            }
                            KeyCode::Enter
                                if top_dialog == Some(DialogId::Provider)
                                    && provider_dialog.as_ref().is_some_and(|d| {
                                        d.confirmation.is_none()
                                            && d.current().is_some_and(|o| o.id == "crewrouter")
                                            && d.crew_nav == view::CrewNav::Providers
                                    }) =>
                            {
                                if let Some(d) = provider_dialog.as_mut() {
                                    let ti = d.crew_team_selected;
                                    let pi = d.crew_provider_selected;
                                    let needs = d
                                        .crew_library
                                        .as_ref()
                                        .and_then(|l| l.teams.get(ti))
                                        .and_then(|t| t.providers.get(pi))
                                        .is_some_and(|p| !p.models_loaded);
                                    d.crew_nav = view::CrewNav::Models;
                                    d.crew_model_selected = 0;
                                    if needs {
                                        if let Ok(Some(connection)) =
                                            blora_crewrouter::load_connection()
                                        {
                                            crew_provider_generation =
                                                crew_provider_generation.wrapping_add(1);
                                            let generation = crew_provider_generation;
                                            let tx = crew_provider_models_tx.clone();
                                            let snapshot = d.crew_library.clone();
                                            d.loading = true;
                                            let _ = tx;
                                            scope.spawn(move || {
                                                let result = snapshot
                                                    .ok_or_else(|| {
                                                        blora_types::BloraError::Other(
                                                            "missing Team directory".into(),
                                                        )
                                                    })
                                                    .and_then(|l| {
                                                        let team =
                                                            l.teams.get(ti).ok_or_else(|| {
                                                                blora_types::BloraError::Other(
                                                                    "Team changed".into(),
                                                                )
                                                            })?;
                                                        let provider = team
                                                            .providers
                                                            .get(pi)
                                                            .ok_or_else(|| {
                                                                blora_types::BloraError::Other(
                                                                    "provider changed".into(),
                                                                )
                                                            })?;
                                                        blora_crewrouter::Client::new(connection)
                                                            .load_provider_models(team, provider)
                                                            .map_err(|e| {
                                                                blora_types::BloraError::provider(
                                                                    e.to_string(),
                                                                )
                                                            })
                                                    });
                                                let _ = tx.send((generation, ti, pi, result));
                                            });
                                        }
                                    }
                                }
                            }
                            KeyCode::Enter
                                if top_dialog == Some(DialogId::Provider)
                                    && provider_dialog.as_ref().is_some_and(|d| {
                                        d.confirmation.is_none()
                                            && d.current().is_some_and(|o| o.id == "crewrouter")
                                            && d.crew_nav == view::CrewNav::Providers
                                    }) =>
                            {
                                if let Some(d) = provider_dialog.as_mut() {
                                    let ti = d.crew_team_selected;
                                    let pi = d.crew_provider_selected;
                                    let needs = d
                                        .crew_library
                                        .as_ref()
                                        .and_then(|l| l.teams.get(ti))
                                        .and_then(|t| t.providers.get(pi))
                                        .is_some_and(|p| !p.models_loaded);
                                    d.crew_nav = view::CrewNav::Models;
                                    d.crew_model_selected = 0;
                                    if needs {
                                        if let Ok(Some(connection)) =
                                            blora_crewrouter::load_connection()
                                        {
                                            crew_provider_generation =
                                                crew_provider_generation.wrapping_add(1);
                                            let generation = crew_provider_generation;
                                            let tx = crew_provider_models_tx.clone();
                                            let snapshot = d.crew_library.clone();
                                            d.loading = true;
                                            d.error = None;
                                            scope.spawn(move || {
                                                let result = snapshot
                                                    .ok_or_else(|| {
                                                        blora_types::BloraError::Other(
                                                            "missing Team directory".into(),
                                                        )
                                                    })
                                                    .and_then(|l| {
                                                        let team =
                                                            l.teams.get(ti).ok_or_else(|| {
                                                                blora_types::BloraError::Other(
                                                                    "Team changed".into(),
                                                                )
                                                            })?;
                                                        let provider = team
                                                            .providers
                                                            .get(pi)
                                                            .ok_or_else(|| {
                                                                blora_types::BloraError::Other(
                                                                    "provider changed".into(),
                                                                )
                                                            })?;
                                                        blora_crewrouter::Client::new(connection)
                                                            .load_provider_models(team, provider)
                                                            .map_err(|e| {
                                                                blora_types::BloraError::provider(
                                                                    e.to_string(),
                                                                )
                                                            })
                                                    });
                                                let _ = tx.send((generation, ti, pi, result));
                                            });
                                        }
                                    }
                                }
                            }
                            KeyCode::Enter
                                if top_dialog == Some(DialogId::Provider)
                                    && provider_dialog.as_ref().is_some_and(|d| {
                                        d.confirmation.is_none()
                                            && d.current().is_some_and(|o| o.id == "crewrouter")
                                            && d.crew_nav == view::CrewNav::Providers
                                    }) =>
                            {
                                if let Some(d) = provider_dialog.as_mut() {
                                    let ti = d.crew_team_selected;
                                    let pi = d.crew_provider_selected;
                                    let needs = d
                                        .crew_library
                                        .as_ref()
                                        .and_then(|l| l.teams.get(ti))
                                        .and_then(|t| t.providers.get(pi))
                                        .is_some_and(|p| !p.models_loaded);
                                    d.crew_nav = view::CrewNav::Models;
                                    d.crew_model_selected = 0;
                                    if needs {
                                        if let Ok(Some(connection)) =
                                            blora_crewrouter::load_connection()
                                        {
                                            crew_provider_generation =
                                                crew_provider_generation.wrapping_add(1);
                                            let generation = crew_provider_generation;
                                            let tx = crew_provider_models_tx.clone();
                                            let snapshot = d.crew_library.clone();
                                            d.loading = true;
                                            d.error = None;
                                            scope.spawn(move || {
                                                let result = snapshot
                                                    .ok_or_else(|| {
                                                        blora_types::BloraError::Other(
                                                            "missing Team directory".into(),
                                                        )
                                                    })
                                                    .and_then(|l| {
                                                        let team =
                                                            l.teams.get(ti).ok_or_else(|| {
                                                                blora_types::BloraError::Other(
                                                                    "Team changed".into(),
                                                                )
                                                            })?;
                                                        let provider = team
                                                            .providers
                                                            .get(pi)
                                                            .ok_or_else(|| {
                                                                blora_types::BloraError::Other(
                                                                    "provider changed".into(),
                                                                )
                                                            })?;
                                                        blora_crewrouter::Client::new(connection)
                                                            .load_provider_models(team, provider)
                                                            .map_err(|e| {
                                                                blora_types::BloraError::provider(
                                                                    e.to_string(),
                                                                )
                                                            })
                                                    });
                                                let _ = tx.send((generation, ti, pi, result));
                                            });
                                        }
                                    }
                                }
                            }
                            KeyCode::Enter
                                if top_dialog == Some(DialogId::Provider)
                                    && provider_dialog
                                        .as_ref()
                                        .is_some_and(|dialog| dialog.confirmation.is_some()) =>
                            {
                                if let Some(dialog) = provider_dialog.as_mut() {
                                    if dialog.is_add() {
                                        dialog_stack.activate(DialogId::AddProvider);
                                        let mut add_dialog = open_add_provider_dialog();
                                        add_dialog.loading = true;
                                        add_provider_dialog = Some(add_dialog);
                                        if !catalog_loading {
                                            catalog_loading = true;
                                            let tx = catalog_tx.clone();
                                            scope.spawn(move || {
                                                let result = blora_catalog::fetch_catalog();
                                                let (catalog, error) = match result {
                                                    Ok(list) => (list, None),
                                                    Err(err) => (Vec::new(), Some(err.to_string())),
                                                };
                                                let _ = tx.send((catalog, error));
                                            });
                                        }
                                    } else if dialog
                                        .current()
                                        .is_some_and(|option| option.id == "crewrouter")
                                        && blora_crewrouter::load_connection()
                                            .ok()
                                            .flatten()
                                            .is_none()
                                    {
                                        dialog_stack.activate(DialogId::AddProvider);
                                        add_provider_dialog = Some(open_crewrouter_setup_dialog());
                                    } else if dialog
                                        .current()
                                        .is_some_and(|option| !option.available)
                                    {
                                        dialog_stack.activate(DialogId::Onboarding);
                                        onboarding = Some(onboarding::Onboarding::new(true));
                                    } else if dialog.pane == view::ProviderPane::Providers
                                        && !dialog.current_models().is_empty()
                                        && dialog
                                            .current()
                                            .is_some_and(|option| option.id != "crewrouter")
                                    {
                                        dialog.pane = view::ProviderPane::Models;
                                    } else if dialog
                                        .current()
                                        .is_some_and(|option| option.id == "crewrouter")
                                    {
                                        match dialog.crew_nav {
                                            view::CrewNav::Teams => {
                                                dialog.crew_nav = view::CrewNav::Providers
                                            }
                                            view::CrewNav::Providers => {
                                                let ti = dialog.crew_team_selected;
                                                let pi = dialog.crew_provider_selected;
                                                let needs_load = dialog
                                                    .crew_library
                                                    .as_ref()
                                                    .and_then(|l| l.teams.get(ti))
                                                    .and_then(|t| t.providers.get(pi))
                                                    .is_some_and(|p| !p.models_loaded);
                                                dialog.crew_nav = view::CrewNav::Models;
                                                dialog.crew_model_selected = 0;
                                                if needs_load {
                                                    if let Ok(Some(connection)) =
                                                        blora_crewrouter::load_connection()
                                                    {
                                                        crew_provider_generation =
                                                            crew_provider_generation
                                                                .wrapping_add(1);
                                                        let generation = crew_provider_generation;
                                                        let tx = crew_provider_models_tx.clone();
                                                        let snapshot = dialog.crew_library.clone();
                                                        dialog.loading = true;
                                                        dialog.error = None;
                                                        scope.spawn(move||{let result=snapshot.ok_or_else(||blora_types::BloraError::Other("Team directory missing".into())).and_then(|library|{let team=library.teams.get(ti).ok_or_else(||blora_types::BloraError::Other("Team changed".into()))?;let provider=team.providers.get(pi).ok_or_else(||blora_types::BloraError::Other("Provider changed".into()))?;blora_crewrouter::Client::new(connection).load_provider_models(team,provider).map_err(|e|blora_types::BloraError::provider(e.to_string()))});let _=tx.send((generation,ti,pi,result));});
                                                    }
                                                }
                                            }
                                            view::CrewNav::Models => {
                                                let models = dialog
                                                    .crew_library
                                                    .as_ref()
                                                    .and_then(|l| {
                                                        l.teams.get(dialog.crew_team_selected)
                                                    })
                                                    .and_then(|t| {
                                                        t.providers
                                                            .get(dialog.crew_provider_selected)
                                                    })
                                                    .map(|p| p.models.as_slice())
                                                    .unwrap_or(&[]);
                                                if let Some(model) = models
                                                    .iter()
                                                    .filter(|m| {
                                                        dialog.crew_filter.is_empty()
                                                            || m.name.to_lowercase().contains(
                                                                &dialog.crew_filter.to_lowercase(),
                                                            )
                                                            || m.model_id.to_lowercase().contains(
                                                                &dialog.crew_filter.to_lowercase(),
                                                            )
                                                            || m.alias.to_lowercase().contains(
                                                                &dialog.crew_filter.to_lowercase(),
                                                            )
                                                    })
                                                    .nth(dialog.crew_model_selected)
                                                {
                                                    if model.provider_enabled && !model.is_hidden {
                                                        dialog.model_selected =
                                                            dialog.crew_model_selected;
                                                        dialog.pane = view::ProviderPane::Models;
                                                        if let Some(status_text) =
                                                            commit_provider_dialog(
                                                                dialog,
                                                                &mut provider_override,
                                                                &mut model_override,
                                                                runtime,
                                                                session_id.as_ref(),
                                                            )
                                                        {
                                                            status = status_text;
                                                        }
                                                    } else {
                                                        dialog.error=Some("Provider/model disabled or hidden; cannot route".into());
                                                    }
                                                }
                                            }
                                        }
                                    } else if let Some(status_text) = commit_owned_provider_dialog(
                                        &mut right_panel,
                                        dialog,
                                        &mut provider_override,
                                        &mut model_override,
                                        runtime,
                                        session_id.as_ref(),
                                    ) {
                                        provider_dialog = None;
                                        status = status_text;
                                    }
                                }
                            }
                            KeyCode::Up if top_dialog.is_none() && slash::is_open(&input) => {
                                slash_selected = slash_selected.saturating_sub(1);
                            }
                            KeyCode::Down if top_dialog.is_none() && slash::is_open(&input) => {
                                if !slash_hits.is_empty() {
                                    slash_selected = (slash_selected + 1).min(slash_hits.len() - 1);
                                }
                            }
                            KeyCode::Char(ch)
                                if top_dialog == Some(DialogId::Git)
                                    && (git_dialog
                                        .as_ref()
                                        .is_some_and(|dialog| dialog.editing_message)
                                        && !key.modifiers.contains(KeyModifiers::CONTROL)) =>
                            {
                                if let Some(dialog) = git_dialog.as_mut() {
                                    dialog.message.push(ch);
                                }
                            }
                            KeyCode::Backspace
                                if top_dialog == Some(DialogId::Git)
                                    && (git_dialog
                                        .as_ref()
                                        .is_some_and(|dialog| dialog.editing_message)) =>
                            {
                                if let Some(dialog) = git_dialog.as_mut() {
                                    dialog.message.pop();
                                }
                            }
                            KeyCode::Enter
                                if top_dialog == Some(DialogId::Git)
                                    && (git_dialog
                                        .as_ref()
                                        .is_some_and(|dialog| dialog.editing_message)) =>
                            {
                                if let Some(dialog) = git_dialog.as_mut() {
                                    dialog.editing_message = false;
                                }
                            }
                            KeyCode::Left
                                if top_dialog == Some(DialogId::Git) && git_dialog.is_some() =>
                            {
                                if let Some(dialog) = git_dialog.as_mut() {
                                    dialog.page = dialog.page.saturating_sub(1);
                                    dialog.scroll = 0;
                                    dialog.editing_message = false;
                                }
                            }
                            KeyCode::Esc
                                if top_dialog == Some(DialogId::Git) && git_dialog.is_some() =>
                            {
                                if let Some(dialog) = git_dialog.as_mut() {
                                    if dialog.editing_message {
                                        dialog.editing_message = false;
                                    } else {
                                        git_dialog = None;
                                    }
                                }
                            }
                            KeyCode::Right
                                if top_dialog == Some(DialogId::Git) && git_dialog.is_some() =>
                            {
                                if let Some(dialog) = git_dialog.as_mut() {
                                    dialog.page = (dialog.page + 1).min(2);
                                    dialog.scroll = 0;
                                    dialog.editing_message = false;
                                }
                            }
                            KeyCode::PageUp | KeyCode::PageDown
                                if top_dialog == Some(DialogId::Git) && git_dialog.is_some() =>
                            {
                                if let Some(dialog) = git_dialog.as_mut() {
                                    if dialog.page > 0 {
                                        dialog.scroll = if key.code == KeyCode::PageUp {
                                            dialog.scroll.saturating_sub(10)
                                        } else {
                                            dialog.scroll.saturating_add(10)
                                        };
                                        continue;
                                    }
                                    dialog.diff_scroll = if key.code == KeyCode::PageUp {
                                        dialog.diff_scroll.saturating_sub(10)
                                    } else {
                                        dialog
                                            .diff_scroll
                                            .saturating_add(10)
                                            .min(dialog.diff_text.lines().count().saturating_sub(1))
                                    };
                                }
                            }
                            KeyCode::Up
                                if top_dialog == Some(DialogId::Git) && git_dialog.is_some() =>
                            {
                                git_file_click = None;
                                if let Some(dialog) = git_dialog.as_mut() {
                                    if dialog.page > 0 {
                                        dialog.scroll = dialog.scroll.saturating_sub(1);
                                    } else {
                                        dialog.selected = dialog.selected.saturating_sub(1);
                                        dialog.scroll = dialog.scroll.min(dialog.selected);
                                    }
                                }
                            }
                            KeyCode::Down
                                if top_dialog == Some(DialogId::Git) && git_dialog.is_some() =>
                            {
                                git_file_click = None;
                                if let Some(dialog) = git_dialog.as_mut() {
                                    if dialog.page > 0 {
                                        dialog.scroll = dialog.scroll.saturating_add(1).min(
                                            if dialog.page == 1 {
                                                dialog.info.log.lines().count().saturating_sub(1)
                                            } else {
                                                usize::MAX
                                            },
                                        );
                                    } else {
                                        let count = dialog.info.changed_files().len();
                                        dialog.selected =
                                            (dialog.selected + 1).min(count.saturating_sub(1));
                                        dialog.scroll = dialog.selected.saturating_sub(6);
                                    }
                                }
                            }
                            KeyCode::Char(' ')
                                if top_dialog == Some(DialogId::Git) && git_dialog.is_some() =>
                            {
                                if let Some(dialog) = git_dialog.as_mut()
                                    && dialog.page == 0
                                {
                                    toggle_git_file(dialog);
                                }
                            }
                            KeyCode::Insert
                                if top_dialog == Some(DialogId::Git) && git_dialog.is_some() =>
                            {
                                if let Some(dialog) = git_dialog.as_mut()
                                    && dialog.page == 0
                                {
                                    if let Some(text) = read_clipboard_text() {
                                        dialog
                                            .message
                                            .push_str(text.trim_end_matches(['\r', '\n']));
                                        dialog.editing_message = true;
                                    }
                                }
                            }
                            KeyCode::Enter
                                if top_dialog == Some(DialogId::Git) && git_dialog.is_some() =>
                            {
                                if let Some(dialog) = git_dialog.as_mut() {
                                    if dialog.minimized {
                                        dialog.minimized = false;
                                    } else if dialog.page == 0 {
                                        match view::git_primary_action(
                                            &dialog.info,
                                            &dialog.excluded_files,
                                        ) {
                                            view::GitPrimaryAction::Commit(_) => {
                                                commit_git_dialog(
                                                    runtime,
                                                    &active_workspace,
                                                    dialog,
                                                );
                                                git_status = runtime
                                                    .workspace_info(&active_workspace)
                                                    .ok()
                                                    .map(|info| parse_git_status(&info));
                                            }
                                            action @ (view::GitPrimaryAction::Pull
                                            | view::GitPrimaryAction::Push)
                                                if !dialog.syncing && git_sync.is_none() =>
                                            {
                                                dialog.syncing = true;
                                                dialog.feedback = None;
                                                git_sync_id = git_sync_id.wrapping_add(1);
                                                let id = git_sync_id;
                                                let sender = git_sync_tx.clone();
                                                let workspace = active_workspace.clone();
                                                git_sync = Some(scope.spawn(move || {
                                                    let result = runtime.git_sync(
                                                        &workspace,
                                                        matches!(
                                                            action,
                                                            view::GitPrimaryAction::Pull
                                                        ),
                                                    );
                                                    let _ = sender.send((id, result));
                                                }));
                                            }
                                            _ => {}
                                        }
                                    } else if let Ok(info) =
                                        runtime.workspace_info(&active_workspace)
                                    {
                                        dialog.info = parse_git_status(&info);
                                        git_status = Some(dialog.info.clone());
                                    }
                                }
                            }
                            KeyCode::Char(_) | KeyCode::Backspace
                                if top_dialog == Some(DialogId::Git) && git_dialog.is_some() => {}
                            KeyCode::Up if top_dialog.is_none() => {
                                if !input_history.is_empty() {
                                    browse_input_history(
                                        &input_history,
                                        &mut history_index,
                                        &mut history_draft,
                                        &mut input,
                                        true,
                                    );
                                    paste_preview = None;
                                    slash_selected = 0;
                                } else if input.is_empty() {
                                    scroll_animation.set_target(
                                        scroll,
                                        scroll.saturating_add(1),
                                        Instant::now(),
                                    );
                                    scroll = scroll_animation.to;
                                }
                            }
                            KeyCode::Down if top_dialog.is_none() => {
                                if history_index.is_some() {
                                    browse_input_history(
                                        &input_history,
                                        &mut history_index,
                                        &mut history_draft,
                                        &mut input,
                                        false,
                                    );
                                    paste_preview = None;
                                    slash_selected = 0;
                                } else if input.is_empty() {
                                    scroll_animation.set_target(
                                        scroll,
                                        scroll.saturating_sub(1),
                                        Instant::now(),
                                    );
                                    scroll = scroll_animation.to;
                                }
                            }
                            KeyCode::Tab if top_dialog.is_none() && slash::is_open(&input) => {
                                if let Some(cmd) = slash_hits.get(slash_selected) {
                                    input = slash::complete(cmd);
                                    slash_selected = 0;
                                }
                            }
                            KeyCode::Enter if top_dialog.is_none() && mode_menu.is_none() => {
                                if input.starts_with('/') {
                                    if slash::is_open(&input) {
                                        if let Some(cmd) = slash_hits.get(slash_selected) {
                                            if slash::needs_args(cmd) {
                                                input = slash::complete(cmd);
                                                slash_selected = 0;
                                                continue;
                                            }
                                        }
                                    }
                                    let mut command = input.clone();
                                    if slash::is_open(&command) {
                                        if let Some(cmd) = slash_hits.get(slash_selected) {
                                            command = format!("/{}", cmd.name);
                                        }
                                    }
                                    if command.trim() == "/harness" {
                                        input.clear();
                                        slash_selected = 0;
                                        if job.is_some() {
                                            status = i18n::tr(
                                                "harness.running",
                                                "前台运行中不能切换执行内核，请先取消或等待完成",
                                            );
                                        } else {
                                            harness_dialog =
                                                Some(view::HarnessDialog::new(current_harness));
                                            dialog_stack.activate(DialogId::Harness);
                                        }
                                        continue;
                                    }
                                    input.clear();
                                    slash_selected = 0;
                                    if let Some(id) = session_id.as_ref() {
                                        match slash(
                                            runtime,
                                            runtime,
                                            runtime,
                                            runtime,
                                            &mut reduce_motion,
                                            &mut message_roles,
                                            &command,
                                            id,
                                            &mut permission_mode,
                                            &mut sessions,
                                            &mut index,
                                            &active_workspace,
                                            &cancel,
                                            &mut search,
                                            &mut hide_tools,
                                            &mut model_override,
                                            &mut provider_override,
                                        ) {
                                            SlashOutcome::Quit => {
                                                if !right_panel.guard_file_leave() {
                                                    continue;
                                                }
                                                cancel.cancel();
                                                break Ok(());
                                            }
                                            SlashOutcome::Status(text) => {
                                                notice = None;
                                                status = text;
                                            }
                                            SlashOutcome::LoggedOut(text) => {
                                                notice = None;
                                                status = text;
                                                passport_user_token = None;
                                                passport_needs_login = true;
                                                passport_username = "you".to_owned();
                                            }
                                            SlashOutcome::Panel { status: text, body } => {
                                                status = text;
                                                notice = Some(body);
                                            }
                                            SlashOutcome::Login => {
                                                dialog_stack.activate(DialogId::Onboarding);
                                                onboarding =
                                                    Some(onboarding::Onboarding::new(true));
                                            }
                                            SlashOutcome::Onboarding => {
                                                dialog_stack.activate(DialogId::Onboarding);
                                                onboarding =
                                                    Some(onboarding::Onboarding::new(false));
                                            }
                                            SlashOutcome::ProviderDialog => {
                                                dialog_stack.activate(DialogId::Provider);
                                                provider_dialog = Some(open_provider_dialog(
                                                    &provider_override,
                                                    &model_override,
                                                    logged_in,
                                                ));
                                            }
                                            SlashOutcome::ThemeDialog => {
                                                dialog_stack.activate(DialogId::Theme);
                                                theme_dialog = Some(open_theme_dialog());
                                            }
                                            SlashOutcome::SettingsDialog => {
                                                dialog_stack.activate(DialogId::Settings);
                                                settings_dialog = Some(view::SettingsDialog {
                                                    page: 0,
                                                    selected: 0,
                                                    fullscreen: false,
                                                    minimized: false,
                                                });
                                            }
                                        }
                                    }
                                } else if !input.trim().is_empty() {
                                    let Some(id) = session_id.clone() else {
                                        continue;
                                    };
                                    if job.is_some() {
                                        let text = input.clone();
                                        input.clear();
                                        status = match runtime.queue_steer(&id, &text) {
                                            Ok(()) => steer_queued(current_harness),
                                            Err(err) => err.to_string(),
                                        };
                                        continue;
                                    }
                                    if current_harness == blora_types::HarnessKind::Blora
                                        && passport_login_required(
                                            &provider_override,
                                            passport_user_token.as_deref(),
                                        )
                                    {
                                        status =
                                            "PassPort 未登录或令牌已过期，请执行 /login".to_owned();
                                        continue;
                                    }
                                    let prompt = input.clone();
                                    if input_history.last() != Some(&prompt) {
                                        input_history.push(prompt.clone());
                                    }
                                    history_index = None;
                                    input.clear();
                                    notice = None;
                                    status = "running…".to_owned();
                                    let options = tui_run_options(
                                        permission_mode,
                                        &model_override,
                                        &provider_override,
                                        passport_user_token.clone(),
                                    );
                                    let cancel_clone = cancel.clone();
                                    job = Some(scope.spawn(move || {
                                        runtime.run_foreground(
                                            &id,
                                            &prompt,
                                            &cancel_clone,
                                            &options,
                                        )
                                    }));
                                }
                            }
                            KeyCode::Backspace if top_dialog.is_none() => {
                                let mut cursor = input.len();
                                conversation::edit_input(&mut input, &mut cursor, key);
                                history_index = None;
                                paste_preview = None;
                            }
                            KeyCode::Char(ch) if top_dialog.is_none() => {
                                let mut cursor = input.len();
                                conversation::insert_input(
                                    &mut input,
                                    &mut cursor,
                                    &ch.to_string(),
                                );
                                history_index = None;
                                paste_preview = None;
                            }
                            KeyCode::Insert if top_dialog.is_none() => {
                                if let Some(text) = read_clipboard_text() {
                                    insert_pasted_text(&mut input, &mut paste_preview, &text);
                                    history_index = None;
                                }
                            }
                            KeyCode::Esc
                                if top_dialog.is_none()
                                    && (slash::is_open(&input) || input.starts_with('/')) =>
                            {
                                input.clear();
                                paste_preview = None;
                                slash_selected = 0;
                            }
                            KeyCode::Enter
                                if top_dialog == Some(DialogId::Project)
                                    && project_picker.is_some() =>
                            {
                                if let Some(picker) = project_picker.as_ref() {
                                    let projects = project_paths(&sessions);
                                    if picker.selected == projects.len() {
                                        let path = sessions
                                            .get(index)
                                            .map(|session| PathBuf::from(&session.workspace_path))
                                            .unwrap_or_else(|| workspace.to_path_buf());
                                        dialog_stack.activate(DialogId::Folder);
                                        folder_picker = Some(open_folder_picker(&path));
                                    } else if let Some(path) = projects.get(picker.selected) {
                                        if let Some(found) = sessions
                                            .iter()
                                            .position(|session| &session.workspace_path == path)
                                        {
                                            index = found;
                                            cached = None;
                                        }
                                        project_picker = None;
                                    }
                                }
                            }
                            KeyCode::Up
                                if top_dialog == Some(DialogId::Project)
                                    && project_picker.is_some() =>
                            {
                                if let Some(picker) = project_picker.as_mut() {
                                    picker.selected = picker.selected.saturating_sub(1);
                                }
                            }
                            KeyCode::Down
                                if top_dialog == Some(DialogId::Project)
                                    && project_picker.is_some() =>
                            {
                                if let Some(picker) = project_picker.as_mut() {
                                    picker.selected =
                                        (picker.selected + 1).min(project_count(&sessions).min(11));
                                }
                            }
                            KeyCode::Esc
                                if top_dialog == Some(DialogId::Project)
                                    && project_picker.is_some() =>
                            {
                                project_picker = None;
                            }
                            KeyCode::Enter
                                if top_dialog == Some(DialogId::Session)
                                    && session_picker.is_some() =>
                            {
                                if let Some(picker) = session_picker.take() {
                                    if let Some(row) = picker.rows.get(picker.selected)
                                        && let Some(target) =
                                            sessions.iter().position(|session| session.id == row.id)
                                    {
                                        index = target;
                                        cached = None;
                                    }
                                }
                            }
                            KeyCode::Up
                                if top_dialog == Some(DialogId::Session)
                                    && session_picker.is_some() =>
                            {
                                if let Some(picker) = session_picker.as_mut() {
                                    picker.move_selection(false);
                                }
                            }
                            KeyCode::Down
                                if top_dialog == Some(DialogId::Session)
                                    && session_picker.is_some() =>
                            {
                                if let Some(picker) = session_picker.as_mut() {
                                    picker.move_selection(true);
                                }
                            }
                            KeyCode::Esc
                                if top_dialog == Some(DialogId::Session)
                                    && session_picker.is_some() =>
                            {
                                session_picker = None;
                            }
                            KeyCode::Esc
                                if top_dialog == Some(DialogId::Project)
                                    && project_picker.is_some() =>
                            {
                                project_picker = None;
                            }
                            KeyCode::Enter
                                if top_dialog == Some(DialogId::Mode) && mode_menu.is_some() =>
                            {
                                if let Some(menu) = mode_menu.take()
                                    && let Some(id) = session_id.as_ref()
                                {
                                    let option = view::MODE_OPTIONS
                                        [menu.selected.min(view::MODE_OPTIONS.len() - 1)];
                                    match session_actions::SessionModeBackend::set_session_mode(
                                        runtime,
                                        id.as_str(),
                                        option.mode,
                                    ) {
                                        Ok(()) => {
                                            status = format!("已切换到 {} 模式", option.title)
                                        }
                                        Err(err) => status = err.to_string(),
                                    }
                                }
                            }
                            KeyCode::Up
                                if top_dialog == Some(DialogId::Mode) && mode_menu.is_some() =>
                            {
                                if let Some(menu) = mode_menu.as_mut() {
                                    menu.selected = menu.selected.saturating_sub(1);
                                }
                            }
                            KeyCode::Down
                                if top_dialog == Some(DialogId::Mode) && mode_menu.is_some() =>
                            {
                                if let Some(menu) = mode_menu.as_mut() {
                                    menu.selected =
                                        (menu.selected + 1).min(view::MODE_OPTIONS.len() - 1);
                                }
                            }
                            KeyCode::Esc
                                if top_dialog == Some(DialogId::Mode) && mode_menu.is_some() =>
                            {
                                mode_menu = None;
                            }
                            KeyCode::Esc
                                if top_dialog == Some(DialogId::Passport)
                                    && passport_dialog.is_some() =>
                            {
                                passport_dialog = None;
                            }
                            KeyCode::Esc
                                if top_dialog == Some(DialogId::Settings)
                                    && settings_dialog.is_some() =>
                            {
                                settings_dialog = None;
                            }
                            KeyCode::Esc
                                if top_dialog == Some(DialogId::Theme)
                                    && theme_dialog.is_some() =>
                            {
                                if let Some(dialog) = theme_dialog.take() {
                                    cancel_theme_dialog(&dialog);
                                    status = "theme picker cancelled".to_owned();
                                }
                            }
                            KeyCode::Esc
                                if top_dialog == Some(DialogId::Provider)
                                    && provider_dialog.is_some() =>
                            {
                                provider_dialog = None;
                            }
                            KeyCode::Esc
                                if top_dialog == Some(DialogId::Context)
                                    && context_dialog.is_some() =>
                            {
                                context_dialog = None;
                            }
                            KeyCode::Up
                                if top_dialog == Some(DialogId::Context)
                                    && context_dialog.is_some() =>
                            {
                                if let Some(dialog) = context_dialog.as_mut() {
                                    dialog.scroll = dialog.scroll.saturating_sub(1);
                                }
                            }
                            KeyCode::Down
                                if top_dialog == Some(DialogId::ToolDetail)
                                    && tool_detail_dialog.is_some() =>
                            {
                                if let Some(dialog) = tool_detail_dialog.as_mut() {
                                    dialog.scroll = dialog.scroll.saturating_add(1);
                                }
                            }
                            KeyCode::Up
                                if top_dialog == Some(DialogId::ToolDetail)
                                    && tool_detail_dialog.is_some() =>
                            {
                                if let Some(dialog) = tool_detail_dialog.as_mut() {
                                    dialog.scroll = dialog.scroll.saturating_sub(1);
                                }
                            }
                            KeyCode::Esc
                                if top_dialog == Some(DialogId::ToolDetail)
                                    && tool_detail_dialog.is_some() =>
                            {
                                tool_detail_dialog = None;
                            }
                            KeyCode::Down
                                if top_dialog == Some(DialogId::Tool) && tool_dialog.is_some() =>
                            {
                                if let Some(dialog) = tool_dialog.as_mut() {
                                    dialog.scroll = dialog.scroll.saturating_add(1);
                                }
                            }
                            KeyCode::Up
                                if top_dialog == Some(DialogId::Tool) && tool_dialog.is_some() =>
                            {
                                if let Some(dialog) = tool_dialog.as_mut() {
                                    dialog.scroll = dialog.scroll.saturating_sub(1);
                                }
                            }
                            KeyCode::Esc
                                if top_dialog == Some(DialogId::Tool) && tool_dialog.is_some() =>
                            {
                                tool_dialog = None;
                            }
                            KeyCode::Down
                                if top_dialog == Some(DialogId::Context)
                                    && context_dialog.is_some() =>
                            {
                                if let Some(dialog) = context_dialog.as_mut() {
                                    dialog.scroll = dialog.scroll.saturating_add(1);
                                }
                            }
                            KeyCode::Left | KeyCode::BackTab
                                if top_dialog == Some(DialogId::Context)
                                    && context_dialog.is_some() =>
                            {
                                if let Some(dialog) = context_dialog.as_mut() {
                                    dialog.cycle_page(-1);
                                    refresh_context_activity(runtime, dialog);
                                }
                            }
                            KeyCode::Right | KeyCode::Tab
                                if top_dialog == Some(DialogId::Context)
                                    && context_dialog.is_some() =>
                            {
                                if let Some(dialog) = context_dialog.as_mut() {
                                    dialog.cycle_page(1);
                                    refresh_context_activity(runtime, dialog);
                                }
                            }
                            KeyCode::Char('r') | KeyCode::Char('R')
                                if top_dialog == Some(DialogId::Context)
                                    && context_dialog.is_some() =>
                            {
                                if let Some(dialog) = context_dialog.as_mut() {
                                    dialog.cycle_range();
                                    refresh_context_activity(runtime, dialog);
                                }
                            }
                            KeyCode::Esc
                                if top_dialog.is_none()
                                    && sidebar.drawer() != view::MobileDrawer::None =>
                            {
                                drawer_animation.set(0.0, Instant::now());
                            }
                            KeyCode::Esc if top_dialog.is_none() && notice.is_some() => {
                                notice = None;
                            }
                            KeyCode::Esc if top_dialog.is_none() => {
                                input.clear();
                                notice = None;
                                slash_selected = 0;
                            }
                            _ => {}
                        }
                    }
                    Event::Mouse(mouse) => {
                        pointer = Some((mouse.column, mouse.row));
                        match mouse.kind {
                            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                                if top_dialog.is_some() =>
                            {
                                if !hits.modal_area.is_some_and(|rect| {
                                    rect.contains((mouse.column, mouse.row).into())
                                }) {
                                    continue;
                                }
                                let up = mouse.kind == MouseEventKind::ScrollUp;
                                let shift = |value: &mut usize| {
                                    *value = if up {
                                        value.saturating_sub(3)
                                    } else {
                                        value.saturating_add(3)
                                    };
                                };
                                match top_dialog {
                                    Some(DialogId::Session) => {
                                        if let Some(picker) = session_picker.as_mut()
                                            && !picker.minimized
                                        {
                                            for _ in 0..3 {
                                                picker.move_selection(!up);
                                            }
                                        }
                                    }
                                    Some(DialogId::Harness) => {
                                        if let Some(dialog) = harness_dialog.as_mut() {
                                            dialog.key(if up {
                                                KeyCode::Up
                                            } else {
                                                KeyCode::Down
                                            });
                                        }
                                    }
                                    Some(DialogId::Permission) => {
                                        if let Some(dialog) = permission_dialog.as_mut() {
                                            dialog.key(if up {
                                                KeyCode::Up
                                            } else {
                                                KeyCode::Down
                                            });
                                        }
                                    }
                                    Some(DialogId::Git) => {
                                        if let Some(dialog) = git_dialog.as_mut()
                                            && !dialog.minimized
                                        {
                                            if hits.git_diff.is_some_and(|rect| {
                                                rect.contains((mouse.column, mouse.row).into())
                                            }) {
                                                shift(&mut dialog.diff_scroll);
                                                dialog.diff_scroll = dialog.diff_scroll.min(
                                                    dialog
                                                        .diff_text
                                                        .lines()
                                                        .count()
                                                        .saturating_sub(1),
                                                );
                                            } else {
                                                shift(&mut dialog.scroll);
                                            }
                                        }
                                    }
                                    Some(DialogId::Folder) => {
                                        if let Some(dialog) = folder_picker.as_mut()
                                            && !dialog.minimized
                                        {
                                            shift(&mut dialog.scroll);
                                            dialog.scroll = dialog
                                                .scroll
                                                .min(dialog.entries.len().saturating_sub(1));
                                        }
                                    }
                                    Some(DialogId::Question) => {
                                        if let Some(form) = question_dialog.as_mut()
                                            && !form.minimized
                                        {
                                            for _ in 0..3 {
                                                form.scroll_rows(if up { -1 } else { 1 });
                                            }
                                        }
                                    }
                                    Some(DialogId::Tool) => {
                                        if let Some(dialog) = tool_dialog.as_mut()
                                            && !dialog.minimized
                                        {
                                            shift(&mut dialog.scroll);
                                        }
                                    }
                                    Some(DialogId::ToolDetail) => {
                                        if let Some(dialog) = tool_detail_dialog.as_mut()
                                            && !dialog.minimized
                                        {
                                            shift(&mut dialog.scroll);
                                        }
                                    }
                                    Some(DialogId::Context) => {
                                        if let Some(dialog) = context_dialog.as_mut()
                                            && !dialog.minimized
                                        {
                                            shift(&mut dialog.scroll);
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                                if sidebar.scroll(
                                    &hits,
                                    mouse.column,
                                    mouse.row,
                                    mouse.kind == MouseEventKind::ScrollUp,
                                ) => {}
                            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                                if sidebar.drawer() != view::MobileDrawer::None => {}
                            MouseEventKind::ScrollUp => {
                                if hits.over_slash(mouse.column, mouse.row) {
                                    slash_selected = slash_selected.saturating_sub(1);
                                } else {
                                    scroll_animation.set_target(
                                        scroll,
                                        scroll.saturating_add(3),
                                        Instant::now(),
                                    );
                                    scroll = scroll_animation.to;
                                }
                            }
                            MouseEventKind::ScrollDown => {
                                if hits.over_slash(mouse.column, mouse.row) {
                                    slash_selected = (slash_selected + 1)
                                        .min(slash_hits.len().saturating_sub(1));
                                } else {
                                    scroll_animation.set_target(
                                        scroll,
                                        scroll.saturating_sub(3),
                                        Instant::now(),
                                    );
                                    scroll = scroll_animation.to;
                                }
                            }
                            MouseEventKind::Moved | MouseEventKind::Drag(MouseButton::Left) => {
                                if sidebar.drawer() != view::MobileDrawer::None {
                                    continue;
                                }
                                if top_dialog.is_none()
                                    && selecting_text
                                    && let Some(selection) = text_selection.as_mut()
                                {
                                    selection.end = (mouse.column, mouse.row);
                                }
                                let hit = hits.hit(mouse.column, mouse.row);
                                if !dialog_accepts_hit(top_dialog, hit.as_ref()) {
                                    continue;
                                }
                                match hit.as_ref() {
                                    Some(view::Hit::MobileLeftToggle) => {
                                        sidebar.set_drawer(view::MobileDrawer::Left);
                                        drawer_animation.set(1.0, Instant::now());
                                        continue;
                                    }
                                    Some(view::Hit::MobileRightToggle) => {
                                        sidebar.set_drawer(view::MobileDrawer::Right);
                                        drawer_animation.set(1.0, Instant::now());
                                        continue;
                                    }
                                    Some(
                                        view::Hit::MobileDrawerDismiss
                                        | view::Hit::MobileDrawerClose,
                                    ) => {
                                        drawer_animation.set(0.0, Instant::now());
                                        continue;
                                    }
                                    Some(view::Hit::MobilePanelTab(_)) => {
                                        right_panel.event(&event, runtime, &active_workspace);
                                        drawer_animation.set(0.0, Instant::now());
                                        continue;
                                    }
                                    _ => {}
                                }
                                match hit {
                                    Some(view::Hit::PermissionRow(index)) => {
                                        if let Some(dialog) = permission_dialog.as_mut() {
                                            if !dialog.minimized {
                                                dialog.selected = index;
                                            }
                                        }
                                    }
                                    Some(view::Hit::Slash(idx)) => {
                                        slash_selected = idx;
                                    }
                                    Some(view::Hit::ProviderRow(idx)) => {
                                        if let Some(dialog) = provider_dialog.as_mut() {
                                            dialog.selected = idx;
                                            dialog.model_selected = 0;
                                            dialog.confirmation = None;
                                            if dialog
                                                .current()
                                                .is_some_and(|option| option.id == "crewrouter")
                                            {
                                                if !dialog.loading && dialog.crew_library.is_none()
                                                {
                                                    if let Ok(Some(connection)) =
                                                        blora_crewrouter::load_connection()
                                                    {
                                                        crew_tree_generation =
                                                            crew_tree_generation.wrapping_add(1);
                                                        let generation = crew_tree_generation;
                                                        dialog.loading = true;
                                                        let tx = crew_tree_tx.clone();
                                                        scope.spawn(move||{let result=blora_crewrouter::Client::new(connection).model_library_tree().map_err(|error|blora_types::BloraError::provider(error.to_string()));let _=tx.send((generation,result));});
                                                    }
                                                }
                                                dialog.crew_nav = view::CrewNav::Teams;
                                            } else {
                                                dialog.pane = view::ProviderPane::Providers;
                                            }
                                        }
                                    }
                                    Some(view::Hit::ProviderModelRow(idx)) => {
                                        if let Some(d) = provider_dialog.as_mut() {
                                            if d.current().is_some_and(|o| o.id == "crewrouter") {
                                                d.crew_model_selected = idx;
                                                d.crew_nav = view::CrewNav::Models;
                                            } else {
                                                d.model_selected = idx;
                                                d.pane = view::ProviderPane::Models;
                                            }
                                            d.confirmation = None;
                                        }
                                    }
                                    Some(view::Hit::CrewProviderRow(idx)) => {
                                        if let Some(d) = provider_dialog.as_mut() {
                                            d.crew_provider_selected = idx;
                                            d.crew_nav = view::CrewNav::Providers;
                                        }
                                    }
                                    Some(view::Hit::CrewTeamRow(idx)) => {
                                        if let Some(d) = provider_dialog.as_mut() {
                                            d.crew_team_selected = idx;
                                            d.crew_provider_selected = 0;
                                            d.crew_model_selected = 0;
                                            d.crew_nav = view::CrewNav::Teams;
                                        }
                                    }
                                    // Hover only previews the catalog selection.
                                    // It must never change the format: the review
                                    // row used to cycle and refetch on every move.
                                    Some(view::Hit::AddProviderRow(idx)) => {
                                        if let Some(dialog) = add_provider_dialog.as_mut()
                                            && dialog.step == view::AddProviderStep::Catalog
                                        {
                                            dialog.selected = idx;
                                        }
                                    }
                                    Some(view::Hit::ThemeTab(idx)) => {
                                        if let Some(dialog) = theme_dialog.as_mut() {
                                            dialog.scheme = scheme_from_tab(idx);
                                            preview_theme_dialog(dialog);
                                        }
                                    }
                                    Some(view::Hit::ThemeRow(idx)) => {
                                        if let Some(dialog) = theme_dialog.as_mut() {
                                            dialog.selected = idx;
                                            preview_theme_dialog(dialog);
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            MouseEventKind::Up(MouseButton::Left) => {
                                if sidebar.drawer() != view::MobileDrawer::None {
                                    selecting_text = false;
                                    continue;
                                }
                                if let Some(selection) = text_selection
                                    && selecting_text
                                    && top_dialog.is_none()
                                {
                                    if let Some(projection) = projection {
                                        let text = selection::selected_text(
                                            projection,
                                            hits.transcript,
                                            selection,
                                            scroll,
                                            hide_tools,
                                        );
                                        if !text.is_empty() {
                                            status = copy_text_to_clipboard(&text);
                                        }
                                    }
                                }
                                selecting_text = false;
                            }
                            MouseEventKind::Down(MouseButton::Left) => {
                                let hit = hits.hit(mouse.column, mouse.row);
                                if sidebar.drawer() != view::MobileDrawer::None
                                    && !matches!(
                                        hit,
                                        Some(
                                            view::Hit::MobileDrawerDismiss
                                                | view::Hit::MobileDrawerClose
                                                | view::Hit::MobilePanelTab(_)
                                                | view::Hit::MobilePanelClose(_)
                                                | view::Hit::MobilePanelAction
                                                | view::Hit::SidebarSession(_)
                                                | view::Hit::SessionPicker
                                                | view::Hit::ProjectPicker
                                                | view::Hit::SidebarSettings
                                                | view::Hit::Hint(view::HintAction::New)
                                        )
                                    )
                                {
                                    continue;
                                }
                                if !dialog_accepts_hit(top_dialog, hit.as_ref()) {
                                    continue;
                                }
                                match hit.as_ref() {
                                    Some(view::Hit::MobileLeftToggle) => {
                                        sidebar.set_drawer(view::MobileDrawer::Left);
                                        drawer_animation.set(1.0, Instant::now());
                                        continue;
                                    }
                                    Some(view::Hit::MobileRightToggle) => {
                                        sidebar.set_drawer(view::MobileDrawer::Right);
                                        drawer_animation.set(1.0, Instant::now());
                                        continue;
                                    }
                                    Some(
                                        view::Hit::MobileDrawerDismiss
                                        | view::Hit::MobileDrawerClose,
                                    ) => {
                                        drawer_animation.set(0.0, Instant::now());
                                        continue;
                                    }
                                    Some(view::Hit::MobilePanelTab(_)) => {
                                        right_panel.event(&event, runtime, &active_workspace);
                                        drawer_animation.set(0.0, Instant::now());
                                        continue;
                                    }
                                    Some(view::Hit::MobilePanelClose(_)) => {
                                        right_panel.event(&event, runtime, &active_workspace);
                                        drawer_animation.set(0.0, Instant::now());
                                        continue;
                                    }
                                    Some(view::Hit::MobilePanelAction) => {
                                        right_panel.event(&event, runtime, &active_workspace);
                                        continue;
                                    }
                                    _ => {}
                                }
                                if sidebar.drawer() == view::MobileDrawer::Left {
                                    match hit.as_ref() {
                                        Some(view::Hit::SidebarSession(target)) => {
                                            if *target < sessions.len() {
                                                index = *target;
                                                cached = None;
                                            }
                                            drawer_animation.set(0.0, Instant::now());
                                            continue;
                                        }
                                        Some(view::Hit::Hint(view::HintAction::New)) => {
                                            drawer_animation.set(0.0, Instant::now());
                                        }
                                        Some(
                                            view::Hit::SessionPicker
                                            | view::Hit::ProjectPicker
                                            | view::Hit::SidebarSettings,
                                        ) => {
                                            drawer_animation.set(0.0, Instant::now());
                                        }
                                        _ => {}
                                    }
                                }
                                let open_tool_summary =
                                    if tool_dialog.is_none() && tool_detail_dialog.is_none() {
                                        tool_summary_click.register(hit.as_ref(), Instant::now())
                                    } else {
                                        tool_summary_click.register(None, Instant::now());
                                        false
                                    };
                                if top_dialog == Some(DialogId::Question) {
                                    match hit {
                                        Some(view::Hit::TrafficClose) => {
                                            if let Some(form) = question_dialog.as_ref() {
                                                let request_id = form.request_id.clone();
                                                answer_question(
                                                    runtime,
                                                    question_session.as_ref(),
                                                    &request_id,
                                                    None,
                                                    &mut status,
                                                );
                                            }
                                        }
                                        Some(view::Hit::TrafficMinimize) => {
                                            if let Some(form) = question_dialog.as_mut() {
                                                form.minimized = true;
                                                form.fullscreen = false;
                                            }
                                        }
                                        Some(view::Hit::TrafficOpenBrowser) => {
                                            if let Some(form) = question_dialog.as_mut() {
                                                if form.minimized {
                                                    form.minimized = false;
                                                } else {
                                                    form.fullscreen = !form.fullscreen;
                                                }
                                            }
                                        }
                                        Some(view::Hit::QuestionTab(index)) => {
                                            if let Some(form) = question_dialog.as_mut()
                                                && !form.minimized
                                            {
                                                form.click_tab(index);
                                            }
                                        }
                                        Some(view::Hit::QuestionOption(question, option)) => {
                                            if let Some(form) = question_dialog.as_mut()
                                                && !form.minimized
                                            {
                                                form.click_option(question, option);
                                            }
                                        }
                                        Some(view::Hit::QuestionRow(row)) => {
                                            if let Some(form) = question_dialog.as_mut()
                                                && !form.minimized
                                            {
                                                form.click_row(row, &question_workspace);
                                            }
                                        }
                                        _ => {}
                                    }
                                    continue;
                                }
                                if top_dialog == Some(DialogId::Folder) {
                                    match hit {
                                        Some(view::Hit::TrafficClose) => folder_picker = None,
                                        Some(view::Hit::TrafficMinimize) => {
                                            if let Some(picker) = folder_picker.as_mut() {
                                                picker.minimized = true;
                                                picker.fullscreen = false;
                                            }
                                        }
                                        Some(view::Hit::TrafficOpenBrowser) => {
                                            if let Some(picker) = folder_picker.as_mut() {
                                                if picker.minimized {
                                                    picker.minimized = false;
                                                } else {
                                                    picker.fullscreen = !picker.fullscreen;
                                                }
                                            }
                                        }
                                        Some(view::Hit::FolderPickerOpen) => {
                                            if let Some(picker) = folder_picker.take() {
                                                open_project(
                                                    runtime,
                                                    &picker.path,
                                                    &mut sessions,
                                                    &mut index,
                                                    &mut cached,
                                                    &mut status,
                                                );
                                            }
                                        }
                                        Some(view::Hit::FolderPickerRow(row)) => {
                                            if let Some(picker) = folder_picker.as_mut() {
                                                enter_folder(picker, row);
                                            }
                                        }
                                        _ => {}
                                    }
                                    continue;
                                }
                                if top_dialog == Some(DialogId::Harness) {
                                    if let Some(dialog) = harness_dialog.as_mut() {
                                        match hit {
                                            Some(view::Hit::TrafficClose) => harness_dialog = None,
                                            Some(view::Hit::TrafficMinimize) => {
                                                dialog.minimized = true;
                                                dialog.fullscreen = false;
                                            }
                                            Some(view::Hit::TrafficOpenBrowser) => {
                                                if dialog.minimized {
                                                    dialog.minimized = false;
                                                } else {
                                                    dialog.fullscreen = !dialog.fullscreen;
                                                }
                                            }
                                            Some(view::Hit::HarnessRow(index)) => {
                                                if let Some(kind) = dialog.select(index) {
                                                    status = change_harness(
                                                        runtime,
                                                        session_id.as_ref(),
                                                        kind,
                                                        job.is_some(),
                                                    );
                                                    harness_dialog = None;
                                                }
                                            }
                                            _ => {}
                                        }
                                    }
                                    continue;
                                }
                                if matches!(hit, Some(view::Hit::Harness)) {
                                    if job.is_some() {
                                        status = i18n::tr(
                                            "harness.running",
                                            "前台运行中不能切换执行内核，请先取消或等待完成",
                                        );
                                    } else {
                                        harness_dialog =
                                            Some(view::HarnessDialog::new(current_harness));
                                        dialog_stack.activate(DialogId::Harness);
                                    }
                                    continue;
                                }
                                if top_dialog == Some(DialogId::Permission) {
                                    if let Some(dialog) = permission_dialog.as_mut() {
                                        match hit {
                                            Some(view::Hit::TrafficClose) => {
                                                permission_dialog = None
                                            }
                                            Some(view::Hit::TrafficMinimize) => {
                                                dialog.minimized = !dialog.minimized
                                            }
                                            Some(view::Hit::TrafficOpenBrowser) => {
                                                if dialog.minimized {
                                                    dialog.minimized = false;
                                                } else {
                                                    dialog.fullscreen = !dialog.fullscreen;
                                                }
                                            }
                                            Some(view::Hit::PermissionRow(index))
                                                if !dialog.minimized =>
                                            {
                                                if let view::PermissionAction::Apply(mode) =
                                                    dialog.select(index)
                                                {
                                                    right_panel.apply_permission(
                                                        mode,
                                                        &mut permission_mode,
                                                    );
                                                    confirmed_permission = permission_mode;
                                                    status = i18n::permission_changed(mode);
                                                    permission_dialog = None;
                                                }
                                            }
                                            _ => {}
                                        }
                                    }
                                    continue;
                                }
                                if matches!(
                                    hit,
                                    Some(
                                        view::Hit::TrafficClose
                                            | view::Hit::TrafficMinimize
                                            | view::Hit::TrafficOpenBrowser,
                                    )
                                ) {
                                    handle_traffic_light(
                                        top_dialog,
                                        hit,
                                        &mut folder_picker,
                                        &mut settings_dialog,
                                        &mut project_picker,
                                        &mut session_picker,
                                        &mut mode_menu,
                                        &mut tool_dialog,
                                        &mut tool_detail_dialog,
                                        &mut git_dialog,
                                        &mut theme_dialog,
                                        &mut add_provider_dialog,
                                        &mut provider_dialog,
                                        &mut context_dialog,
                                        &mut passport_dialog,
                                        &mut passport_browser_opened,
                                        passport_url.as_deref(),
                                        &mut cancel,
                                        &mut status,
                                    );
                                    continue;
                                }
                                if top_dialog == Some(DialogId::ToolDetail) {
                                    continue;
                                }
                                if let Some(view::Hit::ToolDetailRow(index)) = hit.clone()
                                    && let Some(dialog) = tool_dialog.as_ref()
                                    && let Some(tool) = dialog.tools.get(index).cloned()
                                {
                                    dialog_stack.activate(DialogId::ToolDetail);
                                    tool_detail_dialog = Some(view::ToolDetailDialog {
                                        tool,
                                        scroll: 0,
                                        fullscreen: false,
                                        minimized: false,
                                    });
                                    continue;
                                }
                                if top_dialog == Some(DialogId::Tool) {
                                    continue;
                                }
                                if let Some(
                                    summary @ (view::Hit::ToolSummary(_)
                                    | view::Hit::SideToolSummary(_, _)),
                                ) = hit.clone()
                                {
                                    let (owner, indices) = match &summary {
                                        view::Hit::SideToolSummary(id, indices) => (
                                            right_panel
                                                .chat
                                                .as_ref()
                                                .filter(|chat| &chat.id == id)
                                                .map(|chat| &chat.projection),
                                            indices,
                                        ),
                                        view::Hit::ToolSummary(indices) => (projection, indices),
                                        _ => unreachable!(),
                                    };
                                    if !open_tool_summary {
                                        continue;
                                    }
                                    selecting_text = false;
                                    text_selection = None;
                                    let tools = owner
                                        .map(|projection| {
                                            indices
                                                .iter()
                                                .filter_map(|index| {
                                                    let item = projection.transcript.get(*index)?;
                                                    if let blora_session::TranscriptItem::Tool {
                                                        name,
                                                        status,
                                                        arguments,
                                                        output,
                                                        ..
                                                    } = item
                                                    {
                                                        Some(view::ToolCallDetail {
                                                            name: name.clone(),
                                                            status: status.clone(),
                                                            arguments: arguments.clone(),
                                                            output: output.clone(),
                                                        })
                                                    } else {
                                                        None
                                                    }
                                                })
                                                .collect()
                                        })
                                        .unwrap_or_default();
                                    dialog_stack.activate(DialogId::Tool);
                                    tool_dialog = Some(view::ToolDialog {
                                        tools,
                                        scroll: 0,
                                        fullscreen: false,
                                        minimized: false,
                                    });
                                    continue;
                                }
                                if matches!(hit, Some(view::Hit::GitStatus)) {
                                    match runtime.workspace_info(&active_workspace) {
                                        Ok(info) => {
                                            let parsed = parse_git_status(&info);
                                            git_status = Some(parsed.clone());
                                            git_generation_id = git_generation_id.wrapping_add(1);
                                            git_sync_id = git_sync_id.wrapping_add(1);
                                            dialog_stack.activate(DialogId::Git);
                                            git_dialog = Some(view::GitDialog::new(parsed));
                                        }
                                        Err(err) => status = err.to_string(),
                                    }
                                    continue;
                                }
                                if top_dialog == Some(DialogId::Git)
                                    && let Some(dialog) = git_dialog.as_mut()
                                {
                                    if !matches!(hit, Some(view::Hit::GitFile(_))) {
                                        git_file_click = None;
                                    }
                                    match hit {
                                        Some(view::Hit::GitTab(page)) => {
                                            git_file_click = None;
                                            dialog.page = page;
                                            dialog.scroll = 0;
                                            dialog.selected = 0;
                                            dialog.editing_message = false;
                                        }
                                        Some(view::Hit::GitMessage) => {
                                            dialog.editing_message = true;
                                        }
                                        Some(view::Hit::GitGenerate) => {
                                            if !dialog.generating_message
                                                && git_generation.is_none()
                                            {
                                                git_generation_id =
                                                    git_generation_id.wrapping_add(1);
                                                dialog.generating_message = true;
                                                dialog.editing_message = false;
                                                dialog.feedback = None;
                                                let selected_model = if model_override.is_empty() {
                                                    projection
                                                        .and_then(|item| item.model.as_deref())
                                                        .unwrap_or("")
                                                } else {
                                                    &model_override
                                                };
                                                let selected_provider = if provider_override
                                                    .is_empty()
                                                {
                                                    projection
                                                        .and_then(|item| item.provider.as_deref())
                                                        .unwrap_or("")
                                                } else {
                                                    &provider_override
                                                };
                                                let options = tui_run_options(
                                                    permission_mode,
                                                    selected_model,
                                                    selected_provider,
                                                    passport_user_token.clone(),
                                                );
                                                let sender = git_generation_tx.clone();
                                                let generation = git_generation_id;
                                                let original_message = dialog.message.clone();
                                                let workspace = active_workspace.clone();
                                                git_generation = Some(scope.spawn(move || {
                                                    let result = runtime
                                                        .generate_git_commit_message(
                                                            &workspace, &options,
                                                        );
                                                    let _ = sender.send((
                                                        generation,
                                                        original_message,
                                                        result,
                                                    ));
                                                }));
                                            }
                                        }
                                        Some(view::Hit::GitPrimary) => {
                                            match view::git_primary_action(
                                                &dialog.info,
                                                &dialog.excluded_files,
                                            ) {
                                                view::GitPrimaryAction::Commit(_) => {
                                                    commit_git_dialog(
                                                        runtime,
                                                        &active_workspace,
                                                        dialog,
                                                    );
                                                    git_status = runtime
                                                        .workspace_info(&active_workspace)
                                                        .ok()
                                                        .map(|info| parse_git_status(&info));
                                                }
                                                action @ (view::GitPrimaryAction::Pull
                                                | view::GitPrimaryAction::Push)
                                                    if !dialog.syncing && git_sync.is_none() =>
                                                {
                                                    dialog.syncing = true;
                                                    dialog.feedback = None;
                                                    git_sync_id = git_sync_id.wrapping_add(1);
                                                    let id = git_sync_id;
                                                    let sender = git_sync_tx.clone();
                                                    let workspace = active_workspace.clone();
                                                    git_sync = Some(scope.spawn(move || {
                                                        let result = runtime.git_sync(
                                                            &workspace,
                                                            matches!(
                                                                action,
                                                                view::GitPrimaryAction::Pull
                                                            ),
                                                        );
                                                        let _ = sender.send((id, result));
                                                    }));
                                                }
                                                _ => {}
                                            }
                                        }
                                        Some(view::Hit::GitFile(index)) => {
                                            dialog.selected = index;
                                            if let Some(file) =
                                                dialog.info.changed_files().get(index)
                                            {
                                                let now = Instant::now();
                                                if git_file_double_click(
                                                    &mut git_file_click,
                                                    &file.path,
                                                    now,
                                                ) {
                                                    toggle_git_file(dialog);
                                                }
                                            }
                                        }
                                        Some(view::Hit::GitRow(index))
                                        | Some(view::Hit::GitAction(index)) => {
                                            dialog.selected = index
                                        }
                                        _ => {}
                                    }
                                    continue;
                                }
                                let modal_open = project_picker.is_some()
                                    || session_picker.is_some()
                                    || mode_menu.is_some()
                                    || theme_dialog.is_some()
                                    || add_provider_dialog.is_some()
                                    || provider_dialog.is_some()
                                    || context_dialog.is_some()
                                    || settings_dialog.is_some()
                                    || tool_dialog.is_some()
                                    || tool_detail_dialog.is_some()
                                    || git_dialog.is_some()
                                    || passport_dialog.is_some();
                                if matches!(hit, Some(view::Hit::ContextUsage)) {
                                    dialog_stack.activate(DialogId::Context);
                                    context_dialog = Some(view::ContextDialog {
                                        scroll: 0,
                                        page: 0,
                                        range: 0,
                                        fullscreen: false,
                                        minimized: false,
                                        activity:
                                            usage_backend::UsageActivityBackend::usage_activity(
                                                runtime, 100_000,
                                            )
                                            .unwrap_or_default(),
                                    });
                                    continue;
                                }
                                if matches!(hit, Some(view::Hit::ProviderTarget)) {
                                    dialog_stack.activate(DialogId::Provider);
                                    provider_dialog = Some(open_provider_dialog(
                                        &provider_override,
                                        &model_override,
                                        logged_in,
                                    ));
                                    continue;
                                }
                                if let Some(view::Hit::SidebarSession(target)) = hit {
                                    if target < sessions.len() {
                                        index = target;
                                        cached = None;
                                    }
                                    if sidebar.drawer() == view::MobileDrawer::Left {
                                        sidebar.set_drawer(view::MobileDrawer::None);
                                        drawer_animation.set(0.0, Instant::now());
                                    }
                                    continue;
                                }
                                if hit == Some(view::Hit::SidebarSettings) {
                                    dialog_stack.activate(DialogId::Settings);
                                    settings_dialog = Some(view::SettingsDialog {
                                        page: 0,
                                        selected: 0,
                                        fullscreen: false,
                                        minimized: false,
                                    });
                                    continue;
                                }
                                if let Some(view::Hit::ProjectPickerRow(project_index)) = hit {
                                    let projects = project_paths(&sessions);
                                    if project_index < projects.len() {
                                        if let Some(path) = projects.get(project_index)
                                            && let Some(found) = sessions
                                                .iter()
                                                .position(|session| &session.workspace_path == path)
                                        {
                                            index = found;
                                            cached = None;
                                        }
                                    } else if project_index == projects.len() {
                                        let path = sessions
                                            .get(index)
                                            .map(|session| PathBuf::from(&session.workspace_path))
                                            .unwrap_or_else(|| workspace.to_path_buf());
                                        dialog_stack.activate(DialogId::Folder);
                                        folder_picker = Some(open_folder_picker(&path));
                                    }
                                    if project_index < projects.len() {
                                        project_picker = None;
                                    }
                                    if sidebar.drawer() == view::MobileDrawer::Left {
                                        sidebar.set_drawer(view::MobileDrawer::None);
                                        drawer_animation.set(0.0, Instant::now());
                                    }
                                    continue;
                                }
                                if !modal_open
                                    && hits.transcript.contains((mouse.column, mouse.row).into())
                                {
                                    text_selection = Some(selection::Selection {
                                        start: (mouse.column, mouse.row),
                                        end: (mouse.column, mouse.row),
                                    });
                                    selecting_text = true;
                                    continue;
                                }
                                if matches!(hit, Some(view::Hit::ProjectPicker)) {
                                    if sidebar.drawer() == view::MobileDrawer::Left {
                                        sidebar.set_drawer(view::MobileDrawer::None);
                                        drawer_animation.set(0.0, Instant::now());
                                    }
                                    dialog_stack.activate(DialogId::Project);
                                    project_picker = Some(view::ProjectPicker {
                                        selected: 0,
                                        fullscreen: false,
                                        minimized: false,
                                    });
                                    continue;
                                }
                                if let Some(view::Hit::SessionPickerRow(session_index)) = hit {
                                    if let Some(row) = session_picker
                                        .as_ref()
                                        .and_then(|picker| picker.rows.get(session_index))
                                        && let Some(target) =
                                            sessions.iter().position(|session| session.id == row.id)
                                    {
                                        index = target;
                                    }
                                    session_picker = None;
                                    cached = None;
                                    if sidebar.drawer() == view::MobileDrawer::Left {
                                        sidebar.set_drawer(view::MobileDrawer::None);
                                        drawer_animation.set(0.0, Instant::now());
                                    }
                                    continue;
                                }
                                if matches!(hit, Some(view::Hit::SessionPicker)) {
                                    if sidebar.drawer() == view::MobileDrawer::Left {
                                        sidebar.set_drawer(view::MobileDrawer::None);
                                        drawer_animation.set(0.0, Instant::now());
                                    }
                                    session_generation = session_coordinator.next_generation();
                                    dialog_stack.activate(DialogId::Session);
                                    session_picker = Some(view::SessionPicker::new(
                                        &sessions,
                                        sessions.get(index).map(|session| &session.id),
                                        session_generation,
                                    ));
                                    continue;
                                }
                                if let Some(view::Hit::ModeRow(index)) = hit {
                                    if let Some(id) = session_id.as_ref() {
                                        let option = view::MODE_OPTIONS
                                            [index.min(view::MODE_OPTIONS.len() - 1)];
                                        match session_actions::SessionModeBackend::set_session_mode(
                                            runtime,
                                            id.as_str(),
                                            option.mode,
                                        ) {
                                            Ok(()) => {
                                                status = format!("已切换到 {} 模式", option.title)
                                            }
                                            Err(err) => status = err.to_string(),
                                        }
                                    }
                                    mode_menu = None;
                                    continue;
                                }
                                if matches!(hit, Some(view::Hit::Mode)) {
                                    let current = projection
                                        .and_then(|projection| projection.session.as_ref())
                                        .map(|session| session.mode)
                                        .unwrap_or(Mode::Code);
                                    let selected = view::MODE_OPTIONS
                                        .iter()
                                        .position(|option| option.mode == current)
                                        .unwrap_or(0);
                                    dialog_stack.activate(DialogId::Mode);
                                    mode_menu = Some(view::ModeMenu {
                                        selected,
                                        fullscreen: false,
                                        minimized: false,
                                    });
                                    continue;
                                }
                                if let Some(view::Hit::ContextTab(idx)) = hit {
                                    if let Some(dialog) = context_dialog.as_mut() {
                                        dialog.set_page(idx);
                                        refresh_context_activity(runtime, dialog);
                                    }
                                    continue;
                                }
                                if let Some(view::Hit::ContextRange(idx)) = hit {
                                    if let Some(dialog) = context_dialog.as_mut() {
                                        dialog.set_range(idx);
                                        refresh_context_activity(runtime, dialog);
                                    }
                                    continue;
                                }
                                if let Some(view::Hit::SettingsTab(idx)) = hit {
                                    if let Some(dialog) = settings_dialog.as_mut() {
                                        dialog.page = idx.min(2);
                                        dialog.selected = 0;
                                    }
                                    continue;
                                }
                                if let Some(view::Hit::SettingsRow(idx)) = hit {
                                    if idx == 4
                                        && settings_dialog
                                            .as_ref()
                                            .is_some_and(|dialog| dialog.page == 0)
                                    {
                                        dialog_stack.activate(DialogId::Onboarding);
                                        onboarding = Some(onboarding::Onboarding::new(false));
                                        continue;
                                    }
                                    if let Some(dialog) = settings_dialog.as_mut() {
                                        dialog.selected = idx
                                            .min(settings_page_len(dialog.page).saturating_sub(1));
                                        if let Err(err) = apply_settings_row(
                                            runtime,
                                            &mut reduce_motion,
                                            &mut message_roles,
                                            dialog.page,
                                            dialog.selected,
                                            true,
                                            &mut permission_mode,
                                            &mut hide_tools,
                                            &mut model_override,
                                            &mut provider_override,
                                        ) {
                                            status = format!("保存设置失败：{err}");
                                        }
                                    }
                                    continue;
                                }
                                // Provider dialog rows: click selects and confirms.
                                if let Some(view::Hit::ThemeTab(idx)) = hit {
                                    if let Some(dialog) = theme_dialog.as_mut() {
                                        dialog.scheme = scheme_from_tab(idx);
                                        preview_theme_dialog(dialog);
                                    }
                                    continue;
                                }
                                if let Some(view::Hit::ThemeRow(idx)) = hit {
                                    if let Some(dialog) = theme_dialog.take() {
                                        let mut dialog = dialog;
                                        dialog.selected = idx;
                                        status = commit_theme_dialog(&dialog);
                                    }
                                    continue;
                                }
                                if let Some(view::Hit::ProviderRow(idx)) = hit {
                                    if let Some(dialog) = provider_dialog.as_mut() {
                                        dialog.selected = idx;
                                        dialog.model_selected = 0;
                                        dialog.confirmation = None;
                                        if dialog.is_add() {
                                            dialog_stack.activate(DialogId::AddProvider);
                                            let mut add_dialog = open_add_provider_dialog();
                                            add_dialog.loading = true;
                                            add_provider_dialog = Some(add_dialog);
                                            if !catalog_loading {
                                                catalog_loading = true;
                                                let tx = catalog_tx.clone();
                                                scope.spawn(move || {
                                                    let result = blora_catalog::fetch_catalog();
                                                    let (catalog, error) = match result {
                                                        Ok(list) => (list, None),
                                                        Err(err) => {
                                                            (Vec::new(), Some(err.to_string()))
                                                        }
                                                    };
                                                    let _ = tx.send((catalog, error));
                                                });
                                            }
                                        } else if dialog
                                            .current()
                                            .is_some_and(|option| !option.available)
                                        {
                                            if dialog
                                                .current()
                                                .is_some_and(|option| option.id == "crewrouter")
                                            {
                                                dialog_stack.activate(DialogId::AddProvider);
                                                add_provider_dialog =
                                                    Some(open_crewrouter_setup_dialog());
                                            } else {
                                                dialog_stack.activate(DialogId::Onboarding);
                                                onboarding =
                                                    Some(onboarding::Onboarding::new(true));
                                            }
                                        } else if dialog
                                            .current()
                                            .is_some_and(|option| option.id == "crewrouter")
                                        {
                                            dialog.crew_nav = view::CrewNav::Teams;
                                            if !dialog.loading && dialog.crew_library.is_none() {
                                                if let Ok(Some(connection)) =
                                                    blora_crewrouter::load_connection()
                                                {
                                                    crew_tree_generation =
                                                        crew_tree_generation.wrapping_add(1);
                                                    let generation = crew_tree_generation;
                                                    dialog.loading = true;
                                                    let tx = crew_tree_tx.clone();
                                                    scope.spawn(move || {
                                                        let result = blora_crewrouter::Client::new(
                                                            connection,
                                                        )
                                                        .model_library_tree()
                                                        .map_err(|e| {
                                                            blora_types::BloraError::provider(
                                                                e.to_string(),
                                                            )
                                                        });
                                                        let _ = tx.send((generation, result));
                                                    });
                                                }
                                            }
                                        } else {
                                            dialog.pane = view::ProviderPane::Models;
                                        }
                                    }
                                    continue;
                                }
                                if let Some(view::Hit::ProviderModelRow(idx)) = hit {
                                    if let Some(dialog) = provider_dialog.as_mut() {
                                        dialog.model_selected = idx;
                                        dialog.pane = view::ProviderPane::Models;
                                        if dialog
                                            .current()
                                            .is_some_and(|option| option.id == "crewrouter")
                                        {
                                            status =
                                                "CrewRouter 模型已选中，请按 Enter 确认更新队列"
                                                    .to_owned();
                                        } else if let Some(status_text) =
                                            commit_owned_provider_dialog(
                                                &mut right_panel,
                                                dialog,
                                                &mut provider_override,
                                                &mut model_override,
                                                runtime,
                                                session_id.as_ref(),
                                            )
                                        {
                                            provider_dialog = None;
                                            status = status_text;
                                        }
                                    }
                                    continue;
                                }
                                if let Some(view::Hit::AddProviderRow(idx)) = hit {
                                    if let Some(dialog) = add_provider_dialog.as_mut()
                                        && dialog.step == view::AddProviderStep::Catalog
                                    {
                                        dialog.selected = idx;
                                        match advance_add_provider(dialog) {
                                            AddAdvance::Stay => {}
                                            AddAdvance::Saved(saved) => {
                                                status = accept_saved_provider(
                                                    saved,
                                                    &mut provider_override,
                                                    &mut model_override,
                                                    &mut provider_dialog,
                                                    logged_in,
                                                    runtime,
                                                    session_id.as_ref(),
                                                );
                                                add_provider_dialog = None;
                                            }
                                            AddAdvance::Fail(err) => {
                                                dialog.error = Some(err);
                                            }
                                        }
                                    }
                                    continue;
                                }
                                if let Some(view::Hit::AddProviderFormat(delta)) = hit {
                                    if let Some(dialog) = add_provider_dialog.as_mut()
                                        && dialog.step == view::AddProviderStep::Review
                                    {
                                        dialog.format = cycle_format(dialog.format, delta);
                                        refresh_add_preview(dialog);
                                    }
                                    continue;
                                }
                                if let Some(view::Hit::Slash(idx)) = hit {
                                    slash_selected = idx;
                                    if let Some(cmd) = slash_hits.get(idx) {
                                        if slash::needs_args(cmd) {
                                            input = slash::complete(cmd);
                                            slash_selected = 0;
                                        } else if let Some(id) = session_id.as_ref() {
                                            let command = format!("/{}", cmd.name);
                                            if cmd.name == "harness" {
                                                input.clear();
                                                slash_selected = 0;
                                                if job.is_some() {
                                                    status = i18n::tr(
                                                        "harness.running",
                                                        "前台运行中不能切换执行内核，请先取消或等待完成",
                                                    );
                                                } else {
                                                    harness_dialog = Some(
                                                        view::HarnessDialog::new(current_harness),
                                                    );
                                                    dialog_stack.activate(DialogId::Harness);
                                                }
                                                continue;
                                            }
                                            input.clear();
                                            slash_selected = 0;
                                            if apply_slash(
                                                &mut dialog_stack,
                                                &mut settings_dialog,
                                                slash(
                                                    runtime,
                                                    runtime,
                                                    runtime,
                                                    runtime,
                                                    &mut reduce_motion,
                                                    &mut message_roles,
                                                    &command,
                                                    id,
                                                    &mut permission_mode,
                                                    &mut sessions,
                                                    &mut index,
                                                    &active_workspace,
                                                    &cancel,
                                                    &mut search,
                                                    &mut hide_tools,
                                                    &mut model_override,
                                                    &mut provider_override,
                                                ),
                                                &cancel,
                                                &mut notice,
                                                &mut status,
                                                &mut provider_dialog,
                                                &provider_override,
                                                &model_override,
                                                logged_in,
                                                &mut theme_dialog,
                                                &mut passport_user_token,
                                                &mut passport_username,
                                                &mut onboarding,
                                            ) {
                                                if !right_panel.guard_file_leave() {
                                                    continue;
                                                }
                                                break Ok(());
                                            }
                                        }
                                    }
                                } else if matches!(
                                    hit,
                                    Some(
                                        view::Hit::Allow | view::Hit::Hint(view::HintAction::Allow)
                                    )
                                ) {
                                    if let Some(first) = pending.first() {
                                        let _ = approval_backend::ApprovalBackend::resolve_approval(
                                            runtime,
                                            first.id.as_str(),
                                            true,
                                        );
                                    }
                                } else if matches!(
                                    hit,
                                    Some(view::Hit::Deny | view::Hit::Hint(view::HintAction::Deny))
                                ) {
                                    if let Some(first) = pending.first() {
                                        let _ = approval_backend::ApprovalBackend::resolve_approval(
                                            runtime,
                                            first.id.as_str(),
                                            false,
                                        );
                                    }
                                } else if hit == Some(view::Hit::PrevSession) {
                                    index = index.saturating_sub(1);
                                } else if matches!(
                                    hit,
                                    Some(
                                        view::Hit::NextSession
                                            | view::Hit::Hint(view::HintAction::SessionNext)
                                    )
                                ) {
                                    if index + 1 < sessions.len() {
                                        index += 1;
                                    }
                                } else if hit == Some(view::Hit::CancelRun) {
                                    cancel.cancel();
                                    status = "cancel requested".to_owned();
                                } else if hit == Some(view::Hit::ToggleApprove) {
                                    permission_dialog =
                                        Some(view::PermissionDialog::new(permission_mode));
                                    dialog_stack.activate(DialogId::Permission);
                                } else if hit == Some(view::Hit::Notice)
                                    || hit == Some(view::Hit::Hint(view::HintAction::Close))
                                {
                                    notice = None;
                                    if slash::is_open(&input) {
                                        input.clear();
                                        slash_selected = 0;
                                    }
                                } else if hit == Some(view::Hit::Hint(view::HintAction::Commands)) {
                                    if input.is_empty() {
                                        input.push('/');
                                        slash_selected = 0;
                                    }
                                } else if hit == Some(view::Hit::Hint(view::HintAction::New)) {
                                    match create_session(
                                        runtime,
                                        &active_workspace,
                                        blora_types::Mode::Code,
                                        None,
                                    ) {
                                        Ok(id) => {
                                            refresh_sessions_from(
                                                picker_backend,
                                                &mut sessions,
                                                &mut index,
                                            );
                                            if let Some(found) =
                                                sessions.iter().position(|item| item.id == id)
                                            {
                                                index = found;
                                            }
                                            status = format!("session {id}");
                                        }
                                        Err(err) => status = err.to_string(),
                                    }
                                } else if hit == Some(view::Hit::Hint(view::HintAction::Complete)) {
                                    if let Some(cmd) = slash_hits.get(slash_selected) {
                                        input = slash::complete(cmd);
                                        slash_selected = 0;
                                    }
                                } else if hit == Some(view::Hit::Hint(view::HintAction::Run))
                                    || hit == Some(view::Hit::Hint(view::HintAction::Send))
                                {
                                    // Reuse Enter: inject a synthetic submit by falling through
                                    // to the same slash/send paths via a small helper.
                                    if input.starts_with('/') {
                                        if slash::is_open(&input) {
                                            if let Some(cmd) = slash_hits.get(slash_selected) {
                                                if slash::needs_args(cmd) {
                                                    input = slash::complete(cmd);
                                                    slash_selected = 0;
                                                    continue;
                                                }
                                            }
                                        }
                                        let mut command = input.clone();
                                        if slash::is_open(&command) {
                                            if let Some(cmd) = slash_hits.get(slash_selected) {
                                                command = format!("/{}", cmd.name);
                                            }
                                        }
                                        if command.trim() == "/harness" {
                                            input.clear();
                                            slash_selected = 0;
                                            if job.is_some() {
                                                status = i18n::tr(
                                                    "harness.running",
                                                    "前台运行中不能切换执行内核，请先取消或等待完成",
                                                );
                                            } else {
                                                harness_dialog =
                                                    Some(view::HarnessDialog::new(current_harness));
                                                dialog_stack.activate(DialogId::Harness);
                                            }
                                            continue;
                                        }
                                        input.clear();
                                        slash_selected = 0;
                                        if let Some(id) = session_id.as_ref() {
                                            if apply_slash(
                                                &mut dialog_stack,
                                                &mut settings_dialog,
                                                slash(
                                                    runtime,
                                                    runtime,
                                                    runtime,
                                                    runtime,
                                                    &mut reduce_motion,
                                                    &mut message_roles,
                                                    &command,
                                                    id,
                                                    &mut permission_mode,
                                                    &mut sessions,
                                                    &mut index,
                                                    &active_workspace,
                                                    &cancel,
                                                    &mut search,
                                                    &mut hide_tools,
                                                    &mut model_override,
                                                    &mut provider_override,
                                                ),
                                                &cancel,
                                                &mut notice,
                                                &mut status,
                                                &mut provider_dialog,
                                                &provider_override,
                                                &model_override,
                                                logged_in,
                                                &mut theme_dialog,
                                                &mut passport_user_token,
                                                &mut passport_username,
                                                &mut onboarding,
                                            ) {
                                                if !right_panel.guard_file_leave() {
                                                    continue;
                                                }
                                                break Ok(());
                                            }
                                        }
                                    } else if !input.trim().is_empty() {
                                        let Some(id) = session_id.clone() else {
                                            continue;
                                        };
                                        if job.is_some() {
                                            let text = input.clone();
                                            input.clear();
                                            status = match runtime.queue_steer(&id, &text) {
                                                Ok(()) => steer_queued(current_harness),
                                                Err(err) => err.to_string(),
                                            };
                                            continue;
                                        }
                                        if current_harness == blora_types::HarnessKind::Blora
                                            && passport_login_required(
                                                &provider_override,
                                                passport_user_token.as_deref(),
                                            )
                                        {
                                            status = "PassPort 未登录或令牌已过期，请执行 /login"
                                                .to_owned();
                                            continue;
                                        }
                                        let prompt = input.clone();
                                        input.clear();
                                        notice = None;
                                        status = "running…".to_owned();
                                        let options = tui_run_options(
                                            permission_mode,
                                            &model_override,
                                            &provider_override,
                                            passport_user_token.clone(),
                                        );
                                        let cancel_clone = cancel.clone();
                                        job = Some(scope.spawn(move || {
                                            runtime.run_foreground(
                                                &id,
                                                &prompt,
                                                &cancel_clone,
                                                &options,
                                            )
                                        }));
                                    }
                                } else if hit == Some(view::Hit::Hint(view::HintAction::Quit)) {
                                    if !right_panel.guard_file_leave() {
                                        continue;
                                    }
                                    cancel.cancel();
                                    break Ok(());
                                } else if slash::is_open(&input)
                                    && !matches!(hit, Some(view::Hit::Composer))
                                {
                                    input.clear();
                                    slash_selected = 0;
                                } else if notice.is_some()
                                    && !matches!(hit, Some(view::Hit::Composer))
                                {
                                    notice = None;
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }
    });

    if let Some(runtime) = runtime {
        right_panel.persist_editor_workspace(runtime);
    }
    disable_raw_mode().ok();
    execute!(
        io::stdout(),
        DisableMouseCapture,
        LeaveAlternateScreen,
        Show
    )
    .ok();
    if std::env::var_os("NO_COLOR").is_none() {
        let _ = write!(io::stdout(), "{}", theme::TERMINAL_RESET);
        let _ = io::stdout().flush();
    }
    result
}

fn refresh_sessions_from<B: session_picker::SessionPickerBackend + ?Sized>(
    backend: &B,
    sessions: &mut Vec<blora_storage::SessionSummary>,
    index: &mut usize,
) {
    if let Ok(list) = backend.session_summaries() {
        let selected_id = sessions.get(*index).map(|session| session.id.clone());
        *sessions = list;
        if let Some(selected_id) = selected_id
            && let Some(selected_index) = sessions
                .iter()
                .position(|session| session.id == selected_id)
        {
            *index = selected_index;
        } else if sessions.is_empty() {
            *index = 0;
        } else if *index >= sessions.len() {
            *index = sessions.len() - 1;
        }
    }
}

fn create_session(
    runtime: &Runtime,
    workspace: &Path,
    mode: Mode,
    title: Option<&str>,
) -> Result<SessionId> {
    runtime.create_session(CreateSession {
        title: title.map(str::to_owned),
        workspace_path: workspace.display().to_string(),
        mode,
        parent_session_id: None,
    })
}

enum SlashOutcome {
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

fn apply_slash(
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
            false
        }
    }
}

/// Built-in list is Bloret PassPort plus any saved vendors. Extra vendors
/// come from the add-provider wizard.
fn provider_options(provider_override: &str, logged_in: bool) -> Vec<view::ProviderOption> {
    let override_id = provider_override.trim().to_owned();
    let current = |id: &str| {
        if override_id.is_empty() {
            id.eq_ignore_ascii_case("blora")
        } else {
            override_id.eq_ignore_ascii_case(id)
        }
    };
    let mut entries: Vec<view::ProviderOption> = vec![view::ProviderOption {
        id: "blora".to_owned(),
        display: "Bloret PassPort".to_owned(),
        hint: if logged_in {
            "默认 · 200 次/天".to_owned()
        } else {
            "未登录 · /login 或回车登录".to_owned()
        },
        available: logged_in,
        models: models_for_provider("blora"),
    }];
    for saved in blora_catalog::load_saved() {
        if saved.id.eq_ignore_ascii_case("crewrouter") {
            continue;
        }
        if entries
            .iter()
            .any(|option| option.id.eq_ignore_ascii_case(&saved.id))
        {
            continue;
        }
        // Use only persisted model data here; probing provider endpoints while
        // constructing this dialog would block the terminal UI thread.
        entries.push(view::ProviderOption {
            id: saved.id.clone(),
            display: saved.name.clone(),
            hint: saved.format.label().to_owned(),
            available: !saved.api_key.is_empty(),
            models: saved
                .models
                .into_iter()
                .map(|model| view::ModelOption {
                    id: model.id,
                    display: model.name,
                    hint: String::new(),

                    selectable: true,

                    team_id: None,

                    provider_id: None,

                    price_hint: String::new(),

                    performance_hint: String::new(),

                    description: String::new(),

                    starred: false,

                    model: None,
                })
                .collect(),
        });
    }
    let crewrouter_connection = blora_crewrouter::load_connection();
    if let Ok(Some(connection)) = crewrouter_connection.as_ref() {
        // Do not synchronously fetch the remote model library here. This
        // function runs while constructing the modal on the UI thread.
        entries.push(view::ProviderOption {
            id: "crewrouter".to_owned(),
            display: "CrewRouter".to_owned(),
            hint: format!("{} · 已连接", connection.base_url),
            available: true,
            models: Vec::new(),
        });
    } else {
        let hint = match crewrouter_connection {
            Err(error) => format!("CrewRouter 配置不可用：{error}"),
            _ => "配置实例 URL 和 API Key".to_owned(),
        };
        entries.push(view::ProviderOption {
            id: "crewrouter".to_owned(),
            display: "连接 CrewRouter…".to_owned(),
            hint,
            available: false,
            models: Vec::new(),
        });
    }
    entries.push(view::ProviderOption {
        id: blora_catalog::ADD_PROVIDER_ID.to_owned(),
        display: "+ 添加供应商".to_owned(),
        hint: "从 models.dev 接入".to_owned(),
        available: true,
        models: Vec::new(),
    });
    entries
        .into_iter()
        .map(|mut option| {
            if current(&option.id) {
                option.hint = format!("当前 · {}", option.hint);
            }
            option
        })
        .collect()
}

fn models_for_provider(id: &str) -> Vec<view::ModelOption> {
    let catalog_id = if id.is_empty() { "openai" } else { id };
    let from_catalog = blora_catalog::cached_catalog()
        .into_iter()
        .find(|entry| entry.id.eq_ignore_ascii_case(catalog_id))
        .map(|entry| {
            entry
                .models
                .into_iter()
                .map(|model| view::ModelOption {
                    id: model.id,
                    display: model.name,
                    hint: String::new(),

                    selectable: true,

                    team_id: None,

                    provider_id: None,

                    price_hint: String::new(),

                    performance_hint: String::new(),

                    description: String::new(),

                    starred: false,

                    model: None,
                })
                .collect::<Vec<_>>()
        })
        .filter(|models: &Vec<_>| !models.is_empty());
    if let Some(models) = from_catalog {
        return models;
    }
    match catalog_id {
        "blora" => vec![view::ModelOption {
            id: blora_model::PASSPORT_MODEL_NAME.to_owned(),
            display: blora_model::PASSPORT_PROVIDER_DISPLAY_NAME.to_owned(),
            hint: String::new(),

            selectable: true,

            team_id: None,

            provider_id: None,

            price_hint: String::new(),

            performance_hint: String::new(),

            description: String::new(),

            starred: false,

            model: None,
        }],
        "anthropic" => vec![view::ModelOption {
            id: "claude-3-5-sonnet-latest".to_owned(),
            display: "claude-3-5-sonnet-latest".to_owned(),
            hint: String::new(),

            selectable: true,

            team_id: None,

            provider_id: None,

            price_hint: String::new(),

            performance_hint: String::new(),

            description: String::new(),

            starred: false,

            model: None,
        }],
        "gemini" => vec![view::ModelOption {
            id: "gemini-2.0-flash".to_owned(),
            display: "gemini-2.0-flash".to_owned(),
            hint: String::new(),

            selectable: true,

            team_id: None,

            provider_id: None,

            price_hint: String::new(),

            performance_hint: String::new(),

            description: String::new(),

            starred: false,

            model: None,
        }],
        _ => vec![
            view::ModelOption {
                id: "gpt-4o".to_owned(),
                display: "gpt-4o".to_owned(),
                hint: String::new(),

                selectable: true,

                team_id: None,

                provider_id: None,

                price_hint: String::new(),

                performance_hint: String::new(),

                description: String::new(),

                starred: false,

                model: None,
            },
            view::ModelOption {
                id: "gpt-4o-mini".to_owned(),
                display: "gpt-4o-mini".to_owned(),
                hint: String::new(),

                selectable: true,

                team_id: None,

                provider_id: None,

                price_hint: String::new(),

                performance_hint: String::new(),

                description: String::new(),

                starred: false,

                model: None,
            },
        ],
    }
}

fn open_provider_dialog(
    provider_override: &str,
    model_override: &str,
    logged_in: bool,
) -> view::ProviderDialog {
    let options = provider_options(provider_override, logged_in);
    let selected = options
        .iter()
        .position(|option| {
            if provider_override.is_empty() {
                option.id.eq_ignore_ascii_case("blora")
            } else {
                option.id.eq_ignore_ascii_case(provider_override)
            }
        })
        .or_else(|| {
            options
                .iter()
                .position(|option| option.id != blora_catalog::ADD_PROVIDER_ID)
        })
        .unwrap_or(0);
    let model_selected = options
        .get(selected)
        .map(|option| {
            option
                .models
                .iter()
                .position(|model| model.id == model_override)
                .unwrap_or(0)
        })
        .unwrap_or(0);
    view::ProviderDialog {
        crew_library: None,
        crew_team_selected: 0,
        crew_provider_selected: 0,
        crew_model_selected: 0,
        crew_nav: view::CrewNav::Teams,
        crew_filter: String::new(),
        options,
        selected,
        search: String::new(),
        search_cursor: 0,
        loading: false,
        error: None,
        pane: view::ProviderPane::Providers,
        model_selected,
        confirmation: None,
        fullscreen: false,
        minimized: false,
    }
}

fn commit_owned_provider_dialog(
    panel: &mut right_panel::RightPanel,
    dialog: &mut view::ProviderDialog,
    provider: &mut String,
    model: &mut String,
    runtime: &Runtime,
    main: Option<&SessionId>,
) -> Option<String> {
    match panel.control_owner.clone() {
        right_panel::ControlOwner::Main => {
            commit_provider_dialog(dialog, provider, model, runtime, main)
        }
        right_panel::ControlOwner::Side(id) => {
            let chat = panel.chat.as_mut().filter(|chat| chat.id == id)?;
            let (old_model, old_provider) = chat.route().unwrap_or((model, provider));
            let mut side_model = old_model.to_owned();
            let mut side_provider = old_provider.to_owned();
            let status = commit_provider_dialog(
                dialog,
                &mut side_provider,
                &mut side_model,
                runtime,
                Some(&id),
            )?;
            chat.set_route(side_model, side_provider);
            Some(status)
        }
    }
}

fn commit_provider_dialog(
    dialog: &mut view::ProviderDialog,
    provider_override: &mut String,
    model_override: &mut String,
    runtime: &Runtime,
    session_id: Option<&SessionId>,
) -> Option<String> {
    if dialog.confirmation.is_some() {
        return Some("请先完成 CrewRouter 模型切换确认".to_owned());
    }
    let option = dialog.current()?;
    if option.id == "crewrouter" && blora_crewrouter::load_connection().ok().flatten().is_none() {
        return None;
    }
    if option.id == blora_catalog::ADD_PROVIDER_ID {
        return None;
    }
    if !option.available {
        return None;
    }
    if option.id == "crewrouter" {
        let selected_tree_model = dialog
            .crew_library
            .as_ref()
            .and_then(|l| l.teams.get(dialog.crew_team_selected))
            .and_then(|t| t.providers.get(dialog.crew_provider_selected))
            .and_then(|p| {
                p.models
                    .iter()
                    .filter(|m| {
                        dialog.crew_filter.is_empty()
                            || m.model_id
                                .to_lowercase()
                                .contains(&dialog.crew_filter.to_lowercase())
                            || m.name
                                .to_lowercase()
                                .contains(&dialog.crew_filter.to_lowercase())
                            || m.alias
                                .to_lowercase()
                                .contains(&dialog.crew_filter.to_lowercase())
                    })
                    .nth(dialog.crew_model_selected)
            });
        let model_id = selected_tree_model
            .map(|m| m.model_id.clone())
            .or_else(|| {
                option
                    .models
                    .get(dialog.model_selected)
                    .map(|m| m.id.clone())
            })?;
        let connection = match blora_crewrouter::load_connection().ok().flatten() {
            Some(connection) => connection,
            None => return Some("请先连接 CrewRouter".to_owned()),
        };
        let client = blora_crewrouter::Client::new(connection.clone());
        let keys = match client.list_keys() {
            Ok(keys) => keys,
            Err(error) => {
                return Some(format!(
                    "无法读取 CrewRouter API Key（需 keys.read）：{error}"
                ));
            }
        };
        let oauth_key_id = connection
            .oauth
            .as_ref()
            .and_then(|o| o.api_key_id.as_deref());
        let key = keys
            .iter()
            .find(|key| {
                key.is_owner
                    && (connection.key_id.as_deref() == Some(key.id.as_str())
                        || oauth_key_id == Some(key.id.as_str()))
            })
            .or_else(|| {
                keys.iter().find(|key| {
                    key.is_owner && key.key_value.as_deref() == Some(connection.api_key.as_str())
                })
            });
        let Some(key) = key else {
            return Some("当前 CrewRouter 凭据无法确定可管理的本人 Key；请使用具备 keys.read/keys.write 权限的 Key".to_owned());
        };
        let direct_key_match = key.key_value.as_deref() == Some(connection.api_key.as_str());
        let oauth_scoped = oauth_key_id == Some(key.id.as_str());
        let harness_scoped = !direct_key_match
            && !oauth_scoped
            && connection.key_id.as_deref() == Some(key.id.as_str());
        if !direct_key_match && !oauth_scoped && !harness_scoped {
            return Some(
                "当前 CrewRouter Key 无法安全绑定到本人 API Key；请用本人 Key 重新连接".to_owned(),
            );
        }
        if harness_scoped {
            dialog.confirmation = Some(view::RoutingConfirmation {
                model_id: model_id.clone(),
                queue: Vec::new(),
                key_name: key.name.clone(),
                key_id: key.id.clone(),
                harness: Some("deepseek_harness".to_owned()),
            });
        } else if oauth_scoped {
            dialog.confirmation = Some(view::RoutingConfirmation {
                model_id: model_id.clone(),
                queue: Vec::new(),
                key_name: key.name.clone(),
                key_id: key.id.clone(),
                harness: None,
            });
        } else {
            let mut queue = key.model_ids.clone();
            if queue.is_empty() {
                if let Some(current) = &key.current_model_id {
                    queue.push(current.clone());
                }
            }
            queue.retain(|item| item != &model_id);
            queue.insert(0, model_id.clone());
            queue.truncate(10);
            dialog.confirmation = Some(view::RoutingConfirmation {
                model_id,
                queue,
                key_name: key.name.clone(),
                key_id: key.id.clone(),
                harness: None,
            });
        }
        return Some(format!("请确认 CrewRouter Key「{}」路由队列变更", key.name));
    }
    *provider_override = option.id.clone();
    if let Some(model) = option.models.get(dialog.model_selected) {
        *model_override = model.id.clone();
    }
    if let Some(session_id) = session_id {
        if let Err(err) =
            runtime.set_session_routing(session_id, option.id.clone(), model_override.clone())
        {
            return Some(err.to_string());
        }
    }
    Some(if model_override.is_empty() {
        format!("provider={}", option.display)
    } else {
        format!("provider={}  model={model_override}", option.display)
    })
}

fn usable_passport_token(
    runtime: &Runtime,
    user: &blora_storage::UserRecord,
) -> Result<Option<String>> {
    let Some(access_token) = user
        .passport_app_token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty())
    else {
        return Ok(None);
    };
    let refresh_soon = user
        .passport_token_expires_at
        .is_some_and(|expires| expires <= chrono::Utc::now() + chrono::Duration::minutes(2));
    if !refresh_soon {
        return Ok(Some(access_token.to_owned()));
    }
    let Some(refresh_token) = user
        .passport_refresh_token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty())
    else {
        return Ok(None);
    };
    let config = blora_auth::PassportConfig::from_env()
        .map_err(|err| blora_types::BloraError::Other(err.to_string()))?;
    match config.refresh_access_token(refresh_token) {
        Ok(refreshed) => {
            let expires_at = refreshed
                .expires_in
                .map(|seconds| chrono::Utc::now() + chrono::Duration::seconds(seconds as i64));
            runtime.refresh_passport_token(
                user.passport_username.as_deref().unwrap_or_default(),
                &refreshed.access_token,
                refreshed.refresh_token.as_deref(),
                expires_at,
            )?;
            Ok(Some(refreshed.access_token))
        }
        Err(err) => Err(blora_types::BloraError::Other(format!(
            "PassPort 令牌刷新失败：{err}"
        ))),
    }
}

fn folder_entries(path: &Path) -> Vec<PathBuf> {
    let mut entries = vec![PathBuf::from("..")];
    if let Ok(read_dir) = std::fs::read_dir(path) {
        let mut children: Vec<_> = read_dir
            .filter_map(std::result::Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        children.sort_by_key(|path| path.file_name().map(|name| name.to_os_string()));
        entries.extend(children);
    }
    entries
}

fn open_folder_picker(workspace: &Path) -> view::FolderPicker {
    let path = workspace.to_path_buf();
    view::FolderPicker {
        entries: folder_entries(&path),
        path,
        selected: 0,
        scroll: 0,
        fullscreen: false,
        minimized: false,
    }
}

fn enter_folder(picker: &mut view::FolderPicker, row: usize) {
    let next = if row == 0 {
        picker.path.parent().map(Path::to_path_buf)
    } else {
        picker.entries.get(row).cloned()
    };
    if let Some(next) = next {
        picker.path = next;
        picker.entries = folder_entries(&picker.path);
        picker.selected = 0;
        picker.scroll = 0;
    }
}

fn open_project(
    runtime: &Runtime,
    path: &Path,
    sessions: &mut Vec<blora_storage::SessionSummary>,
    index: &mut usize,
    cached: &mut Option<(SessionId, blora_session::SessionProjection)>,
    status: &mut String,
) {
    match create_session(runtime, path, Mode::Code, None) {
        Ok(id) => {
            refresh_sessions_from(runtime, sessions, index);
            *index = sessions
                .iter()
                .position(|session| session.id == id)
                .unwrap_or(0);
            *cached = None;
            *status = format!("已打开项目：{}", path.display());
        }
        Err(err) => *status = err.to_string(),
    }
}

fn project_paths(sessions: &[blora_storage::SessionSummary]) -> Vec<String> {
    let mut paths: Vec<String> = sessions
        .iter()
        .map(|session| session.workspace_path.clone())
        .collect();
    paths.sort();
    paths.dedup();
    paths
}

fn project_count(sessions: &[blora_storage::SessionSummary]) -> usize {
    project_paths(sessions).len()
}

fn passport_display_name(user: &blora_storage::UserRecord) -> Option<String> {
    user.passport_nickname
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .or(user.passport_username.as_deref())
        .map(ToOwned::to_owned)
}

fn change_harness(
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

fn steer_queued(kind: blora_types::HarnessKind) -> String {
    if kind == blora_types::HarnessKind::Blora {
        i18n::tr("harness.native_queue", "已排队插话，将在下一轮送达")
    } else {
        i18n::tr(
            "harness.external_queue",
            "已排队，将在当前外部请求结束后发送；不支持即时插话",
        )
    }
}

fn passport_login_required(provider: &str, user_token: Option<&str>) -> bool {
    let provider = provider.trim();
    let uses_passport = provider.is_empty()
        || matches!(
            provider.to_ascii_lowercase().as_str(),
            "blora" | "passport" | "bloret-passport" | "bloret passport"
        );
    uses_passport && !user_token.is_some_and(|token| !token.trim().is_empty())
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

fn guard_bypass_transition(mode: &mut PermissionMode, confirmed: PermissionMode) -> bool {
    if *mode == PermissionMode::Yolo && confirmed != PermissionMode::Yolo {
        *mode = confirmed;
        true
    } else {
        false
    }
}

fn legacy_permission(enabled: bool) -> PermissionMode {
    if enabled {
        PermissionMode::Yolo
    } else {
        PermissionMode::Ask
    }
}

fn tui_run_options(
    permission_mode: PermissionMode,
    model: &str,
    provider: &str,
    passport_user_token: Option<String>,
) -> RunOptions {
    RunOptions {
        mock: blora_model::should_auto_mock(provider, passport_user_token.as_deref()),
        permission: Some(permission_mode),
        auto_approve: permission_mode.auto_approve(),
        interactive: true,
        can_ask: true,
        model: model.to_owned(),
        provider: provider.to_owned(),
        passport_user_token,
        ..RunOptions::default()
    }
}

fn open_crewrouter_setup_dialog() -> view::AddProviderDialog {
    crewrouter::open_connection_dialog()
}

fn open_add_provider_dialog() -> view::AddProviderDialog {
    // The dialog is displayed before fetching the remote provider catalog.
    let catalog = blora_catalog::cached_catalog();
    view::AddProviderDialog {
        step: view::AddProviderStep::Catalog,
        catalog,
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
    }
}

enum AddAdvance {
    Stay,
    Saved(blora_catalog::SavedProvider),
    Fail(String),
}

fn add_step_buffer(dialog: &mut view::AddProviderDialog) -> &mut String {
    match dialog.step {
        view::AddProviderStep::Catalog => &mut dialog.filter,
        view::AddProviderStep::CustomId => &mut dialog.custom_id,
        view::AddProviderStep::CustomBase => &mut dialog.custom_base,
        view::AddProviderStep::ApiKey => &mut dialog.api_key,
        view::AddProviderStep::Review => &mut dialog.custom_id,
    }
}

fn cycle_format(current: blora_catalog::MessageFormat, delta: i8) -> blora_catalog::MessageFormat {
    let all = blora_catalog::MessageFormat::ALL;
    let idx = all.iter().position(|item| *item == current).unwrap_or(0) as i8;
    let next = (idx + delta).rem_euclid(all.len() as i8) as usize;
    all[next]
}

fn accept_saved_provider(
    saved: blora_catalog::SavedProvider,
    provider_override: &mut String,
    model_override: &mut String,
    provider_dialog: &mut Option<view::ProviderDialog>,
    logged_in: bool,
    runtime: &Runtime,
    session_id: Option<&SessionId>,
) -> String {
    *provider_override = saved.id.clone();
    if let Some(model) = saved.models.first() {
        *model_override = if saved.id == "crewrouter" {
            "auto".to_owned()
        } else {
            model.id.clone()
        };
    }
    if let Some(session_id) = session_id {
        let _ = runtime.set_session_routing(
            session_id,
            provider_override.clone(),
            model_override.clone(),
        );
    }
    let chrome = provider_dialog
        .as_ref()
        .map(|dialog| (dialog.fullscreen, dialog.minimized));
    let mut updated = open_provider_dialog(provider_override, model_override, logged_in);
    if let Some((fullscreen, minimized)) = chrome {
        updated.fullscreen = fullscreen;
        updated.minimized = minimized;
    }
    *provider_dialog = Some(updated);
    format!(
        "已添加供应商 {}（{} 个模型）",
        saved.name,
        saved.models.len()
    )
}

fn advance_add_provider(dialog: &mut view::AddProviderDialog) -> AddAdvance {
    dialog.error = None;
    match dialog.step {
        view::AddProviderStep::Catalog if dialog.custom_id.eq_ignore_ascii_case("crewrouter") => {
            dialog.step = view::AddProviderStep::CustomId;
            AddAdvance::Stay
        }
        view::AddProviderStep::Catalog => {
            if dialog.is_custom() {
                dialog.step = view::AddProviderStep::CustomId;
                AddAdvance::Stay
            } else if let Some(entry) = dialog.catalog_entry().cloned() {
                dialog.format = entry.format();
                dialog.custom_id = entry.id.clone();
                if let Some(api) = entry.api.clone().filter(|api| !api.trim().is_empty()) {
                    dialog.custom_base = api;
                } else {
                    dialog.custom_base.clear();
                }
                dialog.step = if dialog.needs_base_step() {
                    view::AddProviderStep::CustomBase
                } else {
                    view::AddProviderStep::ApiKey
                };
                AddAdvance::Stay
            } else {
                AddAdvance::Fail("目录为空，可选手动添加".to_owned())
            }
        }
        view::AddProviderStep::CustomId if dialog.custom_id.eq_ignore_ascii_case("crewrouter") => {
            dialog.step = view::AddProviderStep::CustomBase;
            AddAdvance::Stay
        }
        view::AddProviderStep::CustomId => {
            let id = dialog.custom_id.trim().to_ascii_lowercase();
            if !id
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
                || id.is_empty()
            {
                return AddAdvance::Fail("id 只能用小写字母、数字、连字符或下划线".to_owned());
            }
            dialog.custom_id = id;
            dialog.step = view::AddProviderStep::CustomBase;
            AddAdvance::Stay
        }
        view::AddProviderStep::CustomBase => {
            let base = dialog.custom_base.trim();
            if dialog.custom_id.eq_ignore_ascii_case("crewrouter") {
                if !base.is_empty() {
                    match blora_crewrouter::normalize_base_url(base) {
                        Ok(value) => dialog.custom_base = value,
                        Err(error) => return AddAdvance::Fail(error.to_string()),
                    }
                } else if blora_crewrouter::load_connection().ok().flatten().is_none() {
                    return AddAdvance::Fail("首次连接必须填写 CrewRouter 实例根 URL".into());
                }
                dialog.step = view::AddProviderStep::ApiKey;
                return AddAdvance::Stay;
            }
            if base.is_empty() {
                return AddAdvance::Fail("需要 API 基址".to_owned());
            }
            if !(base.starts_with("https://") || base.starts_with("http://")) {
                return AddAdvance::Fail("基址需要以 http:// 或 https:// 开头".to_owned());
            }
            dialog.custom_base = base.trim_end_matches('/').to_owned();
            dialog.step = view::AddProviderStep::ApiKey;
            AddAdvance::Stay
        }
        view::AddProviderStep::ApiKey => {
            if dialog.api_key.trim().is_empty() {
                return AddAdvance::Fail("需要 API key".to_owned());
            }
            dialog.step = view::AddProviderStep::Review;
            refresh_add_preview(dialog);
            AddAdvance::Stay
        }
        view::AddProviderStep::Review => finish_add_provider(dialog),
    }
}

fn add_provider_draft(
    dialog: &view::AddProviderDialog,
) -> std::result::Result<(String, String, blora_catalog::CatalogEntry, String), String> {
    let (id, name, entry) = if dialog.is_custom() {
        let id = dialog.custom_id.trim().to_owned();
        if id.is_empty() {
            return Err("未填写供应商 id".to_owned());
        }
        (
            id.clone(),
            id.clone(),
            blora_catalog::CatalogEntry {
                id: id.clone(),
                name: id,
                api: Some(dialog.custom_base.clone()),
                env: Vec::new(),
                npm: None,
                models: Vec::new(),
            },
        )
    } else if let Some(entry) = dialog.catalog_entry().cloned() {
        (entry.id.clone(), entry.name.clone(), entry)
    } else {
        return Err("未选择供应商".to_owned());
    };
    let mut base = dialog.custom_base.trim().trim_end_matches('/').to_owned();
    if matches!(
        dialog.format,
        blora_catalog::MessageFormat::Openai | blora_catalog::MessageFormat::Responses
    ) {
        if let Some(with_v1) = blora_catalog::openai_base_candidates(&base)
            .into_iter()
            .find(|candidate| candidate.ends_with("/v1"))
        {
            if !base.ends_with("/v1") {
                base = with_v1;
            }
        }
    }
    Ok((id, name, entry, base))
}

fn refresh_add_preview(dialog: &mut view::AddProviderDialog) {
    match add_provider_draft(dialog) {
        Ok((_, _, entry, base)) => {
            dialog.resolved_base = base.clone();
            match blora_catalog::resolve_models(&entry, dialog.format, &dialog.api_key, &base) {
                Ok(models) => {
                    dialog.preview_models = models;
                    if dialog.preview_models.is_empty() {
                        dialog.error =
                            Some("没有列出模型。可按 ←→ 切换格式，或返回修改基址。".to_owned());
                    } else {
                        dialog.error = None;
                    }
                }
                Err(err) => {
                    dialog.preview_models.clear();
                    dialog.error = Some(format!("拉取模型失败：{err}"));
                }
            }
        }
        Err(err) => {
            dialog.preview_models.clear();
            dialog.error = Some(err);
        }
    }
}

fn finish_add_provider(dialog: &view::AddProviderDialog) -> AddAdvance {
    if dialog.custom_id.eq_ignore_ascii_case("crewrouter") {
        let existing = blora_crewrouter::load_connection().ok().flatten();
        if dialog.api_key.trim().is_empty()
            && existing.is_some()
            && (dialog.custom_base.trim().is_empty()
                || existing.as_ref().is_some_and(|connection| {
                    connection.base_url == dialog.custom_base.trim().trim_end_matches('/')
                }))
        {
            let connection = existing.unwrap();
            let _ = crewrouter::connect(&connection.base_url, "");
            let models = blora_crewrouter::Client::new(connection.clone())
                .model_library()
                .unwrap_or_default();
            return AddAdvance::Saved(blora_catalog::SavedProvider {
                id: "crewrouter".into(),
                name: "CrewRouter".into(),
                api_key: String::new(),
                base_url: connection.base_url,
                format: blora_catalog::MessageFormat::Openai,
                models: vec![blora_catalog::CatalogModel {
                    id: "auto".into(),
                    name: format!("已连接 · {} 个可用模型", models.len()),
                    context: None,
                }],
            });
        }
        return match crewrouter::connect(&dialog.custom_base, &dialog.api_key) {
            crewrouter::ConnectResult::Connected { model_count } => {
                AddAdvance::Saved(blora_catalog::SavedProvider {
                    id: "crewrouter".into(),
                    name: "CrewRouter".into(),
                    api_key: String::new(),
                    base_url: dialog.custom_base.clone(),
                    format: blora_catalog::MessageFormat::Openai,
                    models: vec![blora_catalog::CatalogModel {
                        id: "auto".into(),
                        name: format!("已连接 · {model_count} 个可用模型"),
                        context: None,
                    }],
                })
            }
            crewrouter::ConnectResult::Failed(error) => AddAdvance::Fail(error),
        };
    }
    let (id, name, mut entry, base) = match add_provider_draft(dialog) {
        Ok(draft) => draft,
        Err(err) => return AddAdvance::Fail(err),
    };
    let models = if dialog.preview_models.is_empty() {
        match blora_catalog::resolve_models(&entry, dialog.format, &dialog.api_key, &base) {
            Ok(models) => models,
            Err(err) => return AddAdvance::Fail(format!("拉取模型失败：{err}")),
        }
    } else {
        dialog.preview_models.clone()
    };
    if models.is_empty()
        && matches!(
            dialog.format,
            blora_catalog::MessageFormat::Openai | blora_catalog::MessageFormat::Responses
        )
    {
        return AddAdvance::Fail(
            "没有可保存的模型。请确认基址（通常以 /v1 结尾）和密钥。".to_owned(),
        );
    }
    entry.models = models.clone();
    let saved = blora_catalog::SavedProvider {
        id,
        name,
        api_key: dialog.api_key.clone(),
        base_url: base,
        format: dialog.format,
        models,
    };
    if let Err(err) = blora_catalog::save_provider(saved.clone()) {
        return AddAdvance::Fail(err.to_string());
    }
    AddAdvance::Saved(saved)
}

fn clip_text(text: &str, max_lines: usize) -> String {
    let mut lines: Vec<&str> = text.lines().collect();
    if lines.len() > max_lines {
        lines.truncate(max_lines);
        lines.push("…");
    }
    lines.join("\n")
}

fn panel(status: impl Into<String>, body: impl Into<String>) -> SlashOutcome {
    SlashOutcome::Panel {
        status: status.into(),
        body: clip_text(&body.into(), 40),
    }
}

fn workspace_key(workspace: &Path) -> String {
    workspace.display().to_string()
}

fn settings_page_len(page: usize) -> usize {
    if page <= 1 { 5 } else { 4 }
}

fn apply_settings_row(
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

fn apply_settings(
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

fn parse_setting_bool(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "yes" | "是" | "开启" => Some(true),
        "off" | "false" | "0" | "no" | "否" | "关闭" => Some(false),
        _ => None,
    }
}

fn settings_text(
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

fn apply_theme(args: &str) -> SlashOutcome {
    if args.is_empty() {
        return SlashOutcome::ThemeDialog;
    }
    match theme::ThemePref::parse(args) {
        Some(pref) => SlashOutcome::Status(apply_theme_pref(pref)),
        None => SlashOutcome::Status(
            "usage: /theme [coral|indigo|graphite|mono|circuit|dusk|dark|light|auto]".to_owned(),
        ),
    }
}

fn open_theme_dialog() -> view::ThemeDialog {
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

fn scheme_from_tab(index: usize) -> theme::Scheme {
    match index {
        1 => theme::Scheme::Light,
        2 => theme::Scheme::Dark,
        _ => theme::Scheme::Auto,
    }
}

fn cycle_scheme(current: theme::Scheme, delta: i8) -> theme::Scheme {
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

fn preview_theme_dialog(dialog: &view::ThemeDialog) {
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

fn commit_theme_dialog(dialog: &view::ThemeDialog) -> String {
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

fn cancel_theme_dialog(dialog: &view::ThemeDialog) {
    theme::set_pref(dialog.original);
    write_cursor();
}

fn apply_theme_pref(pref: theme::ThemePref) -> String {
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

fn write_cursor() {
    let _ = write!(io::stdout(), "{}", theme::Theme::current().terminal_osc());
    let _ = io::stdout().flush();
}

fn split_slash(input: &str) -> (&str, &str) {
    let rest = input.trim().trim_start_matches('/');
    match rest.split_once(char::is_whitespace) {
        Some((name, args)) => (name, args.trim()),
        None => (rest, ""),
    }
}

#[allow(clippy::too_many_arguments)]
fn slash(
    runtime: &Runtime,
    approval_backend: &dyn approval_backend::ApprovalBackend,
    session_usage_backend: &dyn session_usage::SessionUsageBackend,
    display_preferences: &dyn display_preferences::DisplayPreferencesBackend,
    reduce_motion: &mut bool,
    message_roles: &mut bool,
    command: &str,
    session_id: &SessionId,
    permission_mode: &mut PermissionMode,
    sessions: &mut Vec<blora_storage::SessionSummary>,
    index: &mut usize,
    workspace: &Path,
    cancel: &CancelToken,
    search: &mut Option<String>,
    hide_tools: &mut bool,
    model: &mut String,
    provider: &mut String,
) -> SlashOutcome {
    let (raw, args) = split_slash(command);
    let Some(spec) = slash::resolve(raw) else {
        return SlashOutcome::Status(format!("unknown command /{raw}  try /help"));
    };
    match spec.name {
        "help" => panel("help", slash::help_text(args)),
        "login" => SlashOutcome::Login,
        "onboarding" => SlashOutcome::Onboarding,
        "logout" => SlashOutcome::LoggedOut(
            runtime
                .clear_passport_users()
                .map(|count| format!("已退出 Passport（清除 {count} 个本地用户）"))
                .unwrap_or_else(|err| err.to_string()),
        ),
        "keymap" => panel("keymap", slash::keymap_text()),
        "theme" => apply_theme(args),
        "settings" if args.is_empty() => SlashOutcome::SettingsDialog,
        "settings" => apply_settings(
            display_preferences,
            reduce_motion,
            message_roles,
            args,
            permission_mode,
            hide_tools,
            model,
            provider,
        ),
        "new" => open_session(runtime, workspace, sessions, index, Mode::Code, "tui"),
        "sessions" => panel("sessions", list_session_lines(sessions)),
        "goto" => goto_session(sessions, index, args),
        "status" => SlashOutcome::Status(session_status(runtime, session_id)),
        "id" => SlashOutcome::Status(session_id.to_string()),
        "context" => SlashOutcome::Status(
            runtime
                .show_session(session_id)
                .map(|projection| {
                    format!(
                        "seq={}  in={}  out={}  ws={}",
                        projection.last_sequence,
                        projection.input_tokens,
                        projection.output_tokens,
                        projection
                            .session
                            .as_ref()
                            .map(|session| session.workspace_path.as_str())
                            .unwrap_or("-")
                    )
                })
                .unwrap_or_else(|err| err.to_string()),
        ),
        "compact" => SlashOutcome::Status(
            runtime
                .compact(session_id)
                .map(|_| {
                    if args.is_empty() {
                        "compacted".to_owned()
                    } else {
                        format!("compacted ({args})")
                    }
                })
                .unwrap_or_else(|err| err.to_string()),
        ),
        "checkpoint" => SlashOutcome::Status(
            runtime
                .checkpoint(session_id, None, Some("manual"))
                .map(|()| "checkpointed".to_owned())
                .unwrap_or_else(|err| err.to_string()),
        ),
        "search" => {
            if args.is_empty() {
                *search = None;
                SlashOutcome::Status("search cleared".to_owned())
            } else {
                *search = Some(args.to_owned());
                SlashOutcome::Status(format!("search {args}"))
            }
        }
        "find" => {
            if args.is_empty() {
                SlashOutcome::Status("usage: /find <query>".to_owned())
            } else {
                match runtime.search_sessions(args) {
                    Ok(rows) if rows.is_empty() => {
                        SlashOutcome::Status(format!("no sessions matching {args}"))
                    }
                    Ok(rows) => panel("find", list_session_lines(&rows)),
                    Err(err) => SlashOutcome::Status(err.to_string()),
                }
            }
        }
        "clear" => {
            *search = None;
            SlashOutcome::Status("search cleared".to_owned())
        }
        "tools" => {
            *hide_tools = !*hide_tools;
            SlashOutcome::Status(format!("hide-tools={hide_tools}"))
        }
        "reasoning" => {
            let shown = view::toggle_reasoning();
            SlashOutcome::Status(if shown {
                crate::i18n::tr("reasoning.shown", "已展开思考过程")
            } else {
                crate::i18n::tr("reasoning.hidden", "已折叠思考过程")
            })
        }
        "copy" => SlashOutcome::Status(copy_last_assistant(runtime, session_id)),
        "cancel" => {
            cancel.cancel();
            SlashOutcome::Status("cancel requested".to_owned())
        }
        "steer" => {
            if args.is_empty() {
                SlashOutcome::Status("usage: /steer <message>".to_owned())
            } else {
                SlashOutcome::Status(
                    runtime
                        .queue_steer(session_id, args)
                        .map(|()| {
                            steer_queued(
                                runtime
                                    .show_session(session_id)
                                    .map(|p| p.harness)
                                    .unwrap_or_default(),
                            )
                        })
                        .unwrap_or_else(|err| err.to_string()),
                )
            }
        }
        "yes" => {
            *permission_mode = legacy_permission(match args {
                "off" | "false" | "0" | "no" => false,
                "on" | "true" | "1" => true,
                _ => !permission_mode.auto_approve(),
            });
            SlashOutcome::Status(i18n::permission_changed(*permission_mode))
        }
        "no" => {
            *permission_mode = PermissionMode::Ask;
            SlashOutcome::Status(i18n::permission_changed(PermissionMode::Ask))
        }
        "permissions" => SlashOutcome::Status(format!(
            "permission={permission_mode}  network={}  exec={}  pty={}  worktree={}",
            env_flag("BLORA_NETWORK", "0"),
            env_flag("BLORA_EXEC", "local"),
            env_flag("BLORA_PTY", "0"),
            env_flag("BLORA_WORKTREE", "0"),
        )),
        "approvals" => match approval_backend.pending_approvals(session_id.as_str()) {
            Ok(rows) if rows.is_empty() => SlashOutcome::Status("no pending approvals".to_owned()),
            Ok(rows) => panel(
                "approvals",
                rows.into_iter()
                    .map(|row| format!("{}  {}", row.id, row.summary))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            Err(err) => SlashOutcome::Status(err.to_string()),
        },
        "model" => {
            if args.is_empty() {
                SlashOutcome::ProviderDialog
            } else {
                *model = args.to_owned();
                SlashOutcome::Status(format!(
                    "{}: {}",
                    i18n::tr("harness.native_settings", "Blora 原生设置"),
                    model
                ))
            }
        }
        "provider" => {
            if args.is_empty() {
                SlashOutcome::ProviderDialog
            } else {
                *provider = args.to_owned();
                SlashOutcome::Status(format!(
                    "{}: provider={}",
                    i18n::tr("harness.native_settings", "Blora 原生设置"),
                    provider
                ))
            }
        }
        "mode" => {
            if args.is_empty() {
                SlashOutcome::Status(
                    runtime
                        .show_session(session_id)
                        .ok()
                        .and_then(|projection| projection.session)
                        .map(|session| session.mode.as_str().to_owned())
                        .unwrap_or_else(|| "unknown".to_owned()),
                )
            } else {
                match Mode::parse(args) {
                    Ok(mode) => {
                        open_session(runtime, workspace, sessions, index, mode, mode.as_str())
                    }
                    Err(err) => SlashOutcome::Status(err.to_string()),
                }
            }
        }
        "code" => open_session(runtime, workspace, sessions, index, Mode::Code, "code"),
        "work" => open_session(runtime, workspace, sessions, index, Mode::Work, "work"),
        "agent" => open_session(runtime, workspace, sessions, index, Mode::Agent, "agent"),
        "imagine" => open_session(
            runtime,
            workspace,
            sessions,
            index,
            Mode::Imagine,
            "imagine",
        ),
        // `/plan` toggles the read-only plan permission mode, matching the
        // permission picker; it used to open an Agent session titled "plan".
        "plan" => {
            *permission_mode = if *permission_mode == PermissionMode::Plan {
                PermissionMode::Ask
            } else {
                PermissionMode::Plan
            };
            SlashOutcome::Status(i18n::permission_changed(*permission_mode))
        }
        "exec" => SlashOutcome::Status(env_flag("BLORA_EXEC", "local")),
        "worktree" => SlashOutcome::Status(format!(
            "BLORA_WORKTREE={}",
            env_flag("BLORA_WORKTREE", "0")
        )),
        "tasks" => match runtime.list_tasks(Some(session_id)) {
            Ok(tasks) if tasks.is_empty() => SlashOutcome::Status("no tasks".to_owned()),
            Ok(tasks) => panel(
                "tasks",
                tasks
                    .into_iter()
                    .map(|task| format!("{}  {}  {}", task.id, task.status.as_str(), task.title))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            Err(err) => SlashOutcome::Status(err.to_string()),
        },
        "task" => queue_task(runtime, session_id, permission_mode, args, None, None),
        "cron" => queue_cron(runtime, session_id, permission_mode, args),
        "loop" => queue_loop(runtime, session_id, permission_mode, args),
        "pause" => mutate_task(args, |id| runtime.pause_task(id).map(|()| "paused")),
        "unpause" => mutate_task(args, |id| runtime.resume_task(id).map(|()| "resumed")),
        "cancel-task" => mutate_task(args, |id| runtime.cancel_task(id).map(|()| "cancelled")),
        "pump" => SlashOutcome::Status(
            runtime
                .pump()
                .map(|ids| {
                    if ids.is_empty() {
                        "no due tasks".to_owned()
                    } else {
                        format!("pumped {}", ids.len())
                    }
                })
                .unwrap_or_else(|err| err.to_string()),
        ),
        "fork" => match runtime.fork_session(session_id) {
            Ok(id) => {
                select_session(runtime, sessions, index, &id);
                SlashOutcome::Status(format!("forked {id}"))
            }
            Err(err) => SlashOutcome::Status(err.to_string()),
        },
        "resume" => SlashOutcome::Status(
            runtime
                .resume_session(session_id)
                .map(|()| "resumed".to_owned())
                .unwrap_or_else(|err| err.to_string()),
        ),
        "archive" => SlashOutcome::Status(
            runtime
                .archive_session(session_id)
                .map(|()| "archived".to_owned())
                .unwrap_or_else(|err| err.to_string()),
        ),
        "export" => SlashOutcome::Status(
            runtime
                .export_session(session_id)
                .map(|value| {
                    format!(
                        "exported {} events",
                        value.as_array().map(Vec::len).unwrap_or(0)
                    )
                })
                .unwrap_or_else(|err| err.to_string()),
        ),
        "timeline" => match runtime.events(session_id) {
            Ok(events) if events.is_empty() => SlashOutcome::Status("no events".to_owned()),
            Ok(events) => panel(
                "timeline",
                events
                    .iter()
                    .rev()
                    .take(24)
                    .map(|event| format!("{}  {}", event.sequence, event.event_type))
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            Err(err) => SlashOutcome::Status(err.to_string()),
        },
        "usage" => SlashOutcome::Status(
            session_usage::format_session_usage(session_usage_backend, session_id)
                .unwrap_or_else(|err| err),
        ),
        "memory" => memory_panel(runtime, workspace),
        "remember" => remember_cmd(runtime, workspace, args),
        "recall" => recall_cmd(runtime, workspace, args),
        "forget" => {
            if args.is_empty() {
                SlashOutcome::Status("usage: /forget <key>".to_owned())
            } else {
                match runtime.forget(&workspace_key(workspace), args) {
                    Ok(true) => SlashOutcome::Status(format!("forgot {args}")),
                    Ok(false) => SlashOutcome::Status(format!("no memory {args}")),
                    Err(err) => SlashOutcome::Status(err.to_string()),
                }
            }
        }
        "distill" => SlashOutcome::Status(
            runtime
                .distill_memories(session_id)
                .map(|count| format!("stored {count} memories"))
                .unwrap_or_else(|err| err.to_string()),
        ),
        "plugins" => {
            let plugins = runtime.list_plugins(workspace);
            if plugins.is_empty() {
                SlashOutcome::Status("no plugins installed".to_owned())
            } else {
                panel(
                    "plugins",
                    plugins
                        .into_iter()
                        .map(|plugin| format!("{}  {}", plugin.name, plugin.description))
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
            }
        }
        "marketplace" => match blora_runtime::load_index() {
            Ok(market) if market.plugins.is_empty() => {
                SlashOutcome::Status("marketplace is empty".to_owned())
            }
            Ok(market) => panel(
                "marketplace",
                market
                    .plugins
                    .into_iter()
                    .map(|plugin| format!("{}  {}", plugin.name, plugin.description))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            Err(err) => SlashOutcome::Status(err.to_string()),
        },
        "install" => {
            if args.is_empty() {
                SlashOutcome::Status("usage: /install <name>".to_owned())
            } else {
                SlashOutcome::Status(
                    blora_runtime::install_plugin(workspace, args)
                        .map(|path| format!("installed {}", path.display()))
                        .unwrap_or_else(|err| err.to_string()),
                )
            }
        }
        "uninstall" => {
            if args.is_empty() {
                SlashOutcome::Status("usage: /uninstall <name>".to_owned())
            } else {
                SlashOutcome::Status(
                    blora_runtime::uninstall_plugin(workspace, args)
                        .map(|()| format!("removed {args}"))
                        .unwrap_or_else(|err| err.to_string()),
                )
            }
        }
        "skills" => panel("skills", list_skills(workspace)),
        "mcp" => match blora_runtime::McpManager::load(workspace) {
            Some(manager) => {
                let servers = manager.server_names();
                if servers.is_empty() {
                    SlashOutcome::Status("no MCP servers configured".to_owned())
                } else {
                    panel("mcp", servers.join("\n"))
                }
            }
            None => SlashOutcome::Status("no MCP servers configured".to_owned()),
        },
        "goals" => match runtime.list_goals(session_id) {
            Ok(rows) if rows.is_empty() => SlashOutcome::Status("no goals".to_owned()),
            Ok(rows) => panel(
                "goals",
                rows.into_iter()
                    .map(|row| {
                        format!(
                            "{}  {}  {}%  {}",
                            row.id, row.status, row.progress, row.title
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            Err(err) => SlashOutcome::Status(err.to_string()),
        },
        "workflows" => match runtime.list_workflows(session_id) {
            Ok(rows) if rows.is_empty() => SlashOutcome::Status("no workflows".to_owned()),
            Ok(rows) => panel(
                "workflows",
                rows.into_iter()
                    .map(|row| format!("{}  {}  {}", row.id, row.status, row.name))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            Err(err) => SlashOutcome::Status(err.to_string()),
        },
        "teams" => match runtime.list_teams(&workspace.to_string_lossy()) {
            Ok(rows) if rows.is_empty() => SlashOutcome::Status("no teams".to_owned()),
            Ok(rows) => panel(
                "teams",
                rows.into_iter()
                    .map(|row| format!("{}  {}", row.id, row.name))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            Err(err) => SlashOutcome::Status(err.to_string()),
        },
        "processes" => {
            let infos = blora_exec::process_infos();
            if infos.is_empty() {
                SlashOutcome::Status("no tracked processes".to_owned())
            } else {
                panel(
                    "processes",
                    infos
                        .into_iter()
                        .map(|process| {
                            format!(
                                "{}  pid {}  {}  {}",
                                process.id, process.pid, process.status, process.command
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
            }
        }
        "agents" => match runtime.list_subagents(session_id) {
            Ok(rows) if rows.is_empty() => SlashOutcome::Status("no subagents".to_owned()),
            Ok(rows) => panel(
                "agents",
                rows.into_iter()
                    .map(|row| {
                        format!(
                            "{}  {}  {}  {}",
                            row.id,
                            row.role,
                            row.status,
                            row.summary.as_deref().unwrap_or("-")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            Err(err) => SlashOutcome::Status(err.to_string()),
        },
        "steer-agent" => {
            let Some((id, message)) = args.split_once(char::is_whitespace) else {
                return SlashOutcome::Status("usage: /steer-agent <id> <message>".to_owned());
            };
            match AgentId::parse(id.trim()) {
                Ok(id) => SlashOutcome::Status(
                    runtime
                        .steer_subagent(&id, message.trim())
                        .map(|()| format!("queued for {id}"))
                        .unwrap_or_else(|err| err.to_string()),
                ),
                Err(err) => SlashOutcome::Status(err.to_string()),
            }
        }
        "resume-agent" => {
            let Some((id, prompt)) = args.split_once(char::is_whitespace) else {
                return SlashOutcome::Status("usage: /resume-agent <id> <prompt>".to_owned());
            };
            match AgentId::parse(id.trim()) {
                Ok(agent_id) => {
                    let options = RunOptions {
                        model: model.clone(),
                        provider: provider.clone(),
                        auto_approve: permission_mode.auto_approve(),
                        interactive: true,
                        can_ask: true,
                        permission: Some(*permission_mode),
                        ..RunOptions::default()
                    };
                    runtime
                        .resume_subagent(&agent_id, prompt.trim(), &options)
                        .map(|id| SlashOutcome::Status(format!("resumed subagent {id}")))
                        .unwrap_or_else(|err| SlashOutcome::Status(err.to_string()))
                }
                Err(err) => SlashOutcome::Status(err.to_string()),
            }
        }
        "cancel-agent" => {
            match AgentId::parse(args.split_whitespace().next().unwrap_or_default()) {
                Ok(id) => SlashOutcome::Status(
                    runtime
                        .cancel_subagent(&id)
                        .map(|()| format!("cancel requested for {id}"))
                        .unwrap_or_else(|err| err.to_string()),
                ),
                Err(err) => SlashOutcome::Status(err.to_string()),
            }
        }
        "git" => match runtime.workspace_info(workspace) {
            Ok(info) => panel("git", format!("{}\n{}", info.git_branch, info.git_status)),
            Err(err) => SlashOutcome::Status(err.to_string()),
        },
        "diff" => match runtime.workspace_info(workspace) {
            Ok(info) => panel("diff", info.git_diff),
            Err(err) => SlashOutcome::Status(err.to_string()),
        },
        "log" => match runtime.workspace_info(workspace) {
            Ok(info) => panel("log", info.git_log),
            Err(err) => SlashOutcome::Status(err.to_string()),
        },
        "files" => match runtime.workspace_info(workspace) {
            Ok(info) => panel("files", info.files),
            Err(err) => SlashOutcome::Status(err.to_string()),
        },
        "read" => {
            if args.is_empty() {
                SlashOutcome::Status("usage: /read <path>".to_owned())
            } else {
                match runtime.read_workspace_file(workspace, args) {
                    Ok(text) => panel(format!("read {args}"), text),
                    Err(err) => SlashOutcome::Status(err.to_string()),
                }
            }
        }
        "artifacts" => match runtime.list_artifacts(Some(session_id)) {
            Ok(rows) if rows.is_empty() => SlashOutcome::Status("no artifacts".to_owned()),
            Ok(rows) => panel(
                "artifacts",
                rows.into_iter()
                    .map(|row| format!("{}  {}", row.kind, row.id))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            Err(err) => SlashOutcome::Status(err.to_string()),
        },
        "pwd" => SlashOutcome::Status(workspace.display().to_string()),
        "doctor" => panel(
            "doctor",
            format!(
                "provider={} (override={})\nmodel={} (override={})\ntheme={}\nexec={}\nworktree={}\nnetwork={}\npty={}\nmcp={}\nhooks={}\npermission={permission_mode}",
                env_flag("BLORA_PROVIDER", "openai"),
                if provider.is_empty() {
                    "-"
                } else {
                    provider.as_str()
                },
                env_flag("BLORA_MODEL", "-"),
                if model.is_empty() {
                    "-"
                } else {
                    model.as_str()
                },
                format!("{} {}", theme::palette().as_str(), theme::scheme().as_str()),
                env_flag("BLORA_EXEC", "local"),
                env_flag("BLORA_WORKTREE", "0"),
                env_flag("BLORA_NETWORK", "0"),
                env_flag("BLORA_PTY", "0"),
                env_flag("BLORA_MCP_COMMAND", "(unset)"),
                env_flag("BLORA_HOOKS_DIR", "(unset)"),
            ),
        ),
        "hooks" => SlashOutcome::Status(env_flag("BLORA_HOOKS_DIR", "(unset)")),
        "init" => SlashOutcome::Status(write_rules(workspace)),
        "users" => match runtime.list_users() {
            Ok(rows) if rows.is_empty() => SlashOutcome::Status("no users".to_owned()),
            Ok(rows) => panel(
                "users",
                rows.into_iter()
                    .map(|row| format!("{}  {}", row.id, row.name))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            Err(err) => SlashOutcome::Status(err.to_string()),
        },
        "web" => SlashOutcome::Status(
            "open with: blora --web   or   blora web --bind 127.0.0.1:8787".to_owned(),
        ),
        "reload" => {
            refresh_sessions_from(runtime, sessions, index);
            SlashOutcome::Status(format!("{} sessions", sessions.len()))
        }
        "next" => {
            if *index + 1 < sessions.len() {
                *index += 1;
            }
            SlashOutcome::Status(
                sessions
                    .get(*index)
                    .map(|session| session.id.to_string())
                    .unwrap_or_else(|| "no session".to_owned()),
            )
        }
        "prev" => {
            *index = index.saturating_sub(1);
            SlashOutcome::Status(
                sessions
                    .get(*index)
                    .map(|session| session.id.to_string())
                    .unwrap_or_else(|| "no session".to_owned()),
            )
        }
        "quit" => SlashOutcome::Quit,
        other => SlashOutcome::Status(format!("unhandled /{other}")),
    }
}

fn env_flag(name: &str, fallback: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| fallback.to_owned())
}

fn open_session(
    runtime: &Runtime,
    workspace: &Path,
    sessions: &mut Vec<blora_storage::SessionSummary>,
    index: &mut usize,
    mode: Mode,
    title: &str,
) -> SlashOutcome {
    match create_session(runtime, workspace, mode, Some(title)) {
        Ok(id) => {
            select_session(runtime, sessions, index, &id);
            SlashOutcome::Status(format!("created {id} ({})", mode.as_str()))
        }
        Err(err) => SlashOutcome::Status(err.to_string()),
    }
}

fn select_session(
    runtime: &Runtime,
    sessions: &mut Vec<blora_storage::SessionSummary>,
    index: &mut usize,
    id: &SessionId,
) {
    refresh_sessions_from(runtime, sessions, index);
    if let Some(found) = sessions.iter().position(|item| item.id == *id) {
        *index = found;
    }
}

fn list_session_lines(sessions: &[blora_storage::SessionSummary]) -> String {
    if sessions.is_empty() {
        return "no sessions".to_owned();
    }
    sessions
        .iter()
        .map(|session| {
            format!(
                "{}  {}  {}",
                session.id,
                session.mode.as_str(),
                session.title.as_deref().unwrap_or("-")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn session_status(runtime: &Runtime, session_id: &SessionId) -> String {
    runtime
        .show_session(session_id)
        .ok()
        .and_then(|projection| projection.session)
        .map(|session| {
            format!(
                "{}  {}  {}",
                session.id,
                session.mode.as_str(),
                session.status.as_str()
            )
        })
        .unwrap_or_else(|| session_id.to_string())
}

fn goto_session(
    sessions: &[blora_storage::SessionSummary],
    index: &mut usize,
    query: &str,
) -> SlashOutcome {
    if query.is_empty() {
        return SlashOutcome::Status("usage: /goto <id|title>".to_owned());
    }
    let needle = query.to_ascii_lowercase();
    match sessions.iter().position(|session| {
        session.id.as_str().to_ascii_lowercase().contains(&needle)
            || session
                .title
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase()
                .contains(&needle)
    }) {
        Some(found) => {
            *index = found;
            SlashOutcome::Status(sessions[found].id.to_string())
        }
        None => SlashOutcome::Status(format!("no session matching {query}")),
    }
}

fn queue_task(
    runtime: &Runtime,
    session_id: &SessionId,
    permission_mode: &PermissionMode,
    prompt: &str,
    delay_until: Option<chrono::DateTime<chrono::Utc>>,
    cron: Option<String>,
) -> SlashOutcome {
    if prompt.is_empty() {
        return SlashOutcome::Status("usage: /task <prompt>".to_owned());
    }
    SlashOutcome::Status(
        runtime
            .create_task(CreateTask {
                session_id: session_id.clone(),
                title: prompt.chars().take(40).collect(),
                prompt: prompt.to_owned(),
                delay_until,
                max_attempts: 3,
                auto_approve: permission_mode.auto_approve(),
                mock: std::env::var("BLORA_API_KEY").is_err(),
                cron,
            })
            .map(|id| {
                format!(
                    "queued {id}（后台权限={}；任务仅保存自动批准开关，不继承 plan / auto-edit）",
                    legacy_permission(permission_mode.auto_approve())
                )
            })
            .unwrap_or_else(|err| err.to_string()),
    )
}

fn queue_cron(
    runtime: &Runtime,
    session_id: &SessionId,
    permission_mode: &PermissionMode,
    args: &str,
) -> SlashOutcome {
    let parts: Vec<&str> = args.split_whitespace().collect();
    if parts.len() < 6 {
        return SlashOutcome::Status("usage: /cron <m h dom mon dow> <prompt>".to_owned());
    }
    let expr = parts[..5].join(" ");
    let prompt = parts[5..].join(" ");
    match blora_runtime::next_cron(&expr, chrono::Utc::now()) {
        Ok(next) => queue_task(
            runtime,
            session_id,
            permission_mode,
            &prompt,
            Some(next),
            Some(expr),
        ),
        Err(err) => SlashOutcome::Status(err.to_string()),
    }
}

fn queue_loop(
    runtime: &Runtime,
    session_id: &SessionId,
    permission_mode: &PermissionMode,
    args: &str,
) -> SlashOutcome {
    let Some((spec, prompt)) = args.split_once(char::is_whitespace) else {
        return SlashOutcome::Status("usage: /loop <duration> <prompt>".to_owned());
    };
    match parse_delay(spec) {
        Some(delay) => queue_task(
            runtime,
            session_id,
            permission_mode,
            prompt.trim(),
            Some(chrono::Utc::now() + delay),
            None,
        ),
        None => SlashOutcome::Status("duration must look like 30s, 5m, 1h, or 2d".to_owned()),
    }
}

fn parse_delay(spec: &str) -> Option<chrono::TimeDelta> {
    let spec = spec.trim();
    let split = spec.len().checked_sub(1)?;
    let (digits, unit) = spec.split_at(split);
    let n: i64 = digits.parse().ok()?;
    if n <= 0 {
        return None;
    }
    match unit {
        "s" => Some(chrono::TimeDelta::seconds(n)),
        "m" => Some(chrono::TimeDelta::minutes(n)),
        "h" => Some(chrono::TimeDelta::hours(n)),
        "d" => Some(chrono::TimeDelta::days(n)),
        _ => None,
    }
}

fn mutate_task(args: &str, op: impl FnOnce(&TaskId) -> Result<&'static str>) -> SlashOutcome {
    if args.is_empty() {
        return SlashOutcome::Status("usage: /pause|/unpause|/cancel-task <task-id>".to_owned());
    }
    match TaskId::parse(args) {
        Ok(id) => match op(&id) {
            Ok(verb) => SlashOutcome::Status(format!("{verb} {id}")),
            Err(err) => SlashOutcome::Status(err.to_string()),
        },
        Err(err) => SlashOutcome::Status(err.to_string()),
    }
}

fn memory_panel(runtime: &Runtime, workspace: &Path) -> SlashOutcome {
    match runtime.list_memories(&workspace_key(workspace)) {
        Ok(rows) if rows.is_empty() => SlashOutcome::Status("no memories".to_owned()),
        Ok(rows) => panel(
            "memory",
            rows.into_iter()
                .map(|row| format!("{}={}", row.key, row.value))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        Err(err) => SlashOutcome::Status(err.to_string()),
    }
}

fn remember_cmd(runtime: &Runtime, workspace: &Path, args: &str) -> SlashOutcome {
    let Some((key, value)) = args.split_once(char::is_whitespace) else {
        return SlashOutcome::Status("usage: /remember <key> <value>".to_owned());
    };
    let key = key.trim();
    let value = value.trim();
    if key.is_empty() || value.is_empty() {
        return SlashOutcome::Status("usage: /remember <key> <value>".to_owned());
    }
    SlashOutcome::Status(
        runtime
            .remember(&workspace_key(workspace), key, value)
            .map(|()| format!("remembered {key}"))
            .unwrap_or_else(|err| err.to_string()),
    )
}

fn recall_cmd(runtime: &Runtime, workspace: &Path, args: &str) -> SlashOutcome {
    if args.is_empty() {
        return memory_panel(runtime, workspace);
    }
    match runtime.recall(&workspace_key(workspace), args) {
        Ok(Some(row)) => SlashOutcome::Status(format!("{}={}", row.key, row.value)),
        Ok(None) => SlashOutcome::Status(format!("no memory {args}")),
        Err(err) => SlashOutcome::Status(err.to_string()),
    }
}

fn list_skills(workspace: &Path) -> String {
    let dir = workspace.join(".blora/skills");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return "no skills in .blora/skills".to_owned();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) == Some("md") {
                path.file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
            } else {
                None
            }
        })
        .collect();
    names.sort();
    if names.is_empty() {
        "no skills in .blora/skills".to_owned()
    } else {
        names.join("\n")
    }
}

fn write_rules(workspace: &Path) -> String {
    let dir = workspace.join(".blora");
    let path = dir.join("rules.md");
    if path.exists() {
        return format!("exists {}", path.display());
    }
    if std::fs::create_dir_all(&dir).is_err() {
        return "could not create .blora".to_owned();
    }
    match std::fs::write(
        &path,
        "# Blora rules\n\nStay inside this workspace. Prefer tests before claiming a fix.\n",
    ) {
        Ok(()) => format!("wrote {}", path.display()),
        Err(err) => err.to_string(),
    }
}

fn toggle_git_file(dialog: &mut view::GitDialog) {
    let files = dialog.info.changed_files();
    if let Some(file) = files.get(dialog.selected) {
        if !dialog.excluded_files.remove(&file.path) {
            dialog.excluded_files.insert(file.path.clone());
        }
        dialog.feedback = None;
    }
}

fn selected_git_paths(dialog: &view::GitDialog) -> Vec<String> {
    dialog
        .info
        .changed_files()
        .iter()
        .filter(|file| !dialog.excluded_files.contains(&file.path))
        .flat_map(|file| {
            file.original_path
                .iter()
                .chain(std::iter::once(&file.path))
                .cloned()
        })
        .collect()
}

fn commit_git_dialog(runtime: &Runtime, workspace: &Path, dialog: &mut view::GitDialog) {
    if dialog.message.trim().is_empty() {
        dialog.editing_message = true;
        dialog.feedback = Some("请先输入提交说明".to_owned());
        return;
    }
    let selected = selected_git_paths(dialog);
    if selected.is_empty() {
        dialog.feedback = Some("请勾选要提交的文件".to_owned());
        return;
    }
    match runtime.git_commit_selected(workspace, &dialog.message, &selected) {
        Ok(_) => {
            dialog.message.clear();
            dialog.excluded_files.clear();
            dialog.feedback = Some("提交成功".to_owned());
            if let Ok(info) = runtime.workspace_info(workspace) {
                dialog.info = parse_git_status(&info);
            }
        }
        Err(err) => {
            dialog.feedback = Some(err.to_string());
            dialog.page = 2;
            dialog.scroll = 0;
            dialog.editing_message = false;
        }
    }
}

#[cfg(test)]
mod git_dialog_tests {
    use super::*;

    #[test]
    fn commit_dialog_handles_real_git_quoted_paths_and_reports_full_failure() {
        use std::process::Command;
        struct Repo(PathBuf);
        impl Drop for Repo {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let repo = Repo(std::env::temp_dir().join(format!(
            "blora-git-dialog-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        )));
        std::fs::create_dir(&repo.0).unwrap();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .args(args)
                .current_dir(&repo.0)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.invalid"]);
        git(&["config", "core.quotePath", "true"]);
        std::fs::write(repo.0.join("old 中文.txt"), "original\n").unwrap();
        std::fs::write(repo.0.join("delete me.txt"), "removed\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "initial"]);
        git(&["mv", "old 中文.txt", "new 中文.txt"]);
        git(&["rm", "delete me.txt"]);
        std::fs::write(repo.0.join("new file.txt"), "new\n").unwrap();
        let runtime = Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let mut dialog = view::GitDialog {
            info: parse_git_status(&runtime.workspace_info(&repo.0).unwrap()),
            page: 0,
            selected: 0,
            message: "quoted paths".to_owned(),
            editing_message: false,
            generating_message: false,
            syncing: false,
            excluded_files: Default::default(),
            diff_path: None,
            diff_text: String::new(),
            diff_scroll: 0,
            scroll: 0,
            feedback: None,
            fullscreen: false,
            minimized: false,
        };
        commit_git_dialog(&runtime, &repo.0, &mut dialog);
        assert_eq!(dialog.feedback.as_deref(), Some("提交成功"));
        assert!(git(&["status", "--porcelain"]).is_empty());
        assert_eq!(git(&["show", "HEAD:new 中文.txt"]), "original\n");
        assert!(!git(&["ls-tree", "--name-only", "HEAD"]).contains("old"));

        dialog.info.raw = "## main\n M missing file.txt".to_owned();
        dialog.message = "failure".to_owned();
        dialog.scroll = 100;
        commit_git_dialog(&runtime, &repo.0, &mut dialog);
        assert_eq!(dialog.page, 2);
        assert_eq!(dialog.scroll, 0);
        assert!(
            dialog
                .feedback
                .as_deref()
                .unwrap()
                .contains("missing file.txt")
        );
    }

    #[test]
    fn file_click_selects_first_and_toggles_only_on_second_click() {
        let now = Instant::now();
        let mut pending = None;
        assert!(!git_file_double_click(&mut pending, "one.rs", now));
        assert!(git_file_double_click(
            &mut pending,
            "one.rs",
            now + Duration::from_millis(100)
        ));
        assert!(!git_file_double_click(
            &mut pending,
            "one.rs",
            now + Duration::from_millis(200)
        ));
        assert!(!git_file_double_click(
            &mut pending,
            "other.rs",
            now + Duration::from_millis(300)
        ));
        assert!(!git_file_double_click(
            &mut pending,
            "other.rs",
            now + Duration::from_secs(1)
        ));
    }

    #[test]
    fn file_toggle_changes_commit_selection_without_staging() {
        let mut dialog = view::GitDialog {
            info: view::GitStatusInfo {
                branch: "main".into(),
                added: 0,
                removed: 0,
                ahead: 0,
                behind: 0,
                stashes: 0,
                clean: false,
                raw: "## main\n M src/lib.rs\n?? notes.txt".into(),
                files: None,
                diff: String::new(),
                log: String::new(),
            },
            page: 0,
            selected: 1,
            message: String::new(),
            editing_message: false,
            generating_message: false,
            syncing: false,
            excluded_files: Default::default(),
            diff_path: None,
            diff_text: String::new(),
            diff_scroll: 0,
            scroll: 0,
            feedback: None,
            fullscreen: false,
            minimized: false,
        };
        toggle_git_file(&mut dialog);
        assert!(dialog.excluded_files.contains("notes.txt"));
        assert_eq!(
            view::git_primary_action(&dialog.info, &dialog.excluded_files),
            view::GitPrimaryAction::Commit(1)
        );
        toggle_git_file(&mut dialog);
        assert!(dialog.excluded_files.is_empty());
    }
}

fn git_status_from_indicator(info: blora_runtime::GitIndicator) -> view::GitStatusInfo {
    view::GitStatusInfo {
        branch: info.branch,
        added: info.added,
        removed: info.removed,
        ahead: info.ahead,
        behind: info.behind,
        stashes: info.stashes,
        clean: info.clean,
        raw: String::new(),
        files: None,
        diff: String::new(),
        log: String::new(),
    }
}

fn parse_git_status(info: &blora_runtime::WorkspaceInfo) -> view::GitStatusInfo {
    let mut branch = info.git_branch.trim().to_owned();
    if branch.is_empty() {
        branch = info
            .git_status
            .lines()
            .next()
            .unwrap_or("未检测到 Git")
            .to_owned();
    }
    let mut added = 0usize;
    let mut removed = 0usize;
    for line in info.git_numstat.lines() {
        let mut columns = line.split('\t');
        let (Some(additions), Some(deletions), Some(_path)) =
            (columns.next(), columns.next(), columns.next())
        else {
            continue;
        };
        added += additions.parse::<usize>().unwrap_or(0);
        removed += deletions.parse::<usize>().unwrap_or(0);
    }
    let (ahead, behind) = git_branch_counts(&info.git_branch_counts);
    let stashes = info
        .git_stashes
        .lines()
        .filter(|line| line.starts_with("stash@{"))
        .count();
    let clean = info
        .git_status
        .lines()
        .next()
        .is_some_and(|line| line.starts_with("## "))
        && info.git_status.lines().skip(1).all(str::is_empty);
    view::GitStatusInfo {
        branch,
        added,
        removed,
        ahead,
        behind,
        stashes,
        clean,
        raw: info.git_status.clone(),
        files: None,
        diff: info.git_diff.clone(),
        log: info.git_log.clone(),
    }
}

fn git_branch_counts(status: &str) -> (usize, usize) {
    status
        .lines()
        .find_map(|line| {
            let counts = line.strip_prefix("# branch.ab ")?;
            let mut parts = counts.split_whitespace();
            let ahead = parts.next()?.strip_prefix('+')?.parse().ok()?;
            let behind = parts.next()?.strip_prefix('-')?.parse().ok()?;
            Some((ahead, behind))
        })
        .unwrap_or((0, 0))
}

#[cfg(test)]
mod tool_summary_click_tests {
    use super::*;

    #[test]
    fn summary_double_click_does_not_cross_session_owners() {
        let mut click = ToolSummaryClick::default();
        let now = Instant::now();
        let main = view::Hit::ToolSummary(vec![0]);
        let side = view::Hit::SideToolSummary(blora_types::SessionId::generate(), vec![0]);
        assert!(!click.register(Some(&main), now));
        assert!(!click.register(Some(&side), now));
        assert!(click.register(Some(&side), now));
    }

    #[test]
    fn opens_only_after_two_clicks_on_the_same_summary() {
        let mut click = ToolSummaryClick::default();
        let now = Instant::now();
        let first = view::Hit::ToolSummary(vec![2, 3]);
        let other = view::Hit::ToolSummary(vec![4]);
        assert!(!click.register(Some(&first), now));
        assert!(!click.register(Some(&other), now + Duration::from_millis(100)));
        assert!(!click.register(Some(&first), now + Duration::from_millis(200)));
        assert!(click.register(Some(&first), now + Duration::from_millis(300)));
        assert!(!click.register(Some(&first), now + Duration::from_millis(350)));
    }

    #[test]
    fn ignores_expired_or_interrupted_clicks() {
        let mut click = ToolSummaryClick::default();
        let now = Instant::now();
        let summary = view::Hit::ToolSummary(vec![1]);
        assert!(!click.register(Some(&summary), now));
        assert!(!click.register(
            Some(&summary),
            now + TOOL_SUMMARY_DOUBLE_CLICK + Duration::from_millis(1)
        ));
        assert!(!click.register(
            None,
            now + TOOL_SUMMARY_DOUBLE_CLICK + Duration::from_millis(2)
        ));
        assert!(!click.register(
            Some(&summary),
            now + TOOL_SUMMARY_DOUBLE_CLICK + Duration::from_millis(3)
        ));
        assert!(click.register(
            Some(&summary),
            now + TOOL_SUMMARY_DOUBLE_CLICK + Duration::from_millis(4)
        ));
    }
}

#[cfg(test)]
mod git_status_tests {
    use super::*;

    #[test]
    fn parses_clean_tracking_and_stash_counts() {
        let info = blora_runtime::WorkspaceInfo {
            git_status: "## main...origin/main [领先 5，落后 2]".into(),
            git_branch_counts: "# branch.head main\n# branch.ab +5 -2".into(),
            git_stashes: "stash@{0}\nstash@{1}".into(),
            ..Default::default()
        };
        let status = parse_git_status(&info);
        assert!(status.clean);
        assert_eq!((status.ahead, status.behind, status.stashes), (5, 2, 2));
        assert_eq!(git_branch_counts("# branch.ab +154 -0"), (154, 0));
        assert_eq!(git_branch_counts("# branch.head main"), (0, 0));
    }

    #[test]
    fn parses_numstat_with_binary_files_and_skips_summary() {
        let info = blora_runtime::WorkspaceInfo {
            git_status: "## main\n M src/lib.rs".into(),
            git_numstat: "12\t3\tsrc/lib.rs\n-\t-\timage.png\n4\t0\tnew file.rs\n 2 files changed, 16 insertions(+)".into(),
            ..Default::default()
        };
        let status = parse_git_status(&info);
        assert!(!status.clean);
        assert_eq!((status.added, status.removed), (16, 3));
    }
}

fn refresh_context_activity<B: usage_backend::UsageActivityBackend + ?Sized>(
    backend: &B,
    dialog: &mut view::ContextDialog,
) {
    if let Ok(activity) = backend.usage_activity(100_000) {
        dialog.activity = activity;
    }
}

fn dialog_accepts_hit(top: Option<DialogId>, hit: Option<&view::Hit>) -> bool {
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

fn answer_question(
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

fn paste_into_dialog(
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
mod dialog_input_tests {
    use super::*;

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

fn handle_traffic_light(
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

pub(crate) fn paste_clipboard(input: &mut String, preview: &mut Option<String>) {
    if let Some((image_preview, bytes)) = read_clipboard_image_preview() {
        input.push_str(&format!("[图片 {}]", format_bytes(bytes)));
        *preview = Some(format!(
            "剪贴板图片（{}）：\n{}",
            format_bytes(bytes),
            image_preview
        ));
    } else if let Some(text) = read_clipboard_text() {
        insert_pasted_text(input, preview, &text);
    } else {
        *preview = Some("无法读取剪贴板，请使用终端的 Ctrl+Shift+V 粘贴。".to_owned());
    }
}

pub(crate) fn insert_pasted_text(input: &mut String, preview: &mut Option<String>, text: &str) {
    if let Some((image_preview, bytes)) = read_clipboard_image_preview() {
        input.push_str(&format!("[图片 {}]", format_bytes(bytes)));
        *preview = Some(format!(
            "剪贴板图片（{}）：\n{}",
            format_bytes(bytes),
            image_preview
        ));
        return;
    }
    const LARGE_PASTE_BYTES: usize = 512;
    if text.len() < LARGE_PASTE_BYTES {
        input.push_str(text);
        *preview = None;
        return;
    }
    let size = format_bytes(text.len());
    let first_lines = text.lines().take(6).collect::<Vec<_>>().join("\n");
    input.push_str(&format!("[粘贴 {size} 内容]"));
    *preview = Some(format!(
        "剪贴板内容（预览）：\n{}",
        truncate_preview(&first_lines, 480)
    ));
}

fn format_bytes(bytes: usize) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes}B")
    }
}

fn truncate_preview(text: &str, max_bytes: usize) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if out.len() + ch.len_utf8() > max_bytes {
            break;
        }
        out.push(ch);
    }
    if out.len() < text.len() {
        out.push_str("…");
    }
    out
}

fn read_clipboard_image_preview() -> Option<(String, usize)> {
    let output = std::process::Command::new("xclip")
        .args(["-selection", "clipboard", "-t", "image/png", "-o"])
        .output()
        .ok()?;
    if !output.status.success() || output.stdout.is_empty() {
        return None;
    }
    let bytes = output.stdout;
    let temp = std::env::temp_dir().join(format!("blora-paste-{}.png", std::process::id()));
    std::fs::write(&temp, &bytes).ok()?;
    let preview = std::process::Command::new("convert")
        .arg(&temp)
        .args(["-resize", "48x18", "txt:-"])
        .output()
        .ok()
        .and_then(|output| {
            output
                .status
                .success()
                .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
        })
        .map(|text| ascii_image_preview(&text))
        .unwrap_or_else(|| "[终端不支持图像预览，请使用外部查看器打开图片]".to_owned());
    let _ = std::fs::remove_file(temp);
    Some((preview, bytes.len()))
}

fn ascii_image_preview(text: &str) -> String {
    let shades: Vec<char> = " .:-=+*#%@".chars().collect();
    let mut pixels = Vec::new();
    let mut width = 0usize;
    let mut height = 0usize;
    for line in text.lines().skip(1) {
        let Some((coordinate, rgba)) = line.split_once(": (") else {
            continue;
        };
        let mut coordinates = coordinate.split(',');
        let Some(x) = coordinates
            .next()
            .and_then(|value| value.parse::<usize>().ok())
        else {
            continue;
        };
        let Some(y) = coordinates
            .next()
            .and_then(|value| value.parse::<usize>().ok())
        else {
            continue;
        };
        let Some(rgb) = rgba.split(')').next() else {
            continue;
        };
        let channels: Vec<u8> = rgb
            .split(',')
            .take(3)
            .filter_map(|part| {
                let value = part.trim().trim_end_matches('%').parse::<f32>().ok()?;
                Some(if part.trim().ends_with('%') {
                    (value * 2.55).round() as u8
                } else {
                    value.clamp(0.0, 255.0) as u8
                })
            })
            .collect();
        if channels.len() == 3 {
            width = width.max(x + 1);
            height = height.max(y + 1);
            let luminance = (u32::from(channels[0]) * 299
                + u32::from(channels[1]) * 587
                + u32::from(channels[2]) * 114)
                / 1000;
            let index = luminance as usize * (shades.len() - 1) / 255;
            pixels.push((x, y, shades[index]));
        }
    }
    if pixels.is_empty() || width == 0 || height == 0 {
        return "[无法生成图像预览]".to_owned();
    }
    let mut canvas = vec![vec![' '; width]; height];
    for (x, y, glyph) in pixels {
        canvas[y][x] = glyph;
    }
    canvas
        .into_iter()
        .map(|row| row.into_iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn read_clipboard_text() -> Option<String> {
    #[cfg(windows)]
    if let Some(text) = clipboard_output(
        "powershell.exe",
        &["-NoProfile", "-Command", "Get-Clipboard -Raw"],
    ) {
        return Some(text);
    }
    for (program, args) in [
        ("wl-paste", vec!["--no-newline"]),
        ("xclip", vec!["-selection", "clipboard", "-o"]),
        ("xsel", vec!["--clipboard", "--output"]),
        ("pbpaste", Vec::new()),
    ] {
        if let Some(text) = clipboard_output(program, &args) {
            return Some(text);
        }
    }
    None
}

pub(crate) fn copy_text_to_clipboard(text: &str) -> String {
    if write_clipboard(text) {
        return format!("copied {} chars", text.chars().count());
    }
    format!("no clipboard tool; selected {} chars", text.chars().count())
}

fn copy_last_assistant(runtime: &Runtime, session_id: &SessionId) -> String {
    let text = runtime
        .show_session(session_id)
        .ok()
        .and_then(|projection| {
            projection.transcript.into_iter().rev().find_map(|item| {
                if let TranscriptItem::Assistant { text, .. } = item {
                    Some(text)
                } else {
                    None
                }
            })
        })
        .unwrap_or_default();
    if text.is_empty() {
        return "nothing to copy".to_owned();
    }
    if write_clipboard(&text) {
        return format!("copied {} chars", text.chars().count());
    }
    format!(
        "no clipboard tool; last reply is {} chars",
        text.chars().count()
    )
}

fn clipboard_output(program: &str, args: &[&str]) -> Option<String> {
    let output = blora_runtime::command(program).args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

pub(crate) fn write_clipboard(text: &str) -> bool {
    let mut commands: Vec<(&str, &[&str])> = Vec::new();
    #[cfg(windows)]
    commands.push(("clip", &[] as &[&str]));
    commands.extend([
        ("wl-copy", &[][..]),
        ("xclip", &["-selection", "clipboard"][..]),
        ("xsel", &["--clipboard", "--input"][..]),
        ("pbcopy", &[][..]),
    ]);
    for (program, args) in commands {
        if let Ok(mut child) = blora_runtime::command(program)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            if child.wait().map(|status| status.success()).unwrap_or(false) {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod permission_tests {
    use super::*;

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
