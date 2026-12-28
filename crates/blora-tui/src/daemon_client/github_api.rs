// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use super::{DaemonClient, DaemonClientError, encode_query_component};
use serde_json::Value;

impl DaemonClient {
    pub fn github_workflow(&self, session_id: &str) -> Result<Value, DaemonClientError> {
        self.get_json(&format!(
            "/api/github/workflow?session={}",
            encode_query_component(session_id)
        ))
    }

    pub fn preview_github_workflow(
        &self,
        session_id: &str,
        body: &Value,
    ) -> Result<Value, DaemonClientError> {
        self.post_json(
            &format!(
                "/api/github/workflow/preview?session={}",
                encode_query_component(session_id)
            ),
            body,
        )
    }

    pub fn install_github_workflow(
        &self,
        session_id: &str,
        body: &Value,
    ) -> Result<Value, DaemonClientError> {
        self.post_json(
            &format!(
                "/api/github/workflow?session={}",
                encode_query_component(session_id)
            ),
            body,
        )
    }
}
