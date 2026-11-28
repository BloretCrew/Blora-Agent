// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

const API_VERSION: u64 = 1;

#[derive(Deserialize)]
struct Discovery {
    endpoint: String,
    protocol_version: u64,
    instance_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DaemonClient {
    base_url: String,
    agent: ureq::Agent,
    instance_id: Option<String>,
    bearer_token: Option<String>,
    control_token: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Health {
    pub service: String,
    pub protocol_version: u64,
    pub status: String,
    pub instance_id: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DaemonSessionSummary {
    pub id: String,
    pub title: Option<String>,
    pub workspace_path: String,
    pub mode: String,
    pub status: String,
    pub updated_at: String,
    pub last_sequence: u64,
    #[serde(default)]
    pub run_status: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SessionPreview {
    pub id: String,
    pub last_sequence: u64,
    pub preview: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SessionSearchPage {
    pub hits: Vec<blora_storage::SearchMatch>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RunReceipt {
    pub session_id: String,
    pub request_id: String,
    pub status: String,
    pub run_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RecoveryGuidance {
    pub outcome: String,
    pub automatic_replay: bool,
    pub checks: Vec<String>,
    pub next_step: String,
    #[serde(default)]
    pub recorded_tools: Vec<RecordedToolEvidence>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RecordedToolEvidence {
    pub sequence: u64,
    pub tool: Option<String>,
    pub event: String,
    pub verification_focus: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RunRequestStatus {
    pub session_id: String,
    pub request_id: String,
    pub run_id: Option<String>,
    pub status: String,
    #[serde(default)]
    pub recovery_replacement_request_id: Option<String>,
    #[serde(default)]
    pub recovery_guidance: Option<RecoveryGuidance>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TuiPreferences {
    pub reduce_motion: bool,
    pub message_roles: bool,
    pub onboarding_version: u32,
}

#[derive(Debug, Clone)]
pub struct DaemonUsageActivity {
    pub samples: Vec<blora_storage::UsageSample>,
    pub sessions: Vec<blora_storage::SessionSpan>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DaemonUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DaemonTask {
    pub id: String,
    pub title: String,
    pub status: String,
    pub session_id: String,
    pub attempt: u32,
    pub cron: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ClientLease {
    pub client_id: String,
    pub lease_seconds: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SessionSnapshot {
    pub id: String,
    pub title: Option<String>,
    pub workspace_path: String,
    pub mode: String,
    pub status: String,
    pub last_sequence: u64,
    pub run_status: Option<String>,
    #[serde(default)]
    pub interrupted_request_id: Option<String>,
    #[serde(default)]
    pub recovery_replacement_request_id: Option<String>,
    #[serde(default)]
    pub transcript: Vec<SessionTranscriptItem>,
    #[serde(default)]
    pub pending_input: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SessionTranscriptItem {
    pub kind: String,
    pub text: String,
    #[serde(default)]
    pub details: Option<SessionTranscriptDetails>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionTranscriptDetails {
    Tools {
        calls: Vec<SessionToolCall>,
    },
    Question {
        options: Vec<String>,
        status: String,
    },
}

#[derive(Debug, Clone, Deserialize)]
pub struct SessionToolCall {
    pub name: String,
    pub status: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DaemonEvent {
    pub sequence: u64,
    #[serde(rename = "type")]
    pub event_type: String,
    #[serde(default)]
    pub payload: Value,
}

#[derive(Debug, Clone, Deserialize)]
pub struct EventPage<E = DaemonEvent> {
    pub events: Vec<E>,
    pub after: u64,
    pub next_after: u64,
    pub has_more: bool,
}

#[derive(Debug)]
pub enum EventStreamMessage {
    Event(Value),
    Disconnected(String),
}

enum EventDelivery {
    Delivered,
    Backpressure,
    ReceiverClosed,
}

fn deliver_event(
    sender: &mpsc::SyncSender<EventStreamMessage>,
    value: Value,
    cursor: &mut u64,
) -> EventDelivery {
    let sequence = value["sequence"].as_u64();
    let next_cursor = match value["type"].as_str() {
        Some("snapshot") if value["payload"]["cursor_reset"] == true => {
            value["payload"]["after"].as_u64()
        }
        Some("snapshot" | "heartbeat" | "resync_required") => None,
        _ => sequence.filter(|&sequence| sequence == cursor.saturating_add(1)),
    };
    match sender.try_send(EventStreamMessage::Event(value)) {
        Ok(()) => {
            if let Some(sequence) = next_cursor {
                *cursor = sequence;
            }
            EventDelivery::Delivered
        }
        Err(mpsc::TrySendError::Full(_)) => EventDelivery::Backpressure,
        Err(mpsc::TrySendError::Disconnected(_)) => EventDelivery::ReceiverClosed,
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DaemonClientError {
    #[error("daemon endpoint must be a loopback socket address")]
    NonLoopback,
    #[error("daemon API version mismatch: expected {expected}, got {actual}")]
    VersionMismatch { expected: u64, actual: u64 },
    #[error("daemon returned HTTP {status}: {message}")]
    Http { status: u16, message: String },
    #[error("daemon request failed: {0}")]
    Transport(String),
    #[error("daemon returned invalid data: {0}")]
    Decode(String),
}

fn encode_query_component(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            use std::fmt::Write;
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

#[derive(Deserialize)]
pub(crate) struct DirectoryListing {
    pub path: String,
    pub entries: Vec<DirectoryEntry>,
}

#[derive(Deserialize)]
pub(crate) struct DirectoryEntry {
    pub name: String,
    pub directory: bool,
}

impl DaemonClient {
    pub fn connect_discovered(home: &Path) -> Result<Self, DaemonClientError> {
        let discovery_path = home.join("daemon.json");
        let metadata = std::fs::symlink_metadata(&discovery_path)
            .map_err(|error| DaemonClientError::Transport(error.to_string()))?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(DaemonClientError::Decode(
                "daemon discovery must be a regular non-symlink file".to_owned(),
            ));
        }
        let discovery: Discovery = serde_json::from_slice(
            &std::fs::read(&discovery_path)
                .map_err(|error| DaemonClientError::Transport(error.to_string()))?,
        )
        .map_err(|error| DaemonClientError::Decode(error.to_string()))?;
        if discovery.protocol_version != API_VERSION {
            return Err(DaemonClientError::VersionMismatch {
                expected: API_VERSION,
                actual: discovery.protocol_version,
            });
        }
        let endpoint: SocketAddr = discovery.endpoint.parse().map_err(|error| {
            DaemonClientError::Decode(format!("invalid daemon endpoint: {error}"))
        })?;
        if !endpoint.ip().is_loopback() {
            return Err(DaemonClientError::NonLoopback);
        }
        let token_path = home.join("daemon.control");
        let token_metadata = std::fs::symlink_metadata(&token_path)
            .map_err(|error| DaemonClientError::Transport(error.to_string()))?;
        if token_metadata.file_type().is_symlink() || !token_metadata.is_file() {
            return Err(DaemonClientError::Decode(
                "daemon control token must be a regular non-symlink file".to_owned(),
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if token_metadata.permissions().mode() & 0o077 != 0 {
                return Err(DaemonClientError::Decode(
                    "daemon control token permissions are too broad".to_owned(),
                ));
            }
        }
        #[cfg(windows)]
        {
            blora_types::restrict_private_path(home, true)
                .and_then(|()| blora_types::restrict_private_path(&token_path, false))
                .map_err(|error| DaemonClientError::Decode(error.to_string()))?;
        }
        let probe = Self::connect(endpoint)?;
        if discovery.instance_id.is_some() && discovery.instance_id != probe.instance_id {
            return Err(DaemonClientError::Decode(
                "daemon discovery does not match the listening instance".to_owned(),
            ));
        }
        let token = std::fs::read_to_string(token_path)
            .map_err(|error| DaemonClientError::Transport(error.to_string()))?;
        if discovery.instance_id.is_some() {
            return Ok(Self {
                bearer_token: Some(token.clone()),
                control_token: Some(token),
                ..probe
            });
        }
        Self::connect_with_tokens(endpoint, Some(token.clone()), Some(token))
    }

    pub fn connect(endpoint: SocketAddr) -> Result<Self, DaemonClientError> {
        Self::connect_with_token(endpoint, None)
    }

    pub fn connect_with_token(
        endpoint: SocketAddr,
        bearer_token: Option<String>,
    ) -> Result<Self, DaemonClientError> {
        Self::connect_with_tokens(endpoint, bearer_token, None)
    }

    fn connect_with_tokens(
        endpoint: SocketAddr,
        bearer_token: Option<String>,
        control_token: Option<String>,
    ) -> Result<Self, DaemonClientError> {
        if !endpoint.ip().is_loopback() {
            return Err(DaemonClientError::NonLoopback);
        }
        let mut client = Self {
            base_url: format!("http://{endpoint}"),
            agent: ureq::AgentBuilder::new()
                .redirects(0)
                .timeout_connect(Duration::from_secs(2))
                .timeout_read(Duration::from_secs(30))
                .build(),
            instance_id: None,
            control_token,
            bearer_token,
        };
        let health: Health = client.get_json("/health")?;
        if health.protocol_version != API_VERSION {
            return Err(DaemonClientError::VersionMismatch {
                expected: API_VERSION,
                actual: health.protocol_version,
            });
        }
        if health.service != "blora-daemon" || health.status != "ready" {
            return Err(DaemonClientError::Decode(
                "unexpected daemon health response".to_owned(),
            ));
        }
        let required = [
            "sessions.read",
            "sessions.create",
            "sessions.search",
            "sessions.previews",
            "events.history",
            "clients.lease",
            "runs.recovery_checklist",
        ];
        let missing = required
            .iter()
            .filter(|capability| !health.capabilities.iter().any(|item| item == **capability))
            .copied()
            .collect::<Vec<_>>();
        if !missing.is_empty() {
            return Err(DaemonClientError::Decode(format!(
                "daemon lacks required capabilities: {}",
                missing.join(", ")
            )));
        }
        client.instance_id = health.instance_id;
        Ok(client)
    }

    pub fn daemon_status(&self) -> Result<Value, DaemonClientError> {
        let token = self.control_token.as_deref().ok_or_else(|| {
            DaemonClientError::Decode("daemon control token is unavailable".to_owned())
        })?;
        let request = self
            .agent
            .get(&format!("{}/daemon/status", self.base_url))
            .set("X-Blora-Daemon-Control", token);
        self.decode(request.call())
    }

    pub fn stop_daemon(&self, stop_running: bool) -> Result<Value, DaemonClientError> {
        let token = self.control_token.as_deref().ok_or_else(|| {
            DaemonClientError::Decode("daemon control token is unavailable".to_owned())
        })?;
        let request = self
            .agent
            .post(&format!("{}/daemon/stop", self.base_url))
            .timeout(Duration::from_secs(35))
            .set("X-Blora-Daemon-Control", token);
        self.decode(request.send_json(serde_json::json!({"stop_running":stop_running})))
    }

    pub fn list_sessions(&self) -> Result<Vec<Value>, DaemonClientError> {
        self.get_json("/api/sessions")
    }

    pub fn list_session_summaries(&self) -> Result<Vec<DaemonSessionSummary>, DaemonClientError> {
        self.get_json("/api/sessions")
    }

    pub fn create_session(&self, title: Option<&str>) -> Result<Value, DaemonClientError> {
        self.create_session_with_options(title, None, None)
    }

    pub fn create_session_with_options(
        &self,
        title: Option<&str>,
        workspace: Option<&str>,
        mode: Option<&str>,
    ) -> Result<Value, DaemonClientError> {
        self.post_json(
            "/api/sessions",
            &serde_json::json!({"title":title,"workspace":workspace,"mode":mode}),
        )
    }

    pub fn set_session_harness(
        &self,
        session_id: &str,
        harness: &str,
    ) -> Result<Value, DaemonClientError> {
        self.set_session_harness_at(session_id, harness, None)
    }

    pub(crate) fn set_session_harness_at(
        &self,
        session_id: &str,
        harness: &str,
        expected_sequence: Option<u64>,
    ) -> Result<Value, DaemonClientError> {
        self.post_json(
            &format!("/api/sessions/{session_id}/harness"),
            &serde_json::json!({"harness":harness,"expected_sequence":expected_sequence}),
        )
    }

    pub fn set_session_routing(
        &self,
        session_id: &str,
        provider: &str,
        model: &str,
    ) -> Result<Value, DaemonClientError> {
        self.set_session_routing_at(session_id, provider, model, None)
    }

    pub(crate) fn set_session_routing_at(
        &self,
        session_id: &str,
        provider: &str,
        model: &str,
        expected_sequence: Option<u64>,
    ) -> Result<Value, DaemonClientError> {
        self.post_json(
            &format!("/api/sessions/{session_id}/routing"),
            &serde_json::json!({"provider":provider,"model":model,"expected_sequence":expected_sequence}),
        )
    }

    pub fn set_session_mode(
        &self,
        session_id: &str,
        mode: &str,
    ) -> Result<Value, DaemonClientError> {
        self.set_session_mode_at(session_id, mode, None)
    }

    pub(crate) fn set_session_mode_at(
        &self,
        session_id: &str,
        mode: &str,
        expected_sequence: Option<u64>,
    ) -> Result<Value, DaemonClientError> {
        self.post_json(
            &format!("/api/sessions/{session_id}/mode"),
            &serde_json::json!({"mode":mode,"expected_sequence":expected_sequence}),
        )
    }

    pub fn fork_session(&self, session_id: &str) -> Result<Value, DaemonClientError> {
        self.post_json(
            &format!("/api/sessions/{session_id}/fork"),
            &serde_json::json!({}),
        )
    }

    pub fn archive_session(&self, session_id: &str) -> Result<Value, DaemonClientError> {
        self.post_json(
            &format!("/api/sessions/{session_id}/archive"),
            &serde_json::json!({}),
        )
    }

    pub fn resume_session(&self, session_id: &str) -> Result<Value, DaemonClientError> {
        self.post_json(
            &format!("/api/sessions/{session_id}/resume"),
            &serde_json::json!({}),
        )
    }

    pub fn search_sessions_page(
        &self,
        query: &str,
        limit: usize,
        cursor: Option<&str>,
    ) -> Result<SessionSearchPage, DaemonClientError> {
        let limit = limit.clamp(1, 50);
        let mut path = format!(
            "/api/sessions/search?q={}&limit={limit}",
            encode_query_component(query)
        );
        if let Some(cursor) = cursor {
            path.push_str("&cursor=");
            path.push_str(cursor);
        }
        self.get_json(&path)
    }

    pub fn session_previews(
        &self,
        session_ids: &[String],
    ) -> Result<Vec<SessionPreview>, DaemonClientError> {
        if session_ids.len() > 50 {
            return Err(DaemonClientError::Decode(
                "at most 50 session previews may be requested".to_owned(),
            ));
        }
        let response: Value = self.post_json(
            "/api/sessions/previews",
            &serde_json::json!({"ids":session_ids}),
        )?;
        serde_json::from_value(response["previews"].clone())
            .map_err(|error| DaemonClientError::Decode(error.to_string()))
    }

    pub fn show_session(&self, session_id: &str) -> Result<SessionSnapshot, DaemonClientError> {
        self.get_json(&format!("/api/sessions/{session_id}"))
    }

    pub fn submit_run(
        &self,
        session_id: &str,
        request_id: &str,
        prompt: &str,
        mock: bool,
    ) -> Result<RunReceipt, DaemonClientError> {
        self.post_json(
            &format!("/api/sessions/{session_id}/runs"),
            &serde_json::json!({"request_id":request_id,"prompt":prompt,"mock":mock}),
        )
    }

    pub(crate) fn submit_main_run(
        &self,
        session_id: &blora_types::SessionId,
        request_id: &str,
        prompt: &str,
        permission: blora_policy::PermissionMode,
        mock: bool,
    ) -> Result<RunReceipt, DaemonClientError> {
        self.post_json(
            &format!("/api/sessions/{session_id}/runs"),
            &serde_json::json!({
                "request_id": request_id,
                "prompt": prompt,
                "mock": mock,
                "permission_mode": permission.as_str(),
                "confirmed": permission == blora_policy::PermissionMode::Yolo,
            }),
        )
    }

    pub fn usage(&self, session_id: Option<&str>) -> Result<DaemonUsage, DaemonClientError> {
        let path = session_id.map_or_else(
            || "/api/usage".to_owned(),
            |id| format!("/api/usage?session={}", encode_query_component(id)),
        );
        self.get_json(&path)
    }

    pub fn usage_activity(&self, limit: usize) -> Result<DaemonUsageActivity, DaemonClientError> {
        if limit == 0 {
            return Err(DaemonClientError::Decode(
                "usage activity limit must be at least 1".to_owned(),
            ));
        }
        let limit = limit.clamp(1, 100_000);
        let response: Value = self.get_json(&format!("/api/usage/activity?limit={limit}"))?;
        if response["truncated"] == true {
            return Err(DaemonClientError::Decode(format!(
                "usage activity exceeded the requested {limit} row limit"
            )));
        }
        #[derive(Deserialize)]
        struct Response {
            samples: Vec<UsageSample>,
            sessions: Vec<UsageSessionSpan>,
        }
        #[derive(Deserialize)]
        struct UsageSample {
            day: String,
            model: String,
            session_id: String,
            input_tokens: u64,
            output_tokens: u64,
            cached_tokens: u64,
        }
        #[derive(Deserialize)]
        struct UsageSessionSpan {
            id: String,
            created_at: String,
            updated_at: String,
        }
        let response: Response = serde_json::from_value(response)
            .map_err(|error| DaemonClientError::Decode(error.to_string()))?;
        let samples = response
            .samples
            .into_iter()
            .map(|sample| {
                Ok(blora_storage::UsageSample {
                    day: chrono::NaiveDate::parse_from_str(&sample.day, "%Y-%m-%d")
                        .map_err(|error| DaemonClientError::Decode(error.to_string()))?,
                    model: sample.model,
                    session_id: sample.session_id,
                    input_tokens: sample.input_tokens,
                    output_tokens: sample.output_tokens,
                    cached_tokens: sample.cached_tokens,
                })
            })
            .collect::<Result<Vec<_>, DaemonClientError>>()?;
        let sessions = response
            .sessions
            .into_iter()
            .map(|session| {
                Ok(blora_storage::SessionSpan {
                    id: session.id,
                    created_at: chrono::DateTime::parse_from_rfc3339(&session.created_at)
                        .map_err(|error| DaemonClientError::Decode(error.to_string()))?
                        .with_timezone(&chrono::Utc),
                    updated_at: chrono::DateTime::parse_from_rfc3339(&session.updated_at)
                        .map_err(|error| DaemonClientError::Decode(error.to_string()))?
                        .with_timezone(&chrono::Utc),
                })
            })
            .collect::<Result<Vec<_>, DaemonClientError>>()?;
        if samples.len() > limit || sessions.len() > limit {
            return Err(DaemonClientError::Decode(format!(
                "daemon returned more than the requested {limit} usage rows"
            )));
        }
        Ok(DaemonUsageActivity { samples, sessions })
    }

    pub fn plugins(&self) -> Result<Value, DaemonClientError> {
        self.get_json("/api/plugins")
    }

    pub(crate) fn session_memories(
        &self,
        session_id: &blora_types::SessionId,
    ) -> Result<Value, DaemonClientError> {
        self.get_json(&format!("/api/sessions/{session_id}/memory"))
    }

    pub(crate) fn update_session_memory(
        &self,
        session_id: &blora_types::SessionId,
        action: &str,
        key: &str,
        value: &str,
    ) -> Result<Value, DaemonClientError> {
        self.post_json(
            &format!("/api/sessions/{session_id}/memory"),
            &serde_json::json!({"action":action,"key":key,"value":value}),
        )
    }

    pub fn settings(&self) -> Result<Value, DaemonClientError> {
        self.get_json("/api/settings")
    }

    pub fn tui_preferences(&self) -> Result<TuiPreferences, DaemonClientError> {
        self.get_json("/api/tui/preferences")
    }

    pub fn session_editor_workspace(
        &self,
        session_id: &str,
    ) -> Result<Option<String>, DaemonClientError> {
        let response: Value =
            self.get_json(&format!("/api/sessions/{session_id}/tui/editor-workspace"))?;
        match response.get("state") {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(state)) => Ok(Some(state.clone())),
            Some(_) => Err(DaemonClientError::Decode(
                "session editor workspace state must be a string or null".to_owned(),
            )),
        }
    }

    pub fn update_session_editor_workspace(
        &self,
        session_id: &str,
        state: &str,
    ) -> Result<Value, DaemonClientError> {
        self.put_json(
            &format!("/api/sessions/{session_id}/tui/editor-workspace"),
            &serde_json::json!({"state":state}),
        )
    }

    pub fn update_tui_preferences(
        &self,
        reduce_motion: Option<bool>,
        message_roles: Option<bool>,
        onboarding_version: Option<u32>,
    ) -> Result<TuiPreferences, DaemonClientError> {
        self.post_json(
            "/api/tui/preferences",
            &serde_json::json!({
                "reduce_motion": reduce_motion,
                "message_roles": message_roles,
                "onboarding_version": onboarding_version,
            }),
        )
    }

    pub fn list_tasks(
        &self,
        session_id: Option<&str>,
    ) -> Result<Vec<DaemonTask>, DaemonClientError> {
        let path = session_id.map_or_else(
            || "/api/tasks".to_owned(),
            |id| format!("/api/tasks?session={}", encode_query_component(id)),
        );
        self.get_json(&path)
    }

    pub fn cancel_task(&self, task_id: &str) -> Result<Value, DaemonClientError> {
        self.post_json(
            &format!("/api/tasks/{task_id}/cancel"),
            &serde_json::json!({}),
        )
    }

    pub fn pause_task(&self, task_id: &str) -> Result<Value, DaemonClientError> {
        self.post_json(
            &format!("/api/tasks/{task_id}/pause"),
            &serde_json::json!({}),
        )
    }

    pub fn resume_task(&self, task_id: &str) -> Result<Value, DaemonClientError> {
        self.post_json(
            &format!("/api/tasks/{task_id}/resume"),
            &serde_json::json!({}),
        )
    }

    pub fn workspace_snapshot(&self, session_id: &str) -> Result<Value, DaemonClientError> {
        self.get_json(&format!(
            "/api/workspace?session={}",
            encode_query_component(session_id)
        ))
    }

    pub(crate) fn workspace_directory(
        &self,
        session_id: &str,
        path: &str,
    ) -> Result<DirectoryListing, DaemonClientError> {
        self.get_json(&format!(
            "/api/sessions/{session_id}/workspace/directory?path={}",
            encode_query_component(path)
        ))
    }

    pub fn workspace_list(&self, session_id: &str, path: &str) -> Result<Value, DaemonClientError> {
        self.get_json(&format!(
            "/api/workspace/list?session={}&path={}",
            encode_query_component(session_id),
            encode_query_component(path)
        ))
    }

    pub fn workspace_file(&self, session_id: &str, path: &str) -> Result<Value, DaemonClientError> {
        self.get_json(&format!(
            "/api/workspace/file?session={}&path={}",
            encode_query_component(session_id),
            encode_query_component(path)
        ))
    }

    pub(crate) fn editable_workspace_file(
        &self,
        session_id: &str,
        path: &str,
    ) -> Result<Value, DaemonClientError> {
        self.get_json(&format!(
            "/api/workspace/file?session={}&path={}&editable=true",
            encode_query_component(session_id),
            encode_query_component(path)
        ))
    }

    pub fn write_workspace_file(
        &self,
        session_id: &str,
        path: &str,
        contents: &str,
        expected_revision: &str,
    ) -> Result<Value, DaemonClientError> {
        self.put_json(
            "/api/workspace/file",
            &serde_json::json!({
                "session": session_id,
                "path": path,
                "contents": contents,
                "expected_revision": expected_revision,
            }),
        )
    }

    pub fn git_sync(&self, session_id: &str, direction: &str) -> Result<Value, DaemonClientError> {
        if !matches!(direction, "pull" | "push") {
            return Err(DaemonClientError::Decode(
                "Git direction must be pull or push".to_owned(),
            ));
        }
        self.post_json(
            &format!("/api/sessions/{session_id}/git/sync"),
            &serde_json::json!({"confirmed":true,"direction":direction}),
        )
    }

    pub fn git_commit(
        &self,
        session_id: &str,
        message: &str,
        files: &[String],
    ) -> Result<Value, DaemonClientError> {
        self.post_json(
            &format!("/api/sessions/{session_id}/git/commit"),
            &serde_json::json!({"confirmed":true,"message":message,"files":files}),
        )
    }

    pub(crate) fn git_message(
        &self,
        session_id: &str,
        files: &[String],
    ) -> Result<Value, DaemonClientError> {
        self.post_json(
            &format!("/api/sessions/{session_id}/git/message"),
            &serde_json::json!({"files":files}),
        )
    }

    pub fn git_read(
        &self,
        session_id: &str,
        action: &str,
        file: Option<&str>,
    ) -> Result<Value, DaemonClientError> {
        let mut path = format!("/api/sessions/{session_id}/git/{action}");
        if let Some(file) = file {
            path.push_str("?file=");
            path.push_str(&encode_query_component(file));
        }
        self.get_json(&path)
    }

    pub fn pending_approvals(&self, session_id: &str) -> Result<Vec<Value>, DaemonClientError> {
        self.get_json(&format!(
            "/api/approvals?session={}",
            encode_query_component(session_id)
        ))
    }

    pub fn resolve_approval(
        &self,
        approval_id: &str,
        allow: bool,
    ) -> Result<Value, DaemonClientError> {
        self.post_json(
            &format!(
                "/api/approvals/{}/resolve",
                encode_query_component(approval_id)
            ),
            &serde_json::json!({"allow":allow}),
        )
    }

    pub fn answer_input(
        &self,
        session_id: &str,
        request_id: &str,
        answer: Option<&str>,
    ) -> Result<Value, DaemonClientError> {
        self.post_json(
            &format!("/api/sessions/{session_id}/input"),
            &serde_json::json!({"request_id":request_id,"answer":answer}),
        )
    }

    pub fn steer(&self, session_id: &str, message: &str) -> Result<Value, DaemonClientError> {
        self.post_json(
            &format!("/api/sessions/{session_id}/steer"),
            &serde_json::json!({"message":message}),
        )
    }

    pub fn cancel_session(&self, session_id: &str) -> Result<Value, DaemonClientError> {
        self.post_json(
            &format!("/api/sessions/{session_id}/cancel"),
            &serde_json::json!({}),
        )
    }

    pub fn run_status(
        &self,
        session_id: &str,
        request_id: &str,
    ) -> Result<RunRequestStatus, DaemonClientError> {
        self.get_json(&format!(
            "/api/sessions/{session_id}/runs/{}",
            encode_query_component(request_id)
        ))
    }

    pub fn acknowledge_interrupted_run(
        &self,
        session_id: &str,
        request_id: &str,
        client_id: &str,
        replacement_request_id: &str,
        history_reviewed: bool,
        tool_evidence_reviewed: bool,
        workspace_reviewed: bool,
        external_systems_reviewed: bool,
    ) -> Result<Value, DaemonClientError> {
        self.post_json(
            &format!(
                "/api/sessions/{session_id}/runs/{}/recovery-ack",
                encode_query_component(request_id)
            ),
            &serde_json::json!({
                "client_id": client_id,
                "replacement_request_id": replacement_request_id,
                "history_reviewed": history_reviewed,
                "tool_evidence_reviewed": tool_evidence_reviewed,
                "workspace_reviewed": workspace_reviewed,
                "external_systems_reviewed": external_systems_reviewed,
            }),
        )
    }

    pub fn event_page(
        &self,
        session_id: &str,
        after: u64,
        limit: usize,
    ) -> Result<EventPage, DaemonClientError> {
        self.read_event_page(session_id, after, limit)
    }

    fn read_event_page<E: serde::de::DeserializeOwned>(
        &self,
        session_id: &str,
        after: u64,
        limit: usize,
    ) -> Result<EventPage<E>, DaemonClientError> {
        let limit = limit.clamp(1, 2_000);
        self.get_json(&format!(
            "/api/sessions/{session_id}/events/history?after={after}&limit={limit}"
        ))
    }

    pub fn canonical_event_page(
        &self,
        session_id: &blora_types::SessionId,
        after: u64,
        limit: usize,
    ) -> Result<EventPage<blora_events::EventEnvelope>, DaemonClientError> {
        self.read_event_page(session_id.as_str(), after, limit)
    }

    pub fn subscribe_events(&self, session_id: String, after: u64) -> Receiver<EventStreamMessage> {
        let (sender, receiver) = mpsc::sync_channel(128);
        let base_url = self.base_url.clone();
        let bearer_token = self.bearer_token.clone();
        let agent = self.agent.clone();
        thread::spawn(move || {
            let mut cursor = after;
            loop {
                let address = format!("{base_url}/api/sessions/{session_id}/events?after={cursor}");
                let mut reconnect_from_cursor = false;
                let result = (|| -> Result<(), String> {
                    let mut request = agent.get(&address).set("Accept", "text/event-stream");
                    if let Some(token) = bearer_token.as_deref() {
                        request = request.set("Authorization", &format!("Bearer {token}"));
                    }
                    let response = match request.call() {
                        Ok(response) => response,
                        Err(ureq::Error::Status(status, _)) => {
                            return Err(format!("SSE returned HTTP {status}"));
                        }
                        Err(error) => return Err(error.to_string()),
                    };
                    let mut reader = BufReader::new(response.into_reader());
                    loop {
                        let mut line = String::new();
                        match reader.read_line(&mut line) {
                            Ok(0) => return Err("SSE connection closed".to_owned()),
                            Ok(_) => {}
                            Err(error) => return Err(error.to_string()),
                        }
                        if let Some(data) = line.strip_prefix("data:") {
                            let value: Value = serde_json::from_str(data.trim())
                                .map_err(|error| error.to_string())?;
                            match deliver_event(&sender, value, &mut cursor) {
                                EventDelivery::Delivered => {}
                                EventDelivery::Backpressure => {
                                    reconnect_from_cursor = true;
                                    return Err(String::new());
                                }
                                EventDelivery::ReceiverClosed => return Ok(()),
                            }
                        }
                    }
                })();
                if let Err(error) = result {
                    if !reconnect_from_cursor {
                        match sender.try_send(EventStreamMessage::Disconnected(error)) {
                            Ok(()) => {}
                            Err(mpsc::TrySendError::Full(_)) => {}
                            Err(mpsc::TrySendError::Disconnected(_)) => break,
                        }
                    }
                    thread::sleep(Duration::from_millis(500));
                } else {
                    break;
                }
            }
        });
        receiver
    }

    pub fn connect_session(&self, session_id: &str) -> Result<ClientLease, DaemonClientError> {
        self.post_empty_json(&format!("/api/sessions/{session_id}/clients"))
    }

    pub fn heartbeat(
        &self,
        session_id: &str,
        client_id: &str,
    ) -> Result<ClientLease, DaemonClientError> {
        self.post_empty_json(&format!("/api/sessions/{session_id}/clients/{client_id}"))
    }

    pub fn exit_session(
        &self,
        session_id: &str,
        client_id: &str,
        decision: &str,
    ) -> Result<Value, DaemonClientError> {
        self.post_json(
            &format!("/api/sessions/{session_id}/clients/{client_id}/exit"),
            &serde_json::json!({"decision":decision}),
        )
    }

    pub fn leave(&self, session_id: &str, client_id: &str) -> Result<Value, DaemonClientError> {
        self.delete_json(&format!(
            "/api/sessions/{session_id}/clients/{client_id}/leave"
        ))
    }

    fn get_json<T: for<'de> Deserialize<'de>>(&self, path: &str) -> Result<T, DaemonClientError> {
        let mut request = self.agent.get(&format!("{}{path}", self.base_url));
        if let Some(token) = &self.bearer_token {
            request = request.set("Authorization", &format!("Bearer {token}"));
        }
        self.decode(request.call())
    }

    fn post_json<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        body: &Value,
    ) -> Result<T, DaemonClientError> {
        let mut request = self.agent.post(&format!("{}{path}", self.base_url));
        if let Some(token) = &self.bearer_token {
            request = request.set("Authorization", &format!("Bearer {token}"));
        }
        self.decode(request.send_json(body))
    }

    fn put_json<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        body: &Value,
    ) -> Result<T, DaemonClientError> {
        let mut request = self.agent.put(&format!("{}{path}", self.base_url));
        if let Some(token) = &self.bearer_token {
            request = request.set("Authorization", &format!("Bearer {token}"));
        }
        self.decode(request.send_json(body))
    }

    fn post_empty_json<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
    ) -> Result<T, DaemonClientError> {
        let mut request = self.agent.post(&format!("{}{path}", self.base_url));
        if let Some(token) = &self.bearer_token {
            request = request.set("Authorization", &format!("Bearer {token}"));
        }
        self.decode(request.send_string("{}"))
    }

    fn delete_json<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
    ) -> Result<T, DaemonClientError> {
        let mut request = self
            .agent
            .request("DELETE", &format!("{}{path}", self.base_url));
        if let Some(token) = &self.bearer_token {
            request = request.set("Authorization", &format!("Bearer {token}"));
        }
        self.decode(request.call())
    }

    fn decode<T: for<'de> Deserialize<'de>>(
        &self,
        response: Result<ureq::Response, ureq::Error>,
    ) -> Result<T, DaemonClientError> {
        let response = match response {
            Ok(response) => response,
            Err(ureq::Error::Status(status, response)) => {
                return Err(DaemonClientError::Http {
                    status,
                    message: response.into_string().unwrap_or_default(),
                });
            }
            Err(error) => return Err(DaemonClientError::Transport(error.to_string())),
        };
        response
            .into_json()
            .map_err(|error| DaemonClientError::Decode(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_editor_workspace_client_uses_session_scoped_authenticated_routes() {
        use std::io::Write;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for (path, body) in [
                (
                    "GET /health",
                    r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist"]}"#,
                ),
                (
                    "GET /api/sessions/ses_editor/tui/editor-workspace",
                    r#"{"state":"{\"version\":1,\"documents\":[],\"active\":null}"}"#,
                ),
                (
                    "PUT /api/sessions/ses_editor/tui/editor-workspace",
                    r#"{"saved":true,"session_id":"ses_editor"}"#,
                ),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_http_request(&mut stream);
                assert!(
                    request.starts_with(&format!("{path} HTTP/1.1")),
                    "{request}"
                );
                if path.contains("/api/") {
                    assert!(
                        request
                            .to_ascii_lowercase()
                            .contains("authorization: bearer editor-token")
                    );
                }
                if path.starts_with("PUT") {
                    let body: Value =
                        serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
                    let state: Value =
                        serde_json::from_str(body["state"].as_str().unwrap()).unwrap();
                    assert_eq!(state["version"], 1);
                    assert_eq!(state["documents"], serde_json::json!([]));
                }
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let client =
            DaemonClient::connect_with_token(endpoint, Some("editor-token".to_owned())).unwrap();
        let state = client
            .session_editor_workspace("ses_editor")
            .unwrap()
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&state).unwrap()["version"], 1);
        let result = client
            .update_session_editor_workspace("ses_editor", &state)
            .unwrap();
        assert_eq!(result["saved"], true);
        server.join().unwrap();
    }

    #[test]
    fn session_summary_contract_requires_backend_identity_fields() {
        let valid = serde_json::json!({
            "id":"ses_test",
            "title":"test",
            "workspace_path":"/workspace",
            "mode":"code",
            "status":"active",
            "updated_at":"2026-11-26T00:00:00Z",
            "last_sequence":7
        });
        let summary: DaemonSessionSummary = serde_json::from_value(valid.clone()).unwrap();
        assert_eq!(summary.id, "ses_test");
        assert_eq!(summary.last_sequence, 7);
        for malformed in [
            serde_json::json!({"id":"ses_test","title":"test","mode":"code","status":"active","updated_at":"now","last_sequence":7}),
            serde_json::json!({"id":"ses_test","title":"test","workspace_path":"/workspace","mode":"code","updated_at":"now","last_sequence":7}),
            serde_json::json!({"id":"ses_test","title":"test","workspace_path":"/workspace","mode":"code","status":"active","updated_at":"now","last_sequence":"7"}),
        ] {
            assert!(serde_json::from_value::<DaemonSessionSummary>(malformed).is_err());
        }
    }

    #[test]
    fn list_session_summaries_fetches_authenticated_rows() {
        use std::io::Write;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for (path, body) in [
                (
                    "GET /health",
                    r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist"]}"#,
                ),
                (
                    "GET /api/sessions",
                    r#"[{"id":"ses_one","title":"First","workspace_path":"/project/a","mode":"code","status":"active","updated_at":"2026-11-26T00:00:00Z","last_sequence":4},{"id":"ses_two","title":null,"workspace_path":"/project/b","mode":"work","status":"archived","updated_at":"2026-11-26T00:00:01Z","last_sequence":0}]"#,
                ),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_http_request(&mut stream);
                assert!(
                    request.starts_with(&format!("{path} HTTP/1.1")),
                    "{request}"
                );
                if path.starts_with("GET /api/") {
                    assert!(
                        request
                            .to_ascii_lowercase()
                            .contains("authorization: bearer list-token")
                    );
                }
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let client =
            DaemonClient::connect_with_token(endpoint, Some("list-token".to_owned())).unwrap();
        let rows = client.list_session_summaries().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "ses_one");
        assert_eq!(rows[0].workspace_path, "/project/a");
        assert_eq!(rows[0].last_sequence, 4);
        assert_eq!(rows[1].status, "archived");
        server.join().unwrap();
    }

    fn read_http_request(stream: &mut std::net::TcpStream) -> String {
        use std::io::Read;
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\r\n\r\n") {
            let mut byte = [0u8; 1];
            stream.read_exact(&mut byte).unwrap();
            bytes.push(byte[0]);
        }
        let headers = String::from_utf8_lossy(&bytes);
        let content_length = headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        let body_start = bytes.len();
        bytes.resize(body_start + content_length, 0);
        stream.read_exact(&mut bytes[body_start..]).unwrap();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn event_history_rejects_missing_sequence_or_event_type() {
        assert!(
            serde_json::from_value::<DaemonEvent>(serde_json::json!({
                "type":"message.created",
                "payload":{}
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<DaemonEvent>(serde_json::json!({
                "sequence":4,
                "payload":{}
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<DaemonEvent>(serde_json::json!({
                "sequence":4,
                "type":"message.created",
                "payload":{}
            }))
            .is_ok()
        );
    }

    #[test]
    fn rejects_non_loopback_before_network_access() {
        let endpoint: SocketAddr = "192.0.2.1:8787".parse().unwrap();
        assert!(matches!(
            DaemonClient::connect(endpoint),
            Err(DaemonClientError::NonLoopback)
        ));
    }

    #[test]
    fn approvals_answers_and_steer_use_the_daemon_api_with_bearer() {
        use std::io::Write;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for (index, (method_path, response_body)) in [
                (
                    "GET /health",
                    r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist"]}"#,
                ),
                ("GET /api/approvals?session=ses_test%26other%3D1", "[]"),
                (
                    "POST /api/approvals/apr_test%2Fother%3Fx/resolve",
                    r#"{"resolved":"apr_test","allow":true}"#,
                ),
                ("POST /api/sessions/ses_test/input", r#"{"answered":true}"#),
                ("POST /api/sessions/ses_test/input", r#"{"answered":true}"#),
                ("POST /api/sessions/ses_test/steer", r#"{"queued":true}"#),
            ].into_iter().enumerate() {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_http_request(&mut stream);
                assert!(request.starts_with(&format!("{method_path} HTTP/1.1")));
                if method_path.ends_with("/input") {
                    let (_, body) = request.split_once("\r\n\r\n").unwrap();
                    let body: Value = serde_json::from_str(body).unwrap();
                    assert_eq!(body["request_id"], "ask_test");
                    if index == 3 {
                        assert_eq!(body["answer"], "answer");
                    } else {
                        assert_eq!(body.get("answer"), Some(&Value::Null));
                    }
                }
                assert!(
                    request
                        .to_ascii_lowercase()
                        .contains("authorization: bearer daemon-token")
                );
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", response_body.len(), response_body).unwrap();
            }
        });
        let client =
            DaemonClient::connect_with_token(endpoint, Some("daemon-token".to_owned())).unwrap();
        assert!(
            client
                .pending_approvals("ses_test&other=1")
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            client.resolve_approval("apr_test/other?x", true).unwrap()["allow"],
            true
        );
        use crate::session_actions::SessionInputBackend;
        assert!(client.submit_answer("invalid", "ask_test", None).is_err());
        client
            .submit_answer("ses_test", "ask_test", Some("answer"))
            .unwrap();
        client.submit_answer("ses_test", "ask_test", None).unwrap();
        assert_eq!(
            client.steer("ses_test", "next turn").unwrap()["queued"],
            true
        );
        server.join().unwrap();
    }

    #[test]
    fn create_session_uses_daemon_and_preserves_optional_title() {
        use std::io::Write;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for (expected, body, expected_title) in [
                (
                    "GET /health",
                    r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist"]}"#,
                    None,
                ),
                (
                    "POST /api/sessions",
                    r#"{"id":"ses_created","title":"New work","workspace_path":"/workspace","run_status":null}"#,
                    Some("New work"),
                ),
                (
                    "POST /api/sessions",
                    r#"{"id":"ses_untitled","title":null,"workspace_path":"/workspace","run_status":null}"#,
                    None,
                ),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_http_request(&mut stream);
                assert!(request.starts_with(expected));
                if expected.starts_with("POST") {
                    assert!(
                        request
                            .to_ascii_lowercase()
                            .contains("authorization: bearer create-token")
                    );
                    let body = request.split_once("\r\n\r\n").unwrap().1;
                    let actual_title = serde_json::from_str::<Value>(body).unwrap()["title"]
                        .as_str()
                        .map(str::to_owned);
                    assert_eq!(actual_title.as_deref(), expected_title);
                }
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let client =
            DaemonClient::connect_with_token(endpoint, Some("create-token".to_owned())).unwrap();
        let session = client.create_session(Some("New work")).unwrap();
        assert_eq!(session["id"], "ses_created");
        let untitled = client.create_session(None).unwrap();
        assert_eq!(untitled["id"], "ses_untitled");
        assert!(untitled["title"].is_null());
        server.join().unwrap();
    }

    #[test]
    fn session_lifecycle_methods_use_authenticated_daemon_endpoints() {
        use std::io::Write;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let cases = [
                ("GET /health", None),
                ("POST /api/sessions", Some(("workspace", "/repo"))),
                (
                    "POST /api/sessions/ses_test/harness",
                    Some(("harness", "blora")),
                ),
                (
                    "POST /api/sessions/ses_test/routing",
                    Some(("provider", "openai")),
                ),
                ("POST /api/sessions/ses_test/mode", Some(("mode", "agent"))),
                ("POST /api/sessions/ses_test/fork", None),
                ("POST /api/sessions/ses_test/archive", None),
                ("POST /api/sessions/ses_test/resume", None),
            ];
            for (path, expected_field) in cases {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_http_request(&mut stream);
                assert!(
                    request.starts_with(&format!("{path} HTTP/1.1")),
                    "{request}"
                );
                if path != "GET /health" {
                    assert!(
                        request
                            .to_ascii_lowercase()
                            .contains("authorization: bearer lifecycle-token")
                    );
                }
                if let Some((key, value)) = expected_field {
                    let body: Value =
                        serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
                    assert_eq!(body[key], value);
                    if path == "POST /api/sessions/ses_test/routing" {
                        assert_eq!(body["model"], "gpt-test");
                    }
                }
                let body = if path == "GET /health" {
                    r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist"]}"#
                } else {
                    r#"{"id":"ses_test","run_status":null}"#
                };
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let client =
            DaemonClient::connect_with_token(endpoint, Some("lifecycle-token".to_owned())).unwrap();
        client
            .create_session_with_options(Some("work"), Some("/repo"), Some("agent"))
            .unwrap();
        client.set_session_harness("ses_test", "blora").unwrap();
        client
            .set_session_routing("ses_test", "openai", "gpt-test")
            .unwrap();
        client.set_session_mode("ses_test", "agent").unwrap();
        client.fork_session("ses_test").unwrap();
        client.archive_session("ses_test").unwrap();
        client.resume_session("ses_test").unwrap();
        server.join().unwrap();
    }

    #[test]
    fn task_client_lists_and_mutates_tasks_through_authenticated_endpoints() {
        use std::io::Write;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let cases = [
                ("GET /health", false),
                ("GET /api/tasks?session=ses_task", true),
                ("POST /api/tasks/task_1/pause", true),
                ("POST /api/tasks/task_1/resume", true),
                ("POST /api/tasks/task_1/cancel", true),
            ];
            for (path, authenticated) in cases {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_http_request(&mut stream);
                assert!(
                    request.starts_with(&format!("{path} HTTP/1.1")),
                    "{request}"
                );
                if authenticated {
                    assert!(
                        request
                            .to_ascii_lowercase()
                            .contains("authorization: bearer task-token")
                    );
                }
                let body = match path {
                    "GET /health" => {
                        r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist"]}"#
                    }
                    "GET /api/tasks?session=ses_task" => {
                        r#"[{"id":"task_1","title":"Backup","status":"pending","session_id":"ses_task","attempt":0,"cron":null}]"#
                    }
                    _ => r#"{"ok":true}"#,
                };
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let client =
            DaemonClient::connect_with_token(endpoint, Some("task-token".to_owned())).unwrap();
        let tasks = client.list_tasks(Some("ses_task")).unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].id, "task_1");
        assert_eq!(tasks[0].status, "pending");
        assert_eq!(client.pause_task("task_1").unwrap()["ok"], true);
        assert_eq!(client.resume_task("task_1").unwrap()["ok"], true);
        assert_eq!(client.cancel_task("task_1").unwrap()["ok"], true);
        server.join().unwrap();
    }

    #[test]
    fn workspace_client_encodes_session_and_file_paths() {
        use std::io::Write;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for (expected, body) in [
                (
                    "GET /health",
                    r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist"]}"#,
                ),
                (
                    "GET /api/workspace?session=ses_work",
                    r#"{"path":"/repo","entries":[]}"#,
                ),
                (
                    "GET /api/workspace/list?session=ses_work&path=src%20file",
                    r#"{"path":"src file","entries":[]}"#,
                ),
                (
                    "GET /api/workspace/file?session=ses_work&path=src%2Fmain%20file.rs",
                    r#"{"path":"src/main file.rs","contents":"ok"}"#,
                ),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_http_request(&mut stream);
                assert!(
                    request.starts_with(&format!("{expected} HTTP/1.1")),
                    "{request}"
                );
                if expected != "GET /health" {
                    assert!(
                        request
                            .to_ascii_lowercase()
                            .contains("authorization: bearer workspace-token")
                    );
                }
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let client =
            DaemonClient::connect_with_token(endpoint, Some("workspace-token".to_owned())).unwrap();
        assert_eq!(
            client.workspace_snapshot("ses_work").unwrap()["path"],
            "/repo"
        );
        assert_eq!(
            client.workspace_list("ses_work", "src file").unwrap()["path"],
            "src file"
        );
        assert_eq!(
            client
                .workspace_file("ses_work", "src/main file.rs")
                .unwrap()["contents"],
            "ok"
        );
        server.join().unwrap();
    }

    #[test]
    fn workspace_put_client_sends_session_path_and_expected_revision() {
        use std::io::Write;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for (path, body) in [
                (
                    "GET /health",
                    r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist"]}"#,
                ),
                (
                    "PUT /api/workspace/file",
                    r#"{"path":"notes.txt","revision":"new-revision","written":true}"#,
                ),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_http_request(&mut stream);
                assert!(
                    request.starts_with(&format!("{path} HTTP/1.1")),
                    "{request}"
                );
                if path.starts_with("PUT") {
                    assert!(
                        request
                            .to_ascii_lowercase()
                            .contains("authorization: bearer write-token")
                    );
                    let payload: Value =
                        serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
                    assert_eq!(payload["session"], "ses_write");
                    assert_eq!(payload["path"], "notes.txt");
                    assert_eq!(payload["contents"], "updated");
                    assert_eq!(payload["expected_revision"], "old-revision");
                }
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let client =
            DaemonClient::connect_with_token(endpoint, Some("write-token".to_owned())).unwrap();
        let result = client
            .write_workspace_file("ses_write", "notes.txt", "updated", "old-revision")
            .unwrap();
        assert_eq!(result["written"], true);
        assert_eq!(result["revision"], "new-revision");
        server.join().unwrap();
    }

    #[test]
    fn git_read_client_uses_session_scoped_workbench_routes() {
        use std::io::Write;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for (path, body) in [
                (
                    "GET /health",
                    r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist"]}"#,
                ),
                (
                    "GET /api/sessions/ses_git/git/status",
                    r#"{"branch":"main","clean":false}"#,
                ),
                (
                    "GET /api/sessions/ses_git/git/files",
                    r#"{"files":[{"path":"src/lib.rs"}]}"#,
                ),
                (
                    "GET /api/sessions/ses_git/git/diff?file=src%2Fnew%20file.rs",
                    r#"{"diff":"diff --git a/src/new file.rs"}"#,
                ),
                (
                    "GET /api/sessions/ses_git/git/log",
                    r#"{"log":"commit abc"}"#,
                ),
                (
                    "POST /api/sessions/ses_git/git/commit",
                    r#"{"output":"[main 123] viewer commit"}"#,
                ),
                (
                    "POST /api/sessions/ses_git/git/sync",
                    r#"{"output":"Already up to date."}"#,
                ),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_http_request(&mut stream);
                assert!(
                    request.starts_with(&format!("{path} HTTP/1.1")),
                    "{request}"
                );
                if path != "GET /health" {
                    assert!(
                        request
                            .to_ascii_lowercase()
                            .contains("authorization: bearer git-token")
                    );
                }
                if path == "POST /api/sessions/ses_git/git/commit" {
                    let body: Value =
                        serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
                    assert_eq!(body["confirmed"], true);
                    assert_eq!(body["message"], "viewer commit");
                    assert_eq!(body["files"][0], "src/lib.rs");
                }
                if path == "POST /api/sessions/ses_git/git/sync" {
                    let body: Value =
                        serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
                    assert_eq!(body["confirmed"], true);
                    assert_eq!(body["direction"], "push");
                }
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let client =
            DaemonClient::connect_with_token(endpoint, Some("git-token".to_owned())).unwrap();
        assert_eq!(
            client.git_read("ses_git", "status", None).unwrap()["branch"],
            "main"
        );
        assert_eq!(
            client.git_read("ses_git", "files", None).unwrap()["files"][0]["path"],
            "src/lib.rs"
        );
        assert!(
            client
                .git_read("ses_git", "diff", Some("src/new file.rs"))
                .unwrap()["diff"]
                .as_str()
                .unwrap()
                .contains("diff --git")
        );
        assert_eq!(
            client.git_read("ses_git", "log", None).unwrap()["log"],
            "commit abc"
        );
        let output = client
            .git_commit("ses_git", "viewer commit", &["src/lib.rs".to_owned()])
            .unwrap();
        assert!(output["output"].as_str().unwrap().contains("viewer commit"));
        assert!(
            client.git_sync("ses_git", "push").unwrap()["output"]
                .as_str()
                .unwrap()
                .contains("up to date")
        );
        assert!(client.git_sync("ses_git", "invalid").is_err());
        server.join().unwrap();
    }

    #[test]
    fn read_only_runtime_panels_use_daemon_usage_plugins_and_settings() {
        use std::io::Write;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for (path, body) in [
                (
                    "GET /health",
                    r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist"]}"#,
                ),
                (
                    "GET /api/usage?session=ses_usage",
                    r#"{"input_tokens":10,"output_tokens":20,"cached_tokens":3}"#,
                ),
                (
                    "GET /api/usage/activity?limit=8",
                    r#"{"truncated":false,"samples":[{"day":"2026-11-25","model":"model-a","session_id":"ses_usage","input_tokens":10,"output_tokens":20,"cached_tokens":3}],"sessions":[{"id":"ses_usage","created_at":"2026-11-01T00:00:00Z","updated_at":"2026-11-25T00:00:00Z"}]}"#,
                ),
                (
                    "GET /api/usage/activity?limit=1",
                    r#"{"truncated":true,"limit":1}"#,
                ),
                ("GET /api/plugins", r#"{"plugins":["lint"]}"#),
                (
                    "GET /api/settings",
                    r#"{"provider":"openai","model":"gpt-test","has_api_key":true,"plugins":["lint"]}"#,
                ),
                (
                    "GET /api/tui/preferences",
                    r#"{"reduce_motion":false,"message_roles":true,"onboarding_version":0}"#,
                ),
                (
                    "POST /api/tui/preferences",
                    r#"{"reduce_motion":true,"message_roles":false,"onboarding_version":2}"#,
                ),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_http_request(&mut stream);
                assert!(
                    request.starts_with(&format!("{path} HTTP/1.1")),
                    "{request}"
                );
                if path != "GET /health" {
                    assert!(
                        request
                            .to_ascii_lowercase()
                            .contains("authorization: bearer panel-token")
                    );
                }
                if path == "POST /api/tui/preferences" {
                    let body: Value =
                        serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
                    assert_eq!(body["reduce_motion"], true);
                    assert_eq!(body["message_roles"], false);
                    assert_eq!(body["onboarding_version"], 2);
                }
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let client =
            DaemonClient::connect_with_token(endpoint, Some("panel-token".to_owned())).unwrap();
        let usage = client.usage(Some("ses_usage")).unwrap();
        assert_eq!(usage.input_tokens, 10);
        assert_eq!(usage.output_tokens, 20);
        assert_eq!(usage.cached_tokens, 3);
        let activity = client.usage_activity(8).unwrap();
        assert_eq!(activity.samples.len(), 1);
        assert_eq!(activity.samples[0].model, "model-a");
        assert_eq!(activity.samples[0].day.to_string(), "2026-11-25");
        assert_eq!(activity.sessions[0].id, "ses_usage");
        assert!(client.usage_activity(1).is_err());
        assert_eq!(client.plugins().unwrap()["plugins"][0], "lint");
        let settings = client.settings().unwrap();
        assert_eq!(settings["provider"], "openai");
        assert_eq!(settings["has_api_key"], true);
        assert!(settings.get("api_key").is_none());
        let preferences = client.tui_preferences().unwrap();
        assert!(!preferences.reduce_motion);
        assert!(preferences.message_roles);
        assert_eq!(preferences.onboarding_version, 0);
        let preferences = client
            .update_tui_preferences(Some(true), Some(false), Some(2))
            .unwrap();
        assert!(preferences.reduce_motion);
        assert!(!preferences.message_roles);
        assert_eq!(preferences.onboarding_version, 2);
        server.join().unwrap();
    }

    #[test]
    fn remote_picker_backend_preserves_search_cursor_and_preview_sequence() {
        use std::io::Write;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let responses = [
                (
                    "GET /health",
                    r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist"]}"#,
                ),
                (
                    "POST /api/sessions/previews",
                    r#"{"previews":[{"id":"ses_picker","last_sequence":12,"preview":"latest message"}]}"#,
                ),
                (
                    "GET /api/sessions/search?q=needle&limit=20",
                    r#"{"hits":[{"session_id":"ses_picker","title":"Picker","kind":"user","at":"2026-01-01T00:00:00Z","snippet":"needle in message"}],"next_cursor":"cursor-next"}"#,
                ),
                (
                    "GET /api/sessions/search?q=needle&limit=20&cursor=cursor-next",
                    r#"{"hits":[],"next_cursor":null}"#,
                ),
            ];
            for (request_prefix, body) in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_http_request(&mut stream);
                assert!(request.starts_with(request_prefix));
                assert!(
                    request
                        .to_ascii_lowercase()
                        .contains("authorization: bearer picker-token")
                );
                if request_prefix.starts_with("POST") {
                    let body: Value =
                        serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
                    assert_eq!(body["ids"][0], "ses_picker");
                }
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
            }
        });
        let client =
            DaemonClient::connect_with_token(endpoint, Some("picker-token".to_owned())).unwrap();
        let picker_ids = [blora_types::SessionId::parse("ses_picker").unwrap()];
        let previews = crate::session_picker::SessionPickerBackend::session_message_previews(
            &client,
            &picker_ids,
        )
        .unwrap();
        assert_eq!(previews[0].1, 12);
        assert_eq!(previews[0].2.as_deref(), Some("latest message"));
        let (hits, cursor) = crate::session_picker::SessionPickerBackend::session_search_page(
            &client, "needle", 20, None,
        )
        .unwrap();
        assert_eq!(hits[0].snippet, "needle in message");
        assert!(matches!(
            cursor,
            Some(crate::session_picker::SearchCursor::Opaque(_))
        ));
        let (hits, cursor) = crate::session_picker::SessionPickerBackend::session_search_page(
            &client,
            "needle",
            20,
            cursor.as_ref(),
        )
        .unwrap();
        assert!(hits.is_empty());
        assert!(cursor.is_none());
        let runtime_cursor = crate::session_picker::SearchCursor::Runtime {
            at: "2026-01-01T00:00:00Z".to_owned(),
            rowid: 1,
        };
        assert!(
            crate::session_picker::SessionPickerBackend::session_search_page(
                &client,
                "needle",
                20,
                Some(&runtime_cursor),
            )
            .is_err()
        );
        server.join().unwrap();
    }

    #[test]
    fn rejects_daemon_without_session_create_capability() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 2048];
            let _ = stream.read(&mut request).unwrap();
            let body = r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist"]}"#;
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        });
        let error = DaemonClient::connect_with_token(endpoint, None).unwrap_err();
        assert!(error.to_string().contains("sessions.create"));
        server.join().unwrap();
    }

    #[test]
    fn sse_subscription_reconnects_from_the_last_sequence() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 2048];
            let size = stream.read(&mut request).unwrap();
            assert!(String::from_utf8_lossy(&request[..size]).starts_with("GET /health HTTP/1.1"));
            let body = r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist"]}"#;
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            for (expected_path, response) in [
                (
                    "/api/sessions/ses_stream/events?after=3",
                    "data: {\"sequence\":4,\"type\":\"user.message\",\"payload\":{}}\n\n",
                ),
                (
                    "/api/sessions/ses_stream/events?after=4",
                    "data: {\"sequence\":5,\"type\":\"heartbeat\",\"payload\":{}}\n\n",
                ),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0u8; 2048];
                let size = stream.read(&mut request).unwrap();
                let request = String::from_utf8_lossy(&request[..size]);
                assert!(request.starts_with(&format!("GET {expected_path} HTTP/1.1")));
                assert!(
                    request
                        .to_ascii_lowercase()
                        .contains("authorization: bearer stream-token")
                );
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{response}"
                )
                .unwrap();
            }
        });
        let client =
            DaemonClient::connect_with_token(endpoint, Some("stream-token".to_owned())).unwrap();
        let receiver = client.subscribe_events("ses_stream".to_owned(), 3);
        let mut received = Vec::new();
        while received.len() < 2 {
            match receiver.recv_timeout(Duration::from_secs(3)).unwrap() {
                EventStreamMessage::Event(value) => {
                    received.push(value["sequence"].as_u64().unwrap())
                }
                EventStreamMessage::Disconnected(_) => {}
            }
        }
        assert_eq!(received, [4, 5]);
        server.join().unwrap();
    }

    #[test]
    fn sse_control_frames_and_gaps_cannot_skip_the_reconnect_cursor() {
        let (sender, _receiver) = mpsc::sync_channel(8);
        let mut cursor = 7;
        for value in [
            serde_json::json!({"sequence":10,"type":"heartbeat"}),
            serde_json::json!({"sequence":10,"type":"resync_required"}),
            serde_json::json!({"sequence":10,"type":"user.input"}),
        ] {
            assert!(matches!(
                deliver_event(&sender, value, &mut cursor),
                EventDelivery::Delivered
            ));
            assert_eq!(cursor, 7);
        }
        let reset = serde_json::json!({"sequence":3,"type":"snapshot","payload":{"cursor_reset":true,"after":3}});
        assert!(matches!(
            deliver_event(&sender, reset, &mut cursor),
            EventDelivery::Delivered
        ));
        assert_eq!(cursor, 3);
    }

    #[test]
    fn sse_backpressure_does_not_advance_cursor_for_dropped_event() {
        let (sender, _receiver) = mpsc::sync_channel(1);
        let mut cursor = 7;
        assert!(matches!(
            deliver_event(
                &sender,
                serde_json::json!({"sequence":8,"type":"event"}),
                &mut cursor,
            ),
            EventDelivery::Delivered
        ));
        assert_eq!(cursor, 8);
        assert!(matches!(
            deliver_event(
                &sender,
                serde_json::json!({"sequence":9,"type":"event"}),
                &mut cursor,
            ),
            EventDelivery::Backpressure
        ));
        assert_eq!(cursor, 8);
    }

    #[test]
    fn discovery_rejects_non_loopback_endpoint_and_protocol_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let discovery = dir.path().join("daemon.json");
        std::fs::write(
            &discovery,
            br#"{"pid":1,"endpoint":"192.0.2.1:8787","protocol_version":1}"#,
        )
        .unwrap();
        assert!(matches!(
            DaemonClient::connect_discovered(dir.path()),
            Err(DaemonClientError::NonLoopback)
        ));
        std::fs::write(
            &discovery,
            br#"{"pid":1,"endpoint":"127.0.0.1:8787","protocol_version":99}"#,
        )
        .unwrap();
        assert!(matches!(
            DaemonClient::connect_discovered(dir.path()),
            Err(DaemonClientError::VersionMismatch { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn discovered_endpoint_is_verified_before_control_token_is_read_or_sent() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        std::fs::write(
            dir.path().join("daemon.json"),
            serde_json::json!({
                "pid": 1,
                "endpoint": endpoint.to_string(),
                "protocol_version": API_VERSION,
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(dir.path().join("daemon.control"), "sensitive-control-token").unwrap();
        std::fs::set_permissions(
            dir.path().join("daemon.control"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 4096];
            let size = stream.read(&mut request).unwrap();
            let request = String::from_utf8_lossy(&request[..size]);
            assert!(request.starts_with("GET /health HTTP/1.1"));
            assert!(!request.to_ascii_lowercase().contains("authorization:"));
            assert!(!request.contains("sensitive-control-token"));
            let body = r#"{"service":"not-blora","protocol_version":1,"status":"ready","capabilities":[]}"#;
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        });

        let error = DaemonClient::connect_discovered(dir.path()).unwrap_err();
        assert!(matches!(error, DaemonClientError::Decode(_)));
        server.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn discovery_rejects_token_symlink_or_broad_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("daemon.json"),
            br#"{"pid":1,"endpoint":"127.0.0.1:8787","protocol_version":1}"#,
        )
        .unwrap();
        let target = dir.path().join("token-target");
        std::fs::write(&target, "secret").unwrap();
        symlink(&target, dir.path().join("daemon.control")).unwrap();
        assert!(matches!(
            DaemonClient::connect_discovered(dir.path()),
            Err(DaemonClientError::Decode(_))
        ));
        std::fs::remove_file(dir.path().join("daemon.control")).unwrap();
        std::fs::write(dir.path().join("daemon.control"), "secret").unwrap();
        std::fs::set_permissions(
            dir.path().join("daemon.control"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        assert!(matches!(
            DaemonClient::connect_discovered(dir.path()),
            Err(DaemonClientError::Decode(_))
        ));
    }

    #[test]
    fn run_status_encodes_request_id_as_single_path_segment() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for expected_path in ["/health", "/api/sessions/ses_test/runs/req%2Fpart%20one"] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut bytes = [0u8; 4096];
                let size = stream.read(&mut bytes).unwrap();
                let request = String::from_utf8_lossy(&bytes[..size]);
                assert!(request.starts_with(&format!("GET {expected_path} HTTP/1.1")));
                let body = if expected_path == "/health" {
                    r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist"]}"#
                } else {
                    r#"{"session_id":"ses_test","request_id":"req/part one","run_id":"run_test","status":"interrupted"}"#
                };
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let client = DaemonClient::connect_with_token(endpoint, None).unwrap();
        let status = client.run_status("ses_test", "req/part one").unwrap();
        assert_eq!(status.request_id, "req/part one");
        assert_eq!(status.run_id.as_deref(), Some("run_test"));
        assert_eq!(status.status, "interrupted");
        server.join().unwrap();
    }

    #[test]
    fn recovery_acknowledgment_sends_request_binding_and_decodes_audit_receipt() {
        use std::io::Write;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for request_index in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_http_request(&mut stream);
                if request_index == 0 {
                    assert!(request.starts_with("GET /health HTTP/1.1"));
                } else {
                    assert!(request.starts_with(
                        "POST /api/sessions/ses_test/runs/req_old/recovery-ack HTTP/1.1"
                    ));
                    let body: Value =
                        serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
                    assert_eq!(body["client_id"], "client_live");
                    assert_eq!(body["replacement_request_id"], "req_new");
                    assert_eq!(body["history_reviewed"], true);
                    assert_eq!(body["tool_evidence_reviewed"], true);
                    assert_eq!(body["workspace_reviewed"], true);
                    assert_eq!(body["external_systems_reviewed"], true);
                }
                let body = if request_index == 0 {
                    r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist"]}"#
                } else {
                    r#"{"acknowledged":true,"side_effects_verified":false,"sequence":42,"history_reviewed":true,"tool_evidence_reviewed":true,"workspace_reviewed":true,"external_systems_reviewed":true}"#
                };
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let client = DaemonClient::connect_with_token(endpoint, None).unwrap();
        let receipt = client
            .acknowledge_interrupted_run(
                "ses_test",
                "req_old",
                "client_live",
                "req_new",
                true,
                true,
                true,
                true,
            )
            .unwrap();
        assert_eq!(receipt["acknowledged"], true);
        assert_eq!(receipt["side_effects_verified"], false);
        assert_eq!(receipt["sequence"], 42);
        assert_eq!(receipt["history_reviewed"], true);
        assert_eq!(receipt["tool_evidence_reviewed"], true);
        assert_eq!(receipt["workspace_reviewed"], true);
        assert_eq!(receipt["external_systems_reviewed"], true);
        server.join().unwrap();
    }

    #[test]
    fn sends_daemon_bearer_and_limits_event_pages() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for expected_path in [
                "/health",
                "/api/sessions",
                "/api/sessions/ses_test/events/history?after=0&limit=2000",
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut bytes = [0u8; 4096];
                let size = stream.read(&mut bytes).unwrap();
                let request = String::from_utf8_lossy(&bytes[..size]);
                assert!(request.starts_with(&format!("GET {expected_path} HTTP/1.1")));
                if expected_path != "/health" {
                    assert!(
                        request
                            .to_ascii_lowercase()
                            .contains("authorization: bearer daemon-token")
                    );
                }
                let body = if expected_path == "/health" {
                    r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist"]}"#
                } else if expected_path == "/api/sessions" {
                    "[]"
                } else {
                    r#"{"events":[],"after":0,"next_after":0,"has_more":false}"#
                };
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
            }
        });
        let client =
            DaemonClient::connect_with_token(endpoint, Some("daemon-token".to_owned())).unwrap();
        assert!(client.list_sessions().unwrap().is_empty());
        assert_eq!(
            client
                .event_page("ses_test", 0, usize::MAX)
                .unwrap()
                .next_after,
            0
        );
        server.join().unwrap();
    }
}
