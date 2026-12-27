// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Interactive onboarding sessions (WeChat iLink QR scan and Feishu app registration QR).

use super::manager::ChannelManager;
use super::platforms::feishu::api::{
    OnboardPoll, default_accounts_base, onboard_begin, onboard_poll,
};
use super::platforms::weixin::{QrPoll, fetch_qr_code, poll_qr_status};
use super::ws_util::is_safe_base_url;
use blora_types::channels::{ChannelConfig, QrLoginStartResponse, QrLoginStatusResponse};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone)]
struct LoginSession {
    qr_url: String,
    status: String, // wait | scanned | expired | confirmed | failed
    message: Option<String>,
    result_channel_id: Option<String>,
    expires_at_ms: i64,
    created_at_ms: i64,
}

pub(crate) struct LoginManager {
    sessions: Arc<Mutex<HashMap<String, LoginSession>>>,
}

fn render_qr_svg(content: &str) -> Option<String> {
    if content.trim().is_empty() {
        return None;
    }
    let code = qrcode::QrCode::new(content.as_bytes()).ok()?;
    let mut renderer = code.render::<qrcode::render::svg::Color>();
    renderer.min_dimensions(256, 256).quiet_zone(true);
    Some(renderer.build())
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

impl Default for LoginManager {
    fn default() -> Self {
        Self::new()
    }
}

impl LoginManager {
    pub fn new() -> Self {
        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn cleanup(map: &mut HashMap<String, LoginSession>) {
        let cutoff = now_ms() - 2 * 3600 * 1000;
        map.retain(|_, s| s.created_at_ms > cutoff);
    }

    fn get_public(&self, login_id: &str) -> QrLoginStatusResponse {
        let map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(login_id) {
            Some(s) => {
                let status = if s.status != "confirmed"
                    && s.status != "failed"
                    && now_ms() > s.expires_at_ms
                {
                    "expired".to_owned()
                } else {
                    s.status.clone()
                };
                let show_qr = s.status != "confirmed" && s.status != "failed";
                let qr_url = if show_qr {
                    Some(s.qr_url.clone())
                } else {
                    None
                };
                let qr_svg = if show_qr {
                    render_qr_svg(&s.qr_url)
                } else {
                    None
                };
                QrLoginStatusResponse {
                    status,
                    qr_url,
                    qr_svg,
                    channel_id: s.result_channel_id.clone(),
                    message: s.message.clone(),
                }
            }
            None => QrLoginStatusResponse {
                status: "failed".to_owned(),
                qr_url: None,
                qr_svg: None,
                channel_id: None,
                message: Some("登录会话不存在或已过期，请重新发起".to_owned()),
            },
        }
    }

    pub fn start_weixin(
        &self,
        manager: &Arc<ChannelManager>,
        target_channel_id: Option<String>,
        custom_base_url: Option<String>,
    ) -> Result<QrLoginStartResponse, String> {
        let base_url = custom_base_url
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "https://ilinkai.weixin.qq.com".to_owned());
        if !is_safe_base_url(&base_url) {
            return Err("baseUrl 必须是 https:// 或本机回环 http:// 地址".to_owned());
        }
        // Preflight fetch first QR code synchronously (fast HTTP).
        let first = fetch_qr_code(&base_url)?;
        let login_id = uuid::Uuid::new_v4().simple().to_string();
        let expires_at_ms = now_ms() + 480_000;

        {
            let mut map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            Self::cleanup(&mut map);
            map.insert(
                login_id.clone(),
                LoginSession {
                    qr_url: first.qr_url.clone(),
                    status: "wait".to_owned(),
                    message: None,
                    result_channel_id: None,
                    expires_at_ms,
                    created_at_ms: now_ms(),
                },
            );
        }

        let sessions = self.sessions.clone();
        let lid = login_id.clone();
        let manager_ref = Arc::clone(manager);
        tokio::spawn(async move {
            let started = Instant::now();
            let mut current_base = base_url.clone();
            let mut qr_token = first.qr_token;
            let mut refreshes = 0u32;

            while started.elapsed() < Duration::from_secs(480) {
                {
                    let map = sessions.lock().unwrap_or_else(|e| e.into_inner());
                    if map
                        .get(&lid)
                        .is_some_and(|s| s.status == "confirmed" || s.status == "failed")
                    {
                        return;
                    }
                }
                tokio::time::sleep(Duration::from_millis(900)).await;

                let (b, tok) = (current_base.clone(), qr_token.clone());
                let poll = tokio::task::spawn_blocking(move || poll_qr_status(&b, &tok)).await;
                match poll {
                    Ok(Ok((QrPoll::Wait, _))) => {}
                    Ok(Ok((QrPoll::Scanned, next_base))) => {
                        current_base = next_base;
                        let mut map = sessions.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(s) = map.get_mut(&lid) {
                            s.status = "scanned".to_owned();
                        }
                    }
                    Ok(Ok((QrPoll::Expired, _))) => {
                        if refreshes >= 3 {
                            let mut map = sessions.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(s) = map.get_mut(&lid) {
                                s.status = "expired".to_owned();
                                s.message = Some("二维码多次过期，请重新发起扫码".to_owned());
                            }
                            return;
                        }
                        refreshes += 1;
                        let b = current_base.clone();
                        if let Ok(Ok(fresh)) =
                            tokio::task::spawn_blocking(move || fetch_qr_code(&b)).await
                        {
                            qr_token = fresh.qr_token;
                            let mut map = sessions.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(s) = map.get_mut(&lid) {
                                s.qr_url = fresh.qr_url;
                                s.status = "wait".to_owned();
                                s.expires_at_ms = now_ms() + 300_000;
                            }
                        }
                    }
                    Ok(Ok((
                        QrPoll::Confirmed {
                            account_id,
                            token,
                            base_url: returned_base,
                            user_id: owner_user_id,
                        },
                        _,
                    ))) => {
                        // Build or reuse channel config.
                        let mut cfg = match &target_channel_id {
                            Some(id) => manager_ref
                                .store
                                .get(id)
                                .ok()
                                .flatten()
                                .unwrap_or_else(|| ChannelConfig::new("weixin", id)),
                            None => {
                                let base_slug = slugify("weixin", &account_id);
                                let mut id = base_slug.clone();
                                let mut n = 2;
                                while manager_ref.store.get(&id).ok().flatten().is_some() {
                                    id = format!("{base_slug}-{n}");
                                    n += 1;
                                }
                                let mut c = ChannelConfig::new("weixin", &id);
                                c.group_policy = "disabled".to_owned();
                                c
                            }
                        };
                        cfg.platform = "weixin".to_owned();
                        cfg.account_id = Some(account_id);
                        cfg.token = Some(token);
                        // Use returned base_url only when https or loopback http; otherwise keep default.
                        let safe_returned = if is_safe_base_url(&returned_base) {
                            Some(returned_base)
                        } else {
                            None
                        };
                        cfg.base_url = safe_returned.or(Some(current_base.clone()));
                        if target_channel_id.is_none()
                            && let Some(uid) = owner_user_id
                            && !uid.trim().is_empty()
                        {
                            cfg.allowed_users = vec![uid];
                            cfg.dm_policy = "pairing".to_owned();
                        }
                        cfg.enabled = true;
                        let upsert_result = manager_ref.upsert_channel(cfg).await;
                        let mut map = sessions.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(s) = map.get_mut(&lid) {
                            match upsert_result {
                                Ok(info) => {
                                    s.status = "confirmed".to_owned();
                                    s.result_channel_id = Some(info.config.id);
                                }
                                Err(err) => {
                                    s.status = "failed".to_owned();
                                    s.message = Some(format!("保存微信渠道配置失败: {err}"));
                                }
                            }
                        }
                        return;
                    }
                    Ok(Err(err)) => {
                        // Transient poll errors: keep trying until overall timeout, record last message.
                        let mut map = sessions.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(s) = map.get_mut(&lid) {
                            s.message = Some(err);
                        }
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "weixin qr poll task join error");
                        break;
                    }
                }
            }
            let mut map = sessions.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(s) = map.get_mut(&lid)
                && s.status != "confirmed"
            {
                s.status = "expired".to_owned();
                s.message
                    .get_or_insert_with(|| "扫码超时，请重新发起".to_owned());
            }
        });

        let qr_svg = render_qr_svg(&first.qr_url);
        Ok(QrLoginStartResponse {
            login_id,
            qr_url: first.qr_url.clone(),
            expires_at_ms,
            qr_svg,
        })
    }

    pub fn weixin_status(&self, login_id: &str) -> QrLoginStatusResponse {
        self.get_public(login_id)
    }

    pub fn start_feishu(
        &self,
        manager: &Arc<ChannelManager>,
        target_channel_id: Option<String>,
        custom_accounts_base: Option<String>,
    ) -> Result<QrLoginStartResponse, String> {
        let accounts_base = custom_accounts_base
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| default_accounts_base("feishu").to_owned());
        if !is_safe_base_url(&accounts_base) {
            return Err("accountsBaseUrl 必须是 https:// 或本机回环 http:// 地址".to_owned());
        }
        let begin = onboard_begin(&accounts_base)?;
        let login_id = uuid::Uuid::new_v4().simple().to_string();
        let expires_at_ms = now_ms() + (begin.expire_secs.min(900) * 1000) as i64;

        {
            let mut map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            Self::cleanup(&mut map);
            map.insert(
                login_id.clone(),
                LoginSession {
                    qr_url: begin.verification_url.clone(),
                    status: "wait".to_owned(),
                    message: None,
                    result_channel_id: None,
                    expires_at_ms,
                    created_at_ms: now_ms(),
                },
            );
        }

        let sessions = self.sessions.clone();
        let lid = login_id.clone();
        let device_code = begin.device_code.clone();
        let interval_secs = begin.interval_secs.max(1);
        let manager_ref = Arc::clone(manager);

        tokio::spawn(async move {
            let deadline =
                tokio::time::Instant::now() + Duration::from_secs(begin.expire_secs.min(900));
            loop {
                if tokio::time::Instant::now() >= deadline {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(interval_secs)).await;
                {
                    let map = sessions.lock().unwrap_or_else(|e| e.into_inner());
                    if map
                        .get(&lid)
                        .is_some_and(|s| s.status == "confirmed" || s.status == "failed")
                    {
                        return;
                    }
                }
                let (ab, dc) = (accounts_base.clone(), device_code.clone());
                let res = tokio::task::spawn_blocking(move || onboard_poll(&ab, &dc)).await;
                match res {
                    Ok(Ok(OnboardPoll::Pending)) => {}
                    Ok(Ok(OnboardPoll::Confirmed {
                        app_id,
                        app_secret,
                        domain,
                        open_id,
                    })) => {
                        let mut cfg = match &target_channel_id {
                            Some(id) => manager_ref
                                .store
                                .get(id)
                                .ok()
                                .flatten()
                                .unwrap_or_else(|| ChannelConfig::new("feishu", id)),
                            None => {
                                let base_slug = slugify("feishu", &app_id);
                                let mut id = base_slug.clone();
                                let mut n = 2;
                                while manager_ref.store.get(&id).ok().flatten().is_some() {
                                    id = format!("{base_slug}-{n}");
                                    n += 1;
                                }
                                let mut c = ChannelConfig::new("feishu", &id);
                                // QR 建应用者本人默认直接加入白名单，首次私聊免配对。
                                if let Some(uid) = open_id {
                                    c.allowed_users = vec![uid];
                                }
                                c.dm_policy = "pairing".to_owned();
                                c
                            }
                        };
                        cfg.platform = "feishu".to_owned();
                        cfg.app_id = Some(app_id);
                        cfg.app_secret = Some(app_secret);
                        cfg.domain = domain;
                        cfg.connection_mode = "websocket".to_owned();
                        cfg.enabled = true;
                        let upsert_result = manager_ref.upsert_channel(cfg).await;
                        let mut map = sessions.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(s) = map.get_mut(&lid) {
                            match upsert_result {
                                Ok(info) => {
                                    s.status = "confirmed".to_owned();
                                    s.result_channel_id = Some(info.config.id);
                                }
                                Err(err) => {
                                    s.status = "failed".to_owned();
                                    s.message = Some(format!("保存飞书渠道配置失败: {err}"));
                                }
                            }
                        }
                        return;
                    }
                    Ok(Err(err)) => {
                        let mut map = sessions.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(s) = map.get_mut(&lid) {
                            // Keep polling unless terminal access_denied/expired_token.
                            if err.contains("access_denied") || err.contains("expired_token") {
                                s.status = "failed".to_owned();
                                s.message = Some(err.clone());
                                return;
                            }
                            s.message = Some(err);
                        }
                    }
                    Err(_) => break,
                }
            }
            let mut map = sessions.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(s) = map.get_mut(&lid)
                && s.status != "confirmed"
            {
                s.status = "expired".to_owned();
                s.message
                    .get_or_insert_with(|| "授权已过期，请重新发起".to_owned());
            }
        });

        let qr_svg = render_qr_svg(&begin.verification_url);
        Ok(QrLoginStartResponse {
            login_id,
            qr_url: begin.verification_url,
            expires_at_ms,
            qr_svg,
        })
    }

    pub fn feishu_status(&self, login_id: &str) -> QrLoginStatusResponse {
        self.get_public(login_id)
    }
}

fn slugify(prefix: &str, raw: &str) -> String {
    let suffix: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(10)
        .collect::<String>()
        .to_ascii_lowercase();
    let id = if suffix.is_empty() {
        format!("{prefix}-bot")
    } else {
        format!("{prefix}-{suffix}")
    };
    // Keep within valid chars; fallback random suffix.
    if blora_types::channels::valid_channel_id(&id) {
        id
    } else {
        format!(
            "{prefix}-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        )
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn renders_local_svg_qr_code() {
        let svg = super::render_qr_svg("https://accounts.feishu.cn/page?confirm=abc").unwrap();
        assert!(svg.contains("<svg "));
        assert!(svg.contains("viewBox="));
        assert!(!svg.contains("<script"));
        assert!(super::render_qr_svg("   ").is_none());
    }
}
