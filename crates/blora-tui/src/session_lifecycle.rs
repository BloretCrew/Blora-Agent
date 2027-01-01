use std::path::Path;

use blora_runtime::{PermissionMode, Runtime};
use blora_storage::{CreateSession, SessionSummary};
use blora_types::{Mode, Result, SessionId};

use crate::session_picker::SessionPickerBackend;

pub(crate) fn change_session_mode(
    backend: &dyn crate::session_actions::SessionModeBackend,
    session_id: &SessionId,
    option: crate::view::ModeOption,
) -> String {
    match crate::session_actions::SessionModeBackend::set_session_mode(
        backend,
        session_id.as_str(),
        option.mode,
    ) {
        Ok(()) => format!("已切换到 {} 模式", option.title),
        Err(error) => error,
    }
}

pub(crate) fn submit_mode_selection(
    backend: &dyn crate::session_actions::SessionModeBackend,
    session_id: &SessionId,
    selected: usize,
) -> String {
    let option = crate::view::MODE_OPTIONS[selected.min(crate::view::MODE_OPTIONS.len() - 1)];
    change_session_mode(backend, session_id, option)
}

pub(super) enum ModeInput {
    Move(bool),
    Submit(Option<usize>),
    Cancel,
}

impl ModeInput {
    pub(super) fn key(key: crossterm::event::KeyCode) -> Option<Self> {
        use crossterm::event::KeyCode;
        Some(match key {
            KeyCode::Up | KeyCode::Down => Self::Move(key == KeyCode::Down),
            KeyCode::Enter => Self::Submit(None),
            KeyCode::Esc => Self::Cancel,
            _ => return None,
        })
    }

    pub(super) fn apply(
        self,
        menu: &mut Option<crate::view::ModeMenu>,
        backend: &dyn crate::session_actions::SessionModeBackend,
        session: Option<&SessionId>,
    ) -> Option<String> {
        match self {
            Self::Move(down) => {
                if let Some(menu) = menu {
                    menu.move_selection(down);
                }
            }
            Self::Submit(row) => {
                let selected = match (menu.take(), row) {
                    (Some(mut menu), Some(row)) => {
                        menu.select(row);
                        Some(menu.selected)
                    }
                    (Some(menu), None) => Some(menu.selected),
                    (None, row) => row,
                };
                if let (Some(session), Some(selected)) = (session, selected) {
                    return Some(submit_mode_selection(backend, session, selected));
                }
            }
            Self::Cancel => *menu = None,
        }
        None
    }

    pub(super) fn dispatch(
        self,
        top: Option<crate::dialogs::DialogId>,
        menu: &mut Option<crate::view::ModeMenu>,
        backend: &dyn crate::session_actions::SessionModeBackend,
        session: Option<&SessionId>,
        status: &mut String,
    ) -> bool {
        if top != Some(crate::dialogs::DialogId::Mode) || menu.is_none() {
            return false;
        }
        if let Some(message) = self.apply(menu, backend, session) {
            *status = message;
        }
        true
    }

    pub(super) fn dispatch_pointer(
        hit: Option<&crate::view::Hit>,
        top: Option<crate::dialogs::DialogId>,
        menu: &mut Option<crate::view::ModeMenu>,
        backend: &dyn crate::session_actions::SessionModeBackend,
        session: Option<&SessionId>,
        status: &mut String,
    ) -> bool {
        let Some(crate::view::Hit::ModeRow(row)) = hit else {
            return false;
        };
        Self::Submit(Some(*row)).dispatch(top, menu, backend, session, status)
    }

    pub(super) fn route_pointer(
        hit: Option<&crate::view::Hit>,
        top: Option<crate::dialogs::DialogId>,
        menu: &mut Option<crate::view::ModeMenu>,
        stack: &mut crate::dialogs::DialogStack,
        projection: Option<&blora_session::SessionProjection>,
        backend: &dyn crate::session_actions::SessionModeBackend,
        session: Option<&SessionId>,
        status: &mut String,
    ) -> ModePointerRoute {
        if matches!(hit, Some(crate::view::Hit::Mode))
            && matches!(top, None | Some(crate::dialogs::DialogId::Settings))
        {
            stack.activate(crate::dialogs::DialogId::Mode);
            *menu = Some(open_mode_menu(projection));
            return ModePointerRoute::Opened;
        }
        if Self::dispatch_pointer(hit, top, menu, backend, session, status) {
            return ModePointerRoute::Submitted;
        }
        if top == Some(crate::dialogs::DialogId::Mode) {
            return ModePointerRoute::Consumed;
        }
        ModePointerRoute::Continue
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ModePointerRoute {
    Continue,
    Opened,
    Submitted,
    Consumed,
}

pub(super) fn open_mode_menu(
    projection: Option<&blora_session::SessionProjection>,
) -> crate::view::ModeMenu {
    let current = projection
        .and_then(|projection| projection.session.as_ref())
        .map(|session| session.mode)
        .unwrap_or(Mode::Code);
    let selected = crate::view::MODE_OPTIONS
        .iter()
        .position(|option| option.mode == current)
        .unwrap_or(0);
    crate::view::ModeMenu {
        selected,
        fullscreen: false,
        minimized: false,
    }
}

pub(super) fn open_mode_from_pointer(
    hit: Option<&crate::view::Hit>,
    stack: &mut crate::dialogs::DialogStack,
    menu: &mut Option<crate::view::ModeMenu>,
    projection: Option<&blora_session::SessionProjection>,
) -> bool {
    if !matches!(hit, Some(crate::view::Hit::Mode)) {
        return false;
    }
    stack.activate(crate::dialogs::DialogId::Mode);
    *menu = Some(open_mode_menu(projection));
    true
}

/// Move one visible session forward or backward, skipping internal child
/// sessions (recap reviews and subagent workers) that the sidebar hides.
pub(crate) fn move_visible_session_index(
    sessions: &[SessionSummary],
    index: usize,
    forward: bool,
) -> usize {
    if sessions.is_empty() {
        return 0;
    }
    let current = index.min(sessions.len() - 1);
    let mut cursor = current;
    loop {
        let next = if forward {
            if cursor + 1 >= sessions.len() {
                return current;
            }
            cursor + 1
        } else {
            if cursor == 0 {
                return current;
            }
            cursor - 1
        };
        if !crate::view::is_hidden_child_session(&sessions[next]) {
            return next;
        }
        cursor = next;
    }
}

pub(crate) fn dispatch_session_navigation_key(
    key: crossterm::event::KeyCode,
    modal_open: bool,
    input_empty: bool,
    git_dialog_open: bool,
    sessions: &[SessionSummary],
    selected: &mut usize,
    projection: &mut Option<(SessionId, blora_session::SessionProjection)>,
) -> bool {
    use crossterm::event::KeyCode;
    if modal_open || !input_empty || git_dialog_open {
        return false;
    }
    let forward = match key {
        KeyCode::Left | KeyCode::Char('[') => false,
        KeyCode::Right | KeyCode::Char(']') => true,
        _ => return false,
    };
    let target = move_visible_session_index(sessions, *selected, forward);
    commit_visible_session_selection(target, sessions.len(), selected, projection)
}

pub(crate) fn visible_session_index(target: usize, session_count: usize) -> Option<usize> {
    (target < session_count).then_some(target)
}

pub(crate) fn commit_visible_session_selection(
    target: usize,
    session_count: usize,
    selected: &mut usize,
    projection: &mut Option<(SessionId, blora_session::SessionProjection)>,
) -> bool {
    let Some(index) = visible_session_index(target, session_count) else {
        return false;
    };
    *selected = index;
    *projection = None;
    true
}

pub(crate) fn commit_drawer_session_action(
    action: crate::interaction_state::MobileDrawerMouseAction,
    session_count: usize,
    selected: &mut usize,
    projection: &mut Option<(SessionId, blora_session::SessionProjection)>,
) -> bool {
    let crate::interaction_state::MobileDrawerMouseAction::SelectSession(target) = action else {
        return false;
    };
    commit_visible_session_selection(target, session_count, selected, projection)
}

pub(crate) fn move_visible_session_selection(
    selected: &mut usize,
    sessions: &[SessionSummary],
    forward: bool,
    projection: &mut Option<(SessionId, blora_session::SessionProjection)>,
) -> bool {
    let target = move_visible_session_index(sessions, *selected, forward);
    commit_visible_session_selection(target, sessions.len(), selected, projection)
}

pub(crate) fn pointer_session_navigation(hit: Option<&crate::view::Hit>) -> Option<bool> {
    match hit {
        Some(crate::view::Hit::PrevSession) => Some(false),
        Some(
            crate::view::Hit::NextSession
            | crate::view::Hit::Hint(crate::view::HintAction::SessionNext),
        ) => Some(true),
        _ => None,
    }
}

pub(crate) fn dispatch_pointer_session_navigation(
    hit: Option<&crate::view::Hit>,
    selected: &mut usize,
    sessions: &[SessionSummary],
    projection: &mut Option<(SessionId, blora_session::SessionProjection)>,
) -> bool {
    let Some(forward) = pointer_session_navigation(hit) else {
        return false;
    };
    move_visible_session_selection(selected, sessions, forward, projection)
}

pub(crate) fn refresh_selected_projection(
    runtime: Option<&Runtime>,
    selected_session: Option<&SessionId>,
    cached: &mut Option<(SessionId, blora_session::SessionProjection)>,
) -> bool {
    let Some(session_id) = selected_session else {
        return cached.take().is_some();
    };
    let Some(runtime) = runtime else {
        if cached.as_ref().is_some_and(|(id, _)| id != session_id) {
            *cached = None;
            return true;
        }
        return false;
    };
    let mut changed = false;
    if cached.as_ref().map(|(cached_id, _)| cached_id) != Some(session_id) {
        *cached = Some((session_id.clone(), blora_session::SessionProjection::new()));
        changed = true;
    }
    if let Some((_, projection)) = cached.as_mut() {
        match runtime.refresh_projection(session_id, projection) {
            Ok(updated) => changed |= updated,
            Err(_) => {
                *cached = None;
                changed = true;
            }
        }
    }
    changed
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SelectedSessionFrame {
    /// The selected session id changed or is no longer selected.
    pub identity_changed: bool,
    /// The projection content differs from the cached projection.
    pub projection_changed: bool,
}

pub(crate) fn sync_session_routing_overrides(
    previous_session: &mut Option<SessionId>,
    selected_session: Option<&SessionId>,
    projection: Option<&blora_session::SessionProjection>,
    provider_override: &mut String,
    model_override: &mut String,
) -> bool {
    if previous_session.as_ref() == selected_session {
        return false;
    }
    *previous_session = selected_session.cloned();
    // A session without routing inherits the user's current provider/model.
    // Only sessions that already declare routing replace the global choice.
    if let Some(projection) = projection
        && has_session_routing(projection)
    {
        *provider_override = projection.provider.clone().unwrap_or_default();
        *model_override = projection.model.clone().unwrap_or_default();
    }
    true
}

pub(crate) fn sync_projection_routing(
    selected_session: Option<&SessionId>,
    projection: Option<&blora_session::SessionProjection>,
    applied: &mut Option<(SessionId, String, String)>,
    provider_override: &mut String,
    model_override: &mut String,
) -> bool {
    let (Some(session), Some(projection)) = (selected_session, projection) else {
        return false;
    };
    if !has_session_routing(projection) {
        return false;
    }
    let provider = projection.provider.clone().unwrap_or_default();
    let model = projection.model.clone().unwrap_or_default();
    let key = (session.clone(), provider.clone(), model.clone());
    if applied.as_ref() == Some(&key) {
        return false;
    }
    *applied = Some(key);
    *provider_override = provider;
    *model_override = model;
    true
}

/// Whether a session carries a usable routing pair. A provider alone (for
/// example after a failed run recorded `model = ""`) is not routing; treating
/// it as such would stop workspace defaults from ever applying.
pub(crate) fn has_session_routing(projection: &blora_session::SessionProjection) -> bool {
    projection
        .provider
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty())
        && projection
            .model
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorkspaceDefaultApply {
    /// The selected session's projection has not arrived yet; retry next frame.
    NotReady,
    Applied,
    /// The workspace has no remembered routing; keep the current selection.
    NoDefault,
    /// The session owns its routing (or an external harness does); leave it.
    SessionOwnsRouting,
    /// External kernels manage their own model configuration.
    ExternalHarness,
}

/// Pure decision for applying a workspace's remembered provider/model to the
/// currently selected session.
pub(crate) fn apply_workspace_default(
    selected_session: Option<&SessionId>,
    cached: Option<&(SessionId, blora_session::SessionProjection)>,
    default: Option<(&str, &str)>,
    provider: &mut String,
    model: &mut String,
) -> WorkspaceDefaultApply {
    let Some(selected) = selected_session else {
        return WorkspaceDefaultApply::NotReady;
    };
    let Some((cached_id, projection)) = cached else {
        return WorkspaceDefaultApply::NotReady;
    };
    if cached_id != selected {
        return WorkspaceDefaultApply::NotReady;
    }
    if projection.harness != blora_types::HarnessKind::Blora {
        return WorkspaceDefaultApply::ExternalHarness;
    }
    if has_session_routing(projection) {
        return WorkspaceDefaultApply::SessionOwnsRouting;
    }
    let Some((default_provider, default_model)) = default else {
        return WorkspaceDefaultApply::NoDefault;
    };
    let default_provider = default_provider.trim();
    let default_model = default_model.trim();
    if default_provider.is_empty() || default_model.is_empty() {
        return WorkspaceDefaultApply::NoDefault;
    }
    *provider = default_provider.to_owned();
    *model = default_model.to_owned();
    WorkspaceDefaultApply::Applied
}

pub(crate) fn sync_selected_session_frame(
    runtime: Option<&Runtime>,
    selected_session: Option<&SessionId>,
    cached: &mut Option<(SessionId, blora_session::SessionProjection)>,
    previous_routing_session: &mut Option<SessionId>,
    provider_override: &mut String,
    model_override: &mut String,
) -> bool {
    let previous_id = previous_routing_session.clone();
    let frame = sync_selected_session_frame_detail(
        runtime,
        selected_session,
        cached,
        previous_routing_session,
        provider_override,
        model_override,
        true,
    );
    frame.identity_changed || frame.projection_changed || previous_id != *previous_routing_session
}

pub(crate) fn sync_selected_session_frame_detail(
    runtime: Option<&Runtime>,
    selected_session: Option<&SessionId>,
    cached: &mut Option<(SessionId, blora_session::SessionProjection)>,
    previous_routing_session: &mut Option<SessionId>,
    provider_override: &mut String,
    model_override: &mut String,
    refresh_projection: bool,
) -> SelectedSessionFrame {
    let previous_id = previous_routing_session.clone();
    let projection_changed = if refresh_projection {
        refresh_selected_projection(runtime, selected_session, cached)
    } else {
        let selected_matches = match (selected_session, cached.as_ref()) {
            (None, None) => true,
            (Some(selected), Some((cached_id, _))) => cached_id == selected,
            _ => false,
        };
        if !selected_matches {
            *cached = None;
            true
        } else {
            false
        }
    };
    let projection = cached.as_ref().map(|(_, projection)| projection);
    let routing_changed = sync_session_routing_overrides(
        previous_routing_session,
        selected_session,
        projection,
        provider_override,
        model_override,
    );
    let identity_changed = previous_id != *previous_routing_session;
    SelectedSessionFrame {
        identity_changed,
        projection_changed: projection_changed || routing_changed,
    }
}

pub(crate) fn apply_session_refresh(
    current: &mut Vec<SessionSummary>,
    selected: &mut usize,
    refreshed: Vec<SessionSummary>,
) {
    let selected_id = current.get(*selected).map(|session| session.id.clone());
    *current = refreshed;
    if let Some(selected_id) = selected_id
        && let Some(next_index) = current.iter().position(|session| session.id == selected_id)
    {
        *selected = next_index;
    } else {
        *selected = (*selected).min(current.len().saturating_sub(1));
    }
}

pub(crate) fn apply_session_refresh_if_changed(
    current: &mut Vec<SessionSummary>,
    selected: &mut usize,
    refreshed: Vec<SessionSummary>,
) -> bool {
    if !session_lists_differ(current, &refreshed) {
        return false;
    }
    apply_session_refresh(current, selected, refreshed);
    true
}

pub(crate) fn session_lists_differ(
    current: &[SessionSummary],
    refreshed: &[SessionSummary],
) -> bool {
    current.len() != refreshed.len()
        || current.iter().zip(refreshed).any(|(left, right)| {
            left.id != right.id
                || left.parent_session_id != right.parent_session_id
                || left.title != right.title
                || left.workspace_path != right.workspace_path
                || left.mode != right.mode
                || left.status != right.status
                || left.updated_at != right.updated_at
                || left.last_sequence != right.last_sequence
                || left.latest_run_status != right.latest_run_status
        })
}

pub(crate) fn reset_session_scoped_state(
    previous: &mut Option<SessionId>,
    next: Option<&SessionId>,
    git_dialog: &mut Option<crate::view::GitDialog>,
    tool_dialog: &mut Option<crate::view::ToolDialog>,
    tool_detail_dialog: &mut Option<crate::view::ToolDetailDialog>,
    context_dialog: &mut Option<crate::view::ContextDialog>,
    harness_dialog: &mut Option<crate::view::HarnessDialog>,
    question_dialog: &mut Option<crate::question::QuestionForm>,
    git_file_click: &mut crate::git_dialog::FileClickState,
    git_diff: &mut crate::git_dialog::DiffCoordinator,
) -> bool {
    if previous.as_ref() == next {
        return false;
    }
    *git_dialog = None;
    *tool_dialog = None;
    *tool_detail_dialog = None;
    *context_dialog = None;
    *harness_dialog = None;
    *question_dialog = None;
    git_file_click.reset_for_session_change(true);
    git_diff.invalidate();
    git_diff.invalidate_session();
    previous.clone_from(&next.cloned());
    true
}

pub(crate) fn reset_session_scoped_dialogs(
    previous: &mut Option<SessionId>,
    next: Option<&SessionId>,
    git_dialog: &mut Option<crate::view::GitDialog>,
    tool_dialog: &mut Option<crate::view::ToolDialog>,
    tool_detail_dialog: &mut Option<crate::view::ToolDetailDialog>,
    context_dialog: &mut Option<crate::view::ContextDialog>,
    harness_dialog: &mut Option<crate::view::HarnessDialog>,
    question_dialog: &mut Option<crate::question::QuestionForm>,
    git_file_click: &mut crate::git_dialog::FileClickState,
    git_diff: &mut crate::git_dialog::DiffCoordinator,
    live_dialogs: &mut Vec<crate::dialogs::DialogId>,
    dialog_stack: &mut crate::dialogs::DialogStack,
    dialog_visuals: &mut crate::dialogs::DialogVisuals,
) -> bool {
    if !reset_session_scoped_state(
        previous,
        next,
        git_dialog,
        tool_dialog,
        tool_detail_dialog,
        context_dialog,
        harness_dialog,
        question_dialog,
        git_file_click,
        git_diff,
    ) {
        return false;
    }
    dialog_visuals.clear();
    crate::dialogs::retain_after_session_change(live_dialogs);
    dialog_stack.sync(live_dialogs);
    true
}

pub(crate) fn initialize_sessions(
    backend: &dyn SessionPickerBackend,
    runtime: Option<&Runtime>,
    workspace: &Path,
) -> Result<(Vec<SessionSummary>, Option<crate::main_daemon::Command>)> {
    let mut sessions = backend
        .session_summaries()
        .map_err(blora_types::BloraError::Other)?;
    let initial_command = if runtime.is_none() {
        Some(
            sessions
                .iter()
                .find(|row| {
                    row.status != blora_types::SessionStatus::Archived
                        && !crate::view::is_hidden_child_session(row)
                })
                .or_else(|| {
                    sessions
                        .iter()
                        .find(|row| row.status != blora_types::SessionStatus::Archived)
                })
                .map_or(crate::main_daemon::Command::Create(None, None), |row| {
                    crate::main_daemon::Command::Select(row.id.clone())
                }),
        )
    } else {
        None
    };
    if let Some(runtime) = runtime {
        let keep = sessions.first().map(|row| row.id.clone());
        if runtime.prune_empty_sessions(keep.as_ref()).unwrap_or(0) > 0 {
            sessions = runtime.list_main_sessions()?;
        }
        if sessions.is_empty() {
            let defaults = runtime.new_session_defaults().ok();
            let mode = defaults
                .as_ref()
                .map(|d| d.mode.trim())
                .filter(|m| !m.is_empty())
                .and_then(|m| Mode::parse(m).ok())
                .unwrap_or(Mode::Code);
            let id = create_session(runtime, workspace, mode, None)?;
            let ws_key = crate::slash_support::workspace_preference_key(workspace);
            let _ = runtime.apply_new_session_defaults(&id, &ws_key);
            sessions = runtime.list_main_sessions()?;
        } else if let Some(initial) = sessions.get(initial_session_index(&sessions)) {
            // An empty session restored on startup should still inherit the
            // configured new-conversation defaults.
            let projection = runtime.show_session(&initial.id).ok();
            if crate::view::is_empty_session(projection.as_ref(), Some(initial)) {
                let ws_key = crate::slash_support::workspace_preference_key(Path::new(
                    &initial.workspace_path,
                ));
                let _ = runtime.apply_new_session_defaults(&initial.id, &ws_key);
                if let Ok(defaults) = runtime.new_session_defaults() {
                    let mode = defaults.mode.trim();
                    if !mode.is_empty()
                        && let Ok(parsed) = Mode::parse(mode)
                        && parsed != initial.mode
                    {
                        let _ = runtime.set_session_mode(&initial.id, parsed);
                    }
                }
                sessions = runtime.list_sessions()?;
            }
        }
    }
    Ok((sessions, initial_command))
}

/// Default session to open on startup: prefer the newest top-level active
/// session so internal recap/subagent children never become the landing view.
pub(crate) fn initial_session_index(sessions: &[SessionSummary]) -> usize {
    let visible_active = |row: &SessionSummary| {
        !crate::view::is_hidden_child_session(row)
            && row.status != blora_types::SessionStatus::Archived
    };
    sessions
        .iter()
        .position(visible_active)
        .or_else(|| {
            sessions
                .iter()
                .position(|row| !crate::view::is_hidden_child_session(row))
        })
        .or_else(|| {
            sessions
                .iter()
                .position(|row| row.status != blora_types::SessionStatus::Archived)
        })
        .unwrap_or(0)
}

pub(crate) fn refresh_sessions_from<B: SessionPickerBackend + ?Sized>(
    backend: &B,
    sessions: &mut Vec<SessionSummary>,
    index: &mut usize,
) {
    if let Ok(list) = backend.session_summaries() {
        apply_session_refresh(sessions, index, list);
    }
}

pub(crate) fn create_session(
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

pub(crate) fn select_created_session(
    sessions: &[SessionSummary],
    index: &mut usize,
    created: &SessionId,
) {
    if let Some(found) = sessions.iter().position(|session| &session.id == created) {
        *index = found;
    }
}

pub(crate) enum CreateAndSelectResult {
    Created(SessionId),
    Failed(String),
}

pub(crate) fn create_and_select_session<B: SessionPickerBackend + ?Sized>(
    runtime: &Runtime,
    backend: &B,
    workspace: &Path,
    mode: Mode,
    title: Option<&str>,
    sessions: &mut Vec<SessionSummary>,
    index: &mut usize,
) -> CreateAndSelectResult {
    match create_session(runtime, workspace, mode, title) {
        Ok(id) => {
            refresh_sessions_from(backend, sessions, index);
            select_created_session(sessions, index, &id);
            CreateAndSelectResult::Created(id)
        }
        Err(error) => CreateAndSelectResult::Failed(error.to_string()),
    }
}

pub(crate) fn create_new_session<B: SessionPickerBackend + ?Sized>(
    runtime: &Runtime,
    backend: &B,
    workspace: &Path,
    sessions: &mut Vec<SessionSummary>,
    index: &mut usize,
    status: &mut String,
) -> Option<PermissionMode> {
    let defaults = runtime.new_session_defaults().ok();
    let mode = defaults
        .as_ref()
        .map(|d| d.mode.trim())
        .filter(|m| !m.is_empty())
        .and_then(|m| Mode::parse(m).ok())
        .unwrap_or(Mode::Code);
    match create_and_select_session(runtime, backend, workspace, mode, None, sessions, index) {
        CreateAndSelectResult::Created(id) => {
            *status = format!("session {id}");
            let ws_key = crate::slash_support::workspace_preference_key(workspace);
            match runtime.apply_new_session_defaults(&id, &ws_key) {
                Ok(perm) => perm,
                Err(error) => {
                    *status = format!("session {id} · 默认设置应用失败：{error}");
                    None
                }
            }
        }
        CreateAndSelectResult::Failed(error) => {
            *status = error;
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blora_types::SessionStatus;

    #[test]
    fn mode_pointer_open_commits_menu_and_stack_atomically() {
        let mut stack = crate::dialogs::DialogStack::default();
        let mut menu = None;
        assert!(!open_mode_from_pointer(
            Some(&crate::view::Hit::ProjectPicker),
            &mut stack,
            &mut menu,
            None,
        ));
        assert!(menu.is_none());
        assert_eq!(stack.top(), None);
        assert!(open_mode_from_pointer(
            Some(&crate::view::Hit::Mode),
            &mut stack,
            &mut menu,
            None,
        ));
        assert_eq!(stack.top(), Some(crate::dialogs::DialogId::Mode));
        assert_eq!(menu.unwrap().selected, 0);
    }

    #[test]
    fn mode_pointer_route_owns_open_row_and_modal_consumption() {
        let runtime =
            blora_runtime::Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let mut stack = crate::dialogs::DialogStack::default();
        let mut menu = None;
        let mut status = String::new();
        assert_eq!(
            ModeInput::route_pointer(
                Some(&crate::view::Hit::Mode),
                None,
                &mut menu,
                &mut stack,
                None,
                &runtime,
                None,
                &mut status,
            ),
            ModePointerRoute::Opened
        );
        assert_eq!(stack.top(), Some(crate::dialogs::DialogId::Mode));
        let mut settings_stack = crate::dialogs::DialogStack::default();
        settings_stack.activate(crate::dialogs::DialogId::Settings);
        let mut settings_menu = None;
        assert_eq!(
            ModeInput::route_pointer(
                Some(&crate::view::Hit::Mode),
                Some(crate::dialogs::DialogId::Settings),
                &mut settings_menu,
                &mut settings_stack,
                None,
                &runtime,
                None,
                &mut status,
            ),
            ModePointerRoute::Opened
        );
        assert_eq!(settings_stack.top(), Some(crate::dialogs::DialogId::Mode));
        assert_eq!(
            ModeInput::route_pointer(
                Some(&crate::view::Hit::Notice),
                Some(crate::dialogs::DialogId::Mode),
                &mut menu,
                &mut stack,
                None,
                &runtime,
                None,
                &mut status,
            ),
            ModePointerRoute::Consumed
        );
        assert_eq!(
            ModeInput::route_pointer(
                Some(&crate::view::Hit::ModeRow(0)),
                Some(crate::dialogs::DialogId::Mode),
                &mut menu,
                &mut stack,
                None,
                &runtime,
                None,
                &mut status,
            ),
            ModePointerRoute::Submitted
        );
    }

    #[test]
    fn drawer_session_action_commits_selection_and_invalidates_projection_atomically() {
        let session_id = SessionId::generate();
        let mut selected = 0;
        let mut projection = Some((session_id, blora_session::SessionProjection::default()));
        assert!(commit_drawer_session_action(
            crate::interaction_state::MobileDrawerMouseAction::SelectSession(2),
            3,
            &mut selected,
            &mut projection,
        ));
        assert_eq!(selected, 2);
        assert!(projection.is_none());

        assert!(!commit_drawer_session_action(
            crate::interaction_state::MobileDrawerMouseAction::SelectSession(3),
            3,
            &mut selected,
            &mut projection,
        ));
        assert_eq!(selected, 2);
        assert!(!commit_drawer_session_action(
            crate::interaction_state::MobileDrawerMouseAction::CloseLeft,
            3,
            &mut selected,
            &mut projection,
        ));
    }

    struct ModeBackend(std::result::Result<(), String>);

    impl crate::session_actions::SessionModeBackend for ModeBackend {
        fn session_mode(&self, _session_id: &str) -> std::result::Result<Mode, String> {
            Ok(Mode::Code)
        }

        fn set_session_mode(
            &self,
            _session_id: &str,
            _mode: Mode,
        ) -> std::result::Result<(), String> {
            self.0.clone()
        }
    }

    #[test]
    fn session_mode_change_projects_success_and_failure_notices() {
        let id = SessionId::generate();
        let option = crate::view::MODE_OPTIONS[1];
        assert_eq!(
            change_session_mode(&ModeBackend(Ok(())), &id, option),
            format!("已切换到 {} 模式", option.title)
        );
        assert_eq!(
            change_session_mode(&ModeBackend(Err("failed".to_owned())), &id, option),
            "failed"
        );
        assert_eq!(
            submit_mode_selection(&ModeBackend(Ok(())), &id, usize::MAX),
            format!(
                "已切换到 {} 模式",
                crate::view::MODE_OPTIONS.last().unwrap().title
            )
        );
    }

    #[test]
    fn mode_input_closes_on_submit_even_without_active_session() {
        let mut menu = Some(open_mode_menu(None));
        let backend = ModeBackend(Err("failed".to_owned()));
        assert_eq!(
            ModeInput::Submit(None).apply(&mut menu, &backend, None),
            None
        );
        assert!(menu.is_none());
        let session = SessionId::generate();
        assert_eq!(
            ModeInput::Submit(Some(usize::MAX))
                .apply(&mut menu, &backend, Some(&session))
                .as_deref(),
            Some("failed")
        );
        assert!(menu.is_none());
    }

    #[test]
    fn mode_dispatch_owns_top_modal_gate_and_status_commit() {
        let session = SessionId::generate();
        let backend = ModeBackend(Err("failed".to_owned()));
        let mut menu = Some(open_mode_menu(None));
        let mut status = "stable".to_owned();
        assert!(!ModeInput::Submit(Some(0)).dispatch(
            None,
            &mut menu,
            &backend,
            Some(&session),
            &mut status,
        ));
        assert_eq!(status, "stable");
        assert!(ModeInput::Submit(Some(0)).dispatch(
            Some(crate::dialogs::DialogId::Mode),
            &mut menu,
            &backend,
            Some(&session),
            &mut status,
        ));
        assert_eq!(status, "failed");
        assert!(menu.is_none());
    }

    #[test]
    fn session_navigation_clamps_empty_and_nonempty_lists() {
        let empty: [SessionSummary; 0] = [];
        let one = [summary(SessionId::generate())];
        let three = [
            summary(SessionId::generate()),
            summary(SessionId::generate()),
            summary(SessionId::generate()),
        ];
        assert_eq!(move_visible_session_index(&empty, 4, false), 0);
        assert_eq!(move_visible_session_index(&empty, 4, true), 0);
        assert_eq!(move_visible_session_index(&one, 0, false), 0);
        assert_eq!(move_visible_session_index(&one, 0, true), 0);
        assert_eq!(move_visible_session_index(&three, 0, false), 0);
        assert_eq!(move_visible_session_index(&three, 0, true), 1);
        assert_eq!(move_visible_session_index(&three, 2, true), 2);
        assert_eq!(move_visible_session_index(&three, 9, false), 1);
        assert_eq!(visible_session_index(2, 3), Some(2));
        assert_eq!(visible_session_index(3, 3), None);
        assert_eq!(visible_session_index(0, 0), None);
    }

    #[test]
    fn session_navigation_action_owns_key_aliases_and_input_gates() {
        use crossterm::event::KeyCode;

        let sessions = [
            summary(SessionId::generate()),
            summary(SessionId::generate()),
            summary(SessionId::generate()),
        ];
        let dispatch = |key, modal_open, input_empty, git_open| {
            let mut selected = 1;
            let mut projection = None;
            dispatch_session_navigation_key(
                key,
                modal_open,
                input_empty,
                git_open,
                &sessions,
                &mut selected,
                &mut projection,
            )
            .then_some(selected)
        };
        assert_eq!(dispatch(KeyCode::Left, false, true, false), Some(0));
        assert_eq!(dispatch(KeyCode::Char(']'), false, true, false), Some(2));
        assert_eq!(dispatch(KeyCode::Char('['), false, true, false), Some(0));
        assert_eq!(dispatch(KeyCode::Right, true, true, false), None);
        assert_eq!(dispatch(KeyCode::Right, false, false, false), None);
        assert_eq!(dispatch(KeyCode::Right, false, true, true), None);
        assert_eq!(dispatch(KeyCode::Up, false, true, false), None);
    }

    #[test]
    fn session_navigation_dispatch_commits_selection_and_invalidates_cache() {
        use crossterm::event::KeyCode;

        let sessions = [
            summary(SessionId::generate()),
            summary(SessionId::generate()),
            summary(SessionId::generate()),
        ];
        let mut selected = 1;
        let mut projection = Some((
            SessionId::generate(),
            blora_session::SessionProjection::new(),
        ));
        assert!(dispatch_session_navigation_key(
            KeyCode::Right,
            false,
            true,
            false,
            &sessions,
            &mut selected,
            &mut projection,
        ));
        assert_eq!(selected, 2);
        assert!(projection.is_none());

        let cache = Some((
            SessionId::generate(),
            blora_session::SessionProjection::new(),
        ));
        projection = cache;
        assert!(!dispatch_session_navigation_key(
            KeyCode::Left,
            true,
            true,
            false,
            &sessions,
            &mut selected,
            &mut projection,
        ));
        assert_eq!(selected, 2);
        assert!(projection.is_some());
    }

    #[test]
    fn visible_selection_commit_invalidates_projection_only_for_valid_rows() {
        let mut selected = 1;
        let mut projection = Some((
            SessionId::generate(),
            blora_session::SessionProjection::new(),
        ));
        assert!(!commit_visible_session_selection(
            3,
            3,
            &mut selected,
            &mut projection
        ));
        assert_eq!(selected, 1);
        assert!(projection.is_some());

        assert!(commit_visible_session_selection(
            2,
            3,
            &mut selected,
            &mut projection
        ));
        assert_eq!(selected, 2);
        assert!(projection.is_none());
    }

    #[test]
    fn keyboard_and_mouse_session_moves_share_selection_commit_and_cache_invalidation() {
        let sessions = [
            summary(SessionId::generate()),
            summary(SessionId::generate()),
            summary(SessionId::generate()),
        ];
        let mut selected = 1;
        let mut cached = Some((
            SessionId::generate(),
            blora_session::SessionProjection::new(),
        ));
        assert!(move_visible_session_selection(
            &mut selected,
            &sessions,
            true,
            &mut cached,
        ));
        assert_eq!(selected, 2);
        assert!(cached.is_none());

        cached = Some((
            SessionId::generate(),
            blora_session::SessionProjection::new(),
        ));
        assert!(move_visible_session_selection(
            &mut selected,
            &sessions,
            true,
            &mut cached,
        ));
        assert_eq!(selected, 2);
        assert!(cached.is_none());

        assert!(!move_visible_session_selection(
            &mut selected,
            &[],
            false,
            &mut cached,
        ));
        assert_eq!(selected, 2);
    }

    #[test]
    fn pointer_session_navigation_aliases_share_owner_commit() {
        let sessions = [
            summary(SessionId::generate()),
            summary(SessionId::generate()),
            summary(SessionId::generate()),
        ];
        let mut selected = 1;
        let mut cached = Some((
            SessionId::generate(),
            blora_session::SessionProjection::new(),
        ));
        assert_eq!(
            pointer_session_navigation(Some(&crate::view::Hit::PrevSession)),
            Some(false)
        );
        assert!(dispatch_pointer_session_navigation(
            Some(&crate::view::Hit::PrevSession),
            &mut selected,
            &sessions,
            &mut cached,
        ));
        assert_eq!(selected, 0);
        assert!(cached.is_none());
        assert!(dispatch_pointer_session_navigation(
            Some(&crate::view::Hit::Hint(
                crate::view::HintAction::SessionNext
            )),
            &mut selected,
            &sessions,
            &mut cached,
        ));
        assert_eq!(selected, 1);
        assert!(!dispatch_pointer_session_navigation(
            Some(&crate::view::Hit::Composer),
            &mut selected,
            &sessions,
            &mut cached,
        ));
    }

    #[test]
    fn session_navigation_skips_hidden_child_sessions() {
        use crossterm::event::KeyCode;

        let parent = SessionId::generate();
        let mut sessions = vec![
            summary(parent.clone()),
            summary(SessionId::generate()),
            summary(SessionId::generate()),
            summary(SessionId::generate()),
        ];
        sessions[1].parent_session_id = Some(parent.clone());
        sessions[1].title = Some("[recap] daemon summary".to_owned());
        sessions[2].parent_session_id = Some(parent);
        sessions[2].title = Some("subagent:worker".to_owned());

        let mut selected = 0;
        let mut projection = None;
        assert!(dispatch_session_navigation_key(
            KeyCode::Right,
            false,
            true,
            false,
            &sessions,
            &mut selected,
            &mut projection,
        ));
        assert_eq!(selected, 3);

        assert!(move_visible_session_selection(
            &mut selected,
            &sessions,
            false,
            &mut projection,
        ));
        assert_eq!(selected, 0);
    }

    #[test]
    fn routing_overrides_sync_only_when_session_identity_changes() {
        let first = SessionId::generate();
        let second = SessionId::generate();
        let mut projection = blora_session::SessionProjection::new();
        projection.provider = Some("provider-a".to_owned());
        projection.model = Some("model-a".to_owned());
        let mut previous = Some(first.clone());
        let mut provider = "local-provider".to_owned();
        let mut model = "local-model".to_owned();

        assert!(!sync_session_routing_overrides(
            &mut previous,
            Some(&first),
            Some(&projection),
            &mut provider,
            &mut model,
        ));
        assert_eq!(provider, "local-provider");
        assert_eq!(model, "local-model");

        assert!(sync_session_routing_overrides(
            &mut previous,
            Some(&second),
            Some(&projection),
            &mut provider,
            &mut model,
        ));
        assert_eq!(provider, "provider-a");
        assert_eq!(model, "model-a");

        assert!(sync_session_routing_overrides(
            &mut previous,
            None,
            None,
            &mut provider,
            &mut model,
        ));
        assert_eq!(provider, "provider-a");
        assert_eq!(model, "model-a");
    }

    #[test]
    fn unrouted_new_session_keeps_the_selected_provider_and_model() {
        let first = SessionId::generate();
        let second = SessionId::generate();
        let mut previous = Some(first);
        let mut provider = "crewrouter".to_owned();
        let mut model = "model-from-menu".to_owned();

        assert!(sync_session_routing_overrides(
            &mut previous,
            Some(&second),
            Some(&blora_session::SessionProjection::new()),
            &mut provider,
            &mut model,
        ));
        assert_eq!(provider, "crewrouter");
        assert_eq!(model, "model-from-menu");
    }

    #[test]
    fn workspace_default_applies_only_to_routeless_native_sessions() {
        let selected = SessionId::generate();
        let other = SessionId::generate();
        let empty = blora_session::SessionProjection::new();
        let mut provider = "current-provider".to_owned();
        let mut model = "current-model".to_owned();

        // Projection not aligned with the selection: wait for it.
        assert_eq!(
            apply_workspace_default(
                Some(&selected),
                Some(&(other.clone(), empty.clone())),
                Some(("crewrouter", "model-a")),
                &mut provider,
                &mut model,
            ),
            WorkspaceDefaultApply::NotReady
        );
        assert_eq!(provider, "current-provider");
        assert_eq!(model, "current-model");
        assert_eq!(
            apply_workspace_default(
                None,
                None,
                Some(("crewrouter", "model-a")),
                &mut provider,
                &mut model
            ),
            WorkspaceDefaultApply::NotReady
        );

        // Routeless native session receives the workspace default.
        assert_eq!(
            apply_workspace_default(
                Some(&selected),
                Some(&(selected.clone(), empty.clone())),
                Some(("crewrouter", "model-a")),
                &mut provider,
                &mut model,
            ),
            WorkspaceDefaultApply::Applied
        );
        assert_eq!(provider, "crewrouter");
        assert_eq!(model, "model-a");

        // A session with its own routing keeps it.
        let mut routed = blora_session::SessionProjection::new();
        routed.provider = Some("blora".to_owned());
        routed.model = Some("blora".to_owned());
        let mut keep_provider = "keep".to_owned();
        let mut keep_model = "keep-model".to_owned();
        assert_eq!(
            apply_workspace_default(
                Some(&selected),
                Some(&(selected.clone(), routed)),
                Some(("crewrouter", "model-a")),
                &mut keep_provider,
                &mut keep_model,
            ),
            WorkspaceDefaultApply::SessionOwnsRouting
        );
        assert_eq!(keep_provider, "keep");
        assert_eq!(keep_model, "keep-model");

        // A provider with an empty model (failed run) is not routing.
        let mut polluted = blora_session::SessionProjection::new();
        polluted.provider = Some("openai".to_owned());
        polluted.model = Some(String::new());
        let mut polluted_provider = "current-provider".to_owned();
        let mut polluted_model = "current-model".to_owned();
        assert_eq!(
            apply_workspace_default(
                Some(&selected),
                Some(&(selected.clone(), polluted)),
                Some(("crewrouter", "model-a")),
                &mut polluted_provider,
                &mut polluted_model,
            ),
            WorkspaceDefaultApply::Applied
        );
        assert_eq!(polluted_provider, "crewrouter");

        // External harnesses own their model configuration.
        let mut external = blora_session::SessionProjection::new();
        external.harness = blora_types::HarnessKind::ClaudeCode;
        assert_eq!(
            apply_workspace_default(
                Some(&selected),
                Some(&(selected.clone(), external)),
                Some(("crewrouter", "model-a")),
                &mut provider,
                &mut model,
            ),
            WorkspaceDefaultApply::ExternalHarness
        );

        // No default (or a blank one) leaves the current choice.
        let mut blank_provider = "still".to_owned();
        let mut blank_model = "still-model".to_owned();
        assert_eq!(
            apply_workspace_default(
                Some(&selected),
                Some(&(selected.clone(), empty.clone())),
                None,
                &mut blank_provider,
                &mut blank_model,
            ),
            WorkspaceDefaultApply::NoDefault
        );
        assert_eq!(
            apply_workspace_default(
                Some(&selected),
                Some(&(selected.clone(), empty)),
                Some((" ", "model-a")),
                &mut blank_provider,
                &mut blank_model,
            ),
            WorkspaceDefaultApply::NoDefault
        );
        assert_eq!(blank_provider, "still");
        assert_eq!(blank_model, "still-model");
    }

    #[test]
    fn selected_session_frame_keeps_overrides_without_runtime_projection() {
        let selected = SessionId::generate();
        let cached_id = SessionId::generate();
        let mut cached = Some((cached_id, blora_session::SessionProjection::new()));
        let mut previous_routing_session = None;
        let mut provider = "provider-from-old-session".to_owned();
        let mut model = "model-from-old-session".to_owned();

        sync_selected_session_frame(
            None,
            Some(&selected),
            &mut cached,
            &mut previous_routing_session,
            &mut provider,
            &mut model,
        );

        assert!(cached.is_none());
        assert_eq!(previous_routing_session, Some(selected));
        assert_eq!(provider, "provider-from-old-session");
        assert_eq!(model, "model-from-old-session");
    }

    #[test]
    fn selected_session_frame_preserves_matching_daemon_projection() {
        let selected = SessionId::generate();
        let mut projection = blora_session::SessionProjection::new();
        projection.last_sequence = 42;
        let mut cached = Some((selected.clone(), projection));
        refresh_selected_projection(None, Some(&selected), &mut cached);
        assert_eq!(cached.as_ref().unwrap().1.last_sequence, 42);
        refresh_selected_projection(None, None, &mut cached);
        assert!(cached.is_none());
    }

    #[test]
    fn refresh_preserves_selected_identity_then_clamps_removed_or_empty_selection() {
        let first = SessionId::generate();
        let selected_id = SessionId::generate();
        let last = SessionId::generate();
        let mut sessions = vec![
            summary(first),
            summary(selected_id.clone()),
            summary(last.clone()),
        ];
        let mut index = 1;
        apply_session_refresh(
            &mut sessions,
            &mut index,
            vec![summary(last.clone()), summary(selected_id.clone())],
        );
        assert_eq!(sessions[index].id, selected_id);
        assert_eq!(index, 1);

        apply_session_refresh(&mut sessions, &mut index, vec![summary(last)]);
        assert_eq!(index, 0);
        apply_session_refresh(&mut sessions, &mut index, Vec::new());
        assert_eq!(index, 0);
    }
    use chrono::Utc;

    fn summary(id: SessionId) -> SessionSummary {
        SessionSummary {
            id,
            parent_session_id: None,
            title: None,
            workspace_path: String::new(),
            mode: Mode::Code,
            status: SessionStatus::Active,
            updated_at: Utc::now(),
            last_sequence: 0,
            latest_run_status: None,
            has_user_input: true,
        }
    }

    #[test]
    fn initial_session_index_skips_hidden_children_and_archived_rows() {
        let parent = SessionId::generate();
        let mut archived = summary(SessionId::generate());
        archived.status = SessionStatus::Archived;
        let mut recap = summary(SessionId::generate());
        recap.parent_session_id = Some(parent.clone());
        recap.title = Some("[recap] latest".to_owned());
        let mut worker = summary(SessionId::generate());
        worker.parent_session_id = Some(parent.clone());
        worker.title = Some("subagent:worker".to_owned());
        let visible = summary(SessionId::generate());
        let sessions = [archived, recap, worker, visible.clone()];
        assert_eq!(initial_session_index(&sessions), 3);
        assert_eq!(initial_session_index(&sessions[..3]), 0);
        assert_eq!(initial_session_index(&[]), 0);
    }

    #[test]
    fn created_session_selection_keeps_existing_index_when_refresh_misses_it() {
        let first = SessionId::generate();
        let second = SessionId::generate();
        let sessions = [summary(first), summary(second.clone())];
        let mut index = 0;
        select_created_session(&sessions, &mut index, &second);
        assert_eq!(index, 1);

        let missing = SessionId::generate();
        select_created_session(&sessions, &mut index, &missing);
        assert_eq!(index, 1);
    }

    #[test]
    fn create_and_select_transaction_refreshes_and_selects_created_session() {
        let store = blora_storage::SqliteStore::open_in_memory().unwrap();
        let runtime = Runtime::new(store);
        let backend: &dyn SessionPickerBackend = &runtime;
        let mut sessions = Vec::new();
        let mut index = 0;
        let result = create_and_select_session(
            &runtime,
            backend,
            Path::new("/workspace"),
            Mode::Code,
            Some("created"),
            &mut sessions,
            &mut index,
        );
        let CreateAndSelectResult::Created(id) = result else {
            panic!("expected successful creation");
        };
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[index].id, id);
        assert_eq!(sessions[index].title.as_deref(), Some("created"));
    }

    #[test]
    fn session_change_invalidates_only_session_scoped_business_state_once() {
        let current = SessionId::generate();
        let next = SessionId::generate();
        let mut previous = Some(current.clone());
        let mut git = Some(crate::view::GitDialog::new(crate::view::GitStatusInfo {
            branch: "main".to_owned(),
            added: 0,
            removed: 0,
            ahead: 0,
            behind: 0,
            stashes: 0,
            clean: true,
            raw: String::new(),
            files: None,
            diff: String::new(),
            log: String::new(),
        }));
        let mut tool = Some(crate::view::ToolDialog::new(Vec::new()));
        let mut detail = None;
        let mut context = None;
        let mut harness = None;
        let mut question = None;
        let mut click = crate::git_dialog::FileClickState::default();
        assert!(!click.record_click("file.rs", std::time::Instant::now()));
        let mut diff = crate::git_dialog::DiffCoordinator::default();
        let old_diff = diff.begin("/workspace".into(), "file.rs".into(), "fingerprint".into());
        let old_message = diff.next_message();
        let old_sync = diff.next_sync();

        assert!(!reset_session_scoped_state(
            &mut previous,
            Some(&current),
            &mut git,
            &mut tool,
            &mut detail,
            &mut context,
            &mut harness,
            &mut question,
            &mut click,
            &mut diff,
        ));
        assert!(git.is_some());

        assert!(reset_session_scoped_state(
            &mut previous,
            Some(&next),
            &mut git,
            &mut tool,
            &mut detail,
            &mut context,
            &mut harness,
            &mut question,
            &mut click,
            &mut diff,
        ));
        assert_eq!(previous, Some(next));
        assert!(git.is_none());
        assert!(tool.is_none());
        assert!(detail.is_none());
        assert!(context.is_none());
        assert!(harness.is_none());
        assert!(question.is_none());
        assert!(!click.record_click("file.rs", std::time::Instant::now()));
        assert_ne!(diff.generation(), old_diff);
        assert_ne!(diff.next_message(), old_message);
        assert_ne!(diff.next_sync(), old_sync);
    }

    #[test]
    fn session_dialog_reset_commits_stack_and_visual_cleanup_with_business_state() {
        use crate::dialogs::DialogId::{Git, Settings, Tool};

        let current = SessionId::generate();
        let next = SessionId::generate();
        let mut previous = Some(current);
        let mut stack = crate::dialogs::DialogStack::default();
        stack.sync(&[Settings, Git, Tool]);
        let mut live = vec![Settings, Git, Tool];
        let mut visuals = crate::dialogs::DialogVisuals::default();
        visuals.sync(&live, std::time::Instant::now());
        let mut git = Some(crate::view::GitDialog::new(crate::view::GitStatusInfo {
            branch: "main".to_owned(),
            added: 0,
            removed: 0,
            ahead: 0,
            behind: 0,
            stashes: 0,
            clean: true,
            raw: String::new(),
            files: None,
            diff: String::new(),
            log: String::new(),
        }));
        let mut tool = Some(crate::view::ToolDialog::new(Vec::new()));
        let mut detail = None;
        let mut context = None;
        let mut harness = None;
        let mut question = None;
        let mut click = crate::git_dialog::FileClickState::default();
        let mut diff = crate::git_dialog::DiffCoordinator::default();

        assert!(reset_session_scoped_dialogs(
            &mut previous,
            Some(&next),
            &mut git,
            &mut tool,
            &mut detail,
            &mut context,
            &mut harness,
            &mut question,
            &mut click,
            &mut diff,
            &mut live,
            &mut stack,
            &mut visuals,
        ));
        assert_eq!(stack.as_slice(), &[Settings]);
        assert!(visuals.layers.is_empty());
        assert_eq!(live, vec![Settings]);
        assert!(git.is_none());
        assert!(tool.is_none());
        assert!(!reset_session_scoped_dialogs(
            &mut previous,
            Some(&next),
            &mut git,
            &mut tool,
            &mut detail,
            &mut context,
            &mut harness,
            &mut question,
            &mut click,
            &mut diff,
            &mut live,
            &mut stack,
            &mut visuals,
        ));
        assert_eq!(stack.as_slice(), &[Settings]);
    }

    #[test]
    fn projection_routing_syncs_when_session_gains_or_changes_routing() {
        let first = SessionId::generate();
        let mut projection = blora_session::SessionProjection::new();
        projection.provider = Some("crewrouter".to_owned());
        projection.model = Some("gpt-5".to_owned());
        let mut applied = None;
        let mut provider = "old-provider".to_owned();
        let mut model = "old-model".to_owned();

        // The first frame with a routed projection applies it.
        assert!(sync_projection_routing(
            Some(&first),
            Some(&projection),
            &mut applied,
            &mut provider,
            &mut model,
        ));
        assert_eq!(provider, "crewrouter");
        assert_eq!(model, "gpt-5");

        // Repeating the same routing is a no-op.
        assert!(!sync_projection_routing(
            Some(&first),
            Some(&projection),
            &mut applied,
            &mut provider,
            &mut model,
        ));

        // A later routing change on the same session is applied as well.
        projection.model = Some("anthropic/claude-sonnet-4".to_owned());
        assert!(sync_projection_routing(
            Some(&first),
            Some(&projection),
            &mut applied,
            &mut provider,
            &mut model,
        ));
        assert_eq!(model, "anthropic/claude-sonnet-4");
    }

    #[test]
    fn initialize_sessions_applies_new_session_defaults_to_created_and_restored_empty_sessions() {
        let store = blora_storage::SqliteStore::open_in_memory().unwrap();
        let runtime = Runtime::new(store);
        let workspace = tempfile::tempdir().unwrap();
        runtime
            .save_new_session_defaults(&blora_storage::NewSessionDefaults {
                mode: "work".to_owned(),
                permission_mode: "acceptEdits".to_owned(),
                provider: "crewrouter".to_owned(),
                model: "gpt-5".to_owned(),
            })
            .unwrap();

        // Fresh start with no sessions creates an empty session that already
        // carries the configured defaults.
        let backend: &dyn SessionPickerBackend = &runtime;
        let (sessions, _) = initialize_sessions(backend, Some(&runtime), workspace.path()).unwrap();
        assert_eq!(sessions.len(), 1);
        let created = &sessions[0];
        assert_eq!(created.mode, Mode::Work);
        let projection = runtime.show_session(&created.id).unwrap();
        assert_eq!(projection.provider.as_deref(), Some("crewrouter"));
        assert_eq!(projection.model.as_deref(), Some("gpt-5"));
        assert_eq!(
            runtime.session_permission_setting(&created.id).unwrap(),
            Some(PermissionMode::AutoEdit)
        );

        // A restored session that was never used also gets the defaults.
        runtime
            .save_new_session_defaults(&blora_storage::NewSessionDefaults {
                mode: "agent".to_owned(),
                permission_mode: "plan".to_owned(),
                provider: "openai".to_owned(),
                model: "gpt-4o".to_owned(),
            })
            .unwrap();
        let (sessions, _) = initialize_sessions(backend, Some(&runtime), workspace.path()).unwrap();
        let restored = runtime.show_session(&sessions[0].id).unwrap();
        assert_eq!(sessions[0].mode, Mode::Agent);
        assert_eq!(restored.provider.as_deref(), Some("openai"));
        assert_eq!(restored.model.as_deref(), Some("gpt-4o"));
        assert_eq!(
            runtime.session_permission_setting(&sessions[0].id).unwrap(),
            Some(PermissionMode::Plan)
        );
    }
}
