// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Minimal CrewRouter HTTP client based on the documented API contract.

use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

use blora_types::{BloraError, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

mod device_oauth;
pub use device_oauth::{
    DeviceCode, PollResult as DevicePoll, poll_device_code, poll_until_authorized,
    request_device_code,
};

const MAX_BODY: usize = 2 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Connection {
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub key_id: Option<String>,
    #[serde(default)]
    pub oauth: Option<OAuthCredential>,
}
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OAuthCredential {
    pub client_id: String,
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    pub expires_at: Option<i64>,
    pub scope: String,
}
impl std::fmt::Debug for OAuthCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthCredential")
            .field("client_id", &self.client_id)
            .field("access_token", &"[REDACTED]")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("expires_at", &self.expires_at)
            .field("scope", &self.scope)
            .finish()
    }
}
impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("base_url", &self.base_url)
            .field("api_key", &"[REDACTED]")
            .field("key_id", &self.key_id)
            .field("oauth", &self.oauth)
            .finish()
    }
}
impl Connection {
    pub fn new(base_url: &str, api_key: &str) -> Result<Self> {
        let base_url = normalize_base_url(base_url)?;
        let api_key = api_key.trim();
        if api_key.is_empty() || api_key.len() > 16_384 || api_key.chars().any(char::is_control) {
            return Err(BloraError::Other("CrewRouter API Key 无效".into()));
        }
        Ok(Self {
            base_url,
            api_key: api_key.to_owned(),
            key_id: None,
            oauth: None,
        })
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CrewModel {
    #[serde(alias = "id", alias = "model_id")]
    pub model_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub provider_name: String,
    #[serde(default)]
    pub team_name: String,
    #[serde(default)]
    pub is_hidden: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelPage {
    pub models: Vec<CrewModel>,
    pub page: usize,
    pub has_more: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApiKeyInfo {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing)]
    pub key_value: Option<String>,
    #[serde(default)]
    pub current_model_id: Option<String>,
    #[serde(default)]
    pub model_ids: Vec<String>,
    #[serde(default)]
    pub model_queue: Vec<Value>,
    #[serde(default)]
    pub is_owner: bool,
    #[serde(default)]
    pub is_co_key: bool,
    #[serde(default)]
    pub harness_models: Vec<Value>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CrewError {
    pub status: u16,
    pub code: Option<String>,
    pub message: String,
}
impl std::fmt::Display for CrewError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CrewRouter HTTP {}", self.status)?;
        if let Some(code) = &self.code {
            write!(f, " ({code})")?;
        }
        write!(f, ": {}", self.message)
    }
}
impl std::error::Error for CrewError {}
#[derive(Clone)]
pub struct Client {
    connection: Connection,
    agent: ureq::Agent,
}
impl Client {
    #[must_use]
    pub fn new(connection: Connection) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(3))
            .timeout_read(Duration::from_secs(5))
            .timeout_write(Duration::from_secs(3))
            .build();
        Self { connection, agent }
    }
    pub fn set_oauth_credential(&mut self, credential: OAuthCredential) {
        self.connection.oauth = Some(credential);
        self.connection.api_key.clear();
    }
    pub fn validate_instance(&self) -> std::result::Result<Value, CrewError> {
        self.get("/api/instance", false)
    }
    pub fn list_models(&self) -> std::result::Result<Vec<CrewModel>, CrewError> {
        let value = self.get("/api/user/models", true)?;
        let rows = value
            .as_array()
            .or_else(|| value.get("models").and_then(Value::as_array))
            .cloned()
            .unwrap_or_default();
        Ok(rows
            .iter()
            .filter_map(|item| model_from_library(item, &Value::Null, &Value::Null))
            .collect())
    }
    pub fn model_library_page(
        &self,
        query: &str,
        page: usize,
        limit: usize,
    ) -> std::result::Result<ModelPage, CrewError> {
        if query.is_empty() && page == 1 {
            let library = self.get("/api/user/model-library", true)?;
            return self.models_from_library(&library, page, limit);
        }
        self.search_models_page(query, page, limit)
    }
    fn models_from_library(
        &self,
        library: &Value,
        page: usize,
        limit: usize,
    ) -> std::result::Result<ModelPage, CrewError> {
        let mut models = Vec::new();
        let teams = library
            .get("teams")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for team in &teams {
            let team_name = team
                .get("team_name")
                .or_else(|| team.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let providers = team
                .get("providers")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for provider in &providers {
                let provider_name = provider
                    .get("provider_name")
                    .or_else(|| provider.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let items = provider
                    .get("models")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                for item in &items {
                    if let Some(mut model) = model_from_library(item, provider, team) {
                        if model.provider_name.is_empty() {
                            model.provider_name = provider_name.to_owned();
                        }
                        if model.team_name.is_empty() {
                            model.team_name = team_name.to_owned();
                        }
                        models.push(model);
                    }
                }
            }
        }
        let total = models.len();
        let start = page.saturating_sub(1).saturating_mul(limit);
        let selected = models
            .into_iter()
            .skip(start)
            .take(limit)
            .collect::<Vec<_>>();
        let has_more = start.saturating_add(selected.len()) < total;
        Ok(ModelPage {
            models: selected,
            page,
            has_more,
        })
    }
    pub fn model_library(&self) -> std::result::Result<Vec<CrewModel>, CrewError> {
        // `/model-library` returns provider groups with models intentionally unloaded;
        // fetch the flattened searchable model endpoint to populate selectable items.
        let mut models = Vec::new();
        let mut page = 1;
        loop {
            let batch = self.search_models_page("", page, 50)?;
            models.extend(batch.models);
            if !batch.has_more || page >= 1000 {
                break;
            }
            page += 1;
        }
        models.sort_by(|a, b| {
            a.provider_name
                .to_lowercase()
                .cmp(&b.provider_name.to_lowercase())
                .then_with(|| a.team_name.to_lowercase().cmp(&b.team_name.to_lowercase()))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        let mut seen = std::collections::HashSet::new();
        models.retain(|item| seen.insert((item.model_id.clone(), item.team_name.clone())));
        Ok(models)
    }
    pub fn search_models(
        &self,
        query: &str,
        page: usize,
        limit: usize,
    ) -> std::result::Result<Vec<CrewModel>, CrewError> {
        Ok(self.search_models_page(query, page, limit)?.models)
    }
    pub fn search_models_page(
        &self,
        query: &str,
        page: usize,
        limit: usize,
    ) -> std::result::Result<ModelPage, CrewError> {
        let path = format!(
            "/api/user/model-library/search?q={}&page={}&limit={}&include_hidden=1",
            url_encode(query),
            page.max(1),
            limit.clamp(1, 50)
        );
        let value = self.get(&path, true)?;
        let rows = value
            .as_array()
            .or_else(|| value.get("models").and_then(Value::as_array))
            .cloned()
            .unwrap_or_default();
        let models = rows
            .iter()
            .filter_map(|item| model_from_library(item, &Value::Null, &Value::Null))
            .collect::<Vec<_>>();
        let has_more = value
            .pointer("/pagination/has_next")
            .and_then(Value::as_bool)
            .unwrap_or(models.len() == limit.clamp(1, 50));
        Ok(ModelPage {
            models,
            page: page.max(1),
            has_more,
        })
    }
    pub fn list_keys(&self) -> std::result::Result<Vec<ApiKeyInfo>, CrewError> {
        let value = self.get("/api/user/api-keys", true)?;
        Ok(value
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .filter_map(|v| {
                Some(ApiKeyInfo {
                    id: scalar_string(v.get("id")?)?,
                    name: v
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("API Key")
                        .to_owned(),
                    key_value: v
                        .get("key_value")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned),
                    current_model_id: v
                        .get("current_model_id")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned),
                    model_ids: v
                        .get("model_queue")
                        .and_then(Value::as_array)
                        .map(|rows| {
                            rows.iter()
                                .filter_map(|row| {
                                    row.get("model_id")
                                        .or_else(|| row.get("id"))
                                        .and_then(Value::as_str)
                                        .map(ToOwned::to_owned)
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                    model_queue: v
                        .get("model_queue")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default(),
                    is_owner: v.get("is_owner").and_then(Value::as_bool).unwrap_or(false),
                    is_co_key: v.get("is_co_key").and_then(Value::as_bool).unwrap_or(false),
                    harness_models: v
                        .get("harness_models")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default(),
                })
            })
            .collect())
    }
    pub fn set_key_models(
        &self,
        key_id: &str,
        models: &[String],
    ) -> std::result::Result<(), CrewError> {
        let path = format!("/api/user/api-keys/{}/models", url_encode(key_id));
        self.request("PUT", &path, Some(serde_json::json!({"modelIds":models})))?;
        Ok(())
    }
    pub fn set_harness_model(
        &self,
        key_id: &str,
        harness: &str,
        model_id: Option<&str>,
    ) -> std::result::Result<(), CrewError> {
        let path = format!("/api/user/api-keys/{}/harness-models", url_encode(key_id));
        self.request(
            "PUT",
            &path,
            Some(serde_json::json!({"harness":harness,"modelId":model_id})),
        )?;
        Ok(())
    }
    pub fn connection(&self) -> &Connection {
        &self.connection
    }
    pub fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> std::result::Result<Value, CrewError> {
        let url = format!("{}{}", self.connection.base_url, path);
        let mut req = self
            .agent
            .request(method, &url)
            .set("Accept", "application/json");
        req = self.apply_auth(req);
        req = req.set("User-Agent", "blora-agent/0.1 CrewRouter-client");
        if method == "PUT" || method == "POST" {
            req = req.set("Content-Type", "application/json");
        }
        match body {
            Some(value) => req.send_json(value),
            None => req.call(),
        }
        .map(|res| res.into_reader())
        .map_err(|error| match error {
            ureq::Error::Status(status, res) => {
                self.redact_error(parse_error(status, &res.into_string().unwrap_or_default()))
            }
            ureq::Error::Transport(error) => CrewError {
                status: 0,
                code: None,
                message: format!("网络连接失败：{error}"),
            },
        })
        .and_then(read_json)
    }
    fn apply_auth(&self, request: ureq::Request) -> ureq::Request {
        if let Some(oauth) = self.connection.oauth.as_ref() {
            request.set("Authorization", &format!("Bearer {}", oauth.access_token))
        } else if !self.connection.api_key.is_empty() {
            request.set(
                "Authorization",
                &format!("Bearer {}", self.connection.api_key),
            )
        } else {
            request
        }
    }
    fn get(&self, path: &str, authenticated: bool) -> std::result::Result<Value, CrewError> {
        let url = format!("{}{}", self.connection.base_url, path);
        let mut req = self.agent.get(&url).set("Accept", "application/json");
        if authenticated {
            req = self.apply_auth(req);
        }
        req.call()
            .map(|res| res.into_reader())
            .map_err(|error| match error {
                ureq::Error::Status(status, res) => {
                    self.redact_error(parse_error(status, &res.into_string().unwrap_or_default()))
                }
                ureq::Error::Transport(error) => CrewError {
                    status: 0,
                    code: None,
                    message: format!("网络连接失败：{error}"),
                },
            })
            .and_then(read_json)
    }
    fn redact_error(&self, mut error: CrewError) -> CrewError {
        error.message = error
            .message
            .replace(&self.connection.api_key, "[REDACTED]")
            .replace(
                &format!("Bearer {}", self.connection.api_key),
                "Bearer [REDACTED]",
            );
        error
    }
}
fn model_from_library(item: &Value, provider: &Value, team: &Value) -> Option<CrewModel> {
    let model_id = item
        .get("model_id")
        .or_else(|| item.get("id"))?
        .as_str()?
        .to_owned();
    Some(CrewModel {
        model_id,
        name: item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        provider_name: item
            .get("provider_name")
            .or_else(|| provider.get("provider_name"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        team_name: item
            .get("team_name")
            .or_else(|| team.get("team_name"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        is_hidden: item
            .get("is_hidden")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}
fn read_json(reader: impl std::io::Read) -> std::result::Result<Value, CrewError> {
    let mut bytes = Vec::new();
    reader
        .take((MAX_BODY + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| CrewError {
            status: 0,
            code: None,
            message: e.to_string(),
        })?;
    if bytes.len() > MAX_BODY {
        return Err(CrewError {
            status: 0,
            code: None,
            message: "CrewRouter 响应过大".into(),
        });
    }
    serde_json::from_slice(&bytes).map_err(|e| CrewError {
        status: 0,
        code: None,
        message: format!("CrewRouter 响应不是有效 JSON：{e}"),
    })
}
fn parse_error(status: u16, raw: &str) -> CrewError {
    let value: Value = serde_json::from_str(raw).unwrap_or(Value::Null);
    let error = value.get("error").unwrap_or(&value);
    CrewError {
        status,
        code: error
            .get("code")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        message: error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("请求失败")
            .chars()
            .take(500)
            .collect(),
    }
}
fn scalar_string(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(ToOwned::to_owned)
        .or_else(|| value.as_i64().map(|n| n.to_string()))
}
fn url_encode(input: &str) -> String {
    input
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
pub fn normalize_base_url(value: &str) -> Result<String> {
    let value = value.trim().trim_end_matches('/');
    let (scheme, rest) = value
        .split_once("://")
        .ok_or_else(|| BloraError::Other("CrewRouter 地址必须是有效 URL".into()))?;
    if !matches!(scheme, "http" | "https") || rest.contains(' ') {
        return Err(BloraError::Other(
            "CrewRouter 地址必须是有效 HTTP(S) URL".into(),
        ));
    }
    if rest.is_empty()
        || rest.contains(['@', '?', '#', '\\'])
        || rest.bytes().any(|b| b.is_ascii_control())
    {
        return Err(BloraError::Other(
            "CrewRouter 地址不得包含凭据、查询参数或片段".into(),
        ));
    }
    let authority = rest.split('/').next().unwrap_or(rest);
    let local = authority == "localhost"
        || authority.starts_with("localhost:")
        || authority == "127.0.0.1"
        || authority.starts_with("127.0.0.1:")
        || authority == "[::1]"
        || authority.starts_with("[::1]:");
    if scheme != "https" && !(scheme == "http" && local) {
        return Err(BloraError::Other(
            "CrewRouter 远程地址必须使用 HTTPS".into(),
        ));
    }
    if !authority.contains('.') && !local {
        return Err(BloraError::Other("CrewRouter 主机名无效".into()));
    }
    Ok(format!("{scheme}://{rest}"))
}
fn config_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("blora")
        .join("crewrouter.json")
}
pub fn load_connection() -> Result<Option<Connection>> {
    let path = config_path();
    if fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(BloraError::Other(
            "CrewRouter 配置路径是符号链接，拒绝读取凭据".into(),
        ));
    }
    let raw = match fs::read_to_string(&path) {
        Ok(v) => v,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(BloraError::Other(format!("读取 CrewRouter 配置失败：{e}"))),
    };
    let connection = serde_json::from_str(&raw)
        .map_err(|e| BloraError::Other(format!("CrewRouter 配置损坏：{e}")))?;
    Ok(Some(connection))
}
pub fn save_connection(connection: &Connection) -> Result<()> {
    save_connection_at(&config_path(), connection)
}
pub fn remove_connection() -> Result<()> {
    match fs::remove_file(config_path()) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(BloraError::Other(format!("删除 CrewRouter 配置失败：{e}"))),
    }
}
fn save_connection_at(path: &Path, connection: &Connection) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| BloraError::Other("配置路径无父目录".into()))?;
    fs::create_dir_all(parent).map_err(|e| BloraError::Other(format!("创建配置目录失败：{e}")))?;
    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(BloraError::Other("拒绝覆盖符号链接配置".into()));
    }
    let temp = parent.join(format!(
        ".crewrouter-{}-{}.tmp",
        std::process::id(),
        uuid_simple()
    ));
    if temp == path {
        return Err(BloraError::Other("临时配置路径冲突".into()));
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    use std::io::Write;
    let mut file = options
        .open(&temp)
        .map_err(|e| BloraError::Other(format!("创建临时配置失败：{e}")))?;
    let result = serde_json::to_vec_pretty(connection)
        .map_err(|e| BloraError::Other(e.to_string()))
        .and_then(|data| {
            file.write_all(&data)
                .map_err(|e| BloraError::Other(e.to_string()))
        })
        .and_then(|()| {
            file.sync_all()
                .map_err(|e| BloraError::Other(e.to_string()))
        });
    drop(file);
    if let Err(error) = result {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    fs::rename(&temp, path).map_err(|e| {
        let _ = fs::remove_file(&temp);
        BloraError::Other(format!("原子替换配置失败：{e}"))
    })
}
fn uuid_simple() -> String {
    format!(
        "{:x}-{:x}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    )
}

#[cfg(test)]
#[path = "http_tests.rs"]
mod http_tests;
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn urls_reject_credentials_and_require_remote_tls() {
        assert!(Connection::new("https://router.example.com/", "sk-key").is_ok());
        assert!(Connection::new("http://localhost:20003", "sk-key").is_ok());
        assert!(Connection::new("http://127.0.0.1:8080", "sk-key").is_ok());
        assert!(Connection::new("http://remote.example.com", "sk-key").is_err());
        assert!(Connection::new("https://user:pass@router.example.com", "sk-key").is_err());
    }
    #[test]
    fn connection_debug_redacts_key_and_key_json_is_not_serialized() {
        let key = "sk-secret-sentinel";
        let connection = Connection::new("https://router.example.com", key).unwrap();
        assert!(!format!("{connection:?}").contains(key));
        let api = ApiKeyInfo {
            id: "1".into(),
            name: "test".into(),
            key_value: Some(key.into()),
            current_model_id: None,
            model_ids: vec![],
            model_queue: vec![],
            is_owner: true,
            is_co_key: false,
            harness_models: vec![],
        };
        assert!(!serde_json::to_string(&api).unwrap().contains(key));
    }
    #[test]
    fn parses_library_search_result_and_pagination() {
        let response = serde_json::json!({"models":[{"model_id":"provider/model-a","name":"A","provider_name":"Provider","team_name":"Personal"}],"pagination":{"page":1,"limit":50,"total":51,"has_next":true}});
        let rows = response["models"].as_array().unwrap();
        let models: Vec<_> = rows
            .iter()
            .filter_map(|row| model_from_library(row, &Value::Null, &Value::Null))
            .collect();
        assert_eq!(models[0].model_id, "provider/model-a");
        assert_eq!(
            response
                .pointer("/pagination/has_next")
                .and_then(Value::as_bool),
            Some(true)
        );
    }
    #[test]
    fn error_parser_maps_permission_and_redacts_key() {
        let connection = Connection::new("https://router.example.com", "sk-secret").unwrap();
        let client = Client::new(connection);
        let error = client.redact_error(parse_error(
            403,
            r#"{"error":{"code":"permission_denied","message":"missing models.read sk-secret"}}"#,
        ));
        assert_eq!(error.code.as_deref(), Some("permission_denied"));
        assert!(!error.message.contains("sk-secret"));
    }
    #[test]
    fn config_save_round_trips_with_private_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private/crewrouter.json");
        let connection = Connection::new("https://router.example.com", "sk-secret").unwrap();
        save_connection_at(&path, &connection).unwrap();
        assert_eq!(
            serde_json::from_slice::<Connection>(&fs::read(&path).unwrap()).unwrap(),
            connection
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}
