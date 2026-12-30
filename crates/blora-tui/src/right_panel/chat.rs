// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
mod commands;
mod events;
mod render;
pub(in crate::right_panel) use events::handle_event;
#[cfg(test)]
use ratatui::text::Line;
pub(super) use render::{ChatRenderContext, render as render_chat};

impl SideChat {
    /// Clear transient slash input state after a command has been executed.
    pub(in crate::right_panel) fn finish_slash_command(&mut self) {
        self.draft.clear();
        self.cursor = 0;
        self.history.invalidate();
        self.slash_selected = 0;
        self.slash_dismissed = false;
    }

    pub(super) fn new(id: SessionId, workspace: &Path) -> Self {
        Self {
            id,
            workspace: workspace.to_path_buf(),
            projection: SessionProjection::new(),
            cancel: CancelToken::new(),
            running: false,
            draft: String::new(),
            cursor: 0,
            mentions: Default::default(),
            paste_preview: None,
            history: crate::conversation::InputHistory::default(),
            slash_selected: 0,
            slash_notice: None,
            slash_dismissed: false,
            rendered: 0.into(),
            max_scroll: 0.into(),
            unread: 0.into(),
            queue: VecDeque::new(),
            scroll: 0.into(),
            status: String::new(),
            route: None,
            permission: None,
            confirmed_permission: None,
            cache: Default::default(),
            tool_rows: Default::default(),
            bottom_badge: Default::default(),
        }
    }

    pub(super) fn finish_run(&mut self, status: String) {
        self.running = false;
        self.cancel.cancel();
        self.status = status;
    }

    pub(super) fn drain_completions(
        &mut self,
        receiver: &std::sync::mpsc::Receiver<(SessionId, String)>,
    ) -> bool {
        let mut changed = false;
        while let Ok((id, status)) = receiver.try_recv() {
            if id == self.id {
                self.finish_run(status);
                changed = true;
            }
        }
        changed
    }

    pub(super) fn close(&self) {
        self.cancel.cancel();
    }

    pub(super) fn sync_mentions(&mut self, sessions: &[blora_storage::SessionSummary]) {
        self.mentions
            .sync(&self.draft, self.cursor, Some(&self.id), sessions);
    }

    pub(super) fn mention_event(&mut self, event: &Event) -> bool {
        if !self
            .mentions
            .event(event, &mut self.draft, &mut self.cursor)
        {
            return false;
        }
        self.history.invalidate();
        true
    }

    pub(crate) fn title(&self) -> String {
        self.projection
            .session
            .as_ref()
            .and_then(|session| session.title.as_deref())
            .filter(|title| !title.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| i18n::tr("right.chat", "侧聊"))
    }
    pub(crate) fn permission(
        &self,
        fallback: blora_policy::PermissionMode,
    ) -> blora_policy::PermissionMode {
        self.permission
            .or_else(|| {
                self.projection
                    .permission_mode
                    .as_deref()
                    .and_then(blora_policy::PermissionMode::parse)
            })
            .unwrap_or(fallback)
    }
    pub(crate) fn set_permission(
        &mut self,
        mode: blora_policy::PermissionMode,
        main: blora_policy::PermissionMode,
    ) -> bool {
        let previous = self.permission(main);
        if mode == previous {
            return false;
        }
        self.permission = Some(mode);
        self.confirmed_permission = None;
        true
    }
    /// Explicitly select a side-chat permission mode from a user action. When
    /// entering full auto, mark the choice as confirmed and return true only
    /// for the first confirmation of that mode so the caller can emit one
    /// non-blocking warning.
    pub(crate) fn select_permission_explicit(
        &mut self,
        mode: blora_policy::PermissionMode,
        main: blora_policy::PermissionMode,
    ) -> bool {
        let previous = self.permission(main);
        let already_confirmed = mode == previous && self.is_permission_confirmed(mode);
        let changed = mode != previous;
        self.permission = Some(mode);
        if changed {
            self.confirmed_permission = None;
        }
        if mode == blora_policy::PermissionMode::Yolo && !already_confirmed {
            self.confirmed_permission = Some(mode);
            return true;
        }
        false
    }
    pub(crate) fn is_permission_confirmed(&self, mode: blora_policy::PermissionMode) -> bool {
        self.confirmed_permission == Some(mode) && self.permission(mode) == mode
    }
    pub(in crate::right_panel) fn apply_permission_plan_for_local(
        &mut self,
        plan: crate::slash_commands::PermissionCommandPlan,
        main_permission: blora_policy::PermissionMode,
    ) {
        let result = self.permission_plan_result(plan, main_permission);
        self.finish_permission_plan(result);
    }

    pub(in crate::right_panel) fn apply_permission_plan_for_daemon(
        &mut self,
        plan: crate::slash_commands::PermissionCommandPlan,
        main_permission: blora_policy::PermissionMode,
        client: Option<&crate::daemon_client::DaemonClient>,
    ) {
        let result = match plan {
            crate::slash_commands::PermissionCommandPlan::Set(next) => {
                let Some(client) = client else {
                    return self.finish_permission_plan(Err(
                        "侧聊权限切换失败：daemon 客户端不可用".to_owned(),
                    ));
                };
                match client.set_session_permission(
                    self.id.as_str(),
                    next,
                    next == blora_policy::PermissionMode::Yolo,
                ) {
                    Ok(_) => {
                        let entering_yolo = self.select_permission_explicit(next, main_permission);
                        Ok(self.permission_set_notice(next, entering_yolo))
                    }
                    Err(error) => Err(format!("侧聊权限切换失败：{error}")),
                }
            }
            other => self.permission_plan_result(other, main_permission),
        };
        self.finish_permission_plan(result);
    }

    fn permission_plan_result(
        &mut self,
        plan: crate::slash_commands::PermissionCommandPlan,
        main_permission: blora_policy::PermissionMode,
    ) -> Result<String, String> {
        let current = self.permission(main_permission);
        match plan {
            crate::slash_commands::PermissionCommandPlan::Query => {
                Ok(crate::slash_commands::permission_summary(current))
            }
            crate::slash_commands::PermissionCommandPlan::Message(message) => Ok(message),
            crate::slash_commands::PermissionCommandPlan::Set(next) => {
                let entering_yolo = self.select_permission_explicit(next, main_permission);
                Ok(self.permission_set_notice(next, entering_yolo))
            }
        }
    }

    fn permission_set_notice(
        &self,
        next: blora_policy::PermissionMode,
        entering_yolo: bool,
    ) -> String {
        if next == blora_policy::PermissionMode::Yolo && entering_yolo {
            crate::traffic_controls::bypass_warning(next)
        } else {
            crate::i18n::permission_changed(next)
        }
    }

    fn finish_permission_plan(&mut self, result: Result<String, String>) {
        self.slash_notice = Some(match result {
            Ok(message) | Err(message) => message,
        });
        self.finish_slash_command();
    }
    pub(in crate::right_panel) fn run_command(
        &mut self,
        runtime: &Runtime,
        command: &str,
        main: blora_policy::PermissionMode,
    ) {
        self.run_command_with_main(runtime, command, main);
    }

    pub(crate) fn run_command_default(&mut self, runtime: &Runtime, command: &str) {
        self.run_command_with_main(runtime, command, blora_policy::PermissionMode::Auto);
    }
    pub(crate) fn route(&self) -> Option<(&str, &str)> {
        self.route
            .as_ref()
            .map(|(model, provider)| (model.as_str(), provider.as_str()))
    }
    pub(crate) fn set_route(&mut self, model: String, provider: String) {
        self.route = Some((model, provider));
    }

    pub(super) fn viewport(&self, count: usize, height: usize) -> usize {
        let previous = self.rendered.replace(count);
        if self.scroll.get() > 0 && count > previous {
            self.scroll
                .set(self.scroll.get().saturating_add(count - previous));
            self.unread
                .set(self.unread.get().saturating_add(count - previous));
        }
        let max = count.saturating_sub(height);
        self.max_scroll.set(max);
        let distance = self.scroll.get().min(max);
        self.scroll.set(distance);
        if distance == 0 {
            self.unread.set(0);
        }
        distance
    }
    pub(super) fn scroll_page(&self, down: bool, page: usize) {
        let next = if down {
            self.scroll.get().saturating_sub(page)
        } else {
            self.scroll
                .get()
                .saturating_add(page)
                .min(self.max_scroll.get())
        };
        self.scroll.set(next);
        if next == 0 {
            self.unread.set(0);
        }
    }
    pub(super) fn insert(&mut self, text: &str) {
        crate::conversation::insert_input(&mut self.draft, &mut self.cursor, text);
        self.history.invalidate();
        self.slash_dismissed = false;
        self.slash_notice = None;
    }
    pub(super) fn edit(&mut self, key: crossterm::event::KeyEvent) {
        match key.code {
            KeyCode::Left
            | KeyCode::Right
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::Backspace
            | KeyCode::Delete => {
                crate::conversation::edit_input(&mut self.draft, &mut self.cursor, key);
                if matches!(key.code, KeyCode::Backspace | KeyCode::Delete) {
                    self.history.invalidate();
                }
                self.slash_dismissed = false;
                self.slash_notice = None;
            }
            KeyCode::Up | KeyCode::Down
                if self.history.browsing() || !self.draft.contains('\n') =>
            {
                self.history
                    .browse(&mut self.draft, key.code == KeyCode::Up);
                self.cursor = self.draft.len();
            }
            KeyCode::Up | KeyCode::Down => {
                crate::conversation::edit_input(&mut self.draft, &mut self.cursor, key);
                self.slash_dismissed = false;
                self.slash_notice = None;
            }
            KeyCode::Enter
                if key
                    .modifiers
                    .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
            {
                self.insert("\n")
            }
            KeyCode::Enter => self.send(),
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.insert(&c.to_string())
            }
            _ => {}
        }
    }
    pub(super) fn send(&mut self) {
        if self.draft.trim().is_empty() {
            return;
        }
        self.history.push_bounded(self.draft.clone(), 100);
        self.queue.push_back(std::mem::take(&mut self.draft));
        self.cursor = 0;
        self.history.invalidate();
        self.scroll.set(0);
    }
    #[cfg(test)]
    pub(super) fn lines(&self, width: usize, theme: &Theme) -> Vec<Line<'static>> {
        let mut cache = crate::view::TranscriptCache::default();
        cache.ensure(
            &self.projection,
            &self.id.to_string(),
            None,
            false,
            true,
            width,
            "你",
            theme,
        );
        cache.lines
    }
}
pub(super) use crate::conversation::draft_lines;
