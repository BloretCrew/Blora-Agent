// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! IM channel management, pairing, and onboarding endpoints on the daemon.

use super::{DaemonClient, DaemonClientError, encode_query_component};
use blora_storage::{GroupMessageRecord, GroupWakeLogRecord};
use blora_types::channels::{
    ChannelConfig, ChannelStatusInfo, GroupAuthView, GroupSettingsPatch, GroupSnapshot,
    PairingSnapshot, QrLoginStartResponse, QrLoginStatusResponse,
};
use serde_json::Value;

fn require_channels_capability(client: &DaemonClient) -> Result<(), DaemonClientError> {
    if client.supports("channels.manage") {
        Ok(())
    } else {
        Err(DaemonClientError::UnsupportedCapability {
            capability: "channels.manage",
        })
    }
}

impl DaemonClient {
    pub fn channels_list(&self) -> Result<Vec<ChannelStatusInfo>, DaemonClientError> {
        require_channels_capability(self)?;
        let value: Value = self.get_json("/api/channels")?;
        if let Some(items) = value.get("channels").and_then(Value::as_array) {
            Ok(items
                .iter()
                .filter_map(|item| serde_json::from_value(item.clone()).ok())
                .collect())
        } else {
            serde_json::from_value(value).map_err(|err| DaemonClientError::Decode(err.to_string()))
        }
    }

    pub fn channel_create(
        &self,
        cfg: &ChannelConfig,
    ) -> Result<ChannelStatusInfo, DaemonClientError> {
        require_channels_capability(self)?;
        let body = serde_json::to_value(cfg).unwrap_or(Value::Null);
        self.post_json("/api/channels", &body)
    }

    pub fn channel_update(
        &self,
        id: &str,
        cfg: &ChannelConfig,
    ) -> Result<ChannelStatusInfo, DaemonClientError> {
        require_channels_capability(self)?;
        let body = serde_json::to_value(cfg).unwrap_or(Value::Null);
        self.put_json(
            &format!("/api/channels/{}", encode_query_component(id)),
            &body,
        )
    }

    pub fn channel_delete(&self, id: &str) -> Result<Value, DaemonClientError> {
        require_channels_capability(self)?;
        self.delete_json(&format!("/api/channels/{}", encode_query_component(id)))
    }

    pub fn channel_action(
        &self,
        id: &str,
        action: &str,
    ) -> Result<ChannelStatusInfo, DaemonClientError> {
        require_channels_capability(self)?;
        self.post_empty_json(&format!(
            "/api/channels/{}/{}",
            encode_query_component(id),
            encode_query_component(action)
        ))
    }

    pub fn weixin_qr_start(
        &self,
        channel_id: Option<&str>,
        base_url: Option<&str>,
    ) -> Result<QrLoginStartResponse, DaemonClientError> {
        if !self.supports("channels.weixin_qr") {
            return Err(DaemonClientError::UnsupportedCapability {
                capability: "channels.weixin_qr",
            });
        }
        self.post_json(
            "/api/channels/weixin/qr/start",
            &serde_json::json!({ "channelId": channel_id, "baseUrl": base_url }),
        )
    }

    pub fn weixin_qr_status(
        &self,
        login_id: &str,
    ) -> Result<QrLoginStatusResponse, DaemonClientError> {
        self.get_json(&format!(
            "/api/channels/weixin/qr/{}",
            encode_query_component(login_id)
        ))
    }

    pub fn feishu_onboard_start(
        &self,
        channel_id: Option<&str>,
        accounts_base_url: Option<&str>,
    ) -> Result<QrLoginStartResponse, DaemonClientError> {
        self.post_json(
            "/api/channels/feishu/onboard/start",
            &serde_json::json!({ "channelId": channel_id, "accountsBaseUrl": accounts_base_url }),
        )
    }

    pub fn feishu_onboard_status(
        &self,
        login_id: &str,
    ) -> Result<QrLoginStatusResponse, DaemonClientError> {
        self.get_json(&format!(
            "/api/channels/feishu/onboard/{}",
            encode_query_component(login_id)
        ))
    }

    pub fn channels_pairing_list(
        &self,
        channel_id: Option<&str>,
    ) -> Result<PairingSnapshot, DaemonClientError> {
        require_channels_capability(self)?;
        let path = match channel_id {
            Some(id) => format!(
                "/api/channels/pairing?channelId={}",
                encode_query_component(id)
            ),
            None => "/api/channels/pairing".to_owned(),
        };
        self.get_json(&path)
    }

    pub fn channels_pairing_approve(
        &self,
        channel_id: &str,
        code_or_user: &str,
    ) -> Result<Value, DaemonClientError> {
        require_channels_capability(self)?;
        self.post_json(
            "/api/channels/pairing/approve",
            &serde_json::json!({
                "channelId": channel_id,
                "codeOrUser": code_or_user,
            }),
        )
    }

    pub fn channels_pairing_revoke(
        &self,
        channel_id: &str,
        user_id: &str,
    ) -> Result<Value, DaemonClientError> {
        require_channels_capability(self)?;
        self.post_json(
            "/api/channels/pairing/revoke",
            &serde_json::json!({
                "channelId": channel_id,
                "userId": user_id,
            }),
        )
    }
}

impl DaemonClient {
    pub fn channels_groups_list(
        &self,
        channel_id: Option<&str>,
    ) -> Result<GroupSnapshot, DaemonClientError> {
        require_channels_capability(self)?;
        let path = match channel_id {
            Some(id) => format!(
                "/api/channels/groups?channelId={}",
                encode_query_component(id)
            ),
            None => "/api/channels/groups".to_owned(),
        };
        self.get_json(&path)
    }

    pub fn channels_group_approve(
        &self,
        channel_id: &str,
        group_id: &str,
        member_scope: Option<&str>,
    ) -> Result<GroupAuthView, DaemonClientError> {
        require_channels_capability(self)?;
        self.post_json(
            "/api/channels/groups",
            &serde_json::json!({
                "channelId": channel_id,
                "groupId": group_id,
                "memberScope": member_scope,
            }),
        )
    }

    pub fn channels_group_scope(
        &self,
        channel_id: &str,
        group_id: &str,
        member_scope: &str,
    ) -> Result<GroupAuthView, DaemonClientError> {
        require_channels_capability(self)?;
        self.post_json(
            "/api/channels/groups/scope",
            &serde_json::json!({
                "channelId": channel_id,
                "groupId": group_id,
                "memberScope": member_scope,
            }),
        )
    }

    pub fn channels_group_revoke(
        &self,
        channel_id: &str,
        group_id: &str,
    ) -> Result<Value, DaemonClientError> {
        require_channels_capability(self)?;
        self.post_json(
            "/api/channels/groups/revoke",
            &serde_json::json!({
                "channelId": channel_id,
                "groupId": group_id,
            }),
        )
    }

    pub fn channels_group_settings(
        &self,
        channel_id: &str,
        group_id: &str,
        patch: &GroupSettingsPatch,
    ) -> Result<GroupAuthView, DaemonClientError> {
        require_channels_capability(self)?;
        let mut body = serde_json::to_value(patch).unwrap_or(Value::Null);
        if let Some(obj) = body.as_object_mut() {
            obj.insert("channelId".to_owned(), Value::String(channel_id.to_owned()));
            obj.insert("groupId".to_owned(), Value::String(group_id.to_owned()));
        }
        self.post_json("/api/channels/groups/settings", &body)
    }

    pub fn channels_group_timeline(
        &self,
        channel_id: &str,
        group_id: &str,
        limit: usize,
        before_seq: Option<i64>,
    ) -> Result<Vec<GroupMessageRecord>, DaemonClientError> {
        require_channels_capability(self)?;
        let mut path = format!(
            "/api/channels/groups/timeline?channelId={}&groupId={}&limit={}",
            encode_query_component(channel_id),
            encode_query_component(group_id),
            limit
        );
        if let Some(before) = before_seq {
            path.push_str(&format!("&beforeSeq={before}"));
        }
        let value: Value = self.get_json(&path)?;
        let items = value
            .get("messages")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(items
            .into_iter()
            .filter_map(|item| serde_json::from_value(item).ok())
            .collect())
    }

    /// Fetch the persisted group timeline bound to `session_id` (`None` when the
    /// session is not a bound IM group session). Supports incremental polling
    /// with `after_seq`.
    pub fn channels_group_timeline_for_session(
        &self,
        session_id: &blora_types::SessionId,
        limit: usize,
        after_seq: Option<i64>,
    ) -> Result<(bool, Vec<GroupMessageRecord>), DaemonClientError> {
        let mut path = format!(
            "/api/channels/groups/timeline?sessionId={}&limit={}",
            encode_query_component(&session_id.to_string()),
            limit
        );
        if let Some(after) = after_seq {
            path.push_str(&format!("&afterSeq={after}"));
        }
        let value: Value = self.get_json(&path)?;
        let bound = value.get("bound").and_then(Value::as_bool).unwrap_or(true);
        let items = value
            .get("messages")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok((
            bound,
            items
                .into_iter()
                .filter_map(|item| serde_json::from_value(item).ok())
                .collect(),
        ))
    }

    pub fn channels_group_clear_timeline(
        &self,
        channel_id: &str,
        group_id: &str,
    ) -> Result<Value, DaemonClientError> {
        require_channels_capability(self)?;
        self.post_json(
            "/api/channels/groups/timeline/clear",
            &serde_json::json!({
                "channelId": channel_id,
                "groupId": group_id,
            }),
        )
    }

    pub fn channels_group_wake_logs(
        &self,
        channel_id: Option<&str>,
        group_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<GroupWakeLogRecord>, DaemonClientError> {
        require_channels_capability(self)?;
        let mut path = format!("/api/channels/groups/wake-logs?limit={limit}");
        if let Some(channel) = channel_id {
            path.push_str(&format!("&channelId={}", encode_query_component(channel)));
        }
        if let Some(group) = group_id {
            path.push_str(&format!("&groupId={}", encode_query_component(group)));
        }
        let value: Value = self.get_json(&path)?;
        let items = value
            .get("logs")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(items
            .into_iter()
            .filter_map(|item| serde_json::from_value(item).ok())
            .collect())
    }

    pub fn channels_qq_status(&self) -> Result<Value, DaemonClientError> {
        require_channels_capability(self)?;
        self.get_json("/api/channels/qq/status")
    }
}

impl DaemonClient {
    pub fn snowluma_deploy_status(&self) -> Result<Value, DaemonClientError> {
        self.get_json("/api/snowluma/deploy/status")
    }

    pub fn snowluma_deploy_releases(
        &self,
        mirror: Option<&str>,
    ) -> Result<Value, DaemonClientError> {
        let path = match mirror.filter(|s| !s.trim().is_empty()) {
            Some(m) => format!(
                "/api/snowluma/deploy/releases?mirror={}",
                encode_query_component(m)
            ),
            None => "/api/snowluma/deploy/releases".to_owned(),
        };
        self.get_json(&path)
    }

    pub fn snowluma_deploy_install(&self, body: &Value) -> Result<Value, DaemonClientError> {
        self.post_json("/api/snowluma/deploy/install", body)
    }

    pub fn snowluma_deploy_job(&self, id: &str) -> Result<Value, DaemonClientError> {
        self.get_json(&format!(
            "/api/snowluma/deploy/job/{}",
            encode_query_component(id)
        ))
    }

    pub fn snowluma_deploy_action(
        &self,
        action: &str,
        body: &Value,
    ) -> Result<Value, DaemonClientError> {
        self.post_json(
            &format!("/api/snowluma/deploy/{}", encode_query_component(action)),
            body,
        )
    }

    pub fn snowluma_deploy_logs(&self, tail: usize) -> Result<Value, DaemonClientError> {
        self.get_json(&format!("/api/snowluma/deploy/logs?tail={tail}"))
    }
}
