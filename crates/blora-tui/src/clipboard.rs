// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Clipboard access, image attachment storage, paste previews, and bounded conversion.

use std::io::Write;
use std::path::{Path, PathBuf};

use blora_content::AttachmentRef;
use blora_exec::{AttachmentStore, image_mime_for};
use blora_runtime::Runtime;
use blora_session::TranscriptItem;
use blora_types::SessionId;

/// Draft attachments bound to `[图片 #N]` tokens in the composer text.
#[derive(Default, Debug)]
pub(crate) struct DraftAttachments {
    next_index: usize,
    entries: Vec<(usize, AttachmentRef, PathBuf)>,
}

impl DraftAttachments {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn add_image(
        &mut self,
        workspace: &Path,
        session_id: Option<&str>,
        bytes: &[u8],
        name: Option<&str>,
    ) -> Result<(usize, AttachmentRef, PathBuf), String> {
        let mime = blora_exec::image_mime_for(Path::new(name.unwrap_or("paste.png")))
            .unwrap_or("image/png");
        let store = AttachmentStore::new(workspace);
        let reference = store
            .save_bytes(session_id.unwrap_or(""), "image", mime, name, bytes)
            .map_err(|error| error.to_string())?;
        let full_path = store
            .resolve(&reference.path)
            .map_err(|error| error.to_string())?;
        let index = self.next_index + 1;
        self.next_index = index;
        self.entries
            .push((index, reference.clone(), full_path.clone()));
        Ok((index, reference, full_path))
    }

    pub(crate) fn add_file(
        &mut self,
        workspace: &Path,
        session_id: Option<&str>,
        path: &Path,
    ) -> Result<(usize, AttachmentRef, PathBuf), String> {
        let canonical = std::fs::canonicalize(path).map_err(|error| error.to_string())?;
        let bytes = std::fs::read(&canonical).map_err(|error| error.to_string())?;
        let name = canonical
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("image.png");
        if crate::video::is_video_path(&canonical) {
            let mime = crate::video::video_mime_for_path(&canonical).unwrap_or("video/mp4");
            let store = AttachmentStore::new(workspace);
            let reference = store
                .save_bytes(session_id.unwrap_or(""), "video", mime, Some(name), &bytes)
                .map_err(|error| error.to_string())?;
            let full_path = store
                .resolve(&reference.path)
                .map_err(|error| error.to_string())?;
            let index = self.next_index + 1;
            self.next_index = index;
            self.entries
                .push((index, reference.clone(), full_path.clone()));
            return Ok((index, reference, full_path));
        }
        self.add_image(workspace, session_id, &bytes, Some(name))
    }

    /// Remove entries whose attachment token no longer appears in `input`.
    pub(crate) fn prune(&mut self, input: &str) {
        self.entries
            .retain(|(index, reference, _)| input.contains(&attachment_token(*index, reference)));
    }

    /// Collect attachments still referenced in `text`, in order of appearance.
    pub(crate) fn attachments_for_text(&self, text: &str) -> Vec<AttachmentRef> {
        let mut ordered: Vec<(usize, &AttachmentRef)> = Vec::new();
        for (index, reference, _) in &self.entries {
            let needle = attachment_token(*index, reference);
            if let Some(pos) = text.find(&needle) {
                ordered.push((pos, reference));
            }
        }
        ordered.sort_by_key(|(pos, _)| *pos);
        ordered
            .into_iter()
            .map(|(_, reference)| reference.clone())
            .collect()
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.next_index = 0;
    }

    pub(crate) fn preview_text(&self, index: usize) -> Option<String> {
        let (_, reference, path) = self.entries.iter().find(|(id, _, _)| *id == index)?;
        let max_cols = crate::terminal_image::preview_cols();
        let max_rows = crate::terminal_image::preview_rows();
        let is_video = reference.kind == "video" || crate::video::is_video_path(path);
        let rendered = if is_video {
            crate::video::render_preview_poster(path, max_cols, max_rows)
        } else {
            crate::terminal_image::render_preview_image(path, max_cols, max_rows)
        };
        if let Some(rendered) = rendered {
            let mut out = String::from(if is_video {
                "视频预览：\n"
            } else {
                "剪贴板图片预览：\n"
            });
            for line in rendered.lines_as_ansi() {
                out.push_str(&line);
                out.push('\n');
            }
            return Some(out);
        }
        Some(if is_video {
            format!("视频：{}", path.display())
        } else {
            format!("剪贴板图片：{}", path.display())
        })
    }

    pub(crate) fn entry_path(&self, index: usize) -> Option<PathBuf> {
        self.entries
            .iter()
            .find(|(id, _, _)| *id == index)
            .map(|(_, _, path)| path.clone())
    }

    pub(crate) fn image_attachments(&self) -> Vec<crate::view::ImageAttachment> {
        self.entries
            .iter()
            .map(|(index, reference, path)| {
                let label = reference
                    .name
                    .clone()
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| {
                        path.file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_else(|| path.display().to_string())
                    });
                let is_video = reference.kind == "video" || crate::video::is_video_path(path);
                let token = if is_video {
                    format!("[视频 #{index}]")
                } else {
                    format!("[图片 #{index}]")
                };
                crate::view::ImageAttachment {
                    index: *index,
                    token,
                    target: if is_video {
                        crate::view::ImageTarget::video(path.clone(), label)
                    } else {
                        crate::view::ImageTarget::image(path.clone(), label)
                    },
                }
            })
            .collect()
    }
}

fn attachment_token(index: usize, reference: &AttachmentRef) -> String {
    if reference.kind == "video" || crate::video::is_video_path(Path::new(&reference.path)) {
        format!("[视频 #{index}]")
    } else {
        format!("[图片 #{index}]")
    }
}

pub(crate) fn paste_clipboard_with_attachments(
    input: &mut String,
    preview: &mut Option<String>,
    workspace: &Path,
    session_id: Option<&str>,
    draft: &mut DraftAttachments,
) {
    if let Some(bytes) = read_clipboard_image_bytes() {
        attach_image_bytes(input, preview, workspace, session_id, draft, &bytes, None);
    } else if let Some(text) = read_clipboard_text() {
        insert_pasted_text_with_attachments(input, preview, &text, workspace, session_id, draft);
    } else {
        *preview = Some("无法读取剪贴板，请使用终端的 Ctrl+Shift+V 粘贴。".to_owned());
    }
}

fn attach_image_bytes(
    input: &mut String,
    preview: &mut Option<String>,
    workspace: &Path,
    session_id: Option<&str>,
    draft: &mut DraftAttachments,
    bytes: &[u8],
    name: Option<&str>,
) {
    match draft.add_image(workspace, session_id, bytes, name) {
        Ok((index, reference, path)) => {
            if !input.is_empty() && !input.ends_with(char::is_whitespace) {
                input.push(' ');
            }
            input.push_str(&format!("[图片 #{index}]"));
            let size = reference.width.zip(reference.height).map_or_else(
                || format_bytes(bytes.len()),
                |(w, h)| format!("{} · {w}x{h}", format_bytes(bytes.len())),
            );
            let header = format!("剪贴板图片（{size}）");
            let body = draft
                .preview_text(index)
                .unwrap_or_else(|| path.display().to_string());
            *preview = Some(format!("{header}\n{body}"));
            draft.prune(input);
        }
        Err(error) => {
            *preview = Some(format!("无法保存剪贴板图片：{error}"));
        }
    }
}

pub(crate) fn insert_pasted_text_with_attachments(
    input: &mut String,
    preview: &mut Option<String>,
    text: &str,
    workspace: &Path,
    session_id: Option<&str>,
    draft: &mut DraftAttachments,
) {
    let paths = parse_image_paths(text);
    if !paths.is_empty() {
        let mut attached = 0usize;
        for path in &paths {
            if let Ok((index, reference, _)) = draft.add_file(workspace, session_id, path) {
                if !input.is_empty() && !input.ends_with(char::is_whitespace) {
                    input.push(' ');
                }
                input.push_str(&attachment_token(index, &reference));
                attached += 1;
            }
        }
        if attached > 0 {
            let first = draft.entry_path(draft.entries.last().map_or(1, |(id, _, _)| *id));
            *preview = first
                .map(|path| format!("已附加 {attached} 个媒体文件，第一项：\n{}", path.display()));
            draft.prune(input);
            return;
        }
    }

    if let Some(text_clipboard) =
        clipboard_image_fallback(text, input, preview, workspace, session_id, draft)
    {
        *preview = Some(text_clipboard);
        return;
    }

    const LARGE_PASTE_BYTES: usize = 512;
    if text.len() < LARGE_PASTE_BYTES {
        input.push_str(text);
        draft.prune(input);
        *preview = None;
        return;
    }
    let size = format_bytes(text.len());
    let first_lines = text.lines().take(6).collect::<Vec<_>>().join("\n");
    input.push_str(&format!("[粘贴 {size} 内容]"));
    *preview = Some(format!(
        "剪贴板内容（预览）：\n{}",
        truncate_preview(&first_lines, 480)
    ));
}

fn clipboard_image_fallback(
    text: &str,
    input: &mut String,
    preview: &mut Option<String>,
    workspace: &Path,
    session_id: Option<&str>,
    draft: &mut DraftAttachments,
) -> Option<String> {
    if text.trim().is_empty()
        && let Some(bytes) = read_clipboard_image_bytes()
    {
        attach_image_bytes(input, preview, workspace, session_id, draft, &bytes, None);
        return preview.clone();
    }
    None
}

/// Parse pasted file paths that point to existing local image files.
pub(crate) fn parse_image_paths(text: &str) -> Vec<PathBuf> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return Vec::new();
    }
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .or_else(|| {
            trimmed
                .strip_prefix('\'')
                .and_then(|value| value.strip_suffix('\''))
        })
        .unwrap_or(trimmed);
    let candidates: Vec<&str> = if unquoted.lines().count() > 1 {
        unquoted
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect()
    } else {
        unquoted.split_whitespace().collect()
    };
    let mut paths = Vec::new();
    for candidate in candidates {
        let path = Path::new(candidate);
        if (image_mime_for(path).is_some() || crate::video::is_video_path(path)) && path.is_file() {
            paths.push(path.to_path_buf());
        } else {
            paths.clear();
            break;
        }
    }
    paths
}

fn read_clipboard_image_bytes() -> Option<Vec<u8>> {
    for (program, args) in [
        ("wl-paste", vec!["--no-newline", "--type", "image/png"]),
        (
            "xclip",
            vec!["-selection", "clipboard", "-t", "image/png", "-o"],
        ),
    ] {
        let output = std::process::Command::new(program)
            .args(&args)
            .output()
            .ok()?;
        if output.status.success()
            && !output.stdout.is_empty()
            && output.stdout.starts_with(&[0x89, b'P', b'N', b'G'])
        {
            return Some(output.stdout);
        }
    }
    None
}

fn format_bytes(bytes: usize) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes}B")
    }
}

fn truncate_preview(text: &str, max_bytes: usize) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if out.len() + ch.len_utf8() > max_bytes {
            break;
        }
        out.push(ch);
    }
    if out.len() < text.len() {
        out.push_str("…");
    }
    out
}

pub(crate) fn clip_text(text: &str, max_lines: usize) -> String {
    let mut lines: Vec<&str> = text.lines().collect();
    if lines.len() > max_lines {
        lines.truncate(max_lines);
        lines.push("…");
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::{DraftAttachments, clip_text, parse_image_paths};
    use std::io::Cursor;

    #[test]
    fn clipping_preserves_short_text_and_marks_truncated_lines() {
        assert_eq!(clip_text("one\ntwo", 2), "one\ntwo");
        assert_eq!(clip_text("one\ntwo\nthree", 2), "one\ntwo\n…");
        assert_eq!(clip_text("one\ntwo", 0), "…");
    }

    #[test]
    fn image_paths_are_recognized_only_for_real_images() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("cat.png");
        let mut bytes = Vec::new();
        image::DynamicImage::new_rgba8(2, 2)
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        std::fs::write(&png, &bytes).unwrap();
        let txt = dir.path().join("note.txt");
        std::fs::write(&txt, "hello").unwrap();

        assert_eq!(parse_image_paths(png.to_str().unwrap()), vec![png.clone()]);
        assert!(parse_image_paths(txt.to_str().unwrap()).is_empty());
        assert!(parse_image_paths("not a path.png").is_empty());
    }

    #[test]
    fn draft_attachments_prune_and_collect_by_token() {
        let dir = tempfile::tempdir().unwrap();
        let mut draft = DraftAttachments::new();
        let (first, _, _) = draft
            .add_image(dir.path(), Some("s1"), b"fake-png-bytes", Some("a.png"))
            .unwrap();
        let (second, _, _) = draft
            .add_image(dir.path(), Some("s1"), b"fake-png-bytes-2", Some("b.png"))
            .unwrap();
        let input = format!("看第二张 [图片 #{second}] 再看第一张 [图片 #{first}]");
        assert_eq!(draft.attachments_for_text(&input).len(), 2);
        assert_eq!(
            draft.attachments_for_text(&input)[0].name.as_deref(),
            Some("b.png")
        );
        draft.prune(&format!("[图片 #{first}]"));
        assert_eq!(draft.attachments_for_text(&input).len(), 1);
        assert_eq!(
            draft.attachments_for_text(&input)[0].name.as_deref(),
            Some("a.png")
        );
    }
}

pub(crate) fn read_clipboard_text() -> Option<String> {
    #[cfg(windows)]
    if let Some(text) = clipboard_output(
        "powershell.exe",
        &["-NoProfile", "-Command", "Get-Clipboard -Raw"],
    ) {
        return Some(text);
    }
    for (program, args) in [
        ("wl-paste", vec!["--no-newline"]),
        ("xclip", vec!["-selection", "clipboard", "-o"]),
        ("xsel", vec!["--clipboard", "--output"]),
        ("pbpaste", Vec::new()),
    ] {
        if let Some(text) = clipboard_output(program, &args) {
            return Some(text);
        }
    }
    None
}

fn clipboard_output(program: &str, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new(program)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    (!text.is_empty()).then_some(text)
}

pub(crate) fn copy_text_to_clipboard(text: &str) -> String {
    if write_clipboard(text) {
        return format!("copied {} chars", text.chars().count());
    }
    format!("no clipboard tool; selected {} chars", text.chars().count())
}

pub(crate) fn copy_last_assistant(runtime: &Runtime, session_id: &SessionId) -> String {
    let text = runtime
        .show_session(session_id)
        .ok()
        .and_then(|projection| {
            projection.transcript.into_iter().rev().find_map(|item| {
                if let TranscriptItem::Assistant { text, .. } = item {
                    Some(text)
                } else {
                    None
                }
            })
        });
    match text {
        Some(text) => copy_text_to_clipboard(&text),
        None => "no assistant reply yet".to_owned(),
    }
}

fn write_clipboard(text: &str) -> bool {
    for (program, args) in [
        ("wl-copy", Vec::new()),
        ("xclip", vec!["-selection", "clipboard"]),
        ("xsel", vec!["--clipboard", "--input"]),
        ("pbcopy", Vec::new()),
    ] {
        let mut child = match std::process::Command::new(program)
            .args(&args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(_) => continue,
        };
        if let Some(mut stdin) = child.stdin.take()
            && stdin.write_all(text.as_bytes()).is_ok()
        {
            drop(stdin);
            if child.wait().is_ok_and(|status| status.success()) {
                return true;
            }
        }
    }
    false
}
