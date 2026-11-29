// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Blora Agent command-line interface.

mod acp;
mod daemon;
mod github;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use blora_runtime::{CancelToken, DEFAULT_MAX_TURNS, PermissionMode, RunOptions, Runtime};
use blora_session::TranscriptItem;
use blora_storage::{CreateSession, CreateTask, SqliteStore};
use blora_types::{AgentId, Mode, SessionId, TaskId};
use chrono::{Duration, Utc};
use clap::{Parser, Subcommand};

const LICENSE_NOTICE: &str = "\
Blora Agent  Copyright (C) 2026  Blora Agent contributors
This program comes with ABSOLUTELY NO WARRANTY.
This is free software, and you are welcome to redistribute it
under the terms of the GNU General Public License version 3 or later.
See LICENSE or https://www.gnu.org/licenses/ for details.";

#[derive(Parser)]
#[command(
    name = "blora",
    version,
    about = "Blora Agent. Run `blora` for the TUI, `blora -p` for a headless one-shot, `blora --web` for the browser UI.",
    after_help = LICENSE_NOTICE,
    subcommand_precedence_over_arg = true
)]
struct Cli {
    /// Override Blora home directory (default: $BLORA_HOME or ~/.blora).
    #[arg(long, global = true, env = "BLORA_HOME")]
    home: Option<PathBuf>,
    /// Workspace for TUI or Web (default: current directory).
    #[arg(long, global = true)]
    workspace: Option<PathBuf>,
    /// Open the local Web UI instead of the TUI.
    #[arg(long)]
    web: bool,
    /// Bind address used with `--web` (default: 127.0.0.1:8787; loopback only).
    #[arg(long, default_value = "127.0.0.1:8787")]
    bind: String,
    /// Headless one-shot. Creates a session, runs the prompt, prints the result, and exits.
    #[arg(short = 'p', long = "print", num_args = 0..=1, default_missing_value = "")]
    print: Option<String>,
    /// Output for `--print`: `text`, `json`, or `stream-json`.
    #[arg(long, default_value = "text", value_parser = ["text", "json", "stream-json"])]
    output_format: String,
    /// Turn budget for `--print` (default 40).
    #[arg(long)]
    max_turns: Option<u32>,
    /// Existing session for `--print` (`ses_…`). Omit to create one.
    #[arg(long)]
    session: Option<String>,
    /// Permission mode for `--print`: default, acceptEdits, plan, or bypassPermissions.
    #[arg(long, value_parser = parse_permission)]
    permission: Option<PermissionMode>,
    /// Same as `--permission bypassPermissions` for `--print`.
    #[arg(long)]
    yes: bool,
    /// Force the mock provider for `--print`.
    #[arg(long)]
    mock: bool,
    /// Model override for `--print`.
    #[arg(long)]
    model: Option<String>,
    /// Provider for `--print`: openai, responses, anthropic, or mock.
    #[arg(long)]
    provider: Option<String>,
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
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

#[derive(Debug, Subcommand)]
enum GithubCommands {
    /// Write `.github/workflows/blora.yml` into the workspace.
    Install {
        /// Replace an existing workflow file.
        #[arg(long)]
        force: bool,
        /// Provider written into the workflow. Empty keeps the runner environment.
        #[arg(long)]
        provider: Option<String>,
        /// Model written into the workflow.
        #[arg(long)]
        model: Option<String>,
        /// Permission mode used by the workflow.
        #[arg(long, default_value = "yolo")]
        permission: String,
        /// Comma-separated trigger phrases.
        #[arg(long, default_value = blora_github::DEFAULT_MENTIONS)]
        mentions: String,
    },
    /// Handle one GitHub event. Used by the GitHub Action.
    Run {
        /// Event JSON. Defaults to `GITHUB_EVENT_PATH`.
        #[arg(long)]
        event: Option<PathBuf>,
        /// GitHub token. Defaults to `BLORA_GITHUB_TOKEN` or `GITHUB_TOKEN`.
        #[arg(long)]
        token: Option<String>,
        /// Print the prompt and do not call the model or push.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Debug, Subcommand)]
enum DaemonCommands {
    /// Run the daemon in the foreground or detach on Unix.
    Start {
        #[arg(long, default_value = "127.0.0.1:8787")]
        bind: String,
        /// Detach the daemon into a background process (Unix and Windows).
        #[arg(long)]
        background: bool,
    },
    /// Show the discovered daemon endpoint, active sessions and interrupted runs.
    Status {
        /// Print machine-readable status.
        #[arg(long)]
        json: bool,
    },
    /// Attach a limited terminal session viewer to the daemon.
    Attach,
    /// Supervise a foreground daemon and restart it after unexpected exit.
    Supervise {
        #[arg(long, default_value = "127.0.0.1:8787")]
        bind: String,
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Maximum automatic restarts; 0 means unlimited with capped backoff.
        #[arg(long, default_value_t = 5)]
        max_restarts: u32,
    },
    /// Stop the discovered daemon and wait for graceful shutdown.
    Stop {
        /// Explicitly cancel active runs before stopping.
        #[arg(long)]
        stop_running: bool,
    },
}

#[derive(Debug, Subcommand)]
enum UserCommands {
    Add { name: String },
    List,
}

#[derive(Debug, Subcommand)]
enum PluginCommands {
    List,
    Install { name: String },
    Remove { name: String },
}

#[derive(Debug, Subcommand)]
enum MemoryCommands {
    Distill { session: String },
}

#[derive(Debug, Subcommand)]
enum SessionCommands {
    Create {
        #[arg(long)]
        workspace: PathBuf,
        #[arg(long)]
        title: Option<String>,
        /// Session mode: code, work, agent, or imagine.
        #[arg(long, default_value = "code")]
        mode: String,
    },
    List,
    Show {
        id: String,
    },
    /// Read-only session listing from the active daemon (never opens local Runtime).
    DaemonList,
    /// Read-only session snapshot from the active daemon (never opens local Runtime).
    DaemonShow {
        id: String,
    },
    Replay {
        id: String,
    },
    Compact {
        id: String,
    },
    Fork {
        id: String,
    },
    Export {
        id: String,
    },
    Archive {
        id: String,
    },
    Resume {
        id: String,
    },
    Search {
        query: String,
    },
    /// Inspect a durable asynchronous run request without replaying it.
    /// The daemon must be stopped; while it runs, use the daemon viewer.
    RunStatus {
        #[arg(long)]
        session: String,
        #[arg(long)]
        request: String,
    },
}

#[derive(Debug, Subcommand)]
enum AgentCommands {
    Resume {
        id: String,
        prompt: String,
        #[arg(long)]
        mock: bool,
        #[arg(long)]
        yes: bool,
    },
    List {
        #[arg(long)]
        session: String,
    },
    Steer {
        id: String,
        message: String,
    },
    Cancel {
        id: String,
    },
}

#[derive(Debug, Subcommand)]
enum TaskCommands {
    Create {
        #[arg(long)]
        session: String,
        #[arg(long)]
        title: String,
        #[arg(long)]
        prompt: String,
        /// Delay such as 10s, 5m, or 1h.
        #[arg(long)]
        r#in: Option<String>,
        /// 5-field cron expression, for example `0 * * * *`.
        #[arg(long)]
        cron: Option<String>,
        #[arg(long)]
        mock: bool,
        #[arg(long)]
        yes: bool,
    },
    List {
        #[arg(long)]
        session: Option<String>,
    },
    Show {
        id: String,
    },
    Cancel {
        id: String,
    },
    Pause {
        id: String,
    },
    Resume {
        id: String,
    },
    /// Run due tasks once.
    Pump,
}

fn main() {
    if let Err(err) = run() {
        let code = err
            .downcast_ref::<HeadlessExit>()
            .map(|exit| exit.code)
            .unwrap_or(1);
        if code != 2 || !err.to_string().is_empty() {
            eprintln!("error: {err}");
        }
        std::process::exit(code);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    match cli.command {
        None if cli.web => serve_web(cli.home.as_deref(), &cli.bind, cli.workspace, false),
        None if cli.print.is_some() => headless(&cli),
        None => {
            let home = resolve_home(cli.home.as_deref())?;
            blora_tui::run_daemon(ensure_daemon(&home, cli.workspace.as_deref())?)?;
            Ok(())
        }
        Some(Commands::Daemon { command }) => {
            daemon_command(cli.home.as_deref(), cli.workspace.as_deref(), command)
        }
        Some(Commands::License) => {
            println!("{LICENSE_NOTICE}");
            Ok(())
        }
        Some(Commands::Web { bind, workspace } | Commands::Serve { bind, workspace }) => {
            let workspace = workspace.or(cli.workspace);
            serve_web(cli.home.as_deref(), &bind, workspace, false)
        }
        Some(Commands::Gateway {
            bind,
            workspace,
            sdk_only,
        }) => {
            let workspace = workspace.or(cli.workspace);
            if sdk_only {
                serve_sdk_gateway(
                    cli.home.as_deref(),
                    bind.as_deref().unwrap_or("127.0.0.1:8787"),
                    workspace,
                )
            } else {
                serve_web(
                    cli.home.as_deref(),
                    bind.as_deref().unwrap_or("0.0.0.0:8787"),
                    workspace,
                    true,
                )
            }
        }
        Some(Commands::Acp) => {
            let runtime = Runtime::new(open_store(cli.home.as_deref())?);
            let workspace = cli.workspace.unwrap_or(std::env::current_dir()?);
            acp::serve(&runtime, &workspace)
        }
        Some(Commands::Sdk {
            stdio: _,
            allow_test_provider,
        }) => blora_sdk_protocol::serve_stdio(allow_test_provider).map_err(|error| error.into()),
        Some(Commands::Backup { path }) => backup_state(cli.home.as_deref(), path),
        Some(Commands::Restore { path }) => restore_state(cli.home.as_deref(), &path),
        Some(Commands::User { command }) => {
            let runtime = Runtime::new(open_store(cli.home.as_deref())?);
            match command {
                UserCommands::Add { name } => {
                    let (user, token) = runtime.create_user(&name)?;
                    println!("{}  token={token}", user.id);
                }
                UserCommands::List => {
                    for user in runtime.list_users()? {
                        println!("{}  {}", user.id, user.name);
                    }
                }
            }
            Ok(())
        }
        Some(Commands::Plugin { command }) => {
            let workspace = cli.workspace.unwrap_or(std::env::current_dir()?);
            match command {
                PluginCommands::List => {
                    let market = blora_runtime::load_index()?;
                    for plugin in market.plugins {
                        println!("{}  {}", plugin.name, plugin.description);
                    }
                }
                PluginCommands::Install { name } => {
                    let path = blora_runtime::install_plugin(&workspace, &name)?;
                    println!("installed {}", path.display());
                }
                PluginCommands::Remove { name } => {
                    blora_runtime::uninstall_plugin(&workspace, &name)?;
                    println!("removed {name}");
                }
            }
            Ok(())
        }
        Some(Commands::Memory { command }) => {
            let runtime = Runtime::new(open_store(cli.home.as_deref())?);
            match command {
                MemoryCommands::Distill { session } => {
                    let count = runtime.distill_memories(&SessionId::parse(&session)?)?;
                    println!("stored {count} memories");
                }
            }
            Ok(())
        }
        Some(Commands::Github { command }) => match command {
            GithubCommands::Install {
                force,
                provider,
                model,
                permission,
                mentions,
            } => {
                let workspace = cli.workspace.unwrap_or(std::env::current_dir()?);
                github::install(&workspace, force, provider, model, permission, mentions)
            }
            GithubCommands::Run {
                event,
                token,
                dry_run,
            } => {
                let runtime = Runtime::new(open_store(cli.home.as_deref())?);
                github::run(&runtime, event, token, dry_run, cli.workspace)
            }
        },
        Some(Commands::Tui { workspace, backend }) => {
            let home = resolve_home(cli.home.as_deref())?;
            let workspace = workspace.or(cli.workspace);
            let backend = match backend.as_deref() {
                None => TuiBackend::Daemon(ensure_daemon(&home, workspace.as_deref())?),
                Some(backend) => resolve_tui_backend(&home, backend)?,
            };
            match backend {
                TuiBackend::Daemon(client) => blora_tui::run_daemon(client)?,
                TuiBackend::Local(runtime) => {
                    eprintln!(
                        "`blora tui --backend local` is deprecated; use `blora` to attach to the daemon."
                    );
                    let workspace = workspace.unwrap_or(std::env::current_dir()?);
                    blora_tui::run(&runtime, &workspace)?;
                }
            }
            Ok(())
        }
        Some(Commands::Session {
            command: SessionCommands::DaemonList,
        }) => {
            let home = resolve_home(cli.home.as_deref())?;
            println!("{}", daemon_session_query(&home, None)?);
            Ok(())
        }
        Some(Commands::Session {
            command: SessionCommands::DaemonShow { id },
        }) => {
            let home = resolve_home(cli.home.as_deref())?;
            println!("{}", daemon_session_query(&home, Some(&id))?);
            Ok(())
        }
        Some(Commands::Session {
            command: SessionCommands::RunStatus { session, request },
        }) => {
            let home = resolve_home(cli.home.as_deref())?;
            if daemon::read_discovery(&home)?.is_some() {
                let client = blora_tui::daemon_client::DaemonClient::connect_discovered(&home)?;
                let session_id = SessionId::parse(&session)?;
                let status = client.run_status(session_id.as_str(), &request)?;
                println!("{}", format_daemon_run_request_status(&status));
                Ok(())
            } else {
                let runtime = Runtime::new(open_store(Some(&home))?);
                let session_id = SessionId::parse(&session)?;
                let record = runtime
                    .get_run_request(&session_id, &request)?
                    .ok_or_else(|| {
                        format!("run request {request} was not found for session {session_id}")
                    })?;
                println!("{}", format_run_request_status(&record));
                Ok(())
            }
        }
        Some(Commands::Usage { session }) => {
            let home = resolve_home(cli.home.as_deref())?;
            println!("{}", usage_summary(&home, session.as_deref())?);
            Ok(())
        }
        Some(other) => {
            if let Commands::Session { command } = &other {
                let home = resolve_home(cli.home.as_deref())?;
                local_session_command_error(&home, command)?;
            }
            let runtime = Runtime::new(open_store(cli.home.as_deref())?);
            dispatch(runtime, other)
        }
    }
}

fn dispatch(runtime: Runtime, command: Commands) -> Result<(), Box<dyn std::error::Error>> {
    match command {
        Commands::License
        | Commands::Web { .. }
        | Commands::Serve { .. }
        | Commands::Acp
        | Commands::Sdk { .. }
        | Commands::Daemon { .. }
        | Commands::Backup { .. }
        | Commands::Restore { .. }
        | Commands::Usage { .. }
        | Commands::Session {
            command: SessionCommands::DaemonList | SessionCommands::DaemonShow { .. },
        }
        | Commands::Gateway { .. }
        | Commands::User { .. }
        | Commands::Plugin { .. }
        | Commands::Memory { .. }
        | Commands::Github { .. } => unreachable!(),
        Commands::Task { command } => match command {
            TaskCommands::Create {
                session,
                title,
                prompt,
                r#in,
                cron,
                mock,
                yes,
            } => {
                let delay_until = r#in.as_deref().map(parse_delay).transpose()?;
                let id = runtime.create_task(CreateTask {
                    session_id: SessionId::parse(&session)?,
                    title,
                    prompt,
                    delay_until,
                    max_attempts: 3,
                    auto_approve: yes,
                    mock,
                    cron,
                })?;
                println!("{id}");
            }
            TaskCommands::List { session } => {
                let session_id = session.as_deref().map(SessionId::parse).transpose()?;
                for task in runtime.list_tasks(session_id.as_ref())? {
                    println!(
                        "{}  {}  {}  attempt={}/{}",
                        task.id,
                        task.status.as_str(),
                        task.title,
                        task.attempt,
                        task.max_attempts
                    );
                }
            }
            TaskCommands::Show { id } => {
                let task = runtime.get_task(&TaskId::parse(&id)?)?;
                println!(
                    "{}  {}  session={}  delay={:?}\n{}",
                    task.id,
                    task.status.as_str(),
                    task.session_id,
                    task.delay_until,
                    task.prompt
                );
            }
            TaskCommands::Cancel { id } => {
                runtime.cancel_task(&TaskId::parse(&id)?)?;
                println!("cancelled {id}");
            }
            TaskCommands::Pause { id } => {
                runtime.pause_task(&TaskId::parse(&id)?)?;
                println!("paused {id}");
            }
            TaskCommands::Resume { id } => {
                runtime.resume_task(&TaskId::parse(&id)?)?;
                println!("resumed {id}");
            }
            TaskCommands::Pump => {
                let finished = runtime.pump()?;
                if finished.is_empty() {
                    println!("no due tasks");
                } else {
                    for id in finished {
                        println!("pumped {id}");
                    }
                }
            }
        },
        Commands::Agent { command } => match command {
            AgentCommands::List { session } => {
                let parent = SessionId::parse(&session)?;
                for agent in runtime.list_subagents(&parent)? {
                    println!(
                        "{}  {}  {}  {}",
                        agent.id,
                        agent.role,
                        agent.status,
                        agent.summary.as_deref().unwrap_or("-")
                    );
                }
            }
            AgentCommands::Steer { id, message } => {
                let id = AgentId::parse(&id)?;
                runtime.steer_subagent(&id, &message)?;
                println!("queued for {id}");
            }
            AgentCommands::Cancel { id } => {
                let id = AgentId::parse(&id)?;
                runtime.cancel_subagent(&id)?;
                println!("cancel requested for {id}");
            }
            AgentCommands::Resume {
                id,
                prompt,
                mock,
                yes,
            } => {
                let agent_id = AgentId::parse(&id)?;
                let options = RunOptions {
                    mock,
                    auto_approve: yes,
                    ..RunOptions::default()
                };
                let resumed = runtime.resume_subagent(&agent_id, &prompt, &options)?;
                println!("resumed {resumed}");
            }
        },
        Commands::Tui { .. } => {
            unreachable!("TUI backend mode is dispatched before Runtime construction")
        }
        Commands::Session { command } => match command {
            SessionCommands::Create {
                workspace,
                title,
                mode,
            } => {
                let id = runtime.create_session(CreateSession {
                    title,
                    workspace_path: workspace
                        .canonicalize()
                        .unwrap_or(workspace)
                        .display()
                        .to_string(),
                    mode: Mode::parse(&mode)?,
                    parent_session_id: None,
                })?;
                println!("{id}");
            }
            SessionCommands::DaemonList | SessionCommands::DaemonShow { .. } => {
                unreachable!("daemon-only session commands are handled before Runtime dispatch")
            }
            SessionCommands::List => {
                for session in runtime.list_sessions()? {
                    println!(
                        "{}  {}  {}  {}  seq={}",
                        session.id,
                        session.status.as_str(),
                        session.mode.as_str(),
                        session.title.as_deref().unwrap_or("-"),
                        session.last_sequence
                    );
                }
            }
            SessionCommands::Show { id } | SessionCommands::Replay { id } => {
                print_projection(&runtime, &SessionId::parse(&id)?)?;
            }
            SessionCommands::Compact { id } => {
                let summary = runtime.compact(&SessionId::parse(&id)?)?;
                println!("{summary}");
            }
            SessionCommands::Fork { id } => {
                let child = runtime.fork_session(&SessionId::parse(&id)?)?;
                println!("{child}");
            }
            SessionCommands::Export { id } => {
                let value = runtime.export_session(&SessionId::parse(&id)?)?;
                println!("{}", serde_json::to_string_pretty(&value)?);
            }
            SessionCommands::Archive { id } => {
                runtime.archive_session(&SessionId::parse(&id)?)?;
                println!("archived {id}");
            }
            SessionCommands::Resume { id } => {
                runtime.resume_session(&SessionId::parse(&id)?)?;
                println!("resumed {id}");
            }
            SessionCommands::Search { query } => {
                for session in runtime.search_sessions(&query)? {
                    println!(
                        "{}  {}  {}",
                        session.id,
                        session.status.as_str(),
                        session.title.as_deref().unwrap_or("-")
                    );
                }
            }
            SessionCommands::RunStatus { session, request } => {
                let session_id = SessionId::parse(&session)?;
                let record = runtime
                    .get_run_request(&session_id, &request)?
                    .ok_or_else(|| {
                        format!("run request {request} was not found for session {session_id}")
                    })?;
                println!("{}", format_run_request_status(&record));
            }
        },
        Commands::Run {
            session,
            prompt,
            mock,
            yes,
            permission,
            model,
            provider,
            worktree,
        } => {
            let session_id = SessionId::parse(&session)?;
            let auto_approve = permission.map_or(yes, PermissionMode::auto_approve);
            let run_id = runtime.run(
                &session_id,
                &prompt,
                &CancelToken::new(),
                &RunOptions {
                    model: model.unwrap_or_default(),
                    mock,
                    auto_approve,
                    interactive: false,
                    can_ask: false,
                    max_turns: DEFAULT_MAX_TURNS,
                    provider: provider.unwrap_or_default(),
                    read_only: false,
                    worktree,
                    passport_user_token: None,
                    permission,
                    attachments: Vec::new(),
                    output_schema: None,
                },
            )?;
            println!("run {run_id}");
            print_projection(&runtime, &session_id)?;
        }
    }
    Ok(())
}

fn print_projection(
    runtime: &Runtime,
    session_id: &SessionId,
) -> Result<(), Box<dyn std::error::Error>> {
    let projection = runtime.show_session(session_id)?;
    if let Some(session) = projection.session {
        println!(
            "session {}  mode={}  workspace={}  seq={}",
            session.id,
            session.mode.as_str(),
            session.workspace_path,
            projection.last_sequence
        );
    }
    for task in &projection.tasks {
        println!(
            "  task {}  {}  {}",
            task.id,
            task.status.as_str(),
            task.title
        );
    }
    for agent in &projection.subagents {
        println!("  subagent {}  {}  {}", agent.id, agent.role, agent.status);
    }
    for run in projection.runs {
        println!(
            "  run {}  status={}  cancel={}",
            run.id,
            run.status.as_str(),
            run.cancel_requested
        );
    }
    for item in projection.transcript {
        match item {
            TranscriptItem::User { text, .. } => println!("  user: {text}"),
            TranscriptItem::Assistant { text, .. } => println!("  assistant: {text}"),
            TranscriptItem::Tool {
                name,
                status,
                arguments,
                output,
                ..
            } => {
                println!("  tool {name}: {status}");
                if let Some(arguments) = arguments {
                    println!("    {arguments}");
                }
                if let Some(output) = output {
                    for line in output.lines().take(12) {
                        println!("    {line}");
                    }
                }
            }
            TranscriptItem::System { summary, .. } => println!("  system: {summary}"),
            TranscriptItem::Reasoning { text, .. } => {
                println!("  reasoning: {}", text.lines().next().unwrap_or(""));
            }
            TranscriptItem::Question {
                question,
                answer,
                status,
                ..
            } => {
                println!("  question [{status}]: {question}");
                if let Some(answer) = answer {
                    println!("    answer: {answer}");
                }
            }
            TranscriptItem::Routing {
                from_provider,
                to_provider,
                from_model,
                to_model,
                ..
            } => {
                println!(
                    "  routing: provider {} -> {to_provider}, model {} -> {to_model}",
                    from_provider.as_deref().unwrap_or("-"),
                    from_model.as_deref().unwrap_or("-"),
                );
            }
        }
    }
    if !projection.plan.is_empty() {
        println!("  plan:");
        for step in projection.plan {
            let mark = match step.status.as_str() {
                "done" => "x",
                "in_progress" => ">",
                _ => " ",
            };
            println!("    [{mark}] {}", step.title);
        }
    }
    Ok(())
}

#[derive(Debug)]
struct HeadlessExit {
    code: i32,
    message: String,
}

impl std::fmt::Display for HeadlessExit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.message)
    }
}

impl std::error::Error for HeadlessExit {}

fn headless(cli: &Cli) -> Result<(), Box<dyn std::error::Error>> {
    let prompt = if let Some(prompt) = cli.print.as_ref().filter(|prompt| !prompt.is_empty()) {
        prompt.clone()
    } else {
        let mut buffer = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut buffer)?;
        buffer
    };
    if prompt.trim().is_empty() {
        return Err("prompt is empty; pass it after -p or on stdin".into());
    }
    let runtime = Runtime::new(open_store(cli.home.as_deref())?);
    let workspace = cli.workspace.clone().unwrap_or(std::env::current_dir()?);
    let workspace_path = workspace
        .canonicalize()
        .unwrap_or(workspace)
        .display()
        .to_string();
    let session_id = if let Some(id) = &cli.session {
        SessionId::parse(id)?
    } else {
        let title: String = prompt.chars().take(80).collect();
        runtime.create_session(CreateSession {
            title: Some(title),
            workspace_path,
            mode: Mode::Code,
            parent_session_id: None,
        })?
    };
    let permission = cli.permission;
    let auto_approve = permission.map_or(cli.yes, PermissionMode::auto_approve);
    let events = runtime.subscribe();
    let streaming = cli.output_format == "stream-json";
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let printer = streaming.then(|| {
        std::thread::spawn(move || {
            use std::sync::atomic::Ordering;
            while !stop_flag.load(Ordering::Relaxed) {
                match events.recv_timeout(std::time::Duration::from_millis(40)) {
                    Ok(event) => {
                        if let Ok(line) = serde_json::to_string(&event) {
                            println!("{line}");
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            while let Ok(event) = events.try_recv() {
                if let Ok(line) = serde_json::to_string(&event) {
                    println!("{line}");
                }
            }
        })
    });
    let run_result = runtime.run(
        &session_id,
        &prompt,
        &CancelToken::new(),
        &RunOptions {
            model: cli.model.clone().unwrap_or_default(),
            mock: cli.mock,
            auto_approve,
            interactive: false,
            can_ask: false,
            max_turns: cli.max_turns.unwrap_or(DEFAULT_MAX_TURNS),
            provider: cli.provider.clone().unwrap_or_default(),
            read_only: false,
            worktree: false,
            passport_user_token: None,
            permission,
            attachments: Vec::new(),
            output_schema: None,
        },
    );
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    if let Some(printer) = printer {
        let _ = printer.join();
    }
    let assistant = last_assistant(&runtime, &session_id).unwrap_or_default();
    let approval = run_result
        .as_ref()
        .err()
        .is_some_and(|err| err.to_string().contains("approval required"));
    match cli.output_format.as_str() {
        "json" => {
            println!(
                "{}",
                serde_json::json!({
                    "session_id": session_id.to_string(),
                    "ok": run_result.is_ok(),
                    "approval_required": approval,
                    "result": assistant,
                    "error": run_result.as_ref().err().map(ToString::to_string),
                })
            );
        }
        "stream-json" => {
            println!(
                "{}",
                serde_json::json!({
                    "type": "result",
                    "session_id": session_id.to_string(),
                    "ok": run_result.is_ok(),
                    "approval_required": approval,
                    "result": assistant,
                    "error": run_result.as_ref().err().map(ToString::to_string),
                })
            );
        }
        _ => {
            eprintln!("session {session_id}");
            if !assistant.is_empty() {
                println!("{assistant}");
            }
        }
    }
    match run_result {
        Ok(_) => Ok(()),
        Err(err) if approval => Err(Box::new(HeadlessExit {
            code: 2,
            message: err.to_string(),
        })),
        Err(err) => Err(err.into()),
    }
}

fn last_assistant(
    runtime: &Runtime,
    session_id: &SessionId,
) -> Result<String, blora_types::BloraError> {
    let projection = runtime.show_session(session_id)?;
    Ok(projection
        .transcript
        .iter()
        .rev()
        .find_map(|item| match item {
            TranscriptItem::Assistant { text, .. } => Some(text.clone()),
            _ => None,
        })
        .unwrap_or_default())
}

fn local_session_command_error(
    home: &std::path::Path,
    command: &SessionCommands,
) -> Result<(), Box<dyn std::error::Error>> {
    if daemon::read_discovery(home)?.is_some()
        && matches!(
            command,
            SessionCommands::List | SessionCommands::Show { .. } | SessionCommands::Replay { .. }
        )
    {
        return Err("local session list/show is unavailable while daemon owns this home; use `session daemon-list` or `session daemon-show <id>` for read-only daemon data".into());
    }
    Ok(())
}

fn usage_summary(
    home: &std::path::Path,
    session: Option<&str>,
) -> Result<String, Box<dyn std::error::Error>> {
    let session_id = session.map(SessionId::parse).transpose()?;
    let (input, output, cached) = if daemon::read_discovery(home)?.is_some() {
        let client = blora_tui::daemon_client::DaemonClient::connect_discovered(home)?;
        let totals = client.usage(session_id.as_ref().map(SessionId::as_str))?;
        (
            totals.input_tokens,
            totals.output_tokens,
            totals.cached_tokens,
        )
    } else {
        let runtime = Runtime::new(open_store(Some(home))?);
        let totals = runtime.usage(session_id.as_ref())?;
        (
            totals.input_tokens,
            totals.output_tokens,
            totals.cached_tokens,
        )
    };
    Ok(format!("input={input} output={output} cached={cached}"))
}

fn parse_permission(text: &str) -> Result<PermissionMode, String> {
    PermissionMode::parse(text).ok_or_else(|| {
        format!("expected default, acceptEdits, plan, or bypassPermissions (got {text})")
    })
}

#[cfg(any(unix, windows))]
struct BackgroundDaemonChild(Option<std::process::Child>);

#[cfg(any(unix, windows))]
impl BackgroundDaemonChild {
    fn terminate(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        let Some(mut child) = self.0.take() else {
            return Ok(None);
        };
        child.kill()?;
        child.wait().map(Some)
    }
}

#[cfg(any(unix, windows))]
impl Drop for BackgroundDaemonChild {
    fn drop(&mut self) {
        let _ = self.terminate();
    }
}

#[cfg(any(unix, windows))]
fn start_daemon_background(
    home: &std::path::Path,
    workspace: Option<&std::path::Path>,
    bind: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(unix)]
    use std::os::unix::process::CommandExt;
    #[cfg(windows)]
    use std::os::windows::process::CommandExt;
    let address: SocketAddr = bind.parse()?;
    if !address.ip().is_loopback() {
        return Err("background daemon only supports loopback addresses".into());
    }
    if daemon::read_discovery(home)?.is_some() {
        return Err("daemon is already running".into());
    }
    let executable = std::env::current_exe()?;
    let mut command = std::process::Command::new(executable);
    command
        .arg("--home")
        .arg(home)
        .arg("daemon")
        .arg("start")
        .arg("--bind")
        .arg(bind)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    {
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        command.creation_flags(DETACHED_PROCESS);
    }
    if let Some(workspace) = workspace {
        command.arg("--workspace").arg(workspace);
    }
    let mut child = BackgroundDaemonChild(Some(command.spawn()?));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if let Some(status) = child.0.as_mut().unwrap().try_wait()? {
            child.0.take();
            return Err(format!("background daemon exited during startup: {status}").into());
        }
        if let Some((endpoint, pid)) = daemon::read_discovery(home)?
            && pid == child.0.as_ref().unwrap().id()
            && verify_daemon_health(endpoint).is_ok()
        {
            println!("daemon started in background (pid {pid}) at http://{endpoint}");
            child.0.take();
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err("background daemon did not become healthy within 10 seconds".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[cfg(not(any(unix, windows)))]
fn start_daemon_background(
    _home: &std::path::Path,
    _workspace: Option<&std::path::Path>,
    _bind: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    Err("background daemon start requires Unix or Windows".into())
}

enum TuiBackend {
    Local(Runtime),
    Daemon(blora_tui::daemon_client::DaemonClient),
}

fn resolve_tui_backend(
    home: &std::path::Path,
    backend: &str,
) -> Result<TuiBackend, Box<dyn std::error::Error>> {
    match backend {
        "local" => {
            ensure_local_tui_backend(home)?;
            Ok(TuiBackend::Local(Runtime::new(open_store(Some(home))?)))
        }
        "daemon" => Ok(TuiBackend::Daemon(connect_required_daemon(home)?)),
        _ => Err(format!("unsupported TUI backend: {backend}").into()),
    }
}

fn connect_required_daemon(
    home: &std::path::Path,
) -> Result<blora_tui::daemon_client::DaemonClient, Box<dyn std::error::Error>> {
    if daemon::read_discovery(home)?.is_none() {
        return Err(
            "daemon is not running; daemon-only session command will not open local Runtime".into(),
        );
    }
    Ok(blora_tui::daemon_client::DaemonClient::connect_discovered(
        home,
    )?)
}

fn ensure_daemon(
    home: &std::path::Path,
    workspace: Option<&std::path::Path>,
) -> Result<blora_tui::daemon_client::DaemonClient, Box<dyn std::error::Error>> {
    if daemon::read_discovery(home)?.is_none() {
        let start_result = start_daemon_background(home, workspace, "127.0.0.1:0");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while daemon::read_discovery(home)?.is_none() {
            match daemon::ensure_home_unlocked(home) {
                Ok(()) => {
                    if daemon::read_discovery(home)?.is_some() {
                        break;
                    }
                    start_result?;
                    return Err("daemon exited before clients could connect".into());
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error.into()),
            }
            if std::time::Instant::now() >= deadline {
                return Err(
                    "BLORA_HOME is locked, but its daemon did not publish readiness".into(),
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }
    connect_required_daemon(home)
}

fn daemon_session_query(
    home: &std::path::Path,
    session: Option<&str>,
) -> Result<String, Box<dyn std::error::Error>> {
    let client = connect_required_daemon(home)?;
    match session {
        Some(id) => {
            let id = SessionId::parse(id)?;
            Ok(format_daemon_session_snapshot(
                &client.show_session(id.as_str())?,
            ))
        }
        None => Ok(format_daemon_session_list(
            &client.list_session_summaries()?,
        )),
    }
}

fn format_daemon_session_list(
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

fn format_daemon_session_snapshot(snapshot: &blora_tui::daemon_client::SessionSnapshot) -> String {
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
            }) => {
                format!("({status})")
            }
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

fn format_daemon_run_request_status(status: &blora_tui::daemon_client::RunRequestStatus) -> String {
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

fn format_run_request_status(record: &blora_storage::RunRequestRecord) -> String {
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

fn ensure_local_tui_backend(home: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    if daemon::read_discovery(home)?.is_some() {
        return Err("local TUI cannot open daemon-owned state; use `blora tui --backend daemon` for the main TUI or `blora daemon attach` for the separate viewer".into());
    }
    Ok(())
}

fn verify_daemon_health(
    endpoint: SocketAddr,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let response = ureq::get(&format!("http://{endpoint}/health"))
        .timeout(std::time::Duration::from_secs(1))
        .call()?;
    let health: serde_json::Value = response.into_json()?;
    if health["service"] != "blora-daemon" || health["status"] != "ready" {
        return Err("discovered endpoint is not a ready Blora daemon".into());
    }
    if health["protocol_version"].as_u64() != Some(1) {
        return Err("daemon protocol version mismatch".into());
    }
    Ok(health)
}

fn daemon_shutdown_complete(home: &std::path::Path) -> std::io::Result<bool> {
    if daemon::read_discovery(home)?.is_some() {
        return Ok(false);
    }
    match daemon::ensure_home_unlocked(home) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(false),
        Err(error) => Err(error),
    }
}

fn supervise_daemon(
    home: &std::path::Path,
    workspace: Option<&std::path::Path>,
    bind: &str,
    max_restarts: u32,
) -> Result<(), Box<dyn std::error::Error>> {
    let address: SocketAddr = bind.parse()?;
    if !address.ip().is_loopback() {
        return Err("daemon supervisor only supports loopback addresses".into());
    }
    let executable = std::env::current_exe()?;
    let mut restarts = 0u32;
    loop {
        let mut command = std::process::Command::new(&executable);
        command.arg("--home").arg(home);
        if let Some(workspace) = workspace {
            command.arg("--workspace").arg(workspace);
        }
        command.args(["daemon", "start", "--bind", bind]);
        let status = command.status()?;
        if status.success() {
            eprintln!("supervised daemon exited normally; supervisor stopping");
            return Ok(());
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(35);
        let owner = loop {
            match daemon::acquire_exclusive_home(home) {
                Ok(owner) => break owner,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if std::time::Instant::now() >= deadline {
                        return Err("daemon exited but did not release its home lock".into());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                Err(error) => return Err(error.into()),
            }
        };
        for stale in ["daemon.json", "daemon.control"] {
            let path = home.join(stale);
            match std::fs::symlink_metadata(&path) {
                Ok(_) => std::fs::remove_file(path)?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        drop(owner);

        if max_restarts > 0 && restarts >= max_restarts {
            return Err(format!(
                "daemon exited unexpectedly ({status}); restart limit {max_restarts} reached"
            )
            .into());
        }
        restarts = restarts.saturating_add(1);
        let exponent = restarts.saturating_sub(1).min(6);
        let delay = std::time::Duration::from_millis(250u64.saturating_mul(1u64 << exponent))
            .min(std::time::Duration::from_secs(10));
        eprintln!("daemon exited unexpectedly ({status}); restart {restarts} in {delay:?}");
        std::thread::sleep(delay);
    }
}

fn daemon_command(
    explicit_home: Option<&std::path::Path>,
    explicit_workspace: Option<&std::path::Path>,
    command: DaemonCommands,
) -> Result<(), Box<dyn std::error::Error>> {
    let home = resolve_home(explicit_home)?;
    match command {
        DaemonCommands::Start { bind, background } => {
            if background {
                return start_daemon_background(&home, explicit_workspace, &bind);
            }
            let addr: SocketAddr = bind.parse()?;
            if !addr.ip().is_loopback() {
                return Err("daemon only supports loopback addresses".into());
            }
            let owner = daemon::acquire_exclusive_home(&home)?;
            let rt = tokio::runtime::Runtime::new()?;
            let listener = rt.block_on(async { tokio::net::TcpListener::bind(addr).await })?;
            let bound_addr = listener.local_addr()?;
            let control_token = uuid::Uuid::new_v4().to_string();
            let instance_id = uuid::Uuid::new_v4();
            let runtime = Arc::new(Runtime::new(open_store_daemon_owner(&home)?));
            runtime.recover_interrupted_run_requests()?;
            let workspace = explicit_workspace
                .map(std::path::Path::to_path_buf)
                .unwrap_or(std::env::current_dir()?);
            let workspace = workspace.canonicalize()?;
            let lock =
                daemon::DaemonLock::publish(owner, &home, bound_addr, instance_id, &control_token)?;
            println!("Blora daemon listening on http://{bound_addr}");
            rt.block_on(blora_server::serve_with_listener_and_control(
                runtime,
                listener,
                workspace,
                false,
                sdk_shutdown_signal(),
                control_token,
                instance_id.to_string(),
            ))?;
            drop(rt);
            drop(lock);
            Ok(())
        }
        DaemonCommands::Supervise {
            bind,
            workspace,
            max_restarts,
        } => supervise_daemon(
            &home,
            workspace.as_deref().or(explicit_workspace),
            &bind,
            max_restarts,
        ),
        DaemonCommands::Stop { stop_running } => {
            let client = connect_required_daemon(&home)?;
            if let Err(error) = client.stop_daemon(stop_running) {
                if !stop_running {
                    return Err(format!("{error}; use `blora daemon status` to inspect work or `blora daemon stop --stop-running` to explicitly cancel active runs").into());
                }
                return Err(error.into());
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(35);
            while std::time::Instant::now() < deadline {
                if daemon_shutdown_complete(&home)? {
                    println!("daemon stopped gracefully; home lock released");
                    return Ok(());
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(
                "daemon accepted stop but did not release its discovery record and home lock within 35 seconds"
                    .into(),
            )
        }
        DaemonCommands::Attach => {
            let client = ensure_daemon(&home, explicit_workspace)?;
            blora_tui::daemon_ui::run_daemon_client(client)
        }
        DaemonCommands::Status { json } => {
            let Some((endpoint, pid)) = daemon::read_discovery(&home)? else {
                println!("daemon is not running");
                return Err("no daemon discovery record".into());
            };
            let client = connect_required_daemon(&home)?;
            let mut status = client.daemon_status()?;
            if json {
                status["endpoint"] = serde_json::json!(endpoint.to_string());
                status["pid"] = serde_json::json!(pid);
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                println!("daemon is ready (pid {pid}) at http://{endpoint}");
                for session in status["active_sessions"].as_array().into_iter().flatten() {
                    println!(
                        "  {}: {}",
                        session["session_id"].as_str().unwrap_or_default(),
                        session["status"].as_str().unwrap_or_default()
                    );
                }
                for request in status["interrupted_requests"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    println!(
                        "  {}: interrupted request {}",
                        request["session_id"].as_str().unwrap_or_default(),
                        request["request_id"].as_str().unwrap_or_default()
                    );
                }
            }
            Ok(())
        }
    }
}

fn serve_sdk_gateway(
    home: Option<&std::path::Path>,
    bind: &str,
    workspace: Option<PathBuf>,
) -> Result<(), Box<dyn std::error::Error>> {
    let addr: SocketAddr = bind.parse()?;
    if !addr.ip().is_loopback() {
        return Err(
            "SDK gateway requires a loopback bind address (use a trusted HTTPS reverse proxy)"
                .into(),
        );
    }
    let home = home.ok_or("SDK gateway requires a dedicated --home (or BLORA_HOME)")?;
    let workspace = workspace
        .ok_or("SDK gateway requires an explicit isolated --workspace")?
        .canonicalize()?;
    if !workspace.is_dir() || workspace.to_str().is_none() {
        return Err("SDK gateway workspace must be a UTF-8 directory path".into());
    }
    std::fs::create_dir_all(home)?;
    let home = home.canonicalize()?;
    if home.starts_with(&workspace) || workspace.starts_with(&home) {
        return Err(
            "SDK gateway home and workspace must be separate, non-overlapping directories".into(),
        );
    }
    let _owner = daemon::acquire_exclusive_home(&home)?;
    let rt = tokio::runtime::Runtime::new()?;
    let listener = rt.block_on(async { tokio::net::TcpListener::bind(addr).await })?;
    let bound_addr = listener.local_addr()?;
    let runtime = Arc::new(Runtime::new(open_store_daemon_owner(&home)?));
    println!(
        "Blora SDK gateway listening on http://{bound_addr} (trusted HTTPS proxy required for remote SDK clients)"
    );
    rt.block_on(blora_server::serve_sdk_gateway(
        runtime,
        listener,
        workspace,
        sdk_shutdown_signal(),
    ))?;
    // Dropping Tokio waits for any blocking run workers before releasing the home lock.
    Ok(())
}

async fn sdk_shutdown_signal() {
    #[cfg(unix)]
    if let Ok(mut terminate) =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = terminate.recv() => {},
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

/// Single-user Web mode trusts every loopback request, so it must never listen
/// on an address reachable from the network. Remote use goes through `gateway`,
/// which requires a token.
fn check_web_bind(addr: SocketAddr, require_auth: bool) -> Result<(), std::io::Error> {
    if !require_auth && !addr.ip().is_loopback() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "single-user web only binds loopback addresses (got {addr}); \
                 use `blora gateway` with a token for network access"
            ),
        ));
    }
    Ok(())
}

fn serve_web(
    home: Option<&std::path::Path>,
    bind: &str,
    workspace: Option<PathBuf>,
    require_auth: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let runtime = Arc::new(Runtime::new(open_store(home)?));
    let workspace = workspace.unwrap_or(std::env::current_dir()?);
    let addr: SocketAddr = bind.parse()?;
    check_web_bind(addr, require_auth)?;
    let url = format!("http://{addr}");
    if require_auth {
        println!("Blora Agent gateway: {url}  (token auth required)");
    } else {
        println!("Blora Agent web: {url}");
        open_browser(&url);
    }
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(blora_server::serve(runtime, addr, workspace, require_auth))?;
    Ok(())
}

fn open_browser(url: &str) {
    blora_runtime::open_url(url);
}

fn parse_delay(spec: &str) -> Result<chrono::DateTime<Utc>, Box<dyn std::error::Error>> {
    let amount = spec
        .trim()
        .trim_end_matches(|ch: char| ch.is_ascii_alphabetic())
        .parse::<i64>()?;
    let duration = if spec.ends_with('s') {
        Duration::seconds(amount)
    } else if spec.ends_with('m') {
        Duration::minutes(amount)
    } else if spec.ends_with('h') {
        Duration::hours(amount)
    } else {
        return Err("delay must end with s, m, or h".into());
    };
    Ok(Utc::now() + duration)
}

fn backup_state(
    home: Option<&std::path::Path>,
    dest: Option<PathBuf>,
) -> Result<(), Box<dyn std::error::Error>> {
    let home = resolve_home(home)?;
    let _owner = daemon::acquire_exclusive_home(&home)?;
    let src = home.join("state.sqlite");
    if !src.exists() {
        return Err("no state.sqlite to back up".into());
    }
    let dest = dest.unwrap_or_else(|| {
        home.join("backups").join(format!(
            "state-{}.sqlite",
            Utc::now().format("%Y%m%dT%H%M%SZ")
        ))
    });
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    copy_sqlite(&src, &dest)?;
    println!("{}", dest.display());
    Ok(())
}

fn restore_state(
    home: Option<&std::path::Path>,
    src: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let resolved_home = resolve_home(home)?;
    let _owner = daemon::acquire_exclusive_home(&resolved_home)?;
    let dest = resolved_home.join("state.sqlite");
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    copy_sqlite(src, &dest)?;
    println!("restored {}", dest.display());
    Ok(())
}

fn copy_sqlite(
    src: &std::path::Path,
    dest: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::copy(src, dest)?;
    for suffix in ["-wal", "-shm"] {
        let extra = PathBuf::from(format!("{}{suffix}", src.display()));
        if extra.exists() {
            let target = PathBuf::from(format!("{}{suffix}", dest.display()));
            std::fs::copy(extra, target)?;
        }
    }
    Ok(())
}

fn resolve_home(home: Option<&std::path::Path>) -> Result<PathBuf, Box<dyn std::error::Error>> {
    Ok(match home {
        Some(path) => path.to_path_buf(),
        None => match std::env::var_os("BLORA_HOME") {
            Some(value) => PathBuf::from(value),
            None => dirs::home_dir()
                .ok_or("cannot determine home directory")?
                .join(".blora"),
        },
    })
}

fn open_store(home: Option<&std::path::Path>) -> Result<SqliteStore, Box<dyn std::error::Error>> {
    let home = resolve_home(home)?;
    daemon::ensure_home_unlocked(&home)?;
    Ok(SqliteStore::open_shared(
        home.join("state.sqlite"),
        home.join("daemon.lock"),
    )?)
}

fn open_store_daemon_owner(
    home: &std::path::Path,
) -> Result<SqliteStore, Box<dyn std::error::Error>> {
    Ok(SqliteStore::open(home.join("state.sqlite"))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn local_backend_resolver_refuses_daemon_owner_before_opening_store() {
        let dir = tempfile::tempdir().unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let record = serde_json::json!({
            "pid":std::process::id(),
            "endpoint":listener.local_addr().unwrap().to_string(),
            "protocol_version":1
        });
        std::fs::write(
            dir.path().join("daemon.json"),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
        let error = match resolve_tui_backend(dir.path(), "local") {
            Ok(TuiBackend::Local(_)) => panic!("local backend opened while daemon owns home"),
            Ok(TuiBackend::Daemon(_)) => panic!("local backend unexpectedly selected daemon"),
            Err(error) => error,
        };
        assert!(
            error
                .to_string()
                .contains("local TUI cannot open daemon-owned state")
        );
        assert!(!dir.path().join("state.sqlite").exists());
    }

    #[test]
    fn explicit_local_tui_refuses_to_open_a_second_runtime_while_daemon_is_live() {
        let dir = tempfile::tempdir().unwrap();
        ensure_local_tui_backend(dir.path()).unwrap();
        assert!(!dir.path().join("state.sqlite").exists());

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let record = serde_json::json!({
            "pid":std::process::id(),
            "endpoint":listener.local_addr().unwrap().to_string(),
            "protocol_version":1
        });
        std::fs::write(
            dir.path().join("daemon.json"),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
        let error = ensure_local_tui_backend(dir.path()).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("local TUI cannot open daemon-owned state")
        );
        assert!(error.to_string().contains("blora daemon attach"));
        assert!(error.to_string().contains("blora tui --backend daemon"));
        assert!(!dir.path().join("state.sqlite").exists());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn background_start_rejects_non_loopback_before_creating_home() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let error = start_daemon_background(&home, None, "0.0.0.0:0").unwrap_err();
        assert!(error.to_string().contains("only supports loopback"));
        assert!(!home.exists());
    }

    #[cfg(unix)]
    #[test]
    fn background_child_guard_kills_and_reaps_unhealthy_child() {
        let child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn test child");
        let mut guard = BackgroundDaemonChild(Some(child));
        let status = guard.terminate().unwrap().unwrap();
        assert!(!status.success(), "terminated child unexpectedly succeeded");
        assert!(guard.0.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn background_start_failure_cleans_discovery_and_home_lock() {
        let dir = tempfile::tempdir().unwrap();
        let missing_workspace = dir.path().join("workspace-does-not-exist");
        let error = start_daemon_background(dir.path(), Some(&missing_workspace), "127.0.0.1:0")
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("background daemon exited during startup")
        );
        assert!(!dir.path().join("daemon.json").exists());
        assert!(!dir.path().join("daemon.control").exists());
        assert!(daemon::ensure_home_unlocked(dir.path()).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn shutdown_completion_requires_unreachable_endpoint_and_released_home_lock() {
        let dir = tempfile::tempdir().unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let lock = daemon::DaemonLock::acquire(dir.path(), endpoint).unwrap();
        assert!(!daemon_shutdown_complete(dir.path()).unwrap());

        drop(listener);
        assert!(!daemon_shutdown_complete(dir.path()).unwrap());

        drop(lock);
        assert!(daemon_shutdown_complete(dir.path()).unwrap());
    }

    #[test]
    fn usage_query_without_daemon_opens_local_store_and_keeps_output_format() {
        let dir = tempfile::tempdir().unwrap();
        let output = usage_summary(dir.path(), None).unwrap();
        assert_eq!(output, "input=0 output=0 cached=0");
        assert!(dir.path().join("state.sqlite").is_file());
    }

    #[test]
    fn usage_query_with_daemon_reads_remote_totals_without_opening_local_store() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (probe, _) = listener.accept().unwrap();
            drop(probe);
            let health = r#"{"service":"blora-daemon","protocol_version":1,"status":"ready","capabilities":["sessions.read","sessions.create","sessions.search","sessions.previews","events.history","clients.lease","runs.recovery_checklist"]}"#;
            for (expected_path, expected_auth, body) in [
                ("GET /health ", false, health),
                ("GET /health ", true, health),
                (
                    "GET /api/usage?session=ses_usage ",
                    true,
                    r#"{"input_tokens":7,"output_tokens":5,"cached_tokens":2}"#,
                ),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_usage_http_request(&mut stream);
                assert!(request.starts_with(expected_path), "{request}");
                assert_eq!(
                    request
                        .to_ascii_lowercase()
                        .contains("authorization: bearer usage-token"),
                    expected_auth,
                    "{request}"
                );
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let record = serde_json::json!({
            "pid": std::process::id(),
            "endpoint": endpoint.to_string(),
            "protocol_version": 1
        });
        std::fs::write(
            dir.path().join("daemon.json"),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
        std::fs::write(dir.path().join("daemon.control"), "usage-token").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                dir.path().join("daemon.control"),
                std::fs::Permissions::from_mode(0o600),
            )
            .unwrap();
        }
        let output = usage_summary(dir.path(), Some("ses_usage")).unwrap();
        assert_eq!(output, "input=7 output=5 cached=2");
        assert!(!dir.path().join("state.sqlite").exists());
        server.join().unwrap();
    }

    fn read_usage_http_request(stream: &mut std::net::TcpStream) -> String {
        use std::io::Read;
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\r\n\r\n") {
            let mut byte = [0u8; 1];
            let read = stream.read(&mut byte).unwrap();
            assert!(
                read > 0,
                "peer closed before completing request headers: {:?}",
                String::from_utf8_lossy(&bytes)
            );
            bytes.push(byte[0]);
        }
        let headers = String::from_utf8_lossy(&bytes);
        let body_len = headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        let start = bytes.len();
        bytes.resize(start + body_len, 0);
        stream.read_exact(&mut bytes[start..]).unwrap();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn tui_backend_resolver_daemon_mode_fails_closed_without_creating_local_store() {
        let dir = tempfile::tempdir().unwrap();
        let error = match resolve_tui_backend(dir.path(), "daemon") {
            Ok(TuiBackend::Daemon(_)) => panic!("daemon backend unexpectedly connected"),
            Ok(TuiBackend::Local(_)) => panic!("daemon mode fell back to local Runtime"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("daemon is not running"));
        assert!(!dir.path().join("state.sqlite").exists());
    }

    #[test]
    fn tui_backend_option_parses_local_and_daemon_modes() {
        for (args, expected) in [
            (vec!["blora", "tui"], None),
            (vec!["blora", "tui", "--backend", "local"], Some("local")),
            (vec!["blora", "tui", "--backend", "daemon"], Some("daemon")),
        ] {
            assert!(matches!(
                Cli::try_parse_from(args).unwrap().command,
                Some(Commands::Tui { backend, .. }) if backend.as_deref() == expected
            ));
        }
        assert!(Cli::try_parse_from(["blora", "tui", "--backend", "remote"]).is_err());
    }

    #[test]
    fn daemon_backend_mode_requires_live_daemon_without_local_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let error = connect_required_daemon(dir.path()).unwrap_err();
        assert!(error.to_string().contains("daemon is not running"));
        assert!(!dir.path().join("state.sqlite").exists());
    }

    #[test]
    fn local_session_list_fails_closed_when_daemon_owns_home() {
        let dir = tempfile::tempdir().unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        std::fs::write(
            dir.path().join("daemon.json"),
            serde_json::to_vec(&serde_json::json!({
                "pid": std::process::id(),
                "endpoint": listener.local_addr().unwrap().to_string(),
                "protocol_version": 1
            }))
            .unwrap(),
        )
        .unwrap();
        for command in [
            SessionCommands::List,
            SessionCommands::Show {
                id: "ses_local".to_owned(),
            },
            SessionCommands::Replay {
                id: "ses_local".to_owned(),
            },
        ] {
            let error = local_session_command_error(dir.path(), &command).unwrap_err();
            assert!(error.to_string().contains("session daemon-list"));
        }
        assert!(!dir.path().join("state.sqlite").exists());
    }

    #[test]
    fn daemon_only_session_commands_fail_closed_without_local_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let error = connect_required_daemon(dir.path()).unwrap_err();
        assert!(error.to_string().contains("daemon is not running"));
        assert!(error.to_string().contains("will not open local Runtime"));
        assert!(!dir.path().join("state.sqlite").exists());
        assert!(matches!(
            Cli::try_parse_from(["blora", "session", "daemon-show", "ses_remote"])
                .unwrap()
                .command,
            Some(Commands::Session {
                command: SessionCommands::DaemonShow { ref id }
            }) if id == "ses_remote"
        ));
        assert!(matches!(
            Cli::try_parse_from(["blora", "session", "daemon-list"])
                .unwrap()
                .command,
            Some(Commands::Session {
                command: SessionCommands::DaemonList
            })
        ));
    }

    #[test]
    fn daemon_session_list_formatter_shows_typed_summary_fields_and_empty_title() {
        let sessions = vec![blora_tui::daemon_client::DaemonSessionSummary {
            id: "ses_list".to_owned(),
            title: None,
            workspace_path: "/workspace/project".to_owned(),
            mode: "code".to_owned(),
            status: "active".to_owned(),
            updated_at: "2026-11-26T01:00:00Z".to_owned(),
            last_sequence: 17,
            run_status: Some("waiting_input".to_owned()),
        }];
        let output = format_daemon_session_list(&sessions);
        assert_eq!(output, "ses_list  active  code  -  seq=17");
        assert!(!output.contains("waiting_input"));
    }

    #[test]
    fn daemon_session_snapshot_formatter_uses_only_safe_transcript_details() {
        let snapshot: blora_tui::daemon_client::SessionSnapshot = serde_json::from_value(
            serde_json::json!({
                "id":"ses_safe",
                "title":"safe snapshot",
                "workspace_path":"/workspace",
                "mode":"code",
                "status":"active",
                "last_sequence":2,
                "run_status":"succeeded",
                "transcript":[
                    {"kind":"assistant","text":"hello"},
                    {"kind":"tools","text":"read_file completed","details":{"type":"tools","calls":[{"name":"read_file","status":"completed"}]}}
                ]
            })
        ).unwrap();
        let output = format_daemon_session_snapshot(&snapshot);
        assert!(output.contains("ses_safe"));
        assert!(output.contains("assistant: hello"));
        assert!(output.contains("read_file (completed)"));
        assert!(!output.contains("arguments"));
        assert!(!output.contains("output"));
    }

    #[test]
    fn session_run_status_command_parses_session_and_request_ids() {
        let cli = Cli::try_parse_from([
            "blora",
            "session",
            "run-status",
            "--session",
            "ses_x",
            "--request",
            "req_1",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Some(Commands::Session {
                command: SessionCommands::RunStatus { ref session, ref request },
            }) if session == "ses_x" && request == "req_1"
        ));
    }

    #[test]
    fn run_status_query_reads_interrupted_ledger_without_mutating_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open(dir.path().join("state.sqlite")).unwrap();
        let runtime = Runtime::new(store);
        let workspace = dir.path().to_string_lossy().into_owned();
        let session_id = runtime
            .create_session(CreateSession {
                title: Some("recovery-check".to_owned()),
                workspace_path: workspace,
                mode: Mode::Code,
                parent_session_id: None,
            })
            .unwrap();
        runtime
            .reserve_run_request(&session_id, "req_interrupted", "private-prompt-hash")
            .unwrap();
        runtime
            .finish_run_request(&session_id, "req_interrupted", None, "interrupted")
            .unwrap();

        let record = runtime
            .get_run_request(&session_id, "req_interrupted")
            .unwrap()
            .unwrap();
        let output = format_run_request_status(&record);
        let stored_again = runtime
            .get_run_request(&session_id, "req_interrupted")
            .unwrap()
            .unwrap();

        assert!(output.contains("status: interrupted"));
        assert!(output.contains("side effects are unknown"));
        assert!(!output.contains("private-prompt-hash"));
        assert_eq!(stored_again.status, "interrupted");
        assert_eq!(stored_again.run_id, None);
    }

    #[test]
    fn interrupted_run_status_warns_without_printing_prompt_hash() {
        let record = blora_storage::RunRequestRecord {
            session_id: SessionId::parse("ses_x").unwrap(),
            request_id: "req_1".to_owned(),
            prompt_hash: "must-not-print-this-hash".to_owned(),
            run_id: None,
            status: "interrupted".to_owned(),
            accepted_at: chrono::DateTime::parse_from_rfc3339("2026-11-24T00:00:00Z")
                .unwrap()
                .to_utc(),
            updated_at: chrono::DateTime::parse_from_rfc3339("2026-11-24T00:01:00Z")
                .unwrap()
                .to_utc(),
        };
        let output = format_run_request_status(&record);
        assert!(output.contains("status: interrupted"));
        assert!(output.contains("external side effects are unknown"));
        assert!(output.contains("new request_id"));
        assert!(output.contains("Do not retry the interrupted request_id"));
        assert!(output.contains("run_id: unknown"));
        assert!(!output.contains(&record.prompt_hash));
    }

    #[test]
    fn daemon_run_status_renders_structured_interrupted_recovery_guidance() {
        let status = blora_tui::daemon_client::RunRequestStatus {
            session_id: "ses_x".to_owned(),
            request_id: "req_interrupted".to_owned(),
            run_id: None,
            status: "interrupted".to_owned(),
            recovery_replacement_request_id: None,
            recovery_guidance: Some(blora_tui::daemon_client::RecoveryGuidance {
                outcome: "unknown".to_owned(),
                automatic_replay: false,
                checks: vec![
                    "canonical event history".to_owned(),
                    "workspace changes".to_owned(),
                ],
                next_step: "only after explicit user review, start a new run with a new request_id"
                    .to_owned(),
                recorded_tools: Vec::new(),
            }),
        };
        let output = format_daemon_run_request_status(&status);
        assert!(output.contains("status: interrupted"));
        assert!(output.contains("outcome=unknown, automatic_replay=false"));
        assert!(output.contains("canonical event history; workspace changes"));
        assert!(output.contains("only after explicit user review"));
        assert!(!output.contains("exactly-once"));
    }

    #[test]
    fn permission_parser_accepts_canonical_names_and_legacy_aliases() {
        for (name, expected) in [
            ("default", PermissionMode::Ask),
            ("ask", PermissionMode::Ask),
            ("acceptEdits", PermissionMode::AutoEdit),
            ("auto-edit", PermissionMode::AutoEdit),
            ("plan", PermissionMode::Plan),
            ("bypassPermissions", PermissionMode::Yolo),
            ("yolo", PermissionMode::Yolo),
        ] {
            let cli =
                Cli::try_parse_from(["blora", "--permission", name, "--print", "hello"]).unwrap();
            assert_eq!(cli.permission, Some(expected));
        }
    }

    #[test]
    fn run_accepts_permission_mode() {
        let cli = Cli::try_parse_from([
            "blora",
            "run",
            "--session",
            "ses_x",
            "--permission",
            "auto-edit",
            "hi",
        ])
        .unwrap();
        match cli.command {
            Some(Commands::Run { permission, .. }) => {
                assert_eq!(permission, Some(PermissionMode::AutoEdit));
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(
            Cli::try_parse_from(["blora", "run", "--session", "s", "--permission", "x", "hi"])
                .is_err()
        );
    }

    #[test]
    fn health_verification_rejects_non_blora_or_unready_service() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 2048];
            let _ = stream.read(&mut request).unwrap();
            let body = r#"{"service":"other-service","protocol_version":1,"status":"ready"}"#;
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        });
        let error = verify_daemon_health(endpoint).unwrap_err();
        assert!(error.to_string().contains("not a ready Blora daemon"));
        server.join().unwrap();
    }

    #[test]
    fn daemon_background_start_flag_parses() {
        let cli = Cli::try_parse_from([
            "blora",
            "--home",
            "/tmp/blora-home",
            "daemon",
            "start",
            "--background",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Some(Commands::Daemon {
                command: DaemonCommands::Start {
                    background: true,
                    ..
                }
            })
        ));
    }

    #[test]
    fn bare_blora_has_no_subcommand() {
        let cli = Cli::try_parse_from(["blora"]).unwrap();
        assert!(cli.command.is_none());
    }

    #[test]
    fn sdk_gateway_cli_is_explicit_loopback_only_and_respects_home_lock() {
        let cli = Cli::try_parse_from([
            "blora",
            "--home",
            "/tmp/sdk-home",
            "gateway",
            "--sdk-only",
            "--workspace",
            "/tmp/sdk-workspace",
        ])
        .unwrap();
        assert_eq!(
            cli.home.as_deref(),
            Some(std::path::Path::new("/tmp/sdk-home"))
        );
        assert!(matches!(
            cli.command,
            Some(Commands::Gateway {
                sdk_only: true,
                bind: None,
                workspace: Some(_)
            })
        ));
        assert!(matches!(
            Cli::try_parse_from(["blora", "gateway"]).unwrap().command,
            Some(Commands::Gateway {
                sdk_only: false,
                ..
            })
        ));

        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let workspace = temp.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        assert!(
            serve_sdk_gateway(Some(&home), "0.0.0.0:0", Some(workspace.clone()))
                .unwrap_err()
                .to_string()
                .contains("loopback")
        );
        assert!(
            serve_sdk_gateway(None, "127.0.0.1:0", Some(workspace.clone()))
                .unwrap_err()
                .to_string()
                .contains("dedicated --home")
        );
        assert!(
            serve_sdk_gateway(Some(&home), "127.0.0.1:0", None)
                .unwrap_err()
                .to_string()
                .contains("isolated --workspace")
        );
        assert!(
            serve_sdk_gateway(Some(&home), "127.0.0.1:0", Some(temp.path().to_path_buf()))
                .unwrap_err()
                .to_string()
                .contains("non-overlapping")
        );
        let _owner = daemon::acquire_exclusive_home(&home).unwrap();
        assert!(
            serve_sdk_gateway(Some(&home), "127.0.0.1:0", Some(workspace))
                .unwrap_err()
                .to_string()
                .contains("owns this BLORA_HOME")
        );
    }

    #[test]
    fn web_subcommand_parses() {
        let cli = Cli::try_parse_from(["blora", "web", "--bind", "127.0.0.1:9000"]).unwrap();
        match cli.command {
            Some(Commands::Web { bind, .. }) => assert_eq!(bind, "127.0.0.1:9000"),
            other => panic!("expected web, got {other:?}"),
        }
    }

    #[test]
    fn single_user_web_rejects_non_loopback_bind() {
        let addr: SocketAddr = "0.0.0.0:8787".parse().unwrap();
        let err = check_web_bind(addr, false).unwrap_err();
        assert!(err.to_string().contains("loopback"), "{err}");

        for loopback in ["127.0.0.1:8787", "[::1]:8787"] {
            let addr: SocketAddr = loopback.parse().unwrap();
            assert!(check_web_bind(addr, false).is_ok(), "{loopback}");
        }
        // Gateway mode is allowed to listen on the network; it requires tokens.
        assert!(check_web_bind(addr, true).is_ok());
    }

    #[test]
    fn github_commands_parse() {
        let install = Cli::try_parse_from([
            "blora",
            "github",
            "install",
            "--provider",
            "openai",
            "--force",
        ])
        .unwrap();
        match install.command {
            Some(Commands::Github {
                command:
                    GithubCommands::Install {
                        force, provider, ..
                    },
            }) => {
                assert!(force);
                assert_eq!(provider.as_deref(), Some("openai"));
            }
            other => panic!("unexpected {other:?}"),
        }
        let run = Cli::try_parse_from([
            "blora",
            "github",
            "run",
            "--dry-run",
            "--event",
            "event.json",
        ])
        .unwrap();
        match run.command {
            Some(Commands::Github {
                command: GithubCommands::Run { dry_run, event, .. },
            }) => {
                assert!(dry_run);
                assert_eq!(event.unwrap(), PathBuf::from("event.json"));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn print_flag_parses_prompt_and_format() {
        let cli = Cli::try_parse_from([
            "blora",
            "-p",
            "fix the tests",
            "--output-format",
            "json",
            "--permission",
            "yolo",
            "--max-turns",
            "4",
        ])
        .unwrap();
        assert_eq!(cli.print.as_deref(), Some("fix the tests"));
        assert!(cli.command.is_none());
        assert_eq!(cli.output_format, "json");
        assert_eq!(cli.max_turns, Some(4));
        assert_eq!(cli.permission, Some(PermissionMode::Yolo));
    }

    #[test]
    fn web_flag_parses() {
        let cli = Cli::try_parse_from(["blora", "--web"]).unwrap();
        assert!(cli.web);
        assert!(cli.print.is_none());
        assert!(cli.command.is_none());
        assert_eq!(cli.bind, "127.0.0.1:8787");
    }

    #[test]
    fn web_flag_accepts_bind() {
        let cli = Cli::try_parse_from(["blora", "--web", "--bind", "127.0.0.1:9000"]).unwrap();
        assert!(cli.web);
        assert_eq!(cli.bind, "127.0.0.1:9000");
    }

    #[cfg(unix)]
    #[test]
    fn cli_cannot_open_second_runtime_while_daemon_lock_is_held() {
        let dir = tempfile::tempdir().unwrap();
        let address = "127.0.0.1:8787".parse().unwrap();
        let _owner = daemon::DaemonLock::acquire(dir.path(), address).unwrap();
        let error = match open_store(Some(dir.path())) {
            Ok(_) => panic!("ordinary CLI command opened a second Runtime"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("daemon owns this BLORA_HOME"));
    }

    #[test]
    fn global_home_before_subcommand_does_not_become_print_prompt() {
        let cli =
            Cli::try_parse_from(["blora", "--home", "/tmp/blora-home", "daemon", "start"]).unwrap();
        assert_eq!(cli.home, Some(PathBuf::from("/tmp/blora-home")));
        assert!(cli.print.is_none());
        assert!(matches!(
            cli.command,
            Some(Commands::Daemon {
                command: DaemonCommands::Start { .. }
            })
        ));
    }

    #[test]
    fn backup_command_parses() {
        let cli = Cli::try_parse_from(["blora", "backup", "/tmp/state.sqlite"]).unwrap();
        match cli.command {
            Some(Commands::Backup { path }) => {
                assert_eq!(path.unwrap(), PathBuf::from("/tmp/state.sqlite"));
            }
            other => panic!("expected backup, got {other:?}"),
        }
    }

    #[test]
    fn agent_resume_command_parses() {
        let cli = Cli::try_parse_from([
            "blora",
            "agent",
            "resume",
            "agt_x",
            "continue work",
            "--mock",
        ])
        .unwrap();
        match cli.command {
            Some(Commands::Agent {
                command:
                    AgentCommands::Resume {
                        id, prompt, mock, ..
                    },
            }) => {
                assert_eq!(id, "agt_x");
                assert_eq!(prompt, "continue work");
                assert!(mock);
            }
            other => panic!("expected agent resume, got {other:?}"),
        }
    }

    #[test]
    fn agent_cancel_command_parses() {
        let cli = Cli::try_parse_from(["blora", "agent", "cancel", "agt_x"]).unwrap();
        match cli.command {
            Some(Commands::Agent {
                command: AgentCommands::Cancel { id },
            }) => assert_eq!(id, "agt_x"),
            other => panic!("expected agent cancel, got {other:?}"),
        }
    }
}
