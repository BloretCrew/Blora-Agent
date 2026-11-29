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
}
