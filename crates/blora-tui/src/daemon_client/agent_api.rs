// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Authenticated controls for daemon-owned subagents.

use super::{
    AgentListEntry, AgentListResponse, DaemonClient, DaemonClientError, encode_query_component,
};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct AgentMutationResponse {
    pub agent_id: String,
    #[serde(default)]
    pub queued: bool,
    #[serde(default)]
    pub resumed: bool,
    #[serde(default)]
    pub message_id: Option<String>,
    #[serde(default)]
    pub run_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AgentCancelResponse {
    pub agent_id: String,
    pub outcome: AgentCancelOutcome,
    #[serde(default)]
    pub owner_online: Option<bool>,
}

impl AgentCancelResponse {
    #[must_use]
    pub fn cancel_requested(&self) -> bool {
        self.outcome.cancel_requested
    }

    #[must_use]
    pub fn terminal(&self) -> bool {
        self.outcome.status == "already_terminal"
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct AgentCancelOutcome {
    pub status: String,
    pub cancel_requested: bool,
}

impl DaemonClient {
    pub fn list_agent_details(
        &self,
        session_id: &str,
    ) -> Result<Vec<AgentListEntry>, DaemonClientError> {
        let response: AgentListResponse = self.get_json(&format!(
            "/api/sessions/{}/agents",
            encode_query_component(session_id)
        ))?;
        Ok(response.agents)
    }

    pub fn steer_agent(
        &self,
        agent_id: &str,
        message: &str,
    ) -> Result<AgentMutationResponse, DaemonClientError> {
        self.post_json(
            &format!("/api/agents/{}/steer", encode_query_component(agent_id)),
            &serde_json::json!({"message":message}),
        )
    }

    pub fn cancel_agent(&self, agent_id: &str) -> Result<AgentCancelResponse, DaemonClientError> {
        self.post_json(
            &format!("/api/agents/{}/cancel", encode_query_component(agent_id)),
            &serde_json::json!({}),
        )
    }

    pub fn resume_agent(
        &self,
        agent_id: &str,
        prompt: &str,
    ) -> Result<AgentMutationResponse, DaemonClientError> {
        self.post_json(
            &format!("/api/agents/{}/resume", encode_query_component(agent_id)),
            &serde_json::json!({"prompt":prompt}),
        )
    }
}
