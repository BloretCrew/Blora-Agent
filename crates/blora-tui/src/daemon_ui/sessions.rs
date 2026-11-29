use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ViewerSessionRow {
    pub(super) id: String,
    pub(super) title: Option<String>,
    pub(super) status: Option<String>,
    pub(super) run_status: Option<String>,
    pub(super) last_sequence: u64,
    pub(super) preview: Option<String>,
    pub(super) search_context: Option<String>,
}

impl ViewerSessionRow {
    fn from_search_hit(hit: blora_storage::SearchMatch) -> Self {
        Self {
            id: hit.session_id,
            title: hit.title,
            status: None,
            run_status: None,
            last_sequence: 0,
            preview: None,
            search_context: Some(format!("{}: {}", hit.kind, hit.snippet)),
        }
    }

    pub(super) fn displayed_status(&self) -> &str {
        if self.status.as_deref() == Some("archived") {
            "archived"
        } else if self.status.is_none() {
            "搜索命中"
        } else {
            self.run_status.as_deref().unwrap_or("idle")
        }
    }

    pub(super) fn displayed_preview(&self) -> &str {
        self.search_context
            .as_deref()
            .or(self.preview.as_deref())
            .unwrap_or("")
    }
}

pub(super) fn search_rows(hits: Vec<blora_storage::SearchMatch>) -> Vec<ViewerSessionRow> {
    hits.into_iter()
        .map(ViewerSessionRow::from_search_hit)
        .collect()
}

pub(super) fn hydrate_previews(client: &DaemonClient, sessions: &mut [ViewerSessionRow]) {
    let ids = sessions
        .iter()
        .filter_map(|session| blora_types::SessionId::parse(&session.id).ok())
        .take(50)
        .collect::<Vec<_>>();
    if let Ok(previews) =
        crate::session_picker::SessionPickerBackend::session_message_previews(client, &ids)
    {
        for (id, sequence, preview) in previews {
            if let Some(session) = sessions
                .iter_mut()
                .find(|session| session.id == id.as_str())
            {
                session.preview = preview;
                session.last_sequence = sequence;
            }
        }
    }
}

pub(super) fn list_sessions(client: &DaemonClient) -> Result<Vec<ViewerSessionRow>, String> {
    crate::session_picker::SessionPickerBackend::session_summaries(client).map(|sessions| {
        sessions
            .into_iter()
            .map(|summary| ViewerSessionRow {
                id: summary.id.to_string(),
                title: summary.title,
                status: Some(summary.status.as_str().to_owned()),
                run_status: summary.latest_run_status,
                last_sequence: summary.last_sequence,
                preview: None,
                search_context: None,
            })
            .collect()
    })
}

pub(super) fn created_session_index(
    sessions: &[ViewerSessionRow],
    created_id: &str,
) -> Option<usize> {
    sessions.iter().position(|session| session.id == created_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_session_rows_preserve_lifecycle_preview_and_search_context() {
        let mut row = ViewerSessionRow {
            id: "ses_typed".to_owned(),
            title: Some("typed session".to_owned()),
            status: Some("archived".to_owned()),
            run_status: Some("running".to_owned()),
            last_sequence: 12,
            preview: None,
            search_context: None,
        };
        assert_eq!(row.displayed_status(), "archived");
        row.status = Some("active".to_owned());
        assert_eq!(row.displayed_status(), "running");
        row.run_status = Some("completed".to_owned());
        row.preview = Some("last assistant preview".to_owned());
        assert_eq!(row.displayed_preview(), "last assistant preview");
        row.status = Some("active".to_owned());
        assert_eq!(row.displayed_status(), "completed");

        let rows = search_rows(vec![blora_storage::SearchMatch {
            session_id: "ses_search".to_owned(),
            title: Some("matched session".to_owned()),
            kind: "user".to_owned(),
            at: "2026-11-26T01:00:00Z".to_owned(),
            snippet: "matching text".to_owned(),
        }]);
        let [row] = rows.as_slice() else {
            panic!("one search hit produces one typed row");
        };
        assert_eq!(row.id, "ses_search");
        assert_eq!(row.displayed_status(), "搜索命中");
        assert_eq!(row.displayed_preview(), "user: matching text");
    }

    #[test]
    fn created_session_selection_never_falls_back_to_an_unrelated_session() {
        let sessions = vec![
            ViewerSessionRow {
                id: "ses_old".to_owned(),
                title: None,
                status: Some("active".to_owned()),
                run_status: None,
                last_sequence: 0,
                preview: None,
                search_context: None,
            },
            ViewerSessionRow {
                id: "ses_created".to_owned(),
                title: None,
                status: Some("active".to_owned()),
                run_status: None,
                last_sequence: 0,
                preview: None,
                search_context: None,
            },
        ];
        assert_eq!(created_session_index(&sessions, "ses_created"), Some(1));
        assert_eq!(created_session_index(&sessions, "ses_missing"), None);
    }
}
