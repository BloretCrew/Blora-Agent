// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use super::super::{Action, Control, layout};
use super::SideChat;
use crate::view::FrameModel;
use crate::{i18n, theme::Theme};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::widgets::Paragraph;

pub(in crate::right_panel) struct ChatRenderContext<'a> {
    pub model: &'a FrameModel<'a>,
    pub theme: &'a Theme,
    pub focused: bool,
    pub reduce_motion: bool,
}

pub(in crate::right_panel) struct ChatRenderResult {
    pub controls: Vec<(Rect, Control)>,
    pub hits: Vec<(Rect, Action)>,
}

pub(in crate::right_panel) fn render(
    frame: &mut Frame<'_>,
    body: Rect,
    chat: &SideChat,
    context: ChatRenderContext<'_>,
) -> ChatRenderResult {
    let model = context.model;
    let theme = context.theme;
    let mut result = ChatRenderResult {
        controls: Vec::with_capacity(3),
        hits: Vec::with_capacity(31),
    };
    let row = Rect::new(body.x, body.bottom().saturating_sub(2), body.width, 1);
    let route_label = chat.route.as_ref().map(|(model, provider)| {
        let provider_label = crate::view::pretty_route_id(provider);
        let model_label = crate::view::display_model_name(model, provider);
        let mut label = String::with_capacity(provider_label.len() + model_label.len() + 1);
        label.push_str(&provider_label);
        label.push('/');
        label.push_str(&model_label);
        label
    });
    let permission_label = i18n::permission_name(chat.permission(model.permission_mode));
    let labels = [
        (Control::Permission, permission_label),
        (
            Control::Context,
            i18n::tr("dialog.context_usage", "上下文用量"),
        ),
        (
            Control::Provider,
            route_label.clone().unwrap_or_else(|| {
                let provider = crate::view::pretty_route_id(model.provider);
                let model_label = crate::view::display_model_name(model.model, model.provider);
                format!("{provider}/{model_label}")
            }),
        ),
    ];
    let fixed = [row.width.min(12), row.width.saturating_sub(12).min(8)];
    let mut x = row.x;
    for (index, (control, label)) in labels.into_iter().enumerate() {
        let width = if index < 2 {
            fixed[index]
        } else {
            row.right().saturating_sub(x)
        };
        if width == 0 {
            continue;
        }
        let rect = Rect::new(x, row.y, width, 1);
        let text = if control == Control::Context {
            i18n::tr("right.context", "上下文")
        } else {
            label
        };
        let style = if layout::hovered(rect, model.pointer) {
            theme.fg(theme.rose).bg(theme.bg_select)
        } else {
            theme.fg(theme.sage)
        };
        frame.render_widget(
            Paragraph::new(layout::clip(&text, width.saturating_sub(1) as usize)).style(style),
            rect,
        );
        result.controls.push((rect, control));
        x += width;
    }
    let pending_route = i18n::tr("right.route_pending", "首次发送时继承配置");
    let route = route_label.as_deref().unwrap_or(&pending_route);
    let header = format!(
        "{}\n{}\n{} · {} {} · {}",
        chat.title(),
        chat.workspace.display(),
        chat.status,
        i18n::tr("right.queued", "排队"),
        chat.queue.len(),
        route
    );
    frame.render_widget(
        Paragraph::new(header).style(theme.fg(theme.text_dim)),
        Rect::new(body.x, body.y, body.width, 3.min(body.height)),
    );
    let line_count = crate::conversation::draft_line_count(
        &chat.draft,
        chat.cursor,
        body.width.saturating_sub(3).max(1) as usize,
    );
    let height = (line_count as u16)
        .clamp(1, 5)
        .min(body.height.saturating_sub(6).max(1));
    let draft = Rect::new(
        body.x,
        body.bottom().saturating_sub(2 + height),
        body.width,
        height,
    );
    let slash_open =
        crate::slash::is_open(&chat.draft) && !chat.slash_dismissed && chat.paste_preview.is_none();
    let slash_hits = if slash_open {
        let mut hits = crate::slash::matches(&chat.draft);
        hits.retain(|command| {
            matches!(
                command.name,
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
        });
        hits
    } else {
        Vec::new()
    };
    let slash_height = if slash_open {
        (slash_hits.len().clamp(1, crate::slash::MAX_VISIBLE))
            .min(draft.y.saturating_sub(body.y + 3) as usize) as u16
    } else {
        0
    };
    let paste_height = if !slash_open && chat.mentions.height() == 0 && chat.paste_preview.is_some()
    {
        chat.paste_preview
            .as_deref()
            .map(str::lines)
            .map(Iterator::count)
            .unwrap_or(1)
            .clamp(1, 6) as u16
    } else {
        0
    };
    let notice_height = if !slash_open
        && chat.mentions.height() == 0
        && paste_height == 0
        && chat.slash_notice.is_some()
    {
        chat.slash_notice
            .as_deref()
            .map(str::lines)
            .map(Iterator::count)
            .unwrap_or(1)
            .clamp(1, 4) as u16
    } else {
        0
    };
    let overlay_height = paste_height.max(notice_height);
    let mention_height = chat.mentions.height().min(
        draft
            .y
            .saturating_sub(body.y + 3 + slash_height + overlay_height),
    );
    let mention_height = if slash_open { 0 } else { mention_height };
    let mention_area = Rect::new(
        body.x,
        draft.y.saturating_sub(mention_height),
        body.width,
        mention_height,
    );
    if slash_height > 0 {
        let menu = Rect::new(
            body.x,
            mention_area.y.saturating_sub(slash_height),
            body.width,
            slash_height,
        );
        for (row, command) in slash_hits.iter().take(slash_height as usize).enumerate() {
            let selected = row == chat.slash_selected;
            let label = format!("/{:<12} {}", command.name, command.about);
            frame.render_widget(
                Paragraph::new(layout::clip(&label, menu.width as usize)).style(if selected {
                    theme.fg(theme.rose).bg(theme.bg_select)
                } else {
                    theme.fg(theme.text_dim)
                }),
                Rect::new(menu.x, menu.y + row as u16, menu.width, 1),
            );
        }
    }
    if overlay_height > 0 {
        let overlay = Rect::new(
            body.x,
            mention_area.y.saturating_sub(overlay_height),
            body.width,
            overlay_height,
        );
        if let Some(preview) = chat.paste_preview.as_deref().filter(|_| paste_height > 0) {
            crate::view::render_notice(frame, overlay, preview, theme);
        } else if let Some(notice) = chat.slash_notice.as_deref() {
            crate::view::render_notice(frame, overlay, notice, theme);
        }
    }
    let content = Rect::new(
        body.x,
        body.y + 3,
        body.width,
        mention_area.y.saturating_sub(body.y + 3),
    );
    let mut side_model = FrameModel {
        suppress_cursor: model.suppress_cursor,
        dialog_stack: model.dialog_stack,
        workspace: model.workspace,
        sessions: model.sessions,
        index: model.index,
        sidebar: model.sidebar,
        right_panel: model.right_panel,
        mobile_drawer: model.mobile_drawer,
        drawer_progress: model.drawer_progress,
        projection: Some(&chat.projection),
        pending: model.pending,
        input: &chat.draft,
        paste_preview: model.paste_preview,
        image_attachments: &[],
        image_zoom: None,
        status: model.status,
        notice: model.notice,
        passport_dialog: model.passport_dialog,
        provider_dialog: model.provider_dialog,
        add_provider_dialog: model.add_provider_dialog,
        theme_dialog: model.theme_dialog,
        connect_dialog: model.connect_dialog,
        settings_dialog: model.settings_dialog,
        harness_dialog: model.harness_dialog,
        mcp_dialog: model.mcp_dialog,
        permission_dialog: model.permission_dialog,
        context_dialog: model.context_dialog,
        tool_dialog: model.tool_dialog,
        tool_detail_dialog: model.tool_detail_dialog,
        git_dialog: model.git_dialog,
        git_status: model.git_status,
        slash_hits: model.slash_hits,
        slash_selected: model.slash_selected,
        mentions: model.mentions,
        search: None,
        hide_tools: model.hide_tools,
        message_roles: model.message_roles,
        reduce_motion: model.reduce_motion,
        scroll: 0,
        permission_mode: model.permission_mode,
        model: model.model,
        provider: model.provider,
        mode_menu: model.mode_menu,
        project_picker: model.project_picker,
        folder_picker: model.folder_picker,
        question_dialog: model.question_dialog,
        session_picker: model.session_picker,
        user_label: model.user_label,
        running: chat.running,
        tick: model.tick,
        pointer: model.pointer,
        text_selection: None,
    };
    let mut cache = chat.cache.borrow_mut();
    cache.ensure(
        &chat.projection,
        chat.id.as_str(),
        None,
        model.hide_tools,
        model.message_roles,
        content.width.saturating_sub(2).max(8) as usize,
        model.user_label,
        theme,
    );
    let count = cache.lines.len() + usize::from(cache.live_visible && chat.running);
    let distance = chat.viewport(count, content.height as usize);
    side_model.scroll = distance;
    let (tool_rows, bottom_badge) =
        cache.render_with_reduce_motion(frame, content, &side_model, theme, context.reduce_motion);
    *chat.tool_rows.borrow_mut() = tool_rows;
    chat.bottom_badge.set(bottom_badge);
    crate::conversation::render_mentions(frame, mention_area, &chat.mentions, theme);
    let (cursor_row, cursor_col) =
        crate::conversation::render_editor(frame, draft, &side_model, theme, Some(chat.cursor));
    if !model.suppress_cursor && context.focused && cursor_col + 2 < draft.width && draft.height > 0
    {
        frame.set_cursor_position((draft.x + 2 + cursor_col, draft.y + cursor_row));
    }
    let controls = Rect::new(body.x, body.bottom() - 1, body.width, 1);
    let send = Rect::new(controls.x, controls.y, controls.width.min(8), 1);
    let cancel = Rect::new(
        send.right(),
        controls.y,
        controls.width.saturating_sub(send.width).min(8),
        1,
    );
    let bottom = Rect::new(
        cancel.right(),
        controls.y,
        controls.right().saturating_sub(cancel.right()),
        1,
    );
    for (rect, label, action) in [
        (send, i18n::tr("right.send", "发送"), Action::Send),
        (cancel, i18n::tr("right.cancel", "取消"), Action::Cancel),
        (
            bottom,
            if distance > 0 {
                format!(
                    "{} +{}",
                    i18n::tr("right.bottom", "到底部"),
                    chat.unread.get()
                )
            } else {
                String::new()
            },
            Action::Bottom,
        ),
    ] {
        frame.render_widget(
            Paragraph::new(label).style(theme.fg(theme.rose).bg(
                if layout::hovered(rect, model.pointer) {
                    theme.hairline
                } else {
                    theme.bg
                },
            )),
            rect,
        );
        result.hits.push((rect, action));
    }
    result
}
