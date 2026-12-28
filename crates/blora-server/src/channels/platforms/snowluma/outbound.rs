// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Outbound rich text/media parsing and workspace-bounded media loading for SnowLuma.

use std::io::Read;
use std::path::Path;

pub(crate) const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
pub(crate) const MAX_MEDIA_BYTES: usize = 30 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OutPart {
    Text(String),
    At(String),
    AtAll,
    Image { alt: String, src: String },
    Record { name: String, src: String },
    Video { name: String, src: String },
    File { name: String, src: String },
}

fn parse_md_link(input: &str) -> Option<(String, String, usize)> {
    let bytes = input.as_bytes();
    if bytes.first() != Some(&b'[') {
        return None;
    }
    let close_bracket = input[1..].find(']')? + 1;
    if bytes.get(close_bracket + 1) != Some(&b'(') {
        return None;
    }
    let after = &input[close_bracket + 2..];
    let close_paren = after.find(')')?;
    let target = after[..close_paren].trim();
    if target.is_empty() || target.contains('\n') {
        return None;
    }
    let label = input[1..close_bracket].trim().to_owned();
    let consumed = close_bracket + 2 + close_paren + 1;
    Some((label, target.to_owned(), consumed))
}

fn media_kind_for_path(src: &str) -> &'static str {
    let lower = src
        .split(['?', '#'])
        .next()
        .unwrap_or(src)
        .to_ascii_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or("");
    match ext {
        "mp3" | "wav" | "amr" | "silk" | "ogg" | "m4a" | "aac" | "flac" => "record",
        "mp4" | "mov" | "mkv" | "webm" | "avi" | "m4v" => "video",
        _ => "file",
    }
}

fn parse_mention_tag(tail: &str) -> Option<(String, bool, usize)> {
    let after = if let Some(rest) = tail.strip_prefix("<@!") {
        (rest, 3usize)
    } else if let Some(rest) = tail.strip_prefix("<@") {
        (rest, 2usize)
    } else {
        return None;
    };
    let (inner, prefix_len) = after;
    let end = inner.find('>')?;
    let id = inner[..end].trim();
    let consumed = prefix_len + end + 1;
    if id == "all" {
        Some(("all".to_owned(), true, consumed))
    } else if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) {
        Some((id.to_owned(), false, consumed))
    } else {
        Some((id.to_owned(), false, consumed))
    }
}

/// Parse Markdown images/links and `<@id>` mentions into outbound parts.
pub(crate) fn parse_rich_parts(text: &str, allow_at_all: bool) -> Vec<OutPart> {
    let mut parts = Vec::new();
    let mut buf = String::new();
    let mut i = 0usize;
    while i < text.len() {
        let rest = &text[i..];
        if rest.starts_with("![")
            && let Some((alt, src, consumed)) = parse_md_link(&rest[1..])
        {
            if !buf.is_empty() {
                parts.push(OutPart::Text(std::mem::take(&mut buf)));
            }
            parts.push(OutPart::Image { alt, src });
            i += 1 + consumed;
            continue;
        }
        if rest.starts_with('[')
            && let Some((label, target, consumed)) = parse_md_link(rest)
        {
            if target.starts_with("http://")
                || target.starts_with("https://")
                || target.starts_with("mailto:")
            {
                buf.push_str(&rest[..consumed]);
            } else {
                if !buf.is_empty() {
                    parts.push(OutPart::Text(std::mem::take(&mut buf)));
                }
                match media_kind_for_path(&target) {
                    "record" => parts.push(OutPart::Record {
                        name: label,
                        src: target,
                    }),
                    "video" => parts.push(OutPart::Video {
                        name: label,
                        src: target,
                    }),
                    _ => parts.push(OutPart::File {
                        name: label,
                        src: target,
                    }),
                }
            }
            i += consumed;
            continue;
        }
        if rest.starts_with("<@")
            && let Some((id, is_all, consumed)) = parse_mention_tag(rest)
        {
            if id == "all" || is_all {
                if allow_at_all {
                    if !buf.is_empty() {
                        parts.push(OutPart::Text(std::mem::take(&mut buf)));
                    }
                    parts.push(OutPart::AtAll);
                }
            } else if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) {
                if !buf.is_empty() {
                    parts.push(OutPart::Text(std::mem::take(&mut buf)));
                }
                parts.push(OutPart::At(id));
            } else {
                buf.push_str(&rest[..consumed]);
            }
            i += consumed;
            continue;
        }
        let ch = rest.chars().next().unwrap();
        buf.push(ch);
        i += ch.len_utf8();
    }
    if !buf.is_empty() {
        parts.push(OutPart::Text(buf));
    }
    parts
}

pub(crate) fn resolve_local_media(
    workspace: Option<&Path>,
    src: &str,
    max_bytes: usize,
) -> Result<(Vec<u8>, String), String> {
    let workspace = workspace.ok_or_else(|| "当前会话未配置工作区，无法读取本地文件".to_owned())?;
    let ws = workspace
        .canonicalize()
        .map_err(|e| format!("工作区不可用: {e}"))?;
    let raw = Path::new(src.trim());
    let candidate = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        ws.join(raw)
    };
    let canonical = candidate
        .canonicalize()
        .map_err(|e| format!("文件不存在或无法读取: {e}"))?;
    if !canonical.starts_with(&ws) {
        return Err("路径超出当前会话工作区范围".to_owned());
    }
    let meta = std::fs::metadata(&canonical).map_err(|e| format!("无法读取文件信息: {e}"))?;
    if !meta.is_file() {
        return Err("目标不是普通文件".to_owned());
    }
    if meta.len() as usize > max_bytes {
        return Err(format!("文件过大（上限 {} MB）", max_bytes / 1024 / 1024));
    }
    let bytes = std::fs::read(&canonical).map_err(|e| format!("读取文件失败: {e}"))?;
    let name = canonical
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("file")
        .to_owned();
    Ok((bytes, name))
}

#[allow(dead_code)]
pub(crate) fn download_media(url: &str, max_bytes: usize) -> Result<(Vec<u8>, String), String> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("仅支持 http/https 远程 URL".to_owned());
    }
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(15))
        .redirects(2)
        .build();
    let resp = agent
        .get(url)
        .call()
        .map_err(|e| format!("下载失败: {e}"))?;
    let name = url::Url::parse(url)
        .ok()
        .and_then(|u| u.path_segments().and_then(|s| s.last().map(str::to_owned)))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "download".to_owned());
    let mut bytes = Vec::new();
    resp.into_reader()
        .take((max_bytes + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("读取远程内容失败: {e}"))?;
    if bytes.len() > max_bytes {
        return Err(format!(
            "远程文件过大（上限 {} MB）",
            max_bytes / 1024 / 1024
        ));
    }
    Ok((bytes, name))
}

#[allow(dead_code)]
pub(crate) fn resolve_media(
    workspace: Option<&Path>,
    src: &str,
    max_bytes: usize,
) -> Result<(Vec<u8>, String), String> {
    if src.starts_with("http://") || src.starts_with("https://") {
        download_media(src, max_bytes)
    } else {
        resolve_local_media(workspace, src, max_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rich_parts_mentions_and_media_kinds() {
        let parts = parse_rich_parts(
            "看 ![图](img.png) 和 [报告](docs/a.pdf) [语音](a.mp3) [视频](b.mp4) 以及 [链接](https://example.com) <@12345> <@all>",
            true,
        );
        assert!(parts.contains(&OutPart::Image {
            alt: "图".into(),
            src: "img.png".into()
        }));
        assert!(parts.contains(&OutPart::File {
            name: "报告".into(),
            src: "docs/a.pdf".into()
        }));
        assert!(parts.contains(&OutPart::Record {
            name: "语音".into(),
            src: "a.mp3".into()
        }));
        assert!(parts.contains(&OutPart::Video {
            name: "视频".into(),
            src: "b.mp4".into()
        }));
        assert!(parts.contains(&OutPart::At("12345".into())));
        assert!(parts.contains(&OutPart::AtAll));
        assert!(
            parts.iter().any(
                |p| matches!(p, OutPart::Text(t) if t.contains("[链接](https://example.com)"))
            )
        );

        let no_all = parse_rich_parts("hi <@all>", false);
        assert!(!no_all.contains(&OutPart::AtAll));
    }

    #[test]
    fn resolves_workspace_media_and_rejects_escape() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a.png"), b"png").unwrap();
        let (bytes, name) =
            resolve_local_media(Some(tmp.path()), "a.png", 1024).expect("read media");
        assert_eq!(bytes, b"png");
        assert_eq!(name, "a.png");
        assert!(resolve_local_media(Some(tmp.path()), "../a.png", 1024).is_err());
    }
}
