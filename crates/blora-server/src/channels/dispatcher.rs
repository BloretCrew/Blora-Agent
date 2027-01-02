// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Platform-agnostic message pipeline: authz, debounce, control commands, run scheduling,
//! streaming/edit updates, approval prompts, answer_input, and FIFO follow-ups.

use super::adapter::{
    ApprovalPrompt, ChannelAdapter, ChannelEvent, ChatTarget, ChatType, InboundMessage,
    SendOptions, chunk_text, short_id, truncate,
};
use super::authz::{AuthzDecision, is_dm_authorized, is_explicitly_authorized};
use super::group_bridge::SessionBinding;
use super::manager::ChannelManager;
use super::platforms::bluebubbles::format_bubbles;
use blora_runtime::{PermissionMode, RunOptions};
use blora_session::SessionProjection;
use blora_storage::{ApprovalRecord, CreateSession, GroupMessageRecord, GroupWakeLogRecord};
use blora_types::channels::{
    ChannelConfig, GROUP_MODE_MENTION, GROUP_MODE_PROACTIVE, GROUP_SCOPE_ALL, GroupAuthView,
    quiet_hours_active,
};
use blora_types::group_timeline::{
    GROUP_TIMELINE_CLOSE, GROUP_TIMELINE_OPEN, is_silent_marker, strip_group_timeline,
};
use blora_types::{Mode, RunStatus, SessionId};
use chrono::Timelike;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// How many recent messages to load for quote resolution when building a group prompt.
const GROUP_TIMELINE_LOOKBACK: usize = 300;
/// Number of recent group messages rendered as context in each group-session prompt.
const GROUP_TIMELINE_WINDOW: usize = 80;
const GROUP_ACTIVITY_WINDOW_SECS: u64 = 60;
const GROUP_ACTIVITY_THRESHOLD: usize = 8;
const WAKE_DEBOUNCE_MS: u64 = 1000;
const WAKE_MAX_WAIT_MS: u64 = 3000;
const WAKE_CLASSIFIER_TIMEOUT_SECS: u64 = 8;
const STORAGE_PRUNE_INTERVAL_SECS: u64 = 300;

struct PendingDebounce {
    texts: Vec<String>,
    template: InboundMessage,
    first_at: Instant,
    last_at: Instant,
}

struct PendingWake {
    msg: InboundMessage,
    first_at: Instant,
    last_at: Instant,
    triggers: Vec<String>,
}

struct QueuedPrompt {
    prompt: String,
    /// Original inbound message (kept so the speaker-scoped IM context can be refreshed and
    /// permissions can be checked against the queued speaker when the prompt starts).
    msg: InboundMessage,
}

#[derive(Clone)]
struct GroupRunCtx {
    channel_id: String,
    group_id: String,
    shared: bool,
    allow_at_all: bool,
    proactive: bool,
    /// message_id of the inbound message that triggered this run (marked [trigger] in timeline).
    trigger_message_id: Option<String>,
    exclude_message_id: Option<String>,
    workspace: PathBuf,
}

struct ActiveRun {
    session_id: SessionId,
    channel_id: String,
    target: ChatTarget,
    /// Member who started this run (used to restrict /stop and ask_user answers in shared
    /// group thread sessions).
    initiator_user_id: String,
    /// Whether the initiator is privileged (explicitly authorized in groups; DM-authorized in DMs).
    initiator_authorized: bool,
    is_group: bool,
    run_id: Option<String>,
    cursor: u64,
    projection: SessionProjection,
    open_delta: String,
    last_completed: String,
    last_error_text: Option<String>,
    preview_message_id: Option<String>,
    last_edit_at: Instant,
    last_edit_text: String,
    notified_approvals: HashSet<String>,
    seen_inputs: HashSet<String>,
    input_request_id: Option<String>,
    input_options: Vec<String>,
    last_typing_at: Instant,
    typing_on: bool,
    started_at: Instant,
    proactive: bool,
    shared_group: bool,
    group_id: Option<String>,
    allow_at_all: bool,
    workspace: Option<PathBuf>,
}

struct Pipeline {
    dedup: HashMap<String, Instant>,
    debounce: HashMap<String, PendingDebounce>,
    active: HashMap<String, ActiveRun>,
    chat_queues: HashMap<String, VecDeque<QueuedPrompt>>,
    pending_wakes: HashMap<String, PendingWake>,
    activity: HashMap<String, VecDeque<Instant>>,
    last_patrol: HashMap<String, Instant>,
    last_poll_at: Instant,
    last_patrol_at: Instant,
    last_prune_at: Instant,
}

impl Pipeline {
    fn new() -> Self {
        Self {
            dedup: HashMap::new(),
            debounce: HashMap::new(),
            active: HashMap::new(),
            chat_queues: HashMap::new(),
            pending_wakes: HashMap::new(),
            activity: HashMap::new(),
            last_patrol: HashMap::new(),
            last_poll_at: Instant::now() - Duration::from_secs(1),
            last_patrol_at: Instant::now() - Duration::from_secs(1),
            last_prune_at: Instant::now(),
        }
    }
}

struct PollOutcome {
    delta_text: String,
    completed_text: Option<String>,
    error_text: Option<String>,
    cursor: u64,
    projection: SessionProjection,
    pending_approvals: Vec<ApprovalRecord>,
    run_status: Option<RunStatus>,
}

pub(crate) async fn run_dispatcher(
    app_state: crate::AppState,
    manager: Weak<ChannelManager>,
    mut event_rx: mpsc::Receiver<ChannelEvent>,
) {
    let mut pipeline = Pipeline::new();
    let mut ticker = tokio::time::interval(Duration::from_millis(150));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            maybe = event_rx.recv() => {
                let Some(ev) = maybe else {
                    break;
                };
                let Some(mgr) = manager.upgrade() else {
                    break;
                };
                handle_event(&app_state, &mgr, &mut pipeline, ev).await;
                // Drain additional ready events without starving ticks.
                for _ in 0..64 {
                    match event_rx.try_recv() {
                        Ok(ev) => handle_event(&app_state, &mgr, &mut pipeline, ev).await,
                        Err(_) => break,
                    }
                }
            }
            _ = ticker.tick() => {
                let Some(mgr) = manager.upgrade() else {
                    break;
                };
                flush_debounces(&app_state, &mgr, &mut pipeline).await;
                flush_pending_wakes(&app_state, &mgr, &mut pipeline).await;
                if pipeline.last_patrol_at.elapsed() >= Duration::from_secs(1) {
                    pipeline.last_patrol_at = Instant::now();
                    run_patrol(&app_state, &mgr, &mut pipeline).await;
                }
                if pipeline.last_prune_at.elapsed() >= Duration::from_secs(STORAGE_PRUNE_INTERVAL_SECS) {
                    pipeline.last_prune_at = Instant::now();
                    prune_group_storage(&app_state, &mgr).await;
                }
                if pipeline.last_poll_at.elapsed() >= Duration::from_millis(200) {
                    pipeline.last_poll_at = Instant::now();
                    tick_active(&app_state, &mgr, &mut pipeline).await;
                }
                // Prune dedup cache periodically.
                if pipeline.dedup.len() > 10_000 {
                    let cutoff = Instant::now() - Duration::from_secs(24 * 3600);
                    pipeline.dedup.retain(|_, at| *at > cutoff);
                }
            }
        }
    }
}

fn session_key_for(mgr: &ChannelManager, msg: &InboundMessage) -> String {
    let _ = mgr;
    session_key_parts_with_shared(
        &msg.channel_id,
        msg.chat_type,
        &msg.chat_id,
        msg.thread_id.as_deref(),
        &msg.user_id,
    )
}

#[cfg(test)]
pub(crate) fn session_key_parts(
    channel_id: &str,
    chat_type: ChatType,
    chat_id: &str,
    thread_id: Option<&str>,
    user_id: &str,
) -> String {
    session_key_parts_with_shared(channel_id, chat_type, chat_id, thread_id, user_id)
}

fn session_key_parts_with_shared(
    channel_id: &str,
    chat_type: ChatType,
    chat_id: &str,
    thread_id: Option<&str>,
    _user_id: &str,
) -> String {
    let kind = if chat_type == ChatType::Dm {
        "dm"
    } else {
        "group"
    };
    // One session per group (not per sender): everyone in a group shares the same
    // conversation and its <group-timeline> context. Threads stay per-thread.
    let mut key = format!("im:{channel_id}:{kind}:{chat_id}");
    if let Some(tid) = thread_id.filter(|s| !s.is_empty()) {
        key.push_str(&format!(":thread:{tid}"));
    }
    key
}

fn debounce_key_for(mgr: &ChannelManager, msg: &InboundMessage) -> String {
    let base = session_key_for(mgr, msg);
    if msg.chat_type == ChatType::Group && !msg.user_id.trim().is_empty() {
        // Debounce per speaker so simultaneous @ from different members stay
        // independent (parallel runs) while one member's burst still merges.
        format!("{base}|u:{}", msg.user_id)
    } else {
        base
    }
}

/// Interactive group messages run in a per-member lane session so multiple
/// members can @ the bot in parallel and a pending approval in one member's run
/// never blocks the rest of the group. The base group session stays the
/// canonical visible session (proactive wakes and the group timeline view).
fn group_lane_session_key(base_key: &str, user_id: &str) -> String {
    let member = if user_id.trim().is_empty() {
        "unknown"
    } else {
        user_id.trim()
    };
    format!("{base_key}:lane:{member}")
}

fn lane_base_key(session_key: &str) -> Option<&str> {
    session_key
        .rsplit_once(":lane:")
        .map(|(base, _)| base)
        .filter(|base| !base.is_empty())
}

fn group_active_keys(pipeline: &Pipeline, channel_id: &str, group_id: &str) -> Vec<String> {
    let mut keys: Vec<String> = pipeline
        .active
        .iter()
        .filter(|(_, active)| {
            active.is_group
                && active.channel_id == channel_id
                && active.group_id.as_deref() == Some(group_id)
        })
        .map(|(key, _)| key.clone())
        .collect();
    keys.sort();
    keys
}

fn group_queue_keys(pipeline: &Pipeline, base_key: &str) -> Vec<String> {
    let lane_prefix = format!("{base_key}:lane:");
    pipeline
        .chat_queues
        .keys()
        .filter(|key| key.as_str() == base_key || key.starts_with(&lane_prefix))
        .cloned()
        .collect()
}

async fn handle_event(
    app_state: &crate::AppState,
    mgr: &Arc<ChannelManager>,
    pipeline: &mut Pipeline,
    event: ChannelEvent,
) {
    match event {
        ChannelEvent::Message(msg) => handle_message(app_state, mgr, pipeline, msg).await,
        ChannelEvent::GroupObserved(msg) => {
            handle_group_observed(app_state, mgr, pipeline, msg).await
        }
        ChannelEvent::MessageRecalled {
            channel_id,
            group_id,
            message_id,
            operator_id,
        } => {
            let Some(runtime) = mgr.runtime() else {
                return;
            };
            let _ = tokio::task::spawn_blocking(move || {
                let marked = runtime
                    .mark_group_message_recalled(
                        &channel_id,
                        &group_id,
                        &message_id,
                        chrono::Utc::now(),
                    )
                    .unwrap_or(false);
                tracing::info!(
                    channel = %channel_id,
                    group = %group_id,
                    message_id = %message_id,
                    operator = operator_id.as_deref().unwrap_or(""),
                    marked,
                    "群消息撤回通知已记录"
                );
            })
            .await;
        }
        ChannelEvent::ApprovalDecision {
            channel_id,
            approval_id,
            user_id,
            allow,
        } => {
            let Some(cfg) = mgr.channel_config(&channel_id).await else {
                return;
            };
            let authorized = is_dm_authorized(&cfg, &mgr.pairing, &user_id);
            if !authorized {
                tracing::warn!(
                    channel = %channel_id,
                    "ignoring card approval click from unauthorized operator"
                );
                return;
            }
            let Ok(aid) = blora_types::ApprovalId::parse(&approval_id) else {
                return;
            };
            let _ = tokio::task::spawn_blocking({
                let runtime = app_state.runtime.clone();
                move || runtime.resolve_approval(&aid, allow)
            })
            .await;
        }
    }
}

async fn send_plain(mgr: &ChannelManager, channel_id: &str, target: &ChatTarget, text: &str) {
    if let Some(adapter) = mgr.get_adapter(channel_id).await {
        let chunks = format_outbound(adapter.as_ref(), text);
        for (idx, chunk) in chunks.iter().enumerate() {
            let reply_to = if idx == 0 {
                target.reply_anchor_message_id.as_deref()
            } else {
                None
            };
            if let Err(err) = adapter.send_text(target, chunk, reply_to).await {
                tracing::warn!(channel = %channel_id, error = %err.message, "channel outbound send failed");
                break;
            }
        }
    } else {
        tracing::warn!(channel = %channel_id, "outbound adapter not running; message dropped");
    }
}

fn format_outbound(adapter: &dyn ChannelAdapter, text: &str) -> Vec<String> {
    if adapter.split_paragraphs() || adapter.strip_markdown() {
        format_bubbles(text, adapter.max_message_length())
    } else {
        chunk_text(text, adapter.max_message_length())
    }
}

fn cancel_session_token(app_state: &crate::AppState, session_id: &SessionId) -> bool {
    let token = app_state
        .cancels
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&session_id.to_string())
        .cloned();
    if let Some(token) = token {
        token.cancel();
        true
    } else {
        false
    }
}

async fn handle_message(
    app_state: &crate::AppState,
    mgr: &Arc<ChannelManager>,
    pipeline: &mut Pipeline,
    msg: InboundMessage,
) {
    // 1. Dedup by platform message id (bounded TTL).
    if !msg.message_id.is_empty() {
        let dedup_key = format!("{}:{}", msg.channel_id, msg.message_id);
        if pipeline.dedup.contains_key(&dedup_key) {
            return;
        }
        pipeline.dedup.insert(dedup_key, Instant::now());
    }

    // 2. Load config & authorize.
    let Some(cfg) = mgr.channel_config(&msg.channel_id).await else {
        return;
    };
    let now_ms = chrono::Utc::now().timestamp_millis();
    // Explicit group status query is read-only and never rate-limited.
    if msg.chat_type == ChatType::Group
        && (msg.text.trim() == "/group" || msg.text.trim().starts_with("/group "))
    {
        flush_specific_debounce(app_state, mgr, pipeline, &debounce_key_for(mgr, &msg)).await;
        tracing::info!(
            channel_id = %msg.channel_id,
            chat_id = %msg.chat_id,
            user_id = %msg.user_id,
            dm_authorized = is_explicitly_authorized(&cfg, &mgr.pairing, &msg.user_id),
            "处理群内 /group 查询"
        );
        let text = super::authz::group_status_text(&cfg, &mgr.pairing, &mgr.groups, &msg);
        send_plain(mgr, &msg.channel_id, &msg.target(), &text).await;
        return;
    }
    match mgr.authorize_message(&cfg, &msg, now_ms) {
        AuthzDecision::Ignore => {
            tracing::info!(
                channel_id = %msg.channel_id,
                group = msg.chat_type == ChatType::Group,
                chat_id = %msg.chat_id,
                user_id = %msg.user_id,
                group_policy = %cfg.group_policy,
                "渠道消息被准入规则忽略"
            );
            return;
        }
        AuthzDecision::Reply(text) => {
            tracing::info!(
                channel_id = %msg.channel_id,
                group = msg.chat_type == ChatType::Group,
                chat_id = %msg.chat_id,
                user_id = %msg.user_id,
                "渠道消息准入返回提示回复"
            );
            send_plain(mgr, &msg.channel_id, &msg.target(), &text).await;
            return;
        }
        AuthzDecision::Allowed => {}
    }

    let mut msg = msg;
    ensure_sender_name(app_state, mgr, &mut msg).await;

    let session_key = session_key_for(mgr, &msg);
    let trimmed = msg.text.trim().to_owned();

    // 3. Slash commands run on the control lane (never blocked by busy FIFO).
    if let Some(command_line) = trimmed.strip_prefix('/') {
        flush_specific_debounce(app_state, mgr, pipeline, &debounce_key_for(mgr, &msg)).await;
        let mut parts = command_line.splitn(2, char::is_whitespace);
        let cmd = parts.next().unwrap_or("").to_ascii_lowercase();
        let args = parts.next().unwrap_or("").trim().to_owned();
        handle_command(
            app_state,
            mgr,
            pipeline,
            &cfg,
            &msg,
            &session_key,
            &cmd,
            &args,
        )
        .await;
        return;
    }

    // 3.25 Download inbound media (QQ images/files/voice/etc.) into the workspace
    // so the model receives real image parts and usable local file paths.
    hydrate_message_attachments(mgr, &cfg, &mut msg).await;

    // 3.5 Record authorized group messages into the persisted timeline when the group
    // uses observe/proactive mode (non-command messages only).
    if msg.chat_type == ChatType::Group && !trimmed.starts_with('/') {
        let _ = record_group_timeline(app_state, mgr, &cfg, &msg, msg.mentioned_bot).await;
    }

    // 4. Pending input request (ask_user): plain user reply answers it.
    let privileged_sender = is_privileged(&cfg, mgr, &msg);
    let pending_input: Option<(String, String, SessionId, Vec<String>, String)> = if msg.chat_type
        == ChatType::Group
    {
        // Lanes run concurrently: find the pending question in any active run
        // of this group that the sender is allowed to answer; do not hijack
        // unrelated messages from other members while one member is answering.
        let mut candidates: Vec<(Instant, String, String, SessionId, Vec<String>, String)> =
            Vec::new();
        for key in group_active_keys(pipeline, &msg.channel_id, &msg.chat_id) {
            if let Some(active) = pipeline.active.get(&key)
                && let Some(req_id) = active.input_request_id.clone()
                && (active.initiator_user_id == msg.user_id || privileged_sender)
            {
                candidates.push((
                    active.started_at,
                    key.clone(),
                    req_id,
                    active.session_id.clone(),
                    active.input_options.clone(),
                    active.initiator_user_id.clone(),
                ));
            }
        }
        candidates.sort_by_key(|(started, ..)| *started);
        candidates
            .into_iter()
            .next()
            .map(|(_, key, req_id, sid, options, initiator)| (key, req_id, sid, options, initiator))
    } else {
        pipeline.active.get(&session_key).and_then(|active| {
            active.input_request_id.clone().map(|req_id| {
                (
                    session_key.to_owned(),
                    req_id,
                    active.session_id.clone(),
                    active.input_options.clone(),
                    active.initiator_user_id.clone(),
                )
            })
        })
    };
    if let Some((active_key, req_id, sid, options, initiator)) = pending_input {
        if msg.chat_type != ChatType::Group && initiator != msg.user_id && !privileged_sender {
            send_plain(
                mgr,
                &msg.channel_id,
                &msg.target(),
                "🔒 该提问由其他成员发起，仅发起人或私聊已授权成员可以回答。",
            )
            .await;
            return;
        }
        if let Some(active) = pipeline.active.get_mut(&active_key) {
            active.input_request_id = None;
        }
        let answer = resolve_option_answer(&trimmed, &options);
        let req_for_call = req_id.clone();
        let res = tokio::task::spawn_blocking({
            let runtime = app_state.runtime.clone();
            move || runtime.answer_input(&sid, &req_for_call, Some(answer))
        })
        .await;
        if matches!(res, Ok(Ok(()))) {
            if let Some(active) = pipeline.active.get_mut(&active_key) {
                active.seen_inputs.insert(req_id);
            }
            send_plain(
                mgr,
                &msg.channel_id,
                &msg.target(),
                "✅ 已提交你的回答，Agent 继续执行。",
            )
            .await;
            return;
        }
    }

    // 5. Debounce rapid consecutive messages (WeChat style bursts).
    let entry = pipeline
        .debounce
        .entry(debounce_key_for(mgr, &msg))
        .or_insert_with(|| PendingDebounce {
            texts: Vec::new(),
            template: msg.clone(),
            first_at: Instant::now(),
            last_at: Instant::now(),
        });
    let entry_text = if msg.chat_type == ChatType::Group {
        let name = msg
            .user_name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or(msg.user_id.as_str());
        let meta = blora_types::im_sender::ImSenderMeta {
            name: name.to_owned(),
            id: msg.user_id.clone(),
            platform: msg.platform.clone(),
            chat_type: "group".to_owned(),
            guide: Some(
                "这是IM群聊消息。name是发言者昵称，id是其openid；sender_role 是发言者群内角色（member/admin/owner），chat_name/chat_member_count 是群名与群成员数（如已知）。<group-timeline> 中的时间均已转换为运行环境本地时区，发言时直接沿用本地时间，不要换算成 UTC。<group-timeline> 提供近期群聊完整上下文（含发送者与 [reply_to: 昵称「原文」] 引用关系，[trigger] 标记本轮消息），可据此回应任何群成员。回复中如需主动@某人，在文本里写<@其openid>即可；如需引用某条消息，可在 im_send 的 reply_to_message_id 填该消息的 message_id。"
                    .to_owned(),
            ),
            dm_authorized: is_explicitly_authorized(&cfg, &mgr.pairing, &msg.user_id),
            is_owner: false,
            sender_role: msg.sender_role.clone(),
            chat_name: msg.chat_name.clone(),
            chat_member_count: msg.chat_member_count,
        };
        blora_types::im_sender::encode_prompt(&meta, &trimmed)
    } else {
        trimmed
    };
    let had_previous = !entry.texts.is_empty();
    entry.texts.push(entry_text);
    if had_previous && !entry.template.attachments.is_empty() {
        let previous = std::mem::take(&mut entry.template.attachments);
        let mut merged = previous;
        merged.extend(msg.attachments);
        msg.attachments = merged;
    }
    entry.template = msg;
    entry.last_at = Instant::now();
}

fn resolve_option_answer(text: &str, options: &[String]) -> String {
    if let Ok(num) = text.trim().parse::<usize>()
        && num >= 1
        && num <= options.len()
    {
        return options[num - 1].clone();
    }
    text.to_owned()
}

async fn record_group_timeline(
    app_state: &crate::AppState,
    mgr: &ChannelManager,
    cfg: &ChannelConfig,
    msg: &InboundMessage,
    mentioned_bot: bool,
) -> Option<GroupMessageRecord> {
    if msg.chat_type != ChatType::Group {
        return None;
    }
    let group = mgr.groups.get(&cfg.id, &msg.chat_id)?;
    if !group.records_timeline() {
        return None;
    }
    if group.member_scope != GROUP_SCOPE_ALL
        && !is_explicitly_authorized(cfg, &mgr.pairing, &msg.user_id)
    {
        return None;
    }
    let local_attachments: Vec<blora_content::AttachmentRef> = msg
        .attachments
        .iter()
        .filter_map(|attachment| attachment.local.clone())
        .collect();
    let failed: Vec<&'static str> = msg
        .attachments
        .iter()
        .filter(|attachment| attachment.local.is_none())
        .map(|attachment| super::media::kind_label(&attachment.kind))
        .collect();
    let mut content = msg.text.clone();
    if !failed.is_empty() {
        content.push_str(&format!(" [附件未下载: {}]", failed.join("、")));
    }
    let now = chrono::Utc::now();
    let record = GroupMessageRecord {
        seq: 0,
        id: format!("gm-{}", uuid::Uuid::new_v4().simple()),
        channel_id: cfg.id.clone(),
        group_id: msg.chat_id.clone(),
        message_id: msg.message_id.clone(),
        timestamp: now,
        sender_id: msg.user_id.clone(),
        sender_name: msg.user_name.clone(),
        sender_role: msg.sender_role.clone(),
        content,
        mentions: Vec::new(),
        reply_to_message_id: msg.reply_to_message_id.clone(),
        attachments: serde_json::to_string(&local_attachments).unwrap_or_else(|_| "[]".to_owned()),
        mentioned_bot,
        consumed_at: None,
        created_at: now,
        recalled_at: None,
    };
    let runtime = app_state.runtime.clone();
    let rec = record.clone();
    let auto_prune = cfg.timeline_auto_prune;
    let retention_days = cfg.timeline_retention_days;
    let max_messages = cfg.timeline_max_messages_per_group as usize;
    let inserted = tokio::task::spawn_blocking(move || {
        let inserted = runtime.insert_group_message(&rec).unwrap_or(false);
        if auto_prune {
            let _ = runtime.prune_group_messages_policy(
                &rec.channel_id,
                &rec.group_id,
                retention_days,
                max_messages,
                now,
            );
        }
        inserted
    })
    .await
    .ok()
    .unwrap_or(false);
    if inserted { Some(record) } else { None }
}

/// Whether `reply_id` refers to a message sent by Blora (exact platform id or a
/// generator id with a `#suffix` disambiguator).
fn reply_matches_bot(record: &GroupMessageRecord, reply_id: &str) -> bool {
    if !is_bot_group_record(record) {
        return false;
    }
    record.message_id == reply_id
        || record
            .message_id
            .strip_prefix(reply_id)
            .is_some_and(|rest| rest.starts_with('#'))
}

/// Persist an outbound bot reply into the group's timeline (already consumed so
/// it never re-triggers a wake) so the UI and future context show what the bot said.
/// The platform message id is kept so quotes of bot messages resolve to content.
pub(crate) fn insert_bot_timeline_record(
    runtime: &blora_runtime::Runtime,
    channel_id: &str,
    group_id: &str,
    content: &str,
    external_message_id: Option<&str>,
    reply_to: Option<&str>,
) -> Option<GroupMessageRecord> {
    let content = content.trim();
    if content.is_empty() || is_silent_marker(content) {
        return None;
    }
    let now = chrono::Utc::now();
    let mut record = GroupMessageRecord {
        seq: 0,
        id: format!("gm-{}", uuid::Uuid::new_v4().simple()),
        channel_id: channel_id.to_owned(),
        group_id: group_id.to_owned(),
        message_id: external_message_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("bot-{}", uuid::Uuid::new_v4().simple())),
        timestamp: now,
        sender_id: "bot".to_owned(),
        sender_name: Some("Blora".to_owned()),
        sender_role: Some("bot".to_owned()),
        content: content.to_owned(),
        mentions: Vec::new(),
        reply_to_message_id: reply_to
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        attachments: "[]".to_owned(),
        mentioned_bot: false,
        consumed_at: Some(now),
        created_at: now,
        recalled_at: None,
    };
    match runtime.insert_group_message(&record) {
        Ok(true) => Some(record),
        Ok(false) => {
            // Platform stub/reused id collision: keep the row with a unique suffix;
            // quote replies using the base id still resolve by prefix.
            let base = record.message_id.clone();
            record.message_id = format!("{base}#{}", uuid::Uuid::new_v4().simple());
            match runtime.insert_group_message(&record) {
                Ok(true) => Some(record),
                _ => None,
            }
        }
        Err(_) => None,
    }
}

pub(crate) async fn record_bot_reply_timeline(
    app_state: &crate::AppState,
    channel_id: &str,
    group_id: &str,
    body: &str,
    message_id: Option<String>,
) -> Option<GroupMessageRecord> {
    let runtime = app_state.runtime.clone();
    let channel_id = channel_id.to_owned();
    let group_id = group_id.to_owned();
    let body = body.to_owned();
    tokio::task::spawn_blocking(move || {
        insert_bot_timeline_record(
            &runtime,
            &channel_id,
            &group_id,
            &body,
            message_id.as_deref(),
            None,
        )
    })
    .await
    .ok()
    .flatten()
}

fn format_local_timestamp(timestamp: chrono::DateTime<chrono::Utc>) -> String {
    timestamp
        .with_timezone(&chrono::Local)
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

/// Group timeline text hides recalled content; the original body remains in the
/// local archive and searchable through `im_search_messages`.
fn rendered_message_content(record: &GroupMessageRecord) -> String {
    if record.recalled_at.is_some() {
        "[已撤回]".to_owned()
    } else {
        record.content.replace('\n', " ")
    }
}

pub(crate) fn is_bot_group_record(record: &GroupMessageRecord) -> bool {
    record.sender_id == "bot"
        || record.sender_name.as_deref() == Some("Blora")
        || record.sender_role.as_deref() == Some("bot")
}

fn format_group_timeline_with_lookup(
    records: &[GroupMessageRecord],
    lookup: &[GroupMessageRecord],
    trigger_message_id: Option<&str>,
) -> String {
    if records.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    out.push_str(GROUP_TIMELINE_OPEN);
    out.push('\n');
    for record in records {
        let name = record
            .sender_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(record.sender_id.as_str());
        let role = record
            .sender_role
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| format!(", role: {s}"))
            .unwrap_or_default();
        let mut line = format!(
            "[{}] {} (openid: {}{}): {}",
            format_local_timestamp(record.timestamp),
            name,
            record.sender_id,
            role,
            rendered_message_content(record)
        );
        if record.mentioned_bot {
            line.push_str(" [mentioned_bot]");
        }
        if trigger_message_id.is_some() && Some(record.message_id.as_str()) == trigger_message_id {
            line.push_str(" [trigger]");
        }
        if let Some(reply) = record
            .reply_to_message_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let quoted = lookup
                .iter()
                .find(|r| r.message_id == reply)
                .or_else(|| lookup.iter().rev().find(|r| reply_matches_bot(r, reply)));
            match quoted {
                Some(target) => {
                    let target_name = target
                        .sender_name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(target.sender_id.as_str());
                    let snippet: String =
                        rendered_message_content(target).chars().take(120).collect();
                    line.push_str(&format!(" [reply_to: {target_name}「{snippet}」]"));
                }
                None => line.push_str(&format!(" [reply_to: {reply}]")),
            }
        }
        if record.recalled_at.is_none()
            && !record.attachments.trim().is_empty()
            && record.attachments.trim() != "[]"
        {
            let local = super::media::parse_local_attachments(&record.attachments);
            if !local.is_empty() {
                line.push_str(&format!(
                    " [attachments: {}]",
                    super::media::format_attachments_summary(&local)
                ));
            } else {
                line.push_str(&format!(" [attachments: {}]", record.attachments));
            }
        }
        line.push_str(&format!(" [message_id: {}]", record.message_id));
        out.push_str(&line);
        out.push('\n');
    }
    out.push_str(GROUP_TIMELINE_CLOSE);
    out
}

async fn write_wake_log(
    app_state: &crate::AppState,
    channel_id: &str,
    group_id: &str,
    trigger: &str,
    decision: &str,
    reason: &str,
    run_id: Option<String>,
    details: serde_json::Value,
) {
    let record = GroupWakeLogRecord {
        seq: 0,
        id: format!("gw-{}", uuid::Uuid::new_v4().simple()),
        channel_id: channel_id.to_owned(),
        group_id: group_id.to_owned(),
        timestamp: chrono::Utc::now(),
        trigger: trigger.to_owned(),
        decision: decision.to_owned(),
        reason: reason.to_owned(),
        run_id,
        details: details.to_string(),
    };
    let runtime = app_state.runtime.clone();
    let _ = tokio::task::spawn_blocking(move || runtime.insert_group_wake_log(&record)).await;
}

fn local_minutes_now() -> u32 {
    let now = chrono::Local::now();
    now.time().hour() * 60 + now.time().minute()
}

fn group_blocked_reason(
    mgr: &ChannelManager,
    group: &GroupAuthView,
    group_id: &str,
) -> Option<&'static str> {
    if let Some(hours) = group.quiet_hours.as_deref()
        && quiet_hours_active(hours, local_minutes_now())
    {
        return Some("quiet_hours");
    }
    if let Some(last) = mgr.group_bridge.last_bot_at(&group.channel_id, group_id)
        && last.elapsed() < Duration::from_secs(group.proactive_min_interval_secs)
    {
        return Some("cooldown");
    }
    if mgr
        .group_bridge
        .proactive_count_last_hour(&group.channel_id, group_id)
        >= group.proactive_max_per_hour as usize
    {
        return Some("hourly_budget");
    }
    None
}

/// Strip media placeholders such as `[图片: ...]`, `[表情 538]` and URLs to
/// see whether a group message carries actual text. Stickers and image-only
/// messages should not drive proactive wake decisions on their own.
fn message_has_substantive_text(text: &str) -> bool {
    let mut cleaned = String::new();
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        cleaned.push_str(&rest[..open]);
        let Some(close) = rest[open..].find(']') else {
            rest = "";
            break;
        };
        rest = &rest[open + close + 1..];
    }
    cleaned.push_str(rest);
    cleaned
        .split_whitespace()
        .filter(|token| !token.starts_with("http://") && !token.starts_with("https://"))
        .flat_map(str::chars)
        .any(char::is_alphanumeric)
}

fn record_has_substantive_text(record: &GroupMessageRecord) -> bool {
    message_has_substantive_text(&record.content)
}

fn text_is_sticker(text: &str) -> bool {
    text.contains("[动画表情]") || text.contains("[表情")
}

fn record_is_sticker(record: &GroupMessageRecord) -> bool {
    text_is_sticker(&record.content)
}

async fn handle_group_observed(
    app_state: &crate::AppState,
    mgr: &Arc<ChannelManager>,
    pipeline: &mut Pipeline,
    msg: InboundMessage,
) {
    if !msg.message_id.is_empty() {
        let dedup_key = format!("{}:{}", msg.channel_id, msg.message_id);
        if pipeline.dedup.contains_key(&dedup_key) {
            return;
        }
        pipeline.dedup.insert(dedup_key, Instant::now());
    }
    let Some(cfg) = mgr.channel_config(&msg.channel_id).await else {
        return;
    };
    if cfg.group_policy == "disabled" {
        return;
    }
    let Some(group) = mgr.groups.get(&cfg.id, &msg.chat_id) else {
        return;
    };
    if group.status != "approved" {
        return;
    }
    if group.group_mode == GROUP_MODE_MENTION {
        // In @-only mode regular chatter does not trigger replies, but still
        // record it into the group's timeline so the shared group session can
        // read what members are saying.
        if group.member_scope != GROUP_SCOPE_ALL
            && !is_explicitly_authorized(&cfg, &mgr.pairing, &msg.user_id)
        {
            return;
        }
        let mut msg = msg;
        ensure_sender_name(app_state, mgr, &mut msg).await;
        hydrate_message_attachments(mgr, &cfg, &mut msg).await;
        let _ = record_group_timeline(app_state, mgr, &cfg, &msg, false).await;
        return;
    }
    if group.member_scope != GROUP_SCOPE_ALL
        && !is_explicitly_authorized(&cfg, &mgr.pairing, &msg.user_id)
    {
        return;
    }
    let mut msg = msg;
    ensure_sender_name(app_state, mgr, &mut msg).await;
    hydrate_message_attachments(mgr, &cfg, &mut msg).await;
    let _ = record_group_timeline(app_state, mgr, &cfg, &msg, false).await;
    if group.group_mode != GROUP_MODE_PROACTIVE {
        return;
    }

    let substantive_text = message_has_substantive_text(&msg.text);
    let activity_key = format!("{}|{}", cfg.id, msg.chat_id);
    let now = Instant::now();
    let activity_count = if substantive_text {
        let queue = pipeline.activity.entry(activity_key.clone()).or_default();
        queue.push_back(now);
        while queue.front().is_some_and(|t| {
            now.duration_since(*t) > Duration::from_secs(GROUP_ACTIVITY_WINDOW_SECS)
        }) {
            queue.pop_front();
        }
        queue.len()
    } else {
        pipeline
            .activity
            .get(&activity_key)
            .map(|queue| queue.len())
            .unwrap_or(0)
    };

    if let Some(reason) = group_blocked_reason(mgr, &group, &msg.chat_id) {
        write_wake_log(
            app_state,
            &cfg.id,
            &msg.chat_id,
            "group_message",
            "drop",
            reason,
            None,
            serde_json::json!({ "message_id": msg.message_id, "sender": msg.user_id }),
        )
        .await;
        return;
    }

    let lower = msg.text.to_lowercase();
    let mut triggers: Vec<String> = Vec::new();
    for keyword in &group.wake_keywords {
        let kw = keyword.trim();
        if !kw.is_empty() && lower.contains(&kw.to_lowercase()) {
            triggers.push(format!("keyword:{kw}"));
        }
    }
    for alias in &group.wake_aliases {
        let alias = alias.trim();
        if !alias.is_empty() && lower.contains(&alias.to_lowercase()) {
            triggers.push(format!("alias:{alias}"));
        }
    }
    if substantive_text && activity_count >= GROUP_ACTIVITY_THRESHOLD {
        triggers.push(format!("activity:{activity_count}"));
    }
    if substantive_text && group.wake_sample_probability > 0.0 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0) as f64
            / 1_000_000_000.0;
        if nanos < group.wake_sample_probability {
            triggers.push(format!("sample:{:.2}", group.wake_sample_probability));
        }
    }
    // Replying to a message sent by Blora counts as addressing the bot even
    // without an @mention or wake alias.
    if let Some(reply_id) = msg
        .reply_to_message_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && reply_targets_bot(app_state, &cfg.id, &msg.chat_id, reply_id).await
    {
        triggers.push(format!("reply_to_bot:{reply_id}"));
    }
    if triggers.is_empty() {
        write_wake_log(
            app_state,
            &cfg.id,
            &msg.chat_id,
            "group_message",
            "drop",
            "no_trigger",
            None,
            serde_json::json!({ "message_id": msg.message_id, "sender": msg.user_id }),
        )
        .await;
        return;
    }

    let wake_key = format!("{}|{}", cfg.id, msg.chat_id);
    let entry = pipeline
        .pending_wakes
        .entry(wake_key)
        .or_insert_with(|| PendingWake {
            msg: msg.clone(),
            first_at: now,
            last_at: now,
            triggers: Vec::new(),
        });
    entry.msg = msg;
    entry.last_at = now;
    for trigger in triggers {
        if !entry.triggers.contains(&trigger) {
            entry.triggers.push(trigger);
        }
    }
}

async fn reply_targets_bot(
    app_state: &crate::AppState,
    channel_id: &str,
    group_id: &str,
    reply_id: &str,
) -> bool {
    let runtime = app_state.runtime.clone();
    let channel_id = channel_id.to_owned();
    let group_id = group_id.to_owned();
    let reply_id = reply_id.to_owned();
    tokio::task::spawn_blocking(move || {
        let Ok(records) =
            runtime.list_group_messages(&channel_id, &group_id, GROUP_TIMELINE_LOOKBACK)
        else {
            return false;
        };
        records
            .iter()
            .rev()
            .any(|record| reply_matches_bot(record, &reply_id))
    })
    .await
    .unwrap_or(false)
}

fn classifier_config(cfg: &ChannelConfig, group: &GroupAuthView) -> Option<(String, String)> {
    let provider = group
        .wake_classifier_provider
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            cfg.wake_classifier_provider
                .clone()
                .filter(|s| !s.trim().is_empty())
        });
    let model = group
        .wake_classifier_model
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            cfg.wake_classifier_model
                .clone()
                .filter(|s| !s.trim().is_empty())
        });
    if provider.is_none() && model.is_none() {
        None
    } else {
        Some((provider.unwrap_or_default(), model.unwrap_or_default()))
    }
}

async fn classify_wake(
    app_state: &crate::AppState,
    provider: &str,
    model: &str,
    group_name: &str,
    msg: &InboundMessage,
) -> Result<bool, String> {
    let runtime = app_state.runtime.clone();
    let provider = provider.to_owned();
    let model = model.to_owned();
    let system = "你是群聊消息唤醒判定器。根据群名、发送者和消息内容判断是否值得叫醒群里的 AI 助手参与讨论。只输出一个 JSON 对象，格式：{\"wake\": true 或 false, \"reason\": \"简短原因\"}。不要输出任何其他内容。";
    let sender = msg.user_name.as_deref().unwrap_or(&msg.user_id);
    let user = format!("群名：{group_name}\n发送者：{sender}\n消息：{}", msg.text);
    let join = tokio::task::spawn_blocking(move || {
        runtime.complete_lightweight(&provider, &model, system, &user)
    });
    let result = tokio::time::timeout(Duration::from_secs(WAKE_CLASSIFIER_TIMEOUT_SECS), join)
        .await
        .map_err(|_| "classifier_timeout".to_owned())?
        .map_err(|e| format!("classifier_join_error: {e}"))?
        .map_err(|e| format!("classifier_error: {e}"))?;
    parse_classifier_verdict(&result)
}

/// Parse the wake classifier's JSON verdict. Any malformed response is an error so callers
/// fail closed (never wake).
fn parse_classifier_verdict(result: &str) -> Result<bool, String> {
    let trimmed = result.trim();
    let start = trimmed
        .find('{')
        .ok_or_else(|| "classifier_invalid_json".to_owned())?;
    let end = trimmed
        .rfind('}')
        .ok_or_else(|| "classifier_invalid_json".to_owned())?;
    if end < start {
        return Err("classifier_invalid_json".to_owned());
    }
    let value: serde_json::Value = serde_json::from_str(&trimmed[start..=end])
        .map_err(|_| "classifier_invalid_json".to_owned())?;
    if let Some(wake) = value.get("wake").and_then(serde_json::Value::as_bool) {
        return Ok(wake);
    }
    if let Some(decision) = value.get("decision") {
        if let Some(wake) = decision.as_bool() {
            return Ok(wake);
        }
        if let Some(text) = decision.as_str() {
            return match text.trim().to_ascii_lowercase().as_str() {
                "wake" | "yes" | "true" => Ok(true),
                "drop" | "no" | "false" | "silent" => Ok(false),
                _ => Err("classifier_invalid_decision".to_owned()),
            };
        }
    }
    Err("classifier_missing_wake_field".to_owned())
}

async fn flush_pending_wakes(
    app_state: &crate::AppState,
    mgr: &Arc<ChannelManager>,
    pipeline: &mut Pipeline,
) {
    let now = Instant::now();
    let due_keys: Vec<String> = pipeline
        .pending_wakes
        .iter()
        .filter(|(_, wake)| {
            now.duration_since(wake.last_at) >= Duration::from_millis(WAKE_DEBOUNCE_MS)
                || now.duration_since(wake.first_at) >= Duration::from_millis(WAKE_MAX_WAIT_MS)
        })
        .map(|(k, _)| k.clone())
        .collect();
    for key in due_keys {
        let Some(wake) = pipeline.pending_wakes.remove(&key) else {
            continue;
        };
        let Some(cfg) = mgr.channel_config(&wake.msg.channel_id).await else {
            continue;
        };
        let Some(group) = mgr.groups.get(&cfg.id, &wake.msg.chat_id) else {
            continue;
        };
        if !group.proactive_enabled() {
            continue;
        }
        let trigger = wake.triggers.join(",");
        if let Some(reason) = group_blocked_reason(mgr, &group, &wake.msg.chat_id) {
            write_wake_log(
                app_state,
                &cfg.id,
                &wake.msg.chat_id,
                &trigger,
                "drop",
                reason,
                None,
                serde_json::json!({ "message_id": wake.msg.message_id }),
            )
            .await;
            continue;
        }
        let mut reason = trigger.clone();
        let classifier = classifier_config(&cfg, &group).or_else(|| {
            app_state
                .runtime
                .model_route(blora_runtime::ModelPurpose::WakeClassifier)
                .ok()
                .flatten()
                .map(|route| (route.provider, route.model))
        });
        if let Some((provider, model)) = classifier {
            let group_name = wake.msg.chat_name.as_deref().unwrap_or(&wake.msg.chat_id);
            match classify_wake(app_state, &provider, &model, group_name, &wake.msg).await {
                Ok(true) => reason = format!("{trigger}+classifier_wake"),
                Ok(false) => {
                    write_wake_log(
                        app_state,
                        &cfg.id,
                        &wake.msg.chat_id,
                        &trigger,
                        "drop",
                        "classifier_deny",
                        None,
                        serde_json::json!({ "message_id": wake.msg.message_id, "provider": provider, "model": model }),
                    )
                    .await;
                    continue;
                }
                Err(err) => {
                    write_wake_log(
                        app_state,
                        &cfg.id,
                        &wake.msg.chat_id,
                        &trigger,
                        "drop",
                        &err,
                        None,
                        serde_json::json!({ "message_id": wake.msg.message_id, "provider": provider, "model": model }),
                    )
                    .await;
                    continue;
                }
            }
        }
        dispatch_proactive_wake(
            app_state, mgr, pipeline, &cfg, &group, wake.msg, &trigger, &reason,
        )
        .await;
    }
}

async fn run_patrol(
    app_state: &crate::AppState,
    mgr: &Arc<ChannelManager>,
    pipeline: &mut Pipeline,
) {
    let snapshot = mgr.groups.snapshot(None);
    let now = Instant::now();
    for group in snapshot.approved {
        if !group.proactive_enabled() || group.patrol_interval_secs == 0 {
            continue;
        }
        let key = format!("{}|{}", group.channel_id, group.group_id);
        let due = pipeline
            .last_patrol
            .get(&key)
            .is_none_or(|last| last.elapsed() >= Duration::from_secs(group.patrol_interval_secs));
        if !due {
            continue;
        }
        pipeline.last_patrol.insert(key.clone(), now);
        let Some(cfg) = mgr.channel_config(&group.channel_id).await else {
            continue;
        };
        if let Some(reason) = group_blocked_reason(mgr, &group, &group.group_id) {
            write_wake_log(
                app_state,
                &cfg.id,
                &group.group_id,
                "patrol",
                "drop",
                reason,
                None,
                serde_json::json!({ "patrol_interval_secs": group.patrol_interval_secs }),
            )
            .await;
            continue;
        }
        let runtime = app_state.runtime.clone();
        let channel_id = group.channel_id.clone();
        let group_id = group.group_id.clone();
        let has_unseen = tokio::task::spawn_blocking(move || {
            let Ok(rows) = runtime.unseen_group_messages(&channel_id, &group_id, 100) else {
                return false;
            };
            if rows.iter().any(record_has_substantive_text) {
                return true;
            }
            // Sticker/emoji-only batches do not need a patrol wake; consume
            // them so they don't keep re-triggering checks. Other media-only
            // messages stay unread so an image plus a follow-up question in
            // the next message can still be delivered together.
            if !rows.is_empty()
                && rows.iter().all(record_is_sticker)
                && let Some(seq) = rows.iter().map(|record| record.seq).max()
            {
                let _ = runtime.mark_group_messages_consumed(
                    &channel_id,
                    &group_id,
                    seq,
                    chrono::Utc::now(),
                );
            }
            false
        })
        .await
        .ok()
        .unwrap_or(false);
        if !has_unseen {
            continue;
        }
        let msg = synthetic_group_message(&cfg, &group);
        dispatch_proactive_wake_inner(
            app_state,
            mgr,
            pipeline,
            &cfg,
            &group,
            msg,
            "patrol",
            "patrol_interval",
            true,
        )
        .await;
    }
}

fn synthetic_group_message(cfg: &ChannelConfig, group: &GroupAuthView) -> InboundMessage {
    // Periodic patrol has no human sender: use an explicit system identity so
    // neither the model nor shared session context mistakes the group applicant
    // for the person speaking.
    InboundMessage {
        channel_id: cfg.id.clone(),
        platform: cfg.platform.clone(),
        chat_id: group.group_id.clone(),
        chat_type: ChatType::Group,
        thread_id: None,
        user_id: "system:patrol".to_owned(),
        user_name: Some("定时巡场".to_owned()),
        message_id: String::new(),
        text: String::new(),
        reply_to_message_id: None,
        mentioned_bot: false,
        sender_role: None,
        chat_name: None,
        chat_member_count: None,
        attachments: Vec::new(),
    }
}

async fn prune_group_storage(app_state: &crate::AppState, mgr: &Arc<ChannelManager>) {
    let snapshot = mgr.groups.snapshot(None);
    let mut tasks: Vec<(String, String, u32, u32)> = Vec::new();
    let mut max_retention = 7u32;
    for group in snapshot.approved {
        if let Some(cfg) = mgr.channel_config(&group.channel_id).await {
            if cfg.timeline_auto_prune {
                let days = cfg.timeline_retention_days;
                if days > 0 {
                    max_retention = max_retention.max(days);
                }
                tasks.push((
                    group.channel_id,
                    group.group_id,
                    days,
                    cfg.timeline_max_messages_per_group,
                ));
            }
        }
    }
    let runtime = app_state.runtime.clone();
    let now = chrono::Utc::now();
    let _ = tokio::task::spawn_blocking(move || {
        for (channel_id, group_id, days, max_messages) in tasks {
            let _ = runtime.prune_group_messages_policy(
                &channel_id,
                &group_id,
                days,
                max_messages as usize,
                now,
            );
        }
        let _ = runtime.prune_group_wake_logs(max_retention, now);
    })
    .await;
}

async fn dispatch_proactive_wake(
    app_state: &crate::AppState,
    mgr: &Arc<ChannelManager>,
    pipeline: &mut Pipeline,
    cfg: &ChannelConfig,
    group: &GroupAuthView,
    msg: InboundMessage,
    trigger: &str,
    reason: &str,
) {
    dispatch_proactive_wake_inner(
        app_state, mgr, pipeline, cfg, group, msg, trigger, reason, false,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_proactive_wake_inner(
    app_state: &crate::AppState,
    mgr: &Arc<ChannelManager>,
    pipeline: &mut Pipeline,
    cfg: &ChannelConfig,
    group: &GroupAuthView,
    msg: InboundMessage,
    trigger: &str,
    reason: &str,
    is_patrol: bool,
) {
    let session_key = session_key_for(mgr, &msg);
    if pipeline.active.contains_key(&session_key) {
        write_wake_log(
            app_state,
            &cfg.id,
            &msg.chat_id,
            trigger,
            "drop",
            "session_busy",
            None,
            serde_json::json!({}),
        )
        .await;
        return;
    }
    let workspace = cfg
        .workspace
        .clone()
        .filter(|w| !w.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| mgr.default_workspace.clone());
    match ensure_session(app_state, mgr, cfg, &session_key, &msg).await {
        Ok(sid) => {
            let prompt = proactive_prompt(app_state, mgr, &msg, cfg, group, trigger, is_patrol);
            let ctx = GroupRunCtx {
                channel_id: cfg.id.clone(),
                group_id: msg.chat_id.clone(),
                shared: true,
                allow_at_all: group.allow_at_all,
                proactive: true,
                trigger_message_id: if is_patrol || msg.message_id.is_empty() {
                    None
                } else {
                    Some(msg.message_id.clone())
                },
                exclude_message_id: None,
                workspace,
            };
            match start_run_for_session(
                app_state,
                mgr,
                pipeline,
                cfg,
                &sid,
                &session_key,
                prompt,
                &msg,
                Some(ctx),
            )
            .await
            {
                Ok(()) => {
                    let run_id = pipeline
                        .active
                        .get(&session_key)
                        .and_then(|active| active.run_id.clone());
                    write_wake_log(
                        app_state,
                        &cfg.id,
                        &msg.chat_id,
                        trigger,
                        "wake",
                        reason,
                        run_id,
                        serde_json::json!({ "sender": msg.user_id, "message_id": msg.message_id }),
                    )
                    .await;
                }
                Err(err) => {
                    write_wake_log(
                        app_state,
                        &cfg.id,
                        &msg.chat_id,
                        trigger,
                        "drop",
                        &format!("start_run_failed: {err}"),
                        None,
                        serde_json::json!({}),
                    )
                    .await;
                }
            }
        }
        Err(err) => {
            write_wake_log(
                app_state,
                &cfg.id,
                &msg.chat_id,
                trigger,
                "drop",
                &format!("ensure_session_failed: {err}"),
                None,
                serde_json::json!({}),
            )
            .await;
        }
    }
}

fn proactive_prompt(
    _app_state: &crate::AppState,
    mgr: &ChannelManager,
    msg: &InboundMessage,
    cfg: &ChannelConfig,
    group: &GroupAuthView,
    trigger: &str,
    is_patrol: bool,
) -> String {
    if is_patrol {
        let meta = blora_types::im_sender::ImSenderMeta {
            name: "定时巡场".to_owned(),
            id: "system:patrol".to_owned(),
            platform: cfg.platform.clone(),
            chat_type: "group".to_owned(),
            guide: Some(format!(
                "这是定时巡场（每 {} 秒检查一次未读群消息，没有特定触发人，不要把它当成某位群成员的发言）。<group-timeline> 中的时间均已转换为运行环境本地时区，发言时直接沿用本地时间，不要换算成 UTC。上方 <group-timeline> 包含群内近期完整上下文（含各位成员的昵称、openid、消息与引用关系；[reply_to: 昵称「原文」] 表示该消息引用/回复了哪条消息）。表情包、动画表情、纯表情或无文字的图片通常只是互动装饰，不要主动回应，也不要逐条评论图片；只有出现明确的文字问题、有人点名参与或真正值得加入的讨论时才发言。需要发言时调用 im_send 工具（@某人写 <@其openid>，引用某条消息可把该消息的 message_id 填进 reply_to_message_id）或直接输出回复，没有合适话题时只输出 [SILENT]。群名：{}。",
                group.patrol_interval_secs,
                msg.chat_name.as_deref().unwrap_or(&msg.chat_id),
            )),
            dm_authorized: false,
            is_owner: false,
            sender_role: None,
            chat_name: msg.chat_name.clone(),
            chat_member_count: msg.chat_member_count,
        };
        return blora_types::im_sender::encode_prompt(
            &meta,
            "【定时巡场】请查看 <group-timeline> 中各位群成员的发言，决定是否需要主动参与讨论；不需要时只输出 [SILENT]。",
        );
    }

    let sender_name = msg
        .user_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&msg.user_id)
        .to_owned();
    let dm_authorized = is_explicitly_authorized(cfg, &mgr.pairing, &msg.user_id);
    let meta = blora_types::im_sender::ImSenderMeta {
        name: sender_name.clone(),
        id: msg.user_id.clone(),
        platform: cfg.platform.clone(),
        chat_type: "group".to_owned(),
        guide: Some(format!(
            "本条消息由群成员「{sender_name}」（openid: {id}）触发主动唤醒（触发原因：{trigger}；群模式：{mode}）。<group-timeline> 中的时间均已转换为运行环境本地时区，发言时直接沿用本地时间，不要换算成 UTC。<group-timeline> 包含群内近期完整上下文：带 [trigger] 标记的行是本轮触发消息，其他行是各位群成员之前的聊天记录，[reply_to: 昵称「原文」] 表示该消息引用/回复了哪条消息。表情包、动画表情、纯表情或无文字的图片通常只是互动装饰，不要主动回应，也不要逐条评论图片；只有明确的文字问题或真正值得加入的讨论才发言。你可以回应时间线中任何成员的消息（不限于触发者）：需要发言时调用 im_send 工具（用 <@{id}> 可 @ 该成员；引用某条消息可把该消息的 message_id 填进 reply_to_message_id）或直接输出回复，不需要时只输出 [SILENT]。群名：{chat}。",
            id = msg.user_id,
            mode = group.group_mode_label(),
            chat = msg.chat_name.as_deref().unwrap_or(&msg.chat_id),
        )),
        dm_authorized,
        is_owner: false,
        sender_role: msg.sender_role.clone(),
        chat_name: msg.chat_name.clone(),
        chat_member_count: msg.chat_member_count,
    };
    let body = format!(
        "【主动唤醒】{sender_name}（openid: {id}）：{}",
        msg.text.replace('\n', " "),
        id = msg.user_id
    );
    blora_types::im_sender::encode_prompt(&meta, &body)
}

async fn flush_specific_debounce(
    app_state: &crate::AppState,
    mgr: &Arc<ChannelManager>,
    pipeline: &mut Pipeline,
    key: &str,
) {
    if let Some(entry) = pipeline.debounce.remove(key) {
        let prompt = entry.texts.join("\n");
        dispatch_prompt(app_state, mgr, pipeline, entry.template, prompt).await;
    }
}

async fn flush_debounces(
    app_state: &crate::AppState,
    mgr: &Arc<ChannelManager>,
    pipeline: &mut Pipeline,
) {
    let now = Instant::now();
    let due_keys: Vec<String> = pipeline
        .debounce
        .iter()
        .filter(|(_, entry)| {
            now.duration_since(entry.last_at) >= Duration::from_millis(350)
                || now.duration_since(entry.first_at) >= Duration::from_millis(1000)
        })
        .map(|(k, _)| k.clone())
        .collect();
    for key in due_keys {
        if let Some(entry) = pipeline.debounce.remove(&key) {
            let prompt = entry.texts.join("\n");
            dispatch_prompt(app_state, mgr, pipeline, entry.template, prompt).await;
        }
    }
}

async fn handle_tool_approval(
    app_state: &crate::AppState,
    mgr: &Arc<ChannelManager>,
    pipeline: &Pipeline,
    session_key: &str,
    msg: &InboundMessage,
    cmd: &str,
    args: &str,
) {
    let allow = cmd == "approve";
    // Group conversations can have several concurrent lane runs; approvals are
    // collected across every active run in this group (plus the base session).
    let mut session_ids: Vec<SessionId> = Vec::new();
    if msg.chat_type == ChatType::Group {
        for key in group_active_keys(pipeline, &msg.channel_id, &msg.chat_id) {
            if let Some(active) = pipeline.active.get(&key)
                && !session_ids.contains(&active.session_id)
            {
                session_ids.push(active.session_id.clone());
            }
        }
        if let Some(sid) = session_id_for(mgr, session_key)
            && !session_ids.contains(&sid)
        {
            session_ids.push(sid);
        }
    } else if let Some(sid) = session_id_for(mgr, session_key) {
        session_ids.push(sid);
    }
    if session_ids.is_empty() {
        send_plain(
            mgr,
            &msg.channel_id,
            &msg.target(),
            "当前还没有会话，请先发送一条消息。",
        )
        .await;
        return;
    }
    let pending = tokio::task::spawn_blocking({
        let runtime = app_state.runtime.clone();
        move || {
            let mut all = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for sid in session_ids {
                if let Ok(records) = runtime.pending_approvals(&sid) {
                    for rec in records {
                        if rec.status == "pending" && seen.insert(rec.id.to_string()) {
                            all.push(rec);
                        }
                    }
                }
            }
            all.sort_by_key(|rec| rec.created_at);
            all
        }
    })
    .await
    .ok()
    .unwrap_or_default();

    if pending.is_empty() {
        send_plain(
            mgr,
            &msg.channel_id,
            &msg.target(),
            "当前没有待审批的工具调用。",
        )
        .await;
        return;
    }

    let chosen = if args.is_empty() {
        if pending.len() > 1 {
            // Default to oldest pending, mention remaining count.
            Some(&pending[0])
        } else {
            pending.first()
        }
    } else {
        pending.iter().find(|rec| {
            let id_str = rec.id.to_string();
            id_str == args || id_str.starts_with(args) || short_id(&id_str) == args
        })
    };

    let Some(rec) = chosen else {
        let list = pending
            .iter()
            .map(|r| format!("- {}", short_id(&r.id.to_string())))
            .collect::<Vec<_>>()
            .join("\n");
        send_plain(
            mgr,
            &msg.channel_id,
            &msg.target(),
            &format!("未找到匹配 `{args}` 的待审批请求。当前待审批 ID：\n{list}"),
        )
        .await;
        return;
    };

    let rec_id = rec.id.clone();
    let rec_summary = truncate(&rec.summary, 80);
    let short = short_id(&rec_id.to_string());
    let res = tokio::task::spawn_blocking({
        let runtime = app_state.runtime.clone();
        move || runtime.resolve_approval(&rec_id, allow)
    })
    .await;
    let extra = if pending.len() > 1 {
        format!("\n（还有其他 {} 条待审批请求）", pending.len() - 1)
    } else {
        String::new()
    };
    match res {
        Ok(Ok(())) => {
            let verb = if allow {
                "✅ 已批准"
            } else {
                "🚫 已拒绝"
            };
            send_plain(
                mgr,
                &msg.channel_id,
                &msg.target(),
                &format!("{verb} `{short}`：{rec_summary}{extra}"),
            )
            .await;
        }
        _ => {
            send_plain(
                mgr,
                &msg.channel_id,
                &msg.target(),
                &format!("审批 `{short}` 已处理或已过期。"),
            )
            .await;
        }
    }
}

/// Privileged actions inside a chat: in groups only explicitly authorized users (`allowedUsers`
/// or pairing approval) count, so `allowAllUsers` cannot hand group strangers tool approvals or
/// `/new` rights. In private chats every DM-authorized user is privileged.
fn is_privileged(cfg: &ChannelConfig, mgr: &ChannelManager, msg: &InboundMessage) -> bool {
    if msg.chat_type == ChatType::Group {
        is_explicitly_authorized(cfg, &mgr.pairing, &msg.user_id)
    } else {
        is_dm_authorized(cfg, &mgr.pairing, &msg.user_id)
    }
}

fn help_text(group: bool) -> &'static str {
    if group {
        "群聊内支持的命令：\n\
         /group 查看本群授权状态\n\
         /status 查看当前会话与运行状态\n\
         /stop 停止你正在运行的任务并清空你的排队消息\n\
         /approve [ID] 批准待执行的工具调用（仅私聊已授权成员）\n\
         /deny [ID] 拒绝待执行的工具调用（仅私聊已授权成员）\n\
         /new（或 /reset）开启新会话上下文（仅私聊已授权成员）\n\
         /help 显示本帮助\n\n\
         普通文本消息会直接交给 Blora Agent（Agent 模式）执行；任务运行中发送的普通消息会自动排队依次执行。"
    } else {
        "支持的命令：\n\
         /new（或 /reset）开启新会话上下文\n\
         /stop 中断当前正在执行的任务并清空排队消息\n\
         /approve [ID] 批准待执行的工具调用（多个时带前几位 ID）\n\
         /deny [ID] 拒绝待执行的工具调用\n\
         /status 查看当前会话与运行状态\n\
         /help 显示本帮助\n\n\
         群聊内另有 /group 可查看本群授权状态。\n\
         普通文本消息会直接交给 Blora Agent（Agent 模式）执行；任务运行中发送的普通消息会自动排队依次执行。"
    }
}

async fn handle_command(
    app_state: &crate::AppState,
    mgr: &Arc<ChannelManager>,
    pipeline: &mut Pipeline,
    cfg: &ChannelConfig,
    msg: &InboundMessage,
    session_key: &str,
    cmd: &str,
    args: &str,
) {
    match cmd {
        "group" => {
            if msg.chat_type == ChatType::Group {
                let text = super::authz::group_status_text(cfg, &mgr.pairing, &mgr.groups, msg);
                send_plain(mgr, &msg.channel_id, &msg.target(), &text).await;
            } else {
                send_plain(
                    mgr,
                    &msg.channel_id,
                    &msg.target(),
                    "请在群聊内 @ 我并发送 /group 查看本群授权状态；私聊无需群授权。",
                )
                .await;
            }
        }
        "approve" | "deny" => {
            if !is_privileged(cfg, mgr, msg) {
                send_plain(
                    mgr,
                    &msg.channel_id,
                    &msg.target(),
                    "🔒 工具审批（/approve /deny）仅限已通过私聊授权的用户执行。请先私聊机器人完成配对审批。",
                )
                .await;
                return;
            }
            handle_tool_approval(app_state, mgr, pipeline, session_key, msg, cmd, args).await;
        }
        "new" | "reset" => {
            if !is_privileged(cfg, mgr, msg) {
                send_plain(
                    mgr,
                    &msg.channel_id,
                    &msg.target(),
                    "🔒 开启新会话（/new /reset）仅限已通过私聊授权的用户执行。请先私聊机器人完成配对审批。",
                )
                .await;
                return;
            }
            if msg.chat_type == ChatType::Group {
                // Reset the group's canonical session and every per-member lane.
                if let Some(sid) = session_id_for(mgr, session_key) {
                    cancel_session_token(app_state, &sid);
                }
                let active_keys = group_active_keys(pipeline, &msg.channel_id, &msg.chat_id);
                for key in &active_keys {
                    if let Some(active) = pipeline.active.remove(key) {
                        cancel_session_token(app_state, &active.session_id);
                        if let Some(adapter) = mgr.get_adapter(&active.channel_id).await {
                            adapter.send_typing(&active.target, false).await;
                        }
                    }
                }
                let queue_keys = group_queue_keys(pipeline, session_key);
                for qk in queue_keys {
                    pipeline.chat_queues.remove(&qk);
                }
                let lane_prefix = format!("{session_key}:lane:");
                let _ = mgr.sessions.remove_with_prefix(&lane_prefix);
                let _ = mgr.sessions.remove(session_key);
            } else {
                let old_sid = session_id_for(mgr, session_key);
                if let Some(sid) = &old_sid {
                    cancel_session_token(app_state, sid);
                }
                // Stop typing & drop active entry immediately (session monitor for aborted run is discarded).
                if let Some(active) = pipeline.active.remove(session_key)
                    && let Some(adapter) = mgr.get_adapter(&active.channel_id).await
                {
                    adapter.send_typing(&active.target, false).await;
                }
                pipeline.chat_queues.remove(session_key);
                let _ = mgr.sessions.remove(session_key);
            }
            send_plain(
                mgr,
                &msg.channel_id,
                &msg.target(),
                "✨ 已开始新会话上下文，直接发送你的需求即可。",
            )
            .await;
        }
        "stop" => {
            let privileged = is_privileged(cfg, mgr, msg);
            if msg.chat_type == ChatType::Group {
                let active_keys = group_active_keys(pipeline, &msg.channel_id, &msg.chat_id);
                let mine: Vec<String> = active_keys
                    .iter()
                    .filter(|key| {
                        pipeline
                            .active
                            .get(*key)
                            .is_some_and(|active| active.initiator_user_id == msg.user_id)
                    })
                    .cloned()
                    .collect();
                let targets = if privileged {
                    active_keys.clone()
                } else {
                    mine
                };
                let mut stopped = false;
                if !targets.is_empty() {
                    for key in &targets {
                        if let Some(active) = pipeline.active.get(key) {
                            stopped |= cancel_session_token(app_state, &active.session_id);
                        }
                    }
                } else if !active_keys.is_empty() && !privileged {
                    send_plain(
                        mgr,
                        &msg.channel_id,
                        &msg.target(),
                        "🔒 当前任务由其他成员发起，仅发起人或私聊已授权成员可以停止。",
                    )
                    .await;
                    return;
                } else if let Some(sid) = session_id_for(mgr, session_key) {
                    stopped = cancel_session_token(app_state, &sid);
                }
                let queue_keys = group_queue_keys(pipeline, session_key);
                let (mut dropped, mut remaining) = (0usize, 0usize);
                for qk in &queue_keys {
                    if let Some(q) = pipeline.chat_queues.get_mut(qk) {
                        if privileged {
                            dropped += q.len();
                            q.clear();
                        } else {
                            let before = q.len();
                            q.retain(|p| p.msg.user_id != msg.user_id);
                            dropped += before - q.len();
                            remaining += q.len();
                        }
                    }
                }
                let text = if stopped || dropped > 0 {
                    let mut t = format!("🛑 已发送停止指令，并清空了 {dropped} 条排队消息。");
                    if remaining > 0 {
                        t.push_str(&format!(
                            "（另有 {remaining} 条其他成员的排队消息未受影响）"
                        ));
                    }
                    t
                } else if remaining > 0 {
                    "当前没有你正在运行的任务（其他成员的排队消息未受影响）。".to_owned()
                } else {
                    "当前没有正在运行的任务。".to_owned()
                };
                send_plain(mgr, &msg.channel_id, &msg.target(), &text).await;
                return;
            }
            let mut stopped = false;
            if let Some(active) = pipeline.active.get(session_key) {
                if active.initiator_user_id == msg.user_id || privileged {
                    stopped = cancel_session_token(app_state, &active.session_id);
                } else {
                    send_plain(
                        mgr,
                        &msg.channel_id,
                        &msg.target(),
                        "🔒 当前任务由其他成员发起，仅发起人或私聊已授权成员可以停止。",
                    )
                    .await;
                    return;
                }
            } else if let Some(sid) = session_id_for(mgr, session_key) {
                stopped = cancel_session_token(app_state, &sid);
            }
            // Privileged users clear the whole queue; other members only clear their own prompts.
            let (dropped, remaining) = if let Some(q) = pipeline.chat_queues.get_mut(session_key) {
                if privileged {
                    let n = q.len();
                    q.clear();
                    (n, 0)
                } else {
                    let before = q.len();
                    q.retain(|p| p.msg.user_id != msg.user_id);
                    (before - q.len(), q.len())
                }
            } else {
                (0, 0)
            };
            let text = if stopped || dropped > 0 {
                let mut t = format!("🛑 已发送停止指令，并清空了 {dropped} 条排队消息。");
                if remaining > 0 {
                    t.push_str(&format!(
                        "（另有 {remaining} 条其他成员的排队消息未受影响）"
                    ));
                }
                t
            } else if remaining > 0 {
                "当前没有你正在运行的任务（其他成员的排队消息未受影响）。".to_owned()
            } else {
                "当前没有正在运行的任务。".to_owned()
            };
            send_plain(mgr, &msg.channel_id, &msg.target(), &text).await;
        }

        "status" => {
            let sid_opt = session_id_for(mgr, session_key);
            let (session_desc, perm, active_desc, pending_n) = match &sid_opt {
                Some(sid) => {
                    let perm = tokio::task::spawn_blocking({
                        let runtime = app_state.runtime.clone();
                        let s = sid.clone();
                        move || runtime.session_permission_setting(&s)
                    })
                    .await
                    .ok()
                    .and_then(|r| r.ok())
                    .flatten()
                    .map(|p| p.as_str().to_owned())
                    .unwrap_or_else(|| "auto".to_owned());
                    let pend = tokio::task::spawn_blocking({
                        let runtime = app_state.runtime.clone();
                        let s = sid.clone();
                        move || runtime.pending_approvals(&s)
                    })
                    .await
                    .ok()
                    .and_then(|r| r.ok())
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|r| r.status == "pending")
                    .count();
                    (sid.to_string(), perm, "是".to_owned(), pend)
                }
                None => (
                    "（尚未创建，首条普通消息自动创建）".to_owned(),
                    "auto".to_owned(),
                    "否".to_owned(),
                    0,
                ),
            };
            let running_now = if msg.chat_type == ChatType::Group {
                !group_active_keys(pipeline, &msg.channel_id, &msg.chat_id).is_empty()
            } else {
                pipeline.active.contains_key(session_key)
            };
            let queued: usize = if msg.chat_type == ChatType::Group {
                group_queue_keys(pipeline, session_key)
                    .iter()
                    .filter_map(|key| pipeline.chat_queues.get(key))
                    .map(|q| q.len())
                    .sum()
            } else {
                pipeline
                    .chat_queues
                    .get(session_key)
                    .map(|q| q.len())
                    .unwrap_or(0)
            };
            let text = format!(
                "渠道：{}（{}）\n会话 ID：{session_desc}\n权限模式：{perm}\n正在执行任务：{}（跟踪中={active_desc}）\n排队消息：{queued}\n待审批工具：{pending_n}",
                cfg_label(mgr, &msg.channel_id).await,
                msg.platform,
                if running_now { "是" } else { "否" },
            );
            send_plain(mgr, &msg.channel_id, &msg.target(), &text).await;
        }
        "help" | "h" => {
            send_plain(
                mgr,
                &msg.channel_id,
                &msg.target(),
                help_text(msg.chat_type == ChatType::Group),
            )
            .await;
        }
        _ => {
            send_plain(
                mgr,
                &msg.channel_id,
                &msg.target(),
                &format!("未知命令 `/{cmd}`。发送 /help 查看支持的命令。"),
            )
            .await;
        }
    }
}

async fn cfg_label(mgr: &ChannelManager, channel_id: &str) -> String {
    mgr.channel_config(channel_id)
        .await
        .and_then(|c| c.name)
        .unwrap_or_else(|| channel_id.to_owned())
}

fn has_known_name(msg: &InboundMessage) -> bool {
    msg.user_name
        .as_deref()
        .map(str::trim)
        .is_some_and(|n| !n.is_empty() && n != msg.user_id.trim())
}

fn sender_label(msg: &InboundMessage) -> String {
    if has_known_name(msg) {
        msg.user_name
            .as_deref()
            .unwrap_or_default()
            .trim()
            .to_owned()
    } else {
        msg.user_id.clone()
    }
}

fn platform_label(cfg: &ChannelConfig) -> String {
    match cfg.platform.as_str() {
        "qq" => "QQ".to_owned(),
        "feishu" => "飞书".to_owned(),
        "wecom" => "企微".to_owned(),
        "weixin" => "微信".to_owned(),
        other => other.to_owned(),
    }
}

fn channel_session_title(cfg: &ChannelConfig, msg: &InboundMessage) -> String {
    let p = platform_label(cfg);
    if msg.chat_type == ChatType::Group {
        shared_group_session_title(cfg, msg)
    } else {
        truncate(&format!("{p} · {}", sender_label(msg)), 80)
    }
}

fn shared_group_session_title(cfg: &ChannelConfig, msg: &InboundMessage) -> String {
    let p = platform_label(cfg);
    let group_name = msg
        .chat_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&msg.chat_id);
    truncate(&format!("{p}群 · {group_name}"), 80)
}

fn group_run_ctx(
    mgr: &ChannelManager,
    cfg: &ChannelConfig,
    msg: &InboundMessage,
    proactive: bool,
) -> Option<GroupRunCtx> {
    if msg.chat_type != ChatType::Group {
        return None;
    }
    let group = mgr.groups.get(&cfg.id, &msg.chat_id);
    let allow_at_all = group.as_ref().is_some_and(|g| g.allow_at_all);
    let workspace = cfg
        .workspace
        .clone()
        .filter(|w| !w.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| mgr.default_workspace.clone());
    Some(GroupRunCtx {
        channel_id: cfg.id.clone(),
        group_id: msg.chat_id.clone(),
        shared: true,
        allow_at_all,
        proactive,
        trigger_message_id: if msg.message_id.is_empty() {
            None
        } else {
            Some(msg.message_id.clone())
        },
        // Keep the triggering message in <group-timeline> too so it is marked [trigger]
        // alongside surrounding context; inline <im-meta> still carries its body.
        exclude_message_id: None,
        workspace,
    })
}

/// Resolve a human-readable nickname (never grant access here) and cache it on
/// approved pairing entries so subsequent group messages and titles use it.
async fn ensure_sender_name(
    _app_state: &crate::AppState,
    mgr: &Arc<ChannelManager>,
    msg: &mut InboundMessage,
) {
    if has_known_name(msg) {
        if let Some(name) = msg.user_name.as_deref() {
            let _ = mgr.pairing.remember_user_name(&msg.user_id, name);
        }
        return;
    }
    if let Some(cached) = mgr.pairing.approved_user_name(&msg.user_id) {
        msg.user_name = Some(cached);
        return;
    }
    let Some(adapter) = mgr.get_adapter(&msg.channel_id).await else {
        return;
    };
    let fetched = tokio::time::timeout(
        Duration::from_secs(4),
        adapter.fetch_user_name(&msg.chat_id, &msg.user_id),
    )
    .await
    .ok()
    .flatten()
    .map(|s| s.trim().to_owned())
    .filter(|s| !s.is_empty() && s != msg.user_id.trim());
    if let Some(name) = fetched {
        let _ = mgr.pairing.remember_user_name(&msg.user_id, &name);
        msg.user_name = Some(name);
    }
}

fn channel_workspace(mgr: &ChannelManager, cfg: &ChannelConfig) -> PathBuf {
    cfg.workspace
        .clone()
        .filter(|workspace| !workspace.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| mgr.default_workspace.clone())
}

async fn hydrate_message_attachments(
    mgr: &ChannelManager,
    cfg: &ChannelConfig,
    msg: &mut InboundMessage,
) {
    if msg.attachments.is_empty() || msg.attachments.iter().any(|item| item.local.is_some()) {
        return;
    }
    let workspace = channel_workspace(mgr, cfg);
    let mut attachments = std::mem::take(&mut msg.attachments);
    match tokio::task::spawn_blocking(move || {
        super::media::hydrate_inbound_attachments(&workspace, &mut attachments);
        attachments
    })
    .await
    {
        Ok(attachments) => msg.attachments = attachments,
        Err(err) => {
            tracing::warn!(error = %err, "IM 入站媒体下载任务异常");
            return;
        }
    }
    if msg.chat_type == ChatType::Dm {
        for attachment in &msg.attachments {
            let Some(local) = attachment.local.as_ref() else {
                continue;
            };
            let name = local
                .name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or(&local.path);
            msg.text.push_str(&format!(
                "\n[已接收{}: {} ({}, {}B) 本地文件: {}]",
                super::media::kind_label(&local.kind),
                name,
                local.mime,
                local.bytes,
                local.path
            ));
        }
    }
}

struct SelectedRunAttachment {
    reference: blora_content::AttachmentRef,
    source: Option<GroupMessageRecord>,
}

fn push_run_attachment(
    selected: &mut Vec<SelectedRunAttachment>,
    seen: &mut HashSet<String>,
    total_bytes: &mut u64,
    reference: blora_content::AttachmentRef,
    source: Option<GroupMessageRecord>,
) {
    const MAX_RUN_ATTACHMENTS: usize = 8;
    const MAX_RUN_ATTACHMENT_BYTES: u64 = 20 * 1024 * 1024;
    if selected.len() >= MAX_RUN_ATTACHMENTS || !seen.insert(reference.id.clone()) {
        return;
    }
    if total_bytes.saturating_add(reference.bytes) > MAX_RUN_ATTACHMENT_BYTES {
        return;
    }
    *total_bytes += reference.bytes;
    selected.push(SelectedRunAttachment { reference, source });
}

fn collect_run_attachments(
    filtered: &[GroupMessageRecord],
    trigger_message_id: Option<&str>,
    msg: &InboundMessage,
    is_group: bool,
    proactive: bool,
) -> Vec<SelectedRunAttachment> {
    let mut selected = Vec::new();
    let mut seen = HashSet::new();
    let mut total_bytes = 0u64;
    if is_group {
        // Attach only media that belongs to this run's own messages: the
        // triggering message for a triggered run, or the unread messages for a
        // patrol. Historical timeline images stay addressable via their local
        // paths instead of being silently attached to an unrelated question.
        let candidates: Vec<&GroupMessageRecord> = match trigger_message_id {
            Some(trigger_id) => filtered
                .iter()
                .filter(|record| record.message_id == trigger_id)
                .collect(),
            None => filtered
                .iter()
                .filter(|record| record.consumed_at.is_none())
                .collect(),
        };
        for record in candidates {
            // Proactive runs should not automatically react to sticker-only
            // messages; explicit mentions or a sticker accompanied by a real
            // question can still deliver it.
            if proactive && record_is_sticker(record) && !record_has_substantive_text(record) {
                continue;
            }
            for reference in super::media::parse_local_attachments(&record.attachments) {
                push_run_attachment(
                    &mut selected,
                    &mut seen,
                    &mut total_bytes,
                    reference,
                    Some(record.clone()),
                );
            }
        }
    }
    if !(proactive && text_is_sticker(&msg.text) && !message_has_substantive_text(&msg.text)) {
        for attachment in &msg.attachments {
            if let Some(reference) = attachment.local.clone() {
                push_run_attachment(&mut selected, &mut seen, &mut total_bytes, reference, None);
            }
        }
    }
    selected
}

fn format_run_attachment_map(selected: &[SelectedRunAttachment]) -> String {
    if selected.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "<attachment-map>\n本轮随附的附件按顺序对应以下消息（时间均为运行环境本地时间）；请只把这些附件当作对应消息的内容，不要把历史消息的图片当成本轮新消息的图片。时间线中其他消息的附件可用 view_image 打开其标注的本地路径：\n",
    );
    for (index, item) in selected.iter().enumerate() {
        let name = item
            .reference
            .name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(item.reference.path.as_str());
        let label = format!(
            "{}. {} {} -> {}",
            index + 1,
            super::media::kind_label(&item.reference.kind),
            name,
            item.reference.path
        );
        match item.source.as_ref() {
            Some(record) => {
                let sender = record
                    .sender_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .unwrap_or(record.sender_id.as_str());
                let snippet: String = record.content.replace('\n', " ").chars().take(60).collect();
                out.push_str(&format!(
                    "{label}：来自 {} {} 的消息 [message_id: {}]（{}）\n",
                    format_local_timestamp(record.timestamp),
                    sender,
                    record.message_id,
                    snippet
                ));
            }
            None => out.push_str(&format!("{label}：来自当前消息\n")),
        }
    }
    out.push_str("</attachment-map>");
    out
}

fn session_id_for(mgr: &ChannelManager, session_key: &str) -> Option<SessionId> {
    mgr.sessions
        .get(session_key)
        .and_then(|s| SessionId::parse(s).ok())
}

async fn ensure_session(
    app_state: &crate::AppState,
    mgr: &Arc<ChannelManager>,
    cfg: &ChannelConfig,
    session_key: &str,
    msg: &InboundMessage,
) -> Result<SessionId, String> {
    // A lane session is a hidden child of the canonical group session; make sure
    // the visible group anchor exists so the timeline/UI always has one session.
    let lane_parent = if let Some(base_key) = lane_base_key(session_key).map(str::to_owned) {
        let parent = match session_id_for(mgr, &base_key) {
            Some(sid) => sid,
            None => ensure_session_inner(app_state, mgr, cfg, &base_key, msg, None).await?,
        };
        Some(parent)
    } else {
        None
    };
    ensure_session_inner(app_state, mgr, cfg, session_key, msg, lane_parent).await
}

async fn ensure_session_inner(
    app_state: &crate::AppState,
    mgr: &Arc<ChannelManager>,
    cfg: &ChannelConfig,
    session_key: &str,
    msg: &InboundMessage,
    parent_session_id: Option<SessionId>,
) -> Result<SessionId, String> {
    let shared_group = msg.chat_type == ChatType::Group;
    let group = if msg.chat_type == ChatType::Group {
        mgr.groups.get(&cfg.id, &msg.chat_id)
    } else {
        None
    };
    let allow_at_all = group.as_ref().is_some_and(|g| g.allow_at_all);
    let base_title = if shared_group {
        shared_group_session_title(cfg, msg)
    } else {
        channel_session_title(cfg, msg)
    };
    let title = if lane_base_key(session_key).is_some() {
        truncate(&format!("[group-lane] {base_title}"), 80)
    } else {
        base_title
    };
    let memory_scope = if shared_group {
        format!("im:{}:group:{}", msg.channel_id, msg.chat_id)
    } else {
        format!("im:{}:{}", msg.channel_id, msg.user_id)
    };
    let dm_authorized = is_explicitly_authorized(cfg, &mgr.pairing, &msg.user_id);
    let group_mode_ctx = if shared_group {
        "group"
    } else if msg.chat_type == ChatType::Group {
        "mention"
    } else {
        ""
    };
    // A shared group session represents the whole group, never a single member:
    // leave user_id/user_name/dm_authorized neutral so system rules do not pin the
    // group to whoever triggered the most recent run (or the group applicant).
    let session_user_id = if shared_group {
        "group".to_owned()
    } else {
        msg.user_id.clone()
    };
    let session_dm_auth = if shared_group { false } else { dm_authorized };
    let im_ctx_json = serde_json::json!({
        "channel_id": msg.channel_id,
        "chat_id": msg.chat_id,
        "platform": msg.platform,
        "chat_type": if msg.chat_type == ChatType::Group { "group" } else { "dm" },
        "user_id": session_user_id,
        "user_name": if shared_group { String::new() } else if has_known_name(msg) { sender_label(msg) } else { String::new() },
        "dm_authorized": session_dm_auth,
        "is_owner": false,
        "sender_role": msg.sender_role,
        "chat_name": msg.chat_name,
        "chat_member_count": msg.chat_member_count,
        "group_mode": group_mode_ctx,
        "shared_group": shared_group,
        "allow_at_all": allow_at_all,
    })
    .to_string();

    if let Some(existing) = mgr.sessions.get(session_key)
        && let Ok(sid) = SessionId::parse(&existing)
    {
        // Verify session still exists in runtime; refresh title once nickname is known.
        let refresh_title = shared_group || has_known_name(msg);
        let check = tokio::task::spawn_blocking({
            let runtime = app_state.runtime.clone();
            let sid_c = sid.clone();
            let title_c = title.clone();
            let scope_c = memory_scope.clone();
            let ctx_c = im_ctx_json.clone();
            move || {
                runtime.show_session(&sid_c).map(|p| {
                    let exists = p.session.is_some();
                    let existing_title = p
                        .session
                        .as_ref()
                        .and_then(|s| s.title.as_deref())
                        .unwrap_or("");
                    if exists && refresh_title && existing_title != title_c {
                        let _ = runtime.set_session_title(&sid_c, &title_c, false);
                    }
                    if exists {
                        let _ = runtime.set_session_im_context(&sid_c, &scope_c, &ctx_c);
                    }
                    exists
                })
            }
        })
        .await;
        if matches!(check, Ok(Ok(true))) {
            return Ok(sid);
        }
        let _ = mgr.sessions.remove(session_key);
    }

    let workspace_path = cfg
        .workspace
        .clone()
        .filter(|w| !w.trim().is_empty())
        .unwrap_or_else(|| mgr.default_workspace.to_string_lossy().to_string());
    let mode = if shared_group {
        Mode::Group
    } else {
        Mode::Agent
    };
    let created = tokio::task::spawn_blocking({
        let runtime = app_state.runtime.clone();
        let workspace_path = workspace_path.clone();
        move || {
            let id = runtime.create_session(CreateSession {
                title: Some(title),
                workspace_path: workspace_path.clone(),
                mode,
                parent_session_id,
            })?;
            runtime.set_session_im_context(&id, &memory_scope, &im_ctx_json)?;
            runtime.apply_new_session_defaults(&id, &workspace_path)?;
            Ok::<SessionId, blora_types::BloraError>(id)
        }
    })
    .await
    .map_err(|e| format!("创建会话线程异常: {e}"))?
    .map_err(|e| format!("创建 Agent 会话失败: {e}"))?;

    mgr.sessions
        .set(session_key, &created.to_string())
        .map_err(|e| format!("保存会话映射失败: {e}"))?;
    Ok(created)
}

async fn dispatch_prompt(
    app_state: &crate::AppState,
    mgr: &Arc<ChannelManager>,
    pipeline: &mut Pipeline,
    msg: InboundMessage,
    prompt: String,
) {
    let prompt = prompt.trim().to_owned();
    if prompt.is_empty() {
        return;
    }
    let base_key = session_key_for(mgr, &msg);
    let session_key = if msg.chat_type == ChatType::Group {
        group_lane_session_key(&base_key, &msg.user_id)
    } else {
        base_key
    };

    if pipeline.active.contains_key(&session_key) {
        let q = pipeline.chat_queues.entry(session_key.clone()).or_default();
        if q.len() >= 20 {
            send_plain(
                mgr,
                &msg.channel_id,
                &msg.target(),
                "当前会话排队消息已满（20 条），请先回复 /stop 停止当前任务。",
            )
            .await;
            return;
        }
        q.push_back(QueuedPrompt { prompt, msg });
        return;
    }

    let Some(cfg) = mgr.channel_config(&msg.channel_id).await else {
        return;
    };
    let group_ctx = group_run_ctx(mgr, &cfg, &msg, false);
    match ensure_session(app_state, mgr, &cfg, &session_key, &msg).await {
        Ok(sid) => {
            if let Err(err) = start_run_for_session(
                app_state,
                mgr,
                pipeline,
                &cfg,
                &sid,
                &session_key,
                prompt.clone(),
                &msg,
                group_ctx,
            )
            .await
            {
                if err.contains("running") || err.contains("busy") || err.contains("conflict") {
                    pipeline
                        .chat_queues
                        .entry(session_key.clone())
                        .or_default()
                        .push_back(QueuedPrompt {
                            prompt: prompt.clone(),
                            msg: msg.clone(),
                        });
                    send_plain(
                        mgr,
                        &msg.channel_id,
                        &msg.target(),
                        "当前会话正忙，消息已加入队列，处理完后自动继续。",
                    )
                    .await;
                } else {
                    send_plain(
                        mgr,
                        &msg.channel_id,
                        &msg.target(),
                        &format!("⚠️ 启动任务失败：{err}"),
                    )
                    .await;
                }
            }
        }
        Err(err) => {
            send_plain(mgr, &msg.channel_id, &msg.target(), &format!("⚠️ {err}")).await;
        }
    }
}

async fn start_run_for_session(
    app_state: &crate::AppState,
    mgr: &Arc<ChannelManager>,
    pipeline: &mut Pipeline,
    cfg: &ChannelConfig,
    session_id: &SessionId,
    session_key: &str,
    prompt: String,
    msg: &InboundMessage,
    group_ctx: Option<GroupRunCtx>,
) -> Result<(), String> {
    let proactive = group_ctx.as_ref().is_some_and(|g| g.proactive);
    let target = if proactive {
        ChatTarget {
            chat_id: msg.chat_id.clone(),
            thread_id: msg.thread_id.clone(),
            reply_anchor_message_id: None,
        }
    } else {
        msg.target()
    };
    let is_group = msg.chat_type == ChatType::Group;
    let initiator_user_id = msg.user_id.clone();
    let initiator_authorized = is_privileged(cfg, mgr, msg);
    let runtime = app_state.runtime.clone();
    let sid = session_id.clone();
    let timeline_req = group_ctx
        .as_ref()
        .filter(|g| g.shared)
        .map(|g| (g.channel_id.clone(), g.group_id.clone()));
    let (start_seq, session_perm, unseen_records, recent_records) =
        tokio::task::spawn_blocking(move || {
            let seq = runtime.last_sequence(&sid).unwrap_or(0);
            let perm = runtime.session_permission_setting(&sid).ok().flatten();
            let (unseen, recent) = timeline_req
                .as_ref()
                .map(|(channel_id, group_id)| {
                    let unseen = runtime
                        .unseen_group_messages(channel_id, group_id, 200)
                        .unwrap_or_default();
                    let recent = runtime
                        .list_group_messages(channel_id, group_id, GROUP_TIMELINE_LOOKBACK)
                        .unwrap_or_default();
                    (unseen, recent)
                })
                .unwrap_or_default();
            (seq, perm, unseen, recent)
        })
        .await
        .unwrap_or_else(|_| (0, None, Vec::new(), Vec::new()));

    let max_consumed_seq = unseen_records.iter().map(|r| r.seq).max();
    let exclude_id = group_ctx
        .as_ref()
        .and_then(|g| g.exclude_message_id.as_deref());
    let trigger_message_id = group_ctx
        .as_ref()
        .and_then(|g| g.trigger_message_id.as_deref());
    // Group prompts carry the complete recent context (already-consumed history
    // plus all unseen messages), so members can be answered from full context
    // even after auto-compaction.
    let mut lookup_records: Vec<GroupMessageRecord> = Vec::new();
    let mut seen_seqs = std::collections::HashSet::new();
    for record in recent_records.into_iter().chain(unseen_records) {
        if seen_seqs.insert(record.seq) {
            lookup_records.push(record);
        } else if let Some(existing) = lookup_records.iter_mut().find(|r| r.seq == record.seq) {
            *existing = record;
        }
    }
    lookup_records.sort_by_key(|r| r.seq);
    let window_start = lookup_records.len().saturating_sub(GROUP_TIMELINE_WINDOW);
    let filtered: Vec<GroupMessageRecord> = lookup_records
        .iter()
        .enumerate()
        .filter(|(index, record)| {
            *index >= window_start
                || record.consumed_at.is_none()
                || trigger_message_id.is_some_and(|tid| record.message_id == tid)
        })
        .map(|(_, record)| record.clone())
        .filter(|r| {
            Some(r.message_id.as_str()) != exclude_id
                || trigger_message_id.is_some_and(|tid| r.message_id == tid)
        })
        .collect();
    let timeline_block =
        format_group_timeline_with_lookup(&filtered, &lookup_records, trigger_message_id);
    let selected_attachments =
        collect_run_attachments(&filtered, trigger_message_id, msg, is_group, proactive);
    let attachment_map = format_run_attachment_map(&selected_attachments);
    let run_attachments: Vec<blora_content::AttachmentRef> = selected_attachments
        .into_iter()
        .map(|item| item.reference)
        .collect();
    let prompt = match (timeline_block.is_empty(), attachment_map.is_empty()) {
        (true, true) => prompt,
        (false, true) => format!("{timeline_block}\n\n{prompt}"),
        (true, false) => format!("{attachment_map}\n\n{prompt}"),
        (false, false) => format!("{timeline_block}\n\n{attachment_map}\n\n{prompt}"),
    };

    let perm = match cfg.permission_mode.as_str() {
        "yolo" | "bypassPermissions" => PermissionMode::Yolo,
        "plan" => PermissionMode::Plan,
        "ask" | "default" => PermissionMode::Ask,
        "acceptEdits" | "auto-edit" => PermissionMode::AutoEdit,
        "auto" => session_perm.unwrap_or(PermissionMode::Auto),
        other => PermissionMode::parse(other)
            .unwrap_or_else(|| session_perm.unwrap_or(PermissionMode::Auto)),
    };

    let options = RunOptions {
        auto_approve: perm.auto_approve(),
        interactive: !perm.auto_approve(),
        can_ask: true,
        permission: Some(perm),
        attachments: run_attachments,
        recap: Some(false),
        ..RunOptions::default()
    };

    let request_id = format!("im-{}", uuid::Uuid::new_v4().simple());
    let subject = format!("channel:{}", cfg.platform);
    let accepted = crate::session_runs::submit_run(
        app_state.clone(),
        session_id.clone(),
        prompt,
        Some(request_id),
        options,
        Some(&subject),
    )
    .map_err(|err: crate::error::ApiError| err.0)?;

    if let (Some(gc), Some(up_to_seq)) = (group_ctx.as_ref().filter(|g| g.shared), max_consumed_seq)
    {
        let runtime = app_state.runtime.clone();
        let channel_id = gc.channel_id.clone();
        let group_id = gc.group_id.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = runtime.mark_group_messages_consumed(
                &channel_id,
                &group_id,
                up_to_seq,
                chrono::Utc::now(),
            );
        })
        .await;
    }

    let run_id = accepted.1.0.run_id.clone();
    if let Some(gc) = group_ctx.as_ref().filter(|g| g.shared) {
        mgr.group_bridge.bind_session(
            session_id.clone(),
            SessionBinding {
                channel_id: gc.channel_id.clone(),
                group_id: gc.group_id.clone(),
                workspace: Some(gc.workspace.clone()),
            },
        );
    }

    let initial_projection = {
        let runtime = app_state.runtime.clone();
        let sid = session_id.clone();
        tokio::task::spawn_blocking(move || runtime.show_session(&sid).ok())
            .await
            .ok()
            .flatten()
            .unwrap_or_default()
    };

    let shared_group = group_ctx.as_ref().is_some_and(|g| g.shared);
    let group_id = group_ctx.as_ref().map(|g| g.group_id.clone());
    let allow_at_all = group_ctx.as_ref().is_some_and(|g| g.allow_at_all);
    let workspace = group_ctx.as_ref().map(|g| g.workspace.clone());
    pipeline.active.insert(
        session_key.to_owned(),
        ActiveRun {
            session_id: session_id.clone(),
            channel_id: cfg.id.clone(),
            target,
            initiator_user_id,
            initiator_authorized,
            is_group,
            run_id,
            cursor: start_seq,
            projection: initial_projection,
            open_delta: String::new(),
            last_completed: String::new(),
            last_error_text: None,
            preview_message_id: None,
            last_edit_at: Instant::now(),
            last_edit_text: String::new(),
            notified_approvals: HashSet::new(),
            seen_inputs: HashSet::new(),
            input_request_id: None,
            input_options: Vec::new(),
            last_typing_at: Instant::now(),
            typing_on: false,
            started_at: Instant::now(),
            proactive,
            shared_group,
            group_id,
            allow_at_all,
            workspace,
        },
    );
    Ok(())
}

async fn tick_active(
    app_state: &crate::AppState,
    mgr: &Arc<ChannelManager>,
    pipeline: &mut Pipeline,
) {
    let keys: Vec<String> = pipeline.active.keys().cloned().collect();
    let mut finished_keys = Vec::new();

    for key in keys {
        let Some(active_ref) = pipeline.active.get(&key) else {
            continue;
        };
        let channel_id = active_ref.channel_id.clone();
        let Some(adapter) = mgr.get_adapter(&channel_id).await else {
            continue; // channel temporarily down: keep state until it reconnects.
        };

        let runtime = app_state.runtime.clone();
        let sid = active_ref.session_id.clone();
        let cursor = active_ref.cursor;
        let mut proj = active_ref.projection.clone();
        let run_id_str = active_ref.run_id.clone();

        let outcome = tokio::task::spawn_blocking(move || -> Result<PollOutcome, String> {
            let events = runtime
                .events_after_limit(&sid, cursor, 300)
                .map_err(|e| e.to_string())?;
            let mut delta_text = String::new();
            let mut completed_text = None;
            let mut error_text = None;
            let mut new_cursor = cursor;
            for ev in &events {
                match ev.event_type.as_str() {
                    "assistant.delta" => {
                        if let Some(t) = ev.payload.get("text").and_then(|v| v.as_str()) {
                            delta_text.push_str(t);
                        }
                    }
                    "assistant.message.completed" => {
                        if let Some(t) = ev.payload.get("text").and_then(|v| v.as_str()) {
                            completed_text = Some(t.to_owned());
                        }
                    }
                    "run.failed" | "run.cancelled" => {
                        let candidate = ev
                            .payload
                            .get("error")
                            .or_else(|| ev.payload.get("message"))
                            .or_else(|| ev.payload.get("reason"))
                            .and_then(|v| v.as_str())
                            .map(str::to_owned);
                        if candidate.is_some() {
                            error_text = candidate;
                        }
                    }
                    _ => {}
                }
                if ev.sequence > new_cursor {
                    new_cursor = ev.sequence;
                }
            }

            // Refresh cached projection.
            runtime
                .refresh_projection(&sid, &mut proj)
                .map_err(|e| e.to_string())?;
            let pending_approvals = runtime.pending_approvals(&sid).unwrap_or_default();

            let run_status = match run_id_str.as_deref() {
                Some(rid) => proj
                    .runs
                    .iter()
                    .find(|r| r.id.as_str() == rid)
                    .map(|r| r.status),
                None => proj.runs.last().map(|r| r.status),
            };

            Ok(PollOutcome {
                delta_text,
                completed_text,
                error_text,
                cursor: new_cursor,
                projection: proj,
                pending_approvals,
                run_status,
            })
        })
        .await;

        let outcome = match outcome {
            Ok(Ok(outcome)) => outcome,
            _ => continue,
        };

        let mut completed_now = false;
        {
            let active = pipeline.active.get_mut(&key).unwrap();
            active.cursor = outcome.cursor;
            active.projection = outcome.projection;
            if outcome.completed_text.is_some() {
                active.last_completed = outcome.completed_text.clone().unwrap_or_default();
                active.open_delta.clear();
            }
            if !outcome.delta_text.is_empty() {
                active.open_delta.push_str(&outcome.delta_text);
            }
            if outcome.error_text.is_some() {
                active.last_error_text = outcome.error_text;
            }

            // Push pending approval prompts.
            for rec in &outcome.pending_approvals {
                if rec.status != "pending" {
                    continue;
                }
                if let Some(run_id) = &active.run_id
                    && rec.run_id.as_ref().map(|r| r.as_str()) != Some(run_id.as_str())
                {
                    continue;
                }
                let id_str = rec.id.to_string();
                if active.notified_approvals.insert(id_str.clone()) {
                    let note = if active.is_group {
                        Some(if active.initiator_authorized {
                            "群聊提示：工具审批仅限私聊已授权成员，请已授权成员回复 /approve 或 /deny。"
                                .to_owned()
                        } else {
                            "群聊提示：发起人尚未完成私聊授权，需由群内私聊已授权成员回复 /approve 或 /deny；或请发起人先私聊机器人完成配对审批。"
                                .to_owned()
                        })
                    } else {
                        None
                    };
                    let prompt = ApprovalPrompt {
                        approval_id: id_str,
                        capability: rec.capability.clone(),
                        summary: rec.summary.clone(),
                        note,
                    };
                    let _ = adapter.send_approval_prompt(&active.target, &prompt).await;
                }
            }

            // Push ask_user question once.
            if let Some(pending) = active.projection.pending_input.clone()
                && !active.seen_inputs.contains(&pending.request_id)
            {
                active.seen_inputs.insert(pending.request_id.clone());
                active.input_request_id = Some(pending.request_id.clone());
                active.input_options = pending.options.clone();
                let mut text = format!("❓ 需要你补充信息：\n{}", pending.question);
                if !pending.options.is_empty() {
                    text.push_str("\n\n可选项（回复编号或内容）：");
                    for (idx, opt) in pending.options.iter().enumerate() {
                        text.push_str(&format!("\n{}. {}", idx + 1, opt));
                    }
                }
                if active.is_group {
                    text.push_str("\n\n（仅发起人或私聊已授权成员可回答）");
                }
                send_plain(mgr, &channel_id, &active.target, &text).await;
            }

            // Typing indicator cadence (paused during approval/input wait).
            let waiting_user =
                !active.notified_approvals.is_empty() || active.input_request_id.is_some();
            if !waiting_user && active.last_typing_at.elapsed() >= Duration::from_secs(2) {
                adapter.send_typing(&active.target, true).await;
                active.last_typing_at = Instant::now();
                active.typing_on = true;
            }

            // Check run terminal state.
            if let Some(status) = outcome.run_status {
                if matches!(
                    status,
                    RunStatus::Completed
                        | RunStatus::Failed
                        | RunStatus::Cancelled
                        | RunStatus::Paused
                ) {
                    completed_now = true;
                }
            }
            // Fallback: after submit, projection might lag one poll; grace period 5s minimum.
            if active.started_at.elapsed() < Duration::from_secs(1) {
                completed_now = false;
            }

            // Streaming preview via message edit (Feishu).
            if adapter.supports_editing() && !completed_now {
                let preview_src = if !active.open_delta.is_empty() {
                    active.open_delta.clone()
                } else {
                    active.last_completed.clone()
                };
                if !preview_src.trim().is_empty() {
                    let max_preview = adapter.max_message_length().min(7800);
                    let truncated_preview = truncate(&preview_src, max_preview);
                    if let Some(mid) = active.preview_message_id.clone() {
                        if active.last_edit_at.elapsed() >= Duration::from_millis(800)
                            && active.last_edit_text != truncated_preview
                        {
                            let with_cursor = format!("{truncated_preview} ▉");
                            if adapter
                                .edit_text(&active.target, &mid, &with_cursor, false)
                                .await
                                .is_ok()
                            {
                                active.last_edit_at = Instant::now();
                                active.last_edit_text = truncated_preview;
                            }
                        }
                    } else {
                        let with_cursor = format!("{truncated_preview} ▉");
                        if let Ok(receipt) =
                            adapter.send_text(&active.target, &with_cursor, None).await
                        {
                            if let Some(id) = receipt.message_id {
                                active.preview_message_id = Some(id);
                                active.last_edit_text = truncated_preview;
                                active.last_edit_at = Instant::now();
                            }
                        }
                    }
                }
            }
        }

        if completed_now {
            let finished = pipeline.active.remove(&key).unwrap();
            if finished.typing_on || adapter.supports_editing() {
                adapter.send_typing(&finished.target, false).await;
            }

            let raw_final = if !finished.last_completed.trim().is_empty() {
                finished.last_completed.trim().to_owned()
            } else {
                finished.open_delta.trim().to_owned()
            };
            let final_text = strip_group_timeline(&raw_final);
            let im_send_used = finished
                .run_id
                .as_deref()
                .is_some_and(|rid| mgr.group_bridge.im_send_used(rid));
            let silent = is_silent_marker(&final_text);
            let suppress = im_send_used || silent || (finished.proactive && final_text.is_empty());
            let mut sent_any = false;
            if !suppress {
                let body = if !final_text.is_empty() {
                    final_text
                } else if finished.proactive {
                    String::new()
                } else if let Some(err) = finished.last_error_text.clone() {
                    format!("⚠️ 任务执行未成功：{}", truncate(&err, 300))
                } else {
                    "✅ 已完成本次处理（没有额外的文本回复）。".to_owned()
                };
                if !body.is_empty() {
                    let chunks = format_outbound(adapter.as_ref(), &body);
                    let send_opts = SendOptions {
                        allow_at_all: finished.allow_at_all,
                        workspace: finished.workspace.clone(),
                    };
                    let mut sent_bodies: Vec<String> = Vec::new();
                    let mut first_message_id: Option<String> = None;
                    if adapter.supports_editing()
                        && let Some(preview_id) = finished.preview_message_id.as_deref()
                        && !chunks.is_empty()
                    {
                        if adapter
                            .edit_text(&finished.target, preview_id, &chunks[0], true)
                            .await
                            .is_err()
                        {
                            if let Ok(receipt) = adapter
                                .send_text_with_options(
                                    &finished.target,
                                    &chunks[0],
                                    None,
                                    &send_opts,
                                )
                                .await
                            {
                                sent_any = true;
                                first_message_id = receipt.message_id.clone();
                                sent_bodies.push(chunks[0].clone());
                            }
                        } else {
                            sent_any = true;
                            first_message_id = Some(preview_id.to_owned());
                            sent_bodies.push(chunks[0].clone());
                        }
                        for chunk in chunks.iter().skip(1) {
                            if let Ok(receipt) = adapter
                                .send_text_with_options(&finished.target, chunk, None, &send_opts)
                                .await
                            {
                                sent_any = true;
                                if first_message_id.is_none() {
                                    first_message_id = receipt.message_id.clone();
                                }
                                sent_bodies.push(chunk.clone());
                            }
                        }
                    } else {
                        for (idx, chunk) in chunks.iter().enumerate() {
                            let reply_to = if idx == 0 {
                                finished.target.reply_anchor_message_id.as_deref()
                            } else {
                                None
                            };
                            match adapter
                                .send_text_with_options(
                                    &finished.target,
                                    chunk,
                                    reply_to,
                                    &send_opts,
                                )
                                .await
                            {
                                Ok(receipt) => {
                                    sent_any = true;
                                    if first_message_id.is_none() {
                                        first_message_id = receipt.message_id.clone();
                                    }
                                    sent_bodies.push(chunk.clone());
                                }
                                Err(err) => {
                                    tracing::warn!(channel = %channel_id, error = %err.message, "final reply send failed");
                                    break;
                                }
                            }
                        }
                    }
                    if sent_any && finished.shared_group {
                        if let Some(group_id) = finished.group_id.as_deref() {
                            record_bot_reply_timeline(
                                app_state,
                                &channel_id,
                                group_id,
                                &sent_bodies.join("\n\n"),
                                first_message_id,
                            )
                            .await;
                        }
                    }
                }
            }
            if let (Some(group_id), true) = (finished.group_id.as_deref(), sent_any) {
                mgr.group_bridge.record_bot_send(
                    &channel_id,
                    group_id,
                    finished.proactive,
                    finished.run_id.as_deref(),
                );
            }
            if let Some(rid) = finished.run_id.as_deref() {
                mgr.group_bridge.clear_im_send_used(rid);
            }
            if finished.shared_group {
                mgr.group_bridge.unbind_session(&finished.session_id);
            }
            finished_keys.push(key.clone());
        }
    }

    // Pump FIFO queues for sessions that just finished.
    for key in finished_keys {
        if pipeline.active.contains_key(&key) {
            continue;
        }
        let next = pipeline
            .chat_queues
            .get_mut(&key)
            .and_then(|q| q.pop_front());
        if let Some(next) = next {
            let channel_id = channel_key_id(&key);
            let cfg = mgr.channel_config(&channel_id).await;
            if let Some(cfg) = cfg {
                // Refresh the speaker-scoped IM context (identity + memory namespace) so a queued
                // prompt from another member in a shared thread session does not inherit the
                // previous speaker's context.
                let sid = match ensure_session(app_state, mgr, &cfg, &key, &next.msg).await {
                    Ok(sid) => Some(sid),
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to refresh session for queued prompt");
                        session_id_for(mgr, &key)
                    }
                };
                if let Some(sid) = sid {
                    let group_ctx = group_run_ctx(mgr, &cfg, &next.msg, false);
                    if let Err(err) = start_run_for_session(
                        app_state,
                        mgr,
                        pipeline,
                        &cfg,
                        &sid,
                        &key,
                        next.prompt.clone(),
                        &next.msg,
                        group_ctx,
                    )
                    .await
                    {
                        tracing::warn!(error = %err, "failed to pump queued prompt");
                        if !pipeline.active.contains_key(&key) {
                            pipeline
                                .chat_queues
                                .entry(key)
                                .or_default()
                                .push_front(next);
                        }
                    }
                }
            }
        }
    }
}

fn channel_key_id(session_key: &str) -> String {
    // im:<channel_id>:<dm|group>:<chat_id>...
    session_key.split(':').nth(1).unwrap_or("").to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_keys_share_group_across_users_and_keep_threads_separate() {
        let dm_a = session_key_parts("c1", ChatType::Dm, "chatA", None, "u1");
        assert_eq!(
            dm_a,
            session_key_parts("c1", ChatType::Dm, "chatA", None, "u1")
        );

        // Same group maps to one shared session regardless of speaker.
        let g1 = session_key_parts("c1", ChatType::Group, "g", None, "u1");
        let g2 = session_key_parts("c1", ChatType::Group, "g", None, "u2");
        assert_eq!(g1, g2);
        assert_ne!(
            g1,
            session_key_parts("c1", ChatType::Group, "other", None, "u1")
        );
        assert_ne!(g1, dm_a);

        let t1 = session_key_parts("c1", ChatType::Group, "g", Some("th1"), "u1");
        let t2 = session_key_parts("c1", ChatType::Group, "g", Some("th1"), "u2");
        assert_eq!(t1, t2);
        assert_ne!(t1, g1);
    }

    #[test]
    fn classifier_verdict_parsing_fails_closed_on_malformed_output() {
        assert_eq!(
            parse_classifier_verdict(r#"{"wake": true, "reason": "ok"}"#),
            Ok(true)
        );
        assert_eq!(parse_classifier_verdict(r#"{"wake": false}"#), Ok(false));
        assert_eq!(
            parse_classifier_verdict(r#"prefix {"decision":"wake"} suffix"#),
            Ok(true)
        );
        assert_eq!(
            parse_classifier_verdict(r#"{"decision":"silent"}"#),
            Ok(false)
        );
        assert!(parse_classifier_verdict("not json").is_err());
        assert!(parse_classifier_verdict("").is_err());
        assert!(parse_classifier_verdict("{}").is_err());
        assert!(parse_classifier_verdict(r#"{"wake": "yes"}"#).is_err());
        assert!(parse_classifier_verdict(r#"{"decision":"maybe"}"#).is_err());
        assert!(parse_classifier_verdict("{bad json}").is_err());
    }

    #[test]
    fn classifier_config_prefers_group_override_and_inherits_channel_default() {
        let mut cfg = ChannelConfig::default();
        let mut group = GroupAuthView::default();
        assert!(classifier_config(&cfg, &group).is_none());

        cfg.wake_classifier_provider = Some("openai".to_owned());
        cfg.wake_classifier_model = Some("mini".to_owned());
        assert_eq!(
            classifier_config(&cfg, &group),
            Some(("openai".to_owned(), "mini".to_owned()))
        );

        group.wake_classifier_provider = Some("custom".to_owned());
        group.wake_classifier_model = Some("m2".to_owned());
        assert_eq!(
            classifier_config(&cfg, &group),
            Some(("custom".to_owned(), "m2".to_owned()))
        );

        group.wake_classifier_provider = Some("  ".to_owned());
        group.wake_classifier_model = Some("  ".to_owned());
        assert_eq!(
            classifier_config(&cfg, &group),
            Some(("openai".to_owned(), "mini".to_owned()))
        );
    }

    #[test]
    fn shared_group_session_key_is_group_level() {
        let shared = session_key_parts("c1", ChatType::Group, "g", None, "u1");
        assert_eq!(shared, "im:c1:group:g");
        let thread = session_key_parts("c1", ChatType::Group, "g", Some("th"), "u1");
        assert_eq!(thread, "im:c1:group:g:thread:th");
        let dm = session_key_parts("c1", ChatType::Dm, "u1", None, "u1");
        assert_eq!(dm, "im:c1:dm:u1");
    }

    #[test]
    fn option_answer_maps_index() {
        let opts = vec!["A".to_owned(), "B".to_owned()];
        assert_eq!(resolve_option_answer("2", &opts), "B");
        assert_eq!(resolve_option_answer("其他", &opts), "其他");
    }

    #[test]
    fn help_text_tailors_group_commands_and_restrictions() {
        let group_help = help_text(true);
        assert!(group_help.contains("群聊内支持的命令"));
        assert!(group_help.contains("/group 查看本群授权状态"));
        assert!(group_help.contains("/approve [ID]"));
        assert!(group_help.contains("仅私聊已授权成员"));
        assert!(!group_help.contains("群聊内另有 /group"));

        let dm_help = help_text(false);
        assert!(dm_help.contains("支持的命令"));
        assert!(dm_help.contains("/new（或 /reset）"));
        assert!(dm_help.contains("群聊内另有 /group"));
        assert!(!dm_help.contains("/group 查看本群授权状态"));
    }

    #[tokio::test]
    async fn new_qq_group_session_applies_new_session_defaults() {
        use crate::AppState;
        use blora_runtime::{Runtime, RuntimeConfig};
        use std::sync::Mutex;

        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let runtime = Arc::new(Runtime::with_config(
            blora_storage::SqliteStore::open(dir.path().join("state.sqlite")).unwrap(),
            RuntimeConfig::legacy(),
        ));
        runtime
            .save_new_session_defaults(&blora_storage::NewSessionDefaults {
                mode: String::new(),
                permission_mode: "acceptEdits".to_owned(),
                provider: "crewrouter".to_owned(),
                model: "gpt-5".to_owned(),
            })
            .unwrap();
        let state = AppState {
            runtime: runtime.clone(),
            workspace: ws.clone(),
            cancels: Arc::new(Mutex::new(HashMap::new())),
            require_auth: false,
            passport: None,
            device_attempts: Arc::new(Mutex::new(HashMap::new())),
            passport_sessions: Arc::new(Mutex::new(HashMap::new())),
            clients: Arc::new(Mutex::new(HashMap::new())),
            run_admission: Arc::new(Mutex::new(())),
            shutdown: None,
            control_token: None,
            daemon_mode: false,
            desktop_tickets: Arc::default(),
            desktop_sessions: Arc::default(),
            stopping: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            maintenance: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            maintenance_file: None,
            connector: crate::connector::ConnectorManager::from_env(false),
            network: Default::default(),
        };
        let mgr = ChannelManager::new(
            dir.path().join("channels"),
            ws.clone(),
            "http://127.0.0.1".to_owned(),
        );
        mgr.groups
            .approve_group("qq-main", "qq", "G1", None, None, 1)
            .unwrap();
        mgr.groups
            .set_group_mode("qq-main", "G1", blora_types::channels::GROUP_MODE_OBSERVE)
            .unwrap();
        let mut cfg = ChannelConfig::new("qq", "qq-main");
        cfg.workspace = Some(ws.to_string_lossy().to_string());
        let msg = InboundMessage {
            channel_id: "qq-main".to_owned(),
            platform: "qq".to_owned(),
            chat_id: "G1".to_owned(),
            chat_type: ChatType::Group,
            thread_id: None,
            user_id: "U1".to_owned(),
            user_name: Some("Alice".to_owned()),
            message_id: "m1".to_owned(),
            text: "hi".to_owned(),
            reply_to_message_id: None,
            mentioned_bot: true,
            sender_role: None,
            chat_name: Some("测试群".to_owned()),
            chat_member_count: Some(3),
            attachments: Vec::new(),
        };
        let session_key = session_key_for(&mgr, &msg);
        let sid = ensure_session(&state, &mgr, &cfg, &session_key, &msg)
            .await
            .unwrap();
        let proj = runtime.show_session(&sid).unwrap();
        assert_eq!(proj.session.as_ref().unwrap().mode, Mode::Group);
        assert_eq!(proj.provider.as_deref(), Some("crewrouter"));
        assert_eq!(proj.model.as_deref(), Some("gpt-5"));
        assert_eq!(
            runtime.session_permission_setting(&sid).unwrap(),
            Some(PermissionMode::AutoEdit)
        );
    }

    #[test]
    fn group_timeline_uses_local_timezone() {
        let timestamp = chrono::DateTime::parse_from_rfc3339("2027-01-01T23:45:44Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let record = GroupMessageRecord {
            seq: 1,
            id: "gm-1".to_owned(),
            channel_id: "snowluma-main".to_owned(),
            group_id: "G1".to_owned(),
            message_id: "m1".to_owned(),
            timestamp,
            sender_id: "u1".to_owned(),
            sender_name: Some("小明".to_owned()),
            sender_role: Some("member".to_owned()),
            content: "这是什么".to_owned(),
            mentions: Vec::new(),
            reply_to_message_id: None,
            attachments: "[]".to_owned(),
            mentioned_bot: false,
            consumed_at: None,
            created_at: timestamp,
            recalled_at: None,
        };
        let timeline = format_group_timeline_with_lookup(&[record], &[], None);
        let expected = timestamp
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();
        assert!(
            timeline.contains(&format!("[{expected}] 小明")),
            "{timeline}"
        );
    }

    #[test]
    fn group_timeline_marks_trigger_message_for_proactive_wake() {
        let now = chrono::Utc::now();
        let make = |id: &str, content: &str| GroupMessageRecord {
            seq: 0,
            id: format!("gm-{id}"),
            channel_id: "qq-main".to_owned(),
            group_id: "G1".to_owned(),
            message_id: id.to_owned(),
            timestamp: now,
            sender_id: "u1".to_owned(),
            sender_name: Some("小明".to_owned()),
            sender_role: Some("member".to_owned()),
            content: content.to_owned(),
            mentions: Vec::new(),
            reply_to_message_id: None,
            attachments: "[]".to_owned(),
            mentioned_bot: false,
            consumed_at: None,
            created_at: now,
            recalled_at: None,
        };
        let records = vec![make("m1", "先说一句"), make("m2", "在吗 Blora")];
        let timeline = format_group_timeline_with_lookup(&records, &records, Some("m2"));
        let lines: Vec<&str> = timeline.lines().collect();
        assert!(
            lines
                .iter()
                .any(|l| l.contains("先说一句") && !l.contains("[trigger]"))
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("在吗 Blora") && l.contains("[trigger]"))
        );

        let no_trigger = format_group_timeline_with_lookup(&records, &records, None);
        assert!(!no_trigger.contains("[trigger]"));
    }

    #[test]
    fn group_timeline_and_run_attachments_surface_local_media() {
        let now = chrono::Utc::now();
        let reference = blora_content::AttachmentRef {
            id: "att_abc".to_owned(),
            kind: "image".to_owned(),
            mime: "image/png".to_owned(),
            name: Some("cat.png".to_owned()),
            path: ".blora/attachments/im/abc.png".to_owned(),
            sha256: "abc".to_owned(),
            bytes: 3,
            width: Some(1),
            height: Some(1),
        };
        let record = GroupMessageRecord {
            seq: 1,
            id: "gm-1".to_owned(),
            channel_id: "qq-main".to_owned(),
            group_id: "G1".to_owned(),
            message_id: "m1".to_owned(),
            timestamp: now,
            sender_id: "u1".to_owned(),
            sender_name: Some("小明".to_owned()),
            sender_role: Some("member".to_owned()),
            content: "看这张图".to_owned(),
            mentions: Vec::new(),
            reply_to_message_id: None,
            attachments: serde_json::to_string(&vec![reference.clone()]).unwrap(),
            mentioned_bot: true,
            consumed_at: None,
            created_at: now,
            recalled_at: None,
        };
        let timeline = format_group_timeline_with_lookup(
            std::slice::from_ref(&record),
            std::slice::from_ref(&record),
            Some("m1"),
        );
        assert!(timeline.contains("[attachments: 图片 cat.png -> .blora/attachments/im/abc.png]"));
        let msg = InboundMessage {
            channel_id: "qq-main".to_owned(),
            platform: "qq".to_owned(),
            chat_id: "G1".to_owned(),
            chat_type: ChatType::Group,
            thread_id: None,
            user_id: "u1".to_owned(),
            user_name: Some("小明".to_owned()),
            message_id: "m1".to_owned(),
            text: "看这张图".to_owned(),
            reply_to_message_id: None,
            mentioned_bot: true,
            sender_role: Some("member".to_owned()),
            chat_name: None,
            chat_member_count: None,
            attachments: vec![super::super::adapter::InboundAttachment {
                kind: "image".to_owned(),
                url: Some("https://example.com/cat.png".to_owned()),
                name: Some("cat.png".to_owned()),
                mime: Some("image/png".to_owned()),
                size: Some(3),
                local: Some(reference.clone()),
            }],
        };
        let run = collect_run_attachments(&[record], Some("m1"), &msg, true, false);
        assert_eq!(
            run.into_iter()
                .map(|item| item.reference)
                .collect::<Vec<_>>(),
            vec![reference]
        );
    }

    #[test]
    fn group_run_attachments_never_leak_historical_images_into_newer_runs() {
        let now = chrono::Utc::now();
        let old_ref = blora_content::AttachmentRef {
            id: "att_old".to_owned(),
            kind: "image".to_owned(),
            mime: "image/png".to_owned(),
            name: Some("old.png".to_owned()),
            path: ".blora/attachments/im/old.png".to_owned(),
            sha256: "old".to_owned(),
            bytes: 3,
            width: Some(720),
            height: Some(84),
        };
        let new_ref = blora_content::AttachmentRef {
            id: "att_new".to_owned(),
            kind: "image".to_owned(),
            mime: "image/png".to_owned(),
            name: Some("new.png".to_owned()),
            path: ".blora/attachments/im/new.png".to_owned(),
            sha256: "new".to_owned(),
            bytes: 3,
            width: Some(510),
            height: Some(142),
        };
        let old = GroupMessageRecord {
            seq: 1,
            id: "gm-1".to_owned(),
            channel_id: "snowluma-main".to_owned(),
            group_id: "G1".to_owned(),
            message_id: "m_old".to_owned(),
            timestamp: now,
            sender_id: "u1".to_owned(),
            sender_name: Some("小明".to_owned()),
            sender_role: Some("member".to_owned()),
            content: "[图片]".to_owned(),
            mentions: Vec::new(),
            reply_to_message_id: None,
            attachments: serde_json::to_string(&vec![old_ref.clone()]).unwrap(),
            mentioned_bot: false,
            consumed_at: Some(now),
            created_at: now,
            recalled_at: None,
        };
        let mut newest = old.clone();
        newest.seq = 2;
        newest.id = "gm-2".to_owned();
        newest.message_id = "m_new".to_owned();
        newest.content = "这是什么".to_owned();
        newest.attachments = "[]".to_owned();
        newest.consumed_at = None;
        let patrol = InboundMessage {
            channel_id: "snowluma-main".to_owned(),
            platform: "snowluma".to_owned(),
            chat_id: "G1".to_owned(),
            chat_type: ChatType::Group,
            thread_id: None,
            user_id: "system:patrol".to_owned(),
            user_name: Some("定时巡场".to_owned()),
            message_id: String::new(),
            text: String::new(),
            reply_to_message_id: None,
            mentioned_bot: false,
            sender_role: None,
            chat_name: None,
            chat_member_count: None,
            attachments: Vec::new(),
        };
        // The newest image failed to download, so a patrol run must not attach
        // the old image from the timeline to answer the newest question.
        let patrol_run =
            collect_run_attachments(&[old.clone(), newest.clone()], None, &patrol, true, true);
        assert!(patrol_run.is_empty());

        // A triggered run only carries the trigger message's own attachment.
        let mut triggered_msg = patrol.clone();
        triggered_msg.message_id = "m_old".to_owned();
        let triggered_run = collect_run_attachments(
            &[old.clone(), newest.clone()],
            Some("m_old"),
            &triggered_msg,
            true,
            false,
        );
        assert_eq!(
            triggered_run
                .into_iter()
                .map(|item| item.reference)
                .collect::<Vec<_>>(),
            vec![old_ref]
        );

        // Patrol attaches unread image messages and maps them back to the source message.
        newest.attachments = serde_json::to_string(&vec![new_ref.clone()]).unwrap();
        let patrol_run = collect_run_attachments(&[old, newest], None, &patrol, true, true);
        assert_eq!(
            patrol_run
                .iter()
                .map(|item| item.reference.clone())
                .collect::<Vec<_>>(),
            vec![new_ref]
        );
        let map = format_run_attachment_map(&patrol_run);
        assert!(map.contains("message_id: m_new"), "{map}");
        assert!(!map.contains("message_id: m_old"), "{map}");
    }

    #[test]
    fn media_placeholders_are_not_substantive_text() {
        assert!(!message_has_substantive_text(
            "[图片: [动画表情]] https://multimedia.nt.qq.com.cn/download?fileid=1"
        ));
        assert!(!message_has_substantive_text("[表情 538]"));
        assert!(!message_has_substantive_text(
            "[图片: [图片]] https://multimedia.nt.qq.com.cn/download?fileid=2"
        ));
        assert!(message_has_substantive_text(
            "[图片: [图片]] https://multimedia.nt.qq.com.cn/download?fileid=2 这是什么"
        ));
        assert!(message_has_substantive_text("现在哪里0点"));
    }

    #[test]
    fn stickers_are_not_attached_to_proactive_runs() {
        let now = chrono::Utc::now();
        let gif_ref = blora_content::AttachmentRef {
            id: "att_sticker".to_owned(),
            kind: "image".to_owned(),
            mime: "image/gif".to_owned(),
            name: Some("sticker.gif".to_owned()),
            path: ".blora/attachments/im/sticker.gif".to_owned(),
            sha256: "sticker".to_owned(),
            bytes: 3,
            width: Some(100),
            height: Some(100),
        };
        let mut sticker = GroupMessageRecord {
            seq: 1,
            id: "gm-sticker".to_owned(),
            channel_id: "snowluma-main".to_owned(),
            group_id: "G1".to_owned(),
            message_id: "m_sticker".to_owned(),
            timestamp: now,
            sender_id: "u1".to_owned(),
            sender_name: Some("小明".to_owned()),
            sender_role: Some("member".to_owned()),
            content: "[图片: [动画表情]] https://example.com/sticker.gif".to_owned(),
            mentions: Vec::new(),
            reply_to_message_id: None,
            attachments: serde_json::to_string(&vec![gif_ref.clone()]).unwrap(),
            mentioned_bot: false,
            consumed_at: None,
            created_at: now,
            recalled_at: None,
        };
        let patrol = InboundMessage {
            channel_id: "snowluma-main".to_owned(),
            platform: "snowluma".to_owned(),
            chat_id: "G1".to_owned(),
            chat_type: ChatType::Group,
            thread_id: None,
            user_id: "system:patrol".to_owned(),
            user_name: Some("定时巡场".to_owned()),
            message_id: String::new(),
            text: String::new(),
            reply_to_message_id: None,
            mentioned_bot: false,
            sender_role: None,
            chat_name: None,
            chat_member_count: None,
            attachments: Vec::new(),
        };
        assert!(collect_run_attachments(&[sticker.clone()], None, &patrol, true, true).is_empty());
        let trigger_msg = InboundMessage {
            message_id: "m_sticker".to_owned(),
            user_id: "u1".to_owned(),
            ..patrol.clone()
        };
        assert!(
            collect_run_attachments(
                &[sticker.clone()],
                Some("m_sticker"),
                &trigger_msg,
                true,
                true
            )
            .is_empty()
        );
        // Direct mention runs can still see a sticker the member addressed to the bot.
        let direct = collect_run_attachments(
            &[sticker.clone()],
            Some("m_sticker"),
            &trigger_msg,
            true,
            false,
        );
        assert_eq!(
            direct
                .into_iter()
                .map(|item| item.reference)
                .collect::<Vec<_>>(),
            vec![gif_ref.clone()]
        );

        // A normal image that accompanies real text is still attached on patrol.
        sticker.content = "[图片: [图片]] https://example.com/pic.png 这是什么".to_owned();
        let png_ref = blora_content::AttachmentRef {
            id: "att_pic".to_owned(),
            kind: "image".to_owned(),
            mime: "image/png".to_owned(),
            path: ".blora/attachments/im/pic.png".to_owned(),
            sha256: "pic".to_owned(),
            ..gif_ref
        };
        sticker.attachments = serde_json::to_string(&vec![png_ref.clone()]).unwrap();
        let patrol_run = collect_run_attachments(&[sticker], None, &patrol, true, true);
        assert_eq!(
            patrol_run
                .into_iter()
                .map(|item| item.reference)
                .collect::<Vec<_>>(),
            vec![png_ref]
        );
    }

    #[test]
    fn synthetic_patrol_message_uses_system_identity_not_group_applicant() {
        let mut cfg = ChannelConfig::new("qq", "qq-main");
        cfg.platform = "qq".to_owned();
        let group = GroupAuthView {
            channel_id: "qq-main".to_owned(),
            group_id: "G1".to_owned(),
            requester_id: "APPLICANT_1".to_owned(),
            requester_name: Some("申请人".to_owned()),
            ..GroupAuthView::default()
        };
        let msg = synthetic_group_message(&cfg, &group);
        assert_eq!(msg.user_id, "system:patrol");
        assert_eq!(msg.user_name.as_deref(), Some("定时巡场"));
        assert_ne!(msg.user_id, "APPLICANT_1");
    }

    #[test]
    fn group_timeline_resolves_quoted_message_content() {
        let now = chrono::Utc::now();
        let mut first = GroupMessageRecord {
            seq: 1,
            id: "gm-1".to_owned(),
            channel_id: "qq-main".to_owned(),
            group_id: "G1".to_owned(),
            message_id: "m1".to_owned(),
            timestamp: now,
            sender_id: "u1".to_owned(),
            sender_name: Some("小明".to_owned()),
            sender_role: Some("member".to_owned()),
            content: "今天的计划是什么".to_owned(),
            mentions: Vec::new(),
            reply_to_message_id: None,
            attachments: "[]".to_owned(),
            mentioned_bot: false,
            consumed_at: None,
            created_at: now,
            recalled_at: None,
        };
        let mut reply = first.clone();
        reply.seq = 2;
        reply.id = "gm-2".to_owned();
        reply.message_id = "m2".to_owned();
        reply.sender_id = "u2".to_owned();
        reply.sender_name = Some("小红".to_owned());
        reply.content = "我先回答".to_owned();
        reply.reply_to_message_id = Some("m1".to_owned());
        first.reply_to_message_id = None;

        let records = vec![first, reply];
        let timeline = format_group_timeline_with_lookup(&records, &records, Some("m2"));
        assert!(
            timeline.contains("[reply_to: 小明「今天的计划是什么」]"),
            "{timeline}"
        );
        let reply_line = timeline
            .lines()
            .find(|line| line.contains("我先回答"))
            .unwrap();
        assert!(reply_line.contains("[trigger]"), "{reply_line}");
        assert!(
            !timeline.contains("今天的计划是什么 [trigger]"),
            "{timeline}"
        );

        // A quote reference older than the rendered window still resolves through lookup.
        let mut old_quote = records[1].clone();
        old_quote.reply_to_message_id = Some("m1".to_owned());
        let block = format_group_timeline_with_lookup(&[old_quote], &records, None);
        assert!(
            block.contains("[reply_to: 小明「今天的计划是什么」]"),
            "{block}"
        );

        // Unknown quoted id falls back to the raw id.
        let mut unknown = records[1].clone();
        unknown.reply_to_message_id = Some("missing-id".to_owned());
        let block = format_group_timeline_with_lookup(&[unknown], &records, None);
        assert!(block.contains("[reply_to: missing-id]"), "{block}");
    }

    #[test]
    fn bot_timeline_records_keep_platform_id_for_quote_replies() {
        let runtime =
            blora_runtime::Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let first = insert_bot_timeline_record(
            &runtime,
            "qq-main",
            "G1",
            "你好呀",
            Some("BOT_PLATFORM_1"),
            Some("u-msg-1"),
        )
        .unwrap();
        assert_eq!(first.message_id, "BOT_PLATFORM_1");
        assert_eq!(first.reply_to_message_id.as_deref(), Some("u-msg-1"));
        assert_eq!(first.sender_role.as_deref(), Some("bot"));

        // A duplicated stub id still persists with a unique suffix and resolves by prefix.
        let dup = insert_bot_timeline_record(
            &runtime,
            "qq-main",
            "G1",
            "第二条",
            Some("BOT_PLATFORM_1"),
            None,
        )
        .unwrap();
        assert!(
            dup.message_id.starts_with("BOT_PLATFORM_1#"),
            "{}",
            dup.message_id
        );
        let stored = runtime.list_group_messages("qq-main", "G1", 10).unwrap();
        assert_eq!(stored.len(), 2);
        let bot_row = stored.iter().find(|r| r.content == "第二条").unwrap();
        assert!(reply_matches_bot(bot_row, "BOT_PLATFORM_1"));
        assert!(
            stored
                .iter()
                .any(|r| reply_matches_bot(r, "BOT_PLATFORM_1"))
        );
        assert!(!reply_matches_bot(&stored[0], "not-bot-id"));
    }

    #[test]
    fn group_lane_keys_split_by_member() {
        let base = session_key_parts("c1", ChatType::Group, "g", None, "u1");
        assert_eq!(base, "im:c1:group:g");
        assert_eq!(
            session_key_parts("c1", ChatType::Group, "g", None, "u2"),
            base
        );
        let alpha = group_lane_session_key(&base, "u1");
        let beta = group_lane_session_key(&base, "u2");
        assert_eq!(alpha, "im:c1:group:g:lane:u1");
        assert_eq!(beta, "im:c1:group:g:lane:u2");
        assert_ne!(alpha, beta);
        assert_eq!(lane_base_key(&alpha), Some(base.as_str()));
        assert_eq!(lane_base_key(&base), None);
        // Threads keep separate lane keys under the shared thread key.
        let thread = session_key_parts("c1", ChatType::Group, "g", Some("th"), "u1");
        assert_eq!(
            group_lane_session_key(&thread, "u1"),
            "im:c1:group:g:thread:th:lane:u1"
        );
    }
}
