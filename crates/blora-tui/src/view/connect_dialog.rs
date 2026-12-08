// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! CrewRouter connector wizard dialog state and rendering.

use super::{
    ConnectAction, HitMap, contains, dialog_outer, ellipsize, paint_dialog_frame, split_n_rows,
};
use crate::theme::Theme;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectWizardStep {
    Overview,
    PairServer,
    PairCode,
    PairName,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectOverviewActionId {
    Pair,
    Reconnect,
    Refresh,
    Unpair,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnectOverviewItem {
    pub id: ConnectOverviewActionId,
    pub label: &'static str,
    pub hint: &'static str,
}

#[derive(Clone, Debug)]
pub struct ConnectDialog {
    pub step: ConnectWizardStep,
    pub server_input: String,
    pub code_input: String,
    pub name_input: String,
    pub selected_action: usize,
    pub paired: bool,
    pub state: String,
    pub connected: bool,
    pub connector_id: Option<String>,
    pub connector_name: Option<String>,
    pub server_url: Option<String>,
    pub token_preview: Option<String>,
    pub connected_at: Option<String>,
    pub last_heartbeat_at: Option<String>,
    pub reconnect_attempt: u32,
    pub config_path: String,
    pub busy: bool,
    pub daemon_attached: bool,
    pub error: Option<String>,
    pub notice: Option<String>,
    pub fullscreen: bool,
    pub minimized: bool,
}

impl ConnectDialog {
    #[must_use]
    pub fn action_items(&self) -> Vec<ConnectOverviewItem> {
        if self.paired {
            let reconnect_label = if self.connected {
                "重新连接"
            } else {
                "立即重连"
            };
            vec![
                ConnectOverviewItem {
                    id: ConnectOverviewActionId::Reconnect,
                    label: reconnect_label,
                    hint: "向后台服务发起重连",
                },
                ConnectOverviewItem {
                    id: ConnectOverviewActionId::Pair,
                    label: "重新配对 CrewRouter",
                    hint: "更换服务端或重新输入配对码",
                },
                ConnectOverviewItem {
                    id: ConnectOverviewActionId::Refresh,
                    label: "刷新状态",
                    hint: "同步后台连接器实时状态",
                },
                ConnectOverviewItem {
                    id: ConnectOverviewActionId::Unpair,
                    label: "注销本地凭据",
                    hint: "断开连接并删除 connector.json",
                },
            ]
        } else {
            vec![
                ConnectOverviewItem {
                    id: ConnectOverviewActionId::Pair,
                    label: "配对 CrewRouter",
                    hint: "连接服务端并在后台自动保持在线",
                },
                ConnectOverviewItem {
                    id: ConnectOverviewActionId::Refresh,
                    label: "刷新状态",
                    hint: "同步后台连接器状态",
                },
            ]
        }
    }

    pub fn move_selection(&mut self, down: bool) {
        let max_idx = self.action_items().len().saturating_sub(1);
        self.selected_action = if down {
            self.selected_action.saturating_add(1).min(max_idx)
        } else {
            self.selected_action.saturating_sub(1)
        };
    }

    pub fn clamp_selection(&mut self) {
        let max_idx = self.action_items().len().saturating_sub(1);
        if self.selected_action > max_idx {
            self.selected_action = max_idx;
        }
    }
}

fn status_badge(dialog: &ConnectDialog, theme: &Theme) -> (&'static str, String, Style) {
    if dialog.busy {
        return ("◐", "正在与服务端通信...".to_owned(), theme.fg(theme.amber));
    }
    match dialog.state.as_str() {
        "online" => (
            "●",
            "在线 · 已连接 CrewRouter".to_owned(),
            theme.fg(theme.sage),
        ),
        "connecting" => (
            "◐",
            "正在连接 CrewRouter...".to_owned(),
            theme.fg(theme.amber),
        ),
        "reconnecting" => (
            "◐",
            format!("重连中 (第 {} 次尝试)...", dialog.reconnect_attempt.max(1)),
            theme.fg(theme.amber),
        ),
        "revoked" => (
            "●",
            "凭据已吊销或被拒绝，请重新配对".to_owned(),
            theme.fg(theme.rose),
        ),
        "error" => ("●", "连接异常".to_owned(), theme.fg(theme.rose)),
        "offline" => ("○", "离线".to_owned(), theme.mute()),
        _ => {
            if dialog.paired {
                (
                    "◐",
                    "已配对 · 等待后台上线".to_owned(),
                    theme.fg(theme.amber),
                )
            } else {
                ("○", "未配对".to_owned(), theme.mute())
            }
        }
    }
}

fn render_button(
    frame: &mut Frame<'_>,
    rect: Rect,
    label: &str,
    primary: bool,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let hovered = pointer.is_some_and(|(c, r)| contains(rect, c, r));
    let style = if primary {
        if hovered {
            Style::default().bg(theme.rose).fg(theme.on_accent)
        } else {
            Style::default().bg(theme.accent).fg(theme.on_accent)
        }
    } else if hovered {
        Style::default().bg(theme.bg_select).fg(theme.text)
    } else {
        Style::default().bg(theme.bg_raised).fg(theme.text_dim)
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(label.to_owned(), style))),
        rect,
    );
}

fn render_step_progress(frame: &mut Frame<'_>, rect: Rect, step: ConnectWizardStep, theme: &Theme) {
    let s1 = matches!(step, ConnectWizardStep::PairServer);
    let s2 = matches!(step, ConnectWizardStep::PairCode);
    let s3 = matches!(step, ConnectWizardStep::PairName);
    let style_for = |active: bool, done: bool| {
        if active {
            theme.fg(theme.accent)
        } else if done {
            theme.fg(theme.sage)
        } else {
            theme.mute()
        }
    };
    let line = Line::from(vec![
        Span::styled(
            if s1 {
                " [1] 服务端地址 "
            } else {
                " [✓] 服务端地址 "
            },
            style_for(s1, s2 || s3),
        ),
        Span::styled("→", theme.mute()),
        Span::styled(
            if s3 {
                " [✓] 配对码 "
            } else {
                " [2] 配对码 "
            },
            style_for(s2, s3),
        ),
        Span::styled("→", theme.mute()),
        Span::styled(" [3] 设备名称", style_for(s3, false)),
    ]);
    frame.render_widget(Paragraph::new(line), rect);
}

fn render_input_box(
    frame: &mut Frame<'_>,
    rect: Rect,
    value: &str,
    placeholder: &str,
    theme: &Theme,
) {
    if rect.height == 0 || rect.width == 0 {
        return;
    }
    frame.render_widget(
        Block::default().style(Style::default().bg(theme.bg_raised)),
        rect,
    );
    let max_chars = usize::from(rect.width.saturating_sub(6));
    let line = if value.is_empty() && !placeholder.is_empty() {
        Line::from(vec![
            Span::styled(" ❯ ", theme.fg(theme.rose)),
            Span::styled("_", theme.fg(theme.text)),
            Span::styled(format!("  {placeholder}"), theme.mute()),
        ])
    } else {
        let shown = ellipsize(value, max_chars);
        Line::from(vec![
            Span::styled(" ❯ ", theme.fg(theme.rose)),
            Span::styled(format!("{shown}_"), theme.fg(theme.text)),
        ])
    };
    frame.render_widget(Paragraph::new(line), rect);
}

fn render_footer_buttons(
    frame: &mut Frame<'_>,
    rect: Rect,
    next_label: &str,
    back_label: &str,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
    hits: &mut HitMap,
) {
    if rect.height == 0 || rect.width < 10 {
        return;
    }
    let next_w = u16::try_from(next_label.width())
        .unwrap_or(16)
        .min(rect.width.saturating_sub(2));
    let back_w = u16::try_from(back_label.width()).unwrap_or(12);
    let next_rect = Rect::new(rect.x.saturating_add(1), rect.y, next_w, 1);
    render_button(frame, next_rect, next_label, true, pointer, theme);
    hits.connect_actions.push((next_rect, ConnectAction::Next));

    let back_x = next_rect
        .x
        .saturating_add(next_rect.width)
        .saturating_add(2);
    if back_x.saturating_add(back_w) <= rect.x.saturating_add(rect.width) {
        let back_rect = Rect::new(back_x, rect.y, back_w, 1);
        render_button(frame, back_rect, back_label, false, pointer, theme);
        hits.connect_actions.push((back_rect, ConnectAction::Back));
    }
}

pub(crate) fn render_connect_dialog(
    frame: &mut Frame<'_>,
    area: Rect,
    dialog: &ConnectDialog,
    pointer: Option<(u16, u16)>,
    theme: &Theme,
) -> HitMap {
    let mut hits = HitMap::default();
    let compact_width = 74.clamp(56, area.width.saturating_sub(4).max(56));
    let has_message = dialog.error.is_some() || dialog.notice.is_some();
    let compact_height = match dialog.step {
        ConnectWizardStep::Overview => {
            let base = if dialog.paired { 17 } else { 15 };
            if has_message { base + 2 } else { base }
        }
        ConnectWizardStep::PairServer
        | ConnectWizardStep::PairCode
        | ConnectWizardStep::PairName => {
            if has_message {
                15
            } else {
                13
            }
        }
    };
    let Some(frame_rect) = dialog_outer(
        area,
        compact_width,
        compact_height,
        dialog.fullscreen,
        dialog.minimized,
    ) else {
        return hits;
    };

    let title = match dialog.step {
        ConnectWizardStep::Overview => "CrewRouter 连接器",
        ConnectWizardStep::PairServer => "CrewRouter 配对 (1/3) · 服务端地址",
        ConnectWizardStep::PairCode => "CrewRouter 配对 (2/3) · 配对码",
        ConnectWizardStep::PairName => "CrewRouter 配对 (3/3) · 设备名称",
    };

    let inner = paint_dialog_frame(frame, frame_rect, title, pointer, theme, &mut hits);
    if inner.height == 0 || dialog.minimized {
        return hits;
    }

    let message_rows: u16 = if has_message { 2 } else { 0 };
    let body_height = inner.height.saturating_sub(message_rows).max(1);
    let body_area = Rect::new(inner.x, inner.y, inner.width, body_height);
    let mut rows = split_n_rows(body_area, body_height);
    if !rows.is_empty() {
        rows.remove(0);
    }

    let max_text_width = usize::from(inner.width.saturating_sub(4));
    let mut row_idx = 0usize;

    fn write_line(frame: &mut Frame<'_>, line: Line<'static>, rect: Rect) {
        if rect.height > 0 {
            frame.render_widget(Paragraph::new(line), rect);
        }
    }

    match dialog.step {
        ConnectWizardStep::Overview => {
            let (dot, badge_text, badge_style) = status_badge(dialog, theme);
            if let Some(&r) = rows.get(row_idx) {
                write_line(
                    frame,
                    Line::from(vec![
                        Span::styled(" 状态: ", theme.mute()),
                        Span::styled(format!("{dot} "), badge_style),
                        Span::styled(ellipsize(&badge_text, max_text_width), badge_style),
                    ]),
                    r,
                );
                row_idx += 1;
            }
            if let Some(&r) = rows.get(row_idx) {
                let daemon_note = if dialog.daemon_attached {
                    "已内置于后台服务，运行期间自动保持在线"
                } else {
                    "本地直连模式（需使用后台服务才可自动保持在线）"
                };
                write_line(
                    frame,
                    Line::from(vec![
                        Span::styled(" 模式: ", theme.mute()),
                        Span::styled(
                            ellipsize(daemon_note, max_text_width),
                            theme.fg(theme.text_dim),
                        ),
                    ]),
                    r,
                );
                row_idx += 1;
            }
            if dialog.paired {
                if let Some(&r) = rows.get(row_idx) {
                    let identity = format!(
                        "{} ({})",
                        dialog.connector_name.as_deref().unwrap_or("-"),
                        dialog.token_preview.as_deref().unwrap_or("<none>")
                    );
                    write_line(
                        frame,
                        Line::from(vec![
                            Span::styled(" 设备: ", theme.mute()),
                            Span::styled(
                                ellipsize(&identity, max_text_width),
                                theme.fg(theme.text),
                            ),
                        ]),
                        r,
                    );
                    row_idx += 1;
                }
                if let Some(&r) = rows.get(row_idx) {
                    let server_text = dialog.server_url.as_deref().unwrap_or("-");
                    write_line(
                        frame,
                        Line::from(vec![
                            Span::styled(" 地址: ", theme.mute()),
                            Span::styled(
                                ellipsize(server_text, max_text_width),
                                theme.fg(theme.text_dim),
                            ),
                        ]),
                        r,
                    );
                    row_idx += 1;
                }
                if let Some(hb) = dialog.last_heartbeat_at.as_deref()
                    && let Some(&r) = rows.get(row_idx)
                {
                    write_line(
                        frame,
                        Line::from(vec![
                            Span::styled(" 心跳: ", theme.mute()),
                            Span::styled(ellipsize(hb, max_text_width), theme.mute()),
                        ]),
                        r,
                    );
                    row_idx += 1;
                }
            } else if let Some(&r) = rows.get(row_idx) {
                write_line(
                    frame,
                    Line::from(vec![
                        Span::styled(" 提示: ", theme.mute()),
                        Span::styled(
                            ellipsize(
                                "在 CrewRouter 网页端生成配对码后即可完成连接",
                                max_text_width,
                            ),
                            theme.fg(theme.text_dim),
                        ),
                    ]),
                    r,
                );
                row_idx += 1;
            }

            row_idx += 1; // spacer

            for (idx, item) in dialog.action_items().into_iter().enumerate() {
                let Some(&rect) = rows.get(row_idx) else {
                    break;
                };
                row_idx += 1;
                let selected = idx == dialog.selected_action;
                let hovered = pointer.is_some_and(|(col, row)| contains(rect, col, row));
                if selected || hovered {
                    frame.render_widget(
                        Block::default().style(Style::default().bg(theme.bg_select)),
                        rect,
                    );
                }
                let marker = if selected || hovered { "❯" } else { " " };
                write_line(
                    frame,
                    Line::from(vec![
                        Span::styled(format!(" {marker} "), theme.fg(theme.rose)),
                        Span::styled(
                            item.label.to_owned(),
                            if selected {
                                theme.fg(theme.text)
                            } else {
                                theme.fg(theme.text_dim)
                            },
                        ),
                        Span::styled("  ", theme.mute()),
                        Span::styled(ellipsize(item.hint, max_text_width / 2), theme.mute()),
                    ]),
                    rect,
                );
                hits.connect_actions
                    .push((rect, ConnectAction::OverviewRow(idx)));
            }
        }
        ConnectWizardStep::PairServer => {
            if let Some(&r) = rows.get(row_idx) {
                render_step_progress(frame, r, dialog.step, theme);
                row_idx += 2;
            }
            if let Some(&r) = rows.get(row_idx) {
                write_line(
                    frame,
                    Line::from(Span::styled(
                        " 请输入 CrewRouter 地址 (https://...，本地调试可用 http://127.0.0.1):",
                        theme.fg(theme.text_dim),
                    )),
                    r,
                );
                row_idx += 1;
            }
            if let Some(&r) = rows.get(row_idx) {
                render_input_box(
                    frame,
                    r,
                    &dialog.server_input,
                    "https://crewrouter.com",
                    theme,
                );
                row_idx += 2;
            }
            if let Some(&r) = rows.get(row_idx) {
                render_footer_buttons(
                    frame,
                    r,
                    " 下一步 (Enter) ",
                    " 返回 (Esc) ",
                    pointer,
                    theme,
                    &mut hits,
                );
            }
        }
        ConnectWizardStep::PairCode => {
            if let Some(&r) = rows.get(row_idx) {
                render_step_progress(frame, r, dialog.step, theme);
                row_idx += 1;
            }
            if let Some(&r) = rows.get(row_idx) {
                write_line(
                    frame,
                    Line::from(vec![
                        Span::styled(" 服务端: ", theme.mute()),
                        Span::styled(
                            ellipsize(&dialog.server_input, max_text_width),
                            theme.fg(theme.text_dim),
                        ),
                    ]),
                    r,
                );
                row_idx += 2;
            }
            if let Some(&r) = rows.get(row_idx) {
                write_line(
                    frame,
                    Line::from(Span::styled(
                        " 请输入 CrewRouter 网页端生成的配对码:",
                        theme.fg(theme.text_dim),
                    )),
                    r,
                );
                row_idx += 1;
            }
            if let Some(&r) = rows.get(row_idx) {
                render_input_box(frame, r, &dialog.code_input, "输入一次性配对码", theme);
                row_idx += 2;
            }
            if let Some(&r) = rows.get(row_idx) {
                render_footer_buttons(
                    frame,
                    r,
                    " 下一步 (Enter) ",
                    " 上一步 (Esc) ",
                    pointer,
                    theme,
                    &mut hits,
                );
            }
        }
        ConnectWizardStep::PairName => {
            if let Some(&r) = rows.get(row_idx) {
                render_step_progress(frame, r, dialog.step, theme);
                row_idx += 1;
            }
            if let Some(&r) = rows.get(row_idx) {
                write_line(
                    frame,
                    Line::from(vec![
                        Span::styled(" 服务端: ", theme.mute()),
                        Span::styled(
                            ellipsize(&dialog.server_input, max_text_width),
                            theme.fg(theme.text_dim),
                        ),
                    ]),
                    r,
                );
                row_idx += 2;
            }
            if let Some(&r) = rows.get(row_idx) {
                write_line(
                    frame,
                    Line::from(Span::styled(
                        " 请输入本机连接器名称 (留空默认使用主机名):",
                        theme.fg(theme.text_dim),
                    )),
                    r,
                );
                row_idx += 1;
            }
            if let Some(&r) = rows.get(row_idx) {
                render_input_box(frame, r, &dialog.name_input, "blora-workstation", theme);
                row_idx += 2;
            }
            if let Some(&r) = rows.get(row_idx) {
                let submit_label = if dialog.busy {
                    " 正在配对... "
                } else {
                    " 完成配对并上线 (Enter) "
                };
                render_footer_buttons(
                    frame,
                    r,
                    submit_label,
                    " 上一步 (Esc) ",
                    pointer,
                    theme,
                    &mut hits,
                );
            }
        }
    }

    if message_rows > 0 {
        let msg_rect = Rect::new(
            inner.x.saturating_add(1),
            inner.y.saturating_add(body_height),
            inner.width.saturating_sub(2),
            message_rows,
        );
        if let Some(err_msg) = &dialog.error {
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    format!("错误: {err_msg}"),
                    theme.fg(theme.rose),
                )))
                .wrap(Wrap { trim: false }),
                msg_rect,
            );
        } else if let Some(notice_msg) = &dialog.notice {
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    notice_msg.clone(),
                    theme.fg(theme.sage),
                )))
                .wrap(Wrap { trim: false }),
                msg_rect,
            );
        }
    }

    hits
}
