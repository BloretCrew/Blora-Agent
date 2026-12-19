// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError};
use std::thread;
use std::time::Duration;

use blora_events::EventEnvelope;
use blora_runtime::Runtime;
use blora_types::SessionId;
use crossterm::event::{self, Event};

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RuntimeWake {
    pub session_id: Option<SessionId>,
    pub multiple_sessions: bool,
    pub max_sequence: u64,
    pub projection_dirty: bool,
    pub sessions_list_dirty: bool,
    pub approvals_dirty: bool,
    pub events: Vec<EventEnvelope>,
    pub resync_required: bool,
}

impl Default for RuntimeWake {
    fn default() -> Self {
        Self {
            session_id: None,
            multiple_sessions: false,
            max_sequence: 0,
            projection_dirty: false,
            sessions_list_dirty: false,
            approvals_dirty: false,
            events: Vec::new(),
            resync_required: false,
        }
    }
}

const MAX_RUNTIME_WAKE_EVENTS: usize = 256;

impl RuntimeWake {
    pub(crate) fn from_event(event: EventEnvelope) -> Self {
        let effect = classify_runtime_event(&event.event_type);
        let session_id = Some(event.session_id.clone());
        let resync_required = event.event_type == "resync_required";
        Self {
            session_id,
            multiple_sessions: false,
            max_sequence: event.sequence,
            projection_dirty: effect.projection_dirty,
            sessions_list_dirty: effect.sessions_list_dirty,
            approvals_dirty: effect.approvals_dirty,
            events: vec![event],
            resync_required,
        }
    }

    pub(crate) fn merge(&mut self, mut other: Self) {
        self.max_sequence = self.max_sequence.max(other.max_sequence);
        self.projection_dirty |= other.projection_dirty;
        self.sessions_list_dirty |= other.sessions_list_dirty;
        self.approvals_dirty |= other.approvals_dirty;
        self.resync_required |= other.resync_required;
        if self.resync_required
            || self.multiple_sessions != other.multiple_sessions
            || self.session_id.is_some()
                && other.session_id.is_some()
                && self.session_id != other.session_id
            || self.events.len().saturating_add(other.events.len()) > MAX_RUNTIME_WAKE_EVENTS
        {
            self.events.clear();
            self.resync_required = true;
        } else {
            self.events.append(&mut other.events);
        }
        match (self.multiple_sessions, other.multiple_sessions) {
            (true, _) => {
                self.session_id = None;
            }
            (false, true) => {
                self.multiple_sessions = true;
                self.session_id = None;
            }
            (false, false) => match (&self.session_id, other.session_id.as_ref()) {
                (Some(current), Some(next)) if current != next => {
                    self.multiple_sessions = true;
                    self.session_id = None;
                }
                (None, Some(_)) => self.session_id = other.session_id.take(),
                _ => {}
            },
        }
    }

    pub(crate) fn affects_session(&self, session_id: &SessionId) -> bool {
        self.multiple_sessions || self.session_id.as_ref() == Some(session_id)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RuntimeEventEffect {
    pub sessions_list_dirty: bool,
    pub approvals_dirty: bool,
    pub projection_dirty: bool,
}

/// Streaming deltas only invalidate the active projection. Session metadata,
/// run state, approvals, and pending input can change the session list and
/// approval UI, so only those event types trigger those expensive queries.
pub(crate) fn classify_runtime_event(event_type: &str) -> RuntimeEventEffect {
    let sessions_list_dirty = matches!(
        event_type,
        "session.created"
            | "session.resumed"
            | "session.title.changed"
            | "session.harness.changed"
            | "session.external.bound"
            | "session.forked"
            | "session.archived"
            | "mode.changed"
            | "run.created"
            | "run.started"
            | "run.paused"
            | "run.cancel_requested"
            | "run.completed"
            | "run.failed"
            | "run.cancelled"
            | "run.recovery.acknowledged"
            | "approval.requested"
            | "approval.resolved"
            | "permission.changed"
            | "permission.reviewed"
            | "input.requested"
            | "input.provided"
    );
    let approvals_dirty = matches!(
        event_type,
        "approval.requested"
            | "approval.resolved"
            | "run.paused"
            | "run.completed"
            | "run.failed"
            | "run.cancelled"
            | "input.requested"
            | "input.provided"
    );
    let projection_dirty = !matches!(event_type, "heartbeat" | "snapshot" | "resync_required");
    RuntimeEventEffect {
        sessions_list_dirty,
        approvals_dirty,
        projection_dirty,
    }
}

pub(crate) enum Wake {
    Terminal(Event),
    Background,
    Runtime(RuntimeWake),
}

#[derive(Clone)]
pub(crate) struct WakeSender {
    tx: SyncSender<Wake>,
}

impl WakeSender {
    pub(crate) fn notify(&self) {
        let _ = self.tx.try_send(Wake::Background);
    }

    pub(crate) fn notify_terminal(&self, event: Event) {
        let _ = self.tx.try_send(Wake::Terminal(event));
    }
}

pub(crate) struct EventPump {
    rx: Receiver<Wake>,
    tx: SyncSender<Wake>,
}

impl EventPump {
    pub(crate) fn new() -> Self {
        let (tx, rx) = mpsc::sync_channel(1024);
        Self { rx, tx }
    }

    #[cfg(test)]
    fn with_capacity(capacity: usize) -> Self {
        let (tx, rx) = mpsc::sync_channel(capacity);
        Self { tx, rx }
    }

    pub(crate) fn start_terminal_reader(&self) {
        let tx = self.tx.clone();
        thread::spawn(move || {
            loop {
                match event::read() {
                    Ok(event) => {
                        if tx.send(Wake::Terminal(event)).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
    }

    pub(crate) fn start_runtime_watcher(&self, runtime: &Runtime) {
        let events = runtime.subscribe();
        let tx = self.tx.clone();
        thread::spawn(move || {
            while let Ok(event) = events.recv() {
                let mut pending = RuntimeWake::from_event(event);
                while let Ok(next) = events.try_recv() {
                    pending.merge(RuntimeWake::from_event(next));
                }
                match tx.try_send(Wake::Runtime(pending)) {
                    Ok(()) => {}
                    // A full UI queue is backpressure, not disconnection. A
                    // later event or the periodic refresh catches up.
                    Err(TrySendError::Full(_)) => {}
                    Err(TrySendError::Disconnected(_)) => break,
                }
            }
        });
    }

    pub(crate) fn wake_sender(&self) -> WakeSender {
        WakeSender {
            tx: self.tx.clone(),
        }
    }

    pub(crate) fn recv_timeout(&self, wait: Duration) -> Result<Wake, RecvTimeoutError> {
        self.rx.recv_timeout(wait)
    }

    pub(crate) fn try_recv(&self) -> Result<Wake, TryRecvError> {
        self.rx.try_recv()
    }
}

/// Fold queued runtime wakes into one bounded summary so a burst of streaming
/// deltas never leaves stale per-event work behind for the next frame.
pub(crate) fn merge_runtime_wake(pending: &mut Option<RuntimeWake>, next: RuntimeWake) {
    match pending {
        Some(pending) => pending.merge(next),
        None => *pending = Some(next),
    }
}

#[cfg(test)]
mod tests {
    use super::{EventPump, RuntimeWake, Wake, classify_runtime_event};
    use blora_types::SessionId;
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use std::sync::mpsc::TrySendError;
    use std::time::Duration;

    #[test]
    fn background_notification_wakes_timeout_waiter() {
        let pump = EventPump::new();
        let sender = pump.wake_sender();
        std::thread::spawn(move || sender.notify());
        assert!(matches!(
            pump.recv_timeout(Duration::from_secs(1)),
            Ok(Wake::Background)
        ));
    }

    #[test]
    fn terminal_events_preserve_fifo_order() {
        let pump = EventPump::new();
        let sender = pump.wake_sender();
        sender.notify_terminal(Event::Key(KeyEvent::new(
            KeyCode::Char('a'),
            KeyModifiers::NONE,
        )));
        sender.notify_terminal(Event::Key(KeyEvent::new(
            KeyCode::Char('b'),
            KeyModifiers::NONE,
        )));
        let first = pump.try_recv().expect("first event");
        let second = pump.try_recv().expect("second event");
        let symbol = |wake: Wake| match wake {
            Wake::Terminal(Event::Key(key)) => key.code,
            _ => panic!("expected key event"),
        };
        assert_eq!(symbol(first), KeyCode::Char('a'));
        assert_eq!(symbol(second), KeyCode::Char('b'));
    }

    #[test]
    fn runtime_wake_merges_same_session_and_flags_multiple_sessions() {
        let first = SessionId::generate();
        let second = SessionId::generate();
        let mut wake = RuntimeWake {
            session_id: Some(first.clone()),
            max_sequence: 3,
            projection_dirty: true,
            events: vec![sample_event(&first, 3)],
            ..RuntimeWake::default()
        };
        wake.merge(RuntimeWake {
            session_id: Some(first.clone()),
            max_sequence: 7,
            approvals_dirty: true,
            events: vec![sample_event(&first, 7)],
            ..RuntimeWake::default()
        });
        assert_eq!(wake.session_id.as_ref(), Some(&first));
        assert!(!wake.multiple_sessions);
        assert_eq!(wake.max_sequence, 7);
        assert!(wake.approvals_dirty);
        assert_eq!(wake.events.len(), 2);

        wake.merge(RuntimeWake {
            session_id: Some(second),
            max_sequence: 9,
            sessions_list_dirty: true,
            events: vec![sample_event(&first, 9)],
            ..RuntimeWake::default()
        });
        assert!(wake.multiple_sessions);
        assert_eq!(wake.session_id, None);
        assert_eq!(wake.max_sequence, 9);
        assert!(wake.sessions_list_dirty);
        assert!(wake.events.is_empty());
        assert!(wake.resync_required);
    }

    fn sample_event(session_id: &SessionId, sequence: u64) -> blora_events::EventEnvelope {
        blora_events::EventEnvelope::from_new(
            blora_events::NewEvent::new(
                session_id.clone(),
                blora_events::KnownPayload::AssistantDelta(blora_events::AssistantDelta {
                    text: "x".into(),
                }),
            ),
            sequence,
            &blora_types::SystemClock,
        )
        .unwrap()
    }

    #[test]
    fn streaming_events_skip_session_list_and_approval_queries() {
        for event_type in ["assistant.delta", "assistant.reasoning", "tool.output"] {
            let effect = classify_runtime_event(event_type);
            assert!(!effect.sessions_list_dirty, "{event_type}");
            assert!(!effect.approvals_dirty, "{event_type}");
        }
        for event_type in [
            "approval.requested",
            "run.completed",
            "session.title.changed",
        ] {
            assert!(
                classify_runtime_event(event_type).sessions_list_dirty,
                "{event_type}"
            );
        }
        assert!(classify_runtime_event("approval.requested").approvals_dirty);
    }

    #[test]
    fn full_wake_queue_does_not_drop_the_terminal_wake_sender() {
        let pump = EventPump::with_capacity(1);
        let sender = pump.wake_sender();
        let _ = sender.tx.try_send(Wake::Background);
        assert!(matches!(
            sender.tx.try_send(Wake::Background),
            Err(TrySendError::Full(_))
        ));
        let _first = pump.try_recv().expect("queued wake");
        sender.notify();
        assert!(matches!(pump.try_recv(), Ok(Wake::Background)));
    }
}
