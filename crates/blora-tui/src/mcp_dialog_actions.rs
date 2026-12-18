// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Shared keyboard, pointer, and background-refresh actions for the MCP manager.

use crate::dialogs::DialogId;
use crate::event_pump::WakeSender;
use crate::traffic_controls::{self, WindowAction};
use crate::view::{Hit, McpDialog, McpMetricsView, McpServerView};
use crossterm::event::{Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

pub(crate) enum McpKeyOutcome {
    Ignored,
    Consumed,
    Close,
}

pub(crate) fn handle_key(dialog: &mut McpDialog, key: KeyCode) -> McpKeyOutcome {
    if dialog.minimized {
        return match key {
            KeyCode::Esc => McpKeyOutcome::Close,
            KeyCode::Enter => {
                dialog.minimized = false;
                McpKeyOutcome::Consumed
            }
            _ => McpKeyOutcome::Consumed,
        };
    }
    match key {
        KeyCode::Esc => McpKeyOutcome::Close,
        KeyCode::Up => {
            dialog.move_selection(false);
            McpKeyOutcome::Consumed
        }
        KeyCode::Down => {
            dialog.move_selection(true);
            McpKeyOutcome::Consumed
        }
        KeyCode::Home => {
            dialog.first();
            McpKeyOutcome::Consumed
        }
        KeyCode::End => {
            dialog.last();
            McpKeyOutcome::Consumed
        }
        KeyCode::PageUp => {
            dialog.scroll_detail(false, 8);
            McpKeyOutcome::Consumed
        }
        KeyCode::PageDown => {
            dialog.scroll_detail(true, 8);
            McpKeyOutcome::Consumed
        }
        KeyCode::Char('r' | 'R') => {
            dialog.refresh_requested = true;
            dialog.begin_refresh();
            McpKeyOutcome::Consumed
        }
        KeyCode::Char('e' | 'E') => {
            dialog.open_config_requested = true;
            McpKeyOutcome::Consumed
        }
        _ => McpKeyOutcome::Ignored,
    }
}

/// Apply one MCP event while the dialog owns the top UI layer.
/// Returns `Some(true)` when the dialog should close.
pub(crate) fn handle_event(
    top_dialog: Option<DialogId>,
    event: &Event,
    hits: &crate::view::HitMap,
    dialog: &mut Option<McpDialog>,
) -> Option<bool> {
    if top_dialog != Some(DialogId::Mcp) {
        return None;
    }
    let dialog = dialog.as_mut()?;
    match event {
        Event::Key(key) if key.kind == KeyEventKind::Press => match handle_key(dialog, key.code) {
            McpKeyOutcome::Ignored => Some(false),
            McpKeyOutcome::Consumed => Some(false),
            McpKeyOutcome::Close => Some(true),
        },
        Event::Mouse(mouse) => {
            let hit = matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
                .then(|| hits.hit(mouse.column, mouse.row))
                .flatten();
            if matches!(hit, Some(Hit::TrafficClose)) {
                return Some(true);
            }
            if let Some(action) = traffic_hit(hit.as_ref()) {
                traffic_controls::apply_window_action(
                    action,
                    &mut dialog.minimized,
                    &mut dialog.fullscreen,
                );
                return Some(false);
            }
            if !dialog.minimized {
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let Some(Hit::McpServerRow(index)) = hit {
                            dialog.select_index(index);
                        }
                    }
                    MouseEventKind::ScrollUp => dialog.scroll_detail(false, 3),
                    MouseEventKind::ScrollDown => dialog.scroll_detail(true, 3),
                    _ => {}
                }
            }
            Some(false)
        }
        Event::Paste(_) => Some(false),
        _ => Some(false),
    }
}

fn traffic_hit(hit: Option<&Hit>) -> Option<WindowAction> {
    match hit {
        Some(Hit::TrafficMinimize) => Some(WindowAction::Minimize),
        Some(Hit::TrafficOpenBrowser) => Some(WindowAction::ToggleFullscreen),
        _ => None,
    }
}

pub(crate) enum LocalMcpResult {
    Done {
        session: Option<blora_types::SessionId>,
        workspace: PathBuf,
        servers: Vec<McpServerView>,
        metrics: Option<McpMetricsView>,
    },
    Failed {
        session: Option<blora_types::SessionId>,
        workspace: PathBuf,
        error: String,
    },
}

pub(crate) struct LocalMcpRefresh {
    rx: Option<Receiver<LocalMcpResult>>,
    session: Option<blora_types::SessionId>,
    workspace: Option<PathBuf>,
    pending: bool,
}

impl LocalMcpRefresh {
    pub(crate) fn start(
        &mut self,
        dialog: &mut McpDialog,
        runtime: &blora_runtime::Runtime,
        session: Option<blora_types::SessionId>,
        workspace: &std::path::Path,
        wake: &WakeSender,
    ) {
        self.session = session.clone();
        self.workspace = Some(workspace.to_path_buf());
        self.pending = false;
        dialog.refresh_requested = false;
        dialog.begin_refresh();
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let runtime = runtime.clone();
        let workspace = workspace.to_path_buf();
        let wake = wake.clone();
        let spawned = thread::Builder::new()
            .name("blora-mcp-refresh".into())
            .spawn(move || {
                let result =
                    (|| -> Result<(Vec<McpServerView>, Option<McpMetricsView>), String> {
                        let servers = runtime
                            .mcp_server_statuses(&workspace)
                            .iter()
                            .map(McpServerView::from_local)
                            .collect::<Vec<_>>();
                        let metrics =
                            Some(McpMetricsView::from_local(runtime.mcp_metrics(&workspace)));
                        Ok((servers, metrics))
                    })();
                let message = match result {
                    Ok((servers, metrics)) => LocalMcpResult::Done {
                        session,
                        workspace,
                        servers,
                        metrics,
                    },
                    Err(error) => LocalMcpResult::Failed {
                        session,
                        workspace,
                        error,
                    },
                };
                let _ = tx.send(message);
                wake.notify();
            });
        if let Err(error) = spawned {
            self.rx = None;
            dialog.finish_refresh_error(format!("无法启动 MCP 刷新任务：{error}"));
        }
    }

    pub(crate) fn request_pending(&mut self, dialog: &mut McpDialog) {
        self.pending = true;
        dialog.refresh_requested = false;
    }

    pub(crate) fn reset(&mut self) {
        self.rx = None;
        self.session = None;
        self.workspace = None;
        self.pending = false;
    }

    /// Drain completed local refreshes. Returns true when dialog state changed.
    pub(crate) fn poll(
        &mut self,
        dialog: &mut Option<McpDialog>,
        current_session: Option<&blora_types::SessionId>,
        current_workspace: &std::path::Path,
        runtime: Option<&blora_runtime::Runtime>,
        wake: &WakeSender,
    ) -> bool {
        let Some(rx) = self.rx.as_ref() else {
            return false;
        };
        match rx.try_recv() {
            Ok(LocalMcpResult::Done {
                session,
                workspace,
                servers,
                metrics,
            }) => {
                self.rx = None;
                let current = session.as_ref() == current_session
                    && workspace == current_workspace
                    && self.session.as_ref() == current_session
                    && self.workspace.as_deref() == Some(current_workspace);
                if !current {
                    return false;
                }
                if let Some(dialog) = dialog.as_mut() {
                    dialog.finish_refresh(servers, metrics);
                }
                let pending = std::mem::take(&mut self.pending);
                if pending {
                    if let (Some(dialog), Some(runtime)) = (dialog.as_mut(), runtime) {
                        self.start(
                            dialog,
                            runtime,
                            current_session.cloned(),
                            current_workspace,
                            wake,
                        );
                    }
                }
                true
            }
            Ok(LocalMcpResult::Failed {
                session,
                workspace,
                error,
            }) => {
                self.rx = None;
                let current = session.as_ref() == current_session
                    && workspace == current_workspace
                    && self.session.as_ref() == current_session
                    && self.workspace.as_deref() == Some(current_workspace);
                if !current {
                    return false;
                }
                if let Some(dialog) = dialog.as_mut() {
                    dialog.finish_refresh_error(error);
                }
                let pending = std::mem::take(&mut self.pending);
                if pending {
                    if let (Some(dialog), Some(runtime)) = (dialog.as_mut(), runtime) {
                        self.start(
                            dialog,
                            runtime,
                            current_session.cloned(),
                            current_workspace,
                            wake,
                        );
                    }
                }
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.rx = None;
                false
            }
        }
    }

    pub(crate) fn waiting(&self) -> bool {
        self.rx.is_some()
    }
}

impl Default for LocalMcpRefresh {
    fn default() -> Self {
        Self {
            rx: None,
            session: None,
            workspace: None,
            pending: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::HitMap;
    use crossterm::event::{KeyEvent, KeyModifiers, MouseEvent};
    use ratatui::layout::Rect;

    fn dialog(names: &[&str]) -> McpDialog {
        let mut dialog = McpDialog::new();
        dialog.finish_refresh(
            names
                .iter()
                .map(|name| {
                    McpServerView::from_daemon_json(&serde_json::json!({
                        "name": name,
                        "connected": true
                    }))
                })
                .collect(),
            None,
        );
        dialog
    }

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn left_down(column: u16, row: u16) -> Event {
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    #[test]
    fn keyboard_navigates_selects_and_scrolls_detail() {
        let mut dialog = dialog(&["one", "two", "three"]);
        assert!(matches!(
            handle_key(&mut dialog, KeyCode::Down),
            McpKeyOutcome::Consumed
        ));
        assert_eq!(dialog.selected, 1);
        assert!(matches!(
            handle_key(&mut dialog, KeyCode::End),
            McpKeyOutcome::Consumed
        ));
        assert_eq!(dialog.selected, 2);
        assert!(matches!(
            handle_key(&mut dialog, KeyCode::Home),
            McpKeyOutcome::Consumed
        ));
        assert_eq!(dialog.selected, 0);
        assert!(matches!(
            handle_key(&mut dialog, KeyCode::PageDown),
            McpKeyOutcome::Consumed
        ));
        assert_eq!(dialog.detail_scroll, 8);
        assert!(matches!(
            handle_key(&mut dialog, KeyCode::PageUp),
            McpKeyOutcome::Consumed
        ));
        assert_eq!(dialog.detail_scroll, 0);
    }

    #[test]
    fn refresh_edit_and_close_keys_set_intent_or_close() {
        let mut dialog = dialog(&["one"]);
        assert!(matches!(
            handle_key(&mut dialog, KeyCode::Char('R')),
            McpKeyOutcome::Consumed
        ));
        assert!(dialog.refresh_requested);
        assert!(dialog.loading);
        assert!(matches!(
            handle_key(&mut dialog, KeyCode::Char('E')),
            McpKeyOutcome::Consumed
        ));
        assert!(dialog.open_config_requested);
        assert!(matches!(
            handle_key(&mut dialog, KeyCode::Esc),
            McpKeyOutcome::Close
        ));
        assert!(matches!(
            handle_key(&mut dialog, KeyCode::F(7)),
            McpKeyOutcome::Ignored
        ));
    }

    #[test]
    fn minimized_dialog_restores_with_enter_and_consumes_other_keys() {
        let mut dialog = dialog(&["one"]);
        dialog.minimized = true;
        assert!(matches!(
            handle_key(&mut dialog, KeyCode::Char('r')),
            McpKeyOutcome::Consumed
        ));
        assert!(!dialog.refresh_requested);
        assert!(matches!(
            handle_key(&mut dialog, KeyCode::Enter),
            McpKeyOutcome::Consumed
        ));
        assert!(!dialog.minimized);
        dialog.minimized = true;
        assert!(matches!(
            handle_key(&mut dialog, KeyCode::Esc),
            McpKeyOutcome::Close
        ));
    }

    #[test]
    fn event_routing_selects_clicked_row_and_traffic_controls() {
        let mut dialog = Some(dialog(&["one", "two"]));
        let mut hits = HitMap::default();
        hits.mcp_rows.push((Rect::new(0, 0, 10, 1), 1));
        assert_eq!(
            handle_event(Some(DialogId::Mcp), &left_down(2, 0), &hits, &mut dialog),
            Some(false)
        );
        assert_eq!(dialog.as_ref().unwrap().selected, 1);

        hits.traffic_lights[0] = Some(Rect::new(0, 2, 1, 1));
        assert_eq!(
            handle_event(Some(DialogId::Mcp), &left_down(0, 2), &hits, &mut dialog),
            Some(true)
        );
        hits.traffic_lights[0] = None;
        hits.traffic_lights[1] = Some(Rect::new(0, 2, 1, 1));
        assert_eq!(
            handle_event(Some(DialogId::Mcp), &left_down(0, 2), &hits, &mut dialog),
            Some(false)
        );
        let state = dialog.as_ref().unwrap();
        assert!(state.minimized);
        assert!(!state.fullscreen);
    }

    #[test]
    fn wheel_scrolls_detail_only_when_not_minimized() {
        let mut dialog = Some(dialog(&["one"]));
        let hits = HitMap::default();
        let wheel = Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(
            handle_event(Some(DialogId::Mcp), &wheel, &hits, &mut dialog),
            Some(false)
        );
        assert_eq!(dialog.as_ref().unwrap().detail_scroll, 3);
        dialog.as_mut().unwrap().minimized = true;
        assert_eq!(
            handle_event(Some(DialogId::Mcp), &wheel, &hits, &mut dialog),
            Some(false)
        );
        assert_eq!(dialog.as_ref().unwrap().detail_scroll, 3);
    }

    #[test]
    fn unconsumed_dialog_ignores_events_and_pending_request_is_cleared() {
        let mut dialog = Some(dialog(&["one"]));
        let hits = HitMap::default();
        assert_eq!(
            handle_event(
                Some(DialogId::Settings),
                &key(KeyCode::Esc),
                &hits,
                &mut dialog
            ),
            None
        );
        assert_eq!(
            handle_event(Some(DialogId::Mcp), &key(KeyCode::F(7)), &hits, &mut dialog,),
            Some(false)
        );
        let mut refresh = LocalMcpRefresh::default();
        let state = dialog.as_mut().unwrap();
        state.refresh_requested = true;
        refresh.request_pending(state);
        assert!(refresh.pending);
        assert!(!state.refresh_requested);
        refresh.reset();
        assert!(!refresh.pending);
    }
}
