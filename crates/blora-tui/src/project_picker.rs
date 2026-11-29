// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Workspace directory picker and recent-project helpers.

use crate::{create_session, refresh_sessions_from, view};
use blora_runtime::Runtime;
use blora_types::{Mode, SessionId};
use std::path::{Path, PathBuf};

fn folder_entries(path: &Path) -> Vec<PathBuf> {
    let mut entries = vec![PathBuf::from("..")];
    if let Ok(read_dir) = std::fs::read_dir(path) {
        let mut children: Vec<_> = read_dir
            .filter_map(std::result::Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        children.sort_by_key(|path| path.file_name().map(|name| name.to_os_string()));
        entries.extend(children);
    }
    entries
}

pub(crate) fn open_folder_picker(workspace: &Path) -> view::FolderPicker {
    let path = workspace.to_path_buf();
    view::FolderPicker {
        entries: folder_entries(&path),
        path,
        selected: 0,
        scroll: 0,
        fullscreen: false,
        minimized: false,
    }
}

pub(crate) fn enter_folder(picker: &mut view::FolderPicker, row: usize) {
    let next = if row == 0 {
        picker.path.parent().map(Path::to_path_buf)
    } else {
        picker.entries.get(row).cloned()
    };
    if let Some(next) = next {
        picker.path = next;
        picker.entries = folder_entries(&picker.path);
        picker.selected = 0;
        picker.scroll = 0;
    }
}

pub(crate) fn open_project(
    runtime: &Runtime,
    path: &Path,
    sessions: &mut Vec<blora_storage::SessionSummary>,
    index: &mut usize,
    cached: &mut Option<(SessionId, blora_session::SessionProjection)>,
    status: &mut String,
) {
    match create_session(runtime, path, Mode::Code, None) {
        Ok(id) => {
            refresh_sessions_from(runtime, sessions, index);
            *index = sessions
                .iter()
                .position(|session| session.id == id)
                .unwrap_or(0);
            *cached = None;
            *status = format!("已打开项目：{}", path.display());
        }
        Err(err) => *status = err.to_string(),
    }
}

pub(crate) fn project_paths(sessions: &[blora_storage::SessionSummary]) -> Vec<String> {
    let mut paths: Vec<String> = sessions
        .iter()
        .map(|session| session.workspace_path.clone())
        .collect();
    paths.sort();
    paths.dedup();
    paths
}

pub(crate) fn project_count(sessions: &[blora_storage::SessionSummary]) -> usize {
    project_paths(sessions).len()
}
