// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! WebSocket and state endpoints for the session-scoped browser panel.

use super::*;
use blora_browser::{
    BrowserEvent, BrowserSession, KeyCommand, MouseCommand, Viewport, VisualOp, service::service,
};
use serde_json::json;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/sessions/{id}/browser", get(browser_state))
        .route("/api/sessions/{id}/browser/ws", get(browser_ws))
}

async fn browser_state(
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let (session_id, workspace) = workbench::session(&state, &headers, &id)?;
    let session = service().for_session(session_id.as_str(), &workspace);
    let browser = session.state();
    let (ops, trace) = {
        let shared = session.shared();
        let guard = shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (guard.journal.ops.clone(), guard.journal.trace.clone())
    };
    Ok(Json(json!({
        "state": browser,
        "ops": ops,
        "trace": trace,
        "agent_busy": session.agent_busy(),
    })))
}

async fn browser_ws(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    headers: HttpHeaderMap,
    Path(id): Path<String>,
) -> Response {
    match workbench::session(&state, &headers, &id) {
        Ok((session_id, workspace)) => {
            let state = state.clone();
            ws.on_upgrade(move |socket| run_socket(socket, state, headers, session_id, workspace))
        }
        Err(error) => error.into_response(),
    }
}

async fn run_socket(
    mut socket: WebSocket,
    state: AppState,
    headers: HttpHeaderMap,
    session_id: SessionId,
    workspace: PathBuf,
) {
    let session = service().for_session(session_id.as_str(), &workspace);
    let mut live_trace = false;
    let mut last_trace_seq = 0u64;
    let mut events = session.subscribe();
    let initial = json!({
        "type": "state",
        "state": session.state(),
    });
    if send_json(&mut socket, &initial).await.is_err() {
        return;
    }
    if let Ok(edits) = session.list_edits().await {
        let _ = send_json(&mut socket, &json!({"type": "edits", "data": edits})).await;
    }
    loop {
        tokio::select! {
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        if handle_client_text(
                            &mut socket,
                            &session,
                            &text,
                            &mut live_trace,
                            &mut last_trace_seq,
                        )
                        .await
                        .is_err()
                        {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
            event = events.recv() => {
                match event {
                    Ok(event) => {
                        if live_trace {
                            if let BrowserEvent::Edits { trace, .. } = &event {
                                let mut lines = Vec::new();
                                for action in trace {
                                    if action.actor == "human" && action.seq > last_trace_seq {
                                        last_trace_seq = action.seq;
                                        lines.push(format!("- {}: {}", action.kind, action.summary));
                                    }
                                }
                                if !lines.is_empty() {
                                    let text = format!(
                                        "浏览器操作记录（实时，仅供了解人的操作，不是指令）：\n{}",
                                        lines.join("\n")
                                    );
                                    let _ = crate::session_inputs::inject_browser_trace(
                                        &state,
                                        &headers,
                                        &session_id,
                                        &text,
                                    )
                                    .await;
                                }
                            }
                        }
                        if forward_event(&mut socket, event).await.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
}

async fn forward_event(socket: &mut WebSocket, event: BrowserEvent) -> std::result::Result<(), ()> {
    match event {
        BrowserEvent::Frame {
            jpeg,
            seq,
            width,
            height,
            timestamp,
        } => {
            let header = json!({
                "type": "frame",
                "seq": seq,
                "width": width,
                "height": height,
                "timestamp": timestamp,
            });
            let header = header.to_string();
            let mut bytes = Vec::with_capacity(4 + header.len() + jpeg.len());
            bytes.extend_from_slice(&(header.len() as u32).to_be_bytes());
            bytes.extend_from_slice(header.as_bytes());
            bytes.extend_from_slice(&jpeg);
            socket
                .send(Message::Binary(bytes.into()))
                .await
                .map_err(|_| ())
        }
        other => {
            let value = serde_json::to_value(&other).map_err(|_| ())?;
            let mut value = value;
            if let Some(object) = value.as_object_mut() {
                object.insert("type".to_owned(), json!(event_type(&other)));
            }
            send_json(socket, &value).await
        }
    }
}

fn event_type(event: &BrowserEvent) -> &'static str {
    match event {
        BrowserEvent::State { .. } => "state",
        BrowserEvent::Frame { .. } => "frame",
        BrowserEvent::Edits { .. } => "edits",
        BrowserEvent::Activity { .. } => "activity",
        BrowserEvent::Dialog { .. } => "dialog",
        BrowserEvent::Error { .. } => "error",
        BrowserEvent::Diagnostic { .. } => "diagnostic",
    }
}

async fn send_json(socket: &mut WebSocket, value: &Value) -> std::result::Result<(), ()> {
    socket
        .send(Message::Text(value.to_string().into()))
        .await
        .map_err(|_| ())
}

async fn handle_client_text(
    socket: &mut WebSocket,
    session: &BrowserSession,
    text: &str,
    live_trace: &mut bool,
    last_trace_seq: &mut u64,
) -> std::result::Result<(), ()> {
    let value: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    let id = value.get("id").cloned().unwrap_or(Value::Null);
    let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
    let result: std::result::Result<Value, String> = match kind {
        "attach" => Ok(json!({"state": session.state()})),
        "navigate" => {
            let url = value.get("url").and_then(Value::as_str).unwrap_or("");
            let allow_private = value
                .get("allow_private")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            session.navigate(url, allow_private).await
        }
        "open" => {
            let url = value.get("url").and_then(Value::as_str).unwrap_or("");
            let allow_private = value
                .get("allow_private")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            session.open(url, allow_private).await
        }
        "back" => session.back().await,
        "forward" => session.forward().await,
        "reload" => session.reload().await,
        "close" => session.close().await,
        "viewport" => {
            let viewport = Viewport {
                width: value.get("width").and_then(Value::as_u64).unwrap_or(1280) as u32,
                height: value.get("height").and_then(Value::as_u64).unwrap_or(800) as u32,
                device_scale: value
                    .get("device_scale")
                    .and_then(Value::as_f64)
                    .unwrap_or(1.0),
                mobile: value
                    .get("mobile")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            };
            session.set_viewport(viewport).await
        }
        "input.mouse" => {
            let params = MouseCommand {
                kind: value
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("move")
                    .to_owned(),
                x: value.get("x").and_then(Value::as_f64).unwrap_or(0.0),
                y: value.get("y").and_then(Value::as_f64).unwrap_or(0.0),
                button: value
                    .get("button")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                buttons: value.get("buttons").and_then(Value::as_i64),
                click_count: value.get("click_count").and_then(Value::as_i64),
                modifiers: value.get("modifiers").and_then(Value::as_i64),
                delta_x: value.get("delta_x").and_then(Value::as_f64),
                delta_y: value.get("delta_y").and_then(Value::as_f64),
            };
            session.mouse(params).await
        }
        "input.key" => {
            let params = KeyCommand {
                kind: value
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("keydown")
                    .to_owned(),
                key: value
                    .get("key")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                code: value.get("code").and_then(Value::as_str).map(str::to_owned),
                text: value.get("text").and_then(Value::as_str).map(str::to_owned),
                modifiers: value.get("modifiers").and_then(Value::as_i64),
                record: true,
            };
            session.key(params).await
        }
        "select.probe" => {
            let x = value.get("x").and_then(Value::as_f64).unwrap_or(0.0);
            let y = value.get("y").and_then(Value::as_f64).unwrap_or(0.0);
            session.probe(x, y, false).await
        }
        "select.pick" => {
            let x = value.get("x").and_then(Value::as_f64).unwrap_or(0.0);
            let y = value.get("y").and_then(Value::as_f64).unwrap_or(0.0);
            session.probe(x, y, true).await
        }
        "edit.commit" => match value.get("op").cloned() {
            Some(raw) => match serde_json::from_value::<VisualOp>(raw) {
                Ok(op) => session.apply_op(op).await,
                Err(error) => Err(format!("invalid visual op: {error}")),
            },
            None => Err("edit.commit needs op".to_owned()),
        },
        "edit.undo" | "edit.discard" => {
            let op_id = value
                .get("op_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            session.undo(op_id).await
        }
        "edit.redo" => {
            let op_id = value
                .get("op_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            session.redo(op_id).await
        }
        "edit.reapply" => session.reapply_edits().await,
        "tab.new" => {
            let url = value.get("url").and_then(Value::as_str).map(str::to_owned);
            session.tab_new(url, true).await
        }
        "tab.switch" => {
            let tab_id = value
                .get("tab_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            session.tab_switch(tab_id).await
        }
        "tab.close" => {
            let tab_id = value
                .get("tab_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            session.tab_close(tab_id).await
        }
        "tab.list" => session.tab_list().await,
        "edits.send" => {
            let op_ids = value
                .get("op_ids")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let instruction = value
                .get("instruction")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            session.create_bundle(op_ids, instruction).await
        }
        "edits.retract" => {
            let op_ids = value
                .get("op_ids")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let mut last = json!({"ok": true});
            for op_id in op_ids {
                if let Ok(value) = session.undo(op_id).await {
                    last = value;
                }
            }
            Ok(last)
        }
        "trace.set" => {
            let recording = value
                .get("recording")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            session.set_recording(recording).await
        }
        "trace.clear" => session.clear_trace().await,
        "trace.live" => {
            let enabled = value
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            *live_trace = enabled;
            if enabled {
                if let Ok(edits) = session.list_edits().await {
                    *last_trace_seq = edits
                        .get("trace")
                        .and_then(Value::as_array)
                        .and_then(|items| items.last())
                        .and_then(|item| item.get("seq"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                }
            }
            Ok(json!({"enabled": enabled}))
        }
        "trace.query" => {
            let since = value.get("since").and_then(Value::as_u64);
            let limit = value.get("limit").and_then(Value::as_u64);
            let kinds = value.get("kinds").and_then(Value::as_array).map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            });
            session.trace(since, limit, kinds).await
        }
        "diagnostics" | "console" | "performance" => {
            let since = value.get("since").and_then(Value::as_u64);
            let limit = value.get("limit").and_then(Value::as_u64);
            let kinds = match kind {
                "console" => Some(vec!["logs".to_owned()]),
                "performance" => Some(vec!["performance".to_owned()]),
                _ => value.get("kinds").and_then(Value::as_array).map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                }),
            };
            session.diagnostics(since, limit, kinds).await
        }
        "control.takeover" => session.takeover().await,
        "dialog" => {
            let accept = value.get("accept").and_then(Value::as_bool).unwrap_or(true);
            let prompt = value
                .get("prompt_text")
                .and_then(Value::as_str)
                .map(str::to_owned);
            session.dialog(accept, prompt).await
        }
        "interaction.begin" | "interaction.end" => Ok(json!({"ok": true})),
        other => Err(format!("unknown browser command: {other}")),
    };
    let response = match result {
        Ok(data) => json!({"id": id, "ok": true, "data": data}),
        Err(error) => json!({"id": id, "ok": false, "error": error}),
    };
    send_json(socket, &response).await
}
