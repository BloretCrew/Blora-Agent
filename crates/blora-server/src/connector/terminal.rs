// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Unix PTYs owned exclusively by one authenticated connector socket.

use super::rpc::is_safe_id;
use crate::AppState;
use crate::terminal_core::{PtyTerminal, TerminalError};
use crate::workbench;
use base64::{Engine, engine::general_purpose::STANDARD};
use blora_types::SessionId;
use portable_pty::PtySize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use uuid::Uuid;

const MAX_TERMINALS: usize = 4;
const MAX_INPUT: usize = 16 * 1024;
type Failure = (&'static str, String);

fn invalid() -> Failure {
    ("invalid_request", "Invalid terminal parameters".into())
}
fn unavailable() -> Failure {
    ("terminal_unavailable", "Terminal unavailable".into())
}
fn core_failure(error: TerminalError) -> Failure {
    match error {
        TerminalError::Invalid => invalid(),
        TerminalError::Unavailable => unavailable(),
        TerminalError::Busy => ("terminal_busy", "Input queue full".into()),
    }
}
fn size(params: &Value) -> Result<PtySize, Failure> {
    let dimension = |key: &str| {
        params[key]
            .as_u64()
            .filter(|v| (1..=500).contains(v))
            .map(|v| v as u16)
            .ok_or_else(invalid)
    };
    Ok(PtySize {
        cols: dimension("cols")?,
        rows: dimension("rows")?,
        ..Default::default()
    })
}

#[derive(Default)]
pub(super) struct Terminals(HashMap<String, Terminal>);

impl Terminals {
    pub(super) fn request(
        &mut self,
        app: &AppState,
        method: &str,
        params: &Value,
    ) -> Result<Value, Failure> {
        let fields = match method {
            "terminal.open" => 3,
            "terminal.input" => 3,
            "terminal.resize" => 4,
            "terminal.close" => 2,
            _ => return Err(invalid()),
        };
        if params.as_object().map(|obj| obj.len()) != Some(fields) {
            return Err(invalid());
        }
        let id = |key: &str| {
            params[key]
                .as_str()
                .filter(|v| is_safe_id(v))
                .ok_or_else(invalid)
        };
        let session = id("sessionId")?;
        let sid = SessionId::parse(session).map_err(|_| invalid())?;
        let workspace = workbench::session_workspace(app, &sid)
            .map_err(|_| ("session_not_found", "Session not found".into()))?;
        if method == "terminal.open" {
            let dimensions = size(params)?;
            if self.0.len() >= MAX_TERMINALS {
                return Err(("terminal_limit", "Terminal limit reached".into()));
            }
            let terminal_id = format!("pty_{}", Uuid::new_v4().simple());
            let terminal = Terminal::spawn(session, workspace, dimensions)?;
            tracing::info!(session, terminal_id, "connector terminal opened");
            self.0.insert(terminal_id.clone(), terminal);
            return Ok(json!({"terminalId":terminal_id}));
        }
        let terminal_id = id("terminalId")?;
        let term = self
            .0
            .get_mut(terminal_id)
            .filter(|t| {
                t.session == session
                    && t.workspace == workspace
                    && t.core.exit_status().is_none()
                    && !t.core.expired()
            })
            .ok_or_else(|| ("terminal_not_found", "Terminal not found".into()))?;
        match method {
            "terminal.input" => {
                let data = params["data"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= MAX_INPUT)
                    .ok_or_else(invalid)?;
                if term.core.queue_input(data).is_err() {
                    return Err(("terminal_busy", "Input queue full".into()));
                }
                term.core.touch();
            }
            "terminal.resize" => {
                let dimensions = size(params)?;
                term.core
                    .resize(dimensions.cols, dimensions.rows)
                    .map_err(core_failure)?;
            }
            "terminal.close" => term.core.stop(),
            _ => unreachable!(),
        }
        Ok(json!({"ok":true}))
    }

    pub(super) fn poll(&mut self) -> Vec<Value> {
        let mut events = Vec::new();
        self.0.retain(|id, term| {
            if term.core.expired() {
                term.core.stop();
            }
            let pump = term.core.pump();
            if !pump.output.is_empty() {
                events.push(json!({"type":"event","event":"terminal.output","payload":{"sessionId":term.session,"terminalId":id,"data":STANDARD.encode(&pump.output)}}));
            }
            if let Some(exit_code) = pump.exit {
                tracing::info!(session = %term.session, terminal_id = %id, exit_code, "connector terminal exited");
                events.push(json!({"type":"event","event":"terminal.exit","payload":{"sessionId":term.session,"terminalId":id,"exitCode":exit_code}}));
                return false;
            }
            true
        });
        events
    }
}

struct Terminal {
    session: String,
    workspace: PathBuf,
    core: PtyTerminal,
}

impl Terminal {
    fn spawn(session: &str, workspace: PathBuf, size: PtySize) -> Result<Self, Failure> {
        let core =
            PtyTerminal::spawn(workspace.clone(), size.cols, size.rows).map_err(core_failure)?;
        Ok(Self {
            session: session.to_owned(),
            workspace,
            core,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_environment_is_allowlisted() {
        let cmd = crate::terminal_core::shell(std::path::Path::new("/tmp"));
        let mut names: Vec<_> = cmd.iter_full_env_as_str().map(|(k, _)| k).collect();
        names.sort_unstable();
        assert_eq!(names, ["HISTFILE", "HOME", "LANG", "PATH", "SHELL", "TERM"]);
    }

    #[test]
    fn terminal_timeout_and_disconnect_reap_the_shell() {
        use nix::errno::Errno;
        use nix::sys::wait::{WaitPidFlag, waitpid};
        use nix::unistd::Pid;
        let dir = tempfile::tempdir().unwrap();
        for timeout in [true, false] {
            let mut terminals = Terminals::default();
            let term =
                Terminal::spawn("session", dir.path().to_owned(), PtySize::default()).unwrap();
            let pid = Pid::from_raw(term.core.child_pid().unwrap() as i32);
            if timeout {
                terminals.0.insert("test".into(), term);
                if let Some(terminal) = terminals.0.get_mut("test") {
                    terminal.core.expire_for_test();
                }
                let events = terminals.poll();
                assert_eq!(events.last().unwrap()["event"], "terminal.exit");
                assert!(terminals.0.is_empty());
            } else {
                drop(term);
            }
            assert_eq!(waitpid(pid, Some(WaitPidFlag::WNOHANG)), Err(Errno::ECHILD));
        }
    }
}
