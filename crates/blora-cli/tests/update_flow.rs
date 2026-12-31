// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

// The mock release archive contains a POSIX shell script, so the update
// flow can only be exercised on Unix hosts.
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::thread;

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    h.update(bytes);
    format!("{:x}", h.finalize())
}

fn start_mock_github() -> String {
    let os = if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(windows) {
        "windows"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        "x86_64"
    };
    let ext = if cfg!(windows) { "zip" } else { "tar.gz" };
    let asset = format!("blora-99.0.0-{os}-{arch}.{ext}");

    // Tar.gz containing a shell script that reports 99.0.0 on --version.
    let script = b"#!/bin/sh\necho blora 99.0.0\n";
    let mut tar_buf = Vec::new();
    {
        use flate2::Compression;
        use flate2::write::GzEncoder;
        let enc = GzEncoder::new(&mut tar_buf, Compression::default());
        let mut builder = tar::Builder::new(enc);
        let mut header = tar::Header::new_gnu();
        header.set_size(script.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        builder
            .append_data(&mut header, "blora", &script[..])
            .unwrap();
        builder.finish().unwrap();
    }
    let sums = format!("{}  {}\n", sha256_hex(&tar_buf), asset).into_bytes();
    let releases = serde_json::json!([{
        "tag_name": "v99.0.0",
        "prerelease": false,
        "draft": false,
        "html_url": "https://github.com/BloretCrew/Blora-Agent/releases/tag/v99.0.0",
        "body": "CLI test release"
    }])
    .to_string()
    .into_bytes();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = [0u8; 4096];
            let Ok(n) = stream.read(&mut buf) else {
                continue;
            };
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let path = req
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("");
            let body: &[u8] = if path.starts_with("/repos/") {
                &releases
            } else if path.ends_with("/SHA256SUMS.txt") {
                &sums
            } else if path.contains("99.0.0") {
                &tar_buf
            } else {
                b""
            };
            let code = if body.is_empty() {
                "404 Not Found"
            } else {
                "200 OK"
            };
            let header = format!(
                "HTTP/1.1 {code}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(body);
        }
    });
    base
}

fn run_cli(
    home: &std::path::Path,
    extra_env: &[(&str, &str)],
    args: &[&str],
) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_blora"));
    cmd.arg("--home").arg(home).args(args);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().expect("run blora binary")
}

#[test]
fn update_cli_config_status_and_offline_now_stage_binary() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let base = start_mock_github();

    let download_base = format!("{base}/releases/download");
    let envs: Vec<(&str, &str)> = vec![
        ("BLORA_INSTALLER", "npm"),
        ("BLORA_NPM_WRAPPER", "2"),
        ("BLORA_UPDATE_REPO", "Mock/Blora"),
        ("BLORA_UPDATE_API_BASE", base.as_str()),
        ("BLORA_UPDATE_DOWNLOAD_BASE", download_base.as_str()),
    ];

    let status = run_cli(&home, &envs, &["update", "status", "--json"]);
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(value["config"]["mode"], "staged");
    assert_eq!(value["config"]["channel"], "stable");

    let cfg = run_cli(
        &home,
        &envs,
        &["update", "config", "--mode", "notify", "--channel", "beta"],
    );
    assert!(
        cfg.status.success(),
        "{}",
        String::from_utf8_lossy(&cfg.stderr)
    );
    let cfg_val: serde_json::Value = serde_json::from_slice(&cfg.stdout).unwrap();
    assert_eq!(cfg_val["mode"], "notify");
    assert_eq!(cfg_val["channel"], "beta");

    let check = run_cli(&home, &envs, &["update", "check"]);
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );
    assert!(String::from_utf8_lossy(&check.stdout).contains("99.0.0"));

    // Now without daemon running switches active.json pointer locally (no daemon restart).
    let now = run_cli(&home, &envs, &["update", "now", "--yes"]);
    assert!(
        now.status.success(),
        "{}",
        String::from_utf8_lossy(&now.stderr)
    );
    let pointer = std::fs::read_to_string(home.join("updates/active.json")).unwrap();
    assert!(pointer.contains("99.0.0"), "{pointer}");
}
