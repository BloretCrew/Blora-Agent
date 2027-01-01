// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Two-tier authorization:
//! 1. DM-level user authorization (`allowAllUsers` DM switch, `allowedUsers`, pairing-approved users).
//! 2. Group-level authorization stored in `GroupStore` (`groups/groups.json`):
//!    a group must be approved by an admin in Web/TUI, with per-group scope `authorized` (default)
//!    or `all`. Tool approvals (`/approve`, `/deny`, approval buttons) ALWAYS require DM-level user authorization.

use super::adapter::{ChatType, InboundMessage};
use blora_types::channels::{
    ChannelConfig, GROUP_SCOPE_ALL, GroupStore, PairingIssue, PairingStore,
};

#[derive(Debug, PartialEq, Eq)]
pub enum AuthzDecision {
    Allowed,
    /// Send a reply to the originating chat (pairing code or group authorization status).
    Reply(String),
    /// Silently ignore (rate-limited to avoid message spam in busy groups).
    Ignore,
}

/// Whether this user has been explicitly authorized for DM (`allowedUsers` or pairing approval).
///
/// Unlike [`is_dm_authorized`], this ignores the `allowAllUsers` open-DM switch, so it is safe to
/// use inside group chats: enabling open DM must not hand group strangers tool-approval rights or
/// make them count as "DM-authorized members" for the group `authorized` member scope.
pub fn is_explicitly_authorized(
    cfg: &ChannelConfig,
    pairing: &PairingStore,
    user_id: &str,
) -> bool {
    cfg.allowed_users.iter().any(|u| u == user_id) || pairing.is_approved(&cfg.id, user_id)
}

/// Whether this user is authorized at the DM/user level (used both for private chat and for `/approve`/`/deny`).
pub fn is_dm_authorized(cfg: &ChannelConfig, pairing: &PairingStore, user_id: &str) -> bool {
    cfg.allow_all_users || is_explicitly_authorized(cfg, pairing, user_id)
}

fn short_id_label(user_id: &str) -> String {
    if user_id.chars().count() <= 12 {
        user_id.to_owned()
    } else {
        format!("{}…", user_id.chars().take(10).collect::<String>())
    }
}

/// Read-only status text for `/group` or group mention status prompts.
pub fn group_status_text(
    cfg: &ChannelConfig,
    pairing: &PairingStore,
    groups: &GroupStore,
    msg: &InboundMessage,
) -> String {
    let dm_ok = is_explicitly_authorized(cfg, pairing, &msg.user_id);
    group_status_text_inner(cfg, groups, msg, Some(dm_ok))
}

fn group_status_text_inner(
    cfg: &ChannelConfig,
    groups: &GroupStore,
    msg: &InboundMessage,
    dm_ok_override: Option<bool>,
) -> String {
    match groups.get(&cfg.id, &msg.chat_id) {
        Some(g) if g.status == "approved" => {
            let who = if g.member_scope == GROUP_SCOPE_ALL {
                "群内所有人可用"
            } else {
                "仅私聊已授权成员可用"
            };
            format!(
                "✅ 本群已授权（渠道 {}，群 ID `{}`）\n成员范围：{}\n工具审批（/approve /deny）仅限私聊已授权用户执行。",
                cfg.id, msg.chat_id, who
            )
        }
        Some(_) => format!(
            "⏳ 本群已登记、**等待管理员批准**（渠道 {}）\n群 ID：`{}`\n请管理员在 Web「设置 → 群聊授权」或 TUI `/settings` 的「群授权」中批准并选择「所有人可用」或「仅已授权成员可用」。\n（也可输入 `blora channels groups approve {} {}` 批准）",
            cfg.id, msg.chat_id, cfg.id, msg.chat_id
        ),
        None => {
            let dm_ok = dm_ok_override.unwrap_or(false);
            if dm_ok {
                format!(
                    "📌 本群当前**未授权**（渠道 {}，群 ID `{}`）\n你已完成**私聊授权**。在本群 @ 我并附上一句话（例如“申请使用”）即可自动提交本群授权申请；管理员随后在 Web「设置 → 群聊授权」或 TUI `/settings` 批准即可。",
                    cfg.id, msg.chat_id
                )
            } else {
                format!(
                    "🔒 本群当前**未授权**，且你的私聊尚未授权。\n请先私聊机器人完成配对审批；管理员批准后，你可在群内 @ 我提交本群授权申请。\n群 ID：`{}`",
                    msg.chat_id
                )
            }
        }
    }
}

/// Evaluate group message access (with group store awareness and spam-safe replies).
pub fn check_group_access(
    cfg: &ChannelConfig,
    pairing: &PairingStore,
    groups: &GroupStore,
    msg: &InboundMessage,
    now_ms: i64,
    group_notice_due: bool,
) -> AuthzDecision {
    if cfg.group_policy == "disabled" {
        return AuthzDecision::Ignore;
    }

    // Group members only count as "DM-authorized" when explicitly allowed (allowlist or pairing
    // approval); the `allowAllUsers` open-DM switch never grants group privileges by itself.
    let dm_ok = is_explicitly_authorized(cfg, pairing, &msg.user_id);
    let existing = groups.get(&cfg.id, &msg.chat_id);

    if let Some(entry) = &existing {
        if entry.status == "approved" {
            if entry.member_scope == GROUP_SCOPE_ALL {
                return AuthzDecision::Allowed;
            }
            if dm_ok {
                return AuthzDecision::Allowed;
            }
            if !group_notice_due {
                return AuthzDecision::Ignore;
            }
            return AuthzDecision::Reply(format!(
                "🔒 本群已授权，但当前成员范围是「仅私聊已授权成员可用」。\n你的账号（{}）尚未完成私聊授权，请私聊机器人完成配对审批后再使用，或请管理员在群授权里把本群切换为「所有人可用」。",
                short_id_label(&msg.user_id)
            ));
        }
    }

    // Group not yet approved (or pending).
    let is_query = {
        let t = msg.text.trim();
        t == "/group" || t.starts_with("/group ")
    };
    if is_query {
        return AuthzDecision::Reply(group_status_text_inner(cfg, groups, msg, Some(dm_ok)));
    }

    if dm_ok {
        // DM-authorized user requesting this group: register (or keep) pending and report status.
        let first = existing.is_none();
        let _ = groups.register_pending(
            &cfg.id,
            &cfg.platform,
            &msg.chat_id,
            &msg.user_id,
            msg.user_name.clone(),
            now_ms,
        );
        if first {
            return AuthzDecision::Reply(format!(
                "📋 已收到 {} 提交的**群聊授权申请**并登记为待批准（群 ID `{}`，渠道 {}）。\n默认成员范围：**仅私聊已授权成员可用**。\n\n请管理员到 **Web「设置 → 群聊授权」** 或 **TUI `/settings → 渠道 → 群授权`** 批准本群，并选择是否「所有人可用」。批准后群内可正常使用。\n\n提示：管理员也可运行 `blora channels groups approve {} {}` 批准。",
                msg.user_name.as_deref().unwrap_or("你"),
                msg.chat_id,
                cfg.id,
                cfg.id,
                msg.chat_id
            ));
        }
        if !group_notice_due {
            return AuthzDecision::Ignore;
        }
        return AuthzDecision::Reply(format!(
            "⏳ 本群授权申请仍在等待管理员批准中（群 ID `{}`），管理员批准后即可使用。\n发送 `/group` 可随时查询授权状态。",
            msg.chat_id
        ));
    }

    // Non-DM-authorized user in an unauthorized group: do not register groups (prevents strangers flooding the admin panel).
    if !group_notice_due {
        return AuthzDecision::Ignore;
    }
    group_status_text_inner_reply(cfg, groups, msg)
}

fn group_status_text_inner_reply(
    cfg: &ChannelConfig,
    _groups: &GroupStore,
    msg: &InboundMessage,
) -> AuthzDecision {
    AuthzDecision::Reply(format!(
        "🔒 本群尚未获得管理员授权，且你的账号尚未完成私聊授权，暂时无法使用 Agent。\n\n1️⃣ 请先**私聊机器人**发送任意消息获取配对码并完成授权；\n2️⃣ 授权后回到本群 @ 我，即可为本群提交授权申请，由管理员在 Web「设置 → 群聊授权」或 TUI `/settings` 批准。\n\n（管理员可手动添加群 ID：`{}`，渠道 `{}`）",
        msg.chat_id, cfg.id
    ))
}

pub fn check_access(
    cfg: &ChannelConfig,
    store: &PairingStore,
    msg: &InboundMessage,
    now_ms: i64,
) -> AuthzDecision {
    if msg.chat_type == ChatType::Group {
        // Group messages in production go through `check_group_access` (GroupStore aware).
        if cfg.group_policy == "disabled" || !msg.mentioned_bot {
            return AuthzDecision::Ignore;
        }
        if cfg.group_policy == "open" && cfg.allow_all_users {
            return AuthzDecision::Allowed;
        }
        if !cfg.group_allowed_ids.is_empty()
            && cfg.group_allowed_ids.contains(&msg.chat_id)
            && (is_dm_authorized(cfg, store, &msg.user_id) || cfg.group_policy == "mention")
        {
            return AuthzDecision::Allowed;
        }
        return AuthzDecision::Ignore;
    }

    // DM path.
    if is_dm_authorized(cfg, store, &msg.user_id) {
        return AuthzDecision::Allowed;
    }

    match cfg.dm_policy.as_str() {
        "open" if cfg.allow_all_users => AuthzDecision::Allowed,
        "open" | "disabled" => AuthzDecision::Ignore,
        "allowlist" => AuthzDecision::Ignore,
        _ => {
            if !cfg.allowed_users.is_empty() {
                // Explicit allowlist configured: do not send pairing codes to strangers.
                return AuthzDecision::Ignore;
            }
            match store.issue_or_existing(cfg, &msg.user_id, msg.user_name.clone(), now_ms) {
                Ok(PairingIssue::Issued { code, .. }) => AuthzDecision::Reply(format!(
                    "👋 你好！我是 Blora Agent。你的配对码是：\n\n{code}\n\n请将配对码告诉管理员批准（1 小时内有效），或让管理员运行：\nblora channels pairing approve {} {code}\n\n批准后再发消息即可开始对话。",
                    cfg.id
                )),
                Ok(PairingIssue::AlreadyPending { .. }) => AuthzDecision::Reply(
                    "你的配对码仍在有效期内，请联系管理员批准（或在批准后再发消息）。".to_owned(),
                ),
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
            sender_role: None,
            chat_name: None,
            chat_member_count: None,
            attachments: Vec::new(),
        }
    }

    fn group_msg(group: &str, user: &str, text: &str) -> InboundMessage {
        let mut m = dm(user);
        m.chat_type = ChatType::Group;
        m.chat_id = group.to_owned();
        m.mentioned_bot = true;
        m.text = text.to_owned();
        m
    }

    #[test]
    fn pairing_then_allow_dm() {
        let tmp = tempfile::tempdir().unwrap();
        let store = PairingStore::load(tmp.path());
        let cfg = ChannelConfig::new("weixin", "c1");
        let decision = check_access(&cfg, &store, &dm("u1"), 1000);
        let AuthzDecision::Reply(text) = decision else {
            panic!("expected pairing reply");
        };
        let code = text.split("\n\n").nth(1).unwrap().trim().to_owned();
        assert_eq!(code.len(), 8);
        assert_eq!(
            store.approve_with_code("c1", &code, 2000).unwrap(),
            blora_types::channels::PairingApproveOutcome::Approved {
                user_id: "u1".into()
            }
        );
        assert_eq!(
            check_access(&cfg, &store, &dm("u1"), 3000),
            AuthzDecision::Allowed
        );
        assert!(matches!(
            check_access(&cfg, &store, &dm("u2"), 3000),
            AuthzDecision::Reply(_)
        ));
    }

    #[test]
    fn group_workflow_registers_pending_for_dm_user_and_respects_scope() {
        let tmp = tempfile::tempdir().unwrap();
        let pairing = PairingStore::load(tmp.path());
        let groups = GroupStore::load(tmp.path());
        let mut cfg = ChannelConfig::new("qq", "c1");
        cfg.group_policy = "disabled".to_owned();

        // 1. group_policy disabled -> silent ignore for everyone
        let m = group_msg("G1", "u_dm", "hello");
        assert_eq!(
            check_group_access(&cfg, &pairing, &groups, &m, 1000, true),
            AuthzDecision::Ignore
        );

        // Enable groups with mention policy
        cfg.group_policy = "mention".to_owned();
        // 2. Stranger (not DM-authorized) mentions bot in unregistered group -> polite refusal, NOT registered in pending
        assert!(matches!(
            check_group_access(&cfg, &pairing, &groups, &group_msg("G1", "stranger", "hi"), 2000, true),
            AuthzDecision::Reply(t) if t.contains("尚未获得管理员授权") && t.contains("私聊")
        ));
        assert!(
            groups.snapshot(Some("c1")).pending.is_empty(),
            "stranger must not spam pending group list"
        );

        // 3. DM-authorized user (via pairing) @ bot in unregistered group -> registers group pending
        pairing.approve_user("c1", "u_dm", 1500).unwrap();
        assert!(
            group_status_text(&cfg, &pairing, &groups, &m).contains("你已完成**私聊授权**"),
            "/group status query must reflect real DM pairing authorization"
        );
        assert!(
            group_status_text(
                &cfg,
                &pairing,
                &groups,
                &group_msg("G1", "stranger", "/group")
            )
            .contains("私聊尚未授权")
        );
        let first = check_group_access(&cfg, &pairing, &groups, &m, 3000, true);
        assert!(
            matches!(&first, AuthzDecision::Reply(t) if t.contains("群聊授权申请") && t.contains("仅私聊已授权成员可用"))
        );
        let snap = groups.snapshot(Some("c1"));
        assert_eq!(snap.pending.len(), 1);
        assert_eq!(snap.pending[0].member_scope, "authorized");
        assert!(!groups.is_group_approved("c1", "G1"));

        // Repeat mention while pending within notice window -> rate-limited (Ignore)
        assert_eq!(
            check_group_access(&cfg, &pairing, &groups, &m, 3100, false),
            AuthzDecision::Ignore
        );
        // Explicit /group query always returns status even inside throttle window
        assert!(matches!(
            check_group_access(&cfg, &pairing, &groups, &group_msg("G1", "u_dm", "/group"), 3200, false),
            AuthzDecision::Reply(t) if t.contains("等待管理员批准")
        ));

        // 4. Admin approves group with default scope ("authorized" only)
        groups
            .approve_group("c1", "qq", "G1", None, None, 4000)
            .unwrap();
        assert_eq!(
            check_group_access(&cfg, &pairing, &groups, &m, 4100, true),
            AuthzDecision::Allowed
        );
        // Another non-authorized member in approved "authorized"-only group -> rejected with explanation
        assert!(matches!(
            check_group_access(&cfg, &pairing, &groups, &group_msg("G1", "stranger", "hello"), 4200, true),
            AuthzDecision::Reply(t) if t.contains("仅私聊已授权成员可用")
        ));
        assert_eq!(
            check_group_access(
                &cfg,
                &pairing,
                &groups,
                &group_msg("G1", "stranger", "hello"),
                4250,
                false
            ),
            AuthzDecision::Ignore
        );

        // 5. Admin switches group scope to "all" -> stranger member now allowed to talk
        groups.set_member_scope("c1", "G1", "all").unwrap();
        assert_eq!(
            check_group_access(
                &cfg,
                &pairing,
                &groups,
                &group_msg("G1", "stranger", "hello"),
                4300,
                true
            ),
            AuthzDecision::Allowed
        );
        // But stranger still not DM-authorized -> /approve must check DM authorization (is_dm_authorized = false)
        assert!(!is_dm_authorized(&cfg, &pairing, "stranger"));
        assert!(is_dm_authorized(&cfg, &pairing, "u_dm"));

        // 6. Revoke group -> back to unauthorized, registered request from another DM user
        groups.revoke_group("c1", "G1").unwrap();
        assert!(!groups.is_group_approved("c1", "G1"));
    }

    #[test]
    fn allow_all_users_does_not_grant_group_privileges() {
        let tmp = tempfile::tempdir().unwrap();
        let pairing = PairingStore::load(tmp.path());
        let groups = GroupStore::load(tmp.path());
        let mut cfg = ChannelConfig::new("qq", "c1");
        cfg.group_policy = "mention".to_owned();
        cfg.allow_all_users = true;

        // Open DM switch still authorizes DM-level access...
        assert!(is_dm_authorized(&cfg, &pairing, "stranger"));
        // ...but does not make a group stranger an explicitly authorized member.
        assert!(!is_explicitly_authorized(&cfg, &pairing, "stranger"));

        // A stranger mentioning the bot in an unapproved group must NOT register a pending group.
        let stranger = group_msg("G1", "stranger", "hi");
        assert!(matches!(
            check_group_access(&cfg, &pairing, &groups, &stranger, 1000, true),
            AuthzDecision::Reply(t) if t.contains("私聊")
        ));
        assert!(
            groups.snapshot(Some("c1")).pending.is_empty(),
            "allowAllUsers must not let group strangers register pending groups"
        );

        // Even in an approved group, the default `authorized` scope keeps strangers out.
        groups
            .approve_group("c1", "qq", "G1", None, None, 2000)
            .unwrap();
        assert!(matches!(
            check_group_access(&cfg, &pairing, &groups, &stranger, 3000, true),
            AuthzDecision::Reply(t) if t.contains("仅私聊已授权成员可用")
        ));
        // Switching the group to `all` lets everyone chat, but explicit authorization is still
        // required for privileged actions (checked by the dispatcher via is_explicitly_authorized).
        groups.set_member_scope("c1", "G1", "all").unwrap();
        assert_eq!(
            check_group_access(&cfg, &pairing, &groups, &stranger, 4000, true),
            AuthzDecision::Allowed
        );
        assert!(!is_explicitly_authorized(&cfg, &pairing, "stranger"));

        // Explicitly allowlisting the user restores the authorized-member status.
        cfg.allowed_users.push("stranger".to_owned());
        assert!(is_explicitly_authorized(&cfg, &pairing, "stranger"));
    }
}
