// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! HTTP management API (`/api/channels*`) and public BlueBubbles webhook (`/webhooks/bluebubbles/*`).

use super::manager::ChannelManager;
use axum::extract::{DefaultBodyLimit, Extension, Path, Query};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use blora_types::channels::{
    ChannelConfig, GROUP_SCOPE_ALL, GROUP_SCOPE_AUTHORIZED, GroupSettingsPatch,
    PairingApproveOutcome,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) fn management_routes<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new()
        .route("/api/channels", get(list_channels).post(create_channel))
        .route("/api/channels/pairing", get(list_pairing))
        .route("/api/channels/pairing/approve", post(approve_pairing))
        .route("/api/channels/pairing/revoke", post(revoke_pairing))
        .route("/api/channels/groups", get(list_groups).post(upsert_group))
        .route("/api/channels/groups/scope", post(set_group_scope))
        .route("/api/channels/groups/revoke", post(revoke_group_auth))
        .route("/api/channels/groups/settings", post(update_group_settings))
        .route("/api/channels/groups/timeline", get(group_timeline))
        .route(
            "/api/channels/groups/timeline/clear",
            post(clear_group_timeline),
        )
        .route("/api/channels/groups/wake-logs", get(group_wake_logs))
        .route(
            "/api/channels/groups/channel-settings",
            post(update_group_channel_settings),
        )
        .route("/api/channels/qq/status", get(qq_status))
        .route("/api/channels/weixin/qr/start", post(weixin_qr_start))
        .route("/api/channels/weixin/qr/{login_id}", get(weixin_qr_status))
        .route(
            "/api/channels/feishu/onboard/start",
            post(feishu_onboard_start),
        )
        .route(
            "/api/channels/feishu/onboard/{login_id}",
            get(feishu_onboard_status),
        )
        .route(
            "/api/channels/{id}",
            get(get_channel).put(update_channel).delete(delete_channel),
        )
        .route("/api/channels/{id}/start", post(start_channel))
        .route("/api/channels/{id}/stop", post(stop_channel))
        .route("/api/channels/{id}/restart", post(restart_channel))
        .layer(DefaultBodyLimit::max(1024 * 1024))
}

fn err_json(status: StatusCode, message: &str) -> axum::response::Response {
    (status, Json(json!({"error": message}))).into_response()
}

fn ok_info(info: blora_types::channels::ChannelStatusInfo) -> axum::response::Response {
    (
        StatusCode::OK,
        Json(serde_json::to_value(info).unwrap_or(Value::Null)),
    )
        .into_response()
}

async fn list_channels(Extension(mgr): Extension<Arc<ChannelManager>>) -> axum::response::Response {
    let list = mgr.list_status().await;
    (StatusCode::OK, Json(json!({"channels": list}))).into_response()
}

async fn get_channel(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    Path(id): Path<String>,
) -> axum::response::Response {
    match mgr.status_info(&id).await {
        Some(info) => ok_info(info),
        None => err_json(StatusCode::NOT_FOUND, "渠道不存在"),
    }
}

fn slug_for_platform(platform: &str) -> String {
    match platform {
        "weixin" => "weixin".to_owned(),
        "feishu" => "feishu".to_owned(),
        "wecom" => "wecom".to_owned(),
        "bluebubbles" => "imessage".to_owned(),
        "qq" => "qq".to_owned(),
        "snowluma" => "snowluma".to_owned(),
        _ => "channel".to_owned(),
    }
}

async fn unique_channel_id(mgr: &ChannelManager, base: &str) -> String {
    let mut candidate = base.to_owned();
    let mut n = 2;
    while mgr.store.get(&candidate).ok().flatten().is_some() {
        candidate = format!("{base}-{n}");
        n += 1;
    }
    candidate
}

async fn create_channel(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    Json(mut cfg): Json<ChannelConfig>,
) -> axum::response::Response {
    if cfg.id.trim().is_empty() {
        cfg.id = unique_channel_id(&mgr, &slug_for_platform(&cfg.platform)).await;
    }
    if cfg.platform.trim().is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "platform 不能为空");
    }
    match mgr.upsert_channel(cfg).await {
        Ok(info) => (
            StatusCode::CREATED,
            Json(serde_json::to_value(info).unwrap_or(Value::Null)),
        )
            .into_response(),
        Err(err) => err_json(StatusCode::BAD_REQUEST, &err),
    }
}

async fn update_channel(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    Path(id): Path<String>,
    Json(value): Json<Value>,
) -> axum::response::Response {
    let existing = match mgr.store.get(&id) {
        Ok(Some(cfg)) => cfg,
        Ok(None) => return err_json(StatusCode::NOT_FOUND, "渠道不存在"),
        Err(err) => {
            return err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("读取配置失败: {err}"),
            );
        }
    };
    // Preserve group-chat settings when older clients omit them from a channel update.
    let mut value = value;
    if let Some(obj) = value.as_object_mut() {
        let existing_value = serde_json::to_value(&existing).unwrap_or(Value::Null);
        for key in [
            "wakeClassifierProvider",
            "wakeClassifierModel",
            "timelineRetentionDays",
            "timelineMaxMessagesPerGroup",
            "arkTemplateId",
        ] {
            if !obj.contains_key(key)
                && let Some(previous) = existing_value.get(key)
            {
                obj.insert(key.to_owned(), previous.clone());
            }
        }
    }
    let mut cfg: ChannelConfig = match serde_json::from_value(value) {
        Ok(cfg) => cfg,
        Err(err) => return err_json(StatusCode::BAD_REQUEST, &format!("无效的渠道配置: {err}")),
    };
    cfg.id = id.clone();
    if cfg.platform.trim().is_empty() {
        cfg.platform = existing.platform.clone();
    }
    cfg.preserve_omitted_secrets(&existing);
    match mgr.upsert_channel(cfg).await {
        Ok(info) => ok_info(info),
        Err(err) => err_json(StatusCode::BAD_REQUEST, &err),
    }
}

async fn delete_channel(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    Path(id): Path<String>,
) -> axum::response::Response {
    match mgr.delete_channel(&id).await {
        Ok(()) => (StatusCode::OK, Json(json!({"deleted": id}))).into_response(),
        Err(err) => err_json(StatusCode::BAD_REQUEST, &err),
    }
}

async fn start_channel(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    Path(id): Path<String>,
) -> axum::response::Response {
    match mgr.store.get(&id) {
        Ok(Some(mut cfg)) => {
            cfg.enabled = true;
            if let Err(err) = mgr.store.save(&cfg) {
                return err_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &format!("保存配置失败: {err}"),
                );
            }
            mgr.start_channel(cfg).await;
            match mgr.status_info(&id).await {
                Some(info) => ok_info(info),
                None => err_json(StatusCode::INTERNAL_SERVER_ERROR, "读取状态失败"),
            }
        }
        Ok(None) => err_json(StatusCode::NOT_FOUND, "渠道不存在"),
        Err(err) => err_json(StatusCode::INTERNAL_SERVER_ERROR, &format!("{err}")),
    }
}

async fn stop_channel(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    Path(id): Path<String>,
) -> axum::response::Response {
    if let Ok(Some(mut cfg)) = mgr.store.get(&id) {
        cfg.enabled = false;
        let _ = mgr.store.save(&cfg);
    }
    mgr.stop_channel(&id).await;
    match mgr.status_info(&id).await {
        Some(info) => ok_info(info),
        None => err_json(StatusCode::NOT_FOUND, "渠道不存在"),
    }
}

async fn restart_channel(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    Path(id): Path<String>,
) -> axum::response::Response {
    if let Ok(Some(mut cfg)) = mgr.store.get(&id) {
        if !cfg.enabled {
            cfg.enabled = true;
            let _ = mgr.store.save(&cfg);
        }
    }
    match mgr.restart_channel(&id).await {
        Ok(()) => match mgr.status_info(&id).await {
            Some(info) => ok_info(info),
            None => err_json(StatusCode::NOT_FOUND, "渠道不存在"),
        },
        Err(err) => err_json(StatusCode::BAD_REQUEST, &err),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QrStartBody {
    channel_id: Option<String>,
    base_url: Option<String>,
}

async fn weixin_qr_start(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    body: Option<Json<QrStartBody>>,
) -> axum::response::Response {
    let (channel_id, base_url) = match body {
        Some(Json(b)) => (b.channel_id, b.base_url),
        None => (None, None),
    };
    match mgr.login.start_weixin(&mgr, channel_id, base_url) {
        Ok(resp) => (
            StatusCode::OK,
            Json(serde_json::to_value(resp).unwrap_or(Value::Null)),
        )
            .into_response(),
        Err(err) => err_json(StatusCode::BAD_REQUEST, &err),
    }
}

async fn weixin_qr_status(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    Path(login_id): Path<String>,
) -> axum::response::Response {
    let resp = mgr.login.weixin_status(&login_id);
    (
        StatusCode::OK,
        Json(serde_json::to_value(resp).unwrap_or(Value::Null)),
    )
        .into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FeishuOnboardBody {
    channel_id: Option<String>,
    accounts_base_url: Option<String>,
}

async fn feishu_onboard_start(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    body: Option<Json<FeishuOnboardBody>>,
) -> axum::response::Response {
    let (channel_id, accounts_base) = match body {
        Some(Json(b)) => (b.channel_id, b.accounts_base_url),
        None => (None, None),
    };
    match mgr.login.start_feishu(&mgr, channel_id, accounts_base) {
        Ok(resp) => (
            StatusCode::OK,
            Json(serde_json::to_value(resp).unwrap_or(Value::Null)),
        )
            .into_response(),
        Err(err) => err_json(StatusCode::BAD_REQUEST, &err),
    }
}

async fn feishu_onboard_status(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    Path(login_id): Path<String>,
) -> axum::response::Response {
    let resp = mgr.login.feishu_status(&login_id);
    (
        StatusCode::OK,
        Json(serde_json::to_value(resp).unwrap_or(Value::Null)),
    )
        .into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PairingQuery {
    channel_id: Option<String>,
}

async fn list_pairing(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    Query(query): Query<PairingQuery>,
) -> axum::response::Response {
    let now_ms = chrono::Utc::now().timestamp_millis();
    match mgr.pairing.snapshot(query.channel_id.as_deref(), now_ms) {
        Ok(snapshot) => (
            StatusCode::OK,
            Json(serde_json::to_value(snapshot).unwrap_or(Value::Null)),
        )
            .into_response(),
        Err(err) => err_json(StatusCode::INTERNAL_SERVER_ERROR, &format!("{err}")),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApproveBody {
    channel_id: String,
    code_or_user: Option<String>,
    code: Option<String>,
    user_id: Option<String>,
}

async fn approve_pairing(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    Json(body): Json<ApproveBody>,
) -> axum::response::Response {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let cid = &body.channel_id;
    // Explicit code field, or code_or_user looking like an 8-char code.
    if let Some(code) = body.code.as_deref().or_else(|| {
        let raw = body.code_or_user.as_deref()?;
        let clean = raw.trim().to_ascii_uppercase();
        if clean.len() == 8 && clean.chars().all(|c| c.is_ascii_alphanumeric()) {
            // Could also be a user id of length 8; try code first then user_id fallback below.
            Some(raw)
        } else {
            None
        }
    }) {
        match mgr.pairing.approve_with_code(cid, code, now_ms) {
            Ok(PairingApproveOutcome::Approved { user_id }) => {
                return (
                    StatusCode::OK,
                    Json(json!({"approved": true, "userId": user_id})),
                )
                    .into_response();
            }
            Ok(PairingApproveOutcome::Locked { remaining_secs }) => {
                return err_json(
                    StatusCode::TOO_MANY_REQUESTS,
                    &format!("配对码错误次数过多，已锁定（剩余 {remaining_secs} 秒）"),
                );
            }
            Ok(PairingApproveOutcome::InvalidOrExpired) => {
                // Fall through to user_id lookup when code_or_user was supplied without explicit `code`.
                if body.code.is_some() {
                    return err_json(StatusCode::BAD_REQUEST, "配对码无效或已过期");
                }
            }
            Err(err) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, &format!("{err}")),
        }
    }

    let user_id = body
        .user_id
        .clone()
        .or_else(|| body.code_or_user.clone())
        .or_else(|| body.code.clone());
    let Some(uid) = user_id.filter(|s| !s.trim().is_empty()) else {
        return err_json(
            StatusCode::BAD_REQUEST,
            "需要提供 code、codeOrUser 或 userId",
        );
    };
    match mgr.pairing.approve_user(cid, uid.trim(), now_ms) {
        Ok(Some(u)) => {
            (StatusCode::OK, Json(json!({"approved": true, "userId": u}))).into_response()
        }
        Ok(None) => err_json(StatusCode::NOT_FOUND, "未找到该用户的待批准配对请求"),
        Err(err) => err_json(StatusCode::INTERNAL_SERVER_ERROR, &format!("{err}")),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RevokeBody {
    channel_id: String,
    user_id: String,
}

async fn revoke_pairing(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    Json(body): Json<RevokeBody>,
) -> axum::response::Response {
    match mgr.pairing.revoke(&body.channel_id, &body.user_id) {
        Ok(()) => (StatusCode::OK, Json(json!({"revoked": true}))).into_response(),
        Err(err) => err_json(StatusCode::INTERNAL_SERVER_ERROR, &format!("{err}")),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GroupQuery {
    channel_id: Option<String>,
}

async fn list_groups(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    Query(q): Query<GroupQuery>,
) -> axum::response::Response {
    let snap = mgr.groups.snapshot(q.channel_id.as_deref());
    (
        StatusCode::OK,
        Json(serde_json::to_value(snap).unwrap_or(Value::Null)),
    )
        .into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GroupApproveBody {
    channel_id: String,
    group_id: String,
    member_scope: Option<String>,
    /// Platform hint when manually adding a new group (defaults to channel's platform).
    platform: Option<String>,
}

async fn upsert_group(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    Json(body): Json<GroupApproveBody>,
) -> axum::response::Response {
    let cid = body.channel_id.trim();
    let gid = body.group_id.trim();
    if cid.is_empty() || gid.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "channelId 和 groupId 不能为空");
    }
    if body
        .member_scope
        .as_deref()
        .is_some_and(|s| s != GROUP_SCOPE_ALL && s != GROUP_SCOPE_AUTHORIZED)
    {
        return err_json(
            StatusCode::BAD_REQUEST,
            "memberScope 只能是 authorized（仅私聊已授权成员）或 all（所有人可用）",
        );
    }
    let platform = body
        .platform
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| mgr.store.get(cid).ok().flatten().map(|c| c.platform))
        .unwrap_or_else(|| "unknown".to_owned());
    let now_ms = chrono::Utc::now().timestamp_millis();
    match mgr.groups.approve_group(
        cid,
        &platform,
        gid,
        body.member_scope.as_deref(),
        None,
        now_ms,
    ) {
        Ok(view) => {
            mgr.notify_group(
                cid,
                gid,
                &format!(
                    "✅ 本群已获管理员授权，现在可以 @ 我对话了。\n成员范围：{}",
                    group_scope_text(&view.member_scope)
                ),
            )
            .await;
            (
                StatusCode::OK,
                Json(serde_json::to_value(view).unwrap_or(Value::Null)),
            )
                .into_response()
        }
        Err(err) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("保存群授权失败: {err}"),
        ),
    }
}

fn group_scope_text(member_scope: &str) -> &'static str {
    if member_scope == GROUP_SCOPE_ALL {
        "所有人可用（工具审批仍仅限私聊已授权成员）"
    } else {
        "仅私聊已授权成员可用"
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GroupScopeBody {
    channel_id: String,
    group_id: String,
    member_scope: String,
}

async fn set_group_scope(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    Json(body): Json<GroupScopeBody>,
) -> axum::response::Response {
    if body.member_scope != GROUP_SCOPE_ALL && body.member_scope != GROUP_SCOPE_AUTHORIZED {
        return err_json(
            StatusCode::BAD_REQUEST,
            "memberScope 只能是 authorized 或 all",
        );
    }
    match mgr
        .groups
        .set_member_scope(&body.channel_id, &body.group_id, &body.member_scope)
    {
        Ok(Some(view)) => {
            mgr.notify_group(
                &body.channel_id,
                &body.group_id,
                &format!(
                    "🔄 管理员已将本群成员范围切换为：{}",
                    group_scope_text(&view.member_scope)
                ),
            )
            .await;
            (
                StatusCode::OK,
                Json(serde_json::to_value(view).unwrap_or(Value::Null)),
            )
                .into_response()
        }
        Ok(None) => err_json(StatusCode::NOT_FOUND, "该群尚未批准，请先批准群授权"),
        Err(err) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("切换成员范围失败: {err}"),
        ),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GroupRevokeBody {
    channel_id: String,
    group_id: String,
}

async fn revoke_group_auth(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    Json(body): Json<GroupRevokeBody>,
) -> axum::response::Response {
    match mgr.groups.revoke_group(&body.channel_id, &body.group_id) {
        Ok(removed) => {
            if removed {
                mgr.notify_group(
                    &body.channel_id,
                    &body.group_id,
                    "🔒 管理员已撤销本群授权，本群暂时无法使用 Blora Agent。",
                )
                .await;
            }
            (StatusCode::OK, Json(json!({"revoked": removed}))).into_response()
        }
        Err(err) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("撤销群授权失败: {err}"),
        ),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GroupSettingsBody {
    channel_id: String,
    group_id: String,
    #[serde(flatten)]
    patch: GroupSettingsPatch,
}

async fn update_group_settings(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    Json(body): Json<GroupSettingsBody>,
) -> axum::response::Response {
    if body.channel_id.trim().is_empty() || body.group_id.trim().is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "channelId 和 groupId 不能为空");
    }
    match mgr
        .groups
        .update_group_settings(&body.channel_id, &body.group_id, body.patch)
    {
        Ok(Some(view)) => (
            StatusCode::OK,
            Json(serde_json::to_value(view).unwrap_or(Value::Null)),
        )
            .into_response(),
        Ok(None) => err_json(StatusCode::NOT_FOUND, "该群尚未批准，请先批准群授权"),
        Err(err) => err_json(StatusCode::BAD_REQUEST, &format!("更新群设置失败: {err}")),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GroupTimelineQuery {
    #[serde(default)]
    channel_id: String,
    #[serde(default)]
    group_id: String,
    #[serde(default)]
    session_id: Option<String>,
    limit: Option<usize>,
    before_seq: Option<i64>,
    after_seq: Option<i64>,
}

async fn group_timeline(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    Query(q): Query<GroupTimelineQuery>,
) -> axum::response::Response {
    let Some(runtime) = mgr.runtime() else {
        return err_json(StatusCode::SERVICE_UNAVAILABLE, "运行时尚未就绪");
    };
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let result = tokio::task::spawn_blocking(move || -> Result<(Value,), String> {
        let scope = if q.channel_id.trim().is_empty() || q.group_id.trim().is_empty() {
            let session_key = q.session_id.as_deref().unwrap_or_default().trim();
            let sid = blora_types::SessionId::parse(session_key).map_err(|err| err.to_string())?;
            runtime
                .group_timeline_scope_for_session(&sid)
                .map_err(|err| err.to_string())?
        } else {
            Some((q.channel_id, q.group_id))
        };
        let Some((channel_id, group_id)) = scope else {
            return Ok((
                json!({ "messages": [], "bound": false, "channelId": null, "groupId": null }),
            ));
        };
        let messages = if let Some(after) = q.after_seq {
            runtime.list_group_messages_after(&channel_id, &group_id, after, limit)
        } else if let Some(before) = q.before_seq {
            runtime.list_group_messages_before(&channel_id, &group_id, before, limit)
        } else {
            runtime.list_group_messages(&channel_id, &group_id, limit)
        }
        .map_err(|err| err.to_string())?;
        Ok((json!({
            "messages": messages,
            "bound": true,
            "channelId": channel_id,
            "groupId": group_id,
        }),))
    })
    .await;
    match result {
        Ok(Ok((body,))) => (StatusCode::OK, Json(body)).into_response(),
        Ok(Err(err)) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("读取群时间线失败: {err}"),
        ),
        Err(err) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("读取群时间线异常: {err}"),
        ),
    }
}

async fn clear_group_timeline(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    Json(body): Json<GroupRevokeBody>,
) -> axum::response::Response {
    let Some(runtime) = mgr.runtime() else {
        return err_json(StatusCode::SERVICE_UNAVAILABLE, "运行时尚未就绪");
    };
    let channel_id = body.channel_id.trim().to_owned();
    let group_id = body.group_id.trim().to_owned();
    if channel_id.is_empty() || group_id.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "channelId 和 groupId 不能为空");
    }
    let result =
        tokio::task::spawn_blocking(move || runtime.clear_group_timeline(&channel_id, &group_id))
            .await;
    match result {
        Ok(Ok(cleared)) => (StatusCode::OK, Json(json!({ "cleared": cleared }))).into_response(),
        Ok(Err(err)) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("清空群时间线失败: {err}"),
        ),
        Err(err) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("清空群时间线异常: {err}"),
        ),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WakeLogQuery {
    channel_id: Option<String>,
    group_id: Option<String>,
    limit: Option<usize>,
}

async fn group_wake_logs(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    Query(q): Query<WakeLogQuery>,
) -> axum::response::Response {
    let Some(runtime) = mgr.runtime() else {
        return err_json(StatusCode::SERVICE_UNAVAILABLE, "运行时尚未就绪");
    };
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let result = tokio::task::spawn_blocking(move || {
        runtime.list_group_wake_logs(q.channel_id.as_deref(), q.group_id.as_deref(), limit)
    })
    .await;
    match result {
        Ok(Ok(logs)) => (StatusCode::OK, Json(json!({ "logs": logs }))).into_response(),
        Ok(Err(err)) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("读取唤醒日志失败: {err}"),
        ),
        Err(err) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("读取唤醒日志异常: {err}"),
        ),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GroupChannelSettingsBody {
    channel_id: String,
    wake_classifier_provider: Option<String>,
    wake_classifier_model: Option<String>,
    timeline_retention_days: Option<u32>,
    timeline_max_messages_per_group: Option<u32>,
    ark_template_id: Option<String>,
    group_policy: Option<String>,
}

async fn update_group_channel_settings(
    Extension(mgr): Extension<Arc<ChannelManager>>,
    Json(body): Json<GroupChannelSettingsBody>,
) -> axum::response::Response {
    let cid = body.channel_id.trim();
    if cid.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "channelId 不能为空");
    }
    let Some(mut cfg) = mgr.store.get(cid).ok().flatten() else {
        return err_json(StatusCode::NOT_FOUND, "渠道不存在");
    };
    if let Some(days) = body.timeline_retention_days {
        if days == 0 {
            return err_json(StatusCode::BAD_REQUEST, "timelineRetentionDays 必须 >= 1");
        }
        cfg.timeline_retention_days = days;
    }
    if let Some(max) = body.timeline_max_messages_per_group {
        if max == 0 {
            return err_json(
                StatusCode::BAD_REQUEST,
                "timelineMaxMessagesPerGroup 必须 >= 1",
            );
        }
        cfg.timeline_max_messages_per_group = max;
    }
    let normalize = |value: String| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        }
    };
    if let Some(provider) = body.wake_classifier_provider {
        cfg.wake_classifier_provider = normalize(provider);
    }
    if let Some(model) = body.wake_classifier_model {
        cfg.wake_classifier_model = normalize(model);
    }
    if let Some(ark) = body.ark_template_id {
        cfg.ark_template_id = normalize(ark);
    }
    if let Some(policy) = body.group_policy {
        let policy = policy.trim().to_owned();
        if !matches!(
            policy.as_str(),
            "disabled" | "mention" | "allowlist" | "open" | "pairing"
        ) {
            return err_json(
                StatusCode::BAD_REQUEST,
                &format!("未知 group_policy: {policy}"),
            );
        }
        cfg.group_policy = policy;
    }
    match mgr.upsert_channel(cfg).await {
        Ok(info) => ok_info(info),
        Err(err) => err_json(StatusCode::BAD_REQUEST, &err),
    }
}

async fn qq_status(Extension(mgr): Extension<Arc<ChannelManager>>) -> axum::response::Response {
    let list = mgr.list_status().await;
    let mut online = false;
    let mut channels = Vec::new();
    for info in list {
        if info.config.platform != "qq" && info.config.platform != "snowluma" {
            continue;
        }
        let is_online = info.state == "online" && info.connected_at.is_some();
        online |= is_online;
        channels.push(json!({
            "id": info.config.id,
            "name": info.config.name,
            "enabled": info.config.enabled,
            "state": info.state,
            "online": is_online,
            "lastError": info.last_error,
            "connectedAt": info.connected_at,
            "groupPolicy": info.config.group_policy,
            "timelineRetentionDays": info.config.timeline_retention_days,
            "timelineMaxMessagesPerGroup": info.config.timeline_max_messages_per_group,
            "wakeClassifierProvider": info.config.wake_classifier_provider,
            "wakeClassifierModel": info.config.wake_classifier_model,
            "arkTemplateId": info.config.ark_template_id,
            "platformPermissions": info.platform_permissions,
            "groupPermissions": info.group_permissions,
        }));
    }
    (
        StatusCode::OK,
        Json(json!({
            "online": online,
            "channels": channels,
            "diagnostics": {
                "fullGroupMessageHint": "若群内非 @ 消息没有出现在时间线，请在 QQ 开放平台为机器人开通「群聊全量消息」权限（GROUP_MESSAGE_CREATE）；未开通时仅能基于被 @ 的消息积累上下文，observe/proactive 仍可工作但感知不完整。"
            }
        })),
    )
        .into_response()
}
