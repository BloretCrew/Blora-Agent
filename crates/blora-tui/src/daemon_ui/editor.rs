// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Daemon workspace document editing state and cursor persistence.

use super::DaemonClient;
use serde_json::Value;

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct DaemonWorkspaceState {
    pub(super) version: u32,
    pub(super) documents: Vec<DaemonWorkspaceDocument>,
    pub(super) active: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct DaemonWorkspaceDocument {
    pub(super) path: String,
    pub(super) cursor: usize,
}

pub(super) struct DaemonFilePreview {
    pub(super) path: String,
    pub(super) lines: Vec<String>,
    pub(super) contents: String,
    pub(super) revision: String,
}

pub(super) struct DaemonDocument {
    pub(super) path: String,
    pub(super) contents: String,
    pub(super) original: String,
    pub(super) revision: String,
    pub(super) cursor: usize,
}

impl DaemonDocument {
    pub(super) fn dirty(&self) -> bool {
        self.contents != self.original
    }

    pub(super) fn visible_lines(&self, height: usize) -> impl Iterator<Item = (&str, bool)> {
        let prefix = &self.contents[..self.cursor];
        let mut breaks = prefix.rmatch_indices('\n');
        let cursor_line_start = breaks.next().map_or(0, |(offset, _)| offset + 1);
        let start = height
            .checked_sub(1)
            .filter(|&above| above > 0)
            .map_or(cursor_line_start, |above| {
                breaks.nth(above - 1).map_or(0, |(offset, _)| offset + 1)
            });
        let mut offset = start;
        self.contents[start..]
            .split('\n')
            .take(height)
            .map(move |line| {
                let has_cursor = offset == cursor_line_start;
                offset += line.len() + 1;
                (line, has_cursor)
            })
    }

    pub(super) fn move_cursor_left(&mut self) {
        self.cursor = self.contents[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(index, _)| index);
    }

    pub(super) fn move_cursor_right(&mut self) {
        self.cursor += self.contents[self.cursor..]
            .chars()
            .next()
            .map_or(0, char::len_utf8);
    }

    pub(super) fn insert(&mut self, text: &str) {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        self.contents.insert_str(self.cursor, &normalized);
        self.cursor += normalized.len();
    }

    pub(super) fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let start = self.contents[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(index, _)| index);
        self.contents.replace_range(start..self.cursor, "");
        self.cursor = start;
    }

    pub(super) fn delete(&mut self) {
        if self.cursor == self.contents.len() {
            return;
        }
        let end = self.cursor
            + self.contents[self.cursor..]
                .chars()
                .next()
                .map_or(0, char::len_utf8);
        self.contents.replace_range(self.cursor..end, "");
    }
}

pub(super) fn remember_editor_document(
    state: &mut DaemonWorkspaceState,
    document: &DaemonDocument,
) {
    state.version = 1;
    state.active = Some(document.path.clone());
    if let Some(saved) = state
        .documents
        .iter_mut()
        .find(|saved| saved.path == document.path)
    {
        saved.cursor = document.cursor;
    } else {
        if state.documents.len() >= 64 {
            state.documents.remove(0);
        }
        state.documents.push(DaemonWorkspaceDocument {
            path: document.path.clone(),
            cursor: document.cursor,
        });
    }
}

pub(super) fn save_daemon_workspace_state(
    client: &DaemonClient,
    session_id: &str,
    state: &DaemonWorkspaceState,
) -> Result<(), String> {
    let serialized = serde_json::to_string(state).map_err(|error| error.to_string())?;
    client
        .update_session_editor_workspace(session_id, &serialized)
        .map_err(|error| error.to_string())?;
    Ok(())
}

pub(super) fn restored_editor_cursor(
    state: &DaemonWorkspaceState,
    path: &str,
    contents: &str,
) -> usize {
    let Some(document) = state
        .documents
        .iter()
        .find(|document| document.path == path)
    else {
        return 0;
    };
    let mut cursor = document.cursor.min(contents.len());
    while !contents.is_char_boundary(cursor) {
        cursor = cursor.saturating_sub(1);
    }
    cursor
}

pub(super) fn workspace_entry_names(response: &Value) -> Vec<String> {
    response["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|entry| entry.trim_end_matches('/') != ".git")
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::DaemonDocument;

    #[test]
    fn daemon_editor_only_builds_viewport_rows_around_the_cursor() {
        let contents = "first\n\n第三行\nfourth\n";
        let mut document = DaemonDocument {
            path: "test.txt".into(),
            contents: contents.into(),
            original: contents.into(),
            revision: String::new(),
            cursor: contents.find('三').unwrap(),
        };
        assert_eq!(
            document.visible_lines(2).collect::<Vec<_>>(),
            [("", false), ("第三行", true)]
        );
        assert_eq!(document.visible_lines(0).count(), 0);
        document.cursor = contents.len();
        assert_eq!(
            document.visible_lines(2).collect::<Vec<_>>(),
            [("fourth", false), ("", true)]
        );
        document.cursor = 0;
        assert_eq!(
            document.visible_lines(2).collect::<Vec<_>>(),
            [("first", true), ("", false)]
        );
    }

    #[test]
    fn daemon_document_editing_preserves_utf8_cursor_boundaries() {
        let mut document = DaemonDocument {
            path: "edit.txt".to_owned(),
            contents: "a🙂b".to_owned(),
            original: "a🙂b".to_owned(),
            revision: "revision".to_owned(),
            cursor: 1,
        };
        document.move_cursor_right();
        document.insert("中");
        assert_eq!(document.contents, "a🙂中b");
        assert_eq!(&document.contents[document.cursor..], "b");
        document.backspace();
        assert_eq!(document.contents, "a🙂b");
        document.delete();
        assert_eq!(document.contents, "a🙂");
        assert!(document.dirty());
    }
}
