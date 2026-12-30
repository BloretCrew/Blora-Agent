// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Shared browser sessions, command actor, editing journal, and agent tool facade.

use crate::cdp::{CdpBrowser, browser_home};
use crate::policy::{private_host, validate_url_with_policy};
use crate::state::SessionShared;
use crate::types::{
    BrowserEvent, BrowserOutput, BrowserRequest, BrowserState, Bundle, HumanAction, Locator,
    Viewport, VisualOp, new_id, now_ms,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use blora_types::{BloraError, Result};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, oneshot};

type Reply = oneshot::Sender<std::result::Result<Value, String>>;

pub struct BrowserService {
    sessions: Mutex<HashMap<String, Arc<BrowserSession>>>,
}

static SERVICE: OnceLock<BrowserService> = OnceLock::new();

pub fn service() -> &'static BrowserService {
    SERVICE.get_or_init(|| BrowserService {
        sessions: Mutex::new(HashMap::new()),
    })
}

impl BrowserService {
    pub fn for_session(
        &self,
        session_id: &str,
        workspace: &std::path::Path,
    ) -> Arc<BrowserSession> {
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        sessions
            .entry(session_id.to_owned())
            .or_insert_with(|| {
                Arc::new(BrowserSession::new(
                    session_id.to_owned(),
                    workspace.to_path_buf(),
                ))
            })
            .clone()
    }

    pub fn remove(&self, session_id: &str) {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session_id);
    }
}

pub struct BrowserSession {
    session_id: String,
    workspace: PathBuf,
    shared: Arc<Mutex<SessionShared>>,
    events: broadcast::Sender<BrowserEvent>,
    command_tx: std::sync::mpsc::Sender<Command>,
    command_rx: Mutex<Option<std::sync::mpsc::Receiver<Command>>>,
    actor_started: AtomicBool,
    agent_busy: Arc<AtomicBool>,
    preempt: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
}

impl BrowserSession {
    fn new(session_id: String, workspace: PathBuf) -> Self {
        let shared = Arc::new(Mutex::new(SessionShared::new(
            &session_id,
            workspace.clone(),
        )));
        let (events, _) = broadcast::channel(64);
        let (command_tx, command_rx) = std::sync::mpsc::channel();
        Self {
            session_id,
            workspace,
            shared,
            events,
            command_tx,
            command_rx: Mutex::new(Some(command_rx)),
            actor_started: AtomicBool::new(false),
            agent_busy: Arc::new(AtomicBool::new(false)),
            preempt: Arc::new(AtomicBool::new(false)),
            generation: Arc::new(AtomicU64::new(0)),
        }
    }

    fn ensure_actor(&self) {
        if self
            .actor_started
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let Some(command_rx) = self
            .command_rx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        else {
            return;
        };
        let shared = self.shared.clone();
        let events = self.events.clone();
        let session_id = self.session_id.clone();
        let workspace = self.workspace.clone();
        let agent_busy = self.agent_busy.clone();
        let preempt = self.preempt.clone();
        let _ = std::thread::Builder::new()
            .name(format!("blora-browser-{session_id}"))
            .spawn(move || {
                let mut actor = Actor::new(
                    session_id, workspace, shared, events, command_rx, agent_busy, preempt,
                );
                actor.run();
            });
    }

    pub fn subscribe(&self) -> broadcast::Receiver<BrowserEvent> {
        self.events.subscribe()
    }

    pub fn state(&self) -> BrowserState {
        self.shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .state
            .clone()
    }

    pub fn shared(&self) -> Arc<Mutex<SessionShared>> {
        self.shared.clone()
    }

    fn start<F>(&self, make: F) -> oneshot::Receiver<std::result::Result<Value, String>>
    where
        F: FnOnce(Reply) -> Command,
    {
        self.ensure_actor();
        let (tx, rx) = oneshot::channel();
        let _ = self.command_tx.send(make(tx));
        rx
    }

    async fn call<F>(&self, make: F) -> std::result::Result<Value, String>
    where
        F: FnOnce(Reply) -> Command,
    {
        self.start(make)
            .await
            .map_err(|_| "browser actor stopped".to_owned())?
    }

    fn call_blocking<F>(&self, make: F) -> std::result::Result<Value, String>
    where
        F: FnOnce(Reply) -> Command,
    {
        self.start(make)
            .blocking_recv()
            .map_err(|_| "browser actor stopped".to_owned())?
    }

    pub async fn open(&self, url: &str, allow_private: bool) -> std::result::Result<Value, String> {
        let url = url.to_owned();
        self.call(|reply| Command::Open {
            url,
            allow_private,
            reply,
        })
        .await
    }

    pub async fn navigate(
        &self,
        url: &str,
        allow_private: bool,
    ) -> std::result::Result<Value, String> {
        let url = url.to_owned();
        self.call(|reply| Command::Navigate {
            url,
            allow_private,
            reply,
        })
        .await
    }

    pub async fn back(&self) -> std::result::Result<Value, String> {
        self.call(|reply| Command::Back { reply }).await
    }

    pub async fn forward(&self) -> std::result::Result<Value, String> {
        self.call(|reply| Command::Forward { reply }).await
    }

    pub async fn reload(&self) -> std::result::Result<Value, String> {
        self.call(|reply| Command::Reload { reply }).await
    }

    pub async fn set_viewport(&self, viewport: Viewport) -> std::result::Result<Value, String> {
        self.call(|reply| Command::Viewport { viewport, reply })
            .await
    }

    pub async fn mouse(&self, params: MouseCommand) -> std::result::Result<Value, String> {
        self.call(|reply| Command::Mouse { params, reply }).await
    }

    pub async fn key(&self, params: KeyCommand) -> std::result::Result<Value, String> {
        self.call(|reply| Command::Key { params, reply }).await
    }

    pub async fn probe(&self, x: f64, y: f64, record: bool) -> std::result::Result<Value, String> {
        self.call(|reply| Command::Probe {
            x,
            y,
            record,
            reply,
        })
        .await
    }

    pub async fn apply_op(&self, op: VisualOp) -> std::result::Result<Value, String> {
        self.call(|reply| Command::ApplyOp { op, reply }).await
    }

    pub async fn undo(&self, op_id: String) -> std::result::Result<Value, String> {
        self.call(|reply| Command::Undo { op_id, reply }).await
    }

    pub async fn redo(&self, op_id: String) -> std::result::Result<Value, String> {
        self.call(|reply| Command::Redo { op_id, reply }).await
    }

    pub async fn reapply_edits(&self) -> std::result::Result<Value, String> {
        self.call(|reply| Command::Reapply { reply }).await
    }

    pub async fn ack_ops(
        &self,
        ids: Vec<String>,
        status: String,
        note: Option<String>,
    ) -> std::result::Result<Value, String> {
        self.call(|reply| Command::AckOps {
            ids,
            status,
            note,
            reply,
        })
        .await
    }

    pub async fn list_edits(&self) -> std::result::Result<Value, String> {
        self.call(|reply| Command::ListEdits { reply }).await
    }

    pub async fn trace(
        &self,
        since: Option<u64>,
        limit: Option<u64>,
        kinds: Option<Vec<String>>,
    ) -> std::result::Result<Value, String> {
        self.call(|reply| Command::Trace {
            since,
            limit,
            kinds,
            reply,
        })
        .await
    }

    pub async fn clear_trace(&self) -> std::result::Result<Value, String> {
        self.call(|reply| Command::ClearTrace { reply }).await
    }

    pub async fn diagnostics(
        &self,
        since: Option<u64>,
        limit: Option<u64>,
        kinds: Option<Vec<String>>,
    ) -> std::result::Result<Value, String> {
        self.call(|reply| Command::Diagnostics {
            since,
            limit,
            kinds,
            reply,
        })
        .await
    }

    pub async fn set_recording(&self, recording: bool) -> std::result::Result<Value, String> {
        self.call(|reply| Command::SetRecording { recording, reply })
            .await
    }

    pub async fn create_bundle(
        &self,
        op_ids: Vec<String>,
        instruction: String,
    ) -> std::result::Result<Value, String> {
        self.call(|reply| Command::Bundle {
            op_ids,
            instruction,
            reply,
        })
        .await
    }

    pub async fn close(&self) -> std::result::Result<Value, String> {
        let result = self.call(|reply| Command::Close { reply }).await;
        service().remove(&self.session_id);
        result
    }

    pub async fn tab_new(
        &self,
        url: Option<String>,
        allow_private: bool,
    ) -> std::result::Result<Value, String> {
        self.call(|reply| Command::TabNew {
            url,
            allow_private,
            reply,
        })
        .await
    }

    pub async fn tab_switch(&self, tab_id: String) -> std::result::Result<Value, String> {
        self.call(|reply| Command::TabSwitch { tab_id, reply })
            .await
    }

    pub async fn tab_close(&self, tab_id: String) -> std::result::Result<Value, String> {
        self.call(|reply| Command::TabClose { tab_id, reply }).await
    }

    pub async fn tab_list(&self) -> std::result::Result<Value, String> {
        self.call(|reply| Command::TabList { reply }).await
    }

    pub async fn dialog(
        &self,
        accept: bool,
        prompt_text: Option<String>,
    ) -> std::result::Result<Value, String> {
        self.call(|reply| Command::Dialog {
            accept,
            prompt_text,
            reply,
        })
        .await
    }

    pub async fn takeover(&self) -> std::result::Result<Value, String> {
        self.preempt.store(true, Ordering::SeqCst);
        self.agent_busy.store(false, Ordering::SeqCst);
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.call(|reply| Command::Takeover { reply }).await
    }

    pub fn agent_busy(&self) -> bool {
        self.agent_busy.load(Ordering::SeqCst)
    }

    pub fn emit_activity(
        &self,
        action: &str,
        phase: &str,
        target: Option<Value>,
        target_rect: Option<Value>,
        coords: Option<Value>,
        summary: String,
        label: Option<String>,
    ) {
        let _ = self.events.send(BrowserEvent::Activity {
            id: new_id("act"),
            actor: "agent".to_owned(),
            action: action.to_owned(),
            phase: phase.to_owned(),
            target,
            target_rect,
            coords,
            summary,
            label,
        });
    }

    fn record_agent_action(
        &self,
        kind: &str,
        target: Option<Value>,
        summary: String,
        data: Option<Value>,
    ) {
        let _ = self.call_blocking(|reply| Command::RecordAction {
            kind: kind.to_owned(),
            actor: "agent".to_owned(),
            target,
            summary,
            data,
            reply,
        });
    }

    /// Execute one agent-facing browser action. This is the single entry point
    /// used by the `browser` tool.
    pub fn tool_action(&self, request: &BrowserRequest) -> Result<BrowserOutput> {
        if self.preempt.swap(false, Ordering::SeqCst) {
            return Err(BloraError::Other(
                "browser action preempted by user".to_owned(),
            ));
        }
        let busy = self.agent_busy.swap(true, Ordering::SeqCst);
        let _ = busy;
        let result = self.tool_action_inner(request);
        self.agent_busy.store(false, Ordering::SeqCst);
        result
    }

    fn tool_action_inner(&self, request: &BrowserRequest) -> Result<BrowserOutput> {
        let action = request.action.as_str();
        let text = |value: Value| -> Result<BrowserOutput> {
            Ok(BrowserOutput {
                text: value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_string()),
                image: None,
            })
        };
        match action {
            "open" | "navigate" => {
                let url = request
                    .url
                    .as_deref()
                    .ok_or_else(|| BloraError::Other("browser needs url".to_owned()))?;
                let value = self
                    .call_blocking(|reply| Command::Navigate {
                        url: url.to_owned(),
                        allow_private: false,
                        reply,
                    })
                    .map_err(BloraError::Other)?;
                self.emit_activity(
                    "导航",
                    "start",
                    None,
                    None,
                    None,
                    format!("打开 {url}"),
                    None,
                );
                self.emit_activity(
                    "导航",
                    "end",
                    None,
                    None,
                    None,
                    format!("已打开 {url}"),
                    None,
                );
                self.record_agent_action("navigate", None, format!("打开 {url}"), None);
                text(value)
            }
            "snapshot" => {
                let value = self
                    .call_blocking(|reply| Command::Snapshot { reply })
                    .map_err(BloraError::Other)?;
                text(value)
            }
            "list" => {
                let value = self
                    .call_blocking(|reply| Command::List { reply })
                    .map_err(BloraError::Other)?;
                text(value)
            }
            "back" => text(
                self.call_blocking(|reply| Command::Back { reply })
                    .map_err(BloraError::Other)?,
            ),
            "forward" => text(
                self.call_blocking(|reply| Command::Forward { reply })
                    .map_err(BloraError::Other)?,
            ),
            "reload" => text(
                self.call_blocking(|reply| Command::Reload { reply })
                    .map_err(BloraError::Other)?,
            ),
            "click" | "dblclick" | "hover" => {
                let target = self
                    .resolve_tool_target(request)
                    .map_err(BloraError::Other)?;
                let (x, y, rect, descriptor) = target;
                let label = descriptor
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty())
                    .or_else(|| descriptor.get("tag").and_then(Value::as_str))
                    .unwrap_or("元素")
                    .to_owned();
                let summary = match action {
                    "hover" => format!("悬停在 “{label}”"),
                    "dblclick" => format!("双击 “{label}”"),
                    _ => format!("点击 “{label}”"),
                };
                self.emit_activity(
                    action,
                    "start",
                    Some(descriptor.clone()),
                    Some(rect.clone()),
                    Some(json!({"x": x, "y": y})),
                    summary.clone(),
                    Some(label.clone()),
                );
                let result = match action {
                    "hover" => self
                        .call_blocking(|reply| Command::Mouse {
                            params: MouseCommand {
                                kind: "move".to_owned(),
                                x,
                                y,
                                button: None,
                                buttons: None,
                                click_count: None,
                                modifiers: None,
                                delta_x: None,
                                delta_y: None,
                            },
                            reply,
                        })
                        .map_err(BloraError::Other)?,
                    "dblclick" => self
                        .call_blocking(|reply| Command::ClickAt {
                            x,
                            y,
                            click_count: 2,
                            reply,
                        })
                        .map_err(BloraError::Other)?,
                    _ => self
                        .call_blocking(|reply| Command::ClickAt {
                            x,
                            y,
                            click_count: 1,
                            reply,
                        })
                        .map_err(BloraError::Other)?,
                };
                self.emit_activity(
                    action,
                    "end",
                    Some(descriptor.clone()),
                    Some(rect),
                    Some(json!({"x": x, "y": y})),
                    format!("已完成：{summary}"),
                    Some(label),
                );
                self.record_agent_action(
                    action,
                    Some(descriptor),
                    summary,
                    Some(json!({"x": x, "y": y})),
                );
                text(result)
            }
            "type" => {
                let text_value = request.text.clone().unwrap_or_default();
                let target = self.resolve_tool_target(request).ok();
                let (x, y, rect, descriptor) = match target {
                    Some(target) => target,
                    None => (0.0, 0.0, Value::Null, Value::Null),
                };
                let label = descriptor
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty())
                    .or_else(|| descriptor.get("tag").and_then(Value::as_str))
                    .unwrap_or("当前焦点")
                    .to_owned();
                let summary = format!("在 “{label}” 输入文本");
                self.emit_activity(
                    "type",
                    "start",
                    (!descriptor.is_null()).then(|| descriptor.clone()),
                    (!rect.is_null()).then(|| rect.clone()),
                    Some(json!({"x": x, "y": y})),
                    summary.clone(),
                    Some(label.clone()),
                );
                if !descriptor.is_null() {
                    let _ = self.call_blocking(|reply| Command::ClickAt {
                        x,
                        y,
                        click_count: 1,
                        reply,
                    });
                }
                let value = self
                    .call_blocking(|reply| Command::InsertText {
                        text: text_value,
                        reply,
                    })
                    .map_err(BloraError::Other)?;
                self.emit_activity(
                    "type",
                    "end",
                    (!descriptor.is_null()).then(|| descriptor.clone()),
                    (!rect.is_null()).then(|| rect),
                    Some(json!({"x": x, "y": y})),
                    "已完成输入".to_owned(),
                    Some(label),
                );
                self.record_agent_action(
                    "type",
                    (!descriptor.is_null()).then_some(descriptor),
                    summary,
                    None,
                );
                text(value)
            }
            "press" => {
                let pressed = request.key.as_deref().unwrap_or("Enter").to_owned();
                self.call_blocking(|reply| Command::Key {
                    params: KeyCommand {
                        kind: "keydown".to_owned(),
                        key: pressed.clone(),
                        code: None,
                        text: None,
                        modifiers: None,
                        record: false,
                    },
                    reply,
                })
                .map_err(BloraError::Other)?;
                let value = self
                    .call_blocking(|reply| Command::Key {
                        params: KeyCommand {
                            kind: "keyup".to_owned(),
                            key: pressed.clone(),
                            code: None,
                            text: None,
                            modifiers: None,
                            record: false,
                        },
                        reply,
                    })
                    .map_err(BloraError::Other)?;
                self.record_agent_action("key", None, format!("按下 {pressed}"), None);
                text(value)
            }
            "scroll" => {
                let x = request.x.map(|value| value as f64).unwrap_or(640.0);
                let y = request.y.map(|value| value as f64).unwrap_or(400.0);
                let delta = request
                    .params
                    .as_ref()
                    .and_then(|params| params.get("delta_y"))
                    .and_then(Value::as_f64)
                    .unwrap_or(600.0);
                self.emit_activity(
                    "scroll",
                    "start",
                    None,
                    None,
                    Some(json!({"x": x, "y": y})),
                    "滚动页面".to_owned(),
                    Some("滚动".to_owned()),
                );
                let value = self
                    .call_blocking(|reply| Command::Scroll {
                        x,
                        y,
                        delta_y: delta,
                        reply,
                    })
                    .map_err(BloraError::Other)?;
                self.emit_activity(
                    "scroll",
                    "end",
                    None,
                    None,
                    Some(json!({"x": x, "y": y})),
                    "已滚动页面".to_owned(),
                    Some("滚动".to_owned()),
                );
                self.record_agent_action("scroll", None, "滚动页面".to_owned(), None);
                text(value)
            }
            "screenshot" => {
                let value = self
                    .call_blocking(|reply| Command::Screenshot {
                        full_page: request.full_page,
                        reply,
                    })
                    .map_err(BloraError::Other)?;
                let data = value
                    .get("data")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let bytes = STANDARD
                    .decode(data)
                    .map_err(|err| BloraError::Other(format!("screenshot decode: {err}")))?;
                Ok(BrowserOutput {
                    text: format!("screenshot {} bytes", bytes.len()),
                    image: Some(bytes),
                })
            }
            "evaluate" => {
                let expression = request.expression.clone().ok_or_else(|| {
                    BloraError::Other("browser evaluate needs expression".to_owned())
                })?;
                let value = self
                    .call_blocking(|reply| Command::Evaluate { expression, reply })
                    .map_err(BloraError::Other)?;
                text(value)
            }
            "console" | "diagnostics" | "performance" => {
                let kinds = match action {
                    "console" => Some(vec!["logs".to_owned()]),
                    "performance" => Some(vec!["performance".to_owned()]),
                    _ => request.kinds.clone(),
                };
                let value = self
                    .call_blocking(|reply| Command::Diagnostics {
                        since: request.since,
                        limit: request.limit,
                        kinds,
                        reply,
                    })
                    .map_err(BloraError::Other)?;
                text(value)
            }
            "dialog" => {
                let accept = request.accept.unwrap_or(true);
                let prompt = request.prompt_text.clone();
                let value = self
                    .call_blocking(|reply| Command::Dialog {
                        accept,
                        prompt_text: prompt,
                        reply,
                    })
                    .map_err(BloraError::Other)?;
                text(value)
            }
            "wait_for" => {
                let selector = request
                    .selector
                    .clone()
                    .or_else(|| {
                        request
                            .reference
                            .as_ref()
                            .map(|_| "[data-blora-target]".to_owned())
                    })
                    .ok_or_else(|| {
                        BloraError::Other("browser wait_for needs selector".to_owned())
                    })?;
                let timeout = Duration::from_secs(request.timeout_secs.unwrap_or(10));
                let deadline = Instant::now() + timeout;
                let expression = format!(
                    "Boolean(document.querySelector({}))",
                    serde_json::to_string(&selector).unwrap_or_else(|_| "\"body\"".to_owned())
                );
                loop {
                    let found = self
                        .call_blocking(|reply| Command::Evaluate {
                            expression: expression.clone(),
                            reply,
                        })
                        .map_err(BloraError::Other)?;
                    if found.as_str() == Some("true") {
                        return text(Value::String(format!("found {selector}")));
                    }
                    if Instant::now() >= deadline {
                        return text(Value::String(format!("timeout waiting for {selector}")));
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            "drag" => {
                let (sx, sy, srect, sdesc) = self
                    .resolve_tool_target(request)
                    .map_err(BloraError::Other)?;
                let end = request
                    .params
                    .as_ref()
                    .and_then(|params| params.get("to"))
                    .cloned()
                    .unwrap_or(Value::Null);
                let (ex, ey, erect, edesc) = if let Some(selector) =
                    end.get("selector").and_then(Value::as_str)
                {
                    let locator = json!({"selectors": [selector], "tag": "", "text": "", "attrs": {}, "path": ""});
                    let value = self
                        .call_blocking(|reply| Command::ResolveLocator { locator, reply })
                        .map_err(BloraError::Other)?;
                    rect_center(&value).map_err(BloraError::Other)?
                } else if let Some(reference) = end.get("ref").and_then(Value::as_str) {
                    let value = self
                        .call_blocking(|reply| Command::ResolveRef {
                            reference: reference.to_owned(),
                            reply,
                        })
                        .map_err(BloraError::Other)?;
                    rect_center(&value).map_err(BloraError::Other)?
                } else {
                    (
                        end.get("x").and_then(Value::as_f64).unwrap_or(sx),
                        end.get("y").and_then(Value::as_f64).unwrap_or(sy),
                        Value::Null,
                        Value::Null,
                    )
                };
                self.emit_activity(
                    "drag",
                    "start",
                    Some(sdesc.clone()),
                    Some(srect.clone()),
                    Some(json!({"x": sx, "y": sy})),
                    "拖动元素".to_owned(),
                    Some("拖动".to_owned()),
                );
                self.call_blocking(|reply| Command::Mouse {
                    params: MouseCommand {
                        kind: "move".to_owned(),
                        x: sx,
                        y: sy,
                        button: None,
                        buttons: None,
                        click_count: None,
                        modifiers: None,
                        delta_x: None,
                        delta_y: None,
                    },
                    reply,
                })
                .map_err(BloraError::Other)?;
                self.call_blocking(|reply| Command::Mouse {
                    params: MouseCommand {
                        kind: "down".to_owned(),
                        x: sx,
                        y: sy,
                        button: Some("left".to_owned()),
                        buttons: Some(1),
                        click_count: Some(1),
                        modifiers: None,
                        delta_x: None,
                        delta_y: None,
                    },
                    reply,
                })
                .map_err(BloraError::Other)?;
                for step in 1..=8 {
                    let t = step as f64 / 8.0;
                    let x = sx + (ex - sx) * t;
                    let y = sy + (ey - sy) * t;
                    self.call_blocking(|reply| Command::Mouse {
                        params: MouseCommand {
                            kind: "move".to_owned(),
                            x,
                            y,
                            button: Some("left".to_owned()),
                            buttons: Some(1),
                            click_count: None,
                            modifiers: None,
                            delta_x: None,
                            delta_y: None,
                        },
                        reply,
                    })
                    .map_err(BloraError::Other)?;
                }
                let value = self
                    .call_blocking(|reply| Command::Mouse {
                        params: MouseCommand {
                            kind: "up".to_owned(),
                            x: ex,
                            y: ey,
                            button: Some("left".to_owned()),
                            buttons: Some(0),
                            click_count: Some(1),
                            modifiers: None,
                            delta_x: None,
                            delta_y: None,
                        },
                        reply,
                    })
                    .map_err(BloraError::Other)?;
                self.emit_activity(
                    "drag",
                    "end",
                    (!edesc.is_null()).then_some(edesc),
                    (!erect.is_null()).then_some(erect),
                    Some(json!({"x": ex, "y": ey})),
                    "已完成拖动".to_owned(),
                    Some("拖动".to_owned()),
                );
                self.record_agent_action("drag", Some(sdesc), "拖动元素".to_owned(), None);
                text(value)
            }
            "set_viewport" => {
                let viewport = Viewport {
                    width: request.width.unwrap_or(1280),
                    height: request.height.unwrap_or(800),
                    device_scale: 1.0,
                    mobile: false,
                };
                text(
                    self.call_blocking(|reply| Command::Viewport { viewport, reply })
                        .map_err(BloraError::Other)?,
                )
            }
            "point" => {
                let target = self.resolve_tool_target(request).ok();
                let (coords, rect, descriptor) = match target {
                    Some((x, y, rect, descriptor)) => {
                        (Some(json!({"x": x, "y": y})), Some(rect), Some(descriptor))
                    }
                    None => (None, None, None),
                };
                let label = request.label.clone().unwrap_or_else(|| "这里".to_owned());
                self.emit_activity(
                    "point",
                    "start",
                    descriptor.clone(),
                    rect,
                    coords,
                    format!("指向 {label}"),
                    Some(label.clone()),
                );
                self.emit_activity(
                    "point",
                    "end",
                    descriptor.clone(),
                    None,
                    None,
                    format!("指向 {label}"),
                    Some(label.clone()),
                );
                self.record_agent_action("point", descriptor, format!("指向 {label}"), None);
                text(Value::String(format!("pointed at {label}")))
            }
            "tab" => {
                let params = request.params.clone().unwrap_or_else(|| json!({}));
                let op = params.get("op").and_then(Value::as_str).unwrap_or("list");
                let value = match op {
                    "new" => {
                        let url = params.get("url").and_then(Value::as_str).map(str::to_owned);
                        self.call_blocking(|reply| Command::TabNew {
                            url,
                            allow_private: false,
                            reply,
                        })
                    }
                    "switch" => {
                        let tab_id = params
                            .get("tab_id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        self.call_blocking(|reply| Command::TabSwitch { tab_id, reply })
                    }
                    "close" => {
                        let tab_id = params
                            .get("tab_id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        self.call_blocking(|reply| Command::TabClose { tab_id, reply })
                    }
                    _ => self.call_blocking(|reply| Command::TabList { reply }),
                }
                .map_err(BloraError::Other)?;
                self.record_agent_action("tab", None, format!("标签页 {op}"), Some(value.clone()));
                text(value)
            }
            "edits" => {
                let value = self
                    .call_blocking(|reply| Command::ListEdits { reply })
                    .map_err(BloraError::Other)?;
                text(value)
            }
            "ack_edits" => {
                let ids = request.ids.clone().unwrap_or_default();
                let status = request
                    .status
                    .clone()
                    .unwrap_or_else(|| "applied".to_owned());
                let note = request.note.clone();
                let value = self
                    .call_blocking(|reply| Command::AckOps {
                        ids,
                        status,
                        note,
                        reply,
                    })
                    .map_err(BloraError::Other)?;
                text(value)
            }
            "edit" => {
                let raw = request
                    .op
                    .clone()
                    .ok_or_else(|| BloraError::Other("browser edit needs op".to_owned()))?;
                let mut op: VisualOp = serde_json::from_value(raw)
                    .map_err(|err| BloraError::Other(format!("invalid visual op: {err}")))?;
                op.actor = "agent".to_owned();
                let value = self
                    .call_blocking(|reply| Command::ApplyOp { op, reply })
                    .map_err(BloraError::Other)?;
                text(value)
            }
            "trace" => {
                let value = self
                    .call_blocking(|reply| Command::Trace {
                        since: request.since,
                        limit: request.limit,
                        kinds: request.kinds.clone(),
                        reply,
                    })
                    .map_err(BloraError::Other)?;
                text(value)
            }
            "select" => text(Value::String(
                "use snapshot refs and click to select an option".to_owned(),
            )),
            "cdp" => Err(BloraError::Policy(
                "raw CDP commands are not exposed to agents".to_owned(),
            )),
            "close" => {
                let value = self
                    .call_blocking(|reply| Command::Close { reply })
                    .map_err(BloraError::Other)?;
                text(value)
            }
            other => Err(BloraError::Other(format!(
                "unknown browser action: {other}"
            ))),
        }
    }

    fn resolve_tool_target(
        &self,
        request: &BrowserRequest,
    ) -> std::result::Result<(f64, f64, Value, Value), String> {
        if let Some(reference) = &request.reference {
            let value = self.call_blocking(|reply| Command::ResolveRef {
                reference: reference.clone(),
                reply,
            })?;
            return rect_center(&value);
        }
        if let Some(selector) = &request.selector {
            let locator = json!({
                "selectors": [selector],
                "tag": "",
                "text": "",
                "attrs": {},
                "path": ""
            });
            let value = self.call_blocking(|reply| Command::ResolveLocator { locator, reply })?;
            return rect_center(&value);
        }
        if let (Some(x), Some(y)) = (request.x, request.y) {
            return Ok((
                x as f64,
                y as f64,
                json!({"x": x, "y": y, "width": 0, "height": 0}),
                Value::Null,
            ));
        }
        Err("browser action needs ref, selector, or x/y".to_owned())
    }
}

fn rect_center(value: &Value) -> std::result::Result<(f64, f64, Value, Value), String> {
    let rect = value.get("rect").cloned().unwrap_or(Value::Null);
    if rect.is_null() {
        return Err("target not found or stale; take a new snapshot".to_owned());
    }
    let x = rect.get("x").and_then(Value::as_f64).unwrap_or(0.0);
    let y = rect.get("y").and_then(Value::as_f64).unwrap_or(0.0);
    let width = rect.get("width").and_then(Value::as_f64).unwrap_or(0.0);
    let height = rect.get("height").and_then(Value::as_f64).unwrap_or(0.0);
    let descriptor = value.get("descriptor").cloned().unwrap_or(Value::Null);
    Ok((x + width / 2.0, y + height / 2.0, rect, descriptor))
}

#[derive(Clone, Debug)]
pub struct MouseCommand {
    pub kind: String,
    pub x: f64,
    pub y: f64,
    pub button: Option<String>,
    pub buttons: Option<i64>,
    pub click_count: Option<i64>,
    pub modifiers: Option<i64>,
    pub delta_x: Option<f64>,
    pub delta_y: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct KeyCommand {
    pub kind: String,
    pub key: String,
    pub code: Option<String>,
    pub text: Option<String>,
    pub modifiers: Option<i64>,
    pub record: bool,
}

enum Command {
    Open {
        url: String,
        allow_private: bool,
        reply: Reply,
    },
    Navigate {
        url: String,
        allow_private: bool,
        reply: Reply,
    },
    Back {
        reply: Reply,
    },
    Forward {
        reply: Reply,
    },
    Reload {
        reply: Reply,
    },
    List {
        reply: Reply,
    },
    Snapshot {
        reply: Reply,
    },
    Screenshot {
        full_page: bool,
        reply: Reply,
    },
    Evaluate {
        expression: String,
        reply: Reply,
    },
    Viewport {
        viewport: Viewport,
        reply: Reply,
    },
    Mouse {
        params: MouseCommand,
        reply: Reply,
    },
    Key {
        params: KeyCommand,
        reply: Reply,
    },
    ClickAt {
        x: f64,
        y: f64,
        click_count: i64,
        reply: Reply,
    },
    InsertText {
        text: String,
        reply: Reply,
    },
    Scroll {
        x: f64,
        y: f64,
        delta_y: f64,
        reply: Reply,
    },
    Probe {
        x: f64,
        y: f64,
        record: bool,
        reply: Reply,
    },
    ResolveRef {
        reference: String,
        reply: Reply,
    },
    ResolveLocator {
        locator: Value,
        reply: Reply,
    },
    ApplyOp {
        op: VisualOp,
        reply: Reply,
    },
    Undo {
        op_id: String,
        reply: Reply,
    },
    Redo {
        op_id: String,
        reply: Reply,
    },
    Reapply {
        reply: Reply,
    },
    TabNew {
        url: Option<String>,
        allow_private: bool,
        reply: Reply,
    },
    TabSwitch {
        tab_id: String,
        reply: Reply,
    },
    TabClose {
        tab_id: String,
        reply: Reply,
    },
    TabList {
        reply: Reply,
    },
    AckOps {
        ids: Vec<String>,
        status: String,
        note: Option<String>,
        reply: Reply,
    },
    ListEdits {
        reply: Reply,
    },
    Trace {
        since: Option<u64>,
        limit: Option<u64>,
        kinds: Option<Vec<String>>,
        reply: Reply,
    },
    Diagnostics {
        since: Option<u64>,
        limit: Option<u64>,
        kinds: Option<Vec<String>>,
        reply: Reply,
    },
    ClearTrace {
        reply: Reply,
    },
    SetRecording {
        recording: bool,
        reply: Reply,
    },
    Bundle {
        op_ids: Vec<String>,
        instruction: String,
        reply: Reply,
    },
    Dialog {
        accept: bool,
        prompt_text: Option<String>,
        reply: Reply,
    },
    RecordAction {
        kind: String,
        actor: String,
        target: Option<Value>,
        summary: String,
        data: Option<Value>,
        reply: Reply,
    },
    Takeover {
        reply: Reply,
    },
    Close {
        reply: Reply,
    },
}

struct PendingType {
    target: Value,
    text: String,
    redacted: bool,
    last: Instant,
}

struct PendingScroll {
    delta: f64,
    x: f64,
    y: f64,
    last: Instant,
}

struct Actor {
    session_id: String,
    workspace: PathBuf,
    shared: Arc<Mutex<SessionShared>>,
    events: broadcast::Sender<BrowserEvent>,
    rx: std::sync::mpsc::Receiver<Command>,
    browser: Option<CdpBrowser>,
    agent_busy: Arc<AtomicBool>,
    preempt: Arc<AtomicBool>,
    last_click: Option<(f64, f64, i64)>,
    pending_type: Option<PendingType>,
    pending_scroll: Option<PendingScroll>,
    redo_stack: Vec<VisualOp>,
    last_active: Instant,
}

impl Actor {
    fn new(
        session_id: String,
        workspace: PathBuf,
        shared: Arc<Mutex<SessionShared>>,
        events: broadcast::Sender<BrowserEvent>,
        rx: std::sync::mpsc::Receiver<Command>,
        agent_busy: Arc<AtomicBool>,
        preempt: Arc<AtomicBool>,
    ) -> Self {
        Self {
            session_id,
            workspace,
            shared,
            events,
            rx,
            browser: None,
            agent_busy,
            preempt,
            last_click: None,
            pending_type: None,
            pending_scroll: None,
            redo_stack: Vec::new(),
            last_active: Instant::now(),
        }
    }

    fn run(&mut self) {
        loop {
            match self.rx.recv_timeout(Duration::from_millis(12)) {
                Ok(command) => {
                    self.last_active = Instant::now();
                    self.handle(command);
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if let Some(browser) = self.browser.as_mut() {
                browser.pump_events();
            }
            self.flush_pending_if_idle();
            if self.browser.is_some() && self.last_active.elapsed() > Duration::from_secs(15 * 60) {
                if let Some(mut browser) = self.browser.take() {
                    browser.shutdown();
                }
                self.set_status("idle");
            }
        }
        if let Some(mut browser) = self.browser.take() {
            browser.shutdown();
        }
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::Open {
                url,
                allow_private,
                reply,
            } => {
                let result = self.navigate_url(&url, allow_private);
                self.reply(reply, result);
            }
            Command::Navigate {
                url,
                allow_private,
                reply,
            } => {
                let result = self.navigate_url(&url, allow_private);
                self.reply(reply, result);
            }
            Command::Back { reply } => {
                let result = self
                    .with_browser(|browser| browser.back())
                    .map(Value::String);
                if result.is_ok() {
                    self.after_navigation();
                }
                self.reply(reply, result);
            }
            Command::Forward { reply } => {
                let result = self
                    .with_browser(|browser| browser.forward())
                    .map(Value::String);
                if result.is_ok() {
                    self.after_navigation();
                }
                self.reply(reply, result);
            }
            Command::Reload { reply } => {
                let result = self
                    .with_browser(|browser| browser.reload())
                    .map(Value::String);
                if result.is_ok() {
                    self.after_navigation();
                }
                self.reply(reply, result);
            }
            Command::List { reply } => {
                let result = self
                    .with_browser(|browser| browser.page_info())
                    .map(Value::String);
                self.reply(reply, result);
            }
            Command::Snapshot { reply } => {
                let result = self
                    .with_browser(|browser| browser.snapshot_text())
                    .map(Value::String);
                self.reply(reply, result);
            }
            Command::Screenshot { full_page, reply } => {
                let result = self.with_browser(|browser| browser.screenshot(full_page));
                let result = result
                    .map(|bytes| json!({"data": STANDARD.encode(&bytes), "bytes": bytes.len()}));
                self.reply(reply, result);
            }
            Command::Evaluate { expression, reply } => {
                let result = self
                    .with_browser(|browser| browser.evaluate_main(&expression))
                    .map(Value::String);
                self.reply(reply, result);
            }
            Command::Viewport { viewport, reply } => {
                let result = self
                    .with_browser(|browser| browser.set_viewport(viewport))
                    .map(|()| json!({"ok": true}));
                self.reply(reply, result);
            }
            Command::Mouse { params, reply } => {
                self.flush_pending_before_non_type();
                let result = self.with_browser(|browser| {
                    browser.mouse(
                        &params.kind,
                        params.x,
                        params.y,
                        params.button.as_deref(),
                        params.buttons,
                        params.click_count,
                        params.modifiers,
                        params.delta_x,
                        params.delta_y,
                    )
                });
                if result.is_ok() {
                    match params.kind.as_str() {
                        "down" => {
                            self.last_click =
                                Some((params.x, params.y, params.click_count.unwrap_or(1)));
                        }
                        "up" => {
                            if let Some((x, y, click_count)) = self.last_click.take() {
                                self.record_click(x, y, click_count, params.button.as_deref());
                            }
                        }
                        "wheel" => {
                            self.record_scroll(
                                params.delta_x.unwrap_or(0.0),
                                params.delta_y.unwrap_or(0.0),
                                params.x,
                                params.y,
                            );
                        }
                        _ => {}
                    }
                }
                self.reply(reply, result.map(|()| json!({"ok": true})));
            }
            Command::Key { params, reply } => {
                let result = self.with_browser(|browser| {
                    browser.key(
                        &params.kind,
                        &params.key,
                        params.code.as_deref(),
                        params.text.as_deref(),
                        params.modifiers,
                    )
                });
                if result.is_ok() && params.record {
                    self.record_key(&params);
                }
                self.reply(reply, result.map(|()| json!({"ok": true})));
            }
            Command::ClickAt {
                x,
                y,
                click_count,
                reply,
            } => {
                let result = self
                    .with_browser(|browser| browser.click_at(x, y, click_count))
                    .map(|()| json!({"ok": true}));
                self.reply(reply, result);
            }
            Command::InsertText { text, reply } => {
                let result = self
                    .with_browser(|browser| browser.insert_text(&text))
                    .map(|()| json!({"ok": true}));
                self.reply(reply, result);
            }
            Command::Scroll {
                x,
                y,
                delta_y,
                reply,
            } => {
                let result = self
                    .with_browser(|browser| browser.scroll(x, y, delta_y))
                    .map(|()| json!({"ok": true}));
                self.reply(reply, result);
            }
            Command::Probe {
                x,
                y,
                record,
                reply,
            } => {
                let mut result = self.with_browser(|browser| browser.probe(x, y));
                if let Ok(value) = result.as_mut() {
                    if let Some(locator) = value.get("locator").cloned() {
                        if let Ok(hint) = self.with_browser(|browser| browser.source_hint(&locator))
                        {
                            if !hint.is_null() {
                                value["source_hint"] = hint;
                            }
                        }
                    }
                }
                if let Ok(value) = &result {
                    if record && !value.is_null() {
                        let descriptor = value.clone();
                        let name = descriptor.get("name").and_then(Value::as_str).unwrap_or("");
                        let tag = descriptor
                            .get("tag")
                            .and_then(Value::as_str)
                            .unwrap_or("元素");
                        let summary = if name.is_empty() {
                            format!("选择 {tag}")
                        } else {
                            format!("选择 “{name}”")
                        };
                        self.record_human("select", Some(descriptor), summary, None);
                    }
                }
                self.reply(reply, result);
            }
            Command::ResolveRef { reference, reply } => {
                let result = self.with_browser(|browser| browser.resolve_ref(&reference));
                let result = result.map(|value| value.unwrap_or(Value::Null));
                self.reply(reply, result);
            }
            Command::ResolveLocator { locator, reply } => {
                let result = self.with_browser(|browser| browser.resolve_locator(&locator));
                let result = result.map(|value| value.unwrap_or(Value::Null));
                self.reply(reply, result);
            }
            Command::ApplyOp { op, reply } => {
                self.flush_pending_before_non_type();
                let result = self.apply_op(op);
                self.reply(reply, result);
            }
            Command::Undo { op_id, reply } => {
                let result = self.undo_op(&op_id);
                self.reply(reply, result);
            }
            Command::Redo { op_id, reply } => {
                let result = self.redo_op(&op_id);
                self.reply(reply, result);
            }
            Command::Reapply { reply } => {
                let result = self.reapply_edits();
                self.reply(reply, result);
            }
            Command::TabNew {
                url,
                allow_private,
                reply,
            } => {
                let result = self.tab_new(url, allow_private);
                self.reply(reply, result);
            }
            Command::TabSwitch { tab_id, reply } => {
                let result = self
                    .with_browser(|browser| browser.switch_tab(&tab_id))
                    .map_err(|error| error);
                self.reply(reply, result);
            }
            Command::TabClose { tab_id, reply } => {
                let result = self
                    .with_browser(|browser| browser.close_tab(&tab_id))
                    .map_err(|error| error);
                self.reply(reply, result);
            }
            Command::TabList { reply } => {
                let result = self
                    .with_browser(|browser| Ok(Value::Array(browser.tabs_value())))
                    .map_err(|error| error);
                self.reply(reply, result);
            }
            Command::AckOps {
                ids,
                status,
                note,
                reply,
            } => {
                let result = self.ack_ops(&ids, &status, note.as_deref());
                self.reply(reply, result);
            }
            Command::ListEdits { reply } => {
                let result = self.list_edits();
                self.reply(reply, result);
            }
            Command::Trace {
                since,
                limit,
                kinds,
                reply,
            } => {
                let result = self.query_trace(since, limit, kinds);
                self.reply(reply, result);
            }
            Command::Diagnostics {
                since,
                limit,
                kinds,
                reply,
            } => {
                let result = self
                    .with_browser(|browser| {
                        browser.diagnostics_value(since, limit, kinds.as_deref())
                    })
                    .map_err(|error| error);
                self.reply(reply, result);
            }
            Command::ClearTrace { reply } => {
                {
                    let mut shared = self
                        .shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    shared.journal.trace.clear();
                }
                self.broadcast_edits();
                self.persist();
                self.reply(reply, Ok(json!({"ok": true})));
            }
            Command::SetRecording { recording, reply } => {
                {
                    let mut shared = self
                        .shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    shared.trace_recording = recording;
                }
                self.reply(reply, Ok(json!({"recording": recording})));
            }
            Command::Bundle {
                op_ids,
                instruction,
                reply,
            } => {
                let result = self.create_bundle(&op_ids, &instruction);
                self.reply(reply, result);
            }
            Command::Dialog {
                accept,
                prompt_text,
                reply,
            } => {
                let result = self
                    .with_browser(|browser| browser.handle_dialog(accept, prompt_text.as_deref()))
                    .map(|()| json!({"ok": true}));
                self.reply(reply, result);
            }
            Command::RecordAction {
                kind,
                actor,
                target,
                summary,
                data,
                reply,
            } => {
                let action = self.record_trace(&kind, &actor, target, summary, data);
                self.reply(
                    reply,
                    Ok(serde_json::to_value(action).unwrap_or(Value::Null)),
                );
            }
            Command::Takeover { reply } => {
                self.agent_busy.store(false, Ordering::SeqCst);
                self.preempt.store(true, Ordering::SeqCst);
                if let Ok(mut shared) = self.shared.lock() {
                    shared.state.agent_busy = false;
                    let _ = self.events.send(BrowserEvent::State {
                        state: shared.state.clone(),
                    });
                }
                self.reply(reply, Ok(json!({"ok": true})));
            }
            Command::Close { reply } => {
                if let Some(mut browser) = self.browser.take() {
                    browser.shutdown();
                }
                self.set_status("closed");
                self.reply(reply, Ok(json!({"ok": true})));
            }
        }
    }

    fn with_browser<T>(
        &mut self,
        action: impl FnOnce(&mut CdpBrowser) -> Result<T>,
    ) -> std::result::Result<T, String> {
        if self.browser.is_none() {
            self.set_status("starting");
            match CdpBrowser::launch(
                &self.session_id,
                &self.workspace,
                self.shared.clone(),
                self.events.clone(),
            ) {
                Ok(mut browser) => {
                    let last_url = self
                        .shared
                        .lock()
                        .map(|shared| shared.state.url.clone())
                        .unwrap_or_default();
                    let restore = !last_url.is_empty() && last_url != "about:blank";
                    if restore {
                        let _ = browser.navigate(&last_url);
                    }
                    self.browser = Some(browser);
                    if restore {
                        self.after_navigation();
                    }
                }
                Err(error) => {
                    self.set_status("crashed");
                    let _ = self.events.send(BrowserEvent::Error {
                        code: "launch_failed".to_owned(),
                        message: error.to_string(),
                    });
                    return Err(error.to_string());
                }
            }
        }
        let browser = self.browser.as_mut().expect("browser initialized");
        match action(browser) {
            Ok(value) => Ok(value),
            Err(error) => {
                let message = error.to_string();
                if message.contains("connection closed") {
                    if let Some(mut browser) = self.browser.take() {
                        browser.shutdown();
                    }
                    self.set_status("crashed");
                }
                Err(message)
            }
        }
    }

    fn set_status(&self, status: &str) {
        if let Ok(mut shared) = self.shared.lock() {
            shared.state.status = status.to_owned();
            let _ = self.events.send(BrowserEvent::State {
                state: shared.state.clone(),
            });
        }
    }

    fn navigate_url(
        &mut self,
        url: &str,
        allow_private: bool,
    ) -> std::result::Result<Value, String> {
        self.flush_pending_before_non_type();
        let allowed = self
            .shared
            .lock()
            .map(|shared| shared.allowed_private_origins.clone())
            .unwrap_or_default();
        let parsed = validate_url_with_policy(url, allow_private, &allowed)
            .map_err(|error| error.to_string())?;
        if allow_private && private_host(parsed.host_str().unwrap_or_default()) {
            if let Ok(mut shared) = self.shared.lock() {
                let origin = crate::policy::origin(&parsed);
                if !shared.allowed_private_origins.contains(&origin) {
                    shared.allowed_private_origins.push(origin);
                }
            }
        }
        let normalized = parsed.to_string();
        self.set_status("navigating");
        let result = self.with_browser(|browser| browser.navigate(&normalized));
        if result.is_err() {
            self.set_status("ready");
            return result.map(|info| json!({"info": info, "url": normalized}));
        }
        let info = result?;
        let summary = format!("打开 {normalized}");
        self.record_human("navigate", None, summary, Some(json!({"url": normalized})));
        self.after_navigation();
        Ok(json!({"info": info, "url": normalized}))
    }

    fn after_navigation(&mut self) {
        let pending: Vec<Value> = {
            let shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let page_key = page_key_of(&shared.state.url);
            shared
                .journal
                .pending_ops()
                .into_iter()
                .filter(|op| op.page_key.is_empty() || op.page_key == page_key)
                .filter_map(|op| serde_json::to_value(&op).ok())
                .collect()
        };
        if pending.is_empty() {
            return;
        }
        if let Some(browser) = self.browser.as_mut() {
            if let Ok(value) = browser.hydrate(&pending) {
                if let Some(results) = value.as_array() {
                    let stale: Vec<String> = results
                        .iter()
                        .filter(|item| {
                            item.get("stale").and_then(Value::as_bool) == Some(true)
                                || item.get("ok").and_then(Value::as_bool) == Some(false)
                        })
                        .filter_map(|item| {
                            item.get("id").and_then(Value::as_str).map(str::to_owned)
                        })
                        .collect();
                    let reconciled: Vec<String> = results
                        .iter()
                        .filter(|item| {
                            item.get("reconciled").and_then(Value::as_bool) == Some(true)
                        })
                        .filter_map(|item| {
                            item.get("id").and_then(Value::as_str).map(str::to_owned)
                        })
                        .collect();
                    if !stale.is_empty() || !reconciled.is_empty() {
                        if let Ok(mut shared) = self.shared.lock() {
                            for op in &mut shared.journal.ops {
                                if stale.contains(&op.id) {
                                    op.status = "stale".to_owned();
                                } else if reconciled.contains(&op.id) {
                                    op.status = "applied".to_owned();
                                }
                            }
                        }
                    }
                }
            }
        }
        self.broadcast_edits();
        self.persist();
    }

    fn apply_op(&mut self, mut op: VisualOp) -> std::result::Result<Value, String> {
        if op.id.trim().is_empty() {
            op.id = new_id("op");
        }
        if op.actor.trim().is_empty() {
            op.actor = "human".to_owned();
        }
        if op.page_key.is_empty() {
            let url = self
                .shared
                .lock()
                .map(|shared| shared.state.url.clone())
                .unwrap_or_default();
            op.page_key = page_key_of(&url);
        }
        {
            let mut shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if shared.journal.find_op(&op.id).is_none() {
                op = shared.journal.add_op(op);
            } else if let Some(existing) = shared.journal.find_op_mut(&op.id) {
                existing.status = "draft".to_owned();
                op = existing.clone();
            }
        }
        let op_json = serde_json::to_value(&op).map_err(|error| error.to_string())?;
        let result = self.with_browser(|browser| browser.apply_op(&op_json));
        match result {
            Ok(value) => {
                if value.get("ok").and_then(Value::as_bool) != Some(true) {
                    let mut shared = self
                        .shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(existing) = shared.journal.find_op_mut(&op.id) {
                        existing.status = "stale".to_owned();
                        existing.note = value
                            .get("error")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        op = existing.clone();
                    }
                    drop(shared);
                    self.broadcast_edits();
                    self.persist();
                    return Ok(json!({"op": op, "stale": true, "error": value.get("error")}));
                }
                if value.get("skipped").and_then(Value::as_bool) == Some(true) {
                    self.broadcast_edits();
                    return Ok(json!({"op": op, "skipped": true}));
                }
                let mut shared = self
                    .shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(existing) = shared.journal.find_op_mut(&op.id) {
                    if !value.get("before").is_none() && existing.before.is_null() {
                        existing.before = value.get("before").cloned().unwrap_or(Value::Null);
                    }
                    if let Some(after) = value.get("after") {
                        if !after.is_null() && existing.after.is_null() {
                            existing.after = after.clone();
                        }
                    }
                    op = existing.clone();
                }
                drop(shared);
                let summary = describe_op(&op);
                self.record_trace(
                    "edit",
                    &op.actor,
                    Some(json!({"locator": op.target, "op_id": op.id})),
                    summary,
                    Some(json!({"op_id": op.id, "kind": op.kind})),
                );
                self.broadcast_edits();
                self.persist();
                Ok(json!({"op": op}))
            }
            Err(error) => Err(error),
        }
    }

    fn tab_new(
        &mut self,
        url: Option<String>,
        allow_private: bool,
    ) -> std::result::Result<Value, String> {
        let normalized = match url {
            Some(raw) if !raw.trim().is_empty() => {
                let allowed = self
                    .shared
                    .lock()
                    .map(|shared| shared.allowed_private_origins.clone())
                    .unwrap_or_default();
                let parsed = validate_url_with_policy(&raw, allow_private, &allowed)
                    .map_err(|error| error.to_string())?;
                if allow_private && private_host(parsed.host_str().unwrap_or_default()) {
                    if let Ok(mut shared) = self.shared.lock() {
                        let origin = crate::policy::origin(&parsed);
                        if !shared.allowed_private_origins.contains(&origin) {
                            shared.allowed_private_origins.push(origin);
                        }
                    }
                }
                Some(parsed.to_string())
            }
            _ => None,
        };
        self.with_browser(|browser| browser.new_tab(normalized.as_deref()))
            .map_err(|error| error)
    }

    fn reapply_edits(&mut self) -> std::result::Result<Value, String> {
        let ops: Vec<VisualOp> = {
            let shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            shared
                .journal
                .ops
                .iter()
                .filter(|op| !matches!(op.status.as_str(), "applied" | "rejected" | "reverted"))
                .cloned()
                .collect()
        };
        let mut applied = 0;
        let mut skipped = 0;
        let mut stale = 0;
        for op in ops {
            let Ok(op_json) = serde_json::to_value(&op) else {
                continue;
            };
            match self.with_browser(|browser| browser.apply_op(&op_json)) {
                Ok(value) if value.get("skipped").and_then(Value::as_bool) == Some(true) => {
                    skipped += 1;
                }
                Ok(value) if value.get("ok").and_then(Value::as_bool) == Some(true) => {
                    applied += 1;
                }
                _ => {
                    stale += 1;
                    if let Ok(mut shared) = self.shared.lock() {
                        if let Some(existing) = shared.journal.find_op_mut(&op.id) {
                            existing.status = "stale".to_owned();
                        }
                    }
                }
            }
        }
        self.broadcast_edits();
        self.persist();
        Ok(json!({"applied": applied, "skipped": skipped, "stale": stale}))
    }

    fn undo_op(&mut self, op_id: &str) -> std::result::Result<Value, String> {
        let op = {
            let shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            shared.journal.find_op(op_id).cloned()
        };
        let Some(mut op) = op else {
            return Err("edit not found".to_owned());
        };
        if op.status == "reverted" {
            return Ok(json!({"op": op}));
        }
        let op_json = serde_json::to_value(&op).map_err(|error| error.to_string())?;
        let result = self.with_browser(|browser| {
            if matches!(op.status.as_str(), "applied" | "sent") {
                browser.clear_op(&op_json)
            } else {
                browser.revert_op(&op_json)
            }
        });
        result?;
        op.status = "reverted".to_owned();
        {
            let mut shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(existing) = shared.journal.find_op_mut(op_id) {
                existing.status = "reverted".to_owned();
            }
        }
        self.redo_stack.push(op.clone());
        self.broadcast_edits();
        self.persist();
        Ok(json!({"op": op}))
    }

    fn redo_op(&mut self, op_id: &str) -> std::result::Result<Value, String> {
        let index = self
            .redo_stack
            .iter()
            .position(|op| op.id == op_id)
            .or_else(|| self.redo_stack.len().checked_sub(1));
        let Some(index) = index else {
            return Err("nothing to redo".to_owned());
        };
        let mut op = self.redo_stack.remove(index);
        op.status = "draft".to_owned();
        let op_json = serde_json::to_value(&op).map_err(|error| error.to_string())?;
        self.with_browser(|browser| browser.apply_op(&op_json))?;
        {
            let mut shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(existing) = shared.journal.find_op_mut(&op.id) {
                existing.status = "draft".to_owned();
            }
        }
        self.broadcast_edits();
        self.persist();
        Ok(json!({"op": op}))
    }

    fn ack_ops(
        &mut self,
        ids: &[String],
        status: &str,
        note: Option<&str>,
    ) -> std::result::Result<Value, String> {
        let target_status = match status {
            "applied" | "rejected" => status,
            other => return Err(format!("invalid ack status: {other}")),
        };
        let ops: Vec<VisualOp> = {
            let shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            shared
                .journal
                .ops
                .iter()
                .filter(|op| ids.is_empty() || ids.iter().any(|id| id == &op.id))
                .filter(|op| !matches!(op.status.as_str(), "applied" | "rejected" | "reverted"))
                .cloned()
                .collect()
        };
        if target_status == "applied" {
            for op in &ops {
                if let Ok(op_json) = serde_json::to_value(op) {
                    let _ = self.with_browser(|browser| browser.clear_op(&op_json));
                }
            }
        }
        let changed = {
            let mut shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            shared.journal.mark_ops(ids, target_status, note)
        };
        self.broadcast_edits();
        self.persist();
        Ok(json!({"updated": changed.len(), "ops": changed}))
    }

    fn list_edits(&self) -> std::result::Result<Value, String> {
        let shared = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pending = shared.journal.pending_ops();
        let sent = shared.journal.sent_ops();
        Ok(json!({
            "pending": pending,
            "sent": sent,
            "all": shared.journal.ops,
            "trace": shared.journal.trace,
            "bundles": shared.journal.bundles,
        }))
    }

    fn query_trace(
        &self,
        since: Option<u64>,
        limit: Option<u64>,
        kinds: Option<Vec<String>>,
    ) -> std::result::Result<Value, String> {
        let shared = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut items: Vec<HumanAction> = shared
            .journal
            .trace
            .iter()
            .filter(|action| since.is_none_or(|since| action.seq > since))
            .filter(|action| {
                kinds.as_ref().is_none_or(|kinds| {
                    kinds.is_empty() || kinds.iter().any(|kind| kind == &action.kind)
                })
            })
            .cloned()
            .collect();
        if let Some(limit) = limit {
            let limit = limit as usize;
            if items.len() > limit {
                items = items.split_off(items.len() - limit);
            }
        }
        Ok(json!({"trace": items, "recording": shared.trace_recording}))
    }

    fn create_bundle(
        &mut self,
        op_ids: &[String],
        instruction: &str,
    ) -> std::result::Result<Value, String> {
        let bundle_id = new_id("bundle");
        let (bundle, text) = {
            let mut shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let selected: Vec<VisualOp> = shared
                .journal
                .ops
                .iter()
                .filter(|op| {
                    if op_ids.is_empty() {
                        op.status == "draft"
                    } else {
                        op_ids.iter().any(|id| id == &op.id)
                            && matches!(op.status.as_str(), "draft" | "sent")
                    }
                })
                .cloned()
                .collect();
            if selected.is_empty() {
                return Err("no edits to send".to_owned());
            }
            for op in &selected {
                if let Some(existing) = shared.journal.find_op_mut(&op.id) {
                    existing.status = "sent".to_owned();
                }
            }
            let ops: Vec<VisualOp> = shared
                .journal
                .ops
                .iter()
                .filter(|op| selected.iter().any(|item| item.id == op.id))
                .cloned()
                .collect();
            let trace: Vec<HumanAction> = shared
                .journal
                .trace
                .iter()
                .rev()
                .take(30)
                .cloned()
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let dir = self
                .workspace
                .join(".blora")
                .join("browser")
                .join("edits")
                .join(&self.session_id);
            let _ = std::fs::create_dir_all(&dir);
            let path = dir.join(format!("{bundle_id}.json"));
            let bundle = Bundle {
                id: bundle_id.clone(),
                session_id: self.session_id.clone(),
                created_at: now_ms(),
                page_key: page_key_of(&shared.state.url),
                url: shared.state.url.clone(),
                title: shared.state.title.clone(),
                viewport: shared.state.viewport.clone(),
                instruction: instruction.to_owned(),
                ops,
                trace,
                path: path.to_string_lossy().into_owned(),
            };
            shared.journal.bundles.push(bundle.clone());
            let text = bundle_text(&bundle);
            (bundle, text)
        };
        if let Ok(json) = serde_json::to_string_pretty(&bundle) {
            let _ = std::fs::write(&bundle.path, json);
        }
        self.broadcast_edits();
        self.persist();
        Ok(json!({"bundle": bundle, "text": text}))
    }

    fn record_click(&mut self, x: f64, y: f64, click_count: i64, button: Option<&str>) {
        let descriptor = self
            .with_browser(|browser| browser.probe(x, y))
            .ok()
            .and_then(|value| if value.is_null() { None } else { Some(value) });
        let Some(descriptor) = descriptor else {
            return;
        };
        let name = descriptor.get("name").and_then(Value::as_str).unwrap_or("");
        let tag = descriptor
            .get("tag")
            .and_then(Value::as_str)
            .unwrap_or("元素");
        let label = if name.is_empty() { tag } else { name };
        let kind = if click_count >= 2 {
            "dblclick"
        } else {
            "click"
        };
        let button = button.unwrap_or("left");
        let summary = match kind {
            "dblclick" => format!("双击 “{label}”"),
            _ if button == "right" => format!("右键点击 “{label}”"),
            _ => format!("点击 “{label}”"),
        };
        self.record_human(
            kind,
            Some(descriptor),
            summary,
            Some(json!({"x": x, "y": y, "button": button})),
        );
    }

    fn record_scroll(&mut self, delta_x: f64, delta_y: f64, x: f64, y: f64) {
        let recording = self
            .shared
            .lock()
            .map(|shared| shared.trace_recording)
            .unwrap_or(false);
        if !recording {
            return;
        }
        if let Some(pending) = self.pending_scroll.as_mut() {
            pending.delta += delta_y;
            pending.x = x;
            pending.y = y;
            pending.last = Instant::now();
            return;
        }
        self.pending_scroll = Some(PendingScroll {
            delta: delta_y,
            x,
            y,
            last: Instant::now(),
        });
        let _ = delta_x;
    }

    fn record_key(&mut self, params: &KeyCommand) {
        let recording = self
            .shared
            .lock()
            .map(|shared| shared.trace_recording)
            .unwrap_or(false);
        if !recording {
            return;
        }
        let text = params
            .text
            .clone()
            .or_else(|| (params.key.chars().count() == 1).then(|| params.key.clone()));
        if params.kind == "insert_text" || params.kind == "composition" {
            let text = params.text.clone().unwrap_or_else(|| params.key.clone());
            if text.is_empty() {
                return;
            }
            let descriptor = self
                .with_browser(|browser| browser.active_descriptor())
                .ok()
                .filter(|value| !value.is_null());
            let redacted = descriptor
                .as_ref()
                .and_then(|value| value.get("inputType"))
                .and_then(Value::as_str)
                == Some("password");
            if let Some(pending) = self.pending_type.as_mut() {
                pending.text.push_str(&text);
                pending.last = Instant::now();
                pending.redacted = pending.redacted || redacted;
                return;
            }
            if let Some(descriptor) = descriptor {
                self.pending_type = Some(PendingType {
                    target: descriptor,
                    text,
                    redacted,
                    last: Instant::now(),
                });
            }
            return;
        }
        if let Some(text) = text {
            if params.kind == "keydown" {
                let descriptor = self
                    .with_browser(|browser| browser.active_descriptor())
                    .ok()
                    .filter(|value| !value.is_null());
                let redacted = descriptor
                    .as_ref()
                    .and_then(|value| value.get("inputType"))
                    .and_then(Value::as_str)
                    == Some("password");
                if let Some(pending) = self.pending_type.as_mut() {
                    pending.text.push_str(&text);
                    pending.last = Instant::now();
                    pending.redacted = pending.redacted || redacted;
                } else if let Some(descriptor) = descriptor {
                    self.pending_type = Some(PendingType {
                        target: descriptor,
                        text,
                        redacted,
                        last: Instant::now(),
                    });
                }
            }
            return;
        }
        if params.kind == "keydown"
            && matches!(
                params.key.as_str(),
                "Enter" | "Tab" | "Escape" | "Backspace" | "Delete"
            )
        {
            self.flush_pending_before_non_type();
            self.record_human(
                "key",
                None,
                format!("按下 {}", params.key),
                Some(json!({"key": params.key})),
            );
        }
    }

    fn flush_pending_before_non_type(&mut self) {
        self.flush_type();
        self.flush_scroll();
    }

    fn flush_pending_if_idle(&mut self) {
        if self
            .pending_type
            .as_ref()
            .is_some_and(|pending| pending.last.elapsed() > Duration::from_millis(450))
        {
            self.flush_type();
        }
        if self
            .pending_scroll
            .as_ref()
            .is_some_and(|pending| pending.last.elapsed() > Duration::from_millis(500))
        {
            self.flush_scroll();
        }
    }

    fn flush_type(&mut self) {
        let Some(pending) = self.pending_type.take() else {
            return;
        };
        let name = pending
            .target
            .get("name")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .or_else(|| pending.target.get("tag").and_then(Value::as_str))
            .unwrap_or("输入框");
        let (summary, data) = if pending.redacted {
            (
                format!("在 “{name}” 输入 [redacted]"),
                json!({"redacted": true}),
            )
        } else {
            let shown: String = pending.text.chars().take(120).collect();
            (
                format!("在 “{name}” 输入 “{shown}”"),
                json!({"text": shown}),
            )
        };
        self.record_trace("type", "human", Some(pending.target), summary, Some(data));
    }

    fn flush_scroll(&mut self) {
        let Some(pending) = self.pending_scroll.take() else {
            return;
        };
        let direction = if pending.delta >= 0.0 {
            "向下"
        } else {
            "向上"
        };
        let summary = format!("{direction}滚动页面");
        self.record_trace(
            "scroll",
            "human",
            None,
            summary,
            Some(json!({"delta_y": pending.delta, "x": pending.x, "y": pending.y})),
        );
    }

    fn record_human(
        &mut self,
        kind: &str,
        target: Option<Value>,
        summary: String,
        data: Option<Value>,
    ) {
        let action = self.record_trace(kind, "human", target, summary, data);
        let _ = action;
    }

    fn record_trace(
        &mut self,
        kind: &str,
        actor: &str,
        target: Option<Value>,
        summary: String,
        data: Option<Value>,
    ) -> HumanAction {
        let recording = self
            .shared
            .lock()
            .map(|shared| shared.trace_recording)
            .unwrap_or(true);
        if actor == "human" && !recording {
            return HumanAction {
                id: String::new(),
                seq: 0,
                tab_id: "main".to_owned(),
                page_key: String::new(),
                ts: now_ms(),
                actor: actor.to_owned(),
                kind: kind.to_owned(),
                target: None,
                summary: String::new(),
                data: None,
                redacted: false,
            };
        }
        let redacted = data
            .as_ref()
            .and_then(|value| value.get("redacted"))
            .and_then(Value::as_bool)
            == Some(true);
        let mut action = HumanAction {
            id: new_id("act"),
            seq: 0,
            tab_id: "main".to_owned(),
            page_key: String::new(),
            ts: now_ms(),
            actor: actor.to_owned(),
            kind: kind.to_owned(),
            target,
            summary,
            data,
            redacted,
        };
        {
            let mut shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            action.page_key = page_key_of(&shared.state.url);
            action = shared.journal.add_trace(action);
        }
        self.broadcast_edits();
        self.persist();
        action
    }

    fn broadcast_edits(&self) {
        let (ops, trace) = {
            let shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (shared.journal.ops.clone(), shared.journal.trace.clone())
        };
        let _ = self.events.send(BrowserEvent::Edits { ops, trace });
    }

    fn persist(&self) {
        let shared = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = self
            .workspace
            .join(".blora")
            .join("browser")
            .join("edits")
            .join(&self.session_id);
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        if let Ok(json) = serde_json::to_string_pretty(&shared.journal.ops) {
            let _ = std::fs::write(dir.join("edits.json"), json);
        }
        let trace_dir = self.workspace.join(".blora").join("browser").join("traces");
        if std::fs::create_dir_all(&trace_dir).is_ok() {
            if let Some(last) = shared.journal.trace.last() {
                use std::io::Write;
                if let Ok(mut file) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(trace_dir.join(format!("{}.jsonl", self.session_id)))
                {
                    if let Ok(line) = serde_json::to_string(last) {
                        let _ = writeln!(file, "{line}");
                    }
                }
            }
        }
    }

    fn reply(&self, reply: Reply, result: std::result::Result<Value, String>) {
        let _ = reply.send(result);
    }
}

fn page_key_of(url: &str) -> String {
    url::Url::parse(url)
        .map(|url| {
            format!(
                "{}://{}{}",
                url.scheme(),
                url.host_str().unwrap_or_default(),
                url.path()
            )
        })
        .unwrap_or_default()
}

fn describe_op(op: &VisualOp) -> String {
    let target = op
        .target
        .selectors
        .first()
        .cloned()
        .unwrap_or_else(|| op.target.tag.clone());
    let data = &op.data;
    match op.kind.as_str() {
        "style.set" => format!(
            "{target} {} → {}",
            data.get("property").and_then(Value::as_str).unwrap_or("?"),
            data.get("value").and_then(Value::as_str).unwrap_or("")
        ),
        "style.remove" => format!(
            "{target} 移除 {}",
            data.get("property").and_then(Value::as_str).unwrap_or("?")
        ),
        "text.set" => format!(
            "{target} 文本 → “{}”",
            data.get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .chars()
                .take(60)
                .collect::<String>()
        ),
        "element.move" => format!(
            "{target} 移动 ({}, {})",
            data.get("dx").and_then(Value::as_f64).unwrap_or(0.0),
            data.get("dy").and_then(Value::as_f64).unwrap_or(0.0)
        ),
        "element.resize" => format!(
            "{target} 尺寸 {} × {}",
            data.get("width").and_then(Value::as_f64).unwrap_or(0.0),
            data.get("height").and_then(Value::as_f64).unwrap_or(0.0)
        ),
        "attr.set" => format!(
            "{target} 属性 {} = {}",
            data.get("name").and_then(Value::as_str).unwrap_or("?"),
            data.get("value").and_then(Value::as_str).unwrap_or("")
        ),
        "attr.remove" => format!(
            "{target} 移除属性 {}",
            data.get("name").and_then(Value::as_str).unwrap_or("?")
        ),
        "class.toggle" => format!(
            "{target} {} class {}",
            if data.get("on").and_then(Value::as_bool).unwrap_or(true) {
                "添加"
            } else {
                "移除"
            },
            data.get("name").and_then(Value::as_str).unwrap_or("?")
        ),
        "element.reorder" => format!(
            "{target} {}",
            match data.get("direction").and_then(Value::as_str) {
                Some("up") => "上移",
                Some("down") => "下移",
                _ => "重排",
            }
        ),
        "element.delete" => format!("{target} 删除"),
        "element.duplicate" => format!("{target} 复制"),
        "html.set" => format!("{target} 替换 HTML"),
        other => format!("{target} {other}"),
    }
}

fn bundle_text(bundle: &Bundle) -> String {
    let mut lines = vec![
        format!(
            "我在内置浏览器中修改了页面：{} ({})",
            bundle.title, bundle.url
        ),
        format!("视口：{}×{}", bundle.viewport.width, bundle.viewport.height),
        format!(
            "请把这些修改落实到源码并用 browser 工具验证。结构化编辑 bundle：{}",
            bundle.path
        ),
        format!(
            "Agent 可调用 browser action=edits 读取修改，必要时调用 browser action=trace 查看操作过程。"
        ),
        String::new(),
        "修改摘要：".to_owned(),
    ];
    for (index, op) in bundle.ops.iter().enumerate() {
        lines.push(format!("{}. {}", index + 1, describe_op(op)));
    }
    if !bundle.instruction.trim().is_empty() {
        lines.push(String::new());
        lines.push(format!("补充说明：{}", bundle.instruction.trim()));
    }
    if !bundle.trace.is_empty() {
        lines.push(String::new());
        lines.push(format!("随附最近 {} 条操作记录。", bundle.trace.len()));
    }
    lines.join("\n")
}

pub fn default_session(
    session_id: Option<&str>,
    workspace: &std::path::Path,
) -> Arc<BrowserSession> {
    service().for_session(
        session_id.unwrap_or(crate::types::DEFAULT_SESSION),
        workspace,
    )
}

pub fn browser_home_path() -> PathBuf {
    browser_home()
}

pub fn encode_png_base64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

pub fn locator_for_selector(selector: &str) -> Locator {
    Locator {
        selectors: vec![selector.to_owned()],
        ..Locator::default()
    }
}
