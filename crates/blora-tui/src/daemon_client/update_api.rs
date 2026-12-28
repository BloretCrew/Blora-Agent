// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use blora_types::update::{UpdateChannel, UpdateStatus};
use serde_json::{Value, json};

use super::{DaemonClient, DaemonClientError};

impl DaemonClient {
    pub fn update_status(&self) -> Result<UpdateStatus, DaemonClientError> {
        self.get_json("/api/update/status")
    }

    pub fn update_check(
        &self,
        channel: Option<UpdateChannel>,
    ) -> Result<UpdateStatus, DaemonClientError> {
        let body = match channel {
            Some(c) => json!({"channel": c.to_string()}),
            None => json!({}),
        };
        self.post_json("/api/update/check", &body)
    }

    pub fn update_apply(
        &self,
        version: Option<&str>,
        force: bool,
    ) -> Result<Value, DaemonClientError> {
        let body = match version {
            Some(v) => json!({"version": v, "force": force}),
            None => json!({"force": force}),
        };
        self.post_json("/api/update/apply", &body)
    }

    pub fn update_rollback(&self) -> Result<Value, DaemonClientError> {
        self.post_json("/api/update/rollback", &json!({}))
    }

    pub fn update_config(&self, body: &Value) -> Result<UpdateStatus, DaemonClientError> {
        let _: Value = self.put_json("/api/update/config", body)?;
        self.update_status()
    }
}
