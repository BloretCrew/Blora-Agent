// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::io::stdout;
use std::time::Instant;

use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::daemon_client::{ClientLease, DaemonClient, SessionSnapshot};
use crate::event_pump::{EventPump, Wake};
use crate::terminal_session::TerminalSession;
mod composer;
mod coordinator;
mod editor;
mod exit;
mod git;
mod input_event;
mod presentation;
mod recovery;
mod requests;
mod run_monitor;
mod runtime;
mod sessions;
mod state;
mod usage_view;
mod view;
use coordinator::{Coordinator, EventOutcome};
#[cfg(test)]
use editor::workspace_entry_names;
use exit::{apply_exit_key_result, handle_exit_key};
#[cfg(test)]
use state::session_is_busy;
pub(crate) use state::{AgentDetailsRefresh, AgentDetailsSource, refresh_agent_details};
use state::{ExitDecision, LeaseRenewal, exit_confirmation_decision, renew_lease_if_due};
use view::draw_page_with_content;
#[cfg(test)]
use view::event_display_line;
#[cfg(test)]
use view::run_request_notice;

pub fn run_daemon_client(client: DaemonClient) -> Result<(), Box<dyn std::error::Error>> {
    let _terminal_session = TerminalSession::enter_daemon()?;
    let event_pump = EventPump::new();
    event_pump.start_terminal_reader();
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout()))?;
    let mut ui = Coordinator::load(&client)?;
    ui.set_wake(event_pump.wake_sender());
    let mut animation = crate::view::ContentAnimation::default();
    animation.start_intro(Instant::now());
    let mut terminal_colors = crate::theme::TerminalColorSync::default();
    let mut reduce_motion = false;
    let mut next_preferences_refresh = Instant::now() + std::time::Duration::from_secs(1);
    let mut preferences_job: Option<
        std::sync::mpsc::Receiver<
            std::result::Result<crate::daemon_client::TuiPreferences, String>,
        >,
    > = None;
    let mut width = 80usize;
    loop {
        let now = Instant::now();
        let mut redraw_requested = false;
        if let Some(job) = preferences_job.as_ref() {
            match job.try_recv() {
                Ok(Ok(preferences)) => {
                    let changed = reduce_motion != preferences.reduce_motion;
                    reduce_motion = preferences.reduce_motion;
                    preferences_job = None;
                    if changed {
                        ui.set_layout(width, reduce_motion);
                        ui.request_redraw();
                        redraw_requested = true;
                    }
                }
                Ok(Err(_)) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    preferences_job = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if preferences_job.is_none() && now >= next_preferences_refresh {
            next_preferences_refresh = now + std::time::Duration::from_secs(1);
            let client = client.clone();
            let wake = event_pump.wake_sender();
            let (tx, rx) = std::sync::mpsc::channel();
            preferences_job = Some(rx);
            std::thread::spawn(move || {
                let preferences = client.tui_preferences().map_err(|error| error.to_string());
                let _ = tx.send(preferences);
                wake.notify();
            });
        }
        width = terminal_width(&terminal);
        ui.set_layout(width, reduce_motion);
        if let Some(view) = ui.next_frame() {
            terminal.draw(|frame| {
                draw_page_with_content(frame, &view, Some(&mut animation), reduce_motion, now)
            })?;
        }
        let (osc_sequences, terminal_color_animating) = terminal_colors.tick(now, reduce_motion);
        if !osc_sequences.is_empty() {
            use std::io::Write as _;
            let mut out = stdout();
            let _ = out.write_all(osc_sequences.as_bytes());
            let _ = out.flush();
        }
        let animating = animation.active(now) || ui.reveal_active(now) || terminal_color_animating;
        ui.tick(&client, now, width);
        let animating =
            animating || animation.active(now) || ui.reveal_active(now) || terminal_color_animating;
        if animating || ui.needs_redraw() || redraw_requested {
            ui.request_redraw();
        }
        let wake = match event_pump.recv_timeout(ui.poll_delay(animating)) {
            Ok(wake) => wake,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err("terminal event loop closed".into());
            }
        };
        let event = match wake {
            Wake::Background => {
                ui.request_redraw();
                continue;
            }
            Wake::Runtime(_) => continue,
            Wake::Terminal(event) => event,
        };
        if let EventOutcome::ExitRequested(key) = ui.handle_event(&client, event, width) {
            let (lease, message) = ui.exit_context();
            let result = handle_exit_key(
                key,
                &client,
                lease,
                &mut terminal,
                &mut animation,
                message,
                reduce_motion,
                Instant::now(),
                &event_pump,
            )?;
            if apply_exit_key_result(result, message) {
                break;
            }
        }
    }
    ui.leave(&client);
    Ok(())
}

fn terminal_width(terminal: &Terminal<CrosstermBackend<std::io::Stdout>>) -> usize {
    terminal
        .size()
        .map(|size| size.width as usize)
        .unwrap_or(80)
}

#[cfg(test)]
mod tests {
    use super::state::pending_input_fields;
    use super::view::session_projection_transcript;
    use super::*;
    use serde_json::Value;

    fn decode_snapshot(value: Value) -> SessionSnapshot {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn session_snapshot_and_pending_input_fail_closed_on_malformed_fields() {
        assert!(pending_input_fields(None).is_none());
        assert!(pending_input_fields(Some(&serde_json::json!({"request_id":"ask_1"}))).is_none());
        assert_eq!(
            pending_input_fields(Some(&serde_json::json!({
                "request_id":"ask_1",
                "question":"Ship it?"
            }))),
            Some(("ask_1", "Ship it?"))
        );
        assert!(
            serde_json::from_value::<SessionSnapshot>(serde_json::json!({
                "id":"ses_test",
                "workspace_path":"/workspace",
                "mode":"code",
                "last_sequence":0
            }))
            .is_err()
        );
    }

    #[test]
    fn workspace_browser_hides_git_metadata_entries() {
        let response = serde_json::json!({"entries":[".git/", "src/", "README.md"]});
        assert_eq!(workspace_entry_names(&response), vec!["src/", "README.md"]);
    }

    #[test]
    fn transcript_projection_shows_safe_tool_and_question_details() {
        let snapshot = decode_snapshot(serde_json::json!({
            "id":"ses_test",
            "title":"test",
            "workspace_path":"/workspace",
            "mode":"code",
            "status":"active",
            "last_sequence":2,
            "run_status":"idle",
            "transcript": [
                {
                    "kind": "tools",
                    "text": "read_file completed",
                    "details": {
                        "type": "tools",
                        "calls": [{"name":"read_file","status":"completed","arguments":"secret path","output":"secret content"}]
                    }
                },
                {
                    "kind": "question.pending",
                    "text": "Ship it?",
                    "details": {"type":"question","options":["Yes","No"],"status":"pending"}
                }
            ]
        }));
        let (projected, _) = session_projection_transcript(&snapshot, 80);
        let lines = projected
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        assert!(lines.join("\n").contains("read_file (completed)"));
        assert!(
            lines
                .join("\n")
                .contains("question (pending; Yes / No): Ship it?")
        );
        assert!(lines.iter().all(|line| !line.contains("secret")));
    }

    #[test]
    fn recovery_ack_event_is_rendered_as_a_persistent_review_record() {
        let event = serde_json::json!({
            "type":"run.recovery.acknowledged",
            "payload":{
                "request_id":"req_interrupted",
                "replacement_request_id":"req_new",
                "side_effects_verified":false,
                "history_reviewed":true,
                "tool_evidence_reviewed":true,
                "workspace_reviewed":true,
                "external_systems_reviewed":true
            }
        });
        let line = event_display_line(42, &event);
        assert!(line.contains("history=true tools=true workspace=true external_systems=true"));
        assert!(line.contains("req_interrupted → req_new"));
        assert!(line.contains("side_effects_verified=false"));
        assert!(line.contains("不证明副作用安全"));
    }

    #[test]
    fn run_request_notice_distinguishes_interrupted_from_terminal_status() {
        let interrupted = crate::daemon_client::RunRequestStatus {
            session_id: "ses_x".to_owned(),
            request_id: "req_old".to_owned(),
            status: "interrupted".to_owned(),
            run_id: None,
            recovery_replacement_request_id: None,
            recovery_guidance: Some(crate::daemon_client::RecoveryGuidance {
                outcome: "unknown".to_owned(),
                automatic_replay: false,
                checks: vec![
                    "history and tools".to_owned(),
                    "workspace changes".to_owned(),
                ],
                next_step: "only after user decision, submit a new request ID".to_owned(),
                recorded_tools: Vec::new(),
            }),
        };
        let notice = run_request_notice(&interrupted);
        assert!(notice.contains("结果及副作用未知"));
        assert!(notice.contains("RunId: unknown"));
        assert!(notice.contains("history and tools"));
        assert!(notice.contains("automatic_replay=false"));
        assert!(notice.contains("only after user decision"));

        let completed = crate::daemon_client::RunRequestStatus {
            session_id: "ses_x".to_owned(),
            request_id: "req_done".to_owned(),
            status: "succeeded".to_owned(),
            run_id: Some("run_x".to_owned()),
            recovery_replacement_request_id: None,
            recovery_guidance: None,
        };
        assert_eq!(
            run_request_notice(&completed),
            "request req_done: succeeded (RunId: run_x)."
        );
    }

    #[test]
    fn interrupted_run_notice_warns_about_unknown_side_effects() {
        let notice = view::interrupted_run_notice(&decode_snapshot(serde_json::json!({
            "id":"ses_test",
            "title":"test",
            "workspace_path":"/workspace",
            "mode":"code",
            "status":"active",
            "last_sequence":0,
            "run_status":"interrupted"
        })))
        .expect("interrupted run notice");
        assert!(notice.contains("副作用结果未知"));
        assert!(
            view::interrupted_run_notice(&decode_snapshot(serde_json::json!({
                "id":"ses_test",
                "title":"test",
                "workspace_path":"/workspace",
                "mode":"code",
                "status":"active",
                "last_sequence":0,
                "run_status":"succeeded"
            })))
            .is_none()
        );
    }

    #[test]
    fn unknown_session_status_is_treated_as_busy_for_switching() {
        let make = |status: Option<&str>| {
            let mut value = serde_json::json!({
                "id":"ses_test",
                "title":"test",
                "workspace_path":"/workspace",
                "mode":"code",
                "status":"active",
                "last_sequence":0
            });
            if let Some(status) = status {
                value["run_status"] = serde_json::json!(status);
            }
            decode_snapshot(value)
        };
        assert!(!session_is_busy(&make(Some("idle"))));
        assert!(session_is_busy(&make(Some("running"))));
        assert!(session_is_busy(&make(Some("waiting_approval"))));
        assert!(!session_is_busy(&make(None)));
        assert!(session_is_busy(&make(Some("future_unknown_status"))));
    }

    #[test]
    fn malformed_session_snapshot_is_rejected_by_typed_decoder() {
        let missing_lifecycle_status = serde_json::json!({
            "id":"ses_test",
            "title":"test",
            "workspace_path":"/workspace",
            "mode":"code",
            "last_sequence":0,
            "run_status":"idle"
        });
        assert!(serde_json::from_value::<SessionSnapshot>(missing_lifecycle_status).is_err());

        let missing_workspace = serde_json::json!({
            "id":"ses_test",
            "title":"test",
            "mode":"code",
            "status":"active",
            "last_sequence":0,
            "run_status":"idle"
        });
        assert!(serde_json::from_value::<SessionSnapshot>(missing_workspace).is_err());

        let malformed_transcript = serde_json::json!({
            "id":"ses_test",
            "title":"test",
            "workspace_path":"/workspace",
            "mode":"code",
            "status":"active",
            "last_sequence":1,
            "run_status":"idle",
            "transcript":[{"text":"message"}]
        });
        assert!(serde_json::from_value::<SessionSnapshot>(malformed_transcript).is_err());
    }
}
