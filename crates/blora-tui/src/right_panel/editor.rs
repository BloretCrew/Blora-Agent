// SPDX-License-Identifier: GPL-3.0-or-later
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use unicode_width::UnicodeWidthChar;

#[derive(Clone)]
struct Snapshot {
    text: String,
    cursor: usize,
    selection_anchor: Option<usize>,
}

pub(super) struct Editor {
    pub(super) text: String,
    pub(super) cursor: usize,
    path: PathBuf,
    canonical: PathBuf,
    original: Vec<u8>,
    metadata: Option<fs::Metadata>,
    newline: &'static str,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    preferred_column: Option<usize>,
    selection_anchor: Option<usize>,
    pub(super) search: String,
    pub(super) search_active: bool,
    pub(super) replace_mode: bool,
    pub(super) goto_mode: bool,
    pub(super) replacement: String,
    pub(super) replacement_focused: bool,
    pub(super) search_cursor: usize,
    pub(super) replacement_cursor: usize,
}
impl Editor {
    pub(super) fn clone_state(&self) -> Self {
        Self {
            text: self.text.clone(),
            cursor: self.cursor,
            path: self.path.clone(),
            canonical: self.canonical.clone(),
            original: self.original.clone(),
            metadata: self.metadata.clone(),
            newline: self.newline,
            undo: self.undo.clone(),
            redo: self.redo.clone(),
            preferred_column: self.preferred_column,
            selection_anchor: self.selection_anchor,
            search: self.search.clone(),
            search_active: self.search_active,
            replace_mode: self.replace_mode,
            goto_mode: self.goto_mode,
            replacement: self.replacement.clone(),
            replacement_focused: self.replacement_focused,
            search_cursor: self.search_cursor,
            replacement_cursor: self.replacement_cursor,
        }
    }
    pub(super) fn new(path: &Path, bytes: Vec<u8>, metadata: fs::Metadata) -> Result<Self, String> {
        let text = String::from_utf8(bytes).map_err(|e| e.to_string())?;
        let canonical = path.canonicalize().map_err(|e| e.to_string())?;
        let mut editor = Self::from_text(text);
        editor.path = path.into();
        editor.canonical = canonical;
        editor.metadata = Some(metadata);
        Ok(editor)
    }

    pub(super) fn from_text(text: String) -> Self {
        let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
        Self {
            original: text.as_bytes().to_vec(),
            text,
            cursor: 0,
            path: PathBuf::new(),
            canonical: PathBuf::new(),
            metadata: None,
            newline,
            undo: vec![],
            redo: vec![],
            preferred_column: None,
            selection_anchor: None,
            search: String::new(),
            search_active: false,
            replace_mode: false,
            goto_mode: false,
            replacement: String::new(),
            replacement_focused: false,
            search_cursor: 0,
            replacement_cursor: 0,
        }
    }
    pub(super) fn mark_saved(&mut self, contents: String) {
        self.original = contents.into_bytes();
    }
    pub(super) fn dirty(&self) -> bool {
        self.text.as_bytes() != self.original
    }
    pub(super) fn edit_search(&mut self, code: KeyCode, paste: Option<&str>) {
        let (value, cursor) = if self.replacement_focused {
            (&mut self.replacement, &mut self.replacement_cursor)
        } else {
            (&mut self.search, &mut self.search_cursor)
        };
        *cursor = (*cursor).min(value.len());
        while !value.is_char_boundary(*cursor) {
            *cursor -= 1;
        }
        if let Some(text) = paste {
            value.insert_str(*cursor, text);
            *cursor += text.len();
            return;
        }
        match code {
            KeyCode::Left => {
                *cursor = value[..*cursor]
                    .char_indices()
                    .next_back()
                    .map_or(0, |(at, _)| at)
            }
            KeyCode::Right => *cursor += value[*cursor..].chars().next().map_or(0, char::len_utf8),
            KeyCode::Home => *cursor = 0,
            KeyCode::End => *cursor = value.len(),
            KeyCode::Backspace if *cursor > 0 => {
                let previous = value[..*cursor].char_indices().next_back().unwrap().0;
                value.replace_range(previous..*cursor, "");
                *cursor = previous;
            }
            KeyCode::Delete if *cursor < value.len() => {
                let end = *cursor + value[*cursor..].chars().next().unwrap().len_utf8();
                value.replace_range(*cursor..end, "");
            }
            KeyCode::Char(ch) => {
                value.insert(*cursor, ch);
                *cursor += ch.len_utf8();
            }
            _ => {}
        }
    }
    pub(super) fn selection(&self) -> Option<std::ops::Range<usize>> {
        self.selection_anchor
            .filter(|anchor| *anchor != self.cursor)
            .map(|anchor| anchor.min(self.cursor)..anchor.max(self.cursor))
    }
    pub(super) fn selected_text(&self) -> Option<&str> {
        self.selection().map(|range| &self.text[range])
    }
    pub(super) fn cut(&mut self) -> Option<String> {
        let range = self.selection()?;
        let text = self.text[range.clone()].to_owned();
        self.checkpoint();
        self.text.replace_range(range.clone(), "");
        self.cursor = range.start;
        self.selection_anchor = None;
        Some(text)
    }
    pub(super) fn select_all(&mut self) {
        self.selection_anchor = Some(0);
        self.cursor = self.text.len();
    }
    pub(super) fn begin_mouse_selection(&mut self, row: usize, column: usize, extend: bool) {
        let anchor = self.selection_anchor.unwrap_or(self.cursor);
        self.move_to_display_position(row, column);
        self.selection_anchor = Some(if extend { anchor } else { self.cursor });
    }
    pub(super) fn search_position(&self) -> (usize, usize) {
        if self.search.is_empty() {
            return (0, 0);
        }
        let mut total = 0usize;
        let mut current = 0usize;
        let selected = self.selection().map(|range| range.start);
        for (index, (at, _)) in self.text.match_indices(&self.search).enumerate() {
            total = index + 1;
            if Some(at) == selected {
                current = index + 1;
            }
        }
        (current, total)
    }
    pub(super) fn find_next(&mut self, backwards: bool) -> bool {
        if self.search.is_empty() {
            return false;
        }
        let matches: Vec<_> = self
            .text
            .match_indices(&self.search)
            .map(|(at, _)| at)
            .collect();
        let found = if backwards {
            let before = self.selection().map_or(self.cursor, |range| range.start);
            matches
                .iter()
                .rev()
                .find(|at| **at < before)
                .or_else(|| matches.last())
                .copied()
        } else {
            matches
                .iter()
                .find(|at| **at >= self.cursor)
                .or_else(|| matches.first())
                .copied()
        };
        if let Some(start) = found {
            self.selection_anchor = Some(start);
            self.cursor = start + self.search.len();
            self.search_active = false;
            true
        } else {
            false
        }
    }
    pub(super) fn replace_all(&mut self, replacement: &str) -> usize {
        if self.search.is_empty() {
            return 0;
        }
        let count = self.text.matches(&self.search).count();
        if count > 0 {
            self.checkpoint();
            self.text = self.text.replace(&self.search, replacement);
            self.cursor = self.cursor.min(self.text.len());
            while !self.text.is_char_boundary(self.cursor) {
                self.cursor -= 1;
            }
            self.selection_anchor = None;
        }
        count
    }
    pub(super) fn replace_current(&mut self, replacement: &str) -> bool {
        if self.search.is_empty() {
            return false;
        }
        let matches = self
            .selection()
            .is_some_and(|range| self.text[range] == self.search);
        if !matches && !self.find_next(false) {
            return false;
        }
        let range = self.selection().expect("matched search selection");
        if self.text[range.clone()] != *replacement {
            self.checkpoint();
            self.text.replace_range(range.clone(), replacement);
        }
        self.cursor = range.start + replacement.len();
        self.selection_anchor = None;
        self.find_next(false);
        true
    }
    pub(super) fn goto_line(&mut self, line: usize) {
        let mut offset = 0usize;
        for (index, value) in self.text.split_inclusive('\n').enumerate() {
            if index + 1 >= line.max(1) {
                break;
            }
            offset += value.len();
        }
        self.cursor = offset.min(self.text.len());
        self.selection_anchor = None;
    }
    pub(super) fn indent_lines(&mut self, outdent: bool) {
        let range = self.selection().unwrap_or(self.cursor..self.cursor);
        let start = self.text[..range.start].rfind('\n').map_or(0, |i| i + 1);
        let endpoint =
            if range.end > range.start && self.text.as_bytes().get(range.end - 1) == Some(&10) {
                range.end - 1
            } else {
                range.end
            };
        let end = self.text[endpoint..]
            .find('\n')
            .map_or(self.text.len(), |i| endpoint + i);
        let selected = self.text[start..end].to_owned();
        let mut edits = Vec::new();
        let mut offset = start;
        let lines = selected
            .split_inclusive('\n')
            .map(|line| {
                let removed = if line.starts_with(char::from(9)) {
                    1
                } else {
                    line.bytes().take(4).take_while(|byte| *byte == 32).count()
                };
                edits.push((offset, if outdent { removed } else { 0 }));
                offset += line.len();
                if outdent {
                    line[removed..].to_owned()
                } else {
                    format!("    {line}")
                }
            })
            .collect::<String>();
        if lines == selected {
            return;
        }
        self.checkpoint();
        self.text.replace_range(start..end, &lines);
        let map = |position: usize| {
            let mut mapped = position;
            for &(at, removed) in &edits {
                if position >= at {
                    mapped = mapped.saturating_sub((position - at).min(removed));
                    if !outdent {
                        mapped += 4;
                    }
                }
            }
            mapped
        };
        self.cursor = map(self.cursor);
        self.selection_anchor = self.selection_anchor.map(map);
    }
    pub(super) fn position(&self) -> (usize, usize) {
        let prefix = &self.text[..self.cursor];
        (
            prefix.bytes().filter(|b| *b == b'\n').count(),
            prefix.rsplit('\n').next().unwrap_or("").chars().count(),
        )
    }

    pub(super) fn move_to_display_position(&mut self, row: usize, column: usize) {
        let mut start = 0;
        for (line_index, line) in self.text.split('\n').enumerate() {
            if line_index == row {
                let line = line.strip_suffix('\r').unwrap_or(line);
                let mut display = 0;
                for (byte, ch) in line.char_indices() {
                    if display >= column {
                        self.cursor = start + byte;
                        self.preferred_column = None;
                        return;
                    }
                    let width = if ch == '\t' {
                        4
                    } else {
                        ch.width().unwrap_or(0)
                    };
                    if column < display + width {
                        self.cursor = start + byte;
                        self.preferred_column = None;
                        return;
                    }
                    display += width;
                }
                self.cursor = start + line.len();
                self.preferred_column = None;
                return;
            }
            start += line.len() + 1;
        }
        self.cursor = self.text.len();
        self.preferred_column = None;
    }
    fn start(&self) -> usize {
        self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1)
    }
    fn end(&self) -> usize {
        let end = self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |i| self.cursor + i);
        if end > 0 && self.text.as_bytes()[end - 1] == b'\r' {
            end - 1
        } else {
            end
        }
    }
    fn word_left(&self) -> usize {
        let mut at = self.cursor;
        let before = &self.text[..at];
        while let Some((index, ch)) = before[..at].char_indices().next_back() {
            if !ch.is_whitespace() {
                break;
            }
            at = index;
        }
        while let Some((index, ch)) = before[..at].char_indices().next_back() {
            if ch.is_whitespace() {
                break;
            }
            at = index;
        }
        at
    }
    fn word_right(&self) -> usize {
        let mut at = self.cursor;
        while at < self.text.len() {
            let ch = self.text[at..].chars().next().unwrap();
            if !ch.is_whitespace() {
                break;
            }
            at += ch.len_utf8();
        }
        while at < self.text.len() {
            let ch = self.text[at..].chars().next().unwrap();
            if ch.is_whitespace() {
                break;
            }
            at += ch.len_utf8();
        }
        at
    }
    fn snapshot(&self) -> Snapshot {
        Snapshot {
            text: self.text.clone(),
            cursor: self.cursor,
            selection_anchor: self.selection_anchor,
        }
    }
    fn checkpoint(&mut self) {
        self.undo.push(self.snapshot());
        if self.undo.len() > 128 {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.preferred_column = None;
    }
    pub(super) fn insert(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.checkpoint();
        let normalized = text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace('\n', self.newline);
        if let Some(range) = self.selection() {
            self.text.replace_range(range.clone(), "");
            self.cursor = range.start;
            self.selection_anchor = None;
        }
        self.text.insert_str(self.cursor, &normalized);
        self.cursor += normalized.len();
    }
    fn previous(&self) -> usize {
        if self.text[..self.cursor].ends_with("\r\n") {
            self.cursor - 2
        } else {
            self.text[..self.cursor]
                .char_indices()
                .next_back()
                .map_or(0, |(i, _)| i)
        }
    }
    fn next(&self) -> usize {
        if self.text[self.cursor..].starts_with("\r\n") {
            self.cursor + 2
        } else {
            self.cursor
                + self.text[self.cursor..]
                    .chars()
                    .next()
                    .map_or(0, char::len_utf8)
        }
    }
    fn vertical(&mut self, delta: isize) {
        let (row, _) = self.position();
        let line_start = self.start();
        let line = &self.text[line_start..self.end()];
        let column = line
            .char_indices()
            .take_while(|(i, _)| line_start + i < self.cursor)
            .map(|(_, ch)| {
                if ch == '\t' {
                    4
                } else {
                    ch.width().unwrap_or(0)
                }
            })
            .sum();
        let wanted = *self.preferred_column.get_or_insert(column);
        let target = row.saturating_add_signed(delta);
        let mut start = 0;
        for (index, line) in self.text.split('\n').enumerate() {
            if index == target {
                let line = line.strip_suffix('\r').unwrap_or(line);
                let mut display = 0;
                self.cursor = start + line.len();
                for (byte, ch) in line.char_indices() {
                    if display >= wanted {
                        self.cursor = start + byte;
                        break;
                    }
                    let width = if ch == '\t' {
                        4
                    } else {
                        ch.width().unwrap_or(0)
                    };
                    if wanted < display + width {
                        self.cursor = start + byte;
                        break;
                    }
                    display += width;
                }
                return;
            }
            start += line.len() + 1;
        }
    }
    pub(super) fn page(&mut self, rows: isize, extend: bool) {
        if extend {
            self.selection_anchor.get_or_insert(self.cursor);
        } else {
            self.selection_anchor = None;
        }
        let last = self.text.bytes().filter(|byte| *byte == 10).count();
        let row = self.position().0;
        let target = row.saturating_add_signed(rows).min(last);
        self.vertical(target as isize - row as isize);
    }
    fn delete_lines(&mut self) {
        if self.text.is_empty() {
            return;
        }
        let range = self.selection().unwrap_or(self.cursor..self.cursor);
        let mut start = self.text.as_bytes()[..range.start]
            .iter()
            .rposition(|byte| *byte == 10)
            .map_or(0, |at| at + 1);
        let ends_at_line_start =
            range.end > range.start && self.text.as_bytes().get(range.end - 1) == Some(&10);
        let following_newline = self.text.as_bytes()[range.end..]
            .iter()
            .position(|byte| *byte == 10);
        let end = if ends_at_line_start {
            range.end
        } else {
            following_newline.map_or(self.text.len(), |at| range.end + at + 1)
        };
        if !ends_at_line_start && following_newline.is_none() && start > 0 {
            start -= 1;
            if start > 0 && self.text.as_bytes()[start - 1] == 13 {
                start -= 1;
            }
        }
        self.checkpoint();
        self.text.replace_range(start..end, "");
        self.cursor = start.min(self.text.len());
        self.selection_anchor = None;
    }
    fn shift_lines(&mut self, down: bool, duplicate: bool) {
        let mut lines: Vec<String> = self.text.split(self.newline).map(str::to_owned).collect();
        let mut starts = vec![0];
        for line in &lines[..lines.len().saturating_sub(1)] {
            starts.push(starts.last().unwrap() + line.len() + self.newline.len());
        }
        let row_at = |at: usize| {
            starts
                .partition_point(|start| *start <= at)
                .saturating_sub(1)
        };
        let selection = self.selection();
        let range = selection.clone().unwrap_or(self.cursor..self.cursor);
        let first = row_at(range.start);
        let mut last = row_at(range.end);
        let exclusive_end = range.end > range.start && starts[last] == range.end;
        if exclusive_end {
            last = last.saturating_sub(1);
        }
        if !duplicate && ((!down && first == 0) || (down && last + 1 == lines.len())) {
            return;
        }
        let cursor_row = row_at(self.cursor);
        let cursor_column = self.cursor - starts[cursor_row];
        let anchor = self
            .selection_anchor
            .map(|at| (row_at(at), at - starts[row_at(at)]));
        let count = last - first + 1;
        let target = if duplicate {
            let copies = lines[first..=last].to_vec();
            let insertion = if down { last + 1 } else { first };
            lines.splice(insertion..insertion, copies);
            if down { first + count } else { first }
        } else if down {
            lines[first..=last + 1].rotate_left(count);
            first + 1
        } else {
            lines[first - 1..=last].rotate_right(count);
            first - 1
        };
        let new_starts: Vec<usize> = {
            let mut at = 0;
            lines
                .iter()
                .map(|line| {
                    let start = at;
                    at += line.len() + self.newline.len();
                    start
                })
                .collect()
        };
        let position = |row: usize, column: usize| {
            let moved = target + row - first;
            if moved >= lines.len() {
                new_starts.last().unwrap() + lines.last().unwrap().len()
            } else {
                new_starts[moved] + column.min(lines[moved].len())
            }
        };
        self.checkpoint();
        self.text = lines.join(self.newline);
        self.cursor = position(cursor_row, cursor_column);
        self.selection_anchor = anchor.map(|(row, column)| position(row, column));
    }
    pub(super) fn key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::ALT)
            && !key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Up | KeyCode::Down)
        {
            self.shift_lines(
                key.code == KeyCode::Down,
                key.modifiers.contains(KeyModifiers::SHIFT),
            );
            return;
        }
        if key
            .modifiers
            .contains(KeyModifiers::CONTROL | KeyModifiers::SHIFT)
            && matches!(key.code, KeyCode::Char('k' | 'K'))
        {
            self.delete_lines();
            return;
        }
        if !key
            .modifiers
            .intersects(KeyModifiers::SHIFT | KeyModifiers::CONTROL | KeyModifiers::ALT)
            && matches!(key.code, KeyCode::Left | KeyCode::Right)
        {
            if let Some(range) = self.selection() {
                self.cursor = if key.code == KeyCode::Left {
                    range.start
                } else {
                    range.end
                };
                self.selection_anchor = None;
                self.preferred_column = None;
                return;
            }
        }
        if matches!(
            key.code,
            KeyCode::Left
                | KeyCode::Right
                | KeyCode::Up
                | KeyCode::Down
                | KeyCode::Home
                | KeyCode::End
        ) {
            if key.modifiers.contains(KeyModifiers::SHIFT) {
                self.selection_anchor.get_or_insert(self.cursor);
            } else {
                self.selection_anchor = None;
            }
        }
        if matches!(key.code, KeyCode::Backspace | KeyCode::Delete) && self.selection().is_some() {
            self.cut();
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('a') => {
                    self.select_all();
                    return;
                }
                KeyCode::Char('f' | 'h' | 'g') => {
                    self.search_active = true;
                    self.replace_mode = key.code == KeyCode::Char('h');
                    self.goto_mode = key.code == KeyCode::Char('g');
                    self.replacement_focused = false;
                    if self.goto_mode {
                        self.search.clear();
                    }
                    self.search_cursor = self.search.len();
                    self.replacement_cursor = self.replacement.len();
                    return;
                }
                KeyCode::Home => {
                    self.cursor = 0;
                    self.preferred_column = None;
                    return;
                }
                KeyCode::End => {
                    self.cursor = self.text.len();
                    self.preferred_column = None;
                    return;
                }
                KeyCode::Left => {
                    self.cursor = self.word_left();
                    self.preferred_column = None;
                    return;
                }
                KeyCode::Right => {
                    self.cursor = self.word_right();
                    self.preferred_column = None;
                    return;
                }
                KeyCode::Backspace if self.cursor > 0 => {
                    let start = self.word_left();
                    self.checkpoint();
                    self.text.replace_range(start..self.cursor, "");
                    self.cursor = start;
                    self.selection_anchor = None;
                    return;
                }
                KeyCode::Delete if self.cursor < self.text.len() => {
                    let end = self.word_right();
                    self.checkpoint();
                    self.text.replace_range(self.cursor..end, "");
                    self.selection_anchor = None;
                    return;
                }
                _ => {}
            }
            let redo = key.code == KeyCode::Char('y')
                || (key.code == KeyCode::Char('z') && key.modifiers.contains(KeyModifiers::SHIFT));
            if redo {
                if let Some(snapshot) = self.redo.pop() {
                    self.undo.push(self.snapshot());
                    self.text = snapshot.text;
                    self.cursor = snapshot.cursor;
                    self.selection_anchor = snapshot.selection_anchor;
                }
            } else if key.code == KeyCode::Char('z') {
                if let Some(snapshot) = self.undo.pop() {
                    self.redo.push(self.snapshot());
                    self.text = snapshot.text;
                    self.cursor = snapshot.cursor;
                    self.selection_anchor = snapshot.selection_anchor;
                }
            }
            self.preferred_column = None;
            return;
        }
        match key.code {
            KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.select_all()
            }
            KeyCode::Char('f') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.search_active = true;
                self.replace_mode = false;
                self.goto_mode = false;
            }
            KeyCode::Char('h') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.search_active = true;
                self.replace_mode = true;
                self.goto_mode = false;
            }
            KeyCode::Char('g') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.search_active = true;
                self.goto_mode = true;
                self.replace_mode = false;
            }
            KeyCode::F(3) => {
                self.find_next(key.modifiers.contains(KeyModifiers::SHIFT));
            }
            KeyCode::Up => self.vertical(-1),
            KeyCode::Down => self.vertical(1),
            KeyCode::Left => {
                self.cursor = self.previous();
                self.preferred_column = None;
            }
            KeyCode::Right => {
                self.cursor = self.next();
                self.preferred_column = None;
            }
            KeyCode::Home => {
                let start = self.start();
                let first = self.text[start..self.end()]
                    .char_indices()
                    .find(|(_, ch)| !ch.is_whitespace())
                    .map_or(start, |(byte, _)| start + byte);
                self.cursor = if self.cursor == first { start } else { first };
                self.preferred_column = None;
            }
            KeyCode::End => {
                self.cursor = self.end();
                self.preferred_column = None;
            }
            KeyCode::Backspace if self.cursor > 0 => {
                let previous = if key.modifiers.contains(KeyModifiers::ALT) {
                    self.word_left()
                } else {
                    self.previous()
                };
                self.checkpoint();
                self.text.replace_range(previous..self.cursor, "");
                self.cursor = previous;
            }
            KeyCode::Delete if self.cursor < self.text.len() => {
                let next = if key.modifiers.contains(KeyModifiers::ALT) {
                    self.word_right()
                } else {
                    self.next()
                };
                self.checkpoint();
                self.text.replace_range(self.cursor..next, "");
            }
            KeyCode::Enter => {
                let prefix = &self.text[self.start()..self.cursor];
                let indent: String = prefix
                    .chars()
                    .take_while(|ch| matches!(ch, ' ' | '\t'))
                    .collect();
                self.insert(&format!("\n{indent}"));
            }
            KeyCode::BackTab => self.indent_lines(true),
            KeyCode::Tab if self.selection().is_some() => self.indent_lines(false),
            KeyCode::Tab => self.insert("\t"),
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::ALT | KeyModifiers::SUPER) =>
            {
                self.insert(&c.to_string())
            }
            _ => {}
        }
    }
    pub(super) fn check(&self, root: &Path) -> Result<(), String> {
        let original = self
            .metadata
            .as_ref()
            .ok_or("daemon 缓冲区不能使用本地保存")?;
        let root = root.canonicalize().map_err(|e| e.to_string())?;
        let path = self.path.canonicalize().map_err(|e| e.to_string())?;
        if path != self.canonical || !path.starts_with(root) {
            return Err("路径已改变或超出项目边界，未保存".into());
        }
        let metadata = fs::metadata(&path).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.dev() != original.dev() || metadata.ino() != original.ino() {
                return Err("文件已被外部替换，未保存".into());
            }
        }
        if metadata.modified().ok() != original.modified().ok()
            || metadata.permissions() != original.permissions()
            || fs::read(&path).map_err(|e| e.to_string())? != self.original
        {
            return Err("文件已被外部修改，未保存；请保留草稿后重新打开".into());
        }
        Ok(())
    }
    pub(super) fn save(&mut self, root: &Path) -> Result<(), String> {
        self.check(root)?;
        if !self.dirty() {
            return Ok(());
        }
        let parent = self.canonical.parent().ok_or("文件没有父目录")?;
        let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
        temp.write_all(self.text.as_bytes())
            .map_err(|e| e.to_string())?;
        temp.as_file()
            .set_permissions(
                self.metadata
                    .as_ref()
                    .ok_or("没有本地文件元数据")?
                    .permissions(),
            )
            .map_err(|e| e.to_string())?;
        temp.as_file().sync_all().map_err(|e| e.to_string())?;
        self.check(root)?;
        temp.persist(&self.canonical).map_err(|e| e.to_string())?;
        self.original = self.text.as_bytes().to_vec();
        self.metadata = Some(fs::metadata(&self.canonical).map_err(|e| e.to_string())?);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn editor(text: &str) -> (tempfile::TempDir, Editor) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        fs::write(&path, text).unwrap();
        let editor = Editor::new(
            &path,
            text.as_bytes().to_vec(),
            fs::metadata(&path).unwrap(),
        )
        .unwrap();
        (dir, editor)
    }
    fn key(editor: &mut Editor, code: KeyCode) {
        editor.key(KeyEvent::new(code, KeyModifiers::NONE));
    }
    #[test]
    fn moving_selected_lines_keeps_selection_and_undo_with_crlf() {
        let (_dir, mut e) = editor("first\r\n中文\r\nthird\r\nlast");
        e.selection_anchor = Some(7);
        e.cursor = 15;
        let down = KeyEvent::new(KeyCode::Down, KeyModifiers::ALT);
        e.key(down);
        assert_eq!(e.text, "first\r\nthird\r\n中文\r\nlast");
        assert_eq!(e.selected_text(), Some("中文\r\n"));
        e.key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
        assert_eq!(e.text, "first\r\n中文\r\nthird\r\nlast");
        e.key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert_eq!(e.selected_text(), Some("中文\r\n"));
        assert_eq!(e.text, "first\r\nthird\r\n中文\r\nlast");
    }
    #[test]
    fn duplicate_and_move_last_line_without_final_newline() {
        let (_dir, mut e) = editor("one\n中文");
        e.cursor = e.text.len();
        e.key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
        assert_eq!(e.text, "中文\none");
        assert_eq!(e.cursor, "中文".len());
        e.key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
        assert_eq!(e.text, "中文\none");
        e.key(KeyEvent::new(
            KeyCode::Down,
            KeyModifiers::ALT | KeyModifiers::SHIFT,
        ));
        assert_eq!(e.text, "中文\n中文\none");
        assert_eq!(e.position(), (1, 2));
        e.key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert_eq!(e.text, "中文\none");
        assert_eq!(e.position(), (0, 2));
    }
    #[test]
    fn duplicate_reversed_multiline_selection_stays_on_copy() {
        let (_dir, mut e) = editor("a\nb\nc\nd");
        e.cursor = 2;
        e.selection_anchor = Some(6);
        e.key(KeyEvent::new(
            KeyCode::Up,
            KeyModifiers::ALT | KeyModifiers::SHIFT,
        ));
        assert_eq!(e.text, "a\nb\nc\nb\nc\nd");
        assert_eq!(e.selected_text(), Some("b\nc\n"));
        e.key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
        assert_eq!(e.text, "b\nc\na\nb\nc\nd");
        assert_eq!(e.selected_text(), Some("b\nc\n"));
    }
    #[test]
    fn word_deletion_and_selection_collapse_are_undoable() {
        let (_dir, mut e) = editor("中文 alpha beta");
        e.cursor = e.text.len();
        e.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL));
        assert_eq!(e.text, "中文 alpha ");
        e.key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert_eq!(e.text, "中文 alpha beta");
        e.cursor = 0;
        e.key(KeyEvent::new(KeyCode::Delete, KeyModifiers::CONTROL));
        assert_eq!(e.text, " alpha beta");
        e.selection_anchor = Some(1);
        e.cursor = 6;
        key(&mut e, KeyCode::Left);
        assert_eq!(e.cursor, 1);
        assert!(e.selection().is_none());
        e.selection_anchor = Some(6);
        key(&mut e, KeyCode::Right);
        assert_eq!(e.cursor, 6);
    }
    #[test]
    fn delete_lines_preserves_crlf_and_excludes_unselected_next_line() {
        let (_dir, mut e) = editor("one\r\n中文\r\nlast");
        e.cursor = 5;
        let shortcut = KeyEvent::new(
            KeyCode::Char('K'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        );
        e.key(shortcut);
        assert_eq!(e.text, "one\r\nlast");
        e.key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert_eq!(e.text, "one\r\n中文\r\nlast");
        e.selection_anchor = Some(0);
        e.cursor = 5;
        e.key(shortcut);
        assert_eq!(e.text, "中文\r\nlast");
        e.cursor = e.text.len();
        e.key(shortcut);
        assert_eq!(e.text, "中文");
        e.key(shortcut);
        assert!(e.text.is_empty());
    }
    #[test]
    fn repeated_indent_preserves_utf8_selection_and_excludes_next_line() {
        let (_, mut e) = editor("中文\n第二行\nlast");
        e.selection_anchor = Some(0);
        e.cursor = "中文\n第二行\n".len();
        let endpoint = e.cursor;
        e.indent_lines(false);
        assert_eq!(e.text, "    中文\n    第二行\nlast");
        assert_eq!(e.cursor, endpoint + 8);
        assert!(e.selection().is_some());
        e.indent_lines(false);
        assert_eq!(e.text, "        中文\n        第二行\nlast");
        e.indent_lines(true);
        e.indent_lines(true);
        assert_eq!(e.text, "中文\n第二行\nlast");
        assert_eq!(e.cursor, endpoint);
        assert!(e.text.is_char_boundary(e.cursor));
        e.key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert_eq!(e.text, "    中文\n    第二行\nlast");
        assert!(e.selection().is_some());
        e.key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL));
        assert_eq!(e.cursor, endpoint);
        assert!(e.selection().is_some());
    }
    #[test]
    fn search_inputs_edit_utf8_in_middle_and_keep_independent_cursors() {
        let (_, mut e) = editor("document");
        e.edit_search(KeyCode::Null, Some("中🙂文"));
        e.edit_search(KeyCode::Left, None);
        e.edit_search(KeyCode::Backspace, None);
        assert_eq!(e.search, "中文");
        e.edit_search(KeyCode::Char('新'), None);
        assert_eq!(e.search, "中新文");
        e.edit_search(KeyCode::Delete, None);
        assert_eq!(e.search, "中新");
        e.replacement_focused = true;
        e.edit_search(KeyCode::Null, Some("替换"));
        e.edit_search(KeyCode::Home, None);
        e.edit_search(KeyCode::Char('前'), None);
        assert_eq!(e.replacement, "前替换");
        e.replacement_focused = false;
        e.edit_search(KeyCode::Char('后'), None);
        assert_eq!(e.search, "中新后");
        assert_eq!(e.text, "document");
        assert!(e.search.is_char_boundary(e.search_cursor));
        assert!(e.replacement.is_char_boundary(e.replacement_cursor));
    }
    #[test]
    fn page_selection_clamps_and_preserves_display_column() {
        let (_, mut e) = editor("中x\n中y\n中z\n中w");
        e.cursor = "中".len();
        e.page(2, true);
        assert_eq!(e.position(), (2, 1));
        assert_eq!(e.selected_text(), Some("x\n中y\n中"));
        e.page(100, false);
        assert_eq!(e.position(), (3, 1));
        assert!(e.selection().is_none());
        e.page(-100, false);
        assert_eq!(e.position(), (0, 1));
    }
    #[test]
    fn mouse_and_vertical_movement_use_rendered_tab_width() {
        let (_, mut e) = editor("中\tX\n中\tY");
        e.move_to_display_position(0, 6);
        assert_eq!(e.cursor, "中\t".len());
        e.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(e.cursor, "中\tX\n中\t".len());
        e.move_to_display_position(0, 5);
        assert_eq!(e.cursor, "中".len());
    }
    #[test]
    fn partial_outdent_keeps_cursor_on_same_unicode_character() {
        let (_, mut e) = editor("  中文\nlast");
        e.cursor = "  中".len();
        e.indent_lines(true);
        assert_eq!(e.text, "中文\nlast");
        assert_eq!(e.cursor, "中".len());
        assert_eq!(e.position(), (0, 1));
    }
    #[test]
    fn unicode_crlf_paste_and_history() {
        let (dir, mut e) = editor("中🙂\r\nlast");
        key(&mut e, KeyCode::End);
        key(&mut e, KeyCode::Backspace);
        assert_eq!(e.text, "中\r\nlast");
        e.insert("é\n新");
        assert_eq!(e.text, "中é\r\n新\r\nlast");
        e.key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert_eq!(e.text, "中\r\nlast");
        e.key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL));
        e.save(dir.path()).unwrap();
        assert_eq!(fs::read_to_string(dir.path().join("file")).unwrap(), e.text);
        assert!(!e.dirty());
    }
    #[test]
    fn selection_typing_and_search_shortcuts_work() {
        let (_, mut e) = editor("中文 hello");
        e.key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));
        assert_eq!(e.selected_text(), Some("中"));
        e.insert("新");
        assert_eq!(e.text, "新文 hello");
        e.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        assert_eq!(e.selected_text(), Some("新文 hello"));
        e.key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        assert!(e.text.is_empty());
        e.key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL));
        assert!(e.search_active && e.replace_mode);
    }
    #[test]
    fn mouse_drag_and_reverse_search_preserve_unicode_selection() {
        let (_, mut e) = editor("甲乙 甲乙");
        e.begin_mouse_selection(0, 0, false);
        e.move_to_display_position(0, 4);
        assert_eq!(e.selected_text(), Some("甲乙"));
        e.search = "甲乙".into();
        assert!(e.find_next(false));
        assert_eq!(e.search_position(), (2, 2));
        assert!(e.find_next(true));
        assert_eq!(e.search_position(), (1, 2));
        assert!(e.find_next(true));
        assert_eq!(e.search_position(), (2, 2));
    }
    #[test]
    fn smart_home_and_enter_preserve_indentation() {
        let (_, mut e) = editor("    中文");
        e.cursor = e.text.len();
        key(&mut e, KeyCode::Home);
        assert_eq!(e.cursor, 4);
        key(&mut e, KeyCode::Home);
        assert_eq!(e.cursor, 0);
        key(&mut e, KeyCode::End);
        key(&mut e, KeyCode::Enter);
        assert_eq!(e.text, "    中文\n    ");
        e.key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert_eq!(e.text, "    中文");
    }
    #[test]
    fn overlapping_search_navigation_agrees_with_count_and_empty_replace_is_undoable() {
        let (_, mut e) = editor("aaa aaa");
        e.search = "aa".into();
        assert!(e.find_next(true));
        assert_eq!(e.search_position(), (2, 2));
        assert!(e.find_next(true));
        assert_eq!(e.search_position(), (1, 2));
        assert!(e.replace_current(""));
        assert_eq!(e.text, "a aaa");
        e.key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert_eq!(e.text, "aaa aaa");
        assert_eq!(e.search_position(), (1, 2));
        e.search.clear();
        assert!(!e.replace_current("bad"));
        assert_eq!(e.text, "aaa aaa");
    }
    #[test]
    fn single_and_all_replacement_preserve_identical_literal_bytes() {
        let (_, mut single) = editor("a\r\na\r\n");
        let (_, mut all) = editor("a\r\na\r\n");
        single.search = "a".into();
        all.search = "a".into();
        assert!(single.replace_current("中\n文"));
        assert!(single.replace_current("中\n文"));
        assert_eq!(all.replace_all("中\n文"), 2);
        assert_eq!(single.text, all.text);
    }
    #[test]
    fn single_replace_changes_one_match_and_selects_next() {
        let (_, mut e) = editor("甲 甲 甲");
        e.search = "甲".into();
        assert!(e.replace_current("乙"));
        assert_eq!(e.text, "乙 甲 甲");
        assert_eq!(e.search_position(), (1, 2));
        e.key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert_eq!(e.text, "甲 甲 甲");
    }
    #[test]
    fn replace_all_keeps_cursor_at_utf8_boundary_and_is_undoable() {
        let (_, mut e) = editor("a甲甲");
        e.cursor = 1;
        e.search = "a".into();
        assert_eq!(e.replace_all(""), 1);
        assert!(e.text.is_char_boundary(e.cursor));
        e.key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert_eq!(e.text, "a甲甲");
    }
    #[test]
    fn mouse_position_maps_wide_characters_and_tabs_to_utf8_boundaries() {
        let (_, mut e) = editor("甲🙂\tZ\nnext");
        e.move_to_display_position(0, 2);
        assert_eq!(&e.text[e.cursor..], "🙂\tZ\nnext");
        e.move_to_display_position(0, 4);
        assert_eq!(&e.text[e.cursor..], "\tZ\nnext");
        e.move_to_display_position(0, 8);
        assert_eq!(&e.text[e.cursor..], "Z\nnext");
        e.move_to_display_position(1, 99);
        assert_eq!(e.cursor, e.text.len());
    }

    #[test]
    fn vertical_home_end_and_delete() {
        let (_, mut e) = editor("中文\na\nthree");
        key(&mut e, KeyCode::End);
        key(&mut e, KeyCode::Down);
        assert_eq!(e.position(), (1, 1));
        key(&mut e, KeyCode::Down);
        assert_eq!(e.position(), (2, 4));
        key(&mut e, KeyCode::Home);
        key(&mut e, KeyCode::Delete);
        assert!(e.text.ends_with("hree"));
    }
    #[test]
    fn control_word_and_document_navigation_preserve_unicode_boundaries() {
        let (_, mut e) = editor("alpha 中文 beta\nlast");
        key(&mut e, KeyCode::End);
        e.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
        assert_eq!(&e.text[e.cursor..], "beta\nlast");
        e.key(KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL));
        assert_eq!(e.cursor, 0);
        e.key(KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL));
        assert_eq!(e.cursor, e.text.len());
    }
    #[test]
    fn vertical_navigation_keeps_display_column_across_wide_text() {
        let (_, mut e) = editor("中a\n123456");
        e.move_to_display_position(0, 3);
        key(&mut e, KeyCode::Down);
        assert_eq!(&e.text[e.cursor..], "456");
    }
    #[test]
    fn conflict_and_boundary_never_overwrite() {
        let (dir, mut e) = editor("original");
        e.insert("draft");
        let other = tempfile::tempdir().unwrap();
        assert!(e.save(other.path()).is_err());
        fs::write(dir.path().join("file"), "external").unwrap();
        assert!(e.save(dir.path()).is_err());
        assert!(e.dirty());
        assert_eq!(
            fs::read_to_string(dir.path().join("file")).unwrap(),
            "external"
        );
    }
    #[cfg(unix)]
    #[test]
    fn atomic_save_preserves_permissions_and_symlink_target() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let (dir, _) = editor("original");
        let path = dir.path().join("file");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        let link = dir.path().join("link");
        symlink(&path, &link).unwrap();
        let mut e = Editor::new(
            &link,
            fs::read(&path).unwrap(),
            fs::metadata(&path).unwrap(),
        )
        .unwrap();
        e.insert("new");
        e.save(dir.path()).unwrap();
        assert!(fs::symlink_metadata(link).unwrap().is_symlink());
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }
}
