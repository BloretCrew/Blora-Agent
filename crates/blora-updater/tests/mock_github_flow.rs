// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use blora_types::update::{UpdateChannel, UpdateMode, UpdatePhase};
use blora_updater::{Updater, UpdaterOptions};

fn make_script_archive(dir: &Path, version: &str) -> (Vec<u8>, String) {
    use flate2::Compression;
    use flate2::write::GzEncoder;
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"blora {version}\"; exit 0; fi\nsleep 60\n"
    );
    let mut buf = Vec::new();
    {
        let enc = GzEncoder::new(&mut buf, Compression::default());
        let mut builder = tar::Builder::new(enc);
        let mut header = tar::Header::new_gnu();
        header.set_size(script.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        builder
            .append_data(&mut header, "blora", script.as_bytes())
            .unwrap();
        builder.finish().unwrap();
    }
    // digest computed by caller
    (buf, script)
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    h.update(bytes);
    format!("{:x}", h.finalize())
}

fn test_options(home: &Path, api_base: &str, download_base: &str, version: &str) -> UpdaterOptions {
    UpdaterOptions {
        home: home.to_path_buf(),
        current_version: version.to_owned(),
        repo: "Mock/Blora".to_owned(),
        api_base: api_base.to_owned(),
        download_base: Some(download_base.to_owned()),
        exe_path: home.join("fake-blora"),
        env_installer: None,
        env_npm_package_dir: None,
        env_npm_wrapper: None,
        env_install_root: None,
        disable_auto_update: false,
        offline: false,
        channel_override: None,
        disable_staged_env: false,
        check_cache_ttl_secs: 3600,
    }
}

#[test]
fn end_to_end_stage_and_verify_against_mock_github() {
    let (archive_v2, _) = make_script_archive(Path::new("/tmp"), "28.0.0");
    let (archive_beta, _) = make_script_archive(Path::new("/tmp"), "28.1.0-beta.1");
    // Normalize for platform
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
    let asset_stable = format!("blora-28.0.0-{os}-{arch}.{ext}");
    let asset_beta = format!("blora-28.1.0-beta.1-{os}-{arch}.{ext}");

    let sums = format!(
        "{}  {}\n{}  {}\n",
        sha256_hex(&archive_v2),
        asset_stable,
        sha256_hex(&archive_beta),
        asset_beta
    );

    let releases_json = serde_json::json!([
        {
            "tag_name": "v28.1.0-beta.1",
            "prerelease": true,
            "draft": false,
            "html_url": "https://github.com/Mock/Blora/releases/tag/v28.1.0-beta.1",
            "body": "beta notes"
        },
        {
            "tag_name": "v28.0.0",
            "prerelease": false,
            "draft": false,
            "html_url": "https://github.com/Mock/Blora/releases/tag/v28.0.0",
            "body": "stable notes"
        },
        {
            "tag_name": "v29.0.0",
            "prerelease": false,
            "draft": true,
            "html_url": "https://github.com/Mock/Blora/releases/tag/v29.0.0",
            "body": "draft"
        }
    ])
    .to_string()
    .into_bytes();

    // Build asset URLs dynamically from archive version by matching asset filename prefix.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let a_stable = archive_v2.clone();
    let a_beta = archive_beta.clone();
    let sums_bytes = sums.clone().into_bytes();
    let rel_body = releases_json.clone();
    let etag_hits = Arc::new(AtomicUsize::new(0));
    let etag_hits_clone = etag_hits.clone();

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
            let mut status = "200 OK";
            let mut extra = String::new();
            let body: Vec<u8> = if path.starts_with("/repos/Mock/Blora/releases") {
                if req.contains("If-None-Match:") {
                    status = "304 Not Modified";
                    extra.push_str("ETag: \"abc\"\r\n");
                    etag_hits_clone.fetch_add(1, Ordering::SeqCst);
                    Vec::new()
                } else {
                    extra.push_str("ETag: \"abc\"\r\n");
                    rel_body.clone()
                }
            } else if path.ends_with("/SHA256SUMS.txt") {
                sums_bytes.clone()
            } else if path.contains("28.0.0") {
                a_stable.clone()
            } else if path.contains("28.1.0-beta.1") {
                a_beta.clone()
            } else {
                status = "404 Not Found";
                Vec::new()
            };
            let header = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&body);
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let mut opts = test_options(&home, &base, &format!("{base}/releases/download"), "27.0.0");
    opts.exe_path = home.join("fake-standalone-blora");
    opts.env_installer = Some("npm".to_owned());
    opts.env_npm_wrapper = Some("2".to_owned());
    opts.env_npm_package_dir = Some(home.join("node_modules/@bloret-crew/blora-agent"));
    std::fs::write(&opts.exe_path, b"#!/bin/sh\necho blora 27.0.0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&opts.exe_path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let updater = Updater::new(opts.clone());

    // 1. Stable default ignores prerelease & draft -> 28.0.0.
    let stable = updater.check(None, true).unwrap().unwrap();
    assert_eq!(stable.version, "28.0.0");

    // 2. Beta channel picks 28.1.0-beta.1.
    let beta = updater
        .check(Some(UpdateChannel::Beta), true)
        .unwrap()
        .unwrap();
    assert_eq!(beta.version, "28.1.0-beta.1");

    // 3. Cache hit on second non-forced check does not issue HTTP request for /repos.
    let before = etag_hits.load(Ordering::SeqCst);
    let cached = updater
        .check(Some(UpdateChannel::Beta), false)
        .unwrap()
        .unwrap();
    assert_eq!(cached.version, "28.1.0-beta.1");
    assert_eq!(etag_hits.load(Ordering::SeqCst), before);

    // 4. Force check uses ETag -> 304.
    updater
        .check(Some(UpdateChannel::Beta), true)
        .unwrap()
        .unwrap();
    assert!(etag_hits.load(Ordering::SeqCst) > before);

    // 5. Stage stable archive -> verified SHA-256 + smoke test + staged binary exists.
    let staged = updater
        .stage(Some("28.0.0"), UpdateChannel::Stable)
        .unwrap();
    assert!(
        staged
            .join("bin")
            .join(if cfg!(windows) { "blora.exe" } else { "blora" })
            .is_file()
    );
    let rt = updater.load_runtime();
    assert_eq!(rt.staged_version.as_deref(), Some("28.0.0"));
    assert_eq!(rt.phase, Some(UpdatePhase::Staged));

    // 6. Mode Notify does NOT auto-download or auto-apply.
    updater
        .update_config(
            Some(UpdateMode::Notify),
            Some(UpdateChannel::Beta),
            None,
            None,
        )
        .unwrap();
    let summary = updater.background_tick();
    assert!(summary.starts_with("notify:"), "{summary}");
}
