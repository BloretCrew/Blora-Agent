// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::path::PathBuf;

use blora_runtime::PermissionMode;
use clap::{Parser, Subcommand};

use crate::startup::parse_permission;
use crate::{
    agent_commands::AgentCommands, daemon_commands::DaemonCommands, github::GithubCommands,
    memory_commands::MemoryCommands, plugin_commands::PluginCommands,
    session_commands::SessionCommands, task_commands::TaskCommands, user_commands::UserCommands,
};

#[derive(Parser)]
#[command(
    name = "blora",
    version,
    about = "Blora Agent. Run `blora` for the TUI, `blora -p` for a headless one-shot, `blora --web` for the browser UI.",
    after_help = crate::LICENSE_NOTICE,
    subcommand_precedence_over_arg = true
)]
pub(crate) struct Cli {
    /// Override Blora home directory (default: $BLORA_HOME or ~/.blora).
    #[arg(long, global = true, env = "BLORA_HOME")]
    pub(crate) home: Option<PathBuf>,
    /// Workspace for TUI or Web (default: current directory).
    #[arg(long, global = true)]
    pub(crate) workspace: Option<PathBuf>,
    /// Open the local Web UI instead of the TUI.
    #[arg(long)]
    pub(crate) web: bool,
    /// Bind address used with `--web` (default: 127.0.0.1:8787). If it is taken, `--web`
    /// asks whether to release the port, use a random port (the default), or open the
    /// existing service.
    #[arg(long, default_value = "127.0.0.1:8787")]
    pub(crate) bind: String,
    /// Headless one-shot. Creates a session, runs the prompt, prints the result, and exits.
    #[arg(short = 'p', long = "print", num_args = 0..=1, default_missing_value = "")]
    pub(crate) print: Option<String>,
    /// Output for `--print`: `text`, `json`, or `stream-json`.
    #[arg(long, default_value = "text", value_parser = ["text", "json", "stream-json"])]
    pub(crate) output_format: String,
    /// Turn budget for `--print` (default 40).
    #[arg(long)]
    pub(crate) max_turns: Option<u32>,
    /// Existing session for `--print` (`ses_…`). Omit to create one.
    #[arg(long)]
    pub(crate) session: Option<String>,
    /// Permission mode for `--print`: default, acceptEdits, plan, or bypassPermissions.
    #[arg(long, value_parser = parse_permission)]
    pub(crate) permission: Option<PermissionMode>,
    /// Same as `--permission bypassPermissions` for `--print`.
    #[arg(long)]
    pub(crate) yes: bool,
    /// Force the mock provider for `--print`.
    #[arg(long)]
    pub(crate) mock: bool,
    /// Model override for `--print`.
    #[arg(long)]
    pub(crate) model: Option<String>,
    /// Provider for `--print`: openai, responses, anthropic, or mock.
    #[arg(long)]
    pub(crate) provider: Option<String>,
    #[command(subcommand)]
    pub(crate) command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum Commands {
    /// Print license information.
    License,
    /// Session commands.
    Session {
        #[command(subcommand)]
        command: SessionCommands,
    },
    /// Run an agent turn against a session.
    Run {
        /// Session identifier (`ses_…`).
        #[arg(long)]
        session: String,
        /// User prompt.
        prompt: String,
        /// Force the mock provider.
        #[arg(long)]
        mock: bool,
        /// Auto-approve write_file and shell (same as `--permission bypassPermissions`).
        #[arg(long)]
        yes: bool,
        /// Permission mode: default, acceptEdits, plan, or bypassPermissions. Overrides --yes.
        #[arg(long, value_parser = parse_permission)]
        permission: Option<PermissionMode>,
        /// Model name override.
        #[arg(long)]
        model: Option<String>,
        /// Provider: openai, responses, anthropic, or mock.
        #[arg(long)]
        provider: Option<String>,
        /// Run tools in a detached git worktree.
        #[arg(long)]
        worktree: bool,
    },
    /// Run the local daemon in the foreground or detach on Unix.
    Daemon {
        #[command(subcommand)]
        command: DaemonCommands,
    },
    /// Agent Client Protocol over stdin/stdout.
    Acp,
    /// Agent SDK JSON-RPC protocol over stdin/stdout.
    Sdk {
        /// Use newline-delimited JSON-RPC on stdin/stdout.
        #[arg(long, default_value_t = true)]
        stdio: bool,
        /// Enable deterministic scripted providers for offline tests only.
        #[arg(long)]
        allow_test_provider: bool,
    },
    /// Open the local Web UI.
    Web {
        #[arg(long, default_value = "127.0.0.1:8787")]
        bind: String,
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// Alias for the default TUI entry. Prefer `blora`.
    #[command(hide = true)]
    Tui {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Explicit backend override. By default, connect to or start the local daemon.
        #[arg(long, value_parser = ["local", "daemon"])]
        backend: Option<String>,
    },
    /// Alias for `blora web`.
    #[command(hide = true)]
    Serve {
        #[arg(long, default_value = "127.0.0.1:8787")]
        bind: String,
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// Durable background tasks.
    Task {
        #[command(subcommand)]
        command: TaskCommands,
    },
    /// Subagent control.
    Agent {
        #[command(subcommand)]
        command: AgentCommands,
    },
    /// Copy the SQLite state file (and WAL) to a backup path.
    Backup { path: Option<PathBuf> },
    /// Restore state from a backup SQLite file.
    Restore { path: PathBuf },
    /// Show recorded token usage.
    Usage {
        #[arg(long)]
        session: Option<String>,
    },
    /// Multi-user gateway (token auth required for /api).
    Gateway {
        /// Bind address (defaults to loopback with --sdk-only).
        #[arg(long)]
        bind: Option<String>,
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Serve only SDK v1, behind a trusted HTTPS proxy, with a dedicated home and workspace.
        #[arg(long)]
        sdk_only: bool,
    },
    /// Gateway users.
    User {
        #[command(subcommand)]
        command: UserCommands,
    },
    /// Plugin marketplace.
    Plugin {
        #[command(subcommand)]
        command: PluginCommands,
    },
    /// Distill long-term memories from a session.
    Memory {
        #[command(subcommand)]
        command: MemoryCommands,
    },
    /// Run Blora from a GitHub issue or pull request.
    Github {
        #[command(subcommand)]
        command: GithubCommands,
    },
}
