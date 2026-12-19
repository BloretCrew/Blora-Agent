// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Shared Unix PTY session core used by connector and local terminal APIs.

use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(crate) const MAX_INPUT: usize = 16 * 1024;
pub(crate) const MAX_PENDING: usize = 64 * 1024;
pub(crate) const IDLE: Duration = Duration::from_secs(15 * 60);
pub(crate) const LIFETIME: Duration = Duration::from_secs(4 * 3600);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TerminalError {
    Invalid,
    Unavailable,
    Busy,
}

pub(crate) struct Pump {
    pub(crate) output: Vec<u8>,
    pub(crate) exit: Option<u32>,
}

pub(crate) struct PtyTerminal {
    master: Box<dyn MasterPty + Send>,
    reader: Box<dyn Read + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
    pending: VecDeque<u8>,
    status: Option<u32>,
    opened: Instant,
    last_activity: Instant,
}

pub(crate) fn shell(workspace: &Path) -> CommandBuilder {
    let mut cmd = CommandBuilder::new("/bin/sh");
    cmd.arg("-i");
    cmd.env_clear();
    // portable-pty falls back to HOME if cwd disappears. Never use the daemon home.
    cmd.cwd(workspace);
    cmd.env("HOME", workspace);
    cmd.env("SHELL", "/bin/sh");
    cmd.env("PATH", "/usr/bin:/bin");
    cmd.env("TERM", "xterm-256color");
    cmd.env("LANG", "C.UTF-8");
    cmd.env("HISTFILE", "/dev/null");
    cmd
}

impl PtyTerminal {
    pub(crate) fn spawn(workspace: PathBuf, cols: u16, rows: u16) -> Result<Self, TerminalError> {
        if !workspace.is_absolute() || !workspace.is_dir() || workspace.to_str().is_none() {
            return Err(TerminalError::Unavailable);
        }
        let pair = native_pty_system()
            .openpty(PtySize {
                rows,
                cols,
                ..Default::default()
            })
            .map_err(|_| TerminalError::Unavailable)?;
        let master = pair.master;
        // Unix master clones share file status flags. Neither a silent shell nor a
        // blocked stdin can stall the socket heartbeat, shutdown or other sessions.
        let fd = master.as_raw_fd().ok_or(TerminalError::Unavailable)?;
        let flags = fcntl(fd, FcntlArg::F_GETFL).map_err(|_| TerminalError::Unavailable)?;
        fcntl(
            fd,
            FcntlArg::F_SETFL(OFlag::from_bits_retain(flags) | OFlag::O_NONBLOCK),
        )
        .map_err(|_| TerminalError::Unavailable)?;
        let reader = master
            .try_clone_reader()
            .map_err(|_| TerminalError::Unavailable)?;
        let writer = master
            .take_writer()
            .map_err(|_| TerminalError::Unavailable)?;
        let child = pair
            .slave
            .spawn_command(shell(&workspace))
            .map_err(|_| TerminalError::Unavailable)?;
        let opened = Instant::now();
        Ok(Self {
            master,
            reader,
            writer,
            child,
            pending: VecDeque::new(),
            status: None,
            opened,
            last_activity: opened,
        })
    }

    pub(crate) fn expired(&self) -> bool {
        self.last_activity.elapsed() >= IDLE || self.opened.elapsed() >= LIFETIME
    }

    pub(crate) fn exit_status(&self) -> Option<u32> {
        self.status
    }

    pub(crate) fn touch(&mut self) {
        self.last_activity = Instant::now();
    }

    #[cfg(test)]
    pub(crate) fn expire_for_test(&mut self) {
        self.last_activity -= IDLE;
    }

    #[cfg(test)]
    pub(crate) fn child_pid(&self) -> Option<u32> {
        self.child.process_id()
    }

    pub(crate) fn queue_input(&mut self, data: &str) -> Result<(), TerminalError> {
        if data.is_empty() || data.len() > MAX_INPUT {
            return Err(TerminalError::Invalid);
        }
        if self.pending.len() + data.len() > MAX_PENDING {
            return Err(TerminalError::Busy);
        }
        self.pending.extend(data.as_bytes());
        self.touch();
        Ok(())
    }

    pub(crate) fn resize(&mut self, cols: u16, rows: u16) -> Result<(), TerminalError> {
        if !(1..=500).contains(&cols) || !(1..=500).contains(&rows) {
            return Err(TerminalError::Invalid);
        }
        self.master
            .resize(PtySize {
                rows,
                cols,
                ..Default::default()
            })
            .map_err(|_| TerminalError::Unavailable)?;
        self.touch();
        Ok(())
    }

    pub(crate) fn stop(&mut self) {
        if self.status.is_some() {
            return;
        }
        // portable-pty creates a new session. The foreground job can be in a
        // different process group from its interactive shell.
        if let Some(group) = self.master.process_group_leader().filter(|&g| g > 1) {
            let _ = killpg(Pid::from_raw(group), Signal::SIGKILL);
        }
        let _ = self.child.kill();
        self.status = Some(self.child.wait().map_or(1, |s| s.exit_code()));
    }

    pub(crate) fn pump(&mut self) -> Pump {
        if self.status.is_none() {
            match self.child.try_wait() {
                Ok(Some(s)) => self.status = Some(s.exit_code()),
                Err(_) => self.stop(),
                Ok(None) if !self.pending.is_empty() => {
                    match self.writer.write(self.pending.as_slices().0) {
                        Ok(0) => self.stop(),
                        Ok(n) => {
                            self.pending.drain(..n);
                        }
                        Err(e) => {
                            if e.kind() != ErrorKind::WouldBlock
                                && e.kind() != ErrorKind::Interrupted
                            {
                                self.stop();
                            }
                        }
                    }
                }
                Ok(None) => (),
            }
        }
        // Leave excess output in the kernel PTY buffer for backpressure. Bound
        // even the final drain in case a background job keeps the slave open.
        let mut output = Vec::new();
        let mut buf = [0; 8192];
        for _ in 0..8 {
            match self.reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => output.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => {
                    self.stop();
                    break;
                }
            }
        }
        Pump {
            output,
            exit: self.status,
        }
    }
}

impl Drop for PtyTerminal {
    fn drop(&mut self) {
        if self.status.is_none() {
            self.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_environment_is_allowlisted() {
        let cmd = shell(Path::new("/tmp"));
        let mut names: Vec<_> = cmd.iter_full_env_as_str().map(|(k, _)| k).collect();
        names.sort_unstable();
        assert_eq!(names, ["HISTFILE", "HOME", "LANG", "PATH", "SHELL", "TERM"]);
    }

    #[test]
    fn terminal_timeout_and_disconnect_reap_the_shell() {
        use nix::errno::Errno;
        use nix::sys::wait::{WaitPidFlag, waitpid};
        let dir = tempfile::tempdir().unwrap();
        for timeout in [true, false] {
            let mut terminal = PtyTerminal::spawn(dir.path().to_owned(), 80, 24).unwrap();
            let pid = Pid::from_raw(terminal.child.process_id().unwrap() as i32);
            if timeout {
                terminal.expire_for_test();
                assert!(terminal.expired());
                terminal.stop();
                assert!(terminal.exit_status().is_some());
            }
            drop(terminal);
            assert_eq!(waitpid(pid, Some(WaitPidFlag::WNOHANG)), Err(Errno::ECHILD));
        }
    }
}
