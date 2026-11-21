// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Local process and filesystem backend. All paths are resolved through policy.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use blora_policy::Policy;
use blora_types::{BloraError, CancelToken, Result};
mod glob;
mod host;
mod isolation;
mod media;
mod process;
mod worktree;

use regex::Regex;
use walkdir::WalkDir;

pub use glob::glob_match;
pub use host::{
    HostShell, command, host_shell, open_url, path_is_absolute, quote, shell_command, terminate_pid,
};
pub use isolation::{Isolation, remote_command, remote_host, remote_root};
pub use process::ProcessInfo;
pub use worktree::WorktreeHandle;

const MAX_FILE_BYTES: usize = 1_000_000;
const MAX_SEARCH_MATCHES: usize = 80;
const MAX_GLOB_MATCHES: usize = 200;
const MAX_SHELL_BYTES: usize = 200_000;
const DEFAULT_SHELL_TIMEOUT: Duration = Duration::from_secs(30);
const SHELL_CANCEL_POLL: Duration = Duration::from_millis(50);
const SHELL_CANCEL_SETTLE: Duration = Duration::from_millis(200);

/// How [`LocalBackend::shell_prepared`] waits for the command.
#[derive(Clone, Copy, Debug)]
pub enum ShellKind {
    Foreground(Option<Duration>),
    Background,
    Pty,
}

/// Captured shell output plus whether the process exited zero.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellOutput {
    pub text: String,
    pub success: bool,
}

#[derive(Clone, Debug)]
pub struct LocalBackend {
    policy: Policy,
    isolation: Isolation,
}

impl LocalBackend {
    #[must_use]
    pub fn new(policy: Policy) -> Self {
        Self {
            policy,
            isolation: Isolation::Local,
        }
    }

    #[must_use]
    pub fn with_isolation(mut self, isolation: Isolation) -> Self {
        self.isolation = isolation;
        self
    }

    #[must_use]
    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    #[must_use]
    pub fn isolation(&self) -> Isolation {
        self.isolation
    }

    pub fn read_file(&self, path: &str) -> Result<String> {
        self.policy.require(
            self.policy.file_read_path(path),
            &format!("read_file {path}"),
        )?;
        let path = self.policy.resolve(path)?;
        if self.isolation == Isolation::Remote {
            return self.remote_capture(&format!("cat {}", path.display()));
        }
        let bytes = std::fs::read(&path).map_err(BloraError::exec)?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(BloraError::Exec(format!(
                "file exceeds {MAX_FILE_BYTES} bytes: {}",
                path.display()
            )));
        }
        let label = relative_slashes(&path, self.policy.workspace());
        match String::from_utf8(bytes) {
            Ok(text) => Ok(text),
            Err(err) => Ok(media::describe_bytes(&label, &err.into_bytes())),
        }
    }

    pub fn write_file(&self, path: &str, contents: &str) -> Result<()> {
        self.policy.require(
            self.policy.file_write_path(path),
            &format!("write_file {path}"),
        )?;
        let path = self.resolve_for_write(path)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(BloraError::exec)?;
        }
        if self.isolation == Isolation::Remote {
            return self.remote_write(&path, contents);
        }
        std::fs::write(&path, contents).map_err(BloraError::exec)
    }

    pub fn list_dir(&self, path: &str) -> Result<String> {
        self.policy.require(self.policy.file_read(), "list_dir")?;
        let path = self.policy.resolve(path)?;
        if self.isolation == Isolation::Remote {
            return self.remote_capture(&format!("ls -1a {}", path.display()));
        }
        let mut names = Vec::new();
        let entries = std::fs::read_dir(&path).map_err(BloraError::exec)?;
        for entry in entries {
            let entry = entry.map_err(BloraError::exec)?;
            let file_type = entry.file_type().map_err(BloraError::exec)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if file_type.is_dir() {
                names.push(format!("{name}/"));
            } else {
                names.push(name);
            }
        }
        names.sort();
        Ok(names.join("\n"))
    }

    pub fn search(&self, pattern: &str, path: Option<&str>) -> Result<String> {
        self.search_with(pattern, path, None, MAX_SEARCH_MATCHES)
    }

    /// Regex search over workspace files. `include` is a glob (see
    /// [`glob_match`]) that narrows which files are scanned; `max` caps the
    /// number of matching lines returned.
    pub fn search_with(
        &self,
        pattern: &str,
        path: Option<&str>,
        include: Option<&str>,
        max: usize,
    ) -> Result<String> {
        self.policy.require(self.policy.search(), "search")?;
        let root = self.policy.resolve(path.unwrap_or("."))?;
        let regex = Regex::new(pattern).map_err(BloraError::exec)?;
        let include = include.map(str::trim).filter(|s| !s.is_empty());
        let max = max.clamp(1, 1000);
        let mut matches = Vec::new();
        let mut files_scanned = 0usize;
        for entry in WalkDir::new(&root)
            .sort_by_file_name()
            .into_iter()
            .filter_map(std::result::Result::ok)
        {
            if !entry.file_type().is_file() {
                continue;
            }
            if should_skip(entry.path()) {
                continue;
            }
            let rel_to_root = relative_slashes(entry.path(), &root);
            if include.is_some_and(|glob| !glob_match(glob, &rel_to_root)) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(entry.path()) else {
                continue;
            };
            files_scanned += 1;
            for (idx, line) in text.lines().enumerate() {
                if regex.is_match(line) {
                    let rel = entry
                        .path()
                        .strip_prefix(self.policy.workspace())
                        .unwrap_or(entry.path());
                    let shown: String = line.chars().take(400).collect();
                    matches.push(format!("{}:{}:{shown}", rel.display(), idx + 1));
                    if matches.len() >= max {
                        matches.push(format!(
                            "… truncated at {max} matches; narrow with include (glob) or a tighter pattern …"
                        ));
                        return Ok(matches.join("\n"));
                    }
                }
            }
        }
        if matches.is_empty() {
            Ok(format!("no matches ({files_scanned} files scanned)"))
        } else {
            Ok(matches.join("\n"))
        }
    }

    /// Files under `path` whose relative path matches `pattern`, newest first.
    pub fn glob(&self, pattern: &str, path: Option<&str>) -> Result<String> {
        self.policy.require(self.policy.search(), "glob")?;
        let root = self.policy.resolve(path.unwrap_or("."))?;
        let pattern = pattern.trim();
        if pattern.is_empty() {
            return Err(BloraError::Exec(
                "glob pattern must not be empty".to_owned(),
            ));
        }
        let mut found: Vec<(std::time::SystemTime, String)> = Vec::new();
        for entry in WalkDir::new(&root)
            .into_iter()
            .filter_map(std::result::Result::ok)
        {
            if !entry.file_type().is_file() || should_skip(entry.path()) {
                continue;
            }
            let rel_to_root = relative_slashes(entry.path(), &root);
            if !glob_match(pattern, &rel_to_root) {
                continue;
            }
            let modified = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(std::time::UNIX_EPOCH);
            found.push((
                modified,
                relative_slashes(entry.path(), self.policy.workspace()),
            ));
        }
        if found.is_empty() {
            return Ok("no matches".to_owned());
        }
        found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let total = found.len();
        let mut lines: Vec<String> = found
            .into_iter()
            .take(MAX_GLOB_MATCHES)
            .map(|(_, path)| path)
            .collect();
        if total > MAX_GLOB_MATCHES {
            lines.push(format!(
                "… {} more; narrow the pattern or path …",
                total - MAX_GLOB_MATCHES
            ));
        }
        Ok(lines.join("\n"))
    }

    pub fn shell(&self, command: &str) -> Result<String> {
        self.shell_with_timeout(command, None)
    }

    pub fn shell_with_timeout(&self, command: &str, timeout: Option<Duration>) -> Result<String> {
        Ok(self
            .shell_prepared(command, ".", ShellKind::Foreground(timeout))?
            .text)
    }

    /// Run `command` with the workspace-relative directory `cwd` as its start
    /// directory. A bare `cd` is rewritten so `~` stays at the workspace root
    /// and the destination must already be a directory inside the workspace.
    /// Policy is applied to the caller's command, not to the directory prefix.
    pub fn shell_prepared(&self, command: &str, cwd: &str, kind: ShellKind) -> Result<ShellOutput> {
        let run = self.prepared_run(command, cwd)?;
        match kind {
            ShellKind::Foreground(timeout) => {
                let (text, success) = self.spawn_shell(&run, timeout)?;
                Ok(ShellOutput { text, success })
            }
            ShellKind::Background => Ok(ShellOutput {
                text: self.spawn_background_unchecked(&run)?,
                success: true,
            }),
            ShellKind::Pty => {
                let (text, success) = self
                    .clone()
                    .with_isolation(Isolation::Pty)
                    .spawn_shell(&run, None)?;
                Ok(ShellOutput { text, success })
            }
        }
    }

    /// Same as [`Self::shell_prepared`], except a `Foreground` or `Pty` command
    /// is stopped with [`host::terminate_pid`] as soon as `cancel` is triggered,
    /// returning [`BloraError::Cancelled`]. `Background` cannot be cancelled
    /// (it is not attached to a running turn) and behaves like
    /// [`Self::shell_prepared`].
    pub fn shell_prepared_cancellable(
        &self,
        command: &str,
        cwd: &str,
        kind: ShellKind,
        cancel: &blora_types::CancelToken,
    ) -> Result<ShellOutput> {
        let run = self.prepared_run(command, cwd)?;
        match kind {
            ShellKind::Foreground(timeout) => {
                let (text, success) = self.spawn_shell_cancellable(&run, timeout, Some(cancel))?;
                Ok(ShellOutput { text, success })
            }
            ShellKind::Background => Ok(ShellOutput {
                text: self.spawn_background_unchecked(&run)?,
                success: true,
            }),
            ShellKind::Pty => {
                let (text, success) = self
                    .clone()
                    .with_isolation(Isolation::Pty)
                    .spawn_shell_cancellable(&run, None, Some(cancel))?;
                Ok(ShellOutput { text, success })
            }
        }
    }

    /// Policy check, empty-command check, `cwd` normalization, and the bare
    /// `cd` rewrite shared by both prepared entry points.
    fn prepared_run(&self, command: &str, cwd: &str) -> Result<String> {
        self.policy.require(
            self.policy.shell_command(command),
            &format!("shell {command}"),
        )?;
        if command.trim().is_empty() {
            return Err(BloraError::Exec("empty command".to_owned()));
        }
        let effective = self.normalize_cwd(cwd)?;
        let (run, at) = if let Some(target) = plain_cd_target(command) {
            let raw = match target {
                CdTarget::Root => ".".to_owned(),
                CdTarget::Path(path) => join_cwd(&effective, &path),
            };
            let dest = self.normalize_cwd(&raw)?;
            (host::cd_into(&dest), ".".to_owned())
        } else {
            (command.to_owned(), effective)
        };
        Ok(wrap_cwd(&at, &run))
    }

    /// Workspace-relative directory, or `.` for the workspace root.
    /// The path must exist, be a directory, and stay inside the workspace.
    pub fn normalize_cwd(&self, cwd: &str) -> Result<String> {
        let path = self.policy.resolve(cwd)?;
        if !path.is_dir() {
            return Err(BloraError::Exec(format!("cwd is not a directory: {cwd}")));
        }
        let rel = path
            .strip_prefix(self.policy.workspace())
            .map_err(|_| BloraError::Policy(format!("path escapes workspace: {cwd}")))?;
        let text = rel
            .components()
            .map(|component| component.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        if text.is_empty() {
            Ok(".".to_owned())
        } else {
            Ok(text)
        }
    }

    fn spawn_shell(&self, command: &str, timeout: Option<Duration>) -> Result<(String, bool)> {
        self.spawn_shell_cancellable(command, timeout, None)
    }

    /// Spawn `command` and wait for it. `cancel` is polled while the process
    /// runs; when triggered the process is terminated and
    /// [`BloraError::Cancelled`] is returned. Output handling, success
    /// determination, timeout termination, and the timeout error are identical
    /// to the uncancellable path.
    fn spawn_shell_cancellable(
        &self,
        command: &str,
        timeout: Option<Duration>,
        cancel: Option<&CancelToken>,
    ) -> Result<(String, bool)> {
        let timeout = timeout.unwrap_or(DEFAULT_SHELL_TIMEOUT);
        if command.trim().is_empty() {
            return Err(BloraError::Exec("empty command".to_owned()));
        }
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(BloraError::Cancelled);
        }
        let mut command = self
            .isolation
            .shell_command(self.policy.workspace(), command)?;
        #[cfg(unix)]
        {
            // Give the shell its own process group so cancellation can stop
            // children it spawned, not just the shell itself.
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(BloraError::exec)?;
        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let stdout_handle = thread::spawn(move || read_capped(stdout, MAX_SHELL_BYTES));
        let stderr_handle = thread::spawn(move || read_capped(stderr, MAX_SHELL_BYTES));

        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let status = child.wait();
            let _ = tx.send(status);
        });
        let started = Instant::now();
        let status = loop {
            if cancel.is_some_and(CancelToken::is_cancelled) {
                let _ = terminate_pid(pid);
                settle_reader(stdout_handle, stderr_handle);
                return Err(BloraError::Cancelled);
            }
            // Without a token this is exactly the original one-shot wait.
            let wait = match cancel {
                Some(_) => timeout
                    .saturating_sub(started.elapsed())
                    .min(SHELL_CANCEL_POLL),
                None => timeout,
            };
            match rx.recv_timeout(wait) {
                Ok(status) => break status,
                // A poll interval lapsed before the deadline; look again.
                Err(mpsc::RecvTimeoutError::Timeout)
                    if cancel.is_some() && started.elapsed() < timeout =>
                {
                    continue;
                }
                // Timeout (or a vanished waiter) keeps the original error text.
                Err(_) => {
                    let _ = terminate_pid(pid);
                    return Err(BloraError::Exec(format!(
                        "command timed out after {}s",
                        timeout.as_secs()
                    )));
                }
            }
        };
        let status = status.map_err(BloraError::exec)?;
        let stdout = stdout_handle
            .join()
            .unwrap_or_else(|_| Ok(String::new()))
            .unwrap_or_default();
        let stderr = stderr_handle
            .join()
            .unwrap_or_else(|_| Ok(String::new()))
            .unwrap_or_default();
        let mut out = String::new();
        if !stdout.is_empty() {
            out.push_str(&stdout);
        }
        if !stderr.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str("stderr:\n");
            out.push_str(&stderr);
        }
        let success = status.success();
        if !success {
            out.push_str(&format!("\nexit {}", status.code().unwrap_or(-1)));
        }
        if out.is_empty() {
            out = "(no output)".to_owned();
        }
        Ok((out, success))
    }

    pub fn git_status(&self) -> Result<String> {
        self.policy.require(self.policy.file_read(), "git_status")?;
        self.git(&["status", "--short", "--branch"])
    }

    pub fn git_branch_counts(&self) -> Result<String> {
        self.policy
            .require(self.policy.file_read(), "git_branch_counts")?;
        self.git(&[
            "status",
            "--porcelain=v2",
            "--branch",
            "--untracked-files=no",
        ])
    }

    pub fn git_diff(&self) -> Result<String> {
        self.policy.require(self.policy.file_read(), "git_diff")?;
        self.git(&["diff", "--stat", "HEAD"])
    }

    /// Full file patch, including staged and unstaged changes.
    pub fn git_file_diff(&self, file: &str) -> Result<String> {
        use std::path::Component;

        let invalid_path = || BloraError::Policy("invalid Git file path".to_owned());
        let workspace = self.policy.workspace();
        let requested = Path::new(file);
        let relative = if requested.is_absolute() {
            requested
                .strip_prefix(workspace)
                .map_err(|_| invalid_path())?
        } else {
            requested
        };
        if relative.as_os_str().is_empty()
            || relative
                .components()
                .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
        {
            return Err(invalid_path());
        }
        let relative: PathBuf = relative
            .components()
            .filter(|part| matches!(part, Component::Normal(_)))
            .map(|part| part.as_os_str())
            .collect();
        let label = relative_slashes(&relative, Path::new(""));
        if label.is_empty() {
            return Err(invalid_path());
        }
        self.policy
            .require(self.policy.file_read_path(&label), "git_file_diff")?;
        let mut candidate = workspace.to_path_buf();
        for part in relative.components() {
            candidate.push(part.as_os_str());
            match candidate.canonicalize() {
                Ok(resolved) if !resolved.starts_with(workspace) => return Err(invalid_path()),
                Ok(_) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    // A deleted file still has a patch; validate every existing ancestor.
                    if std::fs::symlink_metadata(&candidate).is_ok() {
                        return Err(invalid_path());
                    }
                }
                Err(_) => return Err(invalid_path()),
            }
        }
        if candidate.is_dir() {
            return Err(invalid_path());
        }

        let run = |args: &[&str], diff: bool| -> Result<std::process::Output> {
            let output = command("git")
                .args(args)
                .current_dir(workspace)
                .env("LC_ALL", "C")
                .env("GIT_LITERAL_PATHSPECS", "1")
                .output()
                .map_err(|_| BloraError::Exec("could not run Git file diff".to_owned()))?;
            if !output.status.success() && !(diff && output.status.code() == Some(1)) {
                return Err(BloraError::Exec("Git file diff failed".to_owned()));
            }
            Ok(output)
        };
        let indexed = run(&["ls-files", "--cached", "-z", "--", &label], false)?;
        let head = command("git")
            .args(["rev-parse", "--verify", "HEAD"])
            .current_dir(workspace)
            .output()
            .map_err(|_| BloraError::Exec("could not resolve Git HEAD".to_owned()))?
            .status
            .success();
        if indexed
            .stdout
            .split(|byte| *byte == 0)
            .any(|entry| !entry.is_empty() && entry != label.as_bytes())
        {
            return Err(invalid_path());
        }
        let committed = if head {
            let tree = run(&["ls-tree", "-z", "HEAD", "--", &label], false)?;
            if tree.stdout.starts_with(b"040000 tree ") {
                return Err(invalid_path());
            }
            !tree.stdout.is_empty()
        } else {
            false
        };
        let patch = |extra: &[&str]| -> Result<String> {
            let mut args = vec![
                "diff",
                "--patch",
                "--no-ext-diff",
                "--no-textconv",
                "--color=never",
                "--no-renames",
                "--no-relative",
                "--src-prefix=a/",
                "--dst-prefix=b/",
            ];
            args.extend_from_slice(extra);
            args.extend_from_slice(&["--", &label]);
            Ok(String::from_utf8_lossy(&run(&args, true)?.stdout).into_owned())
        };
        if !indexed.stdout.is_empty() || committed {
            if head {
                patch(&["HEAD"])
            } else {
                let mut text = patch(&["--cached"])?;
                text.push_str(&patch(&[])?);
                Ok(text)
            }
        } else if candidate.exists() {
            // Relative operands keep workspace paths out of no-index patch headers.
            let output = run(
                &[
                    "diff",
                    "--patch",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--color=never",
                    "--no-index",
                    "--src-prefix=a/",
                    "--dst-prefix=b/",
                    "--",
                    "/dev/null",
                    &label,
                ],
                true,
            )?;
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            Ok(String::new())
        }
    }

    pub fn git_commit_context(&self) -> Result<String> {
        self.policy
            .require(self.policy.file_read(), "git_commit_context")?;
        let diff = self.git_mutate(&["diff", "--no-ext-diff", "HEAD", "--"])?;
        let untracked = self.git_mutate(&["ls-files", "--others", "--exclude-standard"])?;
        let mut context = String::new();
        context.push_str("Tracked changes:\n");
        context.push_str(&diff.chars().take(16000).collect::<String>());
        context.push_str("\nUntracked file names:\n");
        context.push_str(&untracked.chars().take(2000).collect::<String>());
        if diff.trim().is_empty() && untracked.trim().is_empty() {
            return Err(BloraError::Exec("没有可用于生成提交信息的变更".to_owned()));
        }
        Ok(context)
    }

    pub fn git_numstat(&self) -> Result<String> {
        self.policy
            .require(self.policy.file_read(), "git_numstat")?;
        self.git(&["diff", "--numstat", "HEAD"])
    }

    /// Diff for the agent tool. `staged` compares the index with HEAD; otherwise
    /// the working tree is compared with HEAD. `stat` returns only the summary.
    /// `path` limits the diff to one workspace path.
    pub fn git_diff_with(&self, staged: bool, stat: bool, path: Option<&str>) -> Result<String> {
        self.policy.require(self.policy.file_read(), "git_diff")?;
        let mut args: Vec<String> = vec!["diff".into(), "--no-color".into()];
        if staged {
            args.push("--cached".into());
        } else {
            args.push("HEAD".into());
        }
        if stat {
            args.push("--stat".into());
        }
        if let Some(path) = path.map(str::trim).filter(|p| !p.is_empty() && *p != ".") {
            args.push("--".into());
            args.push(self.workspace_pathspec(path)?);
        }
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        self.git(&refs)
    }

    /// Linear commit history for the agent tool, newest first.
    pub fn git_log_with(&self, limit: usize, path: Option<&str>) -> Result<String> {
        self.policy.require(self.policy.file_read(), "git_log")?;
        let limit = format!("-{}", limit.clamp(1, 200));
        let mut args: Vec<String> = vec![
            "log".into(),
            "--color=never".into(),
            limit,
            "--date=short".into(),
            "--format=%h %ad %an %s".into(),
        ];
        if let Some(path) = path.map(str::trim).filter(|p| !p.is_empty() && *p != ".") {
            args.push("--".into());
            args.push(self.workspace_pathspec(path)?);
        }
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        self.git(&refs)
    }

    /// Workspace-relative pathspec for a git command, rejecting paths outside
    /// the workspace and option-like values.
    fn workspace_pathspec(&self, path: &str) -> Result<String> {
        let resolved = self.policy.resolve(path)?;
        let relative = resolved
            .strip_prefix(self.policy.workspace())
            .map_err(|_| BloraError::Policy(format!("path outside workspace: {path}")))?;
        let text = relative.to_string_lossy().into_owned();
        Ok(if text.is_empty() {
            ".".to_owned()
        } else {
            text
        })
    }

    pub fn git_log(&self) -> Result<String> {
        self.policy.require(self.policy.file_read(), "git_log")?;
        self.git(&[
            "log",
            "--graph",
            "--all",
            "--topo-order",
            "--decorate=short",
            "--color=never",
            "-100",
            "--oneline",
        ])
    }

    pub fn git_branch(&self) -> Result<String> {
        self.policy.require(self.policy.file_read(), "git_branch")?;
        self.git(&["branch", "-vv"])
    }

    pub fn git_stashes(&self) -> Result<String> {
        self.policy
            .require(self.policy.file_read(), "git_stashes")?;
        self.git(&["stash", "list", "--format=%gd"])
    }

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
        // A repository with no commits has no HEAD. Line counts are then zero.
        let numstat = self
            .git_strict(&["diff", "--numstat", "HEAD"])
            .unwrap_or_default();
        let stashes = self
            .git_strict(&["stash", "list", "--format=%gd"])
            .unwrap_or_default();
        Ok(parse_git_indicator(&status, &numstat, &stashes))
    }

    /// Like [`Self::git`], but a non-zero exit is an error and empty output stays empty.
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

    pub fn git_sync(&self, pull: bool) -> Result<String> {
        self.policy.require(self.policy.file_write(), "git_sync")?;
        let upstream = self.git_mutate(&[
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ])?;
        let upstream = upstream.trim();
        let (remote, branch) = upstream
            .split_once('/')
            .ok_or_else(|| BloraError::Exec("无法识别当前分支的上游分支".to_owned()))?;
        if pull {
            let status = self.git_mutate(&["status", "--porcelain"])?;
            if !status.trim().is_empty() {
                return Err(BloraError::Exec(
                    "工作区存在未提交更改，请先提交或暂存后拉取".to_owned(),
                ));
            }
            self.git_mutate(&["pull", "--ff-only", "--", remote, branch])
        } else {
            self.git_mutate(&["push", "--", remote, &format!("HEAD:{branch}")])
        }
    }

    pub fn git_commit_selected(&self, message: &str, selected: &[String]) -> Result<String> {
        self.policy
            .require(self.policy.file_write(), "git_commit_selected")?;
        if message.trim().is_empty() {
            return Err(BloraError::Exec("commit message is empty".to_owned()));
        }
        if selected.is_empty() {
            return Err(BloraError::Exec("没有勾选要提交的文件".to_owned()));
        }
        // Staged deletions are absent from the index and cannot be added again.
        let mut args = vec![
            "--literal-pathspecs",
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
        ];
        args.extend(selected.iter().map(String::as_str));
        let files = self.git_mutate(&args)?;
        let to_stage: Vec<&str> = files.split('\0').filter(|path| !path.is_empty()).collect();
        if !to_stage.is_empty() {
            let mut args = vec!["--literal-pathspecs", "add", "--"];
            args.extend(to_stage);
            self.git_mutate(&args)?;
        }
        let mut args = vec![
            "--literal-pathspecs",
            "commit",
            "-m",
            message.trim(),
            "--only",
            "--",
        ];
        args.extend(selected.iter().map(String::as_str));
        self.git_mutate(&args)
    }

    pub fn git_worktree(&self, action: &str, path: Option<&str>) -> Result<String> {
        match action {
            "list" | "" => {
                self.policy
                    .require(self.policy.file_read(), "git_worktree")?;
                self.git(&["worktree", "list"])
            }
            "add" => {
                let path =
                    path.ok_or_else(|| BloraError::Exec("worktree add needs path".to_owned()))?;
                self.policy.require(
                    self.policy.file_write(),
                    &format!("git worktree add {path}"),
                )?;
                let resolved = self.resolve_for_write(path)?;
                self.git(&[
                    "worktree",
                    "add",
                    "--detach",
                    &resolved.display().to_string(),
                    "HEAD",
                ])
            }
            other => Err(BloraError::Exec(format!(
                "unknown git_worktree action: {other}"
            ))),
        }
    }

    /// Replace `old` with `new` in `path`. Without `replace_all` the match must be
    /// unique so an ambiguous edit cannot land in the wrong place. Returns the
    /// number of replacements made.
    pub fn apply_patch(
        &self,
        path: &str,
        old: &str,
        new: &str,
        replace_all: bool,
    ) -> Result<usize> {
        if old.is_empty() {
            return Err(BloraError::Exec("old_string must not be empty".to_owned()));
        }
        if old == new {
            return Err(BloraError::Exec(
                "old_string and new_string are identical".to_owned(),
            ));
        }
        let contents = self.read_file(path)?;
        let count = contents.matches(old).count();
        if count == 0 {
            return Err(BloraError::Exec(format!(
                "patch target not found in {path}; re-read the file and copy the exact text"
            )));
        }
        if count > 1 && !replace_all {
            return Err(BloraError::Exec(format!(
                "old_string matches {count} places in {path}; add surrounding lines to make it unique or set replace_all"
            )));
        }
        let updated = if replace_all {
            contents.replace(old, new)
        } else {
            contents.replacen(old, new, 1)
        };
        self.write_file(path, &updated)?;
        Ok(if replace_all { count } else { 1 })
    }

    pub fn shell_pty(&self, command: &str) -> Result<String> {
        self.clone().with_isolation(Isolation::Pty).shell(command)
    }

    fn remote_capture(&self, command: &str) -> Result<String> {
        let output = isolation::remote_command(self.policy.workspace(), command)?
            .output()
            .map_err(BloraError::exec)?;
        let mut out = String::from_utf8_lossy(&output.stdout).into_owned();
        if !output.stderr.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&String::from_utf8_lossy(&output.stderr));
        }
        if !output.status.success() && out.is_empty() {
            return Err(BloraError::Exec(format!(
                "remote command failed: {command}"
            )));
        }
        Ok(out)
    }

    fn remote_write(&self, path: &Path, contents: &str) -> Result<()> {
        let mut child = isolation::remote_command(
            self.policy.workspace(),
            &format!("cat > {}", path.display()),
        )?
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(BloraError::exec)?;
        if let Some(mut stdin) = child.stdin.take() {
            use std::io::Write;
            stdin
                .write_all(contents.as_bytes())
                .map_err(BloraError::exec)?;
        }
        let status = child.wait().map_err(BloraError::exec)?;
        if status.success() {
            Ok(())
        } else {
            Err(BloraError::Exec(format!(
                "remote write failed: {}",
                path.display()
            )))
        }
    }

    fn git_mutate(&self, args: &[&str]) -> Result<String> {
        let output = command("git")
            .args(args)
            .current_dir(self.policy.workspace())
            .output()
            .map_err(BloraError::exec)?;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        if !output.status.success() {
            return Err(BloraError::Exec(text));
        }
        Ok(text)
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        let output = command("git")
            .args(args)
            .current_dir(self.policy.workspace())
            .output()
            .map_err(BloraError::exec)?;
        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
        if !output.stderr.is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&String::from_utf8_lossy(&output.stderr));
        }
        if text.trim().is_empty() {
            text = "(clean)".to_owned();
        }
        Ok(text)
    }

    fn resolve_for_write(&self, path: &str) -> Result<PathBuf> {
        let requested = path.trim();
        let raw = PathBuf::from(requested);
        let candidate = if raw.is_absolute() {
            raw
        } else {
            self.policy.workspace().join(raw)
        };
        if let Some(parent) = candidate.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        self.policy.resolve(requested).or_else(|_| {
            let normalized = {
                use std::path::Component;
                let mut out = PathBuf::new();
                for component in candidate.components() {
                    match component {
                        Component::ParentDir => {
                            out.pop();
                        }
                        Component::CurDir => {}
                        other => out.push(other.as_os_str()),
                    }
                }
                out
            };
            if !normalized.starts_with(self.policy.workspace()) {
                return Err(BloraError::Policy(format!(
                    "path escapes workspace: {requested}"
                )));
            }
            Ok(normalized)
        })
    }
}

/// Where a bare `cd` goes. `Root` is the workspace, including `cd` and `cd ~`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CdTarget {
    Root,
    Path(String),
}

/// Directory a later shell should start in.
///
/// `effective` is the directory this command already started in. A successful
/// bare `cd` moves from there; every other command stays put. `~` is the
/// workspace root, not the account home.
#[must_use]
pub fn shell_cwd_after(effective: &str, command: &str, success: bool) -> String {
    if success && let Some(target) = plain_cd_target(command) {
        return match target {
            CdTarget::Root => ".".to_owned(),
            CdTarget::Path(path) => join_cwd(effective, &path),
        };
    }
    effective.to_owned()
}

/// Join `target` onto `current`. Absolute targets are returned unchanged so
/// the caller can reject anything outside the workspace.
#[must_use]
pub fn join_cwd(current: &str, target: &str) -> String {
    let target = target.trim();
    if let Some(rest) = target
        .strip_prefix("~/")
        .or_else(|| target.strip_prefix("~\\"))
    {
        return rest.trim_start_matches(['/', '\\']).to_owned();
    }
    if path_is_absolute(target) {
        return target.to_owned();
    }
    let base = current.trim().trim_end_matches('/');
    if base.is_empty() || base == "." {
        target.to_owned()
    } else {
        format!("{base}/{target}")
    }
}

/// `Some` when `command` is only `cd` plus an optional directory.
/// Compound commands (`cd x && ls`) return `None` so they are not rewritten.
#[must_use]
pub fn plain_cd_target(command: &str) -> Option<CdTarget> {
    let trimmed = command.trim();
    let rest = trimmed.strip_prefix("cd")?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = rest.trim();
    if rest.chars().any(|ch| {
        matches!(
            ch,
            '&' | '|' | ';' | '\n' | '`' | '$' | '>' | '<' | '(' | ')'
        )
    }) {
        return None;
    }
    let quoted = rest.len() >= 2
        && ((rest.starts_with('"') && rest.ends_with('"'))
            || (rest.starts_with('\'') && rest.ends_with('\'')));
    let target = if quoted {
        &rest[1..rest.len() - 1]
    } else {
        rest
    };
    if target.is_empty() || target == "~" || target == "~/" {
        return Some(CdTarget::Root);
    }
    if !quoted && target.split_whitespace().nth(1).is_some() {
        return None;
    }
    if let Some(rest) = target
        .strip_prefix("~/")
        .or_else(|| target.strip_prefix("~\\"))
    {
        return Some(CdTarget::Path(
            rest.trim_start_matches(['/', '\\']).to_owned(),
        ));
    }
    Some(CdTarget::Path(target.to_owned()))
}

fn wrap_cwd(cwd: &str, command: &str) -> String {
    host::chain(cwd, command)
}

fn should_skip(path: &Path) -> bool {
    path.components().any(|component| {
        matches!(
            component.as_os_str().to_str(),
            Some("target" | ".git" | "node_modules" | ".blora")
        )
    })
}

/// `path` relative to `base` with forward slashes, for glob matching and output.
fn relative_slashes(path: &Path, base: &Path) -> String {
    let rel = path.strip_prefix(base).unwrap_or(path);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn read_capped<R: Read>(reader: Option<R>, max: usize) -> Result<String> {
    let Some(mut reader) = reader else {
        return Ok(String::new());
    };
    let mut buf = Vec::new();
    reader.read_to_end(&mut buf).map_err(BloraError::exec)?;
    if buf.len() > max {
        buf.truncate(max);
        buf.extend_from_slice(b"\n... truncated ...");
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// After cancelling or timing out, give the reader threads a bounded moment to
/// drain and exit so a killed child's pipes do not leave them running forever.
/// Threads still blocked when the window closes are detached rather than
/// delaying the caller.
fn settle_reader(
    stdout: thread::JoinHandle<Result<String>>,
    stderr: thread::JoinHandle<Result<String>>,
) {
    let deadline = Instant::now() + SHELL_CANCEL_SETTLE;
    while !(stdout.is_finished() && stderr.is_finished()) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    if stdout.is_finished() {
        let _ = stdout.join();
    }
    if stderr.is_finished() {
        let _ = stderr.join();
    }
}

/// Counts the header indicator needs. Parsed from porcelain v2, which stays
/// machine-readable when Git's human status is localized.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitIndicator {
    pub branch: String,
    pub added: usize,
    pub removed: usize,
    pub ahead: usize,
    pub behind: usize,
    pub stashes: usize,
    pub clean: bool,
}

/// `status_v2` is `git status --porcelain=v2 --branch`. `numstat` is
/// `git diff --numstat HEAD`. `stashes` is `git stash list --format=%gd`.
#[must_use]
pub fn parse_git_indicator(status_v2: &str, numstat: &str, stashes: &str) -> GitIndicator {
    let mut branch = String::new();
    let mut ahead = 0usize;
    let mut behind = 0usize;
    let mut clean = true;
    for line in status_v2.lines() {
        if line.is_empty() {
            continue;
        }
        if let Some(name) = line.strip_prefix("# branch.head ") {
            branch = name.trim().to_owned();
            continue;
        }
        if let Some(counts) = line.strip_prefix("# branch.ab ") {
            let mut parts = counts.split_whitespace();
            if let (Some(add), Some(sub)) = (parts.next(), parts.next()) {
                ahead = add
                    .strip_prefix('+')
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(0);
                behind = sub
                    .strip_prefix('-')
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(0);
            }
            continue;
        }
        if !line.starts_with('#') {
            clean = false;
        }
    }
    let (added, removed) = numstat_totals(numstat);
    let stash_count = stashes
        .lines()
        .filter(|line| line.starts_with("stash@{"))
        .count();
    GitIndicator {
        branch,
        added,
        removed,
        ahead,
        behind,
        stashes: stash_count,
        clean,
    }
}

fn numstat_totals(numstat: &str) -> (usize, usize) {
    let mut added = 0usize;
    let mut removed = 0usize;
    for line in numstat.lines() {
        let mut columns = line.split('\t');
        let (Some(additions), Some(deletions), Some(_path)) =
            (columns.next(), columns.next(), columns.next())
        else {
            continue;
        };
        added += additions.parse::<usize>().unwrap_or(0);
        removed += deletions.parse::<usize>().unwrap_or(0);
    }
    (added, removed)
}

/// Local filesystem/process backend. Future sandbox/container backends
/// should implement the same method set.
pub trait ExecutionBackend {
    fn read_file(&self, path: &str) -> Result<String>;
    fn write_file(&self, path: &str, contents: &str) -> Result<()>;
    fn list_dir(&self, path: &str) -> Result<String>;
    fn search(&self, pattern: &str, path: Option<&str>) -> Result<String>;
    fn shell(&self, command: &str) -> Result<String>;
}

impl ExecutionBackend for LocalBackend {
    fn read_file(&self, path: &str) -> Result<String> {
        LocalBackend::read_file(self, path)
    }

    fn write_file(&self, path: &str, contents: &str) -> Result<()> {
        LocalBackend::write_file(self, path, contents)
    }

    fn list_dir(&self, path: &str) -> Result<String> {
        LocalBackend::list_dir(self, path)
    }

    fn search(&self, pattern: &str, path: Option<&str>) -> Result<String> {
        LocalBackend::search(self, pattern, path)
    }

    fn shell(&self, command: &str) -> Result<String> {
        LocalBackend::shell(self, command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blora_policy::Policy;
    use blora_types::CancelToken;
    use std::process::Command;
    use std::time::Instant;

    fn diff_repo() -> (tempfile::TempDir, LocalBackend) {
        let dir = tempfile::tempdir().unwrap();
        repo_git(dir.path(), &["init", "-q"]);
        repo_git(dir.path(), &["config", "user.name", "Diff Test"]);
        repo_git(
            dir.path(),
            &["config", "user.email", "diff@example.invalid"],
        );
        let backend = LocalBackend::new(Policy::new(dir.path(), true).unwrap());
        (dir, backend)
    }

    #[test]
    fn agent_git_diff_and_log_take_parameters() {
        let (dir, backend) = diff_repo();
        backend.write_file("a.txt", "one\n").unwrap();
        backend.write_file("b.txt", "bee\n").unwrap();
        repo_git(dir.path(), &["add", "."]);
        repo_git(dir.path(), &["commit", "-q", "-m", "first commit"]);
        backend.write_file("a.txt", "two\n").unwrap();
        backend.write_file("b.txt", "buzz\n").unwrap();
        repo_git(dir.path(), &["add", "b.txt"]);

        let full = backend.git_diff_with(false, false, None).unwrap();
        assert!(full.contains("-one\n+two"), "{full}");
        assert!(full.contains("b.txt"));
        let only_a = backend.git_diff_with(false, false, Some("a.txt")).unwrap();
        assert!(only_a.contains("a.txt") && !only_a.contains("b.txt"));
        let staged = backend.git_diff_with(true, false, None).unwrap();
        assert!(staged.contains("+buzz") && !staged.contains("a.txt"));
        let stat = backend.git_diff_with(false, true, None).unwrap();
        assert!(!stat.contains("@@") && stat.contains("a.txt"));
        assert!(backend.git_diff_with(false, false, Some("../x")).is_err());

        let log = backend.git_log_with(5, Some("a.txt")).unwrap();
        assert!(
            log.contains("first commit") && log.contains("Diff Test"),
            "{log}"
        );
        assert_eq!(log.lines().count(), 1);
    }

    fn repo_git(path: &Path, args: &[&str]) {
        let output = Command::new("git")
            .args(args)
            .current_dir(path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn repo_git_text(path: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    #[test]
    fn git_commit_selected_handles_staged_deletion_with_missing_parent() {
        let (dir, backend) = diff_repo();
        let path = "node_modules/axios/dist/axios.js.map";
        backend.write_file(path, "map\n").unwrap();
        repo_git(dir.path(), &["add", "."]);
        repo_git(dir.path(), &["commit", "-qm", "initial"]);
        repo_git(dir.path(), &["rm", path]);
        assert!(!dir.path().join("node_modules").exists());

        backend
            .git_commit_selected("remove map", &[path.to_owned()])
            .unwrap();

        assert_eq!(
            repo_git_text(dir.path(), &["show", "--format=", "--name-status", "HEAD"]),
            format!("D\t{path}\n")
        );
        assert!(repo_git_text(dir.path(), &["status", "--porcelain"]).is_empty());
    }

    #[test]
    fn git_commit_selected_mixes_deletions_and_preserves_excluded_changes() {
        let (dir, backend) = diff_repo();
        for path in [
            "staged-delete.txt",
            "unstaged-delete.txt",
            "edit.txt",
            "other.txt",
        ] {
            backend.write_file(path, "original\n").unwrap();
        }
        repo_git(dir.path(), &["add", "."]);
        repo_git(dir.path(), &["commit", "-qm", "initial"]);
        repo_git(dir.path(), &["rm", "staged-delete.txt"]);
        std::fs::remove_file(dir.path().join("unstaged-delete.txt")).unwrap();
        backend.write_file("edit.txt", "updated\n").unwrap();
        backend.write_file("new.txt", "new\n").unwrap();
        backend.write_file("other.txt", "staged other\n").unwrap();
        repo_git(dir.path(), &["add", "other.txt"]);
        backend.write_file("other.txt", "working other\n").unwrap();

        backend
            .git_commit_selected(
                "selected changes",
                &[
                    "staged-delete.txt",
                    "unstaged-delete.txt",
                    "edit.txt",
                    "new.txt",
                ]
                .map(str::to_owned),
            )
            .unwrap();

        assert_eq!(
            repo_git_text(dir.path(), &["show", "--format=", "--name-status", "HEAD"]),
            "M\tedit.txt\nA\tnew.txt\nD\tstaged-delete.txt\nD\tunstaged-delete.txt\n"
        );
        assert_eq!(
            repo_git_text(dir.path(), &["status", "--porcelain"]),
            "MM other.txt\n"
        );
        assert_eq!(
            repo_git_text(dir.path(), &["show", "HEAD:other.txt"]),
            "original\n"
        );
        assert_eq!(
            repo_git_text(dir.path(), &["show", ":other.txt"]),
            "staged other\n"
        );
        assert_eq!(backend.read_file("other.txt").unwrap(), "working other\n");
    }

    #[test]
    fn git_commit_selected_treats_paths_literally_on_initial_commit() {
        let (dir, backend) = diff_repo();
        backend.write_file("new [file].txt", "selected\n").unwrap();
        backend.write_file("new f.txt", "excluded\n").unwrap();
        repo_git(dir.path(), &["add", "new f.txt"]);

        backend
            .git_commit_selected("initial", &["new [file].txt".to_owned()])
            .unwrap();

        assert_eq!(
            repo_git_text(dir.path(), &["ls-tree", "--name-only", "HEAD"]),
            "new [file].txt\n"
        );
        assert_eq!(
            repo_git_text(dir.path(), &["status", "--porcelain"]),
            "A  \"new f.txt\"\n"
        );
    }

    #[test]
    fn git_file_diff_combines_staged_and_unstaged_without_other_files() {
        let (dir, backend) = diff_repo();
        backend.write_file("tracked.txt", "original\n").unwrap();
        repo_git(dir.path(), &["add", "."]);
        repo_git(dir.path(), &["commit", "-qm", "initial"]);
        assert_eq!(backend.git_file_diff("tracked.txt").unwrap(), "");
        backend.write_file("tracked.txt", "staged\n").unwrap();
        assert!(
            backend
                .git_file_diff("tracked.txt")
                .unwrap()
                .contains("-original\n+staged")
        );
        repo_git(dir.path(), &["add", "tracked.txt"]);
        assert!(
            backend
                .git_file_diff("tracked.txt")
                .unwrap()
                .contains("-original\n+staged")
        );
        backend.write_file("tracked.txt", "working\n").unwrap();
        backend
            .write_file("other.txt", "must not appear\n")
            .unwrap();
        let diff = backend.git_file_diff("tracked.txt").unwrap();
        assert!(diff.contains("@@"));
        assert!(diff.contains("-original\n+working\n"));
        assert!(!diff.contains("staged"));
        assert!(!diff.contains("other.txt"));
        assert!(!diff.contains(&dir.path().display().to_string()));
        assert!(backend.git_diff().unwrap().contains("tracked.txt"));
        assert!(!backend.git_diff().unwrap().contains("@@"));
        assert_eq!(backend.git_file_diff("./tracked.txt").unwrap(), diff);
        assert_eq!(
            backend
                .git_file_diff(dir.path().join("tracked.txt").to_str().unwrap())
                .unwrap(),
            diff
        );
    }

    #[test]
    fn git_file_diff_untracked_is_complete_and_literal() {
        let (dir, backend) = diff_repo();
        let contents = format!("{}last line\n", "long line\n".repeat(120_000));
        backend.write_file("new [file].txt", &contents).unwrap();
        backend.write_file("new f.txt", "unrelated\n").unwrap();
        let diff = backend.git_file_diff("new [file].txt").unwrap();
        assert!(diff.contains("--- /dev/null"));
        assert!(diff.contains("+last line\n"));
        assert_eq!(
            diff.lines().filter(|line| *line == "+long line").count(),
            120_000
        );
        assert!(!diff.contains("unrelated"));
        assert!(!diff.contains(&dir.path().display().to_string()));
    }

    #[test]
    fn git_file_diff_handles_deleted_files_and_missing_parents() {
        let (dir, backend) = diff_repo();
        backend.write_file("sub/deleted.txt", "removed\n").unwrap();
        repo_git(dir.path(), &["add", "."]);
        repo_git(dir.path(), &["commit", "-qm", "initial"]);
        std::fs::remove_dir_all(dir.path().join("sub")).unwrap();
        assert!(backend.git_file_diff("sub").is_err());
        let diff = backend.git_file_diff("sub/deleted.txt").unwrap();
        assert!(diff.contains("deleted file mode"));
        assert!(diff.contains("-removed"));
        repo_git(dir.path(), &["add", "-u"]);
        assert_eq!(backend.git_file_diff("sub/deleted.txt").unwrap(), diff);
    }

    #[test]
    fn git_file_diff_shows_both_sides_of_renamed_paths() {
        let (dir, backend) = diff_repo();
        backend.write_file("old.txt", "renamed\n").unwrap();
        repo_git(dir.path(), &["add", "."]);
        repo_git(dir.path(), &["commit", "-qm", "initial"]);
        repo_git(dir.path(), &["mv", "old.txt", "new.txt"]);
        let old = backend.git_file_diff("old.txt").unwrap();
        let new = backend.git_file_diff("new.txt").unwrap();
        assert!(old.contains("-renamed"));
        assert!(!old.contains("new.txt"));
        assert!(new.contains("+renamed"));
        assert!(!new.contains("old.txt"));
    }

    #[test]
    fn git_file_diff_unborn_includes_index_and_worktree_patches() {
        let (dir, backend) = diff_repo();
        backend.write_file("new.txt", "staged\n").unwrap();
        repo_git(dir.path(), &["add", "new.txt"]);
        backend.write_file("new.txt", "working\n").unwrap();
        let diff = backend.git_file_diff("new.txt").unwrap();
        assert!(diff.contains("--- /dev/null"));
        assert!(diff.contains("+staged"));
        assert!(diff.contains("-staged\n+working"));
        std::fs::remove_file(dir.path().join("new.txt")).unwrap();
        assert!(
            backend
                .git_file_diff("new.txt")
                .unwrap()
                .contains("-staged")
        );
    }

    #[test]
    fn git_file_diff_describes_binary_files() {
        let (dir, backend) = diff_repo();
        std::fs::write(dir.path().join("binary.dat"), b"before\0data").unwrap();
        assert!(
            backend
                .git_file_diff("binary.dat")
                .unwrap()
                .contains("Binary files")
        );
        repo_git(dir.path(), &["add", "."]);
        repo_git(dir.path(), &["commit", "-qm", "initial"]);
        std::fs::write(dir.path().join("binary.dat"), b"after\0data").unwrap();
        let diff = backend.git_file_diff("binary.dat").unwrap();
        assert!(diff.contains("Binary files"));
        assert!(!diff.contains(&dir.path().display().to_string()));
    }

    #[test]
    fn git_file_diff_rejects_traversal_and_directory_pathspecs() {
        let (_dir, backend) = diff_repo();
        for file in [
            "../outside",
            "sub/../../outside",
            "",
            ".",
            "./",
            ":(glob)*",
            "sub/../file",
        ] {
            let result = backend.git_file_diff(file);
            if file == ":(glob)*" {
                assert_eq!(result.unwrap(), "");
            } else {
                assert!(result.is_err(), "accepted {file}");
            }
        }
        let outside = tempfile::tempdir().unwrap();
        assert!(
            backend
                .git_file_diff(outside.path().join("missing").to_str().unwrap())
                .is_err()
        );
        assert_eq!(backend.git_file_diff("missing.txt").unwrap(), "");
    }

    #[cfg(unix)]
    #[test]
    fn git_file_diff_rejects_symlinks_to_outside_even_for_deleted_children() {
        let (dir, backend) = diff_repo();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.txt"), "secret outside\n").unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("missing"), dir.path().join("dangling"))
            .unwrap();
        for file in [
            "link/secret.txt",
            "link/deleted.txt",
            "dangling",
            "dangling/deleted.txt",
        ] {
            let err = backend.git_file_diff(file).unwrap_err().to_string();
            assert!(!err.contains(&outside.path().display().to_string()));
            assert!(!err.contains("secret outside"));
        }
    }

    #[test]
    fn git_file_diff_disables_external_diff_and_textconv() {
        let (dir, backend) = diff_repo();
        backend
            .write_file(".gitattributes", "*.txt diff=blocked\n")
            .unwrap();
        backend.write_file("file.txt", "before\n").unwrap();
        repo_git(dir.path(), &["add", "."]);
        repo_git(dir.path(), &["commit", "-qm", "initial"]);
        repo_git(
            dir.path(),
            &["config", "diff.blocked.command", "not-a-real-diff-command"],
        );
        repo_git(
            dir.path(),
            &[
                "config",
                "diff.blocked.textconv",
                "not-a-real-textconv-command",
            ],
        );
        repo_git(dir.path(), &["config", "color.ui", "always"]);
        backend.write_file("file.txt", "after\n").unwrap();
        let diff = backend.git_file_diff("file.txt").unwrap();
        assert!(diff.contains("-before\n+after"));
        assert!(!diff.contains('\u{1b}'));
    }

    #[test]
    fn reads_and_writes_inside_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let policy = Policy::new(dir.path(), true).unwrap();
        let backend = LocalBackend::new(policy);
        backend.write_file("notes.txt", "hello").unwrap();
        assert_eq!(backend.read_file("notes.txt").unwrap(), "hello");
        assert!(backend.list_dir(".").unwrap().contains("notes.txt"));
        assert!(backend.search("hello", None).unwrap().contains("notes.txt"));
        backend
            .apply_patch("notes.txt", "hello", "hallo", false)
            .unwrap();
        assert_eq!(backend.read_file("notes.txt").unwrap(), "hallo");
    }

    #[test]
    fn glob_and_search_include_filter_files() {
        let dir = tempfile::tempdir().unwrap();
        let policy = Policy::new(dir.path(), true).unwrap();
        let backend = LocalBackend::new(policy);
        backend.write_file("src/lib.rs", "fn hit() {}\n").unwrap();
        backend
            .write_file("src/deep/more.rs", "fn hit() {}\n")
            .unwrap();
        backend.write_file("notes/hit.md", "hit\n").unwrap();
        backend
            .write_file("target/skip.rs", "fn hit() {}\n")
            .unwrap();

        let rs = backend.glob("**/*.rs", None).unwrap();
        assert!(rs.contains("src/lib.rs"));
        assert!(rs.contains("src/deep/more.rs"));
        assert!(!rs.contains("notes/hit.md"));
        assert!(!rs.contains("target/skip.rs"), "target/ is skipped");
        let top = backend.glob("src/*.rs", None).unwrap();
        assert!(top.contains("src/lib.rs"));
        assert!(!top.contains("more.rs"));
        assert_eq!(backend.glob("*.py", None).unwrap(), "no matches");

        let only_md = backend.search_with("hit", None, Some("*.md"), 10).unwrap();
        assert!(only_md.contains("notes/hit.md"));
        assert!(!only_md.contains("lib.rs"));
        let capped = backend.search_with("hit", None, None, 1).unwrap();
        assert!(capped.contains("truncated at 1 matches"));
    }

    #[test]
    fn apply_patch_requires_unique_match() {
        let dir = tempfile::tempdir().unwrap();
        let policy = Policy::new(dir.path(), true).unwrap();
        let backend = LocalBackend::new(policy);
        backend.write_file("a.txt", "x\nx\n").unwrap();
        let err = backend.apply_patch("a.txt", "x", "y", false).unwrap_err();
        assert!(err.to_string().contains("matches 2 places"));
        assert_eq!(backend.apply_patch("a.txt", "x", "y", true).unwrap(), 2);
        assert_eq!(backend.read_file("a.txt").unwrap(), "y\ny\n");
        assert!(backend.apply_patch("a.txt", "zzz", "y", false).is_err());
    }

    #[test]
    fn shell_starts_in_the_requested_directory_and_rejects_escape() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalBackend::new(Policy::new(dir.path(), true).unwrap());
        backend.write_file("sub/note.txt", "inside\n").unwrap();
        let output = backend
            .shell_prepared("cat note.txt", "sub", ShellKind::Foreground(None))
            .unwrap();
        assert!(output.success);
        assert!(output.text.contains("inside"));
        assert!(backend.normalize_cwd("../..").is_err());
        assert!(backend.normalize_cwd("sub/note.txt").is_err());
    }

    #[test]
    fn bare_cd_stays_inside_the_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalBackend::new(Policy::new(dir.path(), true).unwrap());
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let moved = backend
            .shell_prepared("cd sub", ".", ShellKind::Foreground(None))
            .unwrap();
        assert!(moved.success);
        assert_eq!(shell_cwd_after(".", "cd sub", true), "sub");
        assert_eq!(shell_cwd_after("sub", "cd ~", true), ".");
        assert_eq!(shell_cwd_after("sub", "pwd", true), "sub");
        assert_eq!(shell_cwd_after("sub", "cd ..", false), "sub");
        assert!(plain_cd_target("cd sub && ls").is_none());
        assert_eq!(join_cwd("src", r"C:\Windows"), r"C:\Windows");
        assert_eq!(join_cwd("src", r"\\server\share"), r"\\server\share");
        assert_eq!(join_cwd("src", "lib.rs"), "src/lib.rs");
        let escaped = backend.shell_prepared("cd ..", ".", ShellKind::Foreground(None));
        assert!(escaped.is_err());
    }

    #[test]
    fn cancellable_shell_returns_cancelled_when_already_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalBackend::new(Policy::new(dir.path(), true).unwrap());
        let cancel = CancelToken::new();
        cancel.cancel();
        let started = Instant::now();
        let err = backend
            .shell_prepared_cancellable("echo hi", ".", ShellKind::Foreground(None), &cancel)
            .unwrap_err();
        assert!(matches!(err, BloraError::Cancelled), "{err}");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn cancellable_shell_stops_a_long_command() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalBackend::new(Policy::new(dir.path(), true).unwrap());
        // Cover the host shell actually in use, including Cmd on Windows.
        let command = match host::host_shell() {
            HostShell::Cmd => "ping -n 30 127.0.0.1",
            HostShell::Posix | HostShell::PowerShell => "sleep 30",
        };
        let cancel = CancelToken::new();
        let worker = cancel.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            worker.cancel();
        });
        let started = Instant::now();
        let err = backend
            .shell_prepared_cancellable(command, ".", ShellKind::Foreground(None), &cancel)
            .unwrap_err();
        assert!(matches!(err, BloraError::Cancelled), "{err}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn cancellable_pty_shell_stops_a_long_command() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalBackend::new(Policy::new(dir.path(), true).unwrap());
        #[cfg(not(windows))]
        if std::process::Command::new("script")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_err()
        {
            eprintln!("skipping PTY cancellation test: `script` is unavailable");
            return;
        }
        let command = match host::host_shell() {
            HostShell::Cmd => "ping -n 30 127.0.0.1",
            HostShell::Posix | HostShell::PowerShell => "sleep 30",
        };
        let cancel = CancelToken::new();
        let worker = cancel.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            worker.cancel();
        });
        let started = Instant::now();
        let err = backend
            .shell_prepared_cancellable(command, ".", ShellKind::Pty, &cancel)
            .unwrap_err();
        assert!(matches!(err, BloraError::Cancelled), "{err}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn read_file_describes_png_instead_of_lossy_text() {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalBackend::new(Policy::new(dir.path(), true).unwrap());
        let mut bytes = vec![0u8; 24];
        bytes[0..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        bytes[12..16].copy_from_slice(b"IHDR");
        bytes[16..20].copy_from_slice(&8u32.to_be_bytes());
        bytes[20..24].copy_from_slice(&4u32.to_be_bytes());
        let path = dir.path().join("icon.png");
        std::fs::write(&path, &bytes).unwrap();
        let text = backend.read_file("icon.png").unwrap();
        assert!(text.contains("image/png 8x4"));
        assert!(!text.contains('\u{fffd}'));
    }

    #[test]
    fn parses_porcelain_branch_ab_without_localized_status_text() {
        let status = "\
# branch.oid abc
# branch.head main
# branch.upstream origin/main
# branch.ab +154 -0
1 .M N... 100644 100644 100644 a b src/lib.rs
";
        let numstat = "12\t3\tsrc/lib.rs\n-\t-\timage.png\n4\t0\tnew file.rs\n";
        let info = parse_git_indicator(status, numstat, "stash@{0}\nstash@{1}\n");
        assert_eq!(info.branch, "main");
        assert_eq!((info.ahead, info.behind), (154, 0));
        assert_eq!((info.added, info.removed), (16, 3));
        assert_eq!(info.stashes, 2);
        assert!(!info.clean);

        let clean = parse_git_indicator("# branch.head main\n# branch.ab +5 -2\n", "", "");
        assert!(clean.clean);
        assert_eq!((clean.ahead, clean.behind), (5, 2));
    }

    #[test]
    fn git_indicator_reports_a_dirty_worktree_and_rejects_a_plain_directory() {
        let dir = tempfile::tempdir().unwrap();
        let plain = LocalBackend::new(Policy::new(dir.path(), true).unwrap());
        assert!(plain.git_indicator().is_err());

        assert!(
            Command::new("git")
                .args(["init"])
                .current_dir(dir.path())
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(dir.path().join("notes.txt"), "hello\n").unwrap();
        let backend = LocalBackend::new(Policy::new(dir.path(), true).unwrap());
        let info = backend.git_indicator().unwrap();
        assert!(!info.clean);
        assert!(!info.branch.is_empty());

        if !chinese_locale_available() {
            return;
        }
        let output = Command::new("git")
            .args([
                "status",
                "--porcelain=v2",
                "--branch",
                "--untracked-files=normal",
            ])
            .env("LC_ALL", "zh_CN.UTF-8")
            .env("LANG", "zh_CN.UTF-8")
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(output.status.success());
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            text.lines().any(|line| line.starts_with("# branch.head ")),
            "{text}"
        );
        let parsed = parse_git_indicator(&text, "", "");
        assert!(!parsed.clean);
        assert_eq!(parsed.branch, info.branch);
    }

    #[test]
    fn git_log_preserves_merge_topology_and_other_branch_refs() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-b", "main"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.invalid"]);
        git(&["commit", "--allow-empty", "-m", "root"]);
        git(&["checkout", "-b", "feature"]);
        git(&["commit", "--allow-empty", "-m", "feature commit"]);
        git(&["checkout", "main"]);
        git(&["commit", "--allow-empty", "-m", "main commit"]);
        git(&["merge", "--no-ff", "feature", "-m", "merge feature"]);
        git(&["checkout", "-b", "unmerged"]);
        git(&["commit", "--allow-empty", "-m", "unmerged commit"]);
        git(&["checkout", "main"]);
        let backend = LocalBackend::new(Policy::new(dir.path(), true).unwrap());
        let log = backend.git_log().unwrap();
        assert!(log.contains("|\\"), "{log}");
        assert!(log.contains("HEAD -> main"), "{log}");
        assert!(log.contains("unmerged"), "{log}");
        assert!(log.contains("feature commit"), "{log}");
        assert!(!log.contains('\x1b'));
    }

    fn chinese_locale_available() -> bool {
        Command::new("locale")
            .arg("-a")
            .output()
            .map(|output| {
                String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .any(|line| line.to_ascii_lowercase().starts_with("zh_cn"))
            })
            .unwrap_or(false)
    }
}
