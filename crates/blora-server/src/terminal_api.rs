// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Local interactive terminal API backed by daemon-owned Unix PTYs.
//!
//! The endpoints are intentionally limited to single-user local servers: the
//! PTY runs with the daemon's user privileges inside the session workspace.
//! Multi-user servers reject these routes.

use super::*;
use crate::terminal_core::{PtyTerminal, TerminalError};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, MutexGuard};
use uuid::Uuid;

type SseItem = Result<Event, Infallible>;

const MAX_TERMINALS: usize = 4;
const MAX_INPUT_BYTES: usize = 4096;

struct Entry {
    session: String,
    workspace: PathBuf,
    pty: Mutex<PtyTerminal>,
    attached: AtomicBool,
}

static REGISTRY: LazyLock<Mutex<HashMap<String, Arc<Entry>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn registry() -> MutexGuard<'static, HashMap<String, Arc<Entry>>> {
    REGISTRY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/sessions/{id}/terminal/open", post(open))
        .route(
            "/api/sessions/{id}/terminal/{terminal_id}/events",
            get(events),
        )
        .route(
            "/api/sessions/{id}/terminal/{terminal_id}/input",
            post(input),
        )
        .route(
            "/api/sessions/{id}/terminal/{terminal_id}/resize",
            post(resize),
        )
        .route(
            "/api/sessions/{id}/terminal/{terminal_id}/close",
            post(close),
        )
}

#[derive(Deserialize)]
struct SizeBody {
    cols: u64,
    rows: u64,
}

#[derive(Deserialize)]
struct InputBody {
    data: String,
}

fn local_session(
    state: &AppState,
    headers: &HttpHeaderMap,
    id: &str,
) -> Result<(SessionId, PathBuf), ApiError> {
    if state.require_auth {
        return Err(ApiError::forbidden());
    }
    workbench::session(state, headers, id)
}

fn valid_size(cols: u64, rows: u64) -> Result<(u16, u16), ApiError> {
    if !(20..=240).contains(&cols) || !(5..=100).contains(&rows) {
        return Err(ApiError("invalid terminal size".to_owned()));
    }
    Ok((cols as u16, rows as u16))
}

fn terminal_error(error: TerminalError) -> ApiError {
    match error {
        TerminalError::Invalid => ApiError("invalid terminal input".to_owned()),
        TerminalError::Unavailable => ApiError::unavailable("terminal unavailable"),
        TerminalError::Busy => ApiError::conflict("terminal input queue full"),
    }
}

fn cleanup_expired(map: &mut HashMap<String, Arc<Entry>>) {
    let stale: Vec<String> = map
        .iter()
        .filter_map(|(id, entry)| {
            let mut pty = entry
                .pty
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if pty.expired() {
                pty.stop();
            }
            (pty.expired() || pty.exit_status().is_some()).then(|| id.clone())
        })
        .collect();
    for id in stale {
        map.remove(&id);
    }
}

fn find(
    terminal_id: &str,
    session: &str,
    workspace: &std::path::Path,
) -> Result<Arc<Entry>, ApiError> {
    let map = registry();
    map.get(terminal_id)
        .filter(|entry| entry.session == session && entry.workspace.as_path() == workspace)
        .cloned()
        .ok_or_else(|| ApiError::not_found("terminal not found"))
}

async fn open(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
    Json(body): Json<SizeBody>,
) -> Result<Json<Value>, ApiError> {
    let (session, workspace) = local_session(&state, &headers, &id)?;
    let (cols, rows) = valid_size(body.cols, body.rows)?;
    let pty = PtyTerminal::spawn(workspace.clone(), cols, rows)
        .map_err(|_| ApiError::unavailable("terminal unavailable"))?;
    let mut map = registry();
    cleanup_expired(&mut map);
    if map.len() >= MAX_TERMINALS {
        return Err(ApiError::conflict("terminal limit reached"));
    }
    let terminal_id = format!("pty_{}", Uuid::new_v4().simple());
    map.insert(
        terminal_id.clone(),
        Arc::new(Entry {
            session: session.to_string(),
            workspace,
            pty: Mutex::new(pty),
            attached: AtomicBool::new(false),
        }),
    );
    Ok(Json(json!({ "terminalId": terminal_id })))
}

async fn input(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path((id, terminal_id)): Path<(String, String)>,
    Json(body): Json<InputBody>,
) -> Result<Json<Value>, ApiError> {
    let (session, workspace) = local_session(&state, &headers, &id)?;
    if body.data.is_empty() || body.data.len() > MAX_INPUT_BYTES {
        return Err(ApiError("invalid terminal input".to_owned()));
    }
    let entry = find(&terminal_id, &session.to_string(), &workspace)?;
    let mut pty = entry
        .pty
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    pty.queue_input(&body.data).map_err(terminal_error)?;
    Ok(Json(json!({ "ok": true })))
}

async fn resize(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path((id, terminal_id)): Path<(String, String)>,
    Json(body): Json<SizeBody>,
) -> Result<Json<Value>, ApiError> {
    let (session, workspace) = local_session(&state, &headers, &id)?;
    let (cols, rows) = valid_size(body.cols, body.rows)?;
    let entry = find(&terminal_id, &session.to_string(), &workspace)?;
    let mut pty = entry
        .pty
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    pty.resize(cols, rows).map_err(terminal_error)?;
    Ok(Json(json!({ "ok": true })))
}

async fn close(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path((id, terminal_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let (session, workspace) = local_session(&state, &headers, &id)?;
    let entry = find(&terminal_id, &session.to_string(), &workspace)?;
    {
        let mut pty = entry
            .pty
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pty.stop();
    }
    let mut map = registry();
    if map
        .get(&terminal_id)
        .is_some_and(|current| Arc::ptr_eq(current, &entry))
    {
        map.remove(&terminal_id);
    }
    Ok(Json(json!({ "ok": true })))
}

struct StreamGuard {
    id: String,
    entry: Arc<Entry>,
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        {
            let mut pty = self
                .entry
                .pty
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if pty.exit_status().is_none() {
                pty.stop();
            }
        }
        self.entry.attached.store(false, Ordering::SeqCst);
        let mut map = registry();
        if map
            .get(&self.id)
            .is_some_and(|current| Arc::ptr_eq(current, &self.entry))
        {
            map.remove(&self.id);
        }
    }
}

async fn events(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path((id, terminal_id)): Path<(String, String)>,
) -> Result<Sse<impl tokio_stream::Stream<Item = SseItem>>, ApiError> {
    let (session, workspace) = local_session(&state, &headers, &id)?;
    let entry = find(&terminal_id, &session.to_string(), &workspace)?;
    if entry
        .attached
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err(ApiError::conflict("terminal already attached"));
    }
    let stream_entry = entry.clone();
    let guard = StreamGuard {
        id: terminal_id,
        entry,
    };
    let (tx, rx) = mpsc::channel::<SseItem>(64);
    let stream = ReceiverStream::new(rx);
    tokio::task::spawn_blocking(move || {
        let _guard = guard;
        loop {
            if tx.is_closed() {
                break;
            }
            let pump = {
                let mut pty = stream_entry
                    .pty
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if pty.expired() {
                    pty.stop();
                }
                pty.pump()
            };
            if !pump.output.is_empty() {
                let frame = Event::default()
                    .json_data(json!({
                        "kind": "terminal.output",
                        "data": STANDARD.encode(&pump.output),
                    }))
                    .unwrap_or_else(|_| Event::default());
                if tx.blocking_send(Ok(frame)).is_err() {
                    break;
                }
            }
            if let Some(exit_code) = pump.exit {
                let frame = Event::default()
                    .json_data(json!({ "kind": "terminal.exit", "exitCode": exit_code }))
                    .unwrap_or_else(|_| Event::default());
                let _ = tx.blocking_send(Ok(frame));
                break;
            }
            std::thread::sleep(Duration::from_millis(12));
        }
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(workspace: &std::path::Path) -> AppState {
        let store = blora_storage::SqliteStore::open(workspace.join("state.sqlite")).unwrap();
        let runtime = Arc::new(blora_runtime::Runtime::new(store));
        crate::tests::message_test_state(runtime, workspace.to_path_buf())
    }

    #[tokio::test]
    async fn rejects_multi_user_and_invalid_sizes() {
        let workspace = tempfile::tempdir().unwrap();
        let mut state = state(workspace.path());
        let session = state
            .runtime
            .create_session(blora_storage::CreateSession {
                title: None,
                workspace_path: workspace.path().display().to_string(),
                mode: blora_types::Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        let headers = HttpHeaderMap::new();
        state.require_auth = true;
        assert!(local_session(&state, &headers, session.as_str()).is_err());
        state.require_auth = false;
        assert!(valid_size(0, 24).is_err());
        assert!(valid_size(241, 24).is_err());
        assert_eq!(valid_size(80, 24).unwrap(), (80, 24));
        assert!(local_session(&state, &headers, session.as_str()).is_ok());
    }
}
