// SPDX-License-Identifier: GPL-3.0-or-later
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use std::{path::Path, sync::OnceLock};
use syntect::{
    easy::HighlightLines,
    highlighting::{FontStyle, ThemeSet},
    parsing::{SyntaxReference, SyntaxSet},
    util::LinesWithEndings,
};

fn syntaxes() -> &'static SyntaxSet {
    static SYNTAXES: OnceLock<SyntaxSet> = OnceLock::new();
    SYNTAXES.get_or_init(SyntaxSet::load_defaults_newlines)
}
fn syntax(path: &Path, text: &str) -> &'static SyntaxReference {
    let set = syntaxes();
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| set.find_syntax_by_extension(name))
        .or_else(|| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .and_then(|ext| set.find_syntax_by_extension(ext))
        })
        .or_else(|| {
            text.lines()
                .next()
                .and_then(|line| set.find_syntax_by_first_line(line))
        })
        .unwrap_or_else(|| set.find_syntax_plain_text())
}
pub(super) fn language(path: &Path, text: &str) -> &'static str {
    &syntax(path, text).name
}

#[cfg(test)]
pub(super) fn lines(path: &Path, text: &str, dark: bool) -> Vec<Line<'static>> {
    lines_window(path, text, dark, 0, usize::MAX)
}

pub(super) fn invalidate(path: &Path) {
    if let Some(cache) = HIGHLIGHT_CACHE.get() {
        cache
            .lock()
            .unwrap()
            .retain(|(cached_path, _, _)| cached_path != path);
    }
}

type HighlightCache =
    std::sync::Mutex<Vec<(std::path::PathBuf, bool, std::sync::Arc<Vec<Line<'static>>>)>>;

static HIGHLIGHT_CACHE: OnceLock<HighlightCache> = OnceLock::new();

/// Highlight only the requested viewport. Large files are rendered as plain text;
/// smaller files use syntect to preserve syntax colors.
pub(super) fn lines_window(
    path: &Path,
    text: &str,
    dark: bool,
    start: usize,
    count: usize,
) -> Vec<Line<'static>> {
    if count == 0 {
        return Vec::new();
    }
    // Reuse one highlighted document per path/theme. Call `invalidate` after edits;
    // this avoids both repeated tokenization and full-buffer equality checks on redraw.
    let cache = HIGHLIGHT_CACHE.get_or_init(|| std::sync::Mutex::new(Vec::new()));
    let path_key = path.to_path_buf();
    if text.len() < 64 * 1024 {
        let cached = cache
            .lock()
            .unwrap()
            .iter()
            .find(|(cached_path, cached_dark, _)| cached_path == &path_key && *cached_dark == dark)
            .map(|(_, _, lines)| lines.clone());
        if let Some(lines) = cached {
            return lines.iter().skip(start).take(count).cloned().collect();
        }
        let lines = std::sync::Arc::new(lines_window_uncached(path, text, dark, 0, usize::MAX));
        let result = lines.iter().skip(start).take(count).cloned().collect();
        let mut cache = cache.lock().unwrap();
        cache.clear();
        cache.push((path_key, dark, lines));
        return result;
    }
    lines_window_uncached(path, text, dark, start, count)
}

fn lines_window_uncached(
    path: &Path,
    text: &str,
    dark: bool,
    start: usize,
    count: usize,
) -> Vec<Line<'static>> {
    if count == 0 {
        return Vec::new();
    }
    // Above this threshold, avoid synchronous full-prefix tokenization on every
    // frame. This UI currently owns at most 64 KiB of file content.
    if text.len() >= 64 * 1024 {
        let mut output: Vec<Line<'static>> = text
            .split_inclusive('\n')
            .skip(start)
            .take(count)
            .map(|line| {
                Line::from(Span::raw(
                    line.trim_end_matches(['\r', '\n']).replace('\t', "    "),
                ))
            })
            .collect();
        let final_empty_row = text.is_empty() || text.ends_with('\n');
        let final_row = text.bytes().filter(|byte| *byte == b'\n').count();
        if final_empty_row && start + output.len() == final_row && output.len() < count {
            output.push(Line::default());
        }
        return output;
    }
    static THEMES: OnceLock<ThemeSet> = OnceLock::new();
    let themes = THEMES.get_or_init(ThemeSet::load_defaults);
    let theme = &themes.themes[if dark {
        "base16-ocean.dark"
    } else {
        "InspiredGitHub"
    }];
    let mut highlighter = HighlightLines::new(syntax(path, text), theme);
    let mut output = Vec::new();
    for (index, line) in LinesWithEndings::from(text).enumerate() {
        // Reconstruct multiline syntax state before the requested viewport.
        if index < start {
            let _ = highlighter.highlight_line(line, syntaxes());
            continue;
        }
        if index >= start.saturating_add(count) {
            break;
        }
        let spans = match highlighter.highlight_line(line, syntaxes()) {
            Ok(ranges) => ranges
                .into_iter()
                .map(|(highlight, text)| {
                    let mut style = Style::default().fg(Color::Rgb(
                        highlight.foreground.r,
                        highlight.foreground.g,
                        highlight.foreground.b,
                    ));
                    if highlight.font_style.contains(FontStyle::BOLD) {
                        style = style.add_modifier(Modifier::BOLD);
                    }
                    if highlight.font_style.contains(FontStyle::ITALIC) {
                        style = style.add_modifier(Modifier::ITALIC);
                    }
                    if highlight.font_style.contains(FontStyle::UNDERLINE) {
                        style = style.add_modifier(Modifier::UNDERLINED);
                    }
                    Span::styled(
                        text.trim_end_matches(['\r', '\n']).replace('\t', "    "),
                        style,
                    )
                })
                .collect(),
            Err(_) => vec![Span::raw(
                line.trim_end_matches(['\r', '\n']).replace('\t', "    "),
            )],
        };
        output.push(Line::from(spans));
    }
    let final_row = text.bytes().filter(|byte| *byte == b'\n').count();
    if (text.is_empty() || text.ends_with('\n'))
        && start + output.len() == final_row
        && output.len() < count
    {
        output.push(Line::default());
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn detects_extension_filename_shebang_and_plain_text() {
        assert_eq!(language(Path::new("test.rs"), ""), "Rust");
        assert_ne!(language(Path::new("Makefile"), "all:"), "Plain Text");
        assert_eq!(
            language(Path::new("script"), "#!/usr/bin/env python\nprint(1)"),
            "Python"
        );
        assert_eq!(language(Path::new("unknown.blora"), "hello"), "Plain Text");
    }
    #[test]
    fn viewport_only_builds_requested_rows_and_preserves_empty_final_line() {
        let text = (0..20_000)
            .map(|n| format!("line {n}\n"))
            .collect::<String>();
        let rows = lines_window(Path::new("test.txt"), &text, true, 400, 3);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].to_string(), "line 400");
        assert_eq!(rows[2].to_string(), "line 402");

        let trailing = lines_window(Path::new("test.txt"), "one\ntwo\n", true, 2, 2);
        assert_eq!(trailing.len(), 1);
        assert_eq!(trailing[0].to_string(), "");
        assert_eq!(lines_window(Path::new("test.txt"), "", true, 0, 1).len(), 1);
    }

    #[test]
    fn cached_highlights_are_invalidated_after_edits() {
        let path = Path::new("cache-test.rs");
        let first = lines_window(path, "let first = 1;", true, 0, 1);
        assert!(first[0].to_string().contains("first"));
        invalidate(path);
        let changed = lines_window(path, "let second = 2;", true, 0, 1);
        assert!(changed[0].to_string().contains("second"));
    }

    #[test]
    fn both_themes_keep_content_and_final_line() {
        for dark in [true, false] {
            let lines = lines(Path::new("test.rs"), "let x = 1;\n", dark);
            assert_eq!(lines.len(), 2);
            assert_eq!(lines[0].to_string(), "let x = 1;");
        }
    }
}
