// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! IM channel integrations (WeChat iLink, Feishu/Lark, WeCom AI Bot, iMessage via BlueBubbles).

pub(crate) mod adapter;
pub(crate) mod api;
pub(crate) mod authz;
pub(crate) mod dispatcher;
pub(crate) mod group_bridge;
pub(crate) mod im_recall;
pub(crate) mod im_search;
pub(crate) mod im_send;
pub(crate) mod login;
pub(crate) mod manager;
pub(crate) mod media;
pub(crate) mod platforms;
pub(crate) mod snowluma_deploy;
pub(crate) mod ws_util;

pub(crate) use manager::ChannelManager;

use axum::Router;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{DefaultBodyLimit, Extension, Path};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use std::sync::Arc;

use crate::AppState;

/// Routes mounted inside the main router (so gateway_auth covers `/api/channels*` while
/// `/webhooks/*` bypasses bearer auth and performs its own HMAC token check).
pub(crate) fn routes(manager: Arc<ChannelManager>) -> Router<AppState> {
    let bb_webhooks = Router::<AppState>::new()
        .route(
            "/webhooks/bluebubbles/{channel_id}/{token}",
            post(bluebubbles_daemon_webhook),
        )
        .layer(DefaultBodyLimit::max(1024 * 1024));

    let snowluma_webhooks = Router::<AppState>::new()
        .route(
            "/webhooks/snowluma/{channel_id}/{token}",
            get(snowluma_ws_upgrade).post(snowluma_http_report),
        )
        .layer(DefaultBodyLimit::max(4 * 1024 * 1024));

    let webhook_routes = bb_webhooks
        .merge(snowluma_webhooks)
        .route("/webhooks/health", get(|| async { "ok" }))
        .layer(Extension(manager.clone()));

    api::management_routes::<AppState>()
        .layer(Extension(manager.clone()))
        .merge(deploy_router(manager))
        .merge(webhook_routes)
}

fn snowluma_deploy_root(manager: &ChannelManager) -> std::path::PathBuf {
    // ChannelStore root is `<blora_home>/channels`; the deployment must live
    // beside it under the same home so isolated daemons/tests never share or
    // stop the user's real SnowLuma instance.
    manager
        .store
        .root()
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| std::path::PathBuf::from(".blora"))
        .join("snowluma")
}

fn deploy_router(manager: Arc<ChannelManager>) -> Router<AppState> {
    let root = snowluma_deploy_root(&manager);
    let deploy = if let Some(existing) = manager.snowluma_deploy.get() {
        existing.clone()
    } else {
        let created = snowluma_deploy::SnowLumaDeployManager::new(
            root,
            manager.clone(),
            manager.daemon_base.clone(),
        );
        let _ = manager.snowluma_deploy.set(created.clone());
        created
    };
    snowluma_deploy::routes::<AppState>(deploy)
}

async fn snowluma_ws_upgrade(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    Path((channel_id, token)): Path<(String, String)>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> axum::response::Response {
    let Some(shared) = mgr.snowluma_shared(&channel_id, &token).await else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let role = headers
        .get("x-client-role")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    ws.on_upgrade(move |socket| {
        platforms::snowluma::transport::serve_reverse_ws(socket, shared, role)
    })
}

async fn snowluma_http_report(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    Path((channel_id, token)): Path<(String, String)>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> axum::response::Response {
    let Some(shared) = mgr.snowluma_shared(&channel_id, &token).await else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let mut resp = platforms::snowluma::handle_http_report(&shared, &headers, &body).await;
    resp.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    resp
}

async fn bluebubbles_daemon_webhook(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    Path((channel_id, token)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> axum::response::Response {
    let mut resp = mgr
        .handle_bluebubbles_webhook(&channel_id, &token, &body)
        .await;
    resp.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    resp
}

#[cfg(test)]
mod snowluma_tests;
#[cfg(test)]
mod tests;
