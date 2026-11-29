use std::path::Path;

use blora_runtime::Runtime;
use blora_storage::{CreateSession, SessionSummary};
use blora_types::{Mode, Result, SessionId};

use crate::session_picker::SessionPickerBackend;

pub(crate) fn refresh_sessions_from<B: SessionPickerBackend + ?Sized>(
    backend: &B,
    sessions: &mut Vec<SessionSummary>,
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

#[cfg(test)]
mod tests {
    use super::*;
    use blora_types::SessionStatus;
    use chrono::Utc;

    fn summary(id: SessionId) -> SessionSummary {
        SessionSummary {
            id,
            title: None,
            workspace_path: String::new(),
            mode: Mode::Code,
            status: SessionStatus::Active,
            updated_at: Utc::now(),
            last_sequence: 0,
            latest_run_status: None,
        }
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
}
