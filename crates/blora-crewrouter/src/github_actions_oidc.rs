// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Exchange GitHub Actions OIDC assertions for short-lived CrewRouter gateway
//! tokens. The returned credential is stored in `Connection::oauth` with a
//! synthetic client id and no refresh token so the normal pre-turn and 401
//! refresh hooks can re-exchange a fresh assertion before expiry.

use std::path::Path;
use std::time::Duration;

use blora_types::{BloraError, Result};
use serde::Deserialize;
use serde_json::Value;

use crate::{Connection, OAuthCredential, config_path, normalize_base_url, save_connection_at};

pub const GITHUB_ACTIONS_OIDC_CLIENT_ID: &str = "github-actions-oidc";
const DEFAULT_EXPIRES_IN_SECS: i64 = 600;
const MAX_ASSERTION_LEN: usize = 16_384;

#[derive(Deserialize)]
struct OidcTokenResponse {
    value: String,
}

#[derive(Deserialize)]
struct ExchangeResponse {
    access_token: String,
    #[serde(default)]
    expires_in: Option<i64>,
    #[serde(default)]
    scope: Option<String>,
}

#[must_use]
pub fn is_github_actions_oidc(oauth: &OAuthCredential) -> bool {
    oauth.client_id == GITHUB_ACTIONS_OIDC_CLIENT_ID
}

/// Mask `secret` in GitHub Actions logs when running on a hosted runner.
pub fn mask_for_github_actions(secret: &str) {
    if std::env::var_os("GITHUB_ACTIONS").is_some() && !secret.is_empty() {
        println!("::add-mask::{secret}");
    }
}

#[cfg(test)]
pub(crate) static TEST_RUNNER_OIDC_ENV: std::sync::Mutex<Option<(String, String)>> =
    std::sync::Mutex::new(None);

fn runner_oidc_env() -> Result<(String, String)> {
    #[cfg(test)]
    if let Some(value) = TEST_RUNNER_OIDC_ENV
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
    {
        return Ok(value);
    }
    let url = std::env::var("ACTIONS_ID_TOKEN_REQUEST_URL").map_err(|_| {
        BloraError::Other(
            "GitHub Actions OIDC 请求地址不可用，请为 Job 开启 id-token: write 权限".into(),
        )
    })?;
    let token = std::env::var("ACTIONS_ID_TOKEN_REQUEST_TOKEN").map_err(|_| {
        BloraError::Other(
            "GitHub Actions OIDC 请求令牌不可用，请为 Job 开启 id-token: write 权限".into(),
        )
    })?;
    Ok((url, token))
}

pub fn request_github_oidc_assertion(audience: &str, timeout: Duration) -> Result<String> {
    let (url, token) = runner_oidc_env()?;
    request_github_oidc_assertion_with(audience, &url, &token, timeout)
}

pub fn request_github_oidc_assertion_with(
    audience: &str,
    oidc_request_url: &str,
    oidc_request_token: &str,
    timeout: Duration,
) -> Result<String> {
    if audience.trim().is_empty() {
        return Err(BloraError::Other(
            "GitHub Actions OIDC audience 不能为空".into(),
        ));
    }
    let mut parsed = url::Url::parse(oidc_request_url)
        .map_err(|e| BloraError::Other(format!("GitHub Actions OIDC 请求地址无效：{e}")))?;
    parsed.query_pairs_mut().append_pair("audience", audience);
    let result = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(timeout)
        .build()
        .get(parsed.as_str())
        .set("Authorization", &format!("bearer {oidc_request_token}"))
        .set("Accept", "application/json")
        .call();
    let response = match result {
        Ok(response) => response,
        Err(ureq::Error::Status(status, _)) => {
            return Err(BloraError::Other(format!(
                "向 GitHub 请求 OIDC assertion 失败（HTTP {status}）"
            )));
        }
        Err(ureq::Error::Transport(error)) => {
            return Err(BloraError::Other(format!(
                "连接 GitHub OIDC 服务失败：{error}"
            )));
        }
    };
    let token: OidcTokenResponse = response
        .into_json()
        .map_err(|e| BloraError::Other(format!("GitHub OIDC 响应无法解析：{e}")))?;
    if token.value.is_empty() || token.value.len() > MAX_ASSERTION_LEN {
        return Err(BloraError::Other(
            "GitHub OIDC 响应缺少有效 assertion".into(),
        ));
    }
    mask_for_github_actions(&token.value);
    Ok(token.value)
}

pub fn exchange_github_actions_oidc(base_url: &str, timeout: Duration) -> Result<OAuthCredential> {
    let (oidc_url, oidc_token) = runner_oidc_env()?;
    exchange_github_actions_oidc_with(base_url, &oidc_url, &oidc_token, timeout)
}

pub fn exchange_github_actions_oidc_with(
    base_url: &str,
    oidc_request_url: &str,
    oidc_request_token: &str,
    timeout: Duration,
) -> Result<OAuthCredential> {
    let base = normalize_base_url(base_url)?;
    let assertion = request_github_oidc_assertion_with(
        &format!("{base}/oauth/github-actions"),
        oidc_request_url,
        oidc_request_token,
        timeout,
    )?;
    let body = serde_json::json!({ "assertion": assertion }).to_string();
    let endpoint = format!("{base}/oauth/github-actions");
    let result = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(timeout)
        .build()
        .post(&endpoint)
        .set("Content-Type", "application/json")
        .set("Accept", "application/json")
        .send_string(&body);
    let response = match result {
        Ok(response) => response,
        Err(ureq::Error::Status(status, response)) => {
            let code = response
                .into_string()
                .ok()
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .and_then(|value| {
                    value
                        .get("error")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .filter(|code| {
                    !code.is_empty() && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                })
                .map(|code| format!("：{code}"))
                .unwrap_or_default();
            let hint = match status {
                404 => "（CrewRouter 未开启 githubActionsOidc，或 audience/publicOrigin 不匹配）",
                401 => {
                    "（OIDC assertion 被信任策略拒绝：请检查 eventName/eventNames 是否包含当前事件，以及 repositories/refs/workflows/subjects 是否精确匹配）"
                }
                403 => "（CrewRouter 指定 userId 下没有可用且带 gateway.chat 权限的 API Key）",
                429 => "（兑换请求触发限流，请稍后重试）",
                _ => "",
            };
            return Err(BloraError::Other(format!(
                "CrewRouter OIDC 换 token 失败（HTTP {status}{code}）{hint}"
            )));
        }
        Err(ureq::Error::Transport(error)) => {
            return Err(BloraError::Other(format!(
                "连接 CrewRouter OIDC 端点失败（network error）：{error}"
            )));
        }
    };
    let exchange: ExchangeResponse = response
        .into_json()
        .map_err(|e| BloraError::Other(format!("CrewRouter OIDC 响应无法解析：{e}")))?;
    if exchange.access_token.is_empty() {
        return Err(BloraError::Other(
            "CrewRouter OIDC 响应缺少 access_token".into(),
        ));
    }
    mask_for_github_actions(&exchange.access_token);
    let expires_in = exchange
        .expires_in
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_EXPIRES_IN_SECS);
    Ok(OAuthCredential {
        client_id: GITHUB_ACTIONS_OIDC_CLIENT_ID.into(),
        access_token: exchange.access_token,
        refresh_token: None,
        expires_at: Some(chrono::Utc::now().timestamp() + expires_in),
        scope: exchange
            .scope
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "gateway:invoke".into()),
        api_key_id: None,
    })
}

/// Exchange once using runner environment variables and persist to the default
/// `crewrouter.json` path. Intended to be called after commenter authorization.
pub fn connect_github_actions_oidc(base_url: &str) -> Result<Connection> {
    let credential = exchange_github_actions_oidc(base_url, Duration::from_secs(15))?;
    save_oidc_connection_at(&config_path(), base_url, credential)
}

/// Persist an OIDC-exchanged credential as a CrewRouter OAuth connection so
/// `CrewRouterProvider` refreshes it automatically before turns and on 401.
pub fn save_oidc_connection_at(
    path: &Path,
    base_url: &str,
    credential: OAuthCredential,
) -> Result<Connection> {
    if !is_github_actions_oidc(&credential) {
        return Err(BloraError::Other(
            "非 GitHub Actions OIDC 凭据，拒绝按 OIDC 模式保存".into(),
        ));
    }
    let base_url = normalize_base_url(base_url)?;
    let connection = Connection {
        base_url,
        api_key: String::new(),
        key_id: None,
        oauth: Some(credential),
        account_username: None,
    };
    save_connection_at(path, &connection)?;
    Ok(connection)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Instant;

    struct MockState {
        exchange_count: usize,
        fail_exchange: bool,
        requests: Vec<String>,
    }

    struct EnvGuard;

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            *TEST_RUNNER_OIDC_ENV
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = None;
        }
    }

    fn read_request(stream: &mut TcpStream) -> String {
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    buffer.extend_from_slice(&chunk[..n]);
                    if let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buffer[..end]).to_ascii_lowercase();
                        let length = head
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length:"))
                            .and_then(|value| value.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if buffer.len() >= end + 4 + length {
                            break;
                        }
                    } else if buffer.len() > 64 * 1024 {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&buffer).into_owned()
    }

    fn respond(stream: &mut TcpStream, status: &str, body: &str) {
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }

    fn mock_server() -> (String, Arc<Mutex<MockState>>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let state = Arc::new(Mutex::new(MockState {
            exchange_count: 0,
            fail_exchange: false,
            requests: Vec::new(),
        }));
        let thread_state = Arc::clone(&state);
        let handle = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let raw = read_request(&mut stream);
                        let path = raw
                            .lines()
                            .next()
                            .and_then(|line| line.split_whitespace().nth(1))
                            .unwrap_or("")
                            .to_string();
                        let mut state = thread_state.lock().unwrap_or_else(|e| e.into_inner());
                        state.requests.push(raw.clone());
                        if path.starts_with("/oidc-token") {
                            respond(&mut stream, "200 OK", r#"{"value":"assertion-jwt-1"}"#);
                        } else if path == "/oauth/github-actions" {
                            state.exchange_count += 1;
                            let count = state.exchange_count;
                            if state.fail_exchange {
                                respond(
                                    &mut stream,
                                    "401 Unauthorized",
                                    r#"{"error":"invalid_grant"}"#,
                                );
                            } else {
                                respond(
                                    &mut stream,
                                    "200 OK",
                                    &format!(
                                        r#"{{"access_token":"crh_test_{count}","token_type":"Bearer","expires_in":600,"scope":"gateway:invoke"}}"#
                                    ),
                                );
                            }
                        } else {
                            respond(&mut stream, "404 Not Found", r#"{"error":"not_found"}"#);
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        (base, state, handle)
    }

    fn oidc_cred(base: &str, expires_offset: i64) -> OAuthCredential {
        OAuthCredential {
            client_id: GITHUB_ACTIONS_OIDC_CLIENT_ID.into(),
            access_token: format!("{base}-token"),
            refresh_token: None,
            expires_at: Some(chrono::Utc::now().timestamp() + expires_offset),
            scope: "gateway:invoke".into(),
            api_key_id: None,
        }
    }

    #[test]
    fn exchanges_assertion_for_oauth_credential_and_saves_with_0600() {
        let (base, state, handle) = mock_server();
        let cred = exchange_github_actions_oidc_with(
            &base,
            &format!("{base}/oidc-token"),
            "runner-secret",
            Duration::from_secs(2),
        )
        .unwrap();
        assert!(is_github_actions_oidc(&cred));
        assert!(cred.refresh_token.is_none());
        assert_eq!(cred.access_token, "crh_test_1");
        assert_eq!(cred.scope, "gateway:invoke");
        let ttl = cred.expires_at.unwrap() - chrono::Utc::now().timestamp();
        assert!((550..=600).contains(&ttl));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("crewrouter.json");
        let saved = save_oidc_connection_at(&path, &base, cred.clone()).unwrap();
        assert_eq!(saved.oauth.as_ref().unwrap().access_token, "crh_test_1");
        assert_eq!(crate::load_connection_at(&path).unwrap().unwrap(), saved);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let mut wrong = cred;
        wrong.client_id = "blora-agent".into();
        assert!(save_oidc_connection_at(&path, &base, wrong).is_err());

        let requests = state.lock().unwrap().requests.clone();
        assert!(requests[0].starts_with("GET /oidc-token?audience="));
        assert!(
            requests[0]
                .to_ascii_lowercase()
                .contains("authorization: bearer runner-secret")
        );
        assert!(requests[1].contains("assertion-jwt-1"));
        handle.join().unwrap();
    }

    #[test]
    fn refreshes_near_expiry_tokens_and_forces_exchange_on_401_without_leaking_secrets() {
        let (base, state, handle) = mock_server();
        let _guard = EnvGuard;
        *TEST_RUNNER_OIDC_ENV
            .lock()
            .unwrap_or_else(|error| error.into_inner()) =
            Some((format!("{base}/oidc-token"), "runner-secret".into()));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("crewrouter.json");
        let initial = save_oidc_connection_at(&path, &base, oidc_cred("expiring", 10)).unwrap();

        let fresh = crate::oauth_refresh::ensure_fresh_at(&path, &initial, 60).unwrap();
        let fresh_token = fresh.oauth.as_ref().unwrap().access_token.clone();
        assert_eq!(fresh_token, "crh_test_1");

        // A newer token already on disk is adopted without another exchange.
        let adopted =
            crate::oauth_refresh::refresh_connection_forced_at(&path, "crh_old_used").unwrap();
        assert_eq!(adopted.unwrap().oauth.unwrap().access_token, "crh_test_1");

        // 401 with the current token forces a fresh OIDC exchange even though it has 600s TTL.
        let forced = crate::oauth_refresh::refresh_connection_forced_at(&path, &fresh_token)
            .unwrap()
            .unwrap();
        assert_eq!(forced.oauth.unwrap().access_token, "crh_test_2");

        // Expired OIDC credential + server rejection -> error surfaced without secrets, file intact.
        state.lock().unwrap().fail_exchange = true;
        let expiring = save_oidc_connection_at(&path, &base, oidc_cred("expiring", 5)).unwrap();
        let err = crate::oauth_refresh::ensure_fresh_at(&path, &expiring, 60).unwrap_err();
        let message = err.to_string();
        assert!(message.contains("401"), "{message}");
        assert!(message.contains("invalid_grant"), "{message}");
        assert!(!message.contains("assertion-jwt-1"), "{message}");
        assert!(!message.contains("crh_test_"), "{message}");
        assert_eq!(
            crate::load_connection_at(&path)
                .unwrap()
                .unwrap()
                .oauth
                .unwrap()
                .access_token,
            "expiring-token"
        );

        drop(_guard);
        handle.join().unwrap();
    }
}
