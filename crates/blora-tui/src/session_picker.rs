// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use blora_storage::SessionSummary;
use blora_types::SessionId;

#[derive(Clone, Debug)]
pub struct PickerRow {
    pub id: SessionId,
    pub content: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SessionPicker {
    pub fullscreen: bool,
    pub minimized: bool,
    pub selected: usize,
    pub query: String,
    pub searching: bool,
    pub error: Option<String>,
    pub rows: Vec<PickerRow>,
    pub previews: HashMap<String, (u64, String)>,
    pub scroll: Cell<usize>,
    pub generation: u64,
    pub pending_at: Option<Instant>,
    content: Vec<PickerRow>,
    preview_requested: HashMap<String, u64>,
    search_requested: bool,
    preview_retry_at: Option<Instant>,
}

impl SessionPicker {
    pub fn new(sessions: &[SessionSummary], current: Option<&SessionId>, generation: u64) -> Self {
        let mut picker = Self {
            fullscreen: false,
            minimized: false,
            selected: 0,
            query: String::new(),
            searching: false,
            error: None,
            rows: Vec::new(),
            previews: HashMap::new(),
            scroll: Cell::new(0),
            generation,
            pending_at: None,
            content: Vec::new(),
            preview_requested: HashMap::new(),
            search_requested: false,
            preview_retry_at: None,
        };
        picker.refresh(sessions);
        picker.selected = current
            .and_then(|id| picker.rows.iter().position(|row| &row.id == id))
            .unwrap_or(0);
        picker
    }

    pub fn edit(&mut self, sessions: &[SessionSummary], generation: u64) {
        self.generation = generation;
        self.content.clear();
        self.search_requested = false;
        self.preview_requested.clear();
        self.selected = 0;
        self.scroll.set(0);
        self.error = None;
        self.searching = !self.query.trim().is_empty();
        self.pending_at = self
            .searching
            .then(|| Instant::now() + Duration::from_millis(150));
        self.rows.clear();
        self.refresh(sessions);
    }

    pub fn refresh(&mut self, sessions: &[SessionSummary]) {
        self.preview_requested.retain(|id, sequence| {
            sessions
                .iter()
                .any(|session| session.id.as_str() == id && session.last_sequence == *sequence)
        });
        let selected = self
            .rows
            .get(self.selected)
            .map(|row| (row.id.clone(), row.content.is_some()));
        let needle = self.query.trim().to_lowercase();
        self.rows = sessions
            .iter()
            .filter(|session| {
                let project = std::path::Path::new(&session.workspace_path)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy();
                needle.is_empty()
                    || format!(
                        "{} {} {}",
                        session.id,
                        session.title.as_deref().unwrap_or(""),
                        project
                    )
                    .to_lowercase()
                    .contains(&needle)
            })
            .map(|session| PickerRow {
                id: session.id.clone(),
                content: None,
            })
            .collect();
        let visible: HashSet<_> = sessions.iter().map(|session| &session.id).collect();
        self.rows.extend(
            self.content
                .iter()
                .filter(|row| visible.contains(&row.id))
                .cloned(),
        );
        self.selected = selected
            .and_then(|(id, content)| {
                self.rows
                    .iter()
                    .position(|row| row.id == id && row.content.is_some() == content)
            })
            .unwrap_or(self.selected)
            .min(self.rows.len().saturating_sub(1));
    }

    pub fn batch(
        &mut self,
        generation: u64,
        hits: Vec<blora_storage::SearchMatch>,
        sessions: &[SessionSummary],
    ) {
        if generation != self.generation {
            return;
        }
        for hit in hits {
            if self
                .content
                .iter()
                .any(|row| row.id.as_str() == hit.session_id)
            {
                continue;
            }
            if let Some(session) = sessions
                .iter()
                .find(|session| session.id.as_str() == hit.session_id)
            {
                self.content.push(PickerRow {
                    id: session.id.clone(),
                    content: Some(hit.snippet),
                });
            }
        }
        self.refresh(sessions);
    }

    pub fn ready(&self) -> bool {
        if self.preview_retry_at.is_some_and(|at| Instant::now() < at) && !self.searching {
            return false;
        }
        !self.minimized
            && ((!self.search_requested && self.pending_at.is_some_and(|at| Instant::now() >= at))
                || self
                    .rows
                    .iter()
                    .skip(self.selected.saturating_sub(8))
                    .take(24)
                    .any(|row| !self.preview_requested.contains_key(row.id.as_str())))
    }

    pub fn request(&mut self, sessions: &[SessionSummary]) -> Request {
        let query =
            if !self.search_requested && self.pending_at.is_some_and(|at| Instant::now() >= at) {
                self.search_requested = true;
                Some(self.query.clone())
            } else {
                None
            };
        let ids = self
            .rows
            .iter()
            .skip(self.selected.saturating_sub(8))
            .take(24)
            .filter_map(|row| {
                let session = sessions.iter().find(|session| session.id == row.id)?;
                if self.preview_requested.get(row.id.as_str()) == Some(&session.last_sequence) {
                    return None;
                }
                self.preview_requested
                    .insert(row.id.to_string(), session.last_sequence);
                Some(row.id.clone())
            })
            .collect();
        Request {
            generation: self.generation,
            query,
            ids,
        }
    }

    pub fn apply(&mut self, update: Update, sessions: &[SessionSummary]) {
        match update {
            Update::Batch(generation, hits) => self.batch(generation, hits, sessions),
            Update::Finished(generation, error) if generation == self.generation => {
                self.searching = false;
                self.error = error;
            }
            Update::Previews(generation, rows) if generation == self.generation => {
                for (id, sequence, preview) in rows {
                    self.previews
                        .insert(id.to_string(), (sequence, preview.unwrap_or_default()));
                }
            }
            Update::PreviewFailed(generation, ids) if generation == self.generation => {
                for id in ids {
                    self.preview_requested.remove(id.as_str());
                }
                self.preview_retry_at = Some(Instant::now() + Duration::from_secs(2));
            }
            _ => {}
        }
    }

    pub fn move_selection(&mut self, down: bool) {
        self.selected = if down {
            (self.selected + 1).min(self.rows.len().saturating_sub(1))
        } else {
            self.selected.saturating_sub(1)
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blora_storage::{CreateSession, SqliteStore};
    use blora_types::Mode;

    #[test]
    fn runtime_picker_session_backend_returns_runtime_owned_rows() {
        let store = SqliteStore::open_in_memory().unwrap();
        let session_id = store
            .create_session(CreateSession {
                title: Some("runtime-row".to_owned()),
                workspace_path: "/runtime/workspace".to_owned(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let runtime = blora_runtime::Runtime::new(store);
        let rows = SessionPickerBackend::session_summaries(&runtime).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, session_id);
        assert_eq!(rows[0].workspace_path, "/runtime/workspace");
    }

    #[test]
    fn daemon_picker_session_backend_decodes_all_rows_or_fails_as_a_whole() {
        use std::io::Write;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for body in [
                r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist"]}"#,
                r#"[{"id":"ses_picker","title":"picker","workspace_path":"/workspace/picker","mode":"code","status":"active","updated_at":"2026-11-26T01:00:00Z","last_sequence":9,"run_status":"running"}]"#,
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_picker_http_request(&mut stream);
                if request.starts_with("GET /api/sessions ") {
                    assert!(
                        request
                            .to_ascii_lowercase()
                            .contains("authorization: bearer picker-token")
                    );
                }
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let daemon = blora_tui_daemon_client_fixture(endpoint);
        let rows = SessionPickerBackend::session_summaries(&daemon).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id.as_str(), "ses_picker");
        assert_eq!(rows[0].workspace_path, "/workspace/picker");
        assert_eq!(rows[0].mode, blora_types::Mode::Code);
        assert_eq!(rows[0].status, blora_types::SessionStatus::Active);
        assert_eq!(rows[0].last_sequence, 9);
        assert_eq!(rows[0].latest_run_status.as_deref(), Some("running"));
        server.join().unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for body in [
                r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist"]}"#,
                r#"[{"id":"ses_picker","title":"picker","workspace_path":"/workspace/picker","mode":"future_mode","status":"active","updated_at":"2026-11-26T01:00:00Z","last_sequence":9}]"#,
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let _request = read_picker_http_request(&mut stream);
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let daemon = blora_tui_daemon_client_fixture(endpoint);
        assert!(SessionPickerBackend::session_summaries(&daemon).is_err());
        server.join().unwrap();
    }

    fn blora_tui_daemon_client_fixture(
        endpoint: std::net::SocketAddr,
    ) -> crate::daemon_client::DaemonClient {
        crate::daemon_client::DaemonClient::connect_with_token(
            endpoint,
            Some("picker-token".to_owned()),
        )
        .unwrap()
    }

    fn read_picker_http_request(stream: &mut std::net::TcpStream) -> String {
        use std::io::Read;
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\r\n\r\n") {
            let mut byte = [0u8; 1];
            stream.read_exact(&mut byte).unwrap();
            bytes.push(byte[0]);
        }
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn worker_delivers_real_batches_and_cancels_a_full_queue() {
        let store = SqliteStore::open_in_memory().unwrap();
        let id = store
            .create_session(CreateSession {
                title: Some("target".into()),
                workspace_path: "/tmp/project".into(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        for _ in 0..45 {
            store
                .append(blora_events::NewEvent::new(
                    id.clone(),
                    blora_events::KnownPayload::UserInput(blora_events::UserInput {
                        text: "batchneedle 部署".into(),
                        ..Default::default()
                    }),
                ))
                .unwrap();
        }
        let runtime = blora_runtime::Runtime::new(store);
        let epoch = std::sync::atomic::AtomicU64::new(1);
        std::thread::scope(|scope| {
            let (tx, rx) = std::sync::mpsc::sync_channel(2);
            let epoch_ref = &epoch;
            let runtime_ref = &runtime;
            let job = scope.spawn(move || {
                work(
                    runtime_ref,
                    Request {
                        generation: 1,
                        query: Some("batchneedle".into()),
                        ids: vec![],
                    },
                    epoch_ref,
                    tx,
                )
            });
            let mut sizes = Vec::new();
            loop {
                match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
                    Update::Batch(1, hits) => sizes.push(hits.len()),
                    Update::Finished(1, None) => break,
                    _ => panic!("unexpected worker update"),
                }
            }
            job.join().unwrap();
            assert_eq!(sizes, vec![20, 20, 5]);
            let (tx, _rx) = std::sync::mpsc::sync_channel(1);
            let job = scope.spawn(move || {
                work(
                    runtime_ref,
                    Request {
                        generation: 1,
                        query: Some("batchneedle".into()),
                        ids: vec![],
                    },
                    epoch_ref,
                    tx,
                )
            });
            std::thread::sleep(Duration::from_millis(30));
            epoch.store(2, std::sync::atomic::Ordering::Relaxed);
            job.join().unwrap();
        });
    }

    #[test]
    fn query_lifecycle_and_preview_versions_are_isolated() {
        let store = SqliteStore::open_in_memory().unwrap();
        let id = store
            .create_session(CreateSession {
                title: Some("target".into()),
                workspace_path: "/tmp/project".into(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let mut sessions = store.list_sessions().unwrap();
        let mut picker = SessionPicker::new(&sessions, Some(&id), 10);
        assert!(picker.ready());
        let request = picker.request(&sessions);
        assert_eq!(request.ids.len(), 1);
        assert!(!picker.ready());
        picker.apply(
            Update::Previews(10, vec![(id.clone(), 0, Some("preview".into()))]),
            &sessions,
        );
        assert_eq!(picker.previews[id.as_str()].1, "preview");
        picker.apply(Update::PreviewFailed(10, vec![id.clone()]), &sessions);
        assert!(!picker.preview_requested.contains_key(id.as_str()));
        assert!(!picker.ready());
        picker.preview_retry_at = None;
        sessions[0].last_sequence += 1;
        picker.refresh(&sessions);
        assert!(picker.ready());
        picker.query = "target".into();
        picker.edit(&sessions, 11);
        picker.apply(Update::Finished(10, Some("old error".into())), &sessions);
        assert!(picker.error.is_none());
        assert!(picker.searching);
        picker.apply(
            Update::Finished(11, Some("current error".into())),
            &sessions,
        );
        assert!(!picker.searching);
        assert_eq!(picker.error.as_deref(), Some("current error"));
        picker.minimized = true;
        assert!(!picker.ready());
        picker.query.clear();
        picker.edit(&sessions, 12);
        assert!(!picker.searching);
        assert!(picker.error.is_none());
    }

    #[test]
    fn runtime_backend_rejects_daemon_opaque_cursor() {
        let runtime = blora_runtime::Runtime::new(SqliteStore::open_in_memory().unwrap());
        let cursor = SearchCursor::Opaque("daemon-cursor".to_owned());
        assert!(
            SessionPickerBackend::session_search_page(&runtime, "needle", 20, Some(&cursor),)
                .is_err()
        );
    }

    #[test]
    fn staged_results_preserve_selection_and_ignore_old_queries() {
        let store = SqliteStore::open_in_memory().unwrap();
        let a = store
            .create_session(CreateSession {
                title: Some("标题测试".into()),
                workspace_path: "/tmp/project".into(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let b = store
            .create_session(CreateSession {
                title: Some("other".into()),
                workspace_path: "/tmp/project".into(),
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let sessions = store.list_sessions().unwrap();
        let mut picker = SessionPicker::new(&sessions, Some(&a), 1);
        picker.query = "测试".into();
        picker.edit(&sessions, 2);
        assert_eq!(picker.rows.len(), 1);
        assert!(picker.searching);
        let hit = blora_storage::SearchMatch {
            session_id: b.to_string(),
            title: None,
            kind: "user".into(),
            at: String::new(),
            snippet: "内容测试".into(),
        };
        picker.batch(1, vec![hit.clone()], &sessions);
        assert_eq!(picker.rows.len(), 1);
        picker.batch(2, vec![hit.clone(), hit], &sessions);
        assert_eq!(picker.rows.len(), 2);
        assert_eq!(picker.rows[picker.selected].id, a);
        picker.move_selection(true);
        picker.refresh(&sessions);
        assert_eq!(picker.rows[picker.selected].id, b);
        picker.query.clear();
        picker.edit(&sessions, 3);
        assert!(!picker.searching);
        assert!(picker.rows.iter().all(|row| row.content.is_none()));
    }
}

#[derive(Clone, Debug)]
pub enum SearchCursor {
    Runtime { at: String, rowid: i64 },
    Opaque(String),
}

pub trait SessionPickerBackend: Send + Sync {
    fn session_summaries(&self) -> Result<Vec<SessionSummary>, String>;

    fn session_message_previews(
        &self,
        session_ids: &[SessionId],
    ) -> Result<Vec<(SessionId, u64, Option<String>)>, String>;

    fn session_search_page(
        &self,
        query: &str,
        limit: usize,
        cursor: Option<&SearchCursor>,
    ) -> Result<(Vec<blora_storage::SearchMatch>, Option<SearchCursor>), String>;
}

impl SessionPickerBackend for blora_runtime::Runtime {
    fn session_summaries(&self) -> Result<Vec<SessionSummary>, String> {
        blora_runtime::Runtime::list_sessions(self).map_err(|error| error.to_string())
    }

    fn session_message_previews(
        &self,
        session_ids: &[SessionId],
    ) -> Result<Vec<(SessionId, u64, Option<String>)>, String> {
        blora_runtime::Runtime::session_message_previews(self, session_ids)
            .map_err(|error| error.to_string())
    }

    fn session_search_page(
        &self,
        query: &str,
        limit: usize,
        cursor: Option<&SearchCursor>,
    ) -> Result<(Vec<blora_storage::SearchMatch>, Option<SearchCursor>), String> {
        let runtime_cursor = match cursor {
            Some(SearchCursor::Runtime { at, rowid }) => Some((at.clone(), *rowid)),
            Some(SearchCursor::Opaque(_)) => {
                return Err("opaque daemon cursor cannot be used with local Runtime".to_owned());
            }
            None => None,
        };
        let (hits, next) = blora_runtime::Runtime::session_search_page(
            self,
            query,
            limit,
            runtime_cursor.as_ref(),
        )
        .map_err(|error| error.to_string())?;
        Ok((
            hits,
            next.map(|(at, rowid)| SearchCursor::Runtime { at, rowid }),
        ))
    }
}

impl SessionPickerBackend for crate::daemon_client::DaemonClient {
    fn session_summaries(&self) -> Result<Vec<SessionSummary>, String> {
        self.list_session_summaries()
            .map_err(|error| error.to_string())?
            .into_iter()
            .map(|summary| {
                Ok(SessionSummary {
                    id: SessionId::parse(&summary.id).map_err(|error| error.to_string())?,
                    title: summary.title,
                    workspace_path: summary.workspace_path,
                    mode: blora_types::Mode::parse(&summary.mode)
                        .map_err(|error| error.to_string())?,
                    status: blora_types::SessionStatus::parse(&summary.status)
                        .map_err(|error| error.to_string())?,
                    updated_at: chrono::DateTime::parse_from_rfc3339(&summary.updated_at)
                        .map_err(|error| error.to_string())?
                        .with_timezone(&chrono::Utc),
                    last_sequence: summary.last_sequence,
                    latest_run_status: summary.run_status,
                })
            })
            .collect()
    }

    fn session_message_previews(
        &self,
        session_ids: &[SessionId],
    ) -> Result<Vec<(SessionId, u64, Option<String>)>, String> {
        let ids = session_ids
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        crate::daemon_client::DaemonClient::session_previews(self, &ids)
            .map_err(|error| error.to_string())?
            .into_iter()
            .map(|item| {
                Ok((
                    SessionId::parse(item.id).map_err(|error| error.to_string())?,
                    item.last_sequence,
                    item.preview,
                ))
            })
            .collect()
    }

    fn session_search_page(
        &self,
        query: &str,
        limit: usize,
        cursor: Option<&SearchCursor>,
    ) -> Result<(Vec<blora_storage::SearchMatch>, Option<SearchCursor>), String> {
        let opaque = match cursor {
            Some(SearchCursor::Opaque(value)) => Some(value.as_str()),
            Some(SearchCursor::Runtime { .. }) => {
                return Err("local Runtime cursor cannot be used with daemon".to_owned());
            }
            None => None,
        };
        let page =
            crate::daemon_client::DaemonClient::search_sessions_page(self, query, limit, opaque)
                .map_err(|error| error.to_string())?;
        Ok((page.hits, page.next_cursor.map(SearchCursor::Opaque)))
    }
}

pub struct Request {
    generation: u64,
    query: Option<String>,
    ids: Vec<SessionId>,
}

pub enum Update {
    PreviewFailed(u64, Vec<SessionId>),
    Batch(u64, Vec<blora_storage::SearchMatch>),
    Finished(u64, Option<String>),
    Previews(u64, Vec<(SessionId, u64, Option<String>)>),
}

pub fn work<B: SessionPickerBackend + ?Sized>(
    runtime: &B,
    request: Request,
    epoch: &std::sync::atomic::AtomicU64,
    tx: std::sync::mpsc::SyncSender<Update>,
) {
    let send = |mut update| {
        loop {
            if epoch.load(std::sync::atomic::Ordering::Relaxed) != request.generation {
                return false;
            }
            match tx.try_send(update) {
                Ok(()) => return true,
                Err(std::sync::mpsc::TrySendError::Full(value)) => {
                    update = value;
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(std::sync::mpsc::TrySendError::Disconnected(_)) => return false,
            }
        }
    };
    let current = || epoch.load(std::sync::atomic::Ordering::Relaxed) == request.generation;
    if !current() {
        return;
    }
    if !request.ids.is_empty() {
        match runtime.session_message_previews(&request.ids) {
            Ok(previews) if current() => {
                let _ = send(Update::Previews(request.generation, previews));
            }
            Err(_) if current() => {
                let _ = send(Update::PreviewFailed(
                    request.generation,
                    request.ids.clone(),
                ));
            }
            _ => {}
        }
    }
    let Some(query) = request.query else {
        return;
    };
    let mut cursor: Option<SearchCursor> = None;
    while current() {
        match runtime.session_search_page(&query, 20, cursor.as_ref()) {
            Ok((hits, next)) => {
                if !current() {
                    return;
                }
                if !send(Update::Batch(request.generation, hits)) {
                    return;
                }
                if next.is_none() {
                    let _ = send(Update::Finished(request.generation, None));
                    return;
                }
                cursor = next;
                std::thread::yield_now();
            }
            Err(error) => {
                let _ = send(Update::Finished(
                    request.generation,
                    Some(error.to_string()),
                ));
                return;
            }
        }
    }
}

pub struct PickerCoordinator {
    epoch: std::sync::atomic::AtomicU64,
    tx: std::sync::mpsc::SyncSender<Update>,
    rx: std::sync::mpsc::Receiver<Update>,
}

impl Drop for PickerCoordinator {
    fn drop(&mut self) {
        self.invalidate();
    }
}

impl PickerCoordinator {
    pub fn new(queue_capacity: usize) -> Self {
        let (tx, rx) = std::sync::mpsc::sync_channel(queue_capacity.max(1));
        Self {
            epoch: std::sync::atomic::AtomicU64::new(0),
            tx,
            rx,
        }
    }

    pub fn next_generation(&self) -> u64 {
        let current = self.epoch.load(std::sync::atomic::Ordering::Relaxed);
        let next = current.wrapping_add(1).max(1);
        self.epoch.store(next, std::sync::atomic::Ordering::Relaxed);
        next
    }

    pub fn invalidate(&self) {
        self.epoch
            .store(u64::MAX, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn drain(&self) -> impl Iterator<Item = Update> + '_ {
        std::iter::from_fn(|| self.rx.try_recv().ok())
    }

    pub fn spawn<'scope, B: SessionPickerBackend + ?Sized>(
        &'scope self,
        scope: &'scope std::thread::Scope<'scope, '_>,
        backend: &'scope B,
        request: Request,
    ) -> std::thread::ScopedJoinHandle<'scope, ()> {
        let epoch = &self.epoch;
        let tx = self.tx.clone();
        scope.spawn(move || work(backend, request, epoch, tx))
    }
}

#[cfg(test)]
mod coordinator_tests {
    use super::*;

    #[test]
    fn coordinator_generations_are_monotonic_and_invalidation_cancels_old_work() {
        let coordinator = PickerCoordinator::new(2);
        let first = coordinator.next_generation();
        let second = coordinator.next_generation();
        assert!(second > first);
        coordinator.invalidate();
        assert_eq!(
            coordinator.epoch.load(std::sync::atomic::Ordering::Relaxed),
            u64::MAX
        );
    }

    struct FakeBackend {
        sessions: Vec<SessionSummary>,
    }

    impl SessionPickerBackend for FakeBackend {
        fn session_summaries(&self) -> Result<Vec<SessionSummary>, String> {
            Ok(self.sessions.clone())
        }

        fn session_message_previews(
            &self,
            session_ids: &[SessionId],
        ) -> Result<Vec<(SessionId, u64, Option<String>)>, String> {
            Ok(session_ids
                .iter()
                .cloned()
                .map(|id| (id, 1, Some("coordinator preview".to_owned())))
                .collect())
        }

        fn session_search_page(
            &self,
            _query: &str,
            _limit: usize,
            _cursor: Option<&SearchCursor>,
        ) -> Result<(Vec<blora_storage::SearchMatch>, Option<SearchCursor>), String> {
            Ok((
                vec![blora_storage::SearchMatch {
                    session_id: self.sessions[0].id.to_string(),
                    title: self.sessions[0].title.clone(),
                    kind: "user".to_owned(),
                    at: String::new(),
                    snippet: "needle in message".to_owned(),
                }],
                None,
            ))
        }
    }

    #[test]
    fn coordinator_drives_backend_search_without_owning_ui_state() {
        let backend = FakeBackend {
            sessions: vec![SessionSummary {
                id: SessionId::generate(),
                title: Some("coordinator session".to_owned()),
                workspace_path: "/tmp/coordinator".to_owned(),
                mode: blora_types::Mode::Code,
                status: blora_types::SessionStatus::Active,
                updated_at: chrono::Utc::now(),
                last_sequence: 0,
                latest_run_status: None,
            }],
        };
        let coordinator = PickerCoordinator::new(2);
        let generation = coordinator.next_generation();
        let mut picker = SessionPicker::new(&backend.sessions, None, generation);
        picker.edit(&backend.sessions, generation);
        let request = picker.request(&backend.sessions);
        std::thread::scope(|scope| {
            let job = coordinator.spawn(scope, &backend, request);
            job.join().unwrap();
        });
        for update in coordinator.drain() {
            picker.apply(update, &backend.sessions);
        }
        assert_eq!(picker.rows.len(), 1);
        assert_eq!(
            picker.previews[backend.sessions[0].id.as_str()].1,
            "coordinator preview"
        );
    }
}
