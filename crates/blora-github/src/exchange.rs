// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! GitHub Actions OIDC to GitHub App installation-token exchange.
//!
//! The exchange core is synchronous and accepts an injected HTTP transport and
//! clock so the server handler and tests share the same verification, caching,
//! replay-protection, and rate-limit behavior.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use serde::Serialize;

use crate::auth::{
    OidcTrustPolicy, fetch_github_actions_jwks, github_app_installation_token_at,
    repository_coordinate, verify_github_actions_oidc_with_policy,
};
use crate::error::{GithubError, Result, redact};
use crate::http::{Clock, Http};

const DEFAULT_AUDIENCE: &str = "blora-agent";
const DEFAULT_API_BASE: &str = "https://api.github.com";
const DEFAULT_JWKS_URL: &str = "https://token.actions.githubusercontent.com/.well-known/jwks";
const DEFAULT_JWKS_CACHE_TTL_SECS: u64 = 300;
const DEFAULT_RATE_LIMIT_MAX_REQUESTS: u32 = 60;
const DEFAULT_RATE_LIMIT_WINDOW_SECS: u64 = 60;
const DEFAULT_INSTALL_URL: &str = "https://github.com/apps";
const MAX_REPLAY_ENTRIES: usize = 65_536;
const INSTALLATION_TOKEN_REFRESH_MARGIN_SECS: u64 = 60;
const MAX_CACHE_KEY_LENGTH: usize = 512;

/// Configuration loaded from the server environment for the exchange route.
#[derive(Clone, Debug)]
pub struct ExchangeConfig {
    pub app_id: Option<String>,
    pub app_private_key: Option<String>,
    pub api_base: String,
    pub git_host: String,
    pub install_url: String,
    pub jwks_url: String,
    pub trust_policy: OidcTrustPolicy,
    pub rate_limit_max_requests: u32,
    pub rate_limit_window: Duration,
    pub jwks_cache_ttl: Duration,
}

impl Default for ExchangeConfig {
    fn default() -> Self {
        Self {
            app_id: None,
            app_private_key: None,
            api_base: DEFAULT_API_BASE.to_owned(),
            git_host: "github.com".to_owned(),
            install_url: DEFAULT_INSTALL_URL.to_owned(),
            jwks_url: DEFAULT_JWKS_URL.to_owned(),
            trust_policy: OidcTrustPolicy {
                audience: DEFAULT_AUDIENCE.to_owned(),
                ..OidcTrustPolicy::default()
            },
            rate_limit_max_requests: DEFAULT_RATE_LIMIT_MAX_REQUESTS,
            rate_limit_window: Duration::from_secs(DEFAULT_RATE_LIMIT_WINDOW_SECS),
            jwks_cache_ttl: Duration::from_secs(DEFAULT_JWKS_CACHE_TTL_SECS),
        }
    }
}

impl ExchangeConfig {
    #[must_use]
    pub fn from_env() -> Self {
        let mut config = Self::default();
        config.app_id = env_nonempty("BLORA_GITHUB_APP_ID");
        config.app_private_key = env_nonempty("BLORA_GITHUB_APP_PRIVATE_KEY");
        config.api_base =
            env_nonempty("BLORA_GITHUB_API_BASE").unwrap_or_else(|| DEFAULT_API_BASE.to_owned());
        config.git_host =
            env_nonempty("BLORA_GITHUB_HOST").unwrap_or_else(|| "github.com".to_owned());
        if let Some(install_url) = env_nonempty("BLORA_GITHUB_APP_INSTALL_URL") {
            config.install_url = install_url;
        }
        if let Some(jwks_url) = env_nonempty("BLORA_GITHUB_OIDC_JWKS_URL") {
            config.jwks_url = jwks_url;
        }
        if let Some(audience) = env_nonempty("BLORA_GITHUB_OIDC_AUDIENCE") {
            config.trust_policy.audience = audience;
        }
        config.trust_policy.repositories = env_list("BLORA_GITHUB_OIDC_REPOSITORIES");
        config.trust_policy.refs = env_list("BLORA_GITHUB_OIDC_REFS");
        config.trust_policy.workflows = env_list("BLORA_GITHUB_OIDC_WORKFLOWS");
        config.trust_policy.subjects = env_list("BLORA_GITHUB_OIDC_SUBJECTS");
        config.trust_policy.events = env_list("BLORA_GITHUB_OIDC_EVENTS");
        config.rate_limit_max_requests =
            env_u32("BLORA_GITHUB_OIDC_RATE_LIMIT").unwrap_or(DEFAULT_RATE_LIMIT_MAX_REQUESTS);
        config.rate_limit_window = Duration::from_secs(
            env_u64("BLORA_GITHUB_OIDC_RATE_WINDOW_SECS").unwrap_or(DEFAULT_RATE_LIMIT_WINDOW_SECS),
        );
        config.jwks_cache_ttl = Duration::from_secs(
            env_u64("BLORA_GITHUB_OIDC_JWKS_CACHE_SECS").unwrap_or(DEFAULT_JWKS_CACHE_TTL_SECS),
        );
        config
    }

    #[must_use]
    pub fn is_configured(&self) -> bool {
        self.app_id
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
            && self
                .app_private_key
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty())
    }
}

/// A successful token exchange response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExchangeResponse {
    pub token: String,
    pub expires_at: u64,
}

/// Error categories used by HTTP handlers to choose stable status codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExchangeErrorKind {
    NotConfigured,
    Unauthorized,
    Forbidden,
    Replay,
    RateLimited,
    AppNotInstalled,
    Upstream,
    InvalidRequest,
}

#[derive(Clone, Debug)]
pub struct ExchangeError {
    pub kind: ExchangeErrorKind,
    pub message: String,
}

impl ExchangeError {
    fn new(kind: ExchangeErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ExchangeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.message)
    }
}

impl std::error::Error for ExchangeError {}

#[derive(Default)]
struct ExchangeCache {
    jwks: Option<JwksCacheEntry>,
    replayed_jti: HashMap<String, u64>,
    installations: HashMap<String, InstallationCacheEntry>,
    rate_limits: HashMap<String, RateLimitEntry>,
}

#[derive(Clone)]
struct JwksCacheEntry {
    url: String,
    keys: serde_json::Value,
    fetched_at: u64,
}

#[derive(Clone)]
struct InstallationCacheEntry {
    app_id: String,
    api_base: String,
    token: String,
    expires_at: u64,
}

#[derive(Clone, Copy, Default)]
struct RateLimitEntry {
    window_started: u64,
    requests: u32,
}

/// Stateful token-exchange service.
pub struct ExchangeService {
    config: ExchangeConfig,
    cache: Mutex<ExchangeCache>,
}

impl ExchangeService {
    #[must_use]
    pub fn new(config: ExchangeConfig) -> Self {
        Self {
            config,
            cache: Mutex::new(ExchangeCache::default()),
        }
    }

    #[must_use]
    pub fn from_env() -> Self {
        Self::new(ExchangeConfig::from_env())
    }

    #[must_use]
    pub fn config(&self) -> &ExchangeConfig {
        &self.config
    }

    /// Exchange a GitHub Actions OIDC assertion for an installation token.
    pub fn exchange<H: Http, C: Clock>(
        &self,
        http: &H,
        clock: &C,
        assertion: &str,
    ) -> std::result::Result<ExchangeResponse, ExchangeError> {
        if !self.config.is_configured() {
            return Err(ExchangeError::new(
                ExchangeErrorKind::NotConfigured,
                "GitHub App token exchange 尚未配置。",
            ));
        }
        let assertion = assertion.trim();
        if assertion.is_empty() {
            return Err(ExchangeError::new(
                ExchangeErrorKind::Unauthorized,
                "需要 Bearer OIDC assertion。",
            ));
        }
        let now = clock.now_unix();
        let claims = self.verify(assertion, http, now)?;
        let repository = claims
            .get("repository")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                ExchangeError::new(
                    ExchangeErrorKind::Forbidden,
                    "OIDC token 缺少 repository claim。",
                )
            })?;
        let (owner, repo) = repository_coordinate(repository).map_err(|error| {
            ExchangeError::new(
                ExchangeErrorKind::Forbidden,
                redact(&error.message, assertion),
            )
        })?;
        let repository = format!("{owner}/{repo}");
        let repository_id = claims.get("repository_id").and_then(claim_u64);
        let jti = claims
            .get("jti")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let exp = claims
            .get("exp")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(now);
        let window = self.config.rate_limit_window.as_secs();
        let mut cache = self.lock();
        if cache.rate_limits.len() >= MAX_REPLAY_ENTRIES {
            cache
                .rate_limits
                .retain(|_, entry| now.saturating_sub(entry.window_started) < window);
        }
        cache.replayed_jti.retain(|_, expires| *expires > now);
        let max = self.config.rate_limit_max_requests;
        let rate_key = repository
            .chars()
            .take(MAX_CACHE_KEY_LENGTH)
            .collect::<String>();
        let rate_limited = if max > 0 && window > 0 {
            let rate_entry = cache.rate_limits.entry(rate_key).or_default();
            if rate_entry.window_started == 0
                || now.saturating_sub(rate_entry.window_started) >= window
            {
                *rate_entry = RateLimitEntry {
                    window_started: now,
                    requests: 0,
                };
            }
            if rate_entry.requests >= max {
                Some(false)
            } else {
                rate_entry.requests = rate_entry.requests.saturating_add(1);
                Some(true)
            }
        } else {
            None
        };
        if rate_limited == Some(false) {
            return Err(ExchangeError::new(
                ExchangeErrorKind::RateLimited,
                "当前仓库的 OIDC token 交换请求已限流。",
            ));
        }
        if !jti.is_empty() && cache.replayed_jti.contains_key(jti) {
            return Err(ExchangeError::new(
                ExchangeErrorKind::Replay,
                "OIDC assertion 已使用过，拒绝重放。",
            ));
        }
        if jti.is_empty() {
            return Err(ExchangeError::new(
                ExchangeErrorKind::Forbidden,
                "OIDC token 缺少 jti。",
            ));
        }
        cache.replayed_jti.insert(jti.to_owned(), exp);
        drop(cache);
        let (token, expires_at) =
            match self.installation_token(http, &repository, repository_id, now) {
                Ok(value) => value,
                Err(error) => {
                    if rate_limited == Some(true) {
                        let rate_key = repository
                            .chars()
                            .take(MAX_CACHE_KEY_LENGTH)
                            .collect::<String>();
                        if let Some(entry) = self.lock().rate_limits.get_mut(&rate_key) {
                            entry.requests = entry.requests.saturating_sub(1);
                        }
                    }
                    self.release_jti(jti);
                    return Err(error);
                }
            };
        Ok(ExchangeResponse { token, expires_at })
    }

    fn verify<H: Http>(
        &self,
        assertion: &str,
        http: &H,
        now: u64,
    ) -> std::result::Result<serde_json::Value, ExchangeError> {
        let jwks = self.jwks(http, now).map_err(|error| {
            ExchangeError::new(
                ExchangeErrorKind::Upstream,
                redact(
                    &format!("获取 GitHub Actions JWKS 失败：{}", error.message),
                    assertion,
                ),
            )
        })?;
        let verify = |keys: &serde_json::Value| {
            verify_github_actions_oidc_with_policy(assertion, keys, &self.config.trust_policy, now)
        };
        match verify(&jwks) {
            Ok(claims) => Ok(claims),
            Err(error) if error.message.contains("JWKS 中没有匹配的公钥") => {
                let fresh =
                    fetch_github_actions_jwks(http, &self.config.jwks_url).map_err(|error| {
                        ExchangeError::new(
                            ExchangeErrorKind::Upstream,
                            redact(
                                &format!("刷新 GitHub Actions JWKS 失败：{}", error.message),
                                assertion,
                            ),
                        )
                    })?;
                self.lock().jwks = Some(JwksCacheEntry {
                    url: self.config.jwks_url.clone(),
                    keys: fresh.clone(),
                    fetched_at: now,
                });
                verify(&fresh).map_err(|error| {
                    ExchangeError::new(
                        ExchangeErrorKind::Forbidden,
                        redact(&error.message, assertion),
                    )
                })
            }
            Err(error) => Err(ExchangeError::new(
                ExchangeErrorKind::Forbidden,
                redact(&error.message, assertion),
            )),
        }
    }

    fn jwks<H: Http>(&self, http: &H, now: u64) -> Result<serde_json::Value> {
        let ttl = self.config.jwks_cache_ttl.as_secs();
        if ttl > 0 {
            let cache = self.lock();
            if let Some(entry) = &cache.jwks {
                if entry.url == self.config.jwks_url && now.saturating_sub(entry.fetched_at) < ttl {
                    return Ok(entry.keys.clone());
                }
            }
        }
        let fresh = fetch_github_actions_jwks(http, &self.config.jwks_url)?;
        if ttl > 0 {
            let mut cache = self.lock();
            cache.jwks = Some(JwksCacheEntry {
                url: self.config.jwks_url.clone(),
                keys: fresh.clone(),
                fetched_at: now,
            });
        }
        Ok(fresh)
    }

    fn release_jti(&self, jti: &str) {
        if !jti.is_empty() {
            self.lock().replayed_jti.remove(jti);
        }
    }

    fn installation_token<H: Http>(
        &self,
        http: &H,
        repository: &str,
        repository_id: Option<u64>,
        now: u64,
    ) -> std::result::Result<(String, u64), ExchangeError> {
        let app_id = self.config.app_id.as_deref().unwrap_or_default();
        let private_key = self.config.app_private_key.as_deref().unwrap_or_default();
        let cache_key = repository
            .chars()
            .take(MAX_CACHE_KEY_LENGTH)
            .collect::<String>();
        {
            let cache = self.lock();
            if let Some(entry) = cache.installations.get(&cache_key) {
                let fresh = entry.app_id == app_id
                    && entry.api_base == self.config.api_base
                    && entry.expires_at
                        > now.saturating_add(INSTALLATION_TOKEN_REFRESH_MARGIN_SECS);
                if fresh {
                    return Ok((entry.token.clone(), entry.expires_at));
                }
            }
        }
        let (token, expires_at) = github_app_installation_token_at(
            http,
            app_id,
            private_key,
            repository,
            repository_id,
            &self.config.api_base,
            now,
        )
        .map_err(|error| self.map_upstream_error(error, repository, app_id, private_key))?;
        let mut cache = self.lock();
        cache.installations.insert(
            cache_key,
            InstallationCacheEntry {
                app_id: app_id.to_owned(),
                api_base: self.config.api_base.clone(),
                token: token.clone(),
                expires_at,
            },
        );
        Ok((token, expires_at))
    }

    fn map_upstream_error(
        &self,
        error: GithubError,
        repository: &str,
        app_id: &str,
        private_key: &str,
    ) -> ExchangeError {
        let message = redact(&redact(&error.message, private_key), app_id);
        if error.status == Some(404) {
            let install_url = self.config.install_url.trim().trim_end_matches('/');
            let install_url = if install_url.is_empty() {
                DEFAULT_INSTALL_URL
            } else {
                install_url
            };
            return ExchangeError::new(
                ExchangeErrorKind::AppNotInstalled,
                format!("GitHub App 未安装到 {repository}。请先安装：{install_url}"),
            );
        }
        ExchangeError::new(
            ExchangeErrorKind::Upstream,
            format!("GitHub App token exchange 失败：{message}"),
        )
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ExchangeCache> {
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn claim_u64(value: &serde_json::Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        .filter(|value| *value > 0)
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn env_list(name: &str) -> Vec<String> {
    env_nonempty(name)
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn env_u64(name: &str) -> Option<u64> {
    env_nonempty(name).and_then(|value| value.parse().ok())
}

fn env_u32(name: &str) -> Option<u32> {
    env_nonempty(name).and_then(|value| value.parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{HttpRequest, HttpResponse};
    use base64::Engine as _;
    use ring::rand::SystemRandom;
    use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
    use std::cell::RefCell;
    use std::collections::VecDeque;

    const PKCS8: &str = r#"-----BEGIN PRIVATE KEY-----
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

    const TEST_N: &str = "u9__lLcY2OjILO9M_2d9LSySSXrkh8coIxH5dsSoNJ-REYFFFlBAHI2J8_jlFXOw1KmSXUwJVmDAg05_O7Q9CpwTKtRR2rOZ1HTqduBv6hUYI30llcVS8X4PZKAP4Jo7y4JrBEF209v5vowbl9yNwOdOC_DeWQhD4kKLW4GvaLEIKvq8EM-L6NpNXsxtb7sIJgFrPDFMA7U7ANy8wA_J5Ud9nEd0StVJ131eqxm911pPto5VeApVew6tbQ29RTLYNMG20ufQN9Zl2HsGNaXRoyhu6huA_CZH8Ui_W6N_Fm5cnL5K7xJs-QBxcaYSBrV0nfSf1kxy_uO_rAhfz1d4ww";
    const TEST_E: &str = "AQAB";

    #[derive(Clone)]
    struct TestClock {
        now: std::rc::Rc<std::cell::Cell<u64>>,
    }

    impl TestClock {
        fn new(now: u64) -> Self {
            Self {
                now: std::rc::Rc::new(std::cell::Cell::new(now)),
            }
        }
    }

    impl Clock for TestClock {
        fn now_unix(&self) -> u64 {
            self.now.get()
        }

        fn sleep(&self, _duration: Duration) -> Result<()> {
            Ok(())
        }
    }

    struct ScriptedHttp {
        responses: RefCell<VecDeque<Result<HttpResponse>>>,
        calls: RefCell<Vec<(String, String, String, Option<Vec<u8>>)>>,
    }

    impl ScriptedHttp {
        fn new(responses: Vec<Result<HttpResponse>>) -> Self {
            Self {
                responses: RefCell::new(responses.into()),
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl Http for ScriptedHttp {
        fn send(&self, request: &HttpRequest<'_>) -> Result<HttpResponse> {
            self.calls.borrow_mut().push((
                request.method.to_owned(),
                request.url.to_owned(),
                request.token.to_owned(),
                request.body.map(ToOwned::to_owned),
            ));
            self.responses
                .borrow_mut()
                .pop_front()
                .unwrap_or_else(|| Err(GithubError::new("没有预置 HTTP 响应")))
        }
    }

    fn response(status: u16, body: serde_json::Value) -> Result<HttpResponse> {
        Ok(HttpResponse {
            status,
            headers: Vec::new(),
            body: serde_json::to_vec(&body).unwrap(),
        })
    }

    fn jwks_response() -> Result<HttpResponse> {
        response(
            200,
            serde_json::json!({"keys":[{"kty":"RSA","kid":"k1","use":"sig","alg":"RS256","n":TEST_N,"e":TEST_E}]}),
        )
    }

    fn installation_response() -> Result<HttpResponse> {
        response(200, serde_json::json!({"id": 77}))
    }

    fn token_response(token: &str, expires_at: &str) -> Result<HttpResponse> {
        response(
            200,
            serde_json::json!({"token": token, "expires_at": expires_at}),
        )
    }

    fn config() -> ExchangeConfig {
        ExchangeConfig {
            app_id: Some("123".into()),
            app_private_key: Some(PKCS8.into()),
            trust_policy: OidcTrustPolicy {
                audience: "blora-agent".into(),
                repositories: vec!["acme/app".into()],
                ..OidcTrustPolicy::default()
            },
            ..ExchangeConfig::default()
        }
    }

    fn sign_jwt(claims: serde_json::Value) -> String {
        let header = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(br#"{"alg":"RS256","typ":"JWT","kid":"k1"}"#);
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&claims).unwrap());
        let input = format!("{header}.{payload}");
        let key = RsaKeyPair::from_pkcs8(&decode_pem(PKCS8)).unwrap();
        let mut signature = vec![0u8; key.public().modulus_len()];
        key.sign(
            &RSA_PKCS1_SHA256,
            &SystemRandom::new(),
            input.as_bytes(),
            &mut signature,
        )
        .unwrap();
        format!(
            "{input}.{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(signature)
        )
    }

    fn decode_pem(pem: &str) -> Vec<u8> {
        let body: String = pem
            .lines()
            .filter(|line| !line.starts_with("-----BEGIN") && !line.starts_with("-----END"))
            .flat_map(str::chars)
            .filter(|ch| !ch.is_whitespace())
            .collect();
        base64::engine::general_purpose::STANDARD
            .decode(body)
            .unwrap()
    }

    fn claims(now: u64) -> serde_json::Value {
        serde_json::json!({
            "iss": "https://token.actions.githubusercontent.com",
            "aud": "blora-agent",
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

    #[test]
    fn exchanges_valid_oidc_assertion_and_returns_token() {
        let now = 1_000_000;
        let clock = TestClock::new(now);
        let assertion = sign_jwt(claims(now));
        let http = ScriptedHttp::new(vec![
            jwks_response(),
            installation_response(),
            token_response("ghs_cached_token", "1970-01-13T00:16:40Z"),
        ]);
        let service = ExchangeService::new(config());
        let result = service.exchange(&http, &clock, &assertion).unwrap();
        assert_eq!(result.token, "ghs_cached_token");
        assert_eq!(result.expires_at, 1_037_800);
        let calls = http.calls.borrow();
        assert_eq!(calls.len(), 3);
        assert_eq!(
            calls[0].1,
            "https://token.actions.githubusercontent.com/.well-known/jwks"
        );
        assert_eq!(
            calls[1].1,
            "https://api.github.com/repos/acme/app/installation"
        );
        assert_eq!(
            calls[2].1,
            "https://api.github.com/app/installations/77/access_tokens"
        );
        assert!(String::from_utf8_lossy(calls[2].3.as_ref().unwrap()).contains("repository_ids"));
    }

    #[test]
    fn caches_installation_token_and_rejects_jti_replay() {
        let now = 1_000_000;
        let clock = TestClock::new(now);
        let assertion = sign_jwt(claims(now));
        let http = ScriptedHttp::new(vec![
            jwks_response(),
            installation_response(),
            token_response("ghs_token", "1970-01-13T01:46:40Z"),
        ]);
        let service = ExchangeService::new(config());
        assert!(service.exchange(&http, &clock, &assertion).is_ok());
        let replay = service.exchange(&http, &clock, &assertion).unwrap_err();
        assert_eq!(replay.kind, ExchangeErrorKind::Replay);

        let mut next = claims(now + 1);
        next["jti"] = serde_json::json!("run-2");
        next["exp"] = serde_json::json!(now + 300);
        let next_assertion = sign_jwt(next);
        let result = service.exchange(&http, &clock, &next_assertion).unwrap();
        assert_eq!(result.token, "ghs_token");
        assert_eq!(http.calls.borrow().len(), 3);
    }

    #[test]
    fn maps_missing_installation_to_install_url_and_upstream_failure_to_502() {
        let now = 1_000_000;
        let clock = TestClock::new(now);
        let assertion = sign_jwt(claims(now));
        let http = ScriptedHttp::new(vec![
            jwks_response(),
            response(404, serde_json::json!({"message": "Not Found"})),
        ]);
        let service = ExchangeService::new(config());
        let error = service.exchange(&http, &clock, &assertion).unwrap_err();
        assert_eq!(error.kind, ExchangeErrorKind::AppNotInstalled);
        assert!(error.message.contains("https://github.com/apps"));

        let http = ScriptedHttp::new(vec![
            jwks_response(),
            response(500, serde_json::json!({"message": "Server Error"})),
        ]);
        let mut retry = claims(now + 1);
        retry["jti"] = serde_json::json!("run-2");
        let retry_assertion = sign_jwt(retry);
        let error = service
            .exchange(&http, &clock, &retry_assertion)
            .unwrap_err();
        assert_eq!(error.kind, ExchangeErrorKind::Upstream);
        assert!(!error.message.contains(PKCS8));

        let success_http = ScriptedHttp::new(vec![
            installation_response(),
            token_response("ghs_recovered", "1970-01-13T01:46:40Z"),
        ]);
        let recovered = service
            .exchange(&success_http, &clock, &retry_assertion)
            .unwrap();
        assert_eq!(recovered.token, "ghs_recovered");
    }

    #[test]
    fn maps_invalid_signature_to_forbidden_not_upstream() {
        let now = 1_000_000;
        let clock = TestClock::new(now);
        let mut assertion = sign_jwt(claims(now));
        let last = assertion.pop().unwrap();
        assertion.push(if last == 'A' { 'B' } else { 'A' });
        let http = ScriptedHttp::new(vec![jwks_response()]);
        let service = ExchangeService::new(config());
        let error = service.exchange(&http, &clock, &assertion).unwrap_err();
        assert_eq!(error.kind, ExchangeErrorKind::Forbidden);
        assert!(!error.message.contains(&assertion));
    }

    #[test]
    fn enforces_repository_allow_list_rate_limit_and_configured_state() {
        let now = 1_000_000;
        let clock = TestClock::new(now);
        let mut cfg = config();
        cfg.rate_limit_max_requests = 1;
        cfg.trust_policy.repositories = vec!["acme/app".into()];
        let assertion = sign_jwt(claims(now));
        let http = ScriptedHttp::new(vec![
            jwks_response(),
            installation_response(),
            token_response("ghs_token", "1970-01-13T01:46:40Z"),
        ]);
        let service = ExchangeService::new(cfg);
        assert!(service.exchange(&http, &clock, &assertion).is_ok());
        let mut second = claims(now + 1);
        second["jti"] = serde_json::json!("run-2");
        let error = service
            .exchange(&http, &clock, &sign_jwt(second))
            .unwrap_err();
        assert_eq!(error.kind, ExchangeErrorKind::RateLimited);

        let mut rejected = claims(now + 2);
        rejected["repository"] = serde_json::json!("acme/other");
        let mut cfg = config();
        cfg.trust_policy.repositories = vec!["acme/app".into()];
        let http = ScriptedHttp::new(vec![jwks_response()]);
        let error = ExchangeService::new(cfg)
            .exchange(&http, &clock, &sign_jwt(rejected))
            .unwrap_err();
        assert_eq!(error.kind, ExchangeErrorKind::Forbidden);

        let unconfigured = ExchangeService::new(ExchangeConfig::default());
        let error = unconfigured
            .exchange(&http, &clock, &assertion)
            .unwrap_err();
        assert_eq!(error.kind, ExchangeErrorKind::NotConfigured);
    }
}
