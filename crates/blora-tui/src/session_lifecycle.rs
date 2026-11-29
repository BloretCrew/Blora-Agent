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
