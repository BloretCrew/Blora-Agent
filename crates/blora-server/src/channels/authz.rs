// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Authorization ladder: explicit open switch, allowlists, pairing store, group mention policy.

use super::adapter::{ChatType, InboundMessage};
use blora_types::channels::{ChannelConfig, PairingIssue, PairingStore};

#[derive(Debug, PartialEq, Eq)]
pub enum AuthzDecision {
    Allowed,
    /// Send a pairing reply message (already formatted, never includes pairing codes in logs).
    Reply(String),
    /// Silently ignore (no reply sent to stranger).
    Ignore,
}

pub fn check_access(
    cfg: &ChannelConfig,
    store: &PairingStore,
    msg: &InboundMessage,
    now_ms: i64,
) -> AuthzDecision {
    // Group-level checks first.
    if msg.chat_type == ChatType::Group {
        if cfg.group_policy == "disabled" {
            return AuthzDecision::Ignore;
        }
        if !cfg.group_allowed_ids.is_empty() && !cfg.group_allowed_ids.contains(&msg.chat_id) {
            return AuthzDecision::Ignore;
        }
        if cfg.group_policy == "allowlist" {
            if !cfg.allowed_users.contains(&msg.user_id) && !store.is_approved(&cfg.id, &msg.user_id) {
                return AuthzDecision::Ignore;
            }
        } else if cfg.group_policy == "open" && !cfg.allow_all_users {
            return AuthzDecision::Ignore;
        }
        let needs_mention = cfg.require_mention || cfg.group_policy == "mention";
        if needs_mention && !msg.mentioned_bot {
            return AuthzDecision::Ignore;
        }
        // Group chat: group membership policy + allow_all_users or explicit open group grants.
        if cfg.group_policy == "open" || cfg.group_policy == "mention" {
            // Still honor sender DM-level block unless explicitly open: in group contexts,
            // allowing the group implicitly allows participants to talk to the bot.
            return AuthzDecision::Allowed;
        }
    }

    // DM (or group_policy == allowlist/pairing which fell through for pairing).
    if cfg.allow_all_users {
        return AuthzDecision::Allowed;
    }
    if cfg.allowed_users.contains(&msg.user_id) || store.is_approved(&cfg.id, &msg.user_id) {
        return AuthzDecision::Allowed;
    }

    let policy = if msg.chat_type == ChatType::Group {
        if cfg.group_policy == "pairing" {
            "pairing"
        } else if cfg.group_policy == "open" && cfg.allow_all_users {
            return AuthzDecision::Allowed;
        } else {
            "allowlist"
        }
    } else {
        cfg.dm_policy.as_str()
    };

    match policy {
        "open" if cfg.allow_all_users => AuthzDecision::Allowed,
        "open" | "disabled" => AuthzDecision::Ignore,
        "allowlist" => AuthzDecision::Ignore,
        // pairing (default)
        _ => {
            if !cfg.allowed_users.is_empty() {
                // Once allowlist is explicitly configured, do not leak bot presence by sending pairing codes.
                return AuthzDecision::Ignore;
            }
            match store.issue_or_existing(cfg, &msg.user_id, msg.user_name.clone(), now_ms) {
                Ok(PairingIssue::Issued { code, .. }) => AuthzDecision::Reply(format!(
                    "👋 你好！我是 Blora Agent。你的配对码是：\n\n{code}\n\n请将配对码告诉管理员批准（1 小时内有效），或让管理员运行：\nblora channels pairing approve {} {code}\n\n批准后再发消息即可开始对话。",
                    cfg.id
                )),
                Ok(PairingIssue::AlreadyPending { .. }) => {
                    AuthzDecision::Reply("你的配对码仍在有效期内，请联系管理员批准（或在批准后再发消息）。".to_owned())
                }
                Ok(PairingIssue::TooSoon { retry_after_secs }) => AuthzDecision::Reply(format!(
                    "配对请求过于频繁，请约 {} 秒后再试。",
                    retry_after_secs
                )),
                Err(_) => AuthzDecision::Ignore,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dm(user: &str) -> InboundMessage {
        InboundMessage {
            channel_id: "c1".into(),
            platform: "weixin".into(),
            chat_id: user.into(),
            chat_type: ChatType::Dm,
            thread_id: None,
            user_id: user.into(),
            user_name: None,
            message_id: "m1".into(),
            text: "hi".into(),
            reply_to_message_id: None,
            mentioned_bot: false,
        }
    }

    #[test]
    fn pairing_then_allow() {
        let tmp = tempfile::tempdir().unwrap();
        let store = PairingStore::load(tmp.path());
        let cfg = ChannelConfig::new("weixin", "c1");
        let decision = check_access(&cfg, &store, &dm("u1"), 1000);
        let AuthzDecision::Reply(text) = decision else {
            panic!("expected pairing reply");
        };
        // Extract the 8-char code from the first blank-line-separated block.
        let code = text
            .split("\n\n")
            .nth(1)
            .unwrap()
            .trim()
            .to_owned();
        assert_eq!(code.len(), 8);
        assert!(store
            .approve_with_code("c1", &code, 2000)
            .unwrap()
            == blora_types::channels::PairingApproveOutcome::Approved { user_id: "u1".into() });
        assert_eq!(check_access(&cfg, &store, &dm("u1"), 3000), AuthzDecision::Allowed);
        assert!(matches!(
            check_access(&cfg, &store, &dm("u2"), 3000),
            AuthzDecision::Reply(_)
        ));
    }

    #[test]
    fn open_requires_explicit_allow_all_and_group_mention() {
        let tmp = tempfile::tempdir().unwrap();
        let store = PairingStore::load(tmp.path());
        let mut cfg = ChannelConfig::new("feishu", "c1");
        cfg.dm_policy = "open".into();
        cfg.allow_all_users = false;
        assert_eq!(check_access(&cfg, &store, &dm("u1"), 1000), AuthzDecision::Ignore);
        cfg.allow_all_users = true;
        assert_eq!(check_access(&cfg, &store, &dm("u1"), 1000), AuthzDecision::Allowed);

        let mut group_msg = dm("u1");
        group_msg.chat_type = ChatType::Group;
        group_msg.chat_id = "oc_group".into();
        cfg.group_policy = "open".into();
        assert_eq!(check_access(&cfg, &store, &group_msg, 1000), AuthzDecision::Ignore);
        group_msg.mentioned_bot = true;
        assert_eq!(check_access(&cfg, &store, &group_msg, 1000), AuthzDecision::Allowed);
    }
}
