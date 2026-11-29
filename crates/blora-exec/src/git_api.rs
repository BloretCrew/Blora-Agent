// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Machine-readable Git status snapshot collection.

use super::{GitIndicator, LocalBackend, command, parse_git_indicator};
use blora_types::{BloraError, Result};

impl LocalBackend {
    /// Header-sized Git snapshot. Three commands, no diff, log, or directory listing.
    /// Fails when `path` is not a Git work tree so callers can hide the indicator.
    pub fn git_indicator(&self) -> Result<GitIndicator> {
        self.policy
            .require(self.policy.file_read(), "git_indicator")?;
        let status = self.git_strict(&[
            "status",
            "--porcelain=v2",
            "--branch",
            "--untracked-files=normal",
        ])?;
        let numstat = self
            .git_strict(&["diff", "--numstat", "HEAD"])
            .unwrap_or_default();
        let stashes = self
            .git_strict(&["stash", "list", "--format=%gd"])
            .unwrap_or_default();
        Ok(parse_git_indicator(&status, &numstat, &stashes))
    }

    fn git_strict(&self, args: &[&str]) -> Result<String> {
        let output = command("git")
            .args(args)
            .current_dir(self.policy.workspace())
            .env("LC_ALL", "C")
            .output()
            .map_err(BloraError::exec)?;
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr);
            let text = err.trim();
            return Err(BloraError::Exec(if text.is_empty() {
                "git failed".to_owned()
            } else {
                text.to_owned()
            }));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}
