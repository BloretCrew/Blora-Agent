// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use blora_runtime::Runtime;
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};

pub(in crate::right_panel) fn handle_event(
    chat: &mut SideChat,
    event: &Event,
    runtime: Option<&Runtime>,
    client: Option<&crate::daemon_client::DaemonClient>,
    main_permission: blora_policy::PermissionMode,
) -> bool {
    if let Event::Key(key) = event
        && !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
    {
        return true;
    }
    match event {
        Event::Paste(text) => {
            insert_pasted_text(chat, text);
        }
        Event::Key(key) if key.code == KeyCode::Insert => paste_clipboard(chat),
        Event::Key(key)
            if key.code == KeyCode::Char('v') && key.modifiers.contains(KeyModifiers::CONTROL) =>
        {
            paste_clipboard(chat);
        }
        Event::Key(key) if key.code == KeyCode::PageUp => chat.scroll_page(false, 8),
        Event::Key(key) if key.code == KeyCode::PageDown => chat.scroll_page(true, 8),
        Event::Key(key) if key.code == KeyCode::Home => {
            chat.scroll.set(chat.max_scroll.get());
            chat.unread.set(0);
        }
        Event::Key(key) if key.code == KeyCode::End => {
            chat.scroll.set(0);
            chat.unread.set(0);
        }
        Event::Key(key) if crate::slash::is_open(&chat.draft) && key.code == KeyCode::Up => {
            chat.slash_selected = chat.slash_selected.saturating_sub(1);
        }
        Event::Key(key) if crate::slash::is_open(&chat.draft) && key.code == KeyCode::Down => {
            let count = crate::slash::matches(&chat.draft)
                .iter()
                .filter(|command| side_slash_supported(command.name))
                .count();
            if count > 0 {
                chat.slash_selected = (chat.slash_selected + 1).min(count - 1);
            }
        }
        Event::Key(key) if crate::slash::is_open(&chat.draft) && key.code == KeyCode::Tab => {
            if let Some(command) = crate::slash::matches(&chat.draft)
                .into_iter()
                .filter(|command| side_slash_supported(command.name))
                .nth(chat.slash_selected)
            {
                chat.draft = crate::slash::complete(command);
                chat.cursor = chat.draft.len();
                chat.slash_selected = 0;
                chat.slash_notice = None;
            } else {
                chat.slash_selected = 0;
            }
        }
        Event::Key(key) if key.code == KeyCode::Esc && crate::slash::is_open(&chat.draft) => {
            chat.slash_notice = None;
            chat.slash_selected = 0;
            chat.slash_dismissed = true;
        }
        Event::Key(key) if key.code == KeyCode::Enter && crate::slash::is_open(&chat.draft) => {
            let hits: Vec<_> = crate::slash::matches(&chat.draft)
                .into_iter()
                .filter(|command| side_slash_supported(command.name))
                .collect();
            if let Some(command) = hits.get(chat.slash_selected) {
                if crate::slash::needs_args(command) {
                    chat.draft = crate::slash::complete(command);
                    chat.cursor = chat.draft.len();
                    chat.slash_selected = 0;
                    chat.history.invalidate();
                } else {
                    match runtime {
                        Some(runtime) => {
                            if let Some(plan) =
                                crate::slash_commands::permission_command_plan(command.name, "")
                            {
                                chat.apply_permission_plan_for_local(plan, main_permission);
                            } else {
                                chat.run_command(
                                    runtime,
                                    &format!("/{}", command.name),
                                    main_permission,
                                );
                            }
                        }
                        None => {
                            if let Some(plan) =
                                crate::slash_commands::permission_command_plan(command.name, "")
                            {
                                chat.apply_permission_plan_for_daemon(
                                    plan,
                                    main_permission,
                                    client,
                                );
                            } else {
                                daemon_command_notice(chat);
                                chat.finish_slash_command();
                            }
                        }
                    }
                }
            } else {
                chat.slash_notice = Some("没有匹配的侧聊命令".to_owned());
                chat.finish_slash_command();
            }
        }
        Event::Key(key) if key.code == KeyCode::Enter && chat.draft.starts_with('/') => {
            let command = chat.draft.clone();
            match runtime {
                Some(runtime) => {
                    let (name, args) = crate::split_slash(&command);
                    if let Some(plan) = crate::slash_commands::permission_command_plan(name, args) {
                        chat.apply_permission_plan_for_local(plan, main_permission);
                    } else {
                        chat.run_command(runtime, &command, main_permission);
                    }
                }
                None => {
                    let (name, args) = crate::split_slash(&command);
                    if let Some(plan) = crate::slash_commands::permission_command_plan(name, args) {
                        chat.apply_permission_plan_for_daemon(plan, main_permission, client);
                    } else {
                        daemon_command_notice(chat);
                        chat.finish_slash_command();
                    }
                }
            }
        }
        Event::Key(key)
            if key.code == KeyCode::Esc
                && (chat.paste_preview.is_some() || chat.slash_notice.is_some()) =>
        {
            chat.paste_preview = None;
            chat.slash_notice = None;
        }
        Event::Key(key) => chat.edit(*key),
        _ => {}
    }
    true
}

fn paste_clipboard(chat: &mut SideChat) {
    insert_pasted_text(chat, &String::new());
}

fn daemon_command_notice(chat: &mut SideChat) {
    chat.slash_notice = Some("daemon 模式暂不支持侧聊命令".to_owned());
}

fn side_slash_supported(name: &str) -> bool {
    matches!(
        name,
        "id" | "status"
            | "context"
            | "compact"
            | "checkpoint"
            | "cancel"
            | "resume"
            | "archive"
            | "usage"
            | "approvals"
            | "steer"
            | "mode"
            | "yes"
            | "no"
            | "auto"
            | "plan"
            | "permissions"
            | "permission"
            | "policy"
            | "settings"
    )
}

fn insert_pasted_text(chat: &mut SideChat, text: &str) {
    let tail = chat.draft.split_off(chat.cursor);
    if text.is_empty() {
        if let Some(text) = crate::read_clipboard_text() {
            chat.draft.push_str(&text);
            chat.paste_preview = Some(crate::clipboard::clip_text(&text, 6));
        }
    } else {
        chat.draft.push_str(text);
        if text.len() >= 512 {
            chat.paste_preview = Some(crate::clipboard::clip_text(text, 6));
        }
    }
    if chat.paste_preview.is_some() {
        chat.draft.push_str(&tail);
        chat.cursor = chat.draft.len();
    } else {
        chat.cursor = chat.draft.len();
        chat.draft.push_str(&tail);
    }
    chat.history.invalidate();
    chat.slash_dismissed = false;
    chat.slash_notice = None;
}
