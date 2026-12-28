// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Shared per-group runtime state between the dispatcher and the `im_send` host tool.

use blora_types::SessionId;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub(crate) struct SessionBinding {
    pub channel_id: String,
    pub group_id: String,
    pub workspace: Option<PathBuf>,
}

#[derive(Default)]
pub(crate) struct GroupBridge {
    inner: Mutex<BridgeInner>,
}

#[derive(Default)]
struct BridgeInner {
    bindings: HashMap<SessionId, SessionBinding>,
    im_send_used: HashSet<String>,
    last_bot_at: HashMap<String, Instant>,
    last_proactive_at: HashMap<String, Instant>,
    last_proactive_run: HashMap<String, String>,
    proactive_times: HashMap<String, VecDeque<Instant>>,
}

fn key(channel_id: &str, group_id: &str) -> String {
    format!("{channel_id}\x1f{group_id}")
}

impl GroupBridge {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn bind_session(&self, session_id: SessionId, binding: SessionBinding) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .bindings
            .insert(session_id, binding);
    }

    pub fn unbind_session(&self, session_id: &SessionId) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .bindings
            .remove(session_id);
    }

    pub fn binding_for(&self, session_id: &SessionId) -> Option<SessionBinding> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .bindings
            .get(session_id)
            .cloned()
    }

    pub fn mark_im_send_used(&self, run_id: &str) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .im_send_used
            .insert(run_id.to_owned());
    }

    pub fn im_send_used(&self, run_id: &str) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .im_send_used
            .contains(run_id)
    }

    pub fn clear_im_send_used(&self, run_id: &str) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .im_send_used
            .remove(run_id);
    }

    /// Record that the bot sent a message into a group (proactive or reactive).
    pub fn record_bot_send(
        &self,
        channel_id: &str,
        group_id: &str,
        proactive: bool,
        run_id: Option<&str>,
    ) {
        let now = Instant::now();
        let k = key(channel_id, group_id);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.last_bot_at.insert(k.clone(), now);
        if proactive {
            inner.last_proactive_at.insert(k.clone(), now);
            if let Some(rid) = run_id {
                inner.last_proactive_run.insert(k.clone(), rid.to_owned());
            }
            let queue = inner.proactive_times.entry(k).or_default();
            queue.push_back(now);
            let cutoff = now - Duration::from_secs(3600);
            while queue.front().is_some_and(|t| *t < cutoff) {
                queue.pop_front();
            }
        }
    }

    pub fn last_bot_at(&self, channel_id: &str, group_id: &str) -> Option<Instant> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_bot_at
            .get(&key(channel_id, group_id))
            .copied()
    }

    pub fn proactive_count_last_hour(&self, channel_id: &str, group_id: &str) -> usize {
        let now = Instant::now();
        let cutoff = now - Duration::from_secs(3600);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let k = key(channel_id, group_id);
        if let Some(queue) = inner.proactive_times.get_mut(&k) {
            while queue.front().is_some_and(|t| *t < cutoff) {
                queue.pop_front();
            }
            queue.len()
        } else {
            0
        }
    }

    /// Enforce proactive cooldown + hourly budget for `im_send`.
    /// Repeated calls within the same run bypass the cooldown but still count toward the
    /// hourly budget.
    pub fn check_im_send_allowed(
        &self,
        channel_id: &str,
        group_id: &str,
        min_interval_secs: u64,
        max_per_hour: u32,
        run_id: Option<&str>,
    ) -> Result<(), String> {
        let now = Instant::now();
        let cutoff = now - Duration::from_secs(3600);
        let k = key(channel_id, group_id);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let count = {
            let queue = inner.proactive_times.entry(k.clone()).or_default();
            while queue.front().is_some_and(|t| *t < cutoff) {
                queue.pop_front();
            }
            queue.len()
        };
        if count >= max_per_hour as usize {
            return Err(format!(
                "已达到本群每小时主动发言上限（{max_per_hour} 条），请等待后再试"
            ));
        }
        let same_run = run_id.is_some_and(|rid| {
            inner
                .last_proactive_run
                .get(&k)
                .is_some_and(|last| last == rid)
        });
        if !same_run && let Some(last) = inner.last_proactive_at.get(&k).copied() {
            let elapsed = now.saturating_duration_since(last);
            let min = Duration::from_secs(min_interval_secs);
            if elapsed < min {
                let remaining = min.saturating_sub(elapsed).as_secs().max(1);
                return Err(format!(
                    "主动发言冷却中，还需约 {remaining} 秒（最小间隔 {min_interval_secs} 秒）"
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn im_send_cooldown_is_bypassed_within_same_run_but_budget_is_enforced() {
        let bridge = GroupBridge::new();
        bridge.record_bot_send("c1", "G1", true, Some("r1"));
        assert!(
            bridge
                .check_im_send_allowed("c1", "G1", 60, 3, Some("r1"))
                .is_ok()
        );
        assert!(
            bridge
                .check_im_send_allowed("c1", "G1", 60, 3, Some("r2"))
                .is_err()
        );
        bridge.record_bot_send("c1", "G1", true, Some("r1"));
        bridge.record_bot_send("c1", "G1", true, Some("r1"));
        assert!(
            bridge
                .check_im_send_allowed("c1", "G1", 60, 3, Some("r1"))
                .is_err()
        );
    }
}
