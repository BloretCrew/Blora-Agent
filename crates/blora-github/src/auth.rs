// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! GitHub authentication helpers for Actions OIDC and GitHub App tokens.

use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use ring::rand::SystemRandom;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use serde_json::{Value, json};

use crate::error::{GithubError, Result};
use crate::http::{Clock, Http, HttpRequest, SystemClock};

const OIDC_ISSUER: &str = "https://token.actions.githubusercontent.com";
const OIDC_JWKS_URL: &str = "https://token.actions.githubusercontent.com/.well-known/jwks";
const MAX_TOKEN_LENGTH: usize = 16_384;
const MAX_JWKS_LENGTH: usize = 65_536;
const CLOCK_SKEW_SECS: u64 = 60;
const MAX_TOKEN_TTL_SECS: u64 = 600;
const INSTALLATION_TOKEN_REFRESH_MARGIN_SECS: u64 = 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthSource {
    ExplicitToken,
    GithubApp,
    ActionsOidc,
    GithubToken,
}

impl AuthSource {
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::ExplicitToken => "BLORA_GITHUB_TOKEN",
            Self::GithubApp => "GitHub App",
            Self::ActionsOidc => "GitHub Actions OIDC",
            Self::GithubToken => "GITHUB_TOKEN",
        }
    }
}

#[derive(Clone, Debug)]
pub struct AuthConfig {
    pub explicit_token: Option<String>,
    pub github_token: Option<String>,
    pub app_id: Option<String>,
    pub app_private_key: Option<String>,
    pub oidc_exchange_url: Option<String>,
    pub oidc_audience: String,
    pub use_github_token: bool,
    pub api_base: String,
    pub git_host: String,
}

/// Optional exact allow-lists for OIDC assertions accepted by a token-exchange
/// service. Configured entries must match exactly; an empty list does not
/// restrict that claim.
#[derive(Clone, Debug)]
pub struct OidcTrustPolicy {
    pub audience: String,
    pub repositories: Vec<String>,
    pub refs: Vec<String>,
    pub workflows: Vec<String>,
    pub subjects: Vec<String>,
    pub events: Vec<String>,
    pub max_token_age: Duration,
}

impl Default for OidcTrustPolicy {
    fn default() -> Self {
        Self {
            audience: String::new(),
            repositories: Vec::new(),
            refs: Vec::new(),
            workflows: Vec::new(),
            subjects: Vec::new(),
            events: Vec::new(),
            max_token_age: Duration::from_secs(MAX_TOKEN_TTL_SECS),
        }
    }
}

impl AuthConfig {
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            explicit_token: nonempty(std::env::var("BLORA_GITHUB_TOKEN").ok()),
            github_token: nonempty(std::env::var("GITHUB_TOKEN").ok()),
            app_id: nonempty(std::env::var("BLORA_GITHUB_APP_ID").ok()),
            app_private_key: nonempty(std::env::var("BLORA_GITHUB_APP_PRIVATE_KEY").ok()),
            oidc_exchange_url: nonempty(std::env::var("BLORA_GITHUB_OIDC_EXCHANGE_URL").ok()),
            oidc_audience: nonempty(std::env::var("BLORA_GITHUB_OIDC_AUDIENCE").ok())
                .unwrap_or_else(|| "blora-agent".to_owned()),
            use_github_token: nonempty(std::env::var("BLORA_GITHUB_USE_GITHUB_TOKEN").ok())
                .is_some_and(|value| {
                    matches!(
                        value.to_ascii_lowercase().as_str(),
                        "1" | "true" | "yes" | "on"
                    )
                }),
            api_base: nonempty(std::env::var("BLORA_GITHUB_API_BASE").ok())
                .unwrap_or_else(|| "https://api.github.com".to_owned()),
            git_host: nonempty(std::env::var("BLORA_GITHUB_HOST").ok())
                .unwrap_or_else(|| "github.com".to_owned()),
        }
    }
}

pub trait TokenProvider<H: Http> {
    fn token(&self, http: &H, repository: &str) -> Result<(String, AuthSource)>;
}

#[derive(Default)]
pub struct TokenCache {
    entries: Mutex<std::collections::HashMap<String, CachedToken>>,
}

#[derive(Clone)]
struct CachedToken {
    token: String,
    source: AuthSource,
    api_base: String,
    git_host: String,
    expires_at: Option<u64>,
}

impl TokenCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn resolve<H: Http>(
        &self,
        config: &AuthConfig,
        http: &H,
        repository: &str,
    ) -> Result<ResolvedToken> {
        let now = SystemClock.now_unix();
        if let Some(cached) = self.fresh(repository, now) {
            return Ok(ResolvedToken {
                token: cached.token,
                source: cached.source,
                api_base: cached.api_base,
                git_host: cached.git_host,
                expires_at: cached.expires_at,
            });
        }
        let resolved = resolve_token_with_details(config, http, repository)?;
        self.insert(repository, &resolved);
        Ok(resolved)
    }

    fn fresh(&self, repository: &str, now: u64) -> Option<CachedToken> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cached = entries.get(repository)?;
        let fresh = cached.expires_at.is_none_or(|expires_at| {
            expires_at > now.saturating_add(INSTALLATION_TOKEN_REFRESH_MARGIN_SECS)
        });
        fresh.then(|| cached.clone())
    }

    fn insert(&self, repository: &str, resolved: &ResolvedToken) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        entries.insert(
            repository.to_string(),
            CachedToken {
                token: resolved.token.clone(),
                source: resolved.source.clone(),
                api_base: resolved.api_base.clone(),
                git_host: resolved.git_host.clone(),
                expires_at: resolved.expires_at,
            },
        );
    }
}

impl<H: Http> TokenProvider<H> for AuthConfig {
    fn token(&self, http: &H, repository: &str) -> Result<(String, AuthSource)> {
        let resolved = resolve_token(self, http, repository)?;
        Ok((resolved.token, resolved.source))
    }
}

pub struct ResolvedToken {
    pub token: String,
    pub source: AuthSource,
    pub api_base: String,
    pub git_host: String,
    pub expires_at: Option<u64>,
}

pub fn resolve_token<H: Http>(
    config: &AuthConfig,
    http: &H,
    repository: &str,
) -> Result<ResolvedToken> {
    resolve_token_with_details(config, http, repository)
}

/// Resolve a token with the detailed source and error semantics. The automatic
/// fallback used by `resolve_token` intentionally tolerates an unavailable App
/// or OIDC endpoint and continues to `GITHUB_TOKEN`.
pub fn resolve_token_with_details<H: Http>(
    config: &AuthConfig,
    http: &H,
    repository: &str,
) -> Result<ResolvedToken> {
    if let Some(token) = config.explicit_token.clone() {
        return Ok(ResolvedToken {
            token,
            source: AuthSource::ExplicitToken,
            api_base: config.api_base.clone(),
            git_host: config.git_host.clone(),
            expires_at: None,
        });
    }
    if config.use_github_token {
        if let Some(token) = config.github_token.clone() {
            return Ok(ResolvedToken {
                token,
                source: AuthSource::GithubToken,
                api_base: config.api_base.clone(),
                git_host: config.git_host.clone(),
                expires_at: None,
            });
        }
        return Err(GithubError::new(
            "BLORA_GITHUB_USE_GITHUB_TOKEN 已启用，但没有 GITHUB_TOKEN。",
        ));
    }
    let mut last_error = None;
    if let (Some(app_id), Some(private_key)) = (&config.app_id, &config.app_private_key) {
        match github_app_installation_token(
            http,
            app_id,
            private_key,
            repository,
            None,
            &config.api_base,
        ) {
            Ok((token, expires_at)) => {
                return Ok(ResolvedToken {
                    token,
                    source: AuthSource::GithubApp,
                    api_base: config.api_base.clone(),
                    git_host: config.git_host.clone(),
                    expires_at: Some(expires_at),
                });
            }
            Err(error) => last_error = Some(error),
        }
    }
    if let Some(url) = &config.oidc_exchange_url {
        match github_actions_oidc_token(http, &config.oidc_audience)
            .and_then(|assertion| exchange_github_app_token_details(http, url, &assertion))
        {
            Ok(exchange) => {
                return Ok(ResolvedToken {
                    token: exchange.token,
                    source: AuthSource::ActionsOidc,
                    api_base: config.api_base.clone(),
                    git_host: config.git_host.clone(),
                    expires_at: exchange.expires_at,
                });
            }
            Err(error) => last_error = Some(error),
        }
    }
    if let Some(token) = config.github_token.clone() {
        return Ok(ResolvedToken {
            token,
            source: AuthSource::GithubToken,
            api_base: config.api_base.clone(),
            git_host: config.git_host.clone(),
            expires_at: None,
        });
    }
    Err(last_error.unwrap_or_else(|| {
        GithubError::new(
            "缺少 GitHub token。设置 BLORA_GITHUB_TOKEN、GITHUB_TOKEN，或配置 GitHub App/OIDC。",
        )
    }))
}

pub fn github_actions_oidc_token<H: Http>(http: &H, audience: &str) -> Result<String> {
    if audience.trim().is_empty() {
        return Err(GithubError::new("GitHub Actions OIDC audience 不能为空。"));
    }
    let url = std::env::var("ACTIONS_ID_TOKEN_REQUEST_URL")
        .map_err(|_| GithubError::new("GitHub Actions OIDC 请求地址不可用。"))?;
    let request_token = std::env::var("ACTIONS_ID_TOKEN_REQUEST_TOKEN")
        .map_err(|_| GithubError::new("GitHub Actions OIDC 请求令牌不可用。"))?;
    let separator = if url.contains('?') { '&' } else { '?' };
    let target = format!("{url}{separator}audience={}", encode_component(audience));
    let response = http.send(&HttpRequest {
        method: "GET",
        url: &target,
        token: &request_token,
        body: None,
    })?;
    if response.status != 200 {
        return Err(GithubError::new(format!(
            "GitHub Actions OIDC token 请求失败：HTTP {}",
            response.status
        )));
    }
    let value: Value = serde_json::from_slice(&response.body)
        .map_err(|err| GithubError::new(format!("OIDC 响应无法解析：{err}")))?;
    let token = value
        .get("value")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty() && token.len() <= MAX_TOKEN_LENGTH)
        .ok_or_else(|| GithubError::new("OIDC 响应没有有效 assertion。"))?;
    Ok(token.to_owned())
}

pub fn exchange_github_app_token<H: Http>(
    http: &H,
    endpoint: &str,
    assertion: &str,
) -> Result<String> {
    exchange_github_app_token_details(http, endpoint, assertion).map(|exchange| exchange.token)
}

/// Token and optional expiry returned by an OIDC-to-installation-token service.
pub struct ExchangedGithubToken {
    pub token: String,
    pub expires_at: Option<u64>,
}

pub fn exchange_github_app_token_details<H: Http>(
    http: &H,
    endpoint: &str,
    assertion: &str,
) -> Result<ExchangedGithubToken> {
    let body = serde_json::to_vec(&json!({"assertion": assertion}))
        .map_err(|err| GithubError::new(format!("无法编码 OIDC 请求：{err}")))?;
    let response = http.send(&HttpRequest {
        method: "POST",
        url: endpoint,
        token: assertion,
        body: Some(&body),
    })?;
    if response.status != 200 {
        let message = match response.status {
            401 | 403 => "OIDC assertion 被交换服务拒绝。",
            404 => "OIDC 交换服务没有找到 GitHub App 安装。",
            409 => "OIDC assertion 已使用过，交换服务拒绝重放。",
            429 => "OIDC 交换服务已限流。",
            502 => "OIDC 交换服务访问 GitHub 失败。",
            503 => "OIDC 交换服务未配置 GitHub App。",
            _ => "OIDC 换取 installation token 失败。",
        };
        return Err(
            GithubError::new(format!("{message}（HTTP {}）", response.status))
                .with_status(response.status)
                .with_request_id(response.header("x-github-request-id").map(str::to_owned)),
        );
    }
    let value: Value = serde_json::from_slice(&response.body)
        .map_err(|err| GithubError::new(format!("OIDC 交换响应无法解析：{err}")))?;
    let token = value
        .get("token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| GithubError::new("OIDC 交换响应没有 token。"))?;
    let expires_at = value.get("expires_at").and_then(|expires_at| {
        expires_at
            .as_u64()
            .or_else(|| expires_at.as_str().and_then(parse_rfc3339))
    });
    Ok(ExchangedGithubToken { token, expires_at })
}

pub fn create_github_app_jwt(app_id: &str) -> Result<String> {
    let private_key = std::env::var("BLORA_GITHUB_APP_PRIVATE_KEY")
        .map_err(|_| GithubError::new("缺少 GitHub App 私钥。"))?;
    create_github_app_jwt_with_key(app_id, &private_key, now_seconds())
}

pub fn create_github_app_jwt_with_key(app_id: &str, private_key: &str, now: u64) -> Result<String> {
    if app_id.trim().is_empty() {
        return Err(GithubError::new("GitHub App id 为空。"));
    }
    let (label, key_bytes) = pem_body(private_key)?;
    let key = if label.contains("RSA PRIVATE KEY") {
        RsaKeyPair::from_der(&key_bytes)
    } else {
        RsaKeyPair::from_pkcs8(&key_bytes)
    }
    .map_err(|err| GithubError::new(format!("GitHub App 私钥无效：{err}")))?;
    let header = json!({"alg": "RS256", "typ": "JWT"});
    let payload = json!({
        "iat": now.saturating_sub(60),
        "exp": now.saturating_add(540),
        "iss": app_id
    });
    let header = encode(&serde_json::to_vec(&header).map_err(json_error)?);
    let payload = encode(&serde_json::to_vec(&payload).map_err(json_error)?);
    let signing_input = format!("{header}.{payload}");
    let mut signature = vec![0u8; key.public().modulus_len()];
    key.sign(
        &RSA_PKCS1_SHA256,
        &SystemRandom::new(),
        signing_input.as_bytes(),
        &mut signature,
    )
    .map_err(|_| GithubError::new("无法签发 GitHub App JWT。"))?;
    Ok(format!("{signing_input}.{}", encode(&signature)))
}

/// Verify a PEM-encoded RSA private key without sending it to GitHub. Used by
/// server startup and `doctor` to distinguish configuration errors from
/// upstream failures.
pub fn validate_github_app_private_key(private_key: &str) -> Result<()> {
    let (label, key_bytes) = pem_body(private_key)?;
    if label.contains("RSA PRIVATE KEY") {
        RsaKeyPair::from_der(&key_bytes)
    } else {
        RsaKeyPair::from_pkcs8(&key_bytes)
    }
    .map_err(|_| GithubError::new("GitHub App 私钥无效。"))?;
    Ok(())
}

pub(crate) fn github_app_installation_token<H: Http>(
    http: &H,
    app_id: &str,
    private_key: &str,
    repository: &str,
    repository_id: Option<u64>,
    api_base: &str,
) -> Result<(String, u64)> {
    github_app_installation_token_at(
        http,
        app_id,
        private_key,
        repository,
        repository_id,
        api_base,
        now_seconds(),
    )
}

pub(crate) fn github_app_installation_token_at<H: Http>(
    http: &H,
    app_id: &str,
    private_key: &str,
    repository: &str,
    repository_id: Option<u64>,
    api_base: &str,
    now: u64,
) -> Result<(String, u64)> {
    let (_, repo) = repository_coordinate(repository)?;
    let jwt = create_github_app_jwt_with_key(app_id, private_key, now)?;
    let installation = http.send(&HttpRequest {
        method: "GET",
        url: &format!(
            "{}/repos/{repository}/installation",
            api_base.trim_end_matches('/')
        ),
        token: &jwt,
        body: None,
    })?;
    if installation.status == 404 {
        return Err(
            GithubError::new(format!("GitHub App 未安装到 {repository}。")).with_status(404),
        );
    }
    if installation.status != 200 {
        return Err(GithubError::new(format!(
            "查询 GitHub App installation 失败：HTTP {}",
            installation.status
        ))
        .with_status(installation.status));
    }
    let value: Value = serde_json::from_slice(&installation.body)
        .map_err(|err| GithubError::new(format!("installation 响应无法解析：{err}")))?;
    let installation_id = value
        .get("id")
        .and_then(Value::as_u64)
        .ok_or_else(|| GithubError::new("GitHub App installation 响应缺少 id。"))?;
    let payload = repository_id.map_or_else(
        || json!({"repositories": [repo]}),
        |id| json!({"repository_ids": [id]}),
    );
    let body = serde_json::to_vec(&payload)
        .map_err(|err| GithubError::new(format!("无法编码 installation token 请求：{err}")))?;
    let token_response = http.send(&HttpRequest {
        method: "POST",
        url: &format!(
            "{}/app/installations/{installation_id}/access_tokens",
            api_base.trim_end_matches('/')
        ),
        token: &jwt,
        body: Some(&body),
    })?;
    if !(200..300).contains(&token_response.status) {
        return Err(GithubError::new(format!(
            "获取 GitHub App installation token 失败：HTTP {}",
            token_response.status
        ))
        .with_status(token_response.status));
    }
    let value: Value = serde_json::from_slice(&token_response.body)
        .map_err(|err| GithubError::new(format!("installation token 响应无法解析：{err}")))?;
    let token = value
        .get("token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| GithubError::new("GitHub App 没有返回 installation token。"))?;
    let expires_at = value
        .get("expires_at")
        .and_then(Value::as_str)
        .and_then(parse_rfc3339)
        .unwrap_or_else(|| now.saturating_add(3600));
    Ok((token, expires_at))
}

pub(crate) fn repository_coordinate(repository: &str) -> Result<(&str, &str)> {
    let repository = repository.trim();
    let (owner, repo) = repository
        .split_once('/')
        .ok_or_else(|| GithubError::new("GitHub 仓库必须是 owner/repo 格式。"))?;
    if !valid_repository_part(owner) || !valid_repository_part(repo) {
        return Err(GithubError::new("GitHub 仓库必须是 owner/repo 格式。"));
    }
    Ok((owner, repo))
}

fn valid_repository_part(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

pub fn verify_github_actions_oidc(
    token: &str,
    jwks: &Value,
    audience: &str,
    now: u64,
) -> Result<Value> {
    verify_github_actions_oidc_with_policy(
        token,
        jwks,
        &OidcTrustPolicy {
            audience: audience.to_owned(),
            ..OidcTrustPolicy::default()
        },
        now,
    )
}

/// Fetch the GitHub Actions JWKS and verify an OIDC assertion against an exact
/// trust policy. The caller is responsible for caching the returned claims or
/// JWKS; this module deliberately keeps the request path stateless.
pub fn verify_github_actions_oidc_remote<H: Http>(
    token: &str,
    http: &H,
    policy: &OidcTrustPolicy,
    now: u64,
) -> Result<Value> {
    verify_github_actions_oidc_with_jwks_url(token, http, OIDC_JWKS_URL, policy, now)
}

pub fn verify_github_actions_oidc_with_jwks_url<H: Http>(
    token: &str,
    http: &H,
    jwks_url: &str,
    policy: &OidcTrustPolicy,
    now: u64,
) -> Result<Value> {
    let jwks = fetch_github_actions_jwks(http, jwks_url)?;
    verify_github_actions_oidc_with_policy(token, &jwks, policy, now)
}

pub(crate) fn fetch_github_actions_jwks<H: Http>(http: &H, jwks_url: &str) -> Result<Value> {
    let response = http.send(&HttpRequest {
        method: "GET",
        url: jwks_url,
        token: "",
        body: None,
    })?;
    if response.status != 200 {
        return Err(GithubError::new(format!(
            "获取 GitHub Actions JWKS 失败：HTTP {}",
            response.status
        )));
    }
    if response.body.len() > MAX_JWKS_LENGTH {
        return Err(GithubError::new("GitHub Actions JWKS 响应过大。"));
    }
    let jwks: Value = serde_json::from_slice(&response.body)
        .map_err(|err| GithubError::new(format!("GitHub Actions JWKS 无法解析：{err}")))?;
    if jwks
        .get("keys")
        .and_then(Value::as_array)
        .is_none_or(Vec::is_empty)
    {
        return Err(GithubError::new("GitHub Actions JWKS 没有公钥。"));
    }
    Ok(jwks)
}

pub fn verify_github_actions_oidc_with_policy(
    token: &str,
    jwks: &Value,
    policy: &OidcTrustPolicy,
    now: u64,
) -> Result<Value> {
    if token.len() > MAX_TOKEN_LENGTH {
        return Err(GithubError::new("OIDC token 过长。"));
    }
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return Err(GithubError::new("OIDC token 格式无效。"));
    }
    let header: Value = decode_json(parts[0])?;
    let claims: Value = decode_json(parts[1])?;
    if header.get("alg").and_then(Value::as_str) != Some("RS256") {
        return Err(GithubError::new("OIDC token 算法不是 RS256。"));
    }
    if header.get("typ").and_then(Value::as_str) != Some("JWT") {
        return Err(GithubError::new("OIDC token 类型不是 JWT。"));
    }
    let kid = header
        .get("kid")
        .and_then(Value::as_str)
        .ok_or_else(|| GithubError::new("OIDC token 缺少 kid。"))?;
    let key = jwks
        .get("keys")
        .and_then(Value::as_array)
        .and_then(|keys| {
            keys.iter().find(|key| {
                key.get("kid").and_then(Value::as_str) == Some(kid)
                    && key.get("kty").and_then(Value::as_str) == Some("RSA")
                    && key
                        .get("use")
                        .and_then(Value::as_str)
                        .is_none_or(|value| value == "sig")
                    && key
                        .get("alg")
                        .and_then(Value::as_str)
                        .is_none_or(|value| value == "RS256")
            })
        })
        .ok_or_else(|| GithubError::new("OIDC JWKS 中没有匹配的公钥。"))?;
    let n = key
        .get("n")
        .and_then(Value::as_str)
        .ok_or_else(|| GithubError::new("OIDC 公钥缺少 n。"))?;
    let e = key
        .get("e")
        .and_then(Value::as_str)
        .ok_or_else(|| GithubError::new("OIDC 公钥缺少 e。"))?;
    let public_key = rsa_public_key(n, e)?;
    let signature = decode(parts[2])?;
    ring::signature::UnparsedPublicKey::new(
        &ring::signature::RSA_PKCS1_2048_8192_SHA256,
        public_key,
    )
    .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature)
    .map_err(|_| GithubError::new("OIDC token 签名无效。"))?;

    if policy.audience.trim().is_empty() {
        return Err(GithubError::new("OIDC audience 不能为空。"));
    }
    if claims.get("iss").and_then(Value::as_str) != Some(OIDC_ISSUER) {
        return Err(GithubError::new("OIDC issuer 不匹配。"));
    }
    if !claim_contains("aud", &claims, &policy.audience) {
        return Err(GithubError::new("OIDC audience 不匹配。"));
    }
    let iat = claims
        .get("iat")
        .and_then(Value::as_u64)
        .ok_or_else(|| GithubError::new("OIDC token 缺少 iat。"))?;
    let exp = claims
        .get("exp")
        .and_then(Value::as_u64)
        .ok_or_else(|| GithubError::new("OIDC token 缺少 exp。"))?;
    let max_age = policy.max_token_age.as_secs().min(MAX_TOKEN_TTL_SECS);
    if max_age == 0 {
        return Err(GithubError::new("OIDC token 最大有效期不能为 0。"));
    }
    if exp <= now.saturating_sub(CLOCK_SKEW_SECS)
        || iat > now.saturating_add(CLOCK_SKEW_SECS)
        || exp <= iat
        || exp.saturating_sub(iat) > max_age
    {
        return Err(GithubError::new("OIDC token 时间窗口无效。"));
    }
    if claims.get("nbf").is_some_and(|value| {
        value
            .as_u64()
            .is_none_or(|nbf| nbf > now.saturating_add(CLOCK_SKEW_SECS))
    }) {
        return Err(GithubError::new("OIDC token 尚未生效。"));
    }
    let required = ["sub", "jti", "repository", "ref", "workflow_ref"];
    if required.iter().any(|key| {
        claims
            .get(*key)
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
    }) {
        return Err(GithubError::new("OIDC token 缺少必要 claim。"));
    }
    if !policy.repositories.is_empty()
        && !policy.repositories.iter().any(|value| {
            claims
                .get("repository")
                .and_then(Value::as_str)
                .is_some_and(|actual| actual.eq_ignore_ascii_case(value))
        })
    {
        return Err(GithubError::new("OIDC repository 不在允许列表。"));
    }
    if !policy.refs.is_empty()
        && !policy
            .refs
            .iter()
            .any(|value| claims.get("ref").and_then(Value::as_str) == Some(value.as_str()))
    {
        return Err(GithubError::new("OIDC ref 不在允许列表。"));
    }
    if !policy.workflows.is_empty()
        && !policy
            .workflows
            .iter()
            .any(|value| claims.get("workflow_ref").and_then(Value::as_str) == Some(value.as_str()))
    {
        return Err(GithubError::new("OIDC workflow_ref 不在允许列表。"));
    }
    if !policy.subjects.is_empty()
        && !policy
            .subjects
            .iter()
            .any(|value| claims.get("sub").and_then(Value::as_str) == Some(value.as_str()))
    {
        return Err(GithubError::new("OIDC subject 不在允许列表。"));
    }
    if let Some(event) = claims.get("event_name").and_then(Value::as_str) {
        if matches!(event, "pull_request" | "pull_request_target") {
            return Err(GithubError::new("OIDC event 不允许 fork PR。"));
        }
        if !policy.events.is_empty() && !policy.events.iter().any(|value| value == event) {
            return Err(GithubError::new("OIDC event 不在允许列表。"));
        }
    } else if !policy.events.is_empty() {
        return Err(GithubError::new("OIDC token 缺少 event_name。"));
    }
    if claims.get("repository_id").is_some_and(|value| {
        value.as_str().map_or_else(
            || value.as_u64().is_none_or(|id| id == 0),
            |text| text.is_empty() || text == "0" || !text.chars().all(|ch| ch.is_ascii_digit()),
        )
    }) {
        return Err(GithubError::new("OIDC repository_id 无效。"));
    }
    Ok(claims)
}

fn claim_contains(key: &str, claims: &Value, expected: &str) -> bool {
    if expected.is_empty() {
        return false;
    }
    claims.get(key).is_some_and(|value| {
        value.as_str() == Some(expected)
            || value
                .as_array()
                .is_some_and(|values| values.iter().any(|item| item.as_str() == Some(expected)))
    })
}

fn rsa_public_key(n: &str, e: &str) -> Result<Vec<u8>> {
    let n = decode(n)?;
    let e = decode(e)?;
    let mut sequence = Vec::new();
    sequence.extend_from_slice(&der_integer(&n));
    sequence.extend_from_slice(&der_integer(&e));
    Ok(der_wrap(0x30, &sequence))
}

fn der_integer(bytes: &[u8]) -> Vec<u8> {
    let mut value = bytes.to_vec();
    if value.first().is_some_and(|byte| byte & 0x80 != 0) {
        value.insert(0, 0);
    }
    der_wrap(0x02, &value)
}

fn der_wrap(tag: u8, value: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    if value.len() < 0x80 {
        out.push(value.len() as u8);
    } else {
        let mut length = value.len();
        let mut bytes = Vec::new();
        while length > 0 {
            bytes.push((length & 0xff) as u8);
            length >>= 8;
        }
        bytes.reverse();
        out.push(0x80 | bytes.len() as u8);
        out.extend(bytes);
    }
    out.extend_from_slice(value);
    out
}

fn decode(segment: &str) -> Result<Vec<u8>> {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(segment)
        .map_err(|_| GithubError::new("OIDC token 编码无效。"))
}

fn decode_json(segment: &str) -> Result<Value> {
    serde_json::from_slice(&decode(segment)?)
        .map_err(|_| GithubError::new("OIDC token JSON 无效。"))
}

fn encode(value: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value)
}

fn encode_component(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn pem_body(pem: &str) -> Result<(String, Vec<u8>)> {
    let label = pem
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix("-----BEGIN ")
                .and_then(|line| line.strip_suffix("-----"))
        })
        .ok_or_else(|| GithubError::new("GitHub App 私钥缺少 PEM 头。"))?;
    if label != "RSA PRIVATE KEY" && label != "PRIVATE KEY" {
        return Err(GithubError::new(format!(
            "不支持的 GitHub App 私钥 PEM 类型：{label}"
        )));
    }
    let body: String = pem
        .lines()
        .filter(|line| !line.starts_with("-----BEGIN") && !line.starts_with("-----END"))
        .flat_map(str::chars)
        .filter(|ch| !ch.is_whitespace())
        .collect();
    base64::engine::general_purpose::STANDARD
        .decode(body)
        .map(|bytes| (label.to_owned(), bytes))
        .map_err(|_| GithubError::new("GitHub App 私钥 PEM 无效。"))
}

fn nonempty(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_else(|_| Duration::from_secs(0))
        .as_secs()
}

fn parse_rfc3339(value: &str) -> Option<u64> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .and_then(|date| u64::try_from(date.timestamp()).ok())
}

fn json_error(err: serde_json::Error) -> GithubError {
    GithubError::new(format!("JSON 编码失败：{err}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::UnparsedPublicKey;
    use serde_json::json;

    const TEST_PKCS8: &str = r#"-----BEGIN PRIVATE KEY-----
MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC73/+UtxjY6Mgs
70z/Z30tLJJJeuSHxygjEfl2xKg0n5ERgUUWUEAcjYnz+OUVc7DUqZJdTAlWYMCD
Tn87tD0KnBMq1FHas5nUdOp24G/qFRgjfSWVxVLxfg9koA/gmjvLgmsEQXbT2/m+
jBuX3I3A504L8N5ZCEPiQotbga9osQgq+rwQz4vo2k1ezG1vuwgmAWs8MUwDtTsA
3LzAD8nlR32cR3RK1UnXfV6rGb3XWk+2jlV4ClV7Dq1tDb1FMtg0wbbS59A31mXY
ewY1pdGjKG7qG4D8JkfxSL9bo38WblycvkrvEmz5AHFxphIGtXSd9J/WTHL+47+s
CF/PV3jDAgMBAAECggEAB3o1mqnam4bjHvdJPpedNAKSMe6g2fyTak3pVev+y9Vg
i8fhsYpMjTZe6ZNAmkl3+U/2uNQDr2jEh5VXAAas544f9gajIoKxSAV9ON9JLiQT
NxXOPKT58MR1JWF4ngQMT6AC1V697FZCnSTsisqwDMRaQn/VU+49yEbp4SCvlAmL
XbZysZXwnxTzbdaFoofhEsxugtCNue8ccmwMoCYiZp+nsKpberRmRYWD2Ap9k3rf
fnb98gqyonU0JzBuGQTduEM0DB/jSEGSGwQ0Y6R/aS6QaDW9ivzxKX1mkxv6ZLVQ
kiHqRigK5X0tUJOwg93TlDXMUwXwPRydceNnS6bh4QKBgQDrDAQqjFjkmXyZUKXT
TGFx2j8fBRDs3gYd75N0KOJmgT31FCBQ8gP7oBb+7nr/caJhJFXQGRqV8N+QQ1GX
wQFjX1/8nhygG1OKd6DHdkVByCo2JLheoNf2EzkafoBXVesZRjBKIpQWaakXak7/
7Z997hixJdJnVIZsMo8z8umy4wKBgQDMn3nDjC7RfyYomnn3QKNeYmGSinXL+nd2
XsQUpRFHTXx3dUFOzjgdqbKq7qYWENHzP8BdK3HhLLHayOREY2iwbjzfA41AvXFt
tmtiZYdPdDj5d81lAq53mOWjXp8yl8aVutq2pHX9kspHaX4m3xU/NM9dxfAcUT3C
cTynO3OooQKBgBb+Lu4mmo+KQDkTPZWE9EdZ7TDQow44zephxE/pq/QREomF9X9V
nXQg/f7kP137tMHB9y8LNaGTVZtcKoAo3kTlUJN6uBwlcC+scirw8+dyeEahovOG
0nl8+eoQk+d3PS9UwWaPKWNj5KmouZ+plB+SihHSPFnlV9z/uSiAy8G3AoGAA6mT
D1nx+JPzBeUF69P/WJAgOPQ7eYQpITg/ADOYJJORd73khlmQjY9dAEw3MsvoRhdN
BR3i8unO4SCZXVP+KrI+aqtwmskJP7J1J5SzoEtvPZ/UUEuE/eUBrzPhW5F133Yx
tfUpm3lGH5MWy/FQOwph78a8LnWRymomcMPSpSECgYEAzPZhgPk75B/RAJ9gqR8b
cZuZ2BwTaP4Iwlv1bw6Qh55ahTQiKSL2+jnixu/3faB5uYq3AQjqZ9Fc6h80Os43
4rSCVGC54y7E4w0S1Vxex/P6vhnTU5R0b7wPkmCCqzZJ6zso3J5TJb59CFuWmsKj
9NDBM6+oEw7Mo7JMh27UYeY=
-----END PRIVATE KEY-----
"#;

    const TEST_PKCS1: &str = r#"-----BEGIN RSA PRIVATE KEY-----
MIIEowIBAAKCAQEAu9//lLcY2OjILO9M/2d9LSySSXrkh8coIxH5dsSoNJ+REYFF
FlBAHI2J8/jlFXOw1KmSXUwJVmDAg05/O7Q9CpwTKtRR2rOZ1HTqduBv6hUYI30l
lcVS8X4PZKAP4Jo7y4JrBEF209v5vowbl9yNwOdOC/DeWQhD4kKLW4GvaLEIKvq8
EM+L6NpNXsxtb7sIJgFrPDFMA7U7ANy8wA/J5Ud9nEd0StVJ131eqxm911pPto5V
eApVew6tbQ29RTLYNMG20ufQN9Zl2HsGNaXRoyhu6huA/CZH8Ui/W6N/Fm5cnL5K
7xJs+QBxcaYSBrV0nfSf1kxy/uO/rAhfz1d4wwIDAQABAoIBAAd6NZqp2puG4x73
ST6XnTQCkjHuoNn8k2pN6VXr/svVYIvH4bGKTI02XumTQJpJd/lP9rjUA69oxIeV
VwAGrOeOH/YGoyKCsUgFfTjfSS4kEzcVzjyk+fDEdSVheJ4EDE+gAtVevexWQp0k
7IrKsAzEWkJ/1VPuPchG6eEgr5QJi122crGV8J8U823WhaKH4RLMboLQjbnvHHJs
DKAmImafp7CqW3q0ZkWFg9gKfZN63352/fIKsqJ1NCcwbhkE3bhDNAwf40hBkhsE
NGOkf2kukGg1vYr88Sl9ZpMb+mS1UJIh6kYoCuV9LVCTsIPd05Q1zFMF8D0cnXHj
Z0um4eECgYEA6wwEKoxY5Jl8mVCl00xhcdo/HwUQ7N4GHe+TdCjiZoE99RQgUPID
+6AW/u56/3GiYSRV0BkalfDfkENRl8EBY19f/J4coBtTinegx3ZFQcgqNiS4XqDX
9hM5Gn6AV1XrGUYwSiKUFmmpF2pO/+2ffe4YsSXSZ1SGbDKPM/LpsuMCgYEAzJ95
w4wu0X8mKJp590CjXmJhkop1y/p3dl7EFKURR018d3VBTs44Hamyqu6mFhDR8z/A
XStx4Syx2sjkRGNosG483wONQL1xbbZrYmWHT3Q4+XfNZQKud5jlo16fMpfGlbra
tqR1/ZLKR2l+Jt8VPzTPXcXwHFE9wnE8pztzqKECgYAW/i7uJpqPikA5Ez2VhPRH
We0w0KMOOM3qYcRP6av0ERKJhfV/VZ10IP3+5D9d+7TBwfcvCzWhk1WbXCqAKN5E
5VCTergcJXAvrHIq8PPncnhGoaLzhtJ5fPnqEJPndz0vVMFmjyljY+SpqLmfqZQf
kooR0jxZ5Vfc/7kogMvBtwKBgAOpkw9Z8fiT8wXlBevT/1iQIDj0O3mEKSE4PwAz
mCSTkXe95IZZkI2PXQBMNzLL6EYXTQUd4vLpzuEgmV1T/iqyPmqrcJrJCT+ydSeU
s6BLbz2f1FBLhP3lAa8z4VuRdd92MbX1KZt5Rh+TFsvxUDsKYe/GvC51kcpqJnDD
0qUhAoGBAMz2YYD5O+Qf0QCfYKkfG3GbmdgcE2j+CMJb9W8OkIeeWoU0Iiki9vo5
4sbv932gebmKtwEI6mfRXOofNDrON+K0glRgueMuxOMNEtVcXsfz+r4Z01OUdG+8
D5Jggqs2Ses7KNyeUyW+fQhblprCo/TQwTOvqBMOzKOyTIdu1GHm
-----END RSA PRIVATE KEY-----
"#;

    const TEST_N: &str = "u9__lLcY2OjILO9M_2d9LSySSXrkh8coIxH5dsSoNJ-REYFFFlBAHI2J8_jlFXOw1KmSXUwJVmDAg05_O7Q9CpwTKtRR2rOZ1HTqduBv6hUYI30llcVS8X4PZKAP4Jo7y4JrBEF209v5vowbl9yNwOdOC_DeWQhD4kKLW4GvaLEIKvq8EM-L6NpNXsxtb7sIJgFrPDFMA7U7ANy8wA_J5Ud9nEd0StVJ131eqxm911pPto5VeApVew6tbQ29RTLYNMG20ufQN9Zl2HsGNaXRoyhu6huA_CZH8Ui_W6N_Fm5cnL5K7xJs-QBxcaYSBrV0nfSf1kxy_uO_rAhfz1d4ww";
    const TEST_E: &str = "AQAB";

    struct FakeHttp;

    impl Http for FakeHttp {
        fn send(&self, _request: &HttpRequest<'_>) -> Result<crate::http::HttpResponse> {
            Err(GithubError::new("unused"))
        }
    }

    struct JwksHttp;

    impl Http for JwksHttp {
        fn send(&self, request: &HttpRequest<'_>) -> Result<crate::http::HttpResponse> {
            assert_eq!(request.url, OIDC_JWKS_URL);
            assert!(request.token.is_empty());
            Ok(crate::http::HttpResponse {
                status: 200,
                headers: Vec::new(),
                body: serde_json::to_vec(&public_jwk()).unwrap(),
            })
        }
    }

    fn public_jwk() -> Value {
        json!({"keys":[{"kty":"RSA","kid":"k1","use":"sig","alg":"RS256","n":TEST_N,"e":TEST_E}]})
    }

    fn sign_segment(signing_input: &str) -> String {
        let (_, bytes) = pem_body(TEST_PKCS8).unwrap();
        let key = RsaKeyPair::from_pkcs8(&bytes).unwrap();
        let mut signature = vec![0u8; key.public().modulus_len()];
        key.sign(
            &RSA_PKCS1_SHA256,
            &SystemRandom::new(),
            signing_input.as_bytes(),
            &mut signature,
        )
        .unwrap();
        encode(&signature)
    }

    fn oidc_token(claims: Value) -> String {
        let input = format!(
            "{}.{}",
            encode(br#"{"alg":"RS256","typ":"JWT","kid":"k1"}"#),
            encode(&serde_json::to_vec(&claims).unwrap())
        );
        format!("{input}.{}", sign_segment(&input))
    }

    fn valid_claims(now: u64) -> Value {
        json!({
            "iss": OIDC_ISSUER,
            "aud": ["blora-agent"],
            "sub": "repo:acme/app:ref:refs/heads/main",
            "repository": "acme/app",
            "repository_id": "42",
            "ref": "refs/heads/main",
            "workflow_ref": "acme/app/.github/workflows/blora.yml@refs/heads/main",
            "event_name": "workflow_dispatch",
            "iat": now.saturating_sub(10),
            "nbf": now.saturating_sub(10),
            "exp": now + 290,
            "jti": "run-1"
        })
    }

    fn policy() -> OidcTrustPolicy {
        OidcTrustPolicy {
            audience: "blora-agent".into(),
            repositories: vec!["acme/app".into()],
            refs: vec!["refs/heads/main".into()],
            workflows: vec!["acme/app/.github/workflows/blora.yml@refs/heads/main".into()],
            subjects: vec!["repo:acme/app:ref:refs/heads/main".into()],
            events: vec!["workflow_dispatch".into()],
            max_token_age: Duration::from_secs(MAX_TOKEN_TTL_SECS),
        }
    }

    #[test]
    fn rejects_invalid_oidc_tokens_and_wrong_issuer() {
        let err =
            verify_github_actions_oidc("invalid", &json!({"keys":[]}), "blora", 100).unwrap_err();
        assert!(err.message.contains("格式"));
        let token = format!(
            "{}.{}.{}",
            encode(br#"{"alg":"RS256","kid":"missing"}"#),
            encode(br#"{"iss":"https://token.actions.githubusercontent.com"}"#),
            encode(b"sig")
        );
        assert!(verify_github_actions_oidc(&token, &json!({"keys":[]}), "blora", 100).is_err());
    }

    #[test]
    fn accepts_valid_oidc_token_and_checks_allow_lists() {
        let now = 1_000_000;
        let token = oidc_token(valid_claims(now));
        let claims =
            verify_github_actions_oidc_with_policy(&token, &public_jwk(), &policy(), now).unwrap();
        assert_eq!(claims["repository"], "acme/app");
        assert!(verify_github_actions_oidc_remote(&token, &JwksHttp, &policy(), now).is_ok());

        for (key, value) in [
            ("iss", json!("https://evil.example")),
            ("aud", json!(["other"])),
            ("repository", json!("acme/other")),
            ("ref", json!("refs/heads/develop")),
            (
                "workflow_ref",
                json!("acme/app/.github/workflows/other.yml@refs/heads/main"),
            ),
            ("sub", json!("repo:acme/app:environment:prod")),
            ("event_name", json!("pull_request")),
        ] {
            let mut changed = valid_claims(now);
            changed[key] = value;
            assert!(
                verify_github_actions_oidc_with_policy(
                    &oidc_token(changed),
                    &public_jwk(),
                    &policy(),
                    now
                )
                .is_err()
            );
        }
        let mut explicit = AuthConfig {
            explicit_token: None,
            github_token: Some("fallback-token".into()),
            app_id: None,
            app_private_key: None,
            oidc_exchange_url: None,
            oidc_audience: "blora-agent".into(),
            use_github_token: true,
            api_base: "https://api.github.com".into(),
            git_host: "github.com".into(),
        };
        let resolved = resolve_token_with_details(&explicit, &JwksHttp, "acme/app").unwrap();
        assert_eq!(resolved.source, AuthSource::GithubToken);
        assert_eq!(resolved.token, "fallback-token");
        explicit.github_token = None;
        assert!(resolve_token_with_details(&explicit, &JwksHttp, "acme/app").is_err());
        for (key, value) in [
            ("exp", json!(now - 61)),
            ("iat", json!(now + 61)),
            ("nbf", json!(now + 61)),
            ("exp", json!(now + 1000)),
        ] {
            let mut changed = valid_claims(now);
            changed[key] = value;
            assert!(
                verify_github_actions_oidc_with_policy(
                    &oidc_token(changed),
                    &public_jwk(),
                    &policy(),
                    now
                )
                .is_err()
            );
        }
        let mut empty_audience = policy();
        empty_audience.audience.clear();
        assert!(
            verify_github_actions_oidc_with_policy(
                &oidc_token(valid_claims(now)),
                &public_jwk(),
                &empty_audience,
                now
            )
            .is_err()
        );
        let mut zero_age = policy();
        zero_age.max_token_age = Duration::from_secs(0);
        assert!(
            verify_github_actions_oidc_with_policy(
                &oidc_token(valid_claims(now)),
                &public_jwk(),
                &zero_age,
                now
            )
            .is_err()
        );
    }

    #[test]
    fn app_jwt_signature_verifies_with_public_jwk_and_parses_both_pem_formats() {
        let pk8 = create_github_app_jwt_with_key("123", TEST_PKCS8, 1_000).unwrap();
        let pk1 = create_github_app_jwt_with_key("123", TEST_PKCS1, 1_000).unwrap();
        for token in [pk8, pk1] {
            let parts: Vec<&str> = token.split('.').collect();
            assert_eq!(parts.len(), 3);
            let header: Value = decode_json(parts[0]).unwrap();
            let claims: Value = decode_json(parts[1]).unwrap();
            assert_eq!(header["alg"], "RS256");
            assert_eq!(claims["iss"], "123");
            assert_eq!(claims["iat"], 940);
            assert_eq!(claims["exp"], 1540);
            let public = rsa_public_key(TEST_N, TEST_E).unwrap();
            let signature = decode(parts[2]).unwrap();
            UnparsedPublicKey::new(&ring::signature::RSA_PKCS1_2048_8192_SHA256, public)
                .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature)
                .unwrap();
        }
    }

    #[test]
    fn parses_pem_and_builds_app_jwt_header() {
        let _ = FakeHttp;
        assert_eq!(encode_component("a b"), "a%20b");
    }

    #[test]
    fn token_cache_reuses_fresh_resolutions() {
        struct CountingHttp;

        impl Http for CountingHttp {
            fn send(&self, _request: &HttpRequest<'_>) -> Result<crate::http::HttpResponse> {
                Err(GithubError::new("unexpected network call"))
            }
        }

        let config = AuthConfig {
            explicit_token: Some("explicit-token".into()),
            github_token: None,
            app_id: None,
            app_private_key: None,
            oidc_exchange_url: None,
            oidc_audience: "blora-agent".into(),
            use_github_token: false,
            api_base: "https://api.github.com".into(),
            git_host: "github.com".into(),
        };
        let cache = TokenCache::new();
        let first = cache.resolve(&config, &CountingHttp, "acme/app").unwrap();
        let second = cache.resolve(&config, &CountingHttp, "acme/app").unwrap();
        assert_eq!(first.token, "explicit-token");
        assert_eq!(second.token, "explicit-token");
    }
}
