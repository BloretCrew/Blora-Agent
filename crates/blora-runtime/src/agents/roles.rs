// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Built-in and workspace-defined subagent roles.

use super::SUBAGENT_TURNS;
use crate::config::HomeMode;

pub(super) struct RoleSpec {
    pub(super) duty: String,
    pub(super) budget: u32,
    pub(super) read_only: bool,
}

pub(super) fn normalize_role(role: &str) -> String {
    let role = role.trim();
    if !role.is_empty()
        && role.len() <= 64
        && role
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        role.to_owned()
    } else {
        "worker".to_owned()
    }
}

pub(super) fn resolve_role(
    workspace: &str,
    role: &str,
    home: &HomeMode,
    inherit_env: bool,
) -> RoleSpec {
    let builtin = match role {
        "research" => Some((
            "You are a read-only research subagent. Investigate with read_file, list_dir, glob, search, and git tools. Do not edit files. Back every finding with a path:line reference or the command output it came from.",
            6,
            true,
        )),
        "review" => Some((
            "You are a read-only review subagent. Inspect the code or change described below. Report concrete problems ordered by severity (bug, risk, style), each with a path:line reference and a suggested fix. Say so if you find nothing significant.",
            6,
            true,
        )),
        "plan" => Some((
            "You are a read-only planning subagent. Study the relevant code, then produce an ordered implementation plan: steps, files to touch, risks, and how to verify each step. Do not edit files.",
            4,
            true,
        )),
        "code" => Some((
            "You are an implementation subagent. Make the change described below, following the existing conventions. Run the most relevant build or test command to verify it.",
            8,
            false,
        )),
        _ => None,
    };
    if let Some((duty, budget, read_only)) = builtin {
        return RoleSpec {
            duty: duty.to_owned(),
            budget,
            read_only,
        };
    }
    let home = match home {
        HomeMode::Explicit(path) => Some(path.clone()),
        HomeMode::EnvironmentDefault if inherit_env => std::env::var_os("BLORA_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| dirs::home_dir().map(|path| path.join(".blora"))),
        _ => None,
    };
    let workspace_roles = std::path::Path::new(workspace).join(".blora/agents");
    for dir in std::iter::once(workspace_roles).chain(home.map(|path| path.join("agents"))) {
        for path in [
            dir.join(format!("{role}.md")),
            dir.join(role).join("AGENT.md"),
        ] {
            if let Ok(text) = std::fs::read_to_string(path) {
                return parse_role_text(&text);
            }
        }
    }
    RoleSpec {
        duty: "You are a subagent working on one self-contained task for a parent agent."
            .to_owned(),
        budget: SUBAGENT_TURNS,
        read_only: false,
    }
}

fn parse_role_text(text: &str) -> RoleSpec {
    let mut budget = SUBAGENT_TURNS;
    let mut read_only = false;
    let mut body = text.trim();
    if let Some(rest) = text.trim_start().strip_prefix("---")
        && let Some((front, tail)) = rest.split_once("\n---")
    {
        for line in front.lines() {
            if let Some((key, value)) = line.split_once(':') {
                match key.trim() {
                    "budget" | "turns" => {
                        if let Ok(value) = value.trim().parse::<u32>() {
                            budget = value.clamp(1, 40);
                        }
                    }
                    "readonly" | "read_only" => {
                        read_only = matches!(value.trim(), "true" | "yes" | "1")
                    }
                    _ => {}
                }
            }
        }
        body = tail.trim();
    }
    RoleSpec {
        duty: body.to_owned(),
        budget,
        read_only,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_role_frontmatter_sets_duty_budget_and_readonly() {
        let role = parse_role_text(
            "---\nreadonly: true\nbudget: 5\n---\nInspect reports without edits.\n",
        );
        assert!(role.read_only);
        assert_eq!(role.budget, 5);
        assert_eq!(role.duty, "Inspect reports without edits.");
    }

    #[test]
    fn workspace_roles_override_explicit_home_and_disabled_home_hides_it() {
        let workspace = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let home_file = home.path().join("agents/custom.md");
        std::fs::create_dir_all(home_file.parent().unwrap()).unwrap();
        std::fs::write(&home_file, "home role").unwrap();
        let workspace_str = workspace.path().to_str().unwrap();
        let explicit = HomeMode::Explicit(home.path().to_path_buf());
        assert_eq!(
            resolve_role(workspace_str, "custom", &explicit, false).duty,
            "home role"
        );
        assert_ne!(
            resolve_role(workspace_str, "custom", &HomeMode::Disabled, false).duty,
            "home role"
        );
        let local_file = workspace.path().join(".blora/agents/custom/AGENT.md");
        std::fs::create_dir_all(local_file.parent().unwrap()).unwrap();
        std::fs::write(local_file, "workspace role").unwrap();
        assert_eq!(
            resolve_role(workspace_str, "custom", &explicit, false).duty,
            "workspace role"
        );
    }

    #[test]
    fn invalid_role_names_fall_back_without_path_traversal() {
        assert_eq!(normalize_role("../outside"), "worker");
        assert_eq!(normalize_role("review"), "review");
    }
}
