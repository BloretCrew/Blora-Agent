// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Safe display formatting for daemon event and run status records.

use crate::daemon_client::{RunRequestStatus, SessionSnapshot};
use serde_json::Value;

pub(super) fn event_display_line(sequence: u64, event: &Value) -> String {
    let kind = event["type"].as_str().unwrap_or("event");
    if kind == "run.recovery.acknowledged" {
        return format!(
            "[{sequence}] 用户声明已检查 history={} tools={} workspace={} external_systems={}；request {} → {}（side_effects_verified={}；该声明不证明副作用安全）",
            event["payload"]["history_reviewed"]
                .as_bool()
                .unwrap_or(false),
            event["payload"]["tool_evidence_reviewed"]
                .as_bool()
                .unwrap_or(false),
            event["payload"]["workspace_reviewed"]
                .as_bool()
                .unwrap_or(false),
            event["payload"]["external_systems_reviewed"]
                .as_bool()
                .unwrap_or(false),
            event["payload"]["request_id"].as_str().unwrap_or("unknown"),
            event["payload"]["replacement_request_id"]
                .as_str()
                .unwrap_or("unknown"),
            event["payload"]["side_effects_verified"]
                .as_bool()
                .unwrap_or(false)
        );
    }
    let summary = event["payload"]["text"].as_str().unwrap_or("");
    if summary.is_empty() {
        format!("[{sequence}] {kind}")
    } else {
        format!("[{sequence}] {kind}: {summary}")
    }
}

pub(super) fn run_request_notice(status: &RunRequestStatus) -> String {
    if status.status == "interrupted" {
        let base = format!(
            "request {}: interrupted (RunId: {}). 结果及副作用未知；",
            status.request_id,
            status.run_id.as_deref().unwrap_or("unknown")
        );
        if let Some(guidance) = &status.recovery_guidance {
            let checks = guidance.checks.join("; ");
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
                .collect::<Vec<_>>();
            format!(
                "{base} outcome={}, automatic_replay={}. 检查：{}。{}。记录的工具事件（不证明副作用）：{}。不要重试旧 ID，也不要宣称 exactly-once。",
                guidance.outcome,
                guidance.automatic_replay,
                checks,
                guidance.next_step,
                if tools.is_empty() {
                    "无/RunId未知".to_owned()
                } else {
                    tools.join("; ")
                }
            )
        } else {
            format!(
                "{base}先检查 canonical history/tool details，再核对工作区与外部系统；只有用户决定继续后才用新 request ID 提交。不要重试旧 ID，也不要宣称 exactly-once。"
            )
        }
    } else {
        format!(
            "request {}: {} (RunId: {}).",
            status.request_id,
            status.status,
            status.run_id.as_deref().unwrap_or("unknown")
        )
    }
}

pub(super) fn interrupted_run_notice(snapshot: &SessionSnapshot) -> Option<&'static str> {
    (snapshot.run_status.as_deref() == Some("interrupted")).then_some(
        "此 session 有 interrupted run；副作用结果未知且不会自动恢复。检查历史/工具详情及工作区后，再决定是否以新请求重新运行。",
    )
}
