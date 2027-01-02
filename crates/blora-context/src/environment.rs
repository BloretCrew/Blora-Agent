// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

/// Environment facts captured once per run so they stay stable across turns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnvSnapshot {
    pub workspace: String,
    pub date: String,
    /// Current local time captured at run start (e.g. `2027-01-02 08:15:00 CST UTC+8`).
    pub local_time: String,
    pub os: String,
    pub git: Option<String>,
    /// Permission mode for this run (`plan`, `ask`, `auto-edit`, `yolo`).
    pub permission_mode: String,
    /// Workspace-relative shell directory remembered for this session.
    pub shell_cwd: String,
    /// Latest update_plan checklist, re-rendered every turn so it survives compaction.
    pub plan: Option<String>,
    /// Completed context compactions in this session.
    pub compactions: u32,
}

impl EnvSnapshot {
    /// Capture the workspace environment. Git output is bounded and best-effort.
    #[must_use]
    pub fn capture(workspace: &str) -> Self {
        Self::capture_with_mode(workspace, "ask")
    }

    #[must_use]
    pub fn capture_with_mode(workspace: &str, permission_mode: &str) -> Self {
        Self::capture_with_options(workspace, permission_mode, true)
    }

    #[must_use]
    pub fn capture_with_options(
        workspace: &str,
        permission_mode: &str,
        include_git_snapshot: bool,
    ) -> Self {
        let now = chrono::Local::now();
        Self {
            workspace: workspace.to_owned(),
            date: now.format("%Y-%m-%d").to_string(),
            local_time: format_local_time(&now),
            os: std::env::consts::OS.to_owned(),
            git: include_git_snapshot
                .then(|| git_snapshot(workspace))
                .flatten(),
            permission_mode: permission_mode.to_owned(),
            shell_cwd: ".".to_owned(),
            plan: None,
            compactions: 0,
        }
    }

    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::from("<environment_context>\n");
        out.push_str(&format!("Workspace: {}\n", self.workspace));
        out.push_str(&format!("OS: {}\n", self.os));
        out.push_str(&format!("Date: {}\n", self.date));
        if !self.local_time.is_empty() {
            out.push_str(&format!("Local time: {}\n", self.local_time));
        }
        if !self.permission_mode.is_empty() {
            out.push_str(&format!("Permission mode: {}\n", self.permission_mode));
            out.push_str(match self.permission_mode.as_str() {
                "plan" => {
                    "Plan mode is read-only: explore with read_file, list_dir, search, and inspection-only shell commands, then write the plan to .blora/plan.md (the only writable path) and finish with a summary of the plan. Do not attempt other edits.\n"
                }
                "ask" => "Writes and mutating shell commands will pause for user approval.\n",
                "auto-edit" => {
                    "File edits inside the workspace are pre-approved; mutating shell commands still pause for approval.\n"
                }
                _ => "Writes and shell commands are pre-approved; dangerous commands still pause for approval.\n",
            });
        }
        if !self.shell_cwd.is_empty() {
            out.push_str(&format!(
                "Shell cwd: {} (relative to the workspace; shell starts here until cd or cwd changes it)\n",
                self.shell_cwd
            ));
        }
        if let Some(git) = &self.git {
            out.push_str("Git status (snapshot at run start; run git_status for live state):\n");
            out.push_str(git);
            out.push('\n');
        }
        if self.compactions > 0 {
            out.push_str(&format!(
                "Context compactions so far: {} (earlier turns are summarised; re-read files instead of trusting remembered details{})\n",
                self.compactions,
                if self.compactions >= super::compaction::WARNING_THRESHOLD {
                    "; suggest the user start a fresh session for unrelated work"
                } else {
                    ""
                }
            ));
        }
        if let Some(plan) = self.plan.as_deref().filter(|plan| !plan.trim().is_empty()) {
            out.push_str("Current plan (from update_plan; keep it current):\n");
            out.push_str(plan.trim_end());
            out.push('\n');
        }
        out.push_str("</environment_context>");
        out
    }
}

fn format_local_time(now: &chrono::DateTime<chrono::Local>) -> String {
    let offset = now.format("%z").to_string();
    let label = match offset.as_str() {
        "+0000" => "UTC".to_owned(),
        "+0800" => "CST UTC+8".to_owned(),
        other if other.len() == 5 => {
            let sign = &other[..1];
            let hours: &str = &other[1..3];
            let minutes: &str = &other[3..];
            if minutes == "00" {
                format!("UTC{sign}{}", hours.trim_start_matches('0'))
            } else {
                format!("UTC{sign}{hours}:{minutes}")
            }
        }
        _ => offset,
    };
    format!("{} {}", now.format("%Y-%m-%d %H:%M:%S"), label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatted_local_time_has_date_clock_and_zone_suffix() {
        let now = chrono::Local::now();
        let text = format_local_time(&now);
        let parts: Vec<&str> = text.split_whitespace().collect();
        assert!(parts.len() >= 3, "{text}");
        assert_eq!(parts[0], now.format("%Y-%m-%d").to_string());
        assert_eq!(parts[1], now.format("%H:%M:%S").to_string());
    }

    #[test]
    fn rendered_snapshot_includes_local_time() {
        let snapshot = EnvSnapshot {
            date: "2027-01-02".to_owned(),
            local_time: "2027-01-02 08:15:00 CST UTC+8".to_owned(),
            ..Default::default()
        };
        assert!(
            snapshot
                .render()
                .contains("Local time: 2027-01-02 08:15:00 CST UTC+8")
        );
    }
}

fn git_snapshot(workspace: &str) -> Option<String> {
    let output = std::process::Command::new("git")
        .args(["status", "--short", "--branch"])
        .current_dir(workspace)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if text.is_empty() {
        None
    } else {
        Some(text.chars().take(2000).collect())
    }
}
