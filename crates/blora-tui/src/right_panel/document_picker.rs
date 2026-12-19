// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Workspace quick-open and content-search overlay.

use super::{Action, CancelToken, Files, KeyCode, PathBuf, Receiver, Theme, mpsc, thread};
use crate::event_pump::WakeSender;
use ratatui::{Frame, layout::Rect, style::Modifier, widgets::Paragraph};
use std::cell::RefCell;
use std::path::Path;

struct MatchCache {
    query: String,
    root: PathBuf,
    documents_len: usize,
    documents_fingerprint: u64,
    paths_version: u64,
    paths_fingerprint: u64,
    content_mode: bool,
    results_version: u64,
    results_fingerprint: u64,
    indices: Vec<usize>,
}

fn path_list_fingerprint<'a>(paths: impl Iterator<Item = &'a Path>) -> (usize, u64) {
    let mut len = 0usize;
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for path in paths {
        len += 1;
        for byte in path.to_string_lossy().as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    (len, hash)
}

pub(super) struct DocumentPicker {
    pub(super) query: String,
    pub(super) query_cursor: usize,
    pub(super) search_options: super::quick_open::SearchOptions,
    pub(super) selected: usize,
    paths: Vec<PathBuf>,
    pending: Option<Receiver<Vec<PathBuf>>>,
    pub(super) content_mode: bool,
    pub(super) results: Vec<super::quick_open::SearchMatch>,
    search_pending: Option<Receiver<super::quick_open::SearchReport>>,
    summary: String,
    search_error: Option<String>,
    pub(super) searched: bool,
    cancel: CancelToken,
    pub(super) root: PathBuf,
    wake: Option<WakeSender>,
    paths_version: u64,
    results_version: u64,
    match_cache: RefCell<Option<MatchCache>>,
}

impl Default for DocumentPicker {
    fn default() -> Self {
        Self {
            query: String::new(),
            query_cursor: 0,
            search_options: Default::default(),
            selected: 0,
            paths: Vec::new(),
            pending: None,
            content_mode: false,
            results: Vec::new(),
            search_pending: None,
            summary: String::new(),
            search_error: None,
            searched: false,
            cancel: CancelToken::new(),
            root: PathBuf::new(),
            wake: None,
            paths_version: 0,
            results_version: 0,
            match_cache: RefCell::new(None),
        }
    }
}
impl DocumentPicker {
    pub(super) fn set_wake(&mut self, wake: Option<WakeSender>) {
        self.wake = wake;
    }

    pub(super) fn open_document(&self, files: &mut Files, index: usize) {
        let line = if self.content_mode {
            self.results.get(index).map(|result| result.line)
        } else {
            None
        };
        let Some(path) = self.path_ref(files, index) else {
            return;
        };
        files.open_search_result(path.to_path_buf(), line);
    }

    pub(super) fn toggle_option_at(&mut self, option: u8) {
        self.toggle_option(option);
    }

    pub(super) fn scroll_selection(&mut self, files: &Files, delta: isize) {
        let count = self.matches(files).len();
        self.selected = self
            .selected
            .saturating_add_signed(delta)
            .min(count.saturating_sub(1));
    }

    pub(super) fn handle_key(&mut self, files: &Files, key: crossterm::event::KeyEvent) {
        if !matches!(
            key.kind,
            crossterm::event::KeyEventKind::Press | crossterm::event::KeyEventKind::Repeat
        ) {
            return;
        }
        let matches = self.matches(files);
        match key.code {
            KeyCode::F(7) if self.content_mode => self.toggle_option(2),
            KeyCode::F(2) if self.content_mode => self.toggle_option(0),
            KeyCode::F(3) if self.content_mode => self.toggle_option(1),
            KeyCode::Esc => self.cancel.cancel(),
            KeyCode::Enter if self.content_mode && !self.searched => self.submit(files),
            KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Home
                if key
                    .modifiers
                    .contains(crossterm::event::KeyModifiers::CONTROL) =>
            {
                self.selected = 0;
            }
            KeyCode::End
                if key
                    .modifiers
                    .contains(crossterm::event::KeyModifiers::CONTROL) =>
            {
                self.selected = matches.len().saturating_sub(1);
            }
            KeyCode::PageUp => self.selected = self.selected.saturating_sub(8),
            KeyCode::PageDown => {
                self.selected = (self.selected + 8).min(matches.len().saturating_sub(1));
            }
            KeyCode::Down => {
                self.selected = (self.selected + 1).min(matches.len().saturating_sub(1));
            }
            KeyCode::Backspace
            | KeyCode::Delete
            | KeyCode::Left
            | KeyCode::Right
            | KeyCode::Home
            | KeyCode::End => self.edit_query(key.code, None),
            KeyCode::Char(ch)
                if !key.modifiers.intersects(
                    crossterm::event::KeyModifiers::CONTROL | crossterm::event::KeyModifiers::ALT,
                ) =>
            {
                self.edit_query(KeyCode::Char(ch), None);
            }
            _ => {}
        }
    }

    pub(super) fn toggle_option(&mut self, option: u8) {
        match option {
            0 => self.search_options.ignore_case = !self.search_options.ignore_case,
            1 => self.search_options.whole_word = !self.search_options.whole_word,
            2 => self.search_options.regex = !self.search_options.regex,
            _ => return,
        }
        self.edited();
    }
    pub(super) fn search(files: &Files) -> Self {
        Self::search_with_wake(files, None)
    }

    pub(super) fn search_with_wake(files: &Files, wake: Option<WakeSender>) -> Self {
        let mut picker = Self::default();
        picker.root = files.root.clone();
        picker.content_mode = true;
        picker.wake = wake.clone();
        picker
    }
    pub(super) fn search_running(&self) -> bool {
        self.search_pending.is_some()
    }
    pub(super) fn submit(&mut self, files: &Files) {
        self.cancel.cancel();
        self.cancel = CancelToken::new();
        self.results.clear();
        self.summary.clear();
        self.search_error = None;
        self.selected = 0;
        self.searched = true;
        self.match_cache.get_mut().take();
        let root = self.root.clone();
        let query = self.query.clone();
        let options = self.search_options;
        let drafts = files
            .documents
            .iter()
            .enumerate()
            .filter_map(|(index, doc)| {
                let editor = if files.active_document == Some(index) {
                    files.editor.as_ref()
                } else {
                    doc.editor.as_ref()
                };
                editor.map(|editor| (doc.path.clone(), editor.text().to_owned()))
            })
            .collect();
        let cancel = self.cancel.clone();
        let wake = self.wake.clone();
        let (tx, rx) = mpsc::channel();
        self.search_pending = thread::Builder::new()
            .name("blora-content-search".into())
            .spawn(move || {
                let results =
                    super::quick_open::search_options(&root, &query, drafts, &cancel, options);
                if !cancel.is_cancelled() {
                    let _ = tx.send(results);
                }
                if let Some(wake) = wake {
                    wake.notify();
                }
            })
            .ok()
            .map(|_| rx);
    }
    pub(super) fn edited(&mut self) {
        self.search_error = None;
        self.selected = 0;
        self.summary.clear();
        if self.content_mode {
            self.cancel.cancel();
            self.search_pending = None;
            self.results.clear();
            self.searched = false;
        }
        self.match_cache.get_mut().take();
    }
    pub(super) fn edit_query(&mut self, code: KeyCode, paste: Option<&str>) {
        self.query_cursor = self.query_cursor.min(self.query.len());
        if let Some(text) = paste {
            self.query.insert_str(self.query_cursor, text);
            self.query_cursor += text.len();
            self.edited();
            return;
        }
        match code {
            KeyCode::Left => {
                self.query_cursor = self.query[..self.query_cursor]
                    .char_indices()
                    .next_back()
                    .map_or(0, |(at, _)| at)
            }
            KeyCode::Right => {
                self.query_cursor += self.query[self.query_cursor..]
                    .chars()
                    .next()
                    .map_or(0, char::len_utf8)
            }
            KeyCode::Home => self.query_cursor = 0,
            KeyCode::End => self.query_cursor = self.query.len(),
            KeyCode::Backspace if self.query_cursor > 0 => {
                let at = self.query[..self.query_cursor]
                    .char_indices()
                    .next_back()
                    .unwrap()
                    .0;
                self.query.replace_range(at..self.query_cursor, "");
                self.query_cursor = at;
                self.edited();
            }
            KeyCode::Delete if self.query_cursor < self.query.len() => {
                let end = self.query_cursor
                    + self.query[self.query_cursor..]
                        .chars()
                        .next()
                        .unwrap()
                        .len_utf8();
                self.query.replace_range(self.query_cursor..end, "");
                self.edited();
            }
            KeyCode::Char(ch) => {
                self.query.insert(self.query_cursor, ch);
                self.query_cursor += ch.len_utf8();
                self.edited();
            }
            _ => {}
        }
    }
    pub(super) fn workspace(files: &Files) -> Self {
        Self::workspace_with_wake(files, None)
    }

    pub(super) fn workspace_with_wake(files: &Files, wake: Option<WakeSender>) -> Self {
        let mut picker = Self::default();
        picker.root = files.root.clone();
        picker.wake = wake.clone();
        let root = files.root.clone();
        let cancel = picker.cancel.clone();
        let (tx, rx) = mpsc::channel();
        if thread::Builder::new()
            .name("blora-file-index".into())
            .spawn(move || {
                let paths = super::quick_open::scan(&root, &cancel);
                if !cancel.is_cancelled() {
                    let _ = tx.send(paths);
                }
                if let Some(wake) = wake {
                    wake.notify();
                }
            })
            .is_ok()
        {
            picker.pending = Some(rx);
        }
        picker
    }
    pub(super) fn sync(&mut self) {
        if let Some(receiver) = &self.search_pending {
            match receiver.try_recv() {
                Ok(results) => {
                    self.search_error = results.error;
                    self.summary = format!(
                        "{}行 / {}文件 · 跳过{}{}",
                        results.matches.len(),
                        results.searched,
                        results.skipped,
                        if results.limited {
                            " · 结果不完整"
                        } else {
                            ""
                        }
                    );
                    self.results = results.matches;
                    self.results_version = self.results_version.wrapping_add(1);
                    self.search_pending = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.search_pending = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(receiver) = &self.pending {
            match receiver.try_recv() {
                Ok(paths) => {
                    self.paths = paths;
                    self.paths_version = self.paths_version.wrapping_add(1);
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.pending = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
    }
    pub(super) fn path_ref<'a>(&'a self, files: &'a Files, index: usize) -> Option<&'a Path> {
        if self.content_mode {
            return self.results.get(index).map(|result| result.path.as_path());
        }
        if index < files.documents.len() {
            Some(files.documents[index].path.as_path())
        } else {
            self.paths
                .get(index - files.documents.len())
                .map(PathBuf::as_path)
        }
    }

    pub(super) fn path(&self, files: &Files, index: usize) -> Option<PathBuf> {
        self.path_ref(files, index).map(Path::to_path_buf)
    }

    pub(super) fn matches(&self, files: &Files) -> Vec<usize> {
        let (documents_len, documents_fingerprint) = path_list_fingerprint(
            files
                .documents
                .iter()
                .map(|document| document.path.as_path()),
        );
        let results_fingerprint = if self.content_mode {
            path_list_fingerprint(self.results.iter().map(|result| result.path.as_path())).1
        } else {
            0
        };
        let paths_fingerprint = if self.content_mode {
            0
        } else {
            path_list_fingerprint(self.paths.iter().map(PathBuf::as_path)).1
        };
        let mut cache = self.match_cache.borrow_mut();
        if let Some(cached) = cache.as_ref()
            && cached.query == self.query
            && cached.root == files.root
            && cached.paths_version == self.paths_version
            && cached.paths_fingerprint == paths_fingerprint
            && cached.content_mode == self.content_mode
            && cached.results_version == self.results_version
            && cached.results_fingerprint == results_fingerprint
            && cached.documents_len == documents_len
            && cached.documents_fingerprint == documents_fingerprint
        {
            return cached.indices.clone();
        }
        let query_lower = self.query.trim().to_lowercase();
        let mut indices = Vec::new();
        if self.content_mode {
            indices.extend(0..self.results.len());
        } else {
            let mut ranked = Vec::new();
            let documents: std::collections::HashSet<&Path> = files
                .documents
                .iter()
                .map(|document| document.path.as_path())
                .collect();
            for (index, document) in files.documents.iter().enumerate() {
                let relative = document
                    .path
                    .strip_prefix(&files.root)
                    .unwrap_or(&document.path);
                if let Some(score) = super::quick_open::score_lowered(relative, &query_lower) {
                    ranked.push((score, false, index));
                }
            }
            for (path_index, path) in self.paths.iter().enumerate() {
                if documents.contains(path.as_path()) {
                    continue;
                }
                let relative = path.strip_prefix(&files.root).unwrap_or(path);
                if let Some(score) = super::quick_open::score_lowered(relative, &query_lower) {
                    ranked.push((score, true, files.documents.len() + path_index));
                }
            }
            ranked.sort_unstable();
            indices.extend(ranked.into_iter().map(|(_, _, index)| index));
        }
        *cache = Some(MatchCache {
            query: self.query.clone(),
            root: files.root.clone(),
            documents_len,
            documents_fingerprint,
            paths_version: self.paths_version,
            paths_fingerprint,
            content_mode: self.content_mode,
            results_version: self.results_version,
            results_fingerprint,
            indices: indices.clone(),
        });
        indices
    }
}
impl Drop for DocumentPicker {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

pub(super) fn draw_search_field(
    frame: &mut Frame<'_>,
    area: Rect,
    label: &str,
    value: &str,
    cursor: usize,
    focused: bool,
) {
    use unicode_width::UnicodeWidthStr;
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = Theme::current();
    let label_width = label.width().min(area.width as usize);
    let available = (area.width as usize).saturating_sub(label_width + 1);
    let display = value.replace(['\n', '\r', '\t'], " ");
    let mut cursor = cursor.min(value.len());
    while !value.is_char_boundary(cursor) {
        cursor -= 1;
    }
    let prefix = value[..cursor].replace(['\n', '\r', '\t'], " ");
    let cursor = prefix.len();
    let mut start = cursor;
    for (byte, _) in display[..cursor].char_indices().rev() {
        if display[byte..cursor].width() > available {
            break;
        }
        start = byte;
    }
    let visible = &display[start..];
    frame.render_widget(
        Paragraph::new(format!("{label}{visible}")).style(theme.fg(theme.rose).bg(theme.hairline)),
        area,
    );
    if focused {
        let column = (label_width + display[start..cursor].width())
            .min(area.width.saturating_sub(1) as usize);
        frame.set_cursor_position((area.x + column as u16, area.y));
    }
}

impl DocumentPicker {
    pub(super) fn draw(
        &self,
        frame: &mut Frame<'_>,
        body: Rect,
        files: &Files,
        hits: &mut Vec<(Rect, Action)>,
        focused: bool,
    ) {
        if body.is_empty() {
            return;
        }
        let picker = self;
        let theme = Theme::current();
        frame.render_widget(ratatui::widgets::Block::default().style(theme.base()), body);
        hits.retain(|(area, _)| !area.intersects(body));
        draw_search_field(
            frame,
            Rect::new(body.x, body.y, body.width, 1),
            if picker.content_mode {
                "搜索: "
            } else {
                "文件: "
            },
            &picker.query,
            picker.query_cursor,
            focused,
        );
        let matches = picker.matches(files);
        let options_row = picker.content_mode && body.height >= 4;
        if options_row {
            let labels = [
                (
                    if picker.search_options.ignore_case {
                        "[aA]"
                    } else {
                        "[Aa]"
                    },
                    picker.search_options.ignore_case,
                ),
                ("[词]", picker.search_options.whole_word),
                ("[.*]", picker.search_options.regex),
            ];
            let mut x = body.x;
            for (option, (label, enabled)) in labels.into_iter().enumerate() {
                let width = 5.min(body.right().saturating_sub(x));
                let rect = Rect::new(x, body.y + 1, width, 1);
                if width > 0 {
                    frame.render_widget(
                        Paragraph::new(label).style(if enabled {
                            theme.fg(theme.text).add_modifier(Modifier::REVERSED)
                        } else {
                            theme.dim()
                        }),
                        rect,
                    );
                    hits.push((rect, Action::SearchOption(option as u8)));
                }
                x += width;
            }
        }
        let result_y = body.y + 1 + u16::from(options_row);
        let capacity = body.height.saturating_sub(2 + u16::from(options_row)) as usize;
        let start = picker.selected.saturating_sub(capacity.saturating_sub(1));
        if matches.is_empty() && capacity > 0 {
            frame.render_widget(
                Paragraph::new(if picker.content_mode {
                    if picker.search_error.is_some() {
                        "表达式无效，修改后 Enter 重试"
                    } else if picker.search_running() {
                        "搜索中…"
                    } else if !picker.searched {
                        "输入内容后 Enter 搜索"
                    } else {
                        "没有匹配内容"
                    }
                } else if picker.pending.is_some() {
                    "正在索引工作区…"
                } else {
                    "没有匹配的文件"
                })
                .style(theme.dim()),
                Rect::new(body.x, result_y, body.width, 1),
            );
        }
        for (row, &index) in matches.iter().skip(start).take(capacity).enumerate() {
            let Some(path) = picker.path_ref(files, index) else {
                continue;
            };
            let path = path.strip_prefix(&files.root).unwrap_or(path);
            let label = if picker.content_mode {
                let result = &picker.results[index];
                format!("{}:{} {}", path.display(), result.line, result.text)
            } else {
                path.display().to_string()
            };
            let dirty_index = if picker.content_mode {
                files.documents.iter().position(|document| {
                    document
                        .path
                        .strip_prefix(&files.root)
                        .unwrap_or(&document.path)
                        == path
                })
            } else {
                Some(index)
            };
            let dirty = dirty_index.is_some_and(|index| files.document_dirty(index));

            let rect = Rect::new(body.x, result_y + row as u16, body.width, 1);
            frame.render_widget(
                Paragraph::new(format!(
                    "{}{} {}",
                    if start + row == picker.selected {
                        "›"
                    } else {
                        " "
                    },
                    if dirty { "•" } else { " " },
                    label
                ))
                .style(if start + row == picker.selected {
                    theme.fg(theme.rose).bg(theme.hairline)
                } else {
                    theme.fg(theme.text)
                }),
                rect,
            );
            hits.push((rect, Action::PickDocument(index)));
        }
        if body.height > 1 {
            frame.render_widget(
                Paragraph::new(if let Some(error) = &picker.search_error {
                    format!("搜索错误: {}", error.lines().last().unwrap_or(error))
                } else if picker.content_mode && !picker.searched {
                    format!(
                        "Enter搜索 F2:{} F3:{} F7:{}",
                        if picker.search_options.ignore_case {
                            "aA"
                        } else {
                            "Aa"
                        },
                        if picker.search_options.whole_word {
                            "整词"
                        } else {
                            "部分"
                        },
                        if picker.search_options.regex {
                            "正则"
                        } else {
                            "文本"
                        }
                    )
                } else if picker.search_running() {
                    "搜索中 · Esc取消".to_owned()
                } else if picker.content_mode {
                    picker.summary.clone()
                } else if picker.pending.is_some() {
                    "索引中 · ↑↓ Enter打开 Esc取消".to_owned()
                } else {
                    "↑↓选择 Enter打开 Esc取消".to_owned()
                })
                .style(theme.dim()),
                Rect::new(body.x, body.bottom() - 1, body.width, 1),
            );
        }
    }
}
