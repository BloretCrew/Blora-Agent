// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use crate::Runtime;
use blora_types::Result;

impl Runtime {
    pub fn tui_editor_workspace(&self, workspace: &str) -> Result<Option<String>> {
        self.store.tui_editor_workspace(workspace)
    }
    pub fn set_tui_editor_workspace(&self, workspace: &str, state: &str) -> Result<()> {
        self.store.set_tui_editor_workspace(workspace, state)
    }
    pub fn tui_reduce_motion(&self) -> Result<bool> {
        self.store.tui_reduce_motion()
    }
    pub fn set_tui_reduce_motion(&self, enabled: bool) -> Result<()> {
        self.store.set_tui_reduce_motion(enabled)
    }
    pub fn tui_message_roles(&self) -> Result<bool> {
        self.store.tui_message_roles()
    }

    pub fn set_tui_message_roles(&self, enabled: bool) -> Result<()> {
        self.store.set_tui_message_roles(enabled)
    }

    pub fn tui_sidebar_mode(&self) -> Result<String> {
        self.store.tui_sidebar_mode()
    }

    pub fn set_tui_sidebar_mode(&self, mode: &str) -> Result<()> {
        self.store.set_tui_sidebar_mode(mode)
    }

    pub fn tui_sidebar_attention_scope(&self) -> Result<String> {
        self.store.tui_sidebar_attention_scope()
    }

    pub fn set_tui_sidebar_attention_scope(&self, scope: &str) -> Result<()> {
        self.store.set_tui_sidebar_attention_scope(scope)
    }

    pub fn set_session_pinned(
        &self,
        session_id: &blora_types::SessionId,
        pinned: bool,
    ) -> Result<()> {
        self.store.set_session_pinned(session_id, pinned)
    }
}
