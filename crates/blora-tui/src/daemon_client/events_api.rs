// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use super::{DaemonClient, DaemonClientError, EventPage, EventStreamMessage};

use std::io::{BufRead, BufReader};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread;
use std::time::Duration;

use serde_json::Value;

use blora_events::EventEnvelope;

#[derive(serde::Deserialize)]
struct SseFrame {
    #[serde(default)]
    sequence: u64,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    status: Option<Value>,
    #[serde(default)]
    payload: Option<Value>,
    #[serde(default)]
    canonical: Option<EventEnvelope>,
    #[serde(flatten)]
    extra: serde_json::Map<String, Value>,
}

impl SseFrame {
    fn into_value(self) -> Value {
        let mut object = serde_json::Map::with_capacity(self.extra.len() + 4);
        object.extend(self.extra);
        object.insert(
            "sequence".to_owned(),
            serde_json::Value::from(self.sequence),
        );
        object.insert("type".to_owned(), Value::String(self.kind));
        object.insert(
            "status".to_owned(),
            self.status.unwrap_or(serde_json::Value::Null),
        );
        object.insert(
            "payload".to_owned(),
            self.payload.unwrap_or(serde_json::Value::Null),
        );
        Value::Object(object)
    }
}

fn parse_sse_frame(data: &str) -> Result<SseFrame, String> {
    serde_json::from_str(data).map_err(|error| error.to_string())
}

fn next_cursor(frame: &SseFrame, cursor: u64) -> Option<u64> {
    match frame.kind.as_str() {
        "snapshot"
            if frame
                .payload
                .as_ref()
                .is_some_and(|payload| payload["cursor_reset"] == true) =>
        {
            frame
                .payload
                .as_ref()
                .and_then(|payload| payload["after"].as_u64())
        }
        "snapshot" | "heartbeat" | "resync_required" => None,
        _ => (frame.sequence == cursor.saturating_add(1)).then_some(frame.sequence),
    }
}

fn take_valid_canonical(frame: &mut SseFrame) -> Option<EventEnvelope> {
    let canonical = frame.canonical.take()?;
    (canonical.sequence == frame.sequence && canonical.event_type == frame.kind)
        .then_some(canonical)
}

fn send_message(
    sender: &SyncSender<EventStreamMessage>,
    message: EventStreamMessage,
    next_cursor: Option<u64>,
    cursor: &mut u64,
) -> EventDelivery {
    match sender.try_send(message) {
        Ok(()) => {
            if let Some(sequence) = next_cursor {
                *cursor = sequence;
            }
            EventDelivery::Delivered
        }
        Err(mpsc::TrySendError::Full(_)) => EventDelivery::Backpressure,
        Err(mpsc::TrySendError::Disconnected(_)) => EventDelivery::ReceiverClosed,
    }
}

fn deliver_frame(
    sender: &SyncSender<EventStreamMessage>,
    mut frame: SseFrame,
    cursor: &mut u64,
) -> EventDelivery {
    let next_cursor = next_cursor(&frame, *cursor);
    let message = match take_valid_canonical(&mut frame) {
        Some(event) => EventStreamMessage::Canonical(event),
        None => EventStreamMessage::Event(frame.into_value()),
    };
    send_message(sender, message, next_cursor, cursor)
}

pub(super) enum EventDelivery {
    Delivered,
    Backpressure,
    ReceiverClosed,
}

pub(super) fn deliver_event(
    sender: &SyncSender<EventStreamMessage>,
    value: Value,
    canonical: Option<EventEnvelope>,
    cursor: &mut u64,
) -> EventDelivery {
    let sequence = value["sequence"].as_u64();
    let next_cursor = match value["type"].as_str() {
        Some("snapshot") if value["payload"]["cursor_reset"] == true => {
            value["payload"]["after"].as_u64()
        }
        Some("snapshot" | "heartbeat" | "resync_required") => None,
        _ => sequence.filter(|&sequence| sequence == cursor.saturating_add(1)),
    };
    let message = match canonical {
        Some(event) => super::EventStreamMessage::Canonical(event),
        None => EventStreamMessage::Event(value),
    };
    send_message(sender, message, next_cursor, cursor)
}

impl DaemonClient {
    pub fn event_page(
        &self,
        session_id: &str,
        after: u64,
        limit: usize,
    ) -> Result<EventPage, DaemonClientError> {
        self.read_event_page(session_id, after, limit)
    }

    fn read_event_page<E: serde::de::DeserializeOwned>(
        &self,
        session_id: &str,
        after: u64,
        limit: usize,
    ) -> Result<EventPage<E>, DaemonClientError> {
        let limit = limit.clamp(1, 2_000);
        self.get_json(&format!(
            "/api/sessions/{session_id}/events/history?after={after}&limit={limit}"
        ))
    }

    pub fn canonical_event_page(
        &self,
        session_id: &blora_types::SessionId,
        after: u64,
        limit: usize,
    ) -> Result<EventPage<blora_events::EventEnvelope>, DaemonClientError> {
        self.read_event_page(session_id.as_str(), after, limit)
    }

    /// Subscribe to a session's SSE stream, reconnecting from the last
    /// delivered cursor. The stream follows discovery: when the daemon
    /// restarts on a new ephemeral port (or rotates its token) the next
    /// reconnect attempt adopts the new endpoint instead of hammering the old
    /// one forever.
    pub fn subscribe_events(&self, session_id: String, after: u64) -> Receiver<EventStreamMessage> {
        self.subscribe_events_with_wake(session_id, after, None)
    }

    pub(crate) fn subscribe_events_with_wake(
        &self,
        session_id: String,
        after: u64,
        wake: Option<Box<dyn Fn() + Send + 'static>>,
    ) -> Receiver<EventStreamMessage> {
        let (sender, receiver) = mpsc::sync_channel(128);
        let client = self.clone();
        thread::spawn(move || {
            let notify = |wake: &Option<Box<dyn Fn() + Send + 'static>>| {
                if let Some(wake) = wake.as_deref() {
                    wake();
                }
            };
            let mut cursor = after;
            loop {
                let connection = client.connection_snapshot();
                let address = format!(
                    "{}/api/sessions/{session_id}/events?after={cursor}&canonical=true",
                    connection.base_url
                );
                let mut reconnect_from_cursor = false;
                let result = (|| -> Result<(), String> {
                    let mut request = client
                        .agent
                        .get(&address)
                        .set("Accept", "text/event-stream");
                    if let Some(token) = connection.bearer_token.as_deref() {
                        request = request.set("Authorization", &format!("Bearer {token}"));
                    }
                    let response = match request.call() {
                        Ok(response) => response,
                        Err(ureq::Error::Status(status, _)) => {
                            // The control token rotates with every daemon
                            // start; adopt the new one before the next retry.
                            if status == 401 {
                                client.try_refresh_connection();
                            }
                            return Err(format!("SSE returned HTTP {status}"));
                        }
                        Err(error) => {
                            if client.should_reconnect(&error, true) {
                                client.try_refresh_connection();
                            }
                            return Err(error.to_string());
                        }
                    };
                    let mut reader = BufReader::new(response.into_reader());
                    let mut line = String::new();
                    loop {
                        line.clear();
                        match reader.read_line(&mut line) {
                            Ok(0) => return Err("SSE connection closed".to_owned()),
                            Ok(_) => {}
                            Err(error) => return Err(error.to_string()),
                        }
                        if let Some(data) = line.strip_prefix("data:") {
                            let frame = parse_sse_frame(data.trim())?;
                            let is_noise = matches!(frame.kind.as_str(), "heartbeat" | "snapshot");
                            match deliver_frame(&sender, frame, &mut cursor) {
                                EventDelivery::Delivered => {
                                    if !is_noise {
                                        notify(&wake);
                                    }
                                }
                                EventDelivery::Backpressure => {
                                    reconnect_from_cursor = true;
                                    notify(&wake);
                                    return Err(String::new());
                                }
                                EventDelivery::ReceiverClosed => return Ok(()),
                            }
                        }
                    }
                })();
                if let Err(error) = result {
                    if !reconnect_from_cursor {
                        match sender.try_send(EventStreamMessage::Disconnected(error)) {
                            Ok(()) => notify(&wake),
                            Err(mpsc::TrySendError::Full(_)) => {}
                            Err(mpsc::TrySendError::Disconnected(_)) => break,
                        }
                    }
                    thread::sleep(Duration::from_millis(500));
                } else {
                    break;
                }
            }
        });
        receiver
    }
}
