// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Authenticated JSON transport primitives for daemon API operations.

use super::*;

impl DaemonClient {
    pub(super) fn get_json<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
    ) -> Result<T, DaemonClientError> {
        let mut request = self.agent.get(&format!("{}{path}", self.base_url));
        if let Some(token) = &self.bearer_token {
            request = request.set("Authorization", &format!("Bearer {token}"));
        }
        self.decode(request.call())
    }

    pub(super) fn post_json<T: for<'de> Deserialize<'de>>(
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

    pub(super) fn put_json<T: for<'de> Deserialize<'de>>(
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

    pub(super) fn post_empty_json<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
    ) -> Result<T, DaemonClientError> {
        let mut request = self.agent.post(&format!("{}{path}", self.base_url));
        if let Some(token) = &self.bearer_token {
            request = request.set("Authorization", &format!("Bearer {token}"));
        }
        self.decode(request.send_string("{}"))
    }

    pub(super) fn delete_json<T: for<'de> Deserialize<'de>>(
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

    pub(super) fn decode<T: for<'de> Deserialize<'de>>(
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
