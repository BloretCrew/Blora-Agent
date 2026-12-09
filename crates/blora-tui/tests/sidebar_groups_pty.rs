// SPDX-License-Identifier: GPL-3.0-or-later
#![cfg(unix)]
//! Real-CLI PTY regression for the grouped sidebar: collapse a bucket, pin a
//! session from the slash command, and cycle the view mode. Uses
//! `portable_pty`, so it needs no tmux:
//! `cargo test -p blora-tui --test sidebar_groups_pty -- --ignored`.
use portable_pty::{CommandBuilder, PtySize};
use std::{
    io::{Read, Write},
    sync::mpsc,
    time::{Duration, Instant},
};

fn drain(parser: &mut vt100::Parser, output: &mpsc::Receiver<Vec<u8>>, duration: Duration) {
    let until = Instant::now() + duration;
    while let Some(left) = until.checked_duration_since(Instant::now()) {
        match output.recv_timeout(left) {
            Ok(bytes) => parser.process(&bytes),
            Err(_) => break,
        }
    }
}

fn wait(parser: &mut vt100::Parser, output: &mpsc::Receiver<Vec<u8>>, text: &str) {
    let until = Instant::now() + Duration::from_secs(8);
    loop {
        drain(parser, output, Duration::from_millis(80));
        if parser.screen().contents().contains(text) {
            return;
        }
        assert!(
            Instant::now() < until,
            "missing {text:?}:\n{}",
            parser.screen().contents()
        );
    }
}

fn send(
    parser: &mut vt100::Parser,
    output: &mpsc::Receiver<Vec<u8>>,
    input: &mut dyn Write,
    bytes: &[u8],
) {
    input.write_all(bytes).unwrap();
    input.flush().unwrap();
    drain(parser, output, Duration::from_millis(350));
}

#[test]
#[ignore = "requires cargo build -p blora-cli; runs the actual CLI in a PTY"]
fn grouped_sidebar_pins_and_cycles_view() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let home = root.path().join("home");
    let binary = std::env::current_exe()
        .unwrap()
        .parent()
        .and_then(std::path::Path::parent)
        .unwrap()
        .join("blora");
    let env: [(&str, std::ffi::OsString); 5] = [
        ("BLORA_HOME", home.clone().into()),
        ("BLORA_PROVIDER", "mock".into()),
        ("BLORA_LOCALE", "zh-CN".into()),
        ("BLORA_TRANSLATION_BASE_URL", "http://127.0.0.1:1".into()),
        ("TERM", "xterm-256color".into()),
    ];
    for title in ["alpha", "beta", "gamma"] {
        let mut command = std::process::Command::new(&binary);
        command
            .arg("session")
            .arg("create")
            .arg("--workspace")
            .arg(&project)
            .arg("--title")
            .arg(title);
        for (key, value) in &env {
            command.env(key, value);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "seed {title} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let pair = portable_pty::native_pty_system()
        .openpty(PtySize {
            rows: 40,
            cols: 140,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut command = CommandBuilder::new(&binary);
    command.arg("--workspace");
    command.arg(&project);
    for (key, value) in &env {
        command.env(key, value);
    }
    struct Cleanup(Box<dyn portable_pty::Child + Send + Sync>);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let _child = Cleanup(pair.slave.spawn_command(command).unwrap());
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().unwrap();
    let mut input = pair.master.take_writer().unwrap();
    let (tx, output) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = [0; 65536];
        while let Ok(n) = reader.read(&mut buffer) {
            if n == 0 || tx.send(buffer[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut parser = vt100::Parser::new(40, 140, 0);

    send(&mut parser, &output, &mut input, b"\x1b");
    wait(&mut parser, &output, "最近会话 (3)");
    let text = |parser: &vt100::Parser| parser.screen().contents();
    assert!(text(&parser).contains("gamma"), "{}", text(&parser));

    // Pin the active session through the slash command.
    send(&mut parser, &output, &mut input, b"/pin\r");
    wait(&mut parser, &output, "置顶 (");
    let pinned_screen = text(&parser);
    assert!(pinned_screen.contains('★'), "{pinned_screen}");
    wait(&mut parser, &output, "最近会话 (2)");

    // Collapse the pinned bucket by clicking its header chevron.
    let header = {
        let screen = parser.screen();
        let (rows, cols) = screen.size();
        (0..rows)
            .find(|row| {
                screen
                    .contents_between(*row, 0, *row, cols)
                    .contains("置顶 (")
            })
            .expect("pinned header missing")
    };
    send(
        &mut parser,
        &output,
        &mut input,
        format!("\x1b[<0;2;{}M\x1b[<0;2;{}m", header + 1, header + 1).as_bytes(),
    );
    wait(&mut parser, &output, "▸ 置顶");

    // Cycle the view: status → projects → tabs → status.
    send(&mut parser, &output, &mut input, b"/sidebar projects\r");
    wait(&mut parser, &output, "侧边栏视图：projects");
    send(&mut parser, &output, &mut input, b"/sidebar tabs\r");
    wait(&mut parser, &output, "全部");
    send(&mut parser, &output, &mut input, b"/sidebar status\r");
    wait(&mut parser, &output, "最近会话 (");
}
