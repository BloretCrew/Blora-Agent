// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Session-scoped browser state, edit journal, and human action trace.

use crate::types::{BrowserState, Bundle, HumanAction, VisualOp, now_ms};
use std::path::PathBuf;

#[derive(Clone, Debug, Default)]
pub struct Journal {
    pub ops: Vec<VisualOp>,
    pub trace: Vec<HumanAction>,
    pub bundles: Vec<Bundle>,
    pub op_seq: u64,
    pub trace_seq: u64,
}

impl Journal {
    pub fn next_op_seq(&mut self) -> u64 {
        self.op_seq += 1;
        self.op_seq
    }

    pub fn next_trace_seq(&mut self) -> u64 {
        self.trace_seq += 1;
        self.trace_seq
    }

    pub fn add_op(&mut self, mut op: VisualOp) -> VisualOp {
        op.seq = self.next_op_seq();
        if op.created_at == 0 {
            op.created_at = now_ms();
        }
        self.ops.push(op.clone());
        op
    }

    pub fn find_op(&self, id: &str) -> Option<&VisualOp> {
        self.ops.iter().find(|op| op.id == id)
    }

    pub fn find_op_mut(&mut self, id: &str) -> Option<&mut VisualOp> {
        self.ops.iter_mut().find(|op| op.id == id)
    }

    pub fn pending_ops(&self) -> Vec<VisualOp> {
        self.ops
            .iter()
            .filter(|op| !matches!(op.status.as_str(), "applied" | "rejected" | "reverted"))
            .cloned()
            .collect()
    }

    pub fn sent_ops(&self) -> Vec<VisualOp> {
        self.ops
            .iter()
            .filter(|op| op.status == "sent")
            .cloned()
            .collect()
    }

    pub fn add_trace(&mut self, mut action: HumanAction) -> HumanAction {
        action.seq = self.next_trace_seq();
        if action.ts == 0 {
            action.ts = now_ms();
        }
        self.trace.push(action.clone());
        if self.trace.len() > 200 {
            let overflow = self.trace.len() - 200;
            self.trace.drain(0..overflow);
        }
        action
    }

    pub fn mark_ops(&mut self, ids: &[String], status: &str, note: Option<&str>) -> Vec<VisualOp> {
        let mut changed = Vec::new();
        for op in &mut self.ops {
            if ids.is_empty() || ids.iter().any(|id| id == &op.id) {
                if matches!(op.status.as_str(), "draft" | "sent" | "stale") {
                    op.status = status.to_owned();
                    if let Some(note) = note {
                        op.note = Some(note.to_owned());
                    }
                    changed.push(op.clone());
                }
            }
        }
        changed
    }
}

#[derive(Debug)]
pub struct SessionShared {
    pub state: BrowserState,
    pub journal: Journal,
    pub workspace: PathBuf,
    pub allowed_private_origins: Vec<String>,
    pub trace_recording: bool,
    pub agent_busy: bool,
}

impl SessionShared {
    pub fn new(session_id: &str, workspace: PathBuf) -> Self {
        Self {
            state: BrowserState {
                session_id: session_id.to_owned(),
                status: "idle".to_owned(),
                url: String::new(),
                title: String::new(),
                viewport: Default::default(),
                can_go_back: false,
                can_go_forward: false,
                tabs: Vec::new(),
                agent_busy: false,
            },
            journal: Journal::default(),
            workspace,
            allowed_private_origins: Vec::new(),
            trace_recording: true,
            agent_busy: false,
        }
    }
}
