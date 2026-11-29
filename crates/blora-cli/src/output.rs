// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Stable plain-text formatters for daemon session and run status output.

pub(super) fn format_daemon_session_list(
    sessions: &[blora_tui::daemon_client::DaemonSessionSummary],
) -> String {
    sessions
        .iter()
        .map(|session| {
            format!(
                "{}  {}  {}  {}  seq={}",
                session.id,
                session.status,
                session.mode,
                session.title.as_deref().unwrap_or("-"),
                session.last_sequence
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn format_daemon_session_snapshot(
    snapshot: &blora_tui::daemon_client::SessionSnapshot,
) -> String {
    let mut lines = vec![format!(
        "{}  {}  {}  {}  seq={}",
        snapshot.id,
        snapshot.status,
        snapshot.mode,
        snapshot.title.as_deref().unwrap_or("-"),
        snapshot.last_sequence
    )];
    lines.extend(snapshot.transcript.iter().map(|item| {
        let detail = match item.details.as_ref() {
            Some(blora_tui::daemon_client::SessionTranscriptDetails::Tools { calls }) => calls
                .iter()
                .map(|call| format!("{} ({})", call.name, call.status))
                .collect::<Vec<_>>()
                .join(", "),
            Some(blora_tui::daemon_client::SessionTranscriptDetails::Question {
                status, ..
            }) => format!("({status})"),
            None => String::new(),
        };
        if detail.is_empty() {
            format!("{}: {}", item.kind, item.text)
        } else {
            format!("{} {}: {}", item.kind, detail, item.text)
        }
    }));
    lines.join("\n")
}

pub(super) fn format_daemon_run_request_status(
    status: &blora_tui::daemon_client::RunRequestStatus,
) -> String {
    let mut output = format!(
        "session_id: {}\nrequest_id: {}\nstatus: {}\nrun_id: {}",
        status.session_id,
        status.request_id,
        status.status,
        status.run_id.as_deref().unwrap_or("unknown")
    );
    if status.status == "interrupted" {
        if let Some(guidance) = &status.recovery_guidance {
            output.push_str(&format!(
                "\nrecovery guidance: outcome={}, automatic_replay={}; checks: {}; next step: {}",
                guidance.outcome,
                guidance.automatic_replay,
                guidance.checks.join("; "),
                guidance.next_step
            ));
            if !guidance.recorded_tools.is_empty() {
                let tools = guidance
                    .recorded_tools
                    .iter()
                    .map(|tool| {
                        format!(
                            "#{} {} {} — {}",
                            tool.sequence,
                            tool.tool.as_deref().unwrap_or("unknown tool"),
                            tool.event,
                            tool.verification_focus
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
                output.push_str(&format!(
                    "\nrecorded tool events (not proof of side effects): {tools}"
                ));
            }
        } else {
            output.push_str("\nrecovery guidance: outcome and external side effects are unknown; inspect canonical session history, tools, workspace changes, and affected external systems, then only proceed with a new request_id after explicit user decision.");
        }
    }
    output
}

pub(super) fn format_run_request_status(record: &blora_storage::RunRequestRecord) -> String {
    let mut output = format!(
        "session_id: {}\nrequest_id: {}\nstatus: {}\nrun_id: {}\naccepted_at: {}\nupdated_at: {}",
        record.session_id,
        record.request_id,
        record.status,
        record.run_id.as_deref().unwrap_or("unknown"),
        record.accepted_at,
        record.updated_at,
    );
    if record.status == "interrupted" {
        output.push_str("\nrecovery guidance: outcome and external side effects are unknown; (1) inspect canonical session history and each tool request/completion; (2) inspect workspace changes and affected external systems; (3) only after the user decides how to proceed, submit a new request with a new request_id. Do not retry the interrupted request_id or claim exactly-once recovery.");
    }
    output
}
