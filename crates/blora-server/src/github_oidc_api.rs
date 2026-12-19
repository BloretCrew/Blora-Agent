// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! GitHub Actions OIDC to GitHub App installation-token exchange route.

use std::sync::{Arc, OnceLock};

use axum::Extension;
use axum::Json;
use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use blora_github::{
    ExchangeConfig, ExchangeError, ExchangeErrorKind, ExchangeService, SystemClock, UreqHttp,
    validate_github_app_private_key,
};
use serde_json::json;

static EXCHANGE_SERVICE: OnceLock<Arc<ExchangeService>> = OnceLock::new();

pub(super) fn service() -> Arc<ExchangeService> {
    EXCHANGE_SERVICE
        .get_or_init(|| {
            let mut config = ExchangeConfig::from_env();
            if config.is_configured() {
                if let Some(private_key) = config.app_private_key.as_deref() {
                    if let Err(error) = validate_github_app_private_key(private_key) {
                        tracing::error!(message = %error.message, "GitHub App OIDC exchange private key is invalid");
                        config.app_private_key = None;
                    }
                }
            } else {
                tracing::info!(
                    "GitHub App OIDC exchange is not configured; set BLORA_GITHUB_APP_ID and BLORA_GITHUB_APP_PRIVATE_KEY to enable it"
                );
            }
            Arc::new(ExchangeService::new(config))
        })
        .clone()
}

pub(super) async fn exchange(
    Extension(service): Extension<Arc<ExchangeService>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !service.config().is_configured() {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "GitHub App token exchange 尚未配置。",
        );
    }
    let assertion = match bearer_assertion(&headers) {
        Some(assertion) => assertion,
        None if headers.contains_key(header::AUTHORIZATION) => {
            return error_response(
                StatusCode::UNAUTHORIZED,
                "Authorization 必须是 Bearer OIDC assertion。",
            );
        }
        None => match body_assertion(&body) {
            Ok(Some(assertion)) => assertion,
            Ok(None) => {
                return error_response(StatusCode::UNAUTHORIZED, "需要 Bearer OIDC assertion。");
            }
            Err(()) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "请求体必须是包含 assertion 的 JSON。",
                );
            }
        },
    };
    let exchange_service = service.clone();
    let result = tokio::task::spawn_blocking(move || {
        exchange_service.exchange(&UreqHttp, &SystemClock, &assertion)
    })
    .await;
    match result {
        Ok(Ok(response)) => (StatusCode::OK, Json(json!(response))).into_response(),
        Ok(Err(error)) => exchange_error_response(error),
        Err(_) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "GitHub App token exchange 内部错误。",
        ),
    }
}

fn bearer_assertion(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("Bearer") {
        return None;
    }
    let token = token.trim();
    (!token.is_empty()).then(|| token.to_owned())
}

fn body_assertion(body: &[u8]) -> Result<Option<String>, ()> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    let value: serde_json::Value = serde_json::from_slice(body).map_err(|_| ())?;
    let assertion = value
        .get("assertion")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    Ok(assertion.map(ToOwned::to_owned))
}

fn exchange_error_response(error: ExchangeError) -> Response {
    let status = match error.kind {
        ExchangeErrorKind::NotConfigured => StatusCode::SERVICE_UNAVAILABLE,
        ExchangeErrorKind::Unauthorized => StatusCode::UNAUTHORIZED,
        ExchangeErrorKind::Forbidden => StatusCode::FORBIDDEN,
        ExchangeErrorKind::Replay => StatusCode::CONFLICT,
        ExchangeErrorKind::RateLimited => StatusCode::TOO_MANY_REQUESTS,
        ExchangeErrorKind::AppNotInstalled => StatusCode::NOT_FOUND,
        ExchangeErrorKind::Upstream => StatusCode::BAD_GATEWAY,
        ExchangeErrorKind::InvalidRequest => StatusCode::BAD_REQUEST,
    };
    error_response(status, &error.message)
}

fn error_response(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error": message}))).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::routing::post;
    use tower::ServiceExt;

    fn router(service: ExchangeService) -> Router {
        Router::new().route(
            "/exchange_github_app_token",
            post(exchange).layer(Extension(Arc::new(service))),
        )
    }

    #[tokio::test]
    async fn returns_503_when_app_is_not_configured() {
        let response = router(ExchangeService::new(ExchangeConfig::default()))
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/exchange_github_app_token")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn requires_bearer_or_json_assertion_when_configured() {
        let mut config = ExchangeConfig::default();
        config.app_id = Some("123".into());
        config.app_private_key = Some("placeholder".into());
        let response = router(ExchangeService::new(config.clone()))
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/exchange_github_app_token")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response = router(ExchangeService::new(config))
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/exchange_github_app_token")
                    .header(header::AUTHORIZATION, "Basic abc")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn accepts_bearer_and_legacy_json_assertion_formats() {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, "Bearer token-value".parse().unwrap());
        assert_eq!(bearer_assertion(&headers).as_deref(), Some("token-value"));
        headers.insert(header::AUTHORIZATION, "Basic token-value".parse().unwrap());
        assert_eq!(bearer_assertion(&headers), None);
        assert_eq!(
            body_assertion(br#"{"assertion":"body-token"}"#)
                .unwrap()
                .as_deref(),
            Some("body-token")
        );
        assert!(body_assertion(b"not-json").is_err());
        assert_eq!(body_assertion(b"   ").unwrap(), None);
    }

    #[test]
    fn maps_exchange_failures_to_stable_status_codes() {
        let cases = [
            (ExchangeErrorKind::NotConfigured, 503),
            (ExchangeErrorKind::Unauthorized, 401),
            (ExchangeErrorKind::Forbidden, 403),
            (ExchangeErrorKind::Replay, 409),
            (ExchangeErrorKind::RateLimited, 429),
            (ExchangeErrorKind::AppNotInstalled, 404),
            (ExchangeErrorKind::Upstream, 502),
            (ExchangeErrorKind::InvalidRequest, 400),
        ];
        for (kind, status) in cases {
            let response = exchange_error_response(ExchangeError {
                kind,
                message: "test".into(),
            });
            assert_eq!(response.status().as_u16(), status);
        }
    }
}
