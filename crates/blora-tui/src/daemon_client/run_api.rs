use super::{
    DaemonClient, DaemonClientError, RunReceipt, RunRequestStatus, encode_query_component,
};

use serde_json::Value;

impl DaemonClient {
    pub fn submit_run(
        &self,
        session_id: &str,
        request_id: &str,
        prompt: &str,
    ) -> Result<RunReceipt, DaemonClientError> {
        self.post_json(
            &format!("/api/sessions/{session_id}/runs"),
            &serde_json::json!({"request_id":request_id,"prompt":prompt}),
        )
    }

    pub(crate) fn submit_main_run(
        &self,
        session_id: &blora_types::SessionId,
        request_id: &str,
        prompt: &str,
        permission: blora_policy::PermissionMode,
        provider: &str,
        model: &str,
    ) -> Result<RunReceipt, DaemonClientError> {
        self.post_json(
            &format!("/api/sessions/{session_id}/runs"),
            &serde_json::json!({
                "request_id": request_id,
                "prompt": prompt,
                "permission_mode": permission.as_str(),
                "confirmed": permission == blora_policy::PermissionMode::Yolo,
                "provider": (!provider.is_empty()).then_some(provider),
                "model": (!model.is_empty()).then_some(model),
            }),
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
}
