// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::io::BufReader;
use std::time::Duration;

use blora_crewrouter::Connection;
use blora_types::{BloraError, CancelToken, Result};
use serde_json::Value;

use crate::{Completion, CompletionRequest, Provider, StreamEvent, http, openai};

/// CrewRouter's OpenAI-compatible gateway. The server-side Key queue is authoritative.
pub struct CrewRouterProvider {
    pub connection: Connection,
    /// Credential file used for OAuth refresh; defaults to the standard config
    /// path when `None`. Embedders and tests may point this elsewhere.
    pub config_path: Option<std::path::PathBuf>,
}

impl CrewRouterProvider {
    #[must_use]
    pub fn new(connection: Connection) -> Self {
        Self {
            connection,
            config_path: None,
        }
    }
}

/// CrewRouter routes an unspecified model through the Key queue.
const DEFAULT_MODEL: &str = "auto";
/// Maximum recovery attempts for token refresh / 401 handling before giving up.
const MAX_RECOVERY_ATTEMPTS: u32 = 3;
const BASE_RETRY_DELAY_MS: u64 = 300;
const REFRESH_SKEW_SECS: i64 = 60;

impl Provider for CrewRouterProvider {
    fn name(&self) -> &str {
        "crewrouter"
    }

    fn default_model(&self) -> Option<&str> {
        Some(DEFAULT_MODEL)
    }

    fn complete(
        &self,
        request: &CompletionRequest,
        cancel: &CancelToken,
        on_event: &mut dyn FnMut(StreamEvent) -> Result<()>,
    ) -> Result<Completion> {
        if cancel.is_cancelled() {
            return Err(BloraError::Cancelled);
        }
        let model = if request.model.is_empty() {
            DEFAULT_MODEL
        } else {
            request.model.as_str()
        };
        let body = openai::chat_completions_body_with_tools(request, model);
        self.send(body, cancel, on_event)
    }
}

impl CrewRouterProvider {
    fn send(
        &self,
        body: Value,
        cancel: &CancelToken,
        on_event: &mut dyn FnMut(StreamEvent) -> Result<()>,
    ) -> Result<Completion> {
        let mut connection = self.prepared_connection(cancel)?;
        let mut recoveries = 0u32;
        loop {
            if cancel.is_cancelled() {
                return Err(BloraError::Cancelled);
            }
            match self.post(&connection, &body) {
                Ok(response) => return finish(response, cancel, on_event),
                Err(error)
                    if connection.oauth.is_some()
                        && matches!(error.as_ref(), ureq::Error::Status(401, _)) =>
                {
                    if recoveries >= MAX_RECOVERY_ATTEMPTS {
                        return Err(login_expired());
                    }
                    recoveries += 1;
                    let used = bearer_token(&connection).unwrap_or_default().to_owned();
                    // Another process may have refreshed while this request was in
                    // flight (adopt its credential), or the server rejected an
                    // access token that is not yet near local expiry (force a
                    // fresh exchange rather than failing straight away).
                    match self.refresh_after_unauthorized(&used, cancel)? {
                        Some(refreshed) => {
                            let unchanged = bearer_token(&refreshed) == Some(used.as_str());
                            connection = refreshed;
                            if unchanged
                                && sleep_cancellable(retry_delay(recoveries - 1, None), cancel)
                            {
                                return Err(BloraError::Cancelled);
                            }
                        }
                        None => {
                            if recoveries >= MAX_RECOVERY_ATTEMPTS {
                                return Err(login_expired());
                            }
                            if sleep_cancellable(retry_delay(recoveries - 1, None), cancel) {
                                return Err(BloraError::Cancelled);
                            }
                        }
                    }
                }
                Err(error) => return Err(http::map_error(*error)),
            }
        }
    }

    fn prepared_connection(&self, cancel: &CancelToken) -> Result<Connection> {
        if self.connection.oauth.is_none() {
            return Ok(self.connection.clone());
        }
        let mut last_error = None;
        for attempt in 0..MAX_RECOVERY_ATTEMPTS {
            let result = match self.config_path.as_deref() {
                Some(path) => {
                    blora_crewrouter::ensure_fresh_at(path, &self.connection, REFRESH_SKEW_SECS)
                }
                None => blora_crewrouter::ensure_fresh(&self.connection, REFRESH_SKEW_SECS),
            };
            match result {
                Ok(connection) => return Ok(connection),
                Err(error) if is_transient_refresh_error(&error) => {
                    if cancel.is_cancelled() {
                        return Err(BloraError::Cancelled);
                    }
                    if attempt + 1 < MAX_RECOVERY_ATTEMPTS
                        && sleep_cancellable(retry_delay(attempt, Some(&error)), cancel)
                    {
                        return Err(BloraError::Cancelled);
                    }
                    last_error = Some(error);
                }
                Err(_) => return Err(login_expired()),
            }
        }
        Err(refresh_failed(last_error))
    }

    /// Force a token exchange after a 401, with short cancellable retries on
    /// transient failures (network errors, timeouts, 429/5xx, refresh lock
    /// contention). Hard grant rejections fail immediately with a re-login prompt.
    fn refresh_after_unauthorized(
        &self,
        used_access_token: &str,
        cancel: &CancelToken,
    ) -> Result<Option<Connection>> {
        let mut last_error = None;
        for attempt in 0..MAX_RECOVERY_ATTEMPTS {
            let result = match self.config_path.as_deref() {
                Some(path) => {
                    blora_crewrouter::refresh_connection_forced_at(path, used_access_token)
                }
                None => blora_crewrouter::refresh_connection_forced(used_access_token),
            };
            match result {
                Ok(connection) => return Ok(connection),
                Err(error) if is_transient_refresh_error(&error) => {
                    if cancel.is_cancelled() {
                        return Err(BloraError::Cancelled);
                    }
                    if attempt + 1 < MAX_RECOVERY_ATTEMPTS
                        && sleep_cancellable(retry_delay(attempt, Some(&error)), cancel)
                    {
                        return Err(BloraError::Cancelled);
                    }
                    last_error = Some(error);
                }
                Err(_) => return Err(login_expired()),
            }
        }
        Err(refresh_failed(last_error))
    }

    fn post(
        &self,
        connection: &Connection,
        body: &Value,
    ) -> std::result::Result<ureq::Response, Box<ureq::Error>> {
        let url = chat_completions_url(&connection.base_url);
        let mut request = http::agent()
            .post(&url)
            .set("Content-Type", "application/json")
            .set("Accept", "text/event-stream")
            .set("x-crewrouter-client", "blora")
            .set("User-Agent", "blora-agent/0.1");
        if let Some(token) = bearer_token(connection) {
            request = request.set("Authorization", &format!("Bearer {token}"));
        }
        request.send_json(body.clone()).map_err(Box::new)
    }
}

fn finish(
    response: ureq::Response,
    cancel: &CancelToken,
    on_event: &mut dyn FnMut(StreamEvent) -> Result<()>,
) -> Result<Completion> {
    let _request_id = response
        .header("x-crewrouter-request-id")
        .map(str::to_owned);
    let _signature = response.header("x-crewrouter-signature").map(str::to_owned);
    openai::parse_sse(BufReader::new(response.into_reader()), cancel, on_event)
}

fn bearer_token(connection: &Connection) -> Option<&str> {
    connection
        .oauth
        .as_ref()
        .map(|oauth| oauth.access_token.as_str())
        .filter(|token| !token.is_empty())
        .or_else(|| (!connection.api_key.is_empty()).then_some(connection.api_key.as_str()))
}

fn login_expired() -> BloraError {
    BloraError::provider(
        "HTTP 401: CrewRouter 登录已过期或被撤销，请重新登录（blora connect login）",
    )
}

fn is_transient_refresh_error(error: &BloraError) -> bool {
    blora_crewrouter::is_transient_refresh_error(error)
}

fn retry_delay(attempt: u32, error: Option<&BloraError>) -> Duration {
    if let Some(secs) = error.and_then(crate::retry::retry_after_secs) {
        return Duration::from_secs(secs.min(10)).max(Duration::from_millis(BASE_RETRY_DELAY_MS));
    }
    Duration::from_millis(BASE_RETRY_DELAY_MS * (1u64 << attempt.min(4)))
}

fn refresh_failed(last_error: Option<BloraError>) -> BloraError {
    match last_error {
        Some(error) => BloraError::provider(format!(
            "CrewRouter 刷新登录失败（已重试 {MAX_RECOVERY_ATTEMPTS} 次）：{error}"
        )),
        None => login_expired(),
    }
}

/// Sleep in short slices so cancellation interrupts retry backoff promptly.
/// Returns `true` when cancelled.
fn sleep_cancellable(total: Duration, cancel: &CancelToken) -> bool {
    let started = std::time::Instant::now();
    while started.elapsed() < total {
        if cancel.is_cancelled() {
            return true;
        }
        let left = total.saturating_sub(started.elapsed());
        std::thread::sleep(Duration::from_millis(50).min(left));
    }
    cancel.is_cancelled()
}

fn chat_completions_url(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    if base.ends_with("/v1") || base.contains("/v1/") {
        format!("{base}/chat/completions")
    } else {
        format!("{base}/v1/chat/completions")
    }
}

#[cfg(test)]
mod tests {
    use super::{Provider, chat_completions_url};

    #[test]
    fn default_model_uses_the_key_queue() {
        let provider = super::CrewRouterProvider::new(blora_crewrouter::Connection {
            base_url: "https://router.example.com".to_owned(),
            api_key: "key".to_owned(),
            key_id: None,
            oauth: None,
            account_username: None,
        });
        assert_eq!(provider.default_model(), Some("auto"));
    }

    #[test]
    fn instance_root_uses_the_versioned_gateway_path() {
        assert_eq!(
            chat_completions_url("https://router.example.com"),
            "https://router.example.com/v1/chat/completions"
        );
        assert_eq!(
            chat_completions_url("https://router.example.com/"),
            "https://router.example.com/v1/chat/completions"
        );
    }

    #[test]
    fn identifies_as_blora_to_crewrouter() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 1024];
            loop {
                let n = stream.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..n]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
            String::from_utf8_lossy(&request).to_ascii_lowercase()
        });

        let provider = super::CrewRouterProvider::new(blora_crewrouter::Connection {
            base_url: format!("http://{addr}"),
            api_key: "key".to_owned(),
            key_id: None,
            oauth: None,
            account_username: None,
        });
        let response = provider
            .post(
                &provider.connection,
                &serde_json::json!({"model": "auto", "messages": []}),
            )
            .unwrap();
        assert_eq!(response.status(), 200);

        let request = server.join().unwrap();
        assert!(
            request.contains("x-crewrouter-client: blora"),
            "unexpected CrewRouter client header: {request}"
        );
        assert!(!request.contains("x-crewrouter-client: dsh"), "{request}");
    }

    #[test]
    fn versioned_base_is_not_duplicated() {
        assert_eq!(
            chat_completions_url("https://router.example.com/v1"),
            "https://router.example.com/v1/chat/completions"
        );
    }
}
