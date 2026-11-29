// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Git dialog selection and commit operations.

use super::*;

pub(super) fn toggle_git_file(dialog: &mut view::GitDialog) {
    let files = dialog.info.changed_files();
    if let Some(file) = files.get(dialog.selected) {
        if !dialog.excluded_files.remove(&file.path) {
            dialog.excluded_files.insert(file.path.clone());
        }
        dialog.feedback = None;
    }
}

pub(super) fn apply_diff_result(dialog: &mut view::GitDialog, result: Result<String>) {
    dialog.diff_text = match result {
        Ok(text) if text.is_empty() => "没有代码差异".to_owned(),
        Ok(text) => text,
        Err(error) => format!("读取差异失败：{error}"),
    };
}

pub(super) fn apply_generated_message(
    dialog: &mut view::GitDialog,
    original_message: &str,
    result: Result<String>,
) {
    dialog.generating_message = false;
    match result {
        Ok(message) if dialog.message == original_message => {
            dialog.message = message;
            dialog.feedback = None;
        }
        Ok(_) => dialog.feedback = Some("已保留手动编辑的提交消息".to_owned()),
        Err(error) => dialog.feedback = Some(error.to_string()),
    }
}

pub(super) fn selected_git_paths(dialog: &view::GitDialog) -> Vec<String> {
    dialog
        .info
        .changed_files()
        .iter()
        .filter(|file| !dialog.excluded_files.contains(&file.path))
        .flat_map(|file| {
            file.original_path
                .iter()
                .chain(std::iter::once(&file.path))
                .cloned()
        })
        .collect()
}

pub(super) fn commit_git_dialog(runtime: &Runtime, workspace: &Path, dialog: &mut view::GitDialog) {
    if dialog.message.trim().is_empty() {
        dialog.editing_message = true;
        dialog.feedback = Some("请先输入提交说明".to_owned());
        return;
    }
    let selected = selected_git_paths(dialog);
    if selected.is_empty() {
        dialog.feedback = Some("请勾选要提交的文件".to_owned());
        return;
    }
    match runtime.git_commit_selected(workspace, &dialog.message, &selected) {
        Ok(_) => {
            dialog.message.clear();
            dialog.excluded_files.clear();
            dialog.feedback = Some("提交成功".to_owned());
            if let Ok(info) = runtime.workspace_info(workspace) {
                dialog.info = parse_git_status(&info);
            }
        }
        Err(err) => {
            dialog.feedback = Some(err.to_string());
            dialog.page = 2;
            dialog.scroll = 0;
            dialog.editing_message = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::git_status::parse_git_status;
    use super::*;
    use super::{Runtime, git_file_double_click};
    use crate::view;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    #[test]
    fn async_git_results_update_dialog_without_overwriting_manual_edits() {
        let mut dialog = view::GitDialog::new(view::GitStatusInfo {
            branch: "main".to_owned(),
            added: 0,
            removed: 0,
            ahead: 0,
            behind: 0,
            stashes: 0,
            clean: true,
            raw: String::new(),
            files: None,
            diff: String::new(),
            log: String::new(),
        });
        apply_diff_result(&mut dialog, Ok(String::new()));
        assert_eq!(dialog.diff_text, "没有代码差异");
        apply_diff_result(
            &mut dialog,
            Err(blora_types::BloraError::Other("offline".into())),
        );
        assert_eq!(dialog.diff_text, "读取差异失败：offline");

        dialog.generating_message = true;
        dialog.message = "my edit".to_owned();
        apply_generated_message(&mut dialog, "original", Ok("generated".to_owned()));
        assert!(!dialog.generating_message);
        assert_eq!(dialog.message, "my edit");
        assert_eq!(dialog.feedback.as_deref(), Some("已保留手动编辑的提交消息"));

        dialog.generating_message = true;
        apply_generated_message(&mut dialog, "my edit", Ok("generated".to_owned()));
        assert_eq!(dialog.message, "generated");
        assert_eq!(dialog.feedback, None);
    }

    #[test]
    fn commit_dialog_handles_real_git_quoted_paths_and_reports_full_failure() {
        use std::process::Command;
        struct Repo(PathBuf);
        impl Drop for Repo {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let repo = Repo(std::env::temp_dir().join(format!(
            "blora-git-dialog-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        )));
        std::fs::create_dir(&repo.0).unwrap();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .args(args)
                .current_dir(&repo.0)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.invalid"]);
        git(&["config", "core.quotePath", "true"]);
        std::fs::write(repo.0.join("old 中文.txt"), "original\n").unwrap();
        std::fs::write(repo.0.join("delete me.txt"), "removed\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "initial"]);
        git(&["mv", "old 中文.txt", "new 中文.txt"]);
        git(&["rm", "delete me.txt"]);
        std::fs::write(repo.0.join("new file.txt"), "new\n").unwrap();
        let runtime = Runtime::new(blora_storage::SqliteStore::open_in_memory().unwrap());
        let mut dialog = view::GitDialog {
            info: parse_git_status(&runtime.workspace_info(&repo.0).unwrap()),
            page: 0,
            selected: 0,
            message: "quoted paths".to_owned(),
            editing_message: false,
            generating_message: false,
            syncing: false,
            excluded_files: Default::default(),
            diff_path: None,
            diff_text: String::new(),
            diff_scroll: 0,
            scroll: 0,
            feedback: None,
            fullscreen: false,
            minimized: false,
        };
        commit_git_dialog(&runtime, &repo.0, &mut dialog);
        assert_eq!(dialog.feedback.as_deref(), Some("提交成功"));
        assert!(git(&["status", "--porcelain"]).is_empty());
        assert_eq!(git(&["show", "HEAD:new 中文.txt"]), "original\n");
        assert!(!git(&["ls-tree", "--name-only", "HEAD"]).contains("old"));

        dialog.info.raw = "## main\n M missing file.txt".to_owned();
        dialog.message = "failure".to_owned();
        dialog.scroll = 100;
        commit_git_dialog(&runtime, &repo.0, &mut dialog);
        assert_eq!(dialog.page, 2);
        assert_eq!(dialog.scroll, 0);
        assert!(
            dialog
                .feedback
                .as_deref()
                .unwrap()
                .contains("missing file.txt")
        );
    }

    #[test]
    fn file_click_selects_first_and_toggles_only_on_second_click() {
        let now = Instant::now();
        let mut pending = None;
        assert!(!git_file_double_click(&mut pending, "one.rs", now));
        assert!(git_file_double_click(
            &mut pending,
            "one.rs",
            now + Duration::from_millis(100)
        ));
        assert!(!git_file_double_click(
            &mut pending,
            "one.rs",
            now + Duration::from_millis(200)
        ));
        assert!(!git_file_double_click(
            &mut pending,
            "other.rs",
            now + Duration::from_millis(300)
        ));
        assert!(!git_file_double_click(
            &mut pending,
            "other.rs",
            now + Duration::from_secs(1)
        ));
    }

    #[test]
    fn file_toggle_changes_commit_selection_without_staging() {
        let mut dialog = view::GitDialog {
            info: view::GitStatusInfo {
                branch: "main".into(),
                added: 0,
                removed: 0,
                ahead: 0,
                behind: 0,
                stashes: 0,
                clean: false,
                raw: "## main\n M src/lib.rs\n?? notes.txt".into(),
                files: None,
                diff: String::new(),
                log: String::new(),
            },
            page: 0,
            selected: 1,
            message: String::new(),
            editing_message: false,
            generating_message: false,
            syncing: false,
            excluded_files: Default::default(),
            diff_path: None,
            diff_text: String::new(),
            diff_scroll: 0,
            scroll: 0,
            feedback: None,
            fullscreen: false,
            minimized: false,
        };
        toggle_git_file(&mut dialog);
        assert!(dialog.excluded_files.contains("notes.txt"));
        assert_eq!(
            view::git_primary_action(&dialog.info, &dialog.excluded_files),
            view::GitPrimaryAction::Commit(1)
        );
        toggle_git_file(&mut dialog);
        assert!(dialog.excluded_files.is_empty());
    }
}
