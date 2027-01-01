// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Download inbound IM media into the workspace attachment store so agents can
//! actually read attached images, files, audio, and video instead of only
//! seeing an expiring remote URL in the message text.

use std::io::Read;
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::Path;
use std::time::Duration;

use blora_content::AttachmentRef;
use blora_exec::AttachmentStore;

use super::adapter::InboundAttachment;

/// Session-id component used for attachment paths; `AttachmentStore` only
/// accepts ASCII alphanumeric, `_`, and `-`.
pub(crate) const INBOUND_ATTACHMENT_DIR: &str = "im";
const MAX_INBOUND_ATTACHMENTS: usize = 6;
const MAX_INBOUND_MEDIA_BYTES: usize = 20 * 1024 * 1024;

/// Download every remote attachment in `attachments` and store it in
/// `workspace/.blora/attachments/im/...`. Each successfully stored item gets
/// its `local` reference filled in; failures leave `local` as `None` so the
/// original URL/text remains usable.
pub(crate) fn hydrate_inbound_attachments(workspace: &Path, attachments: &mut [InboundAttachment]) {
    let store = AttachmentStore::new(workspace);
    let snapshot: Vec<InboundAttachment> = attachments
        .iter()
        .take(MAX_INBOUND_ATTACHMENTS)
        .cloned()
        .collect();
    let results: Vec<Option<AttachmentRef>> = std::thread::scope(|scope| {
        let handles: Vec<_> = snapshot
            .iter()
            .map(|attachment| {
                let attachment = attachment.clone();
                let store = store.clone();
                scope.spawn(move || download_one(&store, &attachment))
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().ok().flatten())
            .collect()
    });
    for (attachment, local) in attachments.iter_mut().zip(results) {
        if attachment.local.is_none() {
            attachment.local = local;
        }
    }
}

fn download_one(
    store: &AttachmentStore<'_>,
    attachment: &InboundAttachment,
) -> Option<AttachmentRef> {
    if attachment.local.is_some() {
        return None;
    }
    let url = attachment
        .url
        .as_deref()
        .map(str::trim)
        .filter(|url| url.starts_with("http://") || url.starts_with("https://"))?;
    let (bytes, response_mime) = match fetch_remote(url, MAX_INBOUND_MEDIA_BYTES) {
        Ok(result) => result,
        Err(err) => {
            tracing::warn!(
                kind = %attachment.kind,
                name = attachment.name.as_deref().unwrap_or(""),
                error = %err,
                "IM 入站媒体下载失败，保留原始 URL"
            );
            return None;
        }
    };
    let mime = resolve_mime(attachment, response_mime.as_deref(), &bytes);
    let name = resolve_name(attachment, &mime);
    let kind = resolve_kind(attachment, &mime);
    match store.save_bytes(INBOUND_ATTACHMENT_DIR, kind, &mime, name.as_deref(), &bytes) {
        Ok(reference) => Some(reference),
        Err(err) => {
            tracing::warn!(
                kind = %attachment.kind,
                name = name.as_deref().unwrap_or(""),
                error = %err,
                "IM 入站媒体保存失败"
            );
            None
        }
    }
}

fn fetch_remote(url: &str, max_bytes: usize) -> Result<(Vec<u8>, Option<String>), String> {
    let mut last_err = String::new();
    for attempt in 0..2 {
        match fetch_remote_once(url, max_bytes) {
            Ok(result) => return Ok(result),
            Err(err) => {
                last_err = err;
                if attempt == 0 {
                    std::thread::sleep(Duration::from_millis(150));
                }
            }
        }
    }
    Err(last_err)
}

fn resolve_prefer_ipv4(netloc: &str) -> std::io::Result<Vec<SocketAddr>> {
    let addrs: Vec<SocketAddr> = netloc.to_socket_addrs()?.collect();
    Ok(prefer_ipv4(addrs))
}

fn prefer_ipv4(addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let mut ipv4 = Vec::new();
    let mut other = Vec::new();
    for addr in addrs {
        if addr.is_ipv4() {
            ipv4.push(addr);
        } else {
            other.push(addr);
        }
    }
    if ipv4.is_empty() { other } else { ipv4 }
}

fn fetch_remote_once(url: &str, max_bytes: usize) -> Result<(Vec<u8>, Option<String>), String> {
    let agent = ureq::AgentBuilder::new()
        .resolver(resolve_prefer_ipv4)
        .timeout_connect(Duration::from_secs(6))
        .timeout(Duration::from_secs(15))
        .redirects(3)
        .build();
    let resp = agent
        .get(url)
        .set("User-Agent", "Mozilla/5.0 (Blora Agent)")
        .call()
        .map_err(|err| format!("下载失败: {err}"))?;
    let content_type = resp.header("content-type").map(str::to_owned);
    let mut bytes = Vec::new();
    resp.into_reader()
        .take((max_bytes + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|err| format!("读取远程内容失败: {err}"))?;
    if bytes.len() > max_bytes {
        return Err(format!(
            "远程文件过大（上限 {} MB）",
            max_bytes / 1024 / 1024
        ));
    }
    if bytes.is_empty() {
        return Err("远程内容为空".to_owned());
    }
    Ok((bytes, content_type))
}

fn resolve_kind(attachment: &InboundAttachment, mime: &str) -> &'static str {
    let declared = attachment.kind.trim().to_ascii_lowercase();
    if matches!(declared.as_str(), "image" | "file" | "audio" | "video") {
        return match declared.as_str() {
            "image" => "image",
            "audio" => "audio",
            "video" => "video",
            _ => "file",
        };
    }
    kind_from_mime(mime)
}

fn resolve_mime(
    attachment: &InboundAttachment,
    response_mime: Option<&str>,
    bytes: &[u8],
) -> String {
    if let Some(mime) = attachment
        .mime
        .as_deref()
        .map(normalize_mime)
        .filter(|mime| mime.contains('/'))
    {
        return mime;
    }
    if let Some(mime) = response_mime
        .map(normalize_mime)
        .filter(|mime| mime.contains('/'))
    {
        return mime;
    }
    if let Some(mime) = attachment
        .name
        .as_deref()
        .and_then(|name| mime_from_name(name))
    {
        return mime.to_owned();
    }
    if let Some(mime) = sniff_image_mime(bytes) {
        return mime.to_owned();
    }
    match attachment.kind.trim().to_ascii_lowercase().as_str() {
        "image" => "image/png",
        "audio" => "audio/mpeg",
        "video" => "video/mp4",
        _ => "application/octet-stream",
    }
    .to_owned()
}

fn normalize_mime(raw: &str) -> String {
    raw.split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

fn resolve_name(attachment: &InboundAttachment, mime: &str) -> Option<String> {
    let mut name = attachment
        .name
        .as_deref()
        .and_then(clean_file_name)
        .filter(|name| !name.is_empty());
    let has_extension = name
        .as_deref()
        .and_then(|name| Path::new(name).extension())
        .is_some();
    if !has_extension && let Some(extension) = extension_for_mime(mime) {
        let base = name.unwrap_or_else(|| default_name_for_kind(&attachment.kind).to_owned());
        name = Some(format!("{base}.{extension}"));
    }
    name
}

fn clean_file_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let base = Path::new(trimmed)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(trimmed);
    let cleaned: String = base
        .chars()
        .filter(|ch| !ch.is_control() && *ch != '/' && *ch != '\\')
        .take(120)
        .collect();
    let cleaned = cleaned.trim().trim_matches('.').to_owned();
    (!cleaned.is_empty()).then_some(cleaned)
}

fn default_name_for_kind(kind: &str) -> &'static str {
    match kind.trim().to_ascii_lowercase().as_str() {
        "image" => "image",
        "audio" => "audio",
        "video" => "video",
        _ => "file",
    }
}

fn kind_from_mime(mime: &str) -> &'static str {
    if mime.starts_with("image/") {
        "image"
    } else if mime.starts_with("audio/") {
        "audio"
    } else if mime.starts_with("video/") {
        "video"
    } else {
        "file"
    }
}

pub(crate) fn kind_label(kind: &str) -> &'static str {
    match kind.trim().to_ascii_lowercase().as_str() {
        "image" => "图片",
        "audio" => "语音",
        "video" => "视频",
        _ => "文件",
    }
}

fn mime_from_name(name: &str) -> Option<&'static str> {
    let extension = Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())?
        .to_ascii_lowercase();
    match extension.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        "svg" => Some("image/svg+xml"),
        "mp3" => Some("audio/mpeg"),
        "wav" => Some("audio/wav"),
        "ogg" => Some("audio/ogg"),
        "silk" => Some("audio/silk"),
        "m4a" => Some("audio/mp4"),
        "mp4" => Some("video/mp4"),
        "mov" => Some("video/quicktime"),
        "webm" => Some("video/webm"),
        "pdf" => Some("application/pdf"),
        "txt" => Some("text/plain"),
        "json" => Some("application/json"),
        "zip" => Some("application/zip"),
        _ => None,
    }
}

fn sniff_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

fn extension_for_mime(mime: &str) -> Option<&'static str> {
    match normalize_mime(mime).as_str() {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        "image/bmp" => Some("bmp"),
        "image/svg+xml" => Some("svg"),
        "audio/mpeg" => Some("mp3"),
        "audio/wav" | "audio/x-wav" => Some("wav"),
        "audio/ogg" => Some("ogg"),
        "audio/silk" => Some("silk"),
        "audio/mp4" => Some("m4a"),
        "video/mp4" => Some("mp4"),
        "video/quicktime" => Some("mov"),
        "video/webm" => Some("webm"),
        "application/pdf" => Some("pdf"),
        "text/plain" => Some("txt"),
        "application/json" => Some("json"),
        "application/zip" => Some("zip"),
        _ => None,
    }
}

/// Parse the JSON stored in `GroupMessageRecord.attachments` into local refs.
pub(crate) fn parse_local_attachments(raw: &str) -> Vec<AttachmentRef> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "[]" {
        return Vec::new();
    }
    serde_json::from_str::<Vec<AttachmentRef>>(trimmed).unwrap_or_default()
}

/// Render stored attachment refs as a compact timeline suffix value.
pub(crate) fn format_attachments_summary(refs: &[AttachmentRef]) -> String {
    refs.iter()
        .map(|attachment| {
            let name = attachment
                .name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or(&attachment.path);
            format!(
                "{} {} -> {}",
                kind_label(&attachment.kind),
                name,
                attachment.path
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn spawn_media_server(body: Vec<u8>, content_type: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(4) {
                let Ok(mut stream) = stream else {
                    continue;
                };
                let mut request = [0u8; 2048];
                let _ = stream.read(&mut request);
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        });
        format!("http://{addr}/download?fileid=1")
    }

    #[test]
    fn hydrates_remote_attachment_into_workspace_store() {
        let png = b"\x89PNG\r\n\x1a\nfake-png-data".to_vec();
        let url = spawn_media_server(png.clone(), "image/png");
        let dir = tempfile::tempdir().unwrap();
        let mut attachments = vec![InboundAttachment {
            kind: "image".to_owned(),
            url: Some(url),
            name: None,
            mime: Some("image/png".to_owned()),
            size: None,
            local: None,
        }];
        hydrate_inbound_attachments(dir.path(), &mut attachments);
        let local = attachments[0].local.as_ref().expect("stored locally");
        assert_eq!(local.kind, "image");
        assert_eq!(local.mime, "image/png");
        assert_eq!(local.name.as_deref(), Some("image.png"));
        assert_eq!(local.bytes, png.len() as u64);
        assert!(local.path.starts_with(".blora/attachments/im/"));
        let stored = AttachmentStore::new(dir.path()).load(local).unwrap();
        assert_eq!(stored, png);
    }

    #[test]
    fn cleans_names_and_infers_mime_and_extension() {
        assert_eq!(
            clean_file_name("../../etc/passwd"),
            Some("passwd".to_owned())
        );
        assert_eq!(
            resolve_kind(&InboundAttachment::default(), "image/png"),
            "image"
        );
        let att = InboundAttachment {
            kind: "file".to_owned(),
            name: Some("报告".to_owned()),
            ..InboundAttachment::default()
        };
        assert_eq!(
            resolve_name(&att, "application/pdf").as_deref(),
            Some("报告.pdf")
        );
        let image = InboundAttachment {
            kind: "image".to_owned(),
            name: None,
            ..InboundAttachment::default()
        };
        assert_eq!(
            resolve_name(&image, "image/png").as_deref(),
            Some("image.png")
        );
    }

    #[test]
    fn prefers_ipv4_addresses_when_both_families_resolve() {
        use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
        let v6 = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 443);
        let v4 = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 443);
        let ordered = prefer_ipv4(vec![v6, v4]);
        assert_eq!(ordered.len(), 1);
        assert!(ordered[0].is_ipv4());
        let only_v6 = prefer_ipv4(vec![v6]);
        assert_eq!(only_v6, vec![v6]);
    }

    #[test]
    fn parses_and_formats_local_attachment_json() {
        let reference = AttachmentRef {
            id: "att_abc".to_owned(),
            kind: "image".to_owned(),
            mime: "image/png".to_owned(),
            name: Some("cat.png".to_owned()),
            path: ".blora/attachments/im/abc.png".to_owned(),
            sha256: "abc".to_owned(),
            bytes: 3,
            width: Some(1),
            height: Some(1),
        };
        let raw = serde_json::to_string(&vec![reference.clone()]).unwrap();
        let parsed = parse_local_attachments(&raw);
        assert_eq!(parsed, vec![reference]);
        assert_eq!(
            format_attachments_summary(&parsed),
            "图片 cat.png -> .blora/attachments/im/abc.png"
        );
        assert!(parse_local_attachments("[]").is_empty());
        assert!(parse_local_attachments("not-json").is_empty());
    }
}
