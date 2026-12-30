// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Keyboard routing for the right-panel file workspace.

use super::files::{MediaKind, SEEK_STEP_MS};
use super::{
    Action, DocumentPicker, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MediaRequest,
    RightPanel, Tab,
};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

pub(super) fn pending_leave_allows_action(action: Option<&Action>) -> bool {
    matches!(action, Some(Action::FileConfirm(_) | Action::FileCancel))
}

impl RightPanel {
    pub(super) fn files_event(&mut self, event: &Event) -> bool {
        if let Event::Key(key) = event {
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('s') {
                self.files.save();
                return true;
            }
            if key.code == KeyCode::Esc {
                if self.video_fullscreen() {
                    self.files.video_fullscreen = false;
                    self.redraw_requested.set(true);
                } else {
                    self.files.back();
                }
                return true;
            }
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                self.files.copy_selection();
                return true;
            }
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('x') {
                self.files.cut_selection();
                return true;
            }
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('v') {
                self.files.paste_clipboard();
                return true;
            }
            if (key.code == KeyCode::Tab && key.modifiers.contains(KeyModifiers::SHIFT))
                || key.code == KeyCode::BackTab
            {
                let editor_focused = self.editor_focused();
                if let Some(editor) = self.files.editor.as_mut().filter(|_| editor_focused) {
                    editor.indent_lines(true);
                    return true;
                }
                return false;
            }
            if self.files.media.is_some()
                && matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
                && self.media_key_event(*key)
            {
                return true;
            }
        }
        if self.files.editor.is_none() {
            if let Event::Key(key) = event
                && key.code == KeyCode::BackTab
            {
                return false;
            }
        }
        if self.files.editor.is_some() {
            self.files.edit_from_event(event);
            self.files.reveal_cursor(self.editor_area.get());
        } else if let Event::Key(key) = event {
            let page = self
                .area
                .get()
                .map(|area| area.height.saturating_sub(6) as usize)
                .unwrap_or(10)
                .max(1);
            let preview = self.files.preview_path.is_some();
            let delta = match key.code {
                KeyCode::Up => -1,
                KeyCode::Down => 1,
                KeyCode::PageUp => -(page as isize),
                KeyCode::PageDown => page as isize,
                _ => 0,
            };
            if preview {
                self.files.navigate_preview(key.code, page);
            } else {
                self.files.move_selection(delta);
            }
            match key.code {
                KeyCode::Home | KeyCode::End | KeyCode::Left | KeyCode::Right if !preview => {
                    self.files.navigate_explorer(key.code)
                }
                KeyCode::Char('r') => self.files.refresh(),
                KeyCode::Enter if !preview => self.files.open(self.files.selected),
                KeyCode::Backspace | KeyCode::Esc => self.files.back(),
                _ => {}
            }
        }
        self.files.editor.is_some()
            || !matches!(event, Event::Key(key) if key.code == KeyCode::BackTab)
    }

    pub(super) fn file_mouse_drag_event(&mut self, mouse: &MouseEvent) -> bool {
        if matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left)) {
            self.editor_dragging = false;
        }
        if self.editor_dragging
            && matches!(mouse.kind, MouseEventKind::Drag(MouseButton::Left))
            && self.active == Tab::Files
            && self.files.pending_leave.is_none()
        {
            if let Some(area) = self.editor_area.get() {
                self.files
                    .drag_editor_selection(area, mouse.column, mouse.row);
            }
            return true;
        }
        false
    }

    pub(super) fn begin_file_editor_mouse_selection(&mut self, mouse: &MouseEvent) {
        let area = self.editor_area.get().expect("checked editor area");
        self.focused = true;
        self.explorer_focused = false;
        let row = mouse.row.saturating_sub(area.y) as usize + self.files.scroll;
        let column = mouse.column.saturating_sub(area.x) as usize + self.files.horizontal;
        let shift = mouse.modifiers.contains(KeyModifiers::SHIFT);
        let now = std::time::Instant::now();
        let clicks = if !shift
            && let Some((at, last_col, last_row, count)) = self.editor_last_click
            && now.duration_since(at) <= std::time::Duration::from_millis(400)
            && last_col == mouse.column
            && last_row == mouse.row
        {
            (count % 3) + 1
        } else {
            1
        };
        self.editor_last_click = Some((now, mouse.column, mouse.row, clicks));
        if let Some(editor) = self.files.editor.as_mut() {
            editor.begin_mouse_selection(row, column, shift);
            if clicks == 2 {
                if let Some((start, end)) = editor.word_at(editor.cursor()) {
                    editor.select(start, end);
                }
                self.editor_dragging = false;
            } else if clicks == 3 {
                let (start, end) = editor.line_bounds_at(editor.cursor());
                editor.select(start, end);
                self.editor_dragging = false;
            } else {
                self.editor_dragging = true;
            }
        }
    }

    pub(super) fn file_mouse_scroll_event(&mut self, column: u16, row: u16, delta: isize) -> bool {
        if self.active != Tab::Files {
            return false;
        }
        if self
            .explorer_area
            .get()
            .is_some_and(|area| area.contains((column, row).into()))
        {
            self.files.scroll_at(delta, false, true);
        } else if self.files.editor.is_some() {
            let editor_hit = self
                .editor_area
                .get()
                .is_some_and(|area| area.contains((column, row).into()));
            if editor_hit {
                self.files.scroll_at(delta, true, false);
            }
        } else if self.files.media.is_some() {
            if let Some(video) = self.files.video.as_mut() {
                video.seek(delta as i64 * 1000);
                self.redraw_requested.set(true);
            }
        } else {
            self.files.scroll_at(delta, false, false);
        }
        true
    }

    pub(crate) fn video_fullscreen(&self) -> bool {
        self.active == Tab::Files
            && self.files.video_fullscreen
            && self
                .files
                .media
                .as_ref()
                .is_some_and(|media| media.kind == MediaKind::Video)
    }

    pub(super) fn handle_video_fullscreen_click(&mut self, column: u16, row: u16) -> bool {
        if !self.video_fullscreen() {
            return false;
        }
        match self.hit_action_at(column, row) {
            Some(Action::MediaToggle) => self.toggle_media_playback(),
            Some(Action::MediaSeek(delta)) => self.seek_media(delta),
            Some(Action::MediaReplay) => self.replay_media(),
            Some(Action::MediaExternal) => self.open_media_external(),
            Some(Action::MediaChrome) => {}
            _ => {
                self.files.video_fullscreen = false;
                self.redraw_requested.set(true);
            }
        }
        true
    }

    pub(super) fn seek_media(&mut self, delta_ms: i64) {
        if let Some(video) = self.files.video.as_mut() {
            video.seek(delta_ms);
            self.redraw_requested.set(true);
        }
    }

    pub(super) fn replay_media(&mut self) {
        if let Some(video) = self.files.video.as_mut() {
            video.replay();
            self.redraw_requested.set(true);
        }
    }

    pub(super) fn toggle_media_playback(&mut self) {
        if self.files.media.is_none() {
            return;
        }
        if self
            .files
            .media
            .as_ref()
            .is_some_and(|media| media.kind == MediaKind::Image)
        {
            if self.files.gif.is_none() {
                self.files.ensure_media_video();
            }
            if let Some(gif) = self.files.gif.as_mut() {
                gif.toggle_pause(std::time::Instant::now());
                self.redraw_requested.set(true);
            }
            return;
        }
        if self.files.video.is_none() {
            self.files.ensure_media_video();
        }
        let mut failed = false;
        if let Some(video) = self.files.video.as_mut() {
            video.toggle_pause();
            failed = video.error.is_some() && !video.is_playing();
            self.redraw_requested.set(true);
        }
        if failed {
            self.open_media_external();
        }
    }

    pub(super) fn request_media_zoom(&mut self) {
        let Some(media) = self.files.media.as_ref() else {
            return;
        };
        if media.kind != MediaKind::Image {
            return;
        }
        let label = self
            .files
            .preview_path
            .as_ref()
            .and_then(|path| path.file_name())
            .or_else(|| media.path.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.pending_media_request = Some(MediaRequest::Zoom {
            path: media.path.clone(),
            label,
        });
    }

    pub(super) fn toggle_video_fullscreen(&mut self) {
        if self
            .files
            .media
            .as_ref()
            .is_some_and(|media| media.kind == MediaKind::Video)
        {
            self.files.video_fullscreen = !self.files.video_fullscreen;
            self.redraw_requested.set(true);
        }
    }

    pub(super) fn open_media_external(&mut self) {
        let Some(media) = self.files.media.as_ref() else {
            return;
        };
        let path = media.path.clone();
        let label = match media.kind {
            MediaKind::Image if crate::video::is_gif_path(&media.path) => "动图",
            MediaKind::Image => "图片",
            MediaKind::Video => "视频",
            MediaKind::Audio => "音频",
        };
        match crate::video::open_external(&path) {
            Ok(()) => self.files.message = format!("正在外部播放器中打开{label}"),
            Err(error) => self.files.message = error,
        }
        self.redraw_requested.set(true);
    }

    pub(super) fn media_key_event(&mut self, key: KeyEvent) -> bool {
        if key.modifiers.contains(KeyModifiers::CONTROL)
            || key.modifiers.contains(KeyModifiers::ALT)
        {
            return false;
        }
        let Some(media) = self.files.media.as_ref() else {
            return false;
        };
        let kind = media.kind;
        if self.video_fullscreen() {
            match key.code {
                KeyCode::Esc | KeyCode::Backspace => {
                    self.files.video_fullscreen = false;
                    self.redraw_requested.set(true);
                    return true;
                }
                KeyCode::Char('f' | 'F') => {
                    self.toggle_video_fullscreen();
                    return true;
                }
                _ => {}
            }
        }
        match key.code {
            KeyCode::Esc | KeyCode::Backspace => {
                self.files.back();
                true
            }
            KeyCode::Char(' ') => match kind {
                MediaKind::Video => {
                    self.toggle_media_playback();
                    true
                }
                MediaKind::Image if self.files.gif.is_some() => {
                    self.toggle_media_playback();
                    true
                }
                MediaKind::Audio => {
                    self.open_media_external();
                    true
                }
                _ => false,
            },
            KeyCode::Enter => match kind {
                MediaKind::Video => {
                    self.toggle_media_playback();
                    true
                }
                MediaKind::Audio => {
                    self.open_media_external();
                    true
                }
                MediaKind::Image => {
                    self.request_media_zoom();
                    true
                }
            },
            KeyCode::Left | KeyCode::Right if kind == MediaKind::Video => {
                let delta = if key.code == KeyCode::Left {
                    -SEEK_STEP_MS
                } else {
                    SEEK_STEP_MS
                };
                if let Some(video) = self.files.video.as_mut() {
                    video.seek(delta);
                    self.redraw_requested.set(true);
                }
                true
            }
            KeyCode::Char('r') if kind == MediaKind::Video => {
                if let Some(video) = self.files.video.as_mut() {
                    video.replay();
                    self.redraw_requested.set(true);
                }
                true
            }
            KeyCode::Char('f') if kind == MediaKind::Video => {
                self.toggle_video_fullscreen();
                true
            }
            KeyCode::Char('o') if kind != MediaKind::Image => {
                self.open_media_external();
                true
            }
            _ => false,
        }
    }

    pub(super) fn file_modal_key_event(&mut self, event: &Event) -> bool {
        if self.active != Tab::Files {
            return false;
        }
        if self.files.pending_leave.is_some() {
            if let Event::Key(key) = event
                && matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
            {
                match key.code {
                    KeyCode::Char('s') => self.confirm_file_leave(true),
                    KeyCode::Char('d') => self.confirm_file_leave(false),
                    KeyCode::Char('c') | KeyCode::Esc => self.files.cancel_leave(),
                    _ => {}
                }
            }
            return true;
        }
        let Event::Key(key) = event else {
            return false;
        };
        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            return false;
        }
        if key.code == KeyCode::F(4)
            || matches!(key.code, KeyCode::Char('f' | 'F'))
                && key
                    .modifiers
                    .contains(KeyModifiers::CONTROL | KeyModifiers::SHIFT)
        {
            let picker =
                DocumentPicker::search_with_wake(&self.files, self.background_wake.clone());
            self.document_picker = Some(picker);
            return true;
        }
        if key.code == KeyCode::Char('p') && key.modifiers.contains(KeyModifiers::CONTROL) {
            let picker =
                DocumentPicker::workspace_with_wake(&self.files, self.background_wake.clone());
            self.document_picker = Some(picker);
            return true;
        }
        false
    }

    pub(super) fn pending_leave_allows_mouse_action(&self, column: u16, row: u16) -> bool {
        pending_leave_allows_action(self.hit_action_at(column, row).as_ref())
    }

    pub(super) fn file_key_event(&mut self, key: KeyEvent) -> bool {
        if self.active != Tab::Files {
            return false;
        }
        if key.code == KeyCode::F(5) && self.files.editor.is_some() {
            self.files.compare_disk();
            return true;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            if key.code == KeyCode::Char('w')
                && let Some(index) = self.files.active_document
                && let Some(document) = self.files.documents.get(index)
            {
                let path = document.path.clone();
                self.files.request_close_document(path);
                return true;
            }
            if matches!(
                key.code,
                KeyCode::Char('p' | 'g') | KeyCode::Tab | KeyCode::BackTab
            ) {
                if matches!(
                    key.code,
                    KeyCode::Char('p') | KeyCode::Tab | KeyCode::BackTab
                ) && !self.files.documents.is_empty()
                {
                    let count = self.files.documents.len();
                    let current = self.files.active_document.unwrap_or(0);
                    let next = if key.modifiers.contains(KeyModifiers::SHIFT)
                        || key.code == KeyCode::BackTab
                    {
                        (current + count - 1) % count
                    } else {
                        (current + 1) % count
                    };
                    self.files.activate_document(next);
                    return true;
                }
                if key.code == KeyCode::Char('g') && self.files.editor.is_some() {
                    self.files.editor.as_mut().unwrap().key(key);
                    return true;
                }
            }
        }
        if key.code == KeyCode::F(11) {
            self.transitions.toggle_editor(
                self.reduce_motion,
                &mut self.editor_focus,
                std::time::Instant::now(),
            );
            return true;
        }
        if key.code == KeyCode::F(6) {
            if self.explorer_area.get().is_some() {
                self.explorer_focused = !self.explorer_focused;
            } else {
                self.files.show_explorer();
            }
            return true;
        }
        if self.explorer_focused && self.explorer_area.get().is_none() {
            self.explorer_focused = false;
        }
        if self.explorer_focused {
            self.files.navigate_explorer(key.code);
            match key.code {
                KeyCode::Enter => {
                    self.explorer_focused = self.files.select_in_explorer(self.files.selected);
                }
                KeyCode::Esc => self.explorer_focused = false,
                _ => {}
            }
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_leave_only_allows_explicit_confirmation_actions() {
        assert!(pending_leave_allows_action(Some(&Action::FileConfirm(
            true
        ))));
        assert!(pending_leave_allows_action(Some(&Action::FileConfirm(
            false
        ))));
        assert!(pending_leave_allows_action(Some(&Action::FileCancel)));
        assert!(!pending_leave_allows_action(None));
        assert!(!pending_leave_allows_action(Some(&Action::FileSave)));
        assert!(!pending_leave_allows_action(Some(&Action::Close(
            Tab::Files
        ))));
    }
}
