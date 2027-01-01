// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Non-blocking background sync of persisted group messages for the group-chat
//! transcript view. Polls both local runtime and daemon-backed sessions so group
//! messages appear in the chat window even when the model stays silent.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use blora_runtime::Runtime;
use blora_storage::GroupMessageRecord;
use blora_types::SessionId;

use crate::daemon_client::DaemonClient;

const POLL_INTERVAL: Duration = Duration::from_millis(1200);
const PAGE_LIMIT: usize = 400;

pub(crate) struct GroupTimelineSync {
    stop: Arc<AtomicBool>,
    target_session: std::sync::Arc<std::sync::Mutex<Option<SessionId>>>,
    rx: std::sync::mpsc::Receiver<(SessionId, Option<Vec<GroupMessageRecord>>)>,
}

impl GroupTimelineSync {
    pub(crate) fn start<'scope>(
        scope: &'scope std::thread::Scope<'scope, '_>,
        runtime: Option<&'scope Runtime>,
        client: Option<&DaemonClient>,
        wake: crate::event_pump::WakeSender,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let target_session = std::sync::Arc::new(std::sync::Mutex::new(None::<SessionId>));
        let (tx, rx) = std::sync::mpsc::channel();
        let thread_stop = Arc::clone(&stop);
        let thread_target = Arc::clone(&target_session);
        let local_runtime = runtime.cloned();
        let daemon_client = client.cloned();

        scope.spawn(move || {
            let mut cached_session: Option<SessionId> = None;
            let mut cached_records: Vec<GroupMessageRecord> = Vec::new();
            let mut bound = false;
            let mut sent_records = false;
            let mut reported_unbound = false;
            let mut last_poll = Instant::now() - POLL_INTERVAL;

            while !thread_stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(120));
                let current = thread_target
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let Some(session_id) = current else {
                    cached_session = None;
                    continue;
                };
                if cached_session.as_ref() != Some(&session_id) {
                    cached_session = Some(session_id.clone());
                    cached_records.clear();
                    bound = false;
                    sent_records = false;
                    reported_unbound = false;
                    last_poll = Instant::now() - POLL_INTERVAL;
                }
                if last_poll.elapsed() < POLL_INTERVAL {
                    continue;
                }
                last_poll = Instant::now();

                if let Some(rt) = local_runtime.as_ref() {
                    let scope = match rt.group_timeline_scope_for_session(&session_id) {
                        Ok(scope) => scope,
                        Err(_) => continue,
                    };
                    let Some((channel_id, group_id)) = scope else {
                        bound = false;
                        cached_records.clear();
                        sent_records = false;
                        if !reported_unbound {
                            reported_unbound = true;
                            let _ = tx.send((session_id, None));
                            wake.notify();
                        }
                        continue;
                    };
                    reported_unbound = false;
                    bound = true;
                    let after = if cached_records.is_empty() {
                        None
                    } else {
                        cached_records.last().map(|r| r.seq)
                    };
                    let fetched = if let Some(after) = after {
                        rt.list_group_messages_after(&channel_id, &group_id, after, PAGE_LIMIT)
                    } else {
                        rt.list_group_messages(&channel_id, &group_id, PAGE_LIMIT)
                    };
                    if let Ok(rows) = fetched {
                        let changed = merge_records(&mut cached_records, rows);
                        if changed || !sent_records {
                            sent_records = true;
                            let _ = tx.send((session_id, Some(cached_records.clone())));
                            wake.notify();
                        }
                    }
                    continue;
                }

                if let Some(client) = daemon_client.as_ref() {
                    let after = if bound {
                        cached_records.last().map(|r| r.seq)
                    } else {
                        None
                    };
                    match client.channels_group_timeline_for_session(&session_id, PAGE_LIMIT, after)
                    {
                        Ok((is_bound, rows)) => {
                            if !is_bound {
                                bound = false;
                                cached_records.clear();
                                sent_records = false;
                                if !reported_unbound {
                                    reported_unbound = true;
                                    let _ = tx.send((session_id, None));
                                    wake.notify();
                                }
                                continue;
                            }
                            reported_unbound = false;
                            bound = true;
                            let changed = merge_records(&mut cached_records, rows);
                            if changed || !sent_records {
                                sent_records = true;
                                let _ = tx.send((session_id, Some(cached_records.clone())));
                                wake.notify();
                            }
                        }
                        Err(_) => {
                            // Unsupported capability (older daemon) or transient error:
                            // report unbound once so local prompt fallback stays active.
                            if cached_records.is_empty() && !reported_unbound {
                                reported_unbound = true;
                                let _ = tx.send((session_id, None));
                            }
                        }
                    }
                }
            }
        });

        Self {
            stop,
            target_session,
            rx,
        }
    }

    pub(crate) fn set_target(&mut self, session_id: Option<&SessionId>) {
        let mut target = self
            .target_session
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if *target != session_id.cloned() {
            *target = session_id.cloned();
        }
    }

    pub(crate) fn poll(&mut self) -> Vec<(SessionId, Option<Vec<GroupMessageRecord>>)> {
        let mut out = Vec::new();
        while let Ok(item) = self.rx.try_recv() {
            out.push(item);
        }
        out
    }
}

impl Drop for GroupTimelineSync {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn merge_records(
    existing: &mut Vec<GroupMessageRecord>,
    incoming: Vec<GroupMessageRecord>,
) -> bool {
    if incoming.is_empty() {
        return false;
    }
    let mut changed = false;
    // If server capped initial page, keep latest PAGE_LIMIT records.
    for record in incoming {
        if let Some(pos) = existing
            .iter()
            .position(|r| r.seq == record.seq && r.seq != 0)
        {
            if existing[pos] != record {
                existing[pos] = record;
                changed = true;
            }
        } else if record.seq != 0 || !existing.iter().any(|r| r.message_id == record.message_id) {
            existing.push(record);
            changed = true;
        }
    }
    if changed {
        existing.sort_by_key(|r| r.seq);
        if existing.len() > PAGE_LIMIT {
            let excess = existing.len() - PAGE_LIMIT;
            existing.drain(0..excess);
        }
    }
    changed
}
