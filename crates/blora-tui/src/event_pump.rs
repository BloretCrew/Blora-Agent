// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::thread;
use std::time::Duration;

use crossterm::event::{self, Event};

pub(crate) enum Wake {
    Terminal(Event),
    Background,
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

#[cfg(test)]
mod tests {
    use super::{EventPump, Wake};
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
