// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Developer-run timing probes for TUI hot paths.
//!
//! Run with:
//! `cargo test -p blora-tui --lib perf_probe -- --nocapture --test-threads=1`

use super::*;
use blora_events::{EventEnvelope, KnownPayload, NewEvent};
use blora_session::{SessionProjection, TranscriptItem};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use std::hint::black_box;
use std::path::Path;
use std::time::{Duration, Instant};

fn build_model<'a>(
    projection: &'a SessionProjection,
    sessions: &'a [blora_storage::SessionSummary],
    sidebar: &'a SidebarState,
    running: bool,
) -> FrameModel<'a> {
    FrameModel {
        suppress_cursor: false,
        dialog_stack: &[],
        workspace: Path::new("/tmp"),
        sessions,
        index: 0,
        sidebar,
        right_panel: None,
        mobile_drawer: MobileDrawer::None,
        drawer_progress: 0.0,
        projection: Some(projection),
        pending: &[],
        input: "",
        status: "ready",
        notice: None,
        paste_preview: None,
        image_attachments: &[],
        image_zoom: None,
        passport_dialog: None,
        provider_dialog: None,
        add_provider_dialog: None,
        theme_dialog: None,
        connect_dialog: None,
        context_dialog: None,
        settings_dialog: None,
        harness_dialog: None,
        mcp_dialog: None,
        permission_dialog: None,
        tool_dialog: None,
        tool_detail_dialog: None,
        slash_hits: &[],
        slash_selected: 0,
        mentions: None,
        search: None,
        hide_tools: false,
        message_roles: true,
        scroll: 0,
        permission_mode: PermissionMode::Ask,
        model: "scripted",
        provider: "scripted",
        mode_menu: None,
        project_picker: None,
        folder_picker: None,
        question_dialog: None,
        session_picker: None,
        git_dialog: None,
        git_status: None,
        user_label: "you",
        running,
        tick: 0,
        pointer: None,
        reduce_motion: true,
        text_selection: None,
    }
}

fn history_projection(messages: usize) -> SessionProjection {
    let mut projection = SessionProjection::new();
    for index in 0..messages {
        projection.transcript.push(TranscriptItem::User {
            text: format!("Please inspect module {index} and explain the result."),
            attachments: Vec::new(),
            event_id: blora_types::EventId::generate(),
            origin: blora_session::UserInputOrigin::User,
        });
        projection.transcript.push(TranscriptItem::Assistant {
            text: format!(
                "Here is **answer {index}** with a list:\n\n- first item with `code`\n- second item with [a link](https://example.com/{index})\n\n```rust\nfn work_{index}(value: usize) -> usize {{\n    value * 2 + {index}\n}}\n```\n\nClosing paragraph for message {index}."
            ),
            event_id: blora_types::EventId::generate(),
        });
        projection.transcript.push(TranscriptItem::Tool {
            name: "shell".to_owned(),
            status: "completed".to_owned(),
            event_id: blora_types::EventId::generate(),
            arguments: Some(format!("{{\"command\":\"cargo test {index}\"}}")),
            output: Some(format!("test result: ok. {index} passed")),
            call_id: Some(format!("call-{index}")),
            attachments: Vec::new(),
        });
    }
    projection
}

fn live_projection(
    prefix: &str,
) -> (
    SessionProjection,
    blora_types::SessionId,
    blora_types::RunId,
) {
    let session_id = blora_types::SessionId::generate();
    let mut projection = SessionProjection::new();
    let created_session = EventEnvelope::stamped(
        NewEvent::new(
            session_id.clone(),
            KnownPayload::SessionCreated(blora_events::SessionCreated {
                title: None,
                workspace_path: "/tmp".to_owned(),
                mode: blora_types::Mode::Code,
                parent_session_id: None,
            }),
        ),
        1,
    )
    .unwrap();
    let run_id = blora_types::RunId::generate();
    let mut created_run = EventEnvelope::stamped(
        NewEvent::new(
            session_id.clone(),
            KnownPayload::RunCreated(blora_events::RunCreated {
                mode: blora_types::Mode::Code,
                model: Some("test-model".to_owned()),
                permission_mode: None,
            }),
        ),
        2,
    )
    .unwrap();
    created_run.run_id = Some(run_id.clone());
    for event in [&created_session, &created_run] {
        projection.apply(event).unwrap();
    }
    let mut delta = EventEnvelope::stamped(
        NewEvent::new(
            session_id.clone(),
            KnownPayload::AssistantDelta(blora_events::AssistantDelta {
                text: prefix.to_owned(),
            }),
        ),
        3,
    )
    .unwrap();
    delta.run_id = Some(run_id.clone());
    projection.apply(&delta).unwrap();
    (projection, session_id, run_id)
}

fn sessions(count: usize) -> Vec<blora_storage::SessionSummary> {
    (0..count)
        .map(|index| blora_storage::SessionSummary {
            id: blora_types::SessionId::generate(),
            parent_session_id: None,
            title: Some(format!("Session number {index} with a fairly long title")),
            workspace_path: "/tmp".to_owned(),
            mode: blora_types::Mode::Code,
            status: blora_types::SessionStatus::Active,
            updated_at: chrono::Utc::now(),
            last_sequence: index as u64,
            latest_run_status: None,
            has_user_input: true,
        })
        .collect()
}

fn per_iter(total: Duration, iterations: usize) -> f64 {
    total.as_secs_f64() * 1000.0 / iterations as f64
}

#[test]
#[ignore = "developer timing probe; run with --ignored --nocapture"]
fn perf_probe_draw_idle_and_rebuild() {
    let projection = history_projection(120);
    let sessions = sessions(120);
    let sidebar = SidebarState::default();
    let mut terminal = Terminal::new(TestBackend::new(160, 45)).unwrap();
    let mut cache = TranscriptCache::default();
    let theme = crate::theme::Theme::current();
    let model = build_model(&projection, &sessions, &sidebar, false);

    // Warm the transcript cache using the width the layout actually renders.
    let mut layout_hits = HitMap::default();
    terminal
        .draw(|frame| {
            layout_hits = draw(frame, &model, &mut cache);
        })
        .unwrap();
    let width = layout_hits.transcript.width.saturating_sub(2).max(8) as usize;
    cache.ensure_with_workspace(
        &projection,
        Path::new("/tmp"),
        "",
        None,
        false,
        true,
        width,
        "you",
        &theme,
    );
    terminal
        .draw(|frame| {
            black_box(draw(frame, &model, &mut cache));
        })
        .unwrap();

    let iterations = 100;
    let started = Instant::now();
    for _ in 0..iterations {
        terminal
            .draw(|frame| {
                black_box(draw(frame, &model, &mut cache));
            })
            .unwrap();
    }
    let idle_ms = per_iter(started.elapsed(), iterations);

    // Full rebuild triggered by a new transcript item.
    let mut changing = projection.clone();
    let started = Instant::now();
    for index in 0..20 {
        changing.transcript.push(TranscriptItem::Assistant {
            text: format!("new answer {index}"),
            event_id: blora_types::EventId::generate(),
        });
        cache.ensure_with_workspace(
            &changing,
            Path::new("/tmp"),
            "",
            None,
            false,
            true,
            width,
            "you",
            &theme,
        );
        let model = build_model(&changing, &sessions, &sidebar, false);
        terminal
            .draw(|frame| {
                black_box(draw(frame, &model, &mut cache));
            })
            .unwrap();
    }
    let rebuild_ms = per_iter(started.elapsed(), 20);

    let started = Instant::now();
    let items = projection.transcript.len();
    for _ in 0..iterations {
        let mut cold = TranscriptCache::default();
        cold.ensure_with_workspace(
            &projection,
            Path::new("/tmp"),
            "",
            None,
            false,
            true,
            width,
            "you",
            &theme,
        );
        black_box(cold);
    }
    let transcript_ms = per_iter(started.elapsed(), iterations);

    let (hits, misses, clears) = cache.unit_cache_stats();
    println!(
        "perf_probe: idle_frame={idle_ms:.3}ms rebuild_frame={rebuild_ms:.3}ms full_transcript_render={transcript_ms:.3}ms unit_cache_hits={hits} misses={misses} clears={clears} ({items} items, {} sessions)",
        sessions.len()
    );
}

#[test]
#[ignore = "developer timing probe; run with --ignored --nocapture"]
fn perf_probe_streaming_delta() {
    for live_chars in [4_000usize, 20_000, 60_000] {
        let mut live = String::new();
        for index in 0..(live_chars / 40) {
            live.push_str(&format!("streamed token block {index:04} "));
        }
        let (mut projection, session_id, run_id) = live_projection(&live);

        let sessions = sessions(20);
        let sidebar = SidebarState::default();
        let mut terminal = Terminal::new(TestBackend::new(160, 45)).unwrap();
        let mut cache = TranscriptCache::default();
        let theme = crate::theme::Theme::current();
        let mut layout_hits = HitMap::default();
        let probe_model = build_model(&projection, &sessions, &sidebar, true);
        terminal
            .draw(|frame| {
                layout_hits = draw(frame, &probe_model, &mut cache);
            })
            .unwrap();
        let width = layout_hits.transcript.width.saturating_sub(2).max(8) as usize;
        let session_key = projection
            .session
            .as_ref()
            .map(|session| session.id.as_str().to_owned())
            .unwrap_or_default();
        cache.ensure_with_workspace(
            &projection,
            Path::new("/tmp"),
            &session_key,
            None,
            false,
            true,
            width,
            "you",
            &theme,
        );

        let deltas = 120;
        let mut ensure_total = Duration::ZERO;
        let mut draw_total = Duration::ZERO;
        for index in 0..deltas {
            let mut delta = EventEnvelope::stamped(
                NewEvent::new(
                    session_id.clone(),
                    KnownPayload::AssistantDelta(blora_events::AssistantDelta {
                        text: format!(" tok{index:03}"),
                    }),
                ),
                4 + index as u64,
            )
            .unwrap();
            delta.run_id = Some(run_id.clone());
            projection.apply(&delta).unwrap();
            let ensure_started = Instant::now();
            cache.ensure_with_workspace(
                &projection,
                Path::new("/tmp"),
                &session_key,
                None,
                false,
                true,
                width,
                "you",
                &theme,
            );
            ensure_total += ensure_started.elapsed();
            let model = build_model(&projection, &sessions, &sidebar, true);
            let draw_started = Instant::now();
            terminal
                .draw(|frame| {
                    black_box(draw(frame, &model, &mut cache));
                })
                .unwrap();
            draw_total += draw_started.elapsed();
        }
        let frame_ms = per_iter(ensure_total + draw_total, deltas);
        println!(
            "perf_probe: streaming live={live_chars} chars frame={frame_ms:.3}ms ensure={:.3}ms draw={:.3}ms lines={}",
            per_iter(ensure_total, deltas),
            per_iter(draw_total, deltas),
            cache.lines.len()
        );
    }
}

#[test]
#[ignore = "developer timing probe; run with --ignored --nocapture"]
fn perf_probe_sidebar_many_sessions() {
    let sessions = sessions(600);
    let sidebar = SidebarState::default();
    let projection = SessionProjection::new();
    let model = build_model(&projection, &sessions, &sidebar, false);
    let mut terminal = Terminal::new(TestBackend::new(160, 45)).unwrap();
    let mut cache = TranscriptCache::default();
    let iterations = 100;
    let started = Instant::now();
    for _ in 0..iterations {
        terminal
            .draw(|frame| {
                black_box(draw(frame, &model, &mut cache));
            })
            .unwrap();
    }
    println!(
        "perf_probe: sidebar_600_sessions frame={:.3}ms",
        per_iter(started.elapsed(), iterations)
    );
}

#[test]
#[ignore = "developer timing probe; run with --ignored --nocapture"]
fn perf_probe_markdown_streaming() {
    let theme = crate::theme::Theme::current();
    let mut text = String::new();
    for index in 0..400 {
        text.push_str(&format!(
            "Paragraph {index} with **bold** and `code` and a [link](https://example.com/{index}).\n\n"
        ));
        if index % 10 == 9 {
            text.push_str(&format!(
                "```rust\nfn generated_{index}(value: usize) -> usize {{\n    value + {index}\n}}\n```\n\n"
            ));
        }
    }
    let mut state = crate::markdown::RenderState::default();
    let started = Instant::now();
    let mut out = Vec::new();
    for _ in 0..120 {
        text.push_str(" more streamed words for this paragraph");
        out = crate::markdown::render_incremental(&text, 120, None, &theme, &mut state);
    }
    println!(
        "perf_probe: markdown_incremental {} chars lines={} frame={:.3}ms",
        text.len(),
        out.len(),
        per_iter(started.elapsed(), 120)
    );
}

#[test]
#[ignore = "developer timing probe; run with --ignored --nocapture"]
fn perf_probe_live_tail_components() {
    use unicode_segmentation::UnicodeSegmentation;
    let mut text = String::new();
    for index in 0..1500 {
        text.push_str(&format!("streamed token block {index:04} "));
    }
    let theme = crate::theme::Theme::current();
    let iterations = 50;
    let started = Instant::now();
    for _ in 0..iterations {
        black_box(text.graphemes(true).count());
    }
    let graphemes_ms = per_iter(started.elapsed(), iterations);
    let started = Instant::now();
    for _ in 0..iterations {
        black_box(text.clone());
    }
    let clone_ms = per_iter(started.elapsed(), iterations);
    let mut state = crate::markdown::RenderState::default();
    let _ = crate::markdown::render_incremental(&text, 116, None, &theme, &mut state);
    let started = Instant::now();
    for _ in 0..iterations {
        black_box(crate::markdown::render_incremental(
            &text, 116, None, &theme, &mut state,
        ));
    }
    let markdown_ms = per_iter(started.elapsed(), iterations);
    println!(
        "perf_probe: live_tail {} chars graphemes={graphemes_ms:.3}ms clone={clone_ms:.3}ms markdown_unchanged={markdown_ms:.3}ms",
        text.len()
    );
}
