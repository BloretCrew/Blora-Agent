// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use crate::daemon_client::DaemonClient;
use crate::view::{
    GitChangedFile, GitCommitAction, GitDialog, GitPrimaryAction, GitStatusInfo, Hit,
    git_graph_commit_hash, git_primary_action,
};
use blora_types::SessionId;
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseEventKind};
use serde::Deserialize;

pub(crate) enum Request {
    Open,
    Diff(String),
    Message(Vec<String>),
    Commit(String, Vec<String>),
    Sync(&'static str),
    Show(String),
    CommitAction(String, GitCommitAction),
}

pub(crate) enum Response {
    Open(GitStatusInfo),
    Diff(String, String),
    Message(String),
    Show(String, String),
    Changed {
        output: String,
        commit: bool,
        info: Option<GitStatusInfo>,
    },
}

#[derive(Deserialize)]
struct Indicator {
    branch: String,
    added: usize,
    removed: usize,
    ahead: usize,
    behind: usize,
    stashes: usize,
    clean: bool,
}

#[derive(Deserialize)]
struct Panel {
    #[serde(flatten)]
    indicator: Indicator,
    files: Vec<File>,
    log: String,
}

#[derive(Deserialize)]
struct File {
    path: String,
    old_path: Option<String>,
    status: String,
}

impl Indicator {
    fn into_info(self) -> GitStatusInfo {
        GitStatusInfo {
            branch: self.branch,
            added: self.added,
            removed: self.removed,
            ahead: self.ahead,
            behind: self.behind,
            stashes: self.stashes,
            clean: self.clean,
            raw: String::new(),
            files: None,
            diff: String::new(),
            log: String::new(),
        }
    }
}

pub(crate) fn indicator(client: &DaemonClient, id: &SessionId) -> Option<GitStatusInfo> {
    let value = client.git_read(id.as_str(), "status", None).ok()?;
    Some(serde_json::from_value::<Indicator>(value).ok()?.into_info())
}

fn panel(client: &DaemonClient, id: &str) -> Result<GitStatusInfo, String> {
    let value = client.git_read(id, "panel", None).map_err(text)?;
    let panel: Panel = serde_json::from_value(value).map_err(text)?;
    let mut info = panel.indicator.into_info();
    info.files = Some(
        panel
            .files
            .into_iter()
            .map(|file| GitChangedFile {
                staged: !file.status.starts_with([' ', '?']),
                path: file.path,
                original_path: file.old_path.filter(|_| file.status.contains('R')),
                status: file.status,
            })
            .collect(),
    );
    info.log = panel.log;
    Ok(info)
}

pub(crate) fn perform(
    client: &DaemonClient,
    id: &SessionId,
    request: Request,
) -> Result<Response, String> {
    let id = id.as_str();
    let (result, commit) = match request {
        Request::Open => return panel(client, id).map(Response::Open),
        Request::Diff(path) => {
            let value = client.git_read(id, "diff", Some(&path)).map_err(text)?;
            return Ok(Response::Diff(path, field(&value, "diff")?));
        }
        Request::Message(files) => {
            let value = client.git_message(id, &files).map_err(text)?;
            return Ok(Response::Message(field(&value, "message")?));
        }
        Request::Commit(message, files) => (client.git_commit(id, &message, &files), true),
        Request::Sync(direction) => (client.git_sync(id, direction), false),
        Request::Show(hash) => {
            let value = client.git_show(id, &hash).map_err(text)?;
            return Ok(Response::Show(hash, field(&value, "detail")?));
        }
        Request::CommitAction(hash, action) => {
            let result = match action {
                GitCommitAction::Checkout => client.git_checkout_commit(id, &hash),
                GitCommitAction::Revert => client.git_revert_commit(id, &hash),
                GitCommitAction::CherryPick => client.git_cherry_pick_commit(id, &hash),
            };
            (result, false)
        }
    };
    let output = field(&result.map_err(text)?, "output")?;
    let info = panel(client, id).ok();
    Ok(Response::Changed {
        output,
        commit,
        info,
    })
}

fn field(value: &serde_json::Value, key: &str) -> Result<String, String> {
    value[key]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("daemon 未返回 Git {key}"))
}

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

#[derive(Default)]
pub(crate) struct Ui {
    pending: bool,
    discard_reply: bool,
    confirmation: Option<Request>,
    last_click: Option<(usize, std::time::Instant)>,
}

impl Ui {
    pub fn dispatch(
        &mut self,
        commands: &crate::main_daemon::CommandSender,
        id: SessionId,
        request: Request,
        mut dialog: Option<&mut GitDialog>,
    ) -> Result<(), String> {
        if self.pending {
            return Err("Git 请求正在处理".into());
        }
        let generating = matches!(request, Request::Message(_));
        let syncing = matches!(request, Request::Sync(_) | Request::Commit(..));
        let showing = matches!(request, Request::Show(_));
        let commit_action = matches!(request, Request::CommitAction(..));
        commands
            .try_send(crate::main_daemon::Command::GitPanel(id, request))
            .map_err(|error| {
                if let Some(dialog) = dialog.as_deref_mut() {
                    dialog.generating_message = false;
                    dialog.syncing = false;
                    dialog.commit_loading = false;
                    dialog.commit_working = false;
                }
                text(error)
            })?;
        self.pending = true;
        self.discard_reply = false;
        if let Some(dialog) = dialog {
            dialog.generating_message = generating;
            dialog.syncing = syncing;
            dialog.commit_loading = showing;
            dialog.commit_working = commit_action;
        }
        Ok(())
    }

    pub(crate) fn discard_stale_reply(&mut self) {
        self.pending = false;
        self.discard_reply = false;
    }

    pub fn finish(
        &mut self,
        dialog: &mut Option<GitDialog>,
        status: &mut Option<GitStatusInfo>,
        result: Result<Response, String>,
        message: &mut String,
    ) {
        self.pending = false;
        if std::mem::take(&mut self.discard_reply) {
            if let Err(error) = result {
                *message = error;
            }
            return;
        }
        if let Ok(Response::Open(info)) = result {
            *status = Some(info.clone());
            *dialog = Some(GitDialog::new(info));
            self.last_click = None;
            return;
        }
        let Some(dialog) = dialog else {
            if let Err(error) = result {
                *message = error;
            }
            return;
        };
        dialog.generating_message = false;
        dialog.syncing = false;
        dialog.commit_loading = false;
        dialog.commit_working = false;
        match result {
            Ok(Response::Open(_)) => unreachable!(),
            Ok(Response::Show(hash, detail)) => {
                if dialog.commit_hash.as_deref() == Some(hash.as_str()) {
                    dialog.commit_detail = detail;
                    dialog.scroll = 0;
                }
            }
            Ok(Response::Diff(path, diff)) => {
                dialog.diff_path = Some(path);
                dialog.diff_text = diff;
                dialog.diff_scroll = 0;
            }
            Ok(Response::Message(message)) => {
                dialog.message = message;
                dialog.editing_message = true;
            }
            Ok(Response::Changed {
                output,
                commit,
                info,
            }) => {
                if commit {
                    dialog.message.clear();
                    dialog.editing_message = false;
                }
                dialog.commit_hash = None;
                dialog.commit_detail.clear();
                if let Some(info) = info {
                    *status = Some(info.clone());
                    dialog.info = info;
                    dialog.selected = 0;
                    dialog.excluded_files.clear();
                    dialog.diff_path = None;
                    dialog.diff_text.clear();
                    dialog.feedback = Some(output);
                } else {
                    *dialog = GitDialog::new(dialog.info.clone());
                    dialog.info.files = Some(Vec::new());
                    dialog.info.ahead = 0;
                    dialog.info.behind = 0;
                    dialog.feedback = Some(format!(
                        "{output}\n\n操作已完成，但无法刷新。请关闭后重新打开 Git 面板。"
                    ));
                    *status = None;
                }
                dialog.page = 2;
                dialog.scroll = 0;
            }
            Err(error) => {
                if dialog.commit_loading || dialog.commit_working {
                    dialog.commit_detail = format!("操作失败：{error}");
                    dialog.feedback = Some(error);
                } else {
                    dialog.feedback = Some(error);
                    dialog.page = 2;
                    dialog.scroll = 0;
                }
            }
        }
    }

    pub fn event(
        &mut self,
        dialog: &mut Option<GitDialog>,
        event: &Event,
        hit: Option<Hit>,
        dirty: bool,
        status: &mut String,
    ) -> Option<Request> {
        let open = dialog.as_mut()?;
        let key = match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => Some(*key),
            _ => None,
        };
        let code = key.map(|key| key.code);
        if self.confirmation.is_some() {
            match code {
                Some(KeyCode::Char('y')) if !dirty => {
                    *status = "Git 操作进行中…".into();
                    return self.confirmation.take();
                }
                Some(KeyCode::Char('n') | KeyCode::Esc) => {
                    self.confirmation = None;
                    open.feedback = Some("已取消".into());
                    *status = "已取消".into();
                }
                _ => {}
            }
            return None;
        }
        if matches!(hit, Some(Hit::TrafficClose))
            || code == Some(KeyCode::Esc)
                && !open.editing_message
                && !(open.page == 1 && open.commit_hash.is_some())
        {
            if self.pending {
                self.discard_reply = true;
            }
            *dialog = None;
            return None;
        }
        match hit {
            Some(Hit::TrafficOpenBrowser) => {
                if open.minimized {
                    open.minimized = false;
                } else {
                    open.fullscreen = !open.fullscreen;
                }
                return None;
            }
            Some(Hit::TrafficMinimize) => {
                open.minimized = true;
                open.fullscreen = false;
                return None;
            }
            _ => {}
        }
        if self.pending {
            return None;
        }
        if open.minimized {
            if code == Some(KeyCode::Enter) || matches!(hit, Some(Hit::GitStatus)) {
                open.minimized = false;
            }
            return None;
        }
        if open.editing_message {
            match (event, code) {
                (Event::Paste(value), _) => {
                    open.message.push_str(value.trim_end_matches(['\r', '\n']))
                }
                (_, Some(KeyCode::Esc | KeyCode::Enter)) => open.editing_message = false,
                (_, Some(KeyCode::Backspace)) => {
                    open.message.pop();
                }
                (_, Some(KeyCode::Char(ch)))
                    if key.is_some_and(|key| {
                        !key.modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    }) =>
                {
                    open.message.push(ch)
                }
                _ => {}
            }
            if hit.is_none() {
                return None;
            }
            open.editing_message = false;
        }
        if open.page == 1 && open.commit_hash.is_some() {
            if code == Some(KeyCode::Esc) {
                open.commit_hash = None;
                open.commit_detail.clear();
                open.commit_loading = false;
                open.scroll = 0;
                return None;
            }
            let commit_action = match (code, hit.as_ref()) {
                (Some(KeyCode::Char('1')), _) | (_, Some(Hit::GitAction(0))) => {
                    Some(GitCommitAction::Checkout)
                }
                (Some(KeyCode::Char('2')), _) | (_, Some(Hit::GitAction(1))) => {
                    Some(GitCommitAction::Revert)
                }
                (Some(KeyCode::Char('3')), _) | (_, Some(Hit::GitAction(2))) => {
                    Some(GitCommitAction::CherryPick)
                }
                _ => None,
            };
            if let Some(action) = commit_action {
                if dirty {
                    *status = "请先保存或撤销编辑器草稿".into();
                    return None;
                }
                if let Some(hash) = open.commit_hash.clone() {
                    open.commit_working = true;
                    *status = format!("正在{}…", action.label());
                    return Some(Request::CommitAction(hash, action));
                }
                return None;
            }
            let scroll_by = match (event, code) {
                (_, Some(KeyCode::PageUp)) => -10,
                (_, Some(KeyCode::PageDown)) => 10,
                (_, Some(KeyCode::Up)) => -1,
                (_, Some(KeyCode::Down)) => 1,
                (Event::Mouse(mouse), _) if mouse.kind == MouseEventKind::ScrollUp => -3,
                (Event::Mouse(mouse), _) if mouse.kind == MouseEventKind::ScrollDown => 3,
                _ => 0,
            };
            if scroll_by != 0 {
                open.scroll = open.scroll.saturating_add_signed(scroll_by);
            }
            return None;
        }
        if open.page == 1
            && let Some(Hit::GitRow(index)) = hit
        {
            let hash = open
                .info
                .log
                .lines()
                .nth(index)
                .and_then(git_graph_commit_hash);
            if let Some(hash) = hash {
                open.selected = index;
                open.commit_hash = Some(hash.clone());
                open.commit_detail.clear();
                open.commit_loading = true;
                open.commit_working = false;
                open.scroll = 0;
                self.last_click = None;
                *status = format!("读取提交 {hash} 详情…");
                return Some(Request::Show(hash));
            }
            return None;
        }
        let change_page = match (code, hit.as_ref()) {
            (_, Some(Hit::GitTab(page))) => Some(*page),
            (Some(KeyCode::Left), _) => Some(open.page.saturating_sub(1)),
            (Some(KeyCode::Right), _) => Some((open.page + 1).min(2)),
            _ => None,
        };
        if let Some(page) = change_page {
            open.page = page;
            open.scroll = 0;
            open.commit_hash = None;
            open.commit_detail.clear();
            open.commit_loading = false;
            self.last_click = None;
            return None;
        }
        let scroll_by = match (event, code) {
            (_, Some(KeyCode::PageUp)) => -10,
            (_, Some(KeyCode::PageDown)) => 10,
            (_, Some(KeyCode::Up)) => -1,
            (_, Some(KeyCode::Down)) => 1,
            (Event::Mouse(mouse), _) if mouse.kind == MouseEventKind::ScrollUp => -3,
            (Event::Mouse(mouse), _) if mouse.kind == MouseEventKind::ScrollDown => 3,
            _ => 0,
        };
        if open.page != 0 || matches!(code, Some(KeyCode::PageUp | KeyCode::PageDown)) {
            if open.page == 0 {
                open.diff_scroll = open
                    .diff_scroll
                    .saturating_add_signed(scroll_by)
                    .min(open.diff_text.lines().count().saturating_sub(1));
            } else {
                open.scroll = open.scroll.saturating_add_signed(scroll_by);
            }
            return None;
        }
        match (code, hit) {
            (_, Some(Hit::GitFile(index))) => {
                let now = std::time::Instant::now();
                open.selected = index;
                if self.last_click.take().is_some_and(|(prior, at)| {
                    prior == index && now.duration_since(at) <= crate::TOOL_SUMMARY_DOUBLE_CLICK
                }) {
                    crate::toggle_git_file(open);
                    return None;
                }
                self.last_click = Some((index, now));
            }
            (Some(KeyCode::Char(' ')), _) => {
                crate::toggle_git_file(open);
                return None;
            }
            (Some(KeyCode::Char('m')), _) | (_, Some(Hit::GitMessage)) => {
                open.editing_message = true;
                return None;
            }
            (Some(KeyCode::Char('g')), _) | (_, Some(Hit::GitGenerate)) => {
                let paths = crate::selected_git_paths(open);
                if paths.is_empty() {
                    *status = "请勾选要生成说明的文件".into();
                    return None;
                }
                return Some(Request::Message(paths));
            }
            (Some(KeyCode::Enter), _) | (_, Some(Hit::GitPrimary)) => {
                if dirty {
                    *status = "请先保存或撤销编辑器草稿".into();
                    return None;
                }
                let (request, prompt) = match git_primary_action(&open.info, &open.excluded_files) {
                    GitPrimaryAction::Commit(0) | GitPrimaryAction::None => return None,
                    GitPrimaryAction::Commit(_) if open.message.trim().is_empty() => {
                        open.editing_message = true;
                        *status = "请先输入提交说明".into();
                        return None;
                    }
                    GitPrimaryAction::Commit(_) => {
                        let paths = crate::selected_git_paths(open);
                        let prompt = format!("提交说明：{}\n{}", open.message, paths.join("\n"));
                        (Request::Commit(open.message.clone(), paths), prompt)
                    }
                    action => {
                        let direction = if action == GitPrimaryAction::Pull {
                            "pull"
                        } else {
                            "push"
                        };
                        (
                            Request::Sync(direction),
                            format!("对当前会话工作区执行 Git {direction}"),
                        )
                    }
                };
                open.feedback = Some(format!("确认操作？y 确认，n 取消\n\n{prompt}"));
                open.page = 2;
                open.scroll = 0;
                *status = "确认 Git 操作？y 确认，n 取消".into();
                self.confirmation = Some(request);
                return None;
            }
            _ if scroll_by != 0 => {
                open.selected = open
                    .selected
                    .saturating_add_signed(scroll_by)
                    .min(open.info.changed_files().len().saturating_sub(1));
                open.scroll = open
                    .scroll
                    .min(open.selected)
                    .max(open.selected.saturating_sub(4));
                self.last_click = None;
            }
            (Some(KeyCode::Char('d')), _) => {}
            _ => return None,
        }
        let files = open.info.changed_files();
        let path = &files.get(open.selected)?.path;
        (open.diff_path.as_ref() != Some(path)).then(|| Request::Diff(path.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status_info() -> GitStatusInfo {
        GitStatusInfo {
            branch: "main".to_owned(),
            added: 0,
            removed: 0,
            ahead: 0,
            behind: 0,
            stashes: 0,
            clean: false,
            raw: String::new(),
            files: None,
            diff: String::new(),
            log: String::new(),
        }
    }

    #[test]
    fn close_button_works_while_a_git_request_is_pending() {
        let mut ui = Ui {
            pending: true,
            ..Ui::default()
        };
        let mut dialog = Some(GitDialog::new(status_info()));
        let mut status = String::new();
        let event = Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        });
        assert!(
            ui.event(
                &mut dialog,
                &event,
                Some(Hit::TrafficClose),
                false,
                &mut status
            )
            .is_none()
        );
        assert!(dialog.is_none());

        let mut git_status = None;
        let mut message = String::new();
        ui.finish(
            &mut dialog,
            &mut git_status,
            Ok(Response::Open(status_info())),
            &mut message,
        );
        assert!(
            dialog.is_none(),
            "stale reply must not reopen a closed dialog"
        );
        assert!(!ui.pending);
    }
}
