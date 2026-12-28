// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! IM channel integrations (WeChat iLink, Feishu/Lark, WeCom AI Bot, iMessage via BlueBubbles).

pub(crate) mod adapter;
pub(crate) mod api;
pub(crate) mod authz;
pub(crate) mod dispatcher;
pub(crate) mod group_bridge;
pub(crate) mod im_send;
pub(crate) mod login;
pub(crate) mod manager;
pub(crate) mod platforms;
pub(crate) mod ws_util;

pub(crate) use manager::ChannelManager;

use axum::Router;
use axum::extract::{DefaultBodyLimit, Extension, Path};
use axum::routing::{get, post};
use std::sync::Arc;

use crate::AppState;

/// Routes mounted inside the main router (so gateway_auth covers `/api/channels*` while
/// `/webhooks/*` bypasses bearer auth and performs its own HMAC token check).
pub(crate) fn routes(manager: Arc<ChannelManager>) -> Router<AppState> {
    let webhook_routes = Router::<AppState>::new()
        .route(
            "/webhooks/bluebubbles/{channel_id}/{token}",
            post(bluebubbles_daemon_webhook),
        )
        .route("/webhooks/health", get(|| async { "ok" }))
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .layer(Extension(manager.clone()));

    api::management_routes::<AppState>()
        .layer(Extension(manager))
        .merge(webhook_routes)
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
mod tests;
