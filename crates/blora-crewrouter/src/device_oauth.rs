// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! CrewRouter OAuth device-code flow (kept separate from Bloret PassPort).
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::{Duration, Instant};

use crate::{CrewError, OAuthCredential, normalize_base_url};

pub const CLIENT_ID: &str = "blora-agent";
pub const DEFAULT_SCOPE: &str = "models:read keys:read keys:write";
pub const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub verification_uri_complete: String,
    pub expires_in: u64,
    pub interval: u64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PollResult {
    Pending,
    SlowDown,
    Authorized(OAuthCredential),
}
fn form(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
fn json_response(
    response: Result<ureq::Response, ureq::Error>,
) -> std::result::Result<Value, CrewError> {
    let response = response.map_err(|e| match e {
        ureq::Error::Status(status, res) => {
            let body = res.into_string().unwrap_or_default();
            let value: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            CrewError {
                status,
                code: value
                    .get("error")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                message: value
                    .get("error_description")
                    .or_else(|| value.get("error"))
                    .and_then(Value::as_str)
                    .unwrap_or("OAuth request rejected")
                    .to_owned(),
            }
        }
        ureq::Error::Transport(e) => CrewError {
            status: 0,
            code: None,
            message: format!("Network error: {e}"),
        },
    })?;
    response.into_json().map_err(|e| CrewError {
        status: 0,
        code: None,
        message: e.to_string(),
    })
}
fn post_form(base: &str, path: &str, body: &str) -> std::result::Result<Value, CrewError> {
    let url = format!("{}{}", base, path);
    let result = ureq::post(&url)
        .set("Content-Type", "application/x-www-form-urlencoded")
        .set("Accept", "application/json")
        .set("Origin", base)
        .set("Referer", &format!("{base}/"))
        .timeout(std::time::Duration::from_secs(10))
        .send_string(body);
    json_response(result)
}
pub fn request_device_code(base_url: &str) -> std::result::Result<DeviceCode, CrewError> {
    let base = normalize_base_url(base_url).map_err(|e| CrewError {
        status: 0,
        code: None,
        message: e.to_string(),
    })?;
    let body = format!(
        "client_id={}&scope={}",
        form(CLIENT_ID),
        form(DEFAULT_SCOPE)
    );
    let value = post_form(&base, "/oauth/device/authorize", &body)?;
    serde_json::from_value(value).map_err(|e| CrewError {
        status: 0,
        code: None,
        message: format!("Invalid device authorization response: {e}"),
    })
}
pub fn poll_device_code(
    base_url: &str,
    device: &DeviceCode,
) -> std::result::Result<PollResult, CrewError> {
    let base = normalize_base_url(base_url).map_err(|e| CrewError {
        status: 0,
        code: None,
        message: e.to_string(),
    })?;
    let body = format!(
        "client_id={}&device_code={}&grant_type={}",
        form(CLIENT_ID),
        form(&device.device_code),
        form(DEVICE_GRANT)
    );
    match post_form(&base, "/oauth/token", &body) {
        Ok(v) => {
            let access = v
                .get("access_token")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| CrewError {
                    status: 0,
                    code: None,
                    message: "OAuth response omitted access_token".into(),
                })?
                .to_owned();
            let refresh = v
                .get("refresh_token")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let expires = v
                .get("expires_in")
                .and_then(Value::as_i64)
                .map(|n| chrono::Utc::now().timestamp().saturating_add(n));
            let scope = v
                .get("scope")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_SCOPE)
                .to_owned();
            Ok(PollResult::Authorized(OAuthCredential {
                client_id: CLIENT_ID.into(),
                access_token: access,
                refresh_token: refresh,
                expires_at: expires,
                scope,
                api_key_id: v
                    .get("api_key_id")
                    .and_then(Value::as_i64)
                    .map(|id| id.to_string())
                    .or_else(|| {
                        v.get("api_key_id")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    }),
            }))
        }
        Err(e) => match e.code.as_deref() {
            Some("authorization_pending") => Ok(PollResult::Pending),
            Some("slow_down") => Ok(PollResult::SlowDown),
            _ => Err(e),
        },
    }
}
pub fn poll_until_authorized(
    base: &str,
    device: &DeviceCode,
    cancel: &std::sync::atomic::AtomicBool,
) -> std::result::Result<OAuthCredential, CrewError> {
    let deadline = Instant::now() + Duration::from_secs(device.expires_in);
    let mut interval = device.interval.max(1);
    while Instant::now() < deadline {
        let until = Instant::now() + Duration::from_secs(interval);
        while Instant::now() < until {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(CrewError {
                    status: 0,
                    code: Some("cancelled".into()),
                    message: "Device authorization cancelled".into(),
                });
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        match poll_device_code(base, device)? {
            PollResult::Pending => {}
            PollResult::SlowDown => interval = interval.saturating_add(5),
            PollResult::Authorized(token) => return Ok(token),
        }
    }
    Err(CrewError {
        status: 400,
        code: Some("expired_token".into()),
        message: "Device code expired".into(),
    })
}
