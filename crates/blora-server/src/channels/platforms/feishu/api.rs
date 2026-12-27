// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Feishu OpenAPI REST helpers and app-registration onboarding (QR login).

use super::super::super::ws_util::{http_agent, urlencode};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone)]
pub(crate) struct FeishuApi {
    pub domain_base: String, // https://open.feishu.cn or https://open.larksuite.com
    pub app_id: String,
    pub app_secret: String,
    token_cache: Arc<Mutex<Option<(String, Instant)>>>,
    client: ureq::Agent,
}

impl FeishuApi {
    pub fn new(domain_base: &str, app_id: &str, app_secret: &str) -> Self {
        Self {
            domain_base: domain_base.trim_end_matches('/').to_owned(),
            app_id: app_id.to_owned(),
            app_secret: app_secret.to_owned(),
            token_cache: Arc::new(Mutex::new(None)),
            client: http_agent(20),
        }
    }

    pub fn tenant_access_token(&self) -> Result<String, String> {
        {
            let cache = self.token_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((token, at)) = cache.as_ref()
                && at.elapsed() < Duration::from_secs(6600)
            {
                return Ok(token.clone());
            }
        }
        let url = format!(
            "{}/open-apis/auth/v3/tenant_access_token/internal",
            self.domain_base
        );
        let resp = self
            .client
            .post(&url)
            .set("Content-Type", "application/json")
            .send_json(json!({"app_id": self.app_id, "app_secret": self.app_secret}));
        let body: Value = parse_http_json(resp, &url)?;
        let code = body.get("code").and_then(Value::as_i64).unwrap_or(-1);
        if code != 0 {
            return Err(format!(
                "获取飞书 tenant_access_token 失败: code={code}, msg={}",
                body.get("msg").and_then(Value::as_str).unwrap_or("")
            ));
        }
        let token = body
            .get("tenant_access_token")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if token.is_empty() {
            return Err("tenant_access_token 为空".to_owned());
        }
        *self.token_cache.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((token.clone(), Instant::now()));
        Ok(token)
    }

    fn request_with_retry(
        &self,
        method: &str,
        path_and_query: &str,
        body: Option<&Value>,
    ) -> Result<Value, FeishuApiError> {
        for attempt in 0..2 {
            let token = self
                .tenant_access_token()
                .map_err(FeishuApiError::Retryable)?;
            let url = format!("{}{}", self.domain_base, path_and_query);
            let req = self
                .client
                .request(method, &url)
                .set("Authorization", &format!("Bearer {token}"))
                .set("Content-Type", "application/json; charset=utf-8");
            let resp = match body {
                Some(b) => req.send_json(b.clone()),
                None => req.call(),
            };
            let value = match resp {
                Ok(r) => r.into_json::<Value>().map_err(|e| {
                    FeishuApiError::Retryable(format!("飞书响应解析失败 ({url}): {e}"))
                }),
                Err(ureq::Error::Status(code, r)) => {
                    let text = r.into_string().unwrap_or_default();
                    serde_json::from_str::<Value>(&text).map_err(|_| {
                        FeishuApiError::Retryable(format!("飞书 HTTP {code} ({url}): {text}"))
                    })
                }
                Err(err) => Err(FeishuApiError::Retryable(format!(
                    "飞书网络错误 ({url}): {err}"
                ))),
            }?;
            let code = value.get("code").and_then(Value::as_i64).unwrap_or(-1);
            if code == 0 {
                return Ok(value);
            }
            let msg = value
                .get("msg")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_owned();
            if attempt == 0 && (code == 99991661 || code == 99991663 || code == 99991668) {
                // Token invalid/expired: clear cache and retry once.
                *self.token_cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
                continue;
            }
            let rate_limited = code == 99991400 || code == 99991403 || code == 230027;
            return Err(FeishuApiError::Biz {
                code,
                msg,
                rate_limited,
            });
        }
        Err(FeishuApiError::Retryable("飞书请求重试失败".to_owned()))
    }

    pub fn bot_open_id(&self) -> Result<String, String> {
        let v = self
            .request_with_retry("GET", "/open-apis/bot/v3/info", None)
            .map_err(|e| e.to_string())?;
        v.get("bot")
            .and_then(|b| b.get("open_id"))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| "bot/v3/info 未返回 open_id".to_owned())
    }

    pub fn bootstrap_ws_endpoint(
        &self,
        extra_headers: &[(&str, &str)],
    ) -> Result<(String, WsClientConfig), String> {
        let url = format!("{}/callback/ws/endpoint", self.domain_base);
        let mut req = self
            .client
            .post(&url)
            .set("Content-Type", "application/json; charset=utf-8")
            .set("locale", "zh")
            .set("User-Agent", "blora-agent-channel/1.0 channel");
        for (k, v) in extra_headers {
            req = req.set(k, v);
        }
        let value = parse_http_json(
            req.send_json(json!({"AppID": self.app_id, "AppSecret": self.app_secret})),
            &url,
        )?;
        let code = value.get("code").and_then(Value::as_i64).unwrap_or(-1);
        if code != 0 {
            let msg = value.get("msg").and_then(Value::as_str).unwrap_or("");
            return Err(format!(
                "飞书 WS endpoint 获取失败: code={code}, msg={msg}（请确认已在开发者后台开启“长连接”订阅方式）"
            ));
        }
        let data = value
            .get("data")
            .ok_or_else(|| "飞书 WS endpoint 响应缺少 data".to_owned())?;
        let ws_url = data
            .get("URL")
            .or_else(|| data.get("url"))
            .and_then(Value::as_str)
            .ok_or_else(|| "飞书 WS endpoint 未返回 URL".to_owned())?
            .to_owned();
        let cfg = data.get("ClientConfig");
        let client_cfg = WsClientConfig {
            service_id: query_str_param(&ws_url, "service_id")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            device_id: query_str_param(&ws_url, "device_id").unwrap_or_default(),
            ping_interval_secs: cfg
                .and_then(|c| c.get("PingInterval"))
                .and_then(Value::as_u64)
                .unwrap_or(120),
            reconnect_interval_secs: cfg
                .and_then(|c| c.get("ReconnectInterval"))
                .and_then(Value::as_u64)
                .unwrap_or(120),
            reconnect_nonce_secs: cfg
                .and_then(|c| c.get("ReconnectNonce"))
                .and_then(Value::as_u64)
                .unwrap_or(30),
        };
        Ok((ws_url, client_cfg))
    }

    pub fn send_message(
        &self,
        receive_id_type: &str,
        receive_id: &str,
        msg_type: &str,
        content: &str,
        uuid_key: &str,
    ) -> Result<String, FeishuApiError> {
        let path = format!(
            "/open-apis/im/v1/messages?receive_id_type={}",
            urlencode(receive_id_type)
        );
        let body = json!({
            "receive_id": receive_id,
            "msg_type": msg_type,
            "content": content,
            "uuid": uuid_key,
        });
        let resp = self.request_with_retry("POST", &path, Some(&body))?;
        Ok(extract_message_id(&resp).unwrap_or_default())
    }

    pub fn reply_message(
        &self,
        message_id: &str,
        msg_type: &str,
        content: &str,
        reply_in_thread: bool,
        uuid_key: &str,
    ) -> Result<String, FeishuApiError> {
        let path = format!("/open-apis/im/v1/messages/{}/reply", urlencode(message_id));
        let body = json!({
            "msg_type": msg_type,
            "content": content,
            "reply_in_thread": reply_in_thread,
            "uuid": uuid_key,
        });
        let resp = self.request_with_retry("POST", &path, Some(&body))?;
        Ok(extract_message_id(&resp).unwrap_or_default())
    }

    pub fn update_message(
        &self,
        message_id: &str,
        msg_type: &str,
        content: &str,
    ) -> Result<(), FeishuApiError> {
        let path = format!("/open-apis/im/v1/messages/{}", urlencode(message_id));
        let body = json!({"msg_type": msg_type, "content": content});
        self.request_with_retry("PUT", &path, Some(&body))?;
        Ok(())
    }

    /// Find the latest message in a thread so we can reply inside it (thread_id receive_id_type is unsupported).
    pub fn find_thread_anchor(&self, thread_id: &str) -> Option<String> {
        let path = format!(
            "/open-apis/im/v1/messages?container_id_type=thread&container_id={}&sort_type=ByCreateTimeDesc&page_size=1",
            urlencode(thread_id)
        );
        let resp = self.request_with_retry("GET", &path, None).ok()?;
        resp.pointer("/data/items/0/message_id")
            .and_then(Value::as_str)
            .map(str::to_owned)
    }
}

fn extract_message_id(resp: &Value) -> Option<String> {
    resp.pointer("/data/message_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            resp.get("message_id")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
}

fn query_str_param(url: &str, key: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let (_, val) = parsed.query_pairs().find(|(k, _)| k == key)?;
    Some(val.into_owned())
}

fn parse_http_json(resp: Result<ureq::Response, ureq::Error>, url: &str) -> Result<Value, String> {
    match resp {
        Ok(r) => r
            .into_json::<Value>()
            .map_err(|e| format!("响应 JSON 解析失败 ({url}): {e}")),
        Err(ureq::Error::Status(code, r)) => {
            let text = r.into_string().unwrap_or_default();
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                Ok(v)
            } else {
                Err(format!("HTTP {code} ({url})"))
            }
        }
        Err(e) => Err(format!("网络请求失败 ({url}): {e}")),
    }
}

#[derive(Clone, Debug)]
pub(crate) struct WsClientConfig {
    pub service_id: u64,
    #[allow(dead_code)]
    pub device_id: String,
    pub ping_interval_secs: u64,
    pub reconnect_interval_secs: u64,
    pub reconnect_nonce_secs: u64,
}

#[derive(Debug, Clone)]
pub(crate) enum FeishuApiError {
    Retryable(String),
    Biz {
        code: i64,
        msg: String,
        rate_limited: bool,
    },
}

impl std::fmt::Display for FeishuApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Retryable(msg) => write!(f, "{msg}"),
            Self::Biz { code, msg, .. } => write!(f, "飞书 API 错误 ({code}): {msg}"),
        }
    }
}

impl FeishuApiError {
    pub fn is_reply_missing_target(&self) -> bool {
        match self {
            Self::Biz { code, msg, .. } => {
                matches!(*code, 99992354 | 99992356 | 230011 | 230034)
                    || msg.contains("message not exist")
                    || msg.contains("withdrawn")
            }
            Self::Retryable(_) => false,
        }
    }

    pub fn is_rate_limited(&self) -> bool {
        match self {
            Self::Biz { rate_limited, .. } => *rate_limited,
            Self::Retryable(_) => false,
        }
    }
}

// ---------------------------------------------------------------------------
// Feishu QR app-registration onboarding (accounts.feishu.cn)
// ---------------------------------------------------------------------------

pub(crate) fn default_accounts_base(domain: &str) -> &'static str {
    if domain == "lark" {
        "https://accounts.larksuite.com"
    } else {
        "https://accounts.feishu.cn"
    }
}

fn post_registration_form(accounts_base: &str, fields: &[(&str, &str)]) -> Result<Value, String> {
    let url = format!(
        "{}/oauth/v1/app/registration",
        accounts_base.trim_end_matches('/')
    );
    let body: Vec<String> = fields
        .iter()
        .map(|(k, v)| format!("{}={}", urlencode(k), urlencode(v)))
        .collect();
    let resp = http_agent(20)
        .post(&url)
        .set("Content-Type", "application/x-www-form-urlencoded")
        .send_string(&body.join("&"));
    parse_http_json(resp, &url)
}

pub(crate) struct OnboardBegin {
    pub device_code: String,
    pub verification_url: String,
    pub interval_secs: u64,
    pub expire_secs: u64,
}

pub(crate) fn onboard_begin(accounts_base: &str) -> Result<OnboardBegin, String> {
    // Step 1: init (best effort — confirms endpoint supports client_secret flow).
    let init_resp = post_registration_form(accounts_base, &[("action", "init")])?;
    let init_code = init_resp.get("code").and_then(Value::as_i64).unwrap_or(0);
    if init_code != 0 && init_code != -1 {
        // Still proceed to begin: some deployments omit init fields.
        tracing::debug!(
            code = init_code,
            "feishu onboarding init returned non-zero code"
        );
    }

    let v = post_registration_form(
        accounts_base,
        &[
            ("action", "begin"),
            ("archetype", "PersonalAgent"),
            ("auth_method", "client_secret"),
            ("request_user_info", "open_id"),
        ],
    )?;
    let data = v.get("data").filter(|d| d.is_object()).unwrap_or(&v);
    let device_code = data
        .get("device_code")
        .and_then(Value::as_str)
        .or_else(|| v.get("device_code").and_then(Value::as_str))
        .unwrap_or("")
        .to_owned();
    let verification_url = data
        .get("verification_uri_complete")
        .or_else(|| data.get("verification_uri"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if device_code.is_empty() || verification_url.is_empty() {
        let msg = v
            .get("msg")
            .or_else(|| v.get("error_description"))
            .and_then(Value::as_str)
            .unwrap_or("响应缺少 device_code 或 verification_uri_complete");
        return Err(format!("飞书扫码建应用初始化失败: {msg}"));
    }
    Ok(OnboardBegin {
        device_code,
        verification_url,
        interval_secs: data
            .get("interval")
            .and_then(Value::as_u64)
            .unwrap_or(5)
            .max(1),
        expire_secs: data.get("expire_in").and_then(Value::as_u64).unwrap_or(600),
    })
}

pub(crate) enum OnboardPoll {
    Pending,
    Confirmed {
        app_id: String,
        app_secret: String,
        domain: String,
        open_id: Option<String>,
    },
}

pub(crate) fn onboard_poll(accounts_base: &str, device_code: &str) -> Result<OnboardPoll, String> {
    let v = post_registration_form(
        accounts_base,
        &[
            ("action", "poll"),
            ("device_code", device_code),
            ("tp", "ob_app"),
        ],
    )?;
    let data = v.get("data").filter(|d| d.is_object()).unwrap_or(&v);
    let err = data
        .get("error")
        .or_else(|| v.get("error"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if matches!(err, "authorization_pending" | "slow_down") {
        return Ok(OnboardPoll::Pending);
    }
    if !err.is_empty() {
        return Err(format!("飞书扫码授权未成功: {err}"));
    }
    let client_id = data.get("client_id").and_then(Value::as_str).unwrap_or("");
    let client_secret = data
        .get("client_secret")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !client_id.is_empty() && !client_secret.is_empty() {
        let brand = data
            .pointer("/user_info/tenant_brand")
            .or_else(|| v.pointer("/user_info/tenant_brand"))
            .and_then(Value::as_str)
            .unwrap_or("feishu");
        let domain = if brand == "lark" { "lark" } else { "feishu" }.to_owned();
        let open_id = data
            .pointer("/user_info/open_id")
            .or_else(|| v.pointer("/user_info/open_id"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        return Ok(OnboardPoll::Confirmed {
            app_id: client_id.to_owned(),
            app_secret: client_secret.to_owned(),
            domain,
            open_id,
        });
    }
    Ok(OnboardPoll::Pending)
}
