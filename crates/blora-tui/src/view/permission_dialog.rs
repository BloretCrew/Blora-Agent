// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Permission dialog state transitions and user-facing mode descriptions.

use crate::i18n;
use blora_policy::PermissionMode;

#[derive(Clone, Debug)]
pub struct PermissionDialog {
    pub selected: usize,
    pub confirm_bypass: bool,
    pub fullscreen: bool,
    pub minimized: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PermissionAction {
    None,
    Close,
    Apply(PermissionMode),
}

impl PermissionDialog {
    pub fn hover(&mut self, index: usize) {
        if !self.minimized && !self.confirm_bypass && index < PermissionMode::ALL.len() {
            self.selected = index;
        }
    }

    pub fn bypass_warning() -> Self {
        let mut dialog = Self::new(PermissionMode::Yolo);
        dialog.confirm_bypass = true;
        dialog
    }

    pub fn select(&mut self, index: usize) -> PermissionAction {
        if self.confirm_bypass || index >= PermissionMode::ALL.len() {
            return PermissionAction::None;
        }
        self.selected = index;
        let mode = PermissionMode::ALL[index];
        if mode == PermissionMode::Yolo {
            self.confirm_bypass = true;
            PermissionAction::None
        } else {
            PermissionAction::Apply(mode)
        }
    }

    pub fn new(current: PermissionMode) -> Self {
        Self {
            confirm_bypass: false,
            selected: PermissionMode::ALL
                .iter()
                .position(|mode| *mode == current)
                .unwrap_or(0),
            fullscreen: false,
            minimized: false,
        }
    }

    pub fn key(&mut self, key: crossterm::event::KeyCode) -> PermissionAction {
        use crossterm::event::KeyCode;
        if key == KeyCode::Esc {
            return PermissionAction::Close;
        }
        if self.minimized {
            if key == KeyCode::Enter {
                self.minimized = false;
            }
            return PermissionAction::None;
        }
        if self.confirm_bypass {
            return match key {
                KeyCode::Char('y') => PermissionAction::Apply(PermissionMode::Yolo),
                KeyCode::Char('n') => PermissionAction::Close,
                _ => PermissionAction::None,
            };
        }
        match key {
            KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down => self.selected = (self.selected + 1).min(PermissionMode::ALL.len() - 1),
            KeyCode::Enter => return self.select(self.selected),
            _ => {}
        }
        PermissionAction::None
    }
}

pub(crate) fn permission_description(mode: PermissionMode) -> String {
    let (key, fallback) = match mode {
        PermissionMode::Plan => (
            "permission.plan.description",
            "只读探索；仅可写 .blora/plan.md，禁止修改命令",
        ),
        PermissionMode::Ask => (
            "permission.default.description",
            "文件写入与修改命令均需确认",
        ),
        PermissionMode::AutoEdit => (
            "permission.accept_edits.description",
            "工作区文件编辑免确认；修改命令仍需确认",
        ),
        PermissionMode::Auto => (
            "permission.auto.description",
            "允许工作区编辑；符合条件的操作独立审核，不确定时转人工确认",
        ),
        PermissionMode::Yolo => (
            "permission.bypass.description",
            "跳过所有审批（含危险命令）；硬性网络与沙盒限制保留",
        ),
    };
    i18n::tr(key, fallback)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_keyboard_confirm_cancel_and_minimize() {
        use crossterm::event::KeyCode;
        for (index, mode) in PermissionMode::ALL.iter().enumerate() {
            let mut dialog = PermissionDialog::new(*mode);
            assert_eq!(dialog.selected, index);
            if *mode == PermissionMode::Yolo {
                assert_eq!(dialog.key(KeyCode::Enter), PermissionAction::None);
                assert!(dialog.confirm_bypass);
                assert_eq!(dialog.key(KeyCode::Enter), PermissionAction::None);
                assert_eq!(dialog.select(index), PermissionAction::None);
                assert_eq!(
                    dialog.key(KeyCode::Char('y')),
                    PermissionAction::Apply(*mode)
                );
            } else {
                assert_eq!(dialog.key(KeyCode::Enter), PermissionAction::Apply(*mode));
            }
            assert_eq!(dialog.key(KeyCode::Esc), PermissionAction::Close);
            dialog.minimized = true;
            assert_eq!(dialog.key(KeyCode::Down), PermissionAction::None);
            assert_eq!(dialog.selected, index);
            assert_eq!(dialog.key(KeyCode::Enter), PermissionAction::None);
            assert!(!dialog.minimized);
        }
        let mut dialog = PermissionDialog::new(PermissionMode::Ask);
        dialog.key(KeyCode::Up);
        assert_eq!(dialog.selected, 0);
        for _ in 0..10 {
            dialog.key(KeyCode::Down);
        }
        assert_eq!(dialog.selected, PermissionMode::ALL.len() - 1);
    }

    #[test]
    fn bypass_warning_rejects_enter_and_mouse_selection() {
        let mut dialog = PermissionDialog::bypass_warning();
        assert_eq!(
            dialog.key(crossterm::event::KeyCode::Enter),
            PermissionAction::None
        );
        assert_eq!(
            dialog.key(crossterm::event::KeyCode::Char('n')),
            PermissionAction::Close
        );
        assert_eq!(dialog.select(0), PermissionAction::None);
    }

    #[test]
    fn mouse_selection_uses_the_same_bypass_confirmation_gate() {
        let mut dialog = PermissionDialog::new(PermissionMode::Ask);
        for mode in [PermissionMode::Auto, PermissionMode::Plan] {
            let index = PermissionDialog::new(mode).selected;
            assert_eq!(dialog.select(index), PermissionAction::Apply(mode));
        }
        let mut bypass = PermissionDialog::new(PermissionMode::Ask);
        assert_eq!(
            bypass.select(PermissionDialog::new(PermissionMode::Yolo).selected),
            PermissionAction::None
        );
        assert!(bypass.confirm_bypass);
        assert_eq!(
            bypass.key(crossterm::event::KeyCode::Char('y')),
            PermissionAction::Apply(PermissionMode::Yolo)
        );
    }

    #[test]
    fn hover_selection_respects_minimize_confirmation_and_bounds() {
        let mut dialog = PermissionDialog::new(PermissionMode::Ask);
        dialog.hover(0);
        assert_eq!(dialog.selected, 0);
        dialog.minimized = true;
        dialog.hover(1);
        assert_eq!(dialog.selected, 0);
        dialog.minimized = false;
        dialog.confirm_bypass = true;
        dialog.hover(1);
        assert_eq!(dialog.selected, 0);
        dialog.confirm_bypass = false;
        dialog.hover(PermissionMode::ALL.len());
        assert_eq!(dialog.selected, 0);
    }
}
