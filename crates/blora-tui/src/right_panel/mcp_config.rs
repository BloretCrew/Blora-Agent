// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Safe local workspace opening for the MCP configuration file.

use super::*;
use std::fs;

impl RightPanel {
    pub(crate) fn open_local_mcp_config(
        &mut self,
        workspace: &Path,
    ) -> std::result::Result<(), String> {
        if self.files.root != workspace {
            if self.files.any_dirty() {
                return Err("当前文件面板有未保存修改，请先保存或切换到当前会话工作区".into());
            }
            self.files.sync(workspace);
            if self.files.root != workspace {
                return Err("无法切换到当前会话工作区".into());
            }
        }

        let config = workspace.join(crate::view::MCP_CONFIG_PATH);
        let directory = workspace.join(".blora");

        let directory_meta = fs::symlink_metadata(&directory)
            .map_err(|error| format!("无法访问 {}：{error}", directory.display()))?;
        if directory_meta.file_type().is_symlink() || !directory_meta.is_dir() {
            return Err(".blora 必须是工作区内的普通目录".into());
        }

        let file_meta = fs::symlink_metadata(&config)
            .map_err(|error| format!("无法访问 {}：{error}", config.display()))?;
        if file_meta.file_type().is_symlink() || !file_meta.is_file() {
            return Err(".blora/mcp.json 必须是普通文件".into());
        }

        let bytes =
            fs::read(&config).map_err(|error| format!("无法读取 {}：{error}", config.display()))?;
        let editor = editor::Editor::new(&config, bytes, file_meta)?;
        if !self.files.open_ready_document(config, editor) {
            return Err("已达到打开文件数量上限".into());
        }
        if !self.tabs.contains(&Tab::Files) {
            self.tabs.push(Tab::Files);
        }
        self.active = Tab::Files;
        self.editor_focus = true;
        self.focused = true;
        self.collapsed = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::right_panel::editor::Editor;

    fn write_config(workspace: &Path, contents: &str) -> PathBuf {
        let directory = workspace.join(".blora");
        fs::create_dir_all(&directory).unwrap();
        let config = directory.join("mcp.json");
        fs::write(&config, contents).unwrap();
        config
    }

    #[test]
    fn opens_config_from_default_panel_in_active_workspace() {
        let workspace = tempfile::tempdir().unwrap();
        let config = write_config(workspace.path(), r#"{"servers":{}}"#);
        let mut panel = RightPanel::default();

        panel.open_local_mcp_config(workspace.path()).unwrap();

        assert_eq!(panel.files.root, workspace.path());
        assert_eq!(panel.files.preview_path, Some(config));
        assert_eq!(
            panel.files.editor.as_ref().unwrap().text(),
            r#"{"servers":{}}"#
        );
        assert_eq!(panel.active, Tab::Files);
        assert!(panel.editor_focus);
        assert!(panel.focused);
        assert!(!panel.collapsed);
    }

    #[test]
    fn switches_clean_file_panel_to_active_workspace_before_opening() {
        let previous = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let config = write_config(workspace.path(), r#"{"servers":{}}"#);
        let mut panel = RightPanel::default();
        panel.files.root = previous.path().to_path_buf();

        panel.open_local_mcp_config(workspace.path()).unwrap();

        assert_eq!(panel.files.root, workspace.path());
        assert_eq!(panel.files.preview_path, Some(config));
        assert_eq!(
            panel.files.editor.as_ref().unwrap().text(),
            r#"{"servers":{}}"#
        );
    }

    #[test]
    fn refuses_workspace_switch_when_file_panel_has_unsaved_draft() {
        let previous = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        write_config(workspace.path(), r#"{"servers":{}}"#);
        let draft_path = previous.path().join("draft.txt");
        fs::write(&draft_path, "original").unwrap();
        let mut panel = RightPanel::default();
        panel.files.root = previous.path().to_path_buf();
        panel.files.preview_path = Some(draft_path.clone());
        let metadata = fs::metadata(&draft_path).unwrap();
        let mut editor = Editor::new(&draft_path, b"original".to_vec(), metadata).unwrap();
        editor.insert("draft ");
        panel.files.editor = Some(editor);

        let error = panel.open_local_mcp_config(workspace.path()).unwrap_err();

        assert!(error.contains("未保存修改"));
        assert_eq!(panel.files.root, previous.path());
        assert_eq!(panel.files.preview_path, Some(draft_path));
        assert_eq!(
            panel.files.editor.as_ref().unwrap().text(),
            "draft original"
        );
    }

    #[test]
    fn rejects_missing_directory_and_file_without_creating_them() {
        let workspace = tempfile::tempdir().unwrap();
        let mut panel = RightPanel::default();

        assert!(panel.open_local_mcp_config(workspace.path()).is_err());
        assert!(!workspace.path().join(".blora").exists());

        fs::create_dir(workspace.path().join(".blora")).unwrap();
        assert!(panel.open_local_mcp_config(workspace.path()).is_err());
        assert!(!workspace.path().join(".blora/mcp.json").exists());
    }

    #[test]
    fn rejects_non_directory_blora_directory() {
        let workspace = tempfile::tempdir().unwrap();
        fs::write(workspace.path().join(".blora"), "not a directory").unwrap();

        let error = RightPanel::default()
            .open_local_mcp_config(workspace.path())
            .unwrap_err();

        assert!(error.contains("普通目录"));
    }

    #[test]
    fn rejects_config_directory_and_invalid_utf8_file() {
        let workspace = tempfile::tempdir().unwrap();
        fs::create_dir(workspace.path().join(".blora")).unwrap();
        fs::create_dir(workspace.path().join(".blora/mcp.json")).unwrap();
        let error = RightPanel::default()
            .open_local_mcp_config(workspace.path())
            .unwrap_err();
        assert!(error.contains("普通文件"));

        let workspace = tempfile::tempdir().unwrap();
        fs::create_dir(workspace.path().join(".blora")).unwrap();
        fs::write(workspace.path().join(".blora/mcp.json"), [0xff, 0xfe]).unwrap();
        let mut panel = RightPanel::default();
        assert!(panel.open_local_mcp_config(workspace.path()).is_err());
        assert!(panel.files.documents.is_empty());
        assert!(panel.files.editor.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_blora_directory() {
        use std::os::unix::fs::symlink;

        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("mcp.json"), r#"{"servers":{}}"#).unwrap();
        symlink(outside.path(), workspace.path().join(".blora")).unwrap();

        let error = RightPanel::default()
            .open_local_mcp_config(workspace.path())
            .unwrap_err();

        assert!(error.contains("普通目录"));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_mcp_config_file() {
        use std::os::unix::fs::symlink;

        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("mcp.json");
        fs::write(&target, r#"{"servers":{}}"#).unwrap();
        fs::create_dir(workspace.path().join(".blora")).unwrap();
        symlink(&target, workspace.path().join(".blora/mcp.json")).unwrap();

        let error = RightPanel::default()
            .open_local_mcp_config(workspace.path())
            .unwrap_err();

        assert!(error.contains("普通文件"));
    }
}
