// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Platform-agnostic message pipeline: authz, debounce, control commands, run scheduling,
//! streaming/edit updates, approval prompts, answer_input, and FIFO follow-ups.

use super::adapter::{
    ApprovalPrompt, ChannelAdapter, ChannelEvent, ChatTarget, ChatType, InboundMessage, chunk_text,
    short_id, truncate,
};
use super::authz::{AuthzDecision, is_dm_authorized, is_explicitly_authorized};
use super::manager::ChannelManager;
use super::platforms::bluebubbles::format_bubbles;
use blora_runtime::{PermissionMode, RunOptions};
use blora_session::SessionProjection;
use blora_storage::{ApprovalRecord, CreateSession};
use blora_types::channels::ChannelConfig;
use blora_types::{Mode, RunStatus, SessionId};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

struct PendingDebounce {
    texts: Vec<String>,
    template: InboundMessage,
    first_at: Instant,
    last_at: Instant,
}

struct QueuedPrompt {
    prompt: String,
    /// Original inbound message (kept so the speaker-scoped IM context can be refreshed and
    /// permissions can be checked against the queued speaker when the prompt starts).
    msg: InboundMessage,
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
}

struct Pipeline {
    dedup: HashMap<String, Instant>,
    debounce: HashMap<String, PendingDebounce>,
    active: HashMap<String, ActiveRun>,
    chat_queues: HashMap<String, VecDeque<QueuedPrompt>>,
    last_poll_at: Instant,
}

impl Pipeline {
    fn new() -> Self {
        Self {
            dedup: HashMap::new(),
            debounce: HashMap::new(),
            active: HashMap::new(),
            chat_queues: HashMap::new(),
            last_poll_at: Instant::now() - Duration::from_secs(1),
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

fn session_key_for(msg: &InboundMessage) -> String {
    session_key_parts(
        &msg.channel_id,
        msg.chat_type,
        &msg.chat_id,
        msg.thread_id.as_deref(),
        &msg.user_id,
    )
}

pub(crate) fn session_key_parts(
    channel_id: &str,
    chat_type: ChatType,
    chat_id: &str,
    thread_id: Option<&str>,
    user_id: &str,
) -> String {
    let kind = if chat_type == ChatType::Dm {
        "dm"
    } else {
        "group"
    };
    let mut key = format!("im:{channel_id}:{kind}:{chat_id}");
    if let Some(tid) = thread_id.filter(|s| !s.is_empty()) {
        key.push_str(&format!(":thread:{tid}"));
    } else if chat_type == ChatType::Group {
        // Non-thread group messages are isolated per member by default.
        key.push_str(&format!(":user:{user_id}"));
    }
    key
}

fn debounce_key_for(msg: &InboundMessage) -> String {
    let base = session_key_for(msg);
    if msg.chat_type == ChatType::Group && msg.thread_id.is_none() {
        format!("{base}|u:{}", msg.user_id)
    } else {
        base
    }
}

async fn handle_event(
    app_state: &crate::AppState,
    mgr: &Arc<ChannelManager>,
    pipeline: &mut Pipeline,
    event: ChannelEvent,
) {
    match event {
        ChannelEvent::Message(msg) => handle_message(app_state, mgr, pipeline, msg).await,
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
        flush_specific_debounce(app_state, mgr, pipeline, &debounce_key_for(&msg)).await;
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

    let session_key = session_key_for(&msg);
    let trimmed = msg.text.trim().to_owned();

    // 3. Slash commands run on the control lane (never blocked by busy FIFO).
    if let Some(command_line) = trimmed.strip_prefix('/') {
        flush_specific_debounce(app_state, mgr, pipeline, &debounce_key_for(&msg)).await;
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

    // 4. Pending input request (ask_user): plain user reply answers it.
    let pending_input = pipeline.active.get(&session_key).and_then(|active| {
        active.input_request_id.clone().map(|req_id| {
            (
                req_id,
                active.session_id.clone(),
                active.input_options.clone(),
                active.initiator_user_id.clone(),
            )
        })
    });
    if let Some((req_id, sid, options, initiator)) = pending_input {
        if initiator != msg.user_id && !is_privileged(&cfg, mgr, &msg) {
            send_plain(
                mgr,
                &msg.channel_id,
                &msg.target(),
                "🔒 该提问由其他成员发起，仅发起人或私聊已授权成员可以回答。",
            )
            .await;
            return;
        }
        if let Some(active) = pipeline.active.get_mut(&session_key) {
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
            if let Some(active) = pipeline.active.get_mut(&session_key) {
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
        .entry(debounce_key_for(&msg))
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
                "这是IM群聊消息。name是发言者昵称，id是其openid；sender_role 是发言者群内角色（member/admin/owner），chat_name/chat_member_count 是群名与群成员数（如已知）。回复中如需主动@某人，在文本里写<@其openid>即可。"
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
    entry.texts.push(entry_text);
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
    session_key: &str,
    msg: &InboundMessage,
    cmd: &str,
    args: &str,
) {
    let allow = cmd == "approve";
    let Some(session_id) = session_id_for(mgr, session_key) else {
        send_plain(
            mgr,
            &msg.channel_id,
            &msg.target(),
            "当前还没有会话，请先发送一条消息。",
        )
        .await;
        return;
    };
    let pending = tokio::task::spawn_blocking({
        let runtime = app_state.runtime.clone();
        let sid = session_id.clone();
        move || runtime.pending_approvals(&sid)
    })
    .await
    .ok()
    .and_then(|r| r.ok())
    .unwrap_or_default()
    .into_iter()
    .filter(|rec| rec.status == "pending")
    .collect::<Vec<_>>();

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
            handle_tool_approval(app_state, mgr, session_key, msg, cmd, args).await;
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
            let running_now = pipeline.active.contains_key(session_key);
            let queued = pipeline
                .chat_queues
                .get(session_key)
                .map(|q| q.len())
                .unwrap_or(0);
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

fn channel_session_title(cfg: &ChannelConfig, msg: &InboundMessage) -> String {
    let p = match cfg.platform.as_str() {
        "qq" => "QQ".to_owned(),
        "feishu" => "飞书".to_owned(),
        "wecom" => "企微".to_owned(),
        "weixin" => "微信".to_owned(),
        other => other.to_owned(),
    };
    if msg.chat_type == ChatType::Group {
        truncate(&format!("{p}群 · {}", sender_label(msg)), 80)
    } else {
        truncate(&format!("{p} · {}", sender_label(msg)), 80)
    }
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
    let title = channel_session_title(cfg, msg);
    let memory_scope = format!("im:{}:{}", msg.channel_id, msg.user_id);
    let dm_authorized = is_explicitly_authorized(cfg, &mgr.pairing, &msg.user_id);
    let im_ctx_json = serde_json::json!({
        "platform": msg.platform,
        "chat_type": if msg.chat_type == ChatType::Group { "group" } else { "dm" },
        "user_id": msg.user_id,
        "user_name": if has_known_name(msg) { sender_label(msg) } else { String::new() },
        "dm_authorized": dm_authorized,
        "is_owner": false,
        "sender_role": msg.sender_role,
        "chat_name": msg.chat_name,
        "chat_member_count": msg.chat_member_count,
    })
    .to_string();

    if let Some(existing) = mgr.sessions.get(session_key)
        && let Ok(sid) = SessionId::parse(&existing)
    {
        // Verify session still exists in runtime; refresh title once nickname is known.
        let known_name = has_known_name(msg);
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
                    if exists && known_name && existing_title != title_c {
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
    let created = tokio::task::spawn_blocking({
        let runtime = app_state.runtime.clone();
        move || {
            let id = runtime.create_session(CreateSession {
                title: Some(title),
                workspace_path,
                mode: Mode::Agent,
                parent_session_id: None,
            })?;
            runtime.set_session_im_context(&id, &memory_scope, &im_ctx_json)?;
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
    let session_key = session_key_for(&msg);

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
) -> Result<(), String> {
    let target = msg.target();
    let is_group = msg.chat_type == ChatType::Group;
    let initiator_user_id = msg.user_id.clone();
    let initiator_authorized = is_privileged(cfg, mgr, msg);
    let runtime = app_state.runtime.clone();
    let sid = session_id.clone();
    let (start_seq, session_perm) = tokio::task::spawn_blocking(move || {
        let seq = runtime.last_sequence(&sid).unwrap_or(0);
        let perm = runtime.session_permission_setting(&sid).ok().flatten();
        (seq, perm)
    })
    .await
    .unwrap_or((0, None));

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

    let initial_projection = {
        let runtime = app_state.runtime.clone();
        let sid = session_id.clone();
        tokio::task::spawn_blocking(move || runtime.show_session(&sid).ok())
            .await
            .ok()
            .flatten()
            .unwrap_or_default()
    };

    pipeline.active.insert(
        session_key.to_owned(),
        ActiveRun {
            session_id: session_id.clone(),
            channel_id: cfg.id.clone(),
            target,
            initiator_user_id,
            initiator_authorized,
            is_group,
            run_id: accepted.1.0.run_id,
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

            let final_text = if !finished.last_completed.trim().is_empty() {
                finished.last_completed.trim().to_owned()
            } else {
                finished.open_delta.trim().to_owned()
            };
            let body = if !final_text.is_empty() {
                final_text
            } else if let Some(err) = finished.last_error_text {
                format!("⚠️ 任务执行未成功：{}", truncate(&err, 300))
            } else {
                "✅ 已完成本次处理（没有额外的文本回复）。".to_owned()
            };

            let chunks = format_outbound(adapter.as_ref(), &body);
            if adapter.supports_editing()
                && let Some(preview_id) = finished.preview_message_id.as_deref()
                && !chunks.is_empty()
            {
                if adapter
                    .edit_text(&finished.target, preview_id, &chunks[0], true)
                    .await
                    .is_err()
                {
                    let _ = adapter.send_text(&finished.target, &chunks[0], None).await;
                }
                for chunk in chunks.iter().skip(1) {
                    let _ = adapter.send_text(&finished.target, chunk, None).await;
                }
            } else {
                for (idx, chunk) in chunks.iter().enumerate() {
                    let reply_to = if idx == 0 {
                        finished.target.reply_anchor_message_id.as_deref()
                    } else {
                        None
                    };
                    if let Err(err) = adapter.send_text(&finished.target, chunk, reply_to).await {
                        tracing::warn!(channel = %channel_id, error = %err.message, "final reply send failed");
                        break;
                    }
                }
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
                    if let Err(err) = start_run_for_session(
                        app_state,
                        mgr,
                        pipeline,
                        &cfg,
                        &sid,
                        &key,
                        next.prompt.clone(),
                        &next.msg,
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
    fn session_keys_isolate_group_users_and_share_threads() {
        let dm_a = session_key_parts("c1", ChatType::Dm, "chatA", None, "u1");
        assert_eq!(
            dm_a,
            session_key_parts("c1", ChatType::Dm, "chatA", None, "u1")
        );

        let g1 = session_key_parts("c1", ChatType::Group, "g", None, "u1");
        let g2 = session_key_parts("c1", ChatType::Group, "g", None, "u2");
        assert_ne!(g1, g2);

        let t1 = session_key_parts("c1", ChatType::Group, "g", Some("th1"), "u1");
        let t2 = session_key_parts("c1", ChatType::Group, "g", Some("th1"), "u2");
        assert_eq!(t1, t2);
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
}
