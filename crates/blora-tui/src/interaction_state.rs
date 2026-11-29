// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Input filtering, click tracking, and animation state for the main TUI.

use super::*;

pub(super) const TOOL_SUMMARY_DOUBLE_CLICK: Duration = Duration::from_millis(500);
pub(super) const SCROLL_ANIMATION_DURATION: Duration = Duration::from_millis(180);
pub(super) const DRAWER_ANIMATION_DURATION: Duration = Duration::from_millis(280);

#[derive(Default)]
pub(super) struct ScrollAnimation {
    from: usize,
    pub(super) to: usize,
    started: Option<Instant>,
}

#[derive(Default)]
pub(super) struct DrawerAnimation {
    from: f64,
    pub(super) to: f64,
    started: Option<Instant>,
}

impl DrawerAnimation {
    pub(super) fn set(&mut self, target: f64, now: Instant) {
        if self.to == target {
            return;
        }
        self.from = self.value(now);
        self.to = target;
        self.started = Some(now);
    }
    pub(super) fn value(&self, now: Instant) -> f64 {
        let Some(started) = self.started else {
            return self.to;
        };
        let t = now.saturating_duration_since(started).as_secs_f64()
            / DRAWER_ANIMATION_DURATION.as_secs_f64();
        let t = t.clamp(0.0, 1.0);
        let eased = t * t * (3.0 - 2.0 * t);
        self.from + (self.to - self.from) * eased
    }
    pub(super) fn active(&self, now: Instant) -> bool {
        self.started.is_some_and(|at| {
            now.saturating_duration_since(at) < DRAWER_ANIMATION_DURATION && self.from != self.to
        })
    }
}

impl ScrollAnimation {
    pub(super) fn set_target(&mut self, current: usize, target: usize, now: Instant) {
        self.from = self.value(current, now);
        self.to = target;
        self.started = Some(now);
    }

    pub(super) fn value(&self, fallback: usize, now: Instant) -> usize {
        let Some(started) = self.started else {
            return fallback;
        };
        let t = (now.saturating_duration_since(started).as_secs_f64()
            / SCROLL_ANIMATION_DURATION.as_secs_f64())
        .clamp(0.0, 1.0);
        let eased = 1.0 - (1.0 - t).powi(3);
        (self.from as f64 + (self.to as f64 - self.from as f64) * eased)
            .round()
            .max(0.0) as usize
    }

    pub(super) fn active(&self, now: Instant) -> bool {
        self.started.is_some_and(|started| {
            now.saturating_duration_since(started) < SCROLL_ANIMATION_DURATION
                && self.from != self.to
        })
    }
}

#[derive(Default)]
pub(super) struct ToolSummaryClick {
    pending: Option<(view::Hit, Instant)>,
}

impl ToolSummaryClick {
    pub(super) fn register(&mut self, hit: Option<&view::Hit>, now: Instant) -> bool {
        let Some(hit @ (view::Hit::ToolSummary(_) | view::Hit::SideToolSummary(_, _))) = hit else {
            self.pending = None;
            return false;
        };
        if self.pending.as_ref().is_some_and(|(previous, time)| {
            previous == hit && now.saturating_duration_since(*time) <= TOOL_SUMMARY_DOUBLE_CLICK
        }) {
            self.pending = None;
            return true;
        }
        self.pending = Some((hit.clone(), now));
        false
    }
}

pub(super) fn git_file_double_click(
    pending: &mut Option<(String, Instant)>,
    path: &str,
    now: Instant,
) -> bool {
    if pending.as_ref().is_some_and(|(previous, at)| {
        previous == path && now.saturating_duration_since(*at) <= Duration::from_millis(500)
    }) {
        *pending = None;
        true
    } else {
        *pending = Some((path.to_owned(), now));
        false
    }
}

pub(super) fn global_quit(event: &Event) -> bool {
    matches!(event, Event::Key(key)
        if key.kind == KeyEventKind::Press
            && key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c' | 'q')))
}

pub(super) fn closing_consumes_input(visuals: &dialogs::DialogVisuals, event: &Event) -> bool {
    visuals.closing_barrier() && !global_quit(event)
}

#[cfg(test)]
mod scroll_animation_tests {
    use super::{SCROLL_ANIMATION_DURATION, ScrollAnimation};
    use std::time::{Duration, Instant};

    #[test]
    fn scroll_interpolates_and_finishes_at_target() {
        let start = Instant::now();
        let mut animation = ScrollAnimation::default();
        animation.set_target(0, 12, start);
        assert_eq!(animation.value(12, start), 0);
        assert!(animation.value(12, start + SCROLL_ANIMATION_DURATION / 2) > 0);
        assert_eq!(animation.value(12, start + SCROLL_ANIMATION_DURATION), 12);
        assert!(!animation.active(start + SCROLL_ANIMATION_DURATION));
    }

    #[test]
    fn retarget_starts_from_current_interpolated_position() {
        let start = Instant::now();
        let mut animation = ScrollAnimation::default();
        animation.set_target(0, 12, start);
        let mid = start + SCROLL_ANIMATION_DURATION / 2;
        let current = animation.value(12, mid);
        animation.set_target(current, 0, mid);
        assert_eq!(animation.value(0, mid), current);
        assert!(animation.value(0, mid + Duration::from_millis(30)) < current);
    }
}

#[cfg(test)]
mod input_history_tests {
    use super::*;
    use crate::conversation::browse_input_history;
    use crate::dialogs::DialogId;
    use crossterm::event::{Event, KeyCode, KeyModifiers, MouseButton};
    #[test]
    fn closing_animation_consumes_keyboard_mouse_scroll_and_paste_but_not_quit() {
        use crossterm::event::{KeyEvent, MouseEvent, MouseEventKind};
        let start = Instant::now();
        let mut visuals = dialogs::DialogVisuals::default();
        visuals.sync(&[DialogId::Settings], start);
        visuals.sync(&[], start + dialogs::TRANSITION_DURATION);
        for event in [
            Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Event::Key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL)),
            Event::Paste("should not reach draft".into()),
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::ScrollDown,
                column: 1,
                row: 1,
                modifiers: KeyModifiers::NONE,
            }),
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 1,
                row: 1,
                modifiers: KeyModifiers::NONE,
            }),
        ] {
            assert!(closing_consumes_input(&visuals, &event));
            assert!(!global_quit(&event));
        }
        for code in ['c', 'q'] {
            let event = Event::Key(KeyEvent::new(KeyCode::Char(code), KeyModifiers::CONTROL));
            assert!(!closing_consumes_input(&visuals, &event));
            assert!(global_quit(&event));
        }
        visuals.sync(&[], start + dialogs::TRANSITION_DURATION * 2);
        assert!(!closing_consumes_input(
            &visuals,
            &Event::Paste("draft".into())
        ));
    }

    #[test]
    fn arrows_browse_history_and_restore_unsubmitted_draft() {
        let history = vec!["first".into(), "second".into()];
        let mut index = None;
        let mut draft = String::new();
        let mut input = "unfinished".to_owned();
        for expected in ["second", "first", "first"] {
            browse_input_history(&history, &mut index, &mut draft, &mut input, true);
            assert_eq!(input, expected);
        }
        for expected in ["second", "unfinished", "unfinished"] {
            browse_input_history(&history, &mut index, &mut draft, &mut input, false);
            assert_eq!(input, expected);
        }
        assert!(index.is_none());
    }
    #[test]
    fn empty_history_preserves_input_and_editing_starts_new_draft() {
        let mut index = None;
        let mut draft = String::new();
        let mut input = "draft".to_owned();
        browse_input_history(&[], &mut index, &mut draft, &mut input, true);
        assert_eq!(input, "draft");
        let history = vec!["old".into()];
        browse_input_history(&history, &mut index, &mut draft, &mut input, true);
        input.push_str(" edited");
        index = None;
        browse_input_history(&history, &mut index, &mut draft, &mut input, true);
        browse_input_history(&history, &mut index, &mut draft, &mut input, false);
        assert_eq!(input, "old edited");
    }
}
