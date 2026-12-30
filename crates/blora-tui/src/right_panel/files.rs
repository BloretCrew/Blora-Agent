// SPDX-License-Identifier: GPL-3.0-or-later
use super::editor::Editor;
use super::*;
mod gif;
mod interaction;
mod media_cache;
mod video;

#[derive(Clone, Debug)]
pub(super) enum Leave {
    Back,
    Refresh,
    Close,
    Project(PathBuf),
    CloseDocument(PathBuf),
}

pub(super) struct OpenDocument {
    pub(super) path: PathBuf,
    pub(super) root: PathBuf,
    pub(super) editor: Option<Editor>,
    pub(super) preview: String,
    pub(super) reason: String,
    pub(super) media: Option<MediaData>,
    pub(super) scroll: usize,
    pub(super) horizontal: usize,
}
pub(super) struct FileComparison {
    pub(super) lines: Vec<String>,
    pub(super) scroll: usize,
    disk: Option<Editor>,
    preview: String,
    path: PathBuf,
}

#[derive(Debug)]
pub(super) struct FileEntry {
    pub(super) path: PathBuf,
    pub(super) directory: bool,
}

mod render;
mod worker;
mod workspace_state;

pub(super) use gif::MediaGif;
pub(super) use video::MediaVideo;
pub(in crate::right_panel) use video::SEEK_STEP_MS;
pub(super) use worker::*;
pub(in crate::right_panel) use workspace_state::WorkspaceState;
pub(super) struct Files {
    pub(super) documents: Vec<OpenDocument>,
    pub(super) active_document: Option<usize>,
    pub(super) editor: Option<Editor>,
    pub(super) pending_leave: Option<Leave>,
    pub(super) blocked_project: Option<PathBuf>,
    pub(super) root: PathBuf,
    pub(super) directory: PathBuf,
    pub(super) generation: u64,
    pub(super) entries: Vec<FileEntry>,
    expanded: std::collections::BTreeSet<PathBuf>,
    pending_tree: Option<PathBuf>,
    pending_compare: bool,
    pub(super) comparison: Option<FileComparison>,
    pub(super) selected: usize,
    pub(super) preview: Option<String>,
    pub(super) preview_path: Option<PathBuf>,
    pub(super) preview_cache: std::cell::RefCell<Option<super::editor::Preview>>,
    pub(super) media: Option<MediaData>,
    pub(super) video: Option<MediaVideo>,
    pub(super) gif: Option<MediaGif>,
    gif_failed: bool,
    pub(super) media_viewport: std::cell::Cell<(usize, usize)>,
    pub(super) media_cache: media_cache::MediaCache,
    pub(super) video_fullscreen: bool,
    pub(super) reduce_motion: bool,
    pub(super) horizontal: usize,
    pub(super) max_scroll: std::cell::Cell<usize>,
    pub(super) max_horizontal: std::cell::Cell<usize>,
    positions: std::collections::HashMap<PathBuf, (usize, usize)>,
    restore: Option<PathBuf>,
    pub(super) message: String,
    pub(super) worker: std::sync::Arc<FileWorker>,
    pub(super) handle: Option<thread::JoinHandle<()>>,
    pub(super) cancel: CancelToken,
    pub(super) scroll: usize,
    pub(super) pending_line: Option<usize>,
    restore_queue: VecDeque<(PathBuf, usize, usize, usize, usize)>,
    restore_position: Option<(usize, usize, usize, usize)>,
    restore_active: Option<PathBuf>,
}
impl Drop for Files {
    fn drop(&mut self) {
        self.stop_media();
        self.cancel();
        self.worker.stop_and_join(&mut self.handle);
    }
}
impl Files {
    fn background_wake(&self) -> Option<crate::event_pump::WakeSender> {
        self.worker.current_wake()
    }

    pub(super) fn workspace_state(&self) -> String {
        let documents: Vec<_> = self
            .documents
            .iter()
            .enumerate()
            .take(64)
            .filter_map(|(index, doc)| {
                let relative = doc.path.strip_prefix(&self.root).ok()?;
                let active = self.active_document == Some(index);
                let editor = if active {
                    self.editor.as_ref()
                } else {
                    doc.editor.as_ref()
                };
                let (row, column) = editor.map_or((0, 0), Editor::position);
                Some(serde_json::json!({
                    "path": relative, "row": row, "column": column,
                    "scroll": if active { self.scroll } else { doc.scroll },
                    "horizontal": if active { self.horizontal } else { doc.horizontal }
                }))
            })
            .collect();
        serde_json::json!({"version": 1, "documents": documents,
            "active": self.preview_path.as_ref().and_then(|path| path.strip_prefix(&self.root).ok())
        })
        .to_string()
    }
    pub(super) fn restore_workspace(&mut self, state: &str) {
        if !self.documents.is_empty() || state.len() > 128 * 1024 {
            return;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(state) else {
            return;
        };
        if value["version"].as_u64() != Some(1) {
            return;
        }
        let safe_path = |value: &serde_json::Value| {
            let path = Path::new(value.as_str()?);
            if path.as_os_str().is_empty()
                || path
                    .components()
                    .any(|part| !matches!(part, std::path::Component::Normal(_)))
            {
                return None;
            }
            Some(self.root.join(path))
        };
        self.restore_active = safe_path(&value["active"]);
        if let Some(documents) = value["documents"].as_array() {
            for document in documents.iter().take(64) {
                let Some(path) = safe_path(&document["path"]) else {
                    continue;
                };
                if self.restore_queue.iter().any(|entry| entry.0 == path) {
                    continue;
                }
                let number =
                    |key: &str| document[key].as_u64().unwrap_or(0).min(1_000_000) as usize;
                self.restore_queue.push_back((
                    path,
                    number("row"),
                    number("column"),
                    number("scroll"),
                    number("horizontal"),
                ));
            }
        }
        self.restore_next_document();
    }
    fn restore_next_document(&mut self) {
        if let Some((path, row, column, scroll, horizontal)) = self.restore_queue.pop_front() {
            let queue = std::mem::take(&mut self.restore_queue);
            let active = self.restore_active.take();
            self.load(path, true);
            self.restore_queue = queue;
            self.restore_active = active;
            self.restore_position = Some((row, column, scroll, horizontal));
        } else if let Some(path) = self.restore_active.take() {
            if !self.activate_path(&path) && !self.documents.is_empty() {
                self.activate_document(0);
            }
        }
    }
    pub(super) fn restoring_workspace(&self) -> bool {
        self.restore_position.is_some() || !self.restore_queue.is_empty()
    }

    pub(super) fn cycle_document(&mut self, backwards: bool) {
        if self.documents.is_empty() {
            return;
        }
        let n = self.documents.len();
        let i = self.active_document.unwrap_or(0);
        self.activate_document(if backwards {
            (i + n - 1) % n
        } else {
            (i + 1) % n
        });
    }
    pub(super) fn new() -> Self {
        let worker = std::sync::Arc::new(FileWorker::default());
        let background = worker.clone();
        let handle = thread::Builder::new()
            .name("blora-right-files".into())
            .spawn(move || background.run())
            .ok();
        Self {
            documents: vec![],
            active_document: None,
            editor: None,
            pending_leave: None,
            blocked_project: None,
            root: PathBuf::new(),
            directory: PathBuf::new(),
            generation: 0,
            entries: vec![],
            expanded: Default::default(),
            pending_tree: None,
            pending_compare: false,
            comparison: None,
            selected: 0,
            preview: None,
            preview_path: None,
            preview_cache: std::cell::RefCell::new(None),
            media: None,
            video: None,
            gif: None,
            gif_failed: false,
            media_viewport: std::cell::Cell::new((0, 0)),
            media_cache: media_cache::MediaCache::default(),
            video_fullscreen: false,
            reduce_motion: false,
            horizontal: 0,
            max_scroll: 0.into(),
            max_horizontal: 0.into(),
            positions: Default::default(),
            restore: None,
            message: String::new(),
            worker,
            handle,
            cancel: CancelToken::new(),
            scroll: 0,
            pending_line: None,
            restore_queue: Default::default(),
            restore_position: None,
            restore_active: None,
        }
    }
    pub(super) fn load(&mut self, path: PathBuf, preview: bool) {
        self.restore_queue.clear();
        self.restore_position = None;
        self.restore_active = None;
        self.pending_line = None;
        self.capture_active_document();
        self.active_document = None;
        self.cancel();
        self.stop_media();
        self.message = i18n::tr("right.loading", "加载中…");
        self.preview = None;
        self.editor = None;
        self.max_scroll.set(0);
        self.max_horizontal.set(0);
        if !preview && !self.directory.as_os_str().is_empty() {
            self.positions
                .insert(self.directory.clone(), (self.selected, self.scroll));
        }
        self.scroll = 0;
        self.horizontal = 0;
        self.preview_path = preview.then(|| path.clone());
        if !preview {
            self.expanded.clear();
            self.selected = 0;
            self.directory = path.clone();
            self.entries.clear();
            if let Some((selected, scroll)) = self.positions.get(&self.directory) {
                self.selected = *selected;
                self.scroll = *scroll;
            }
        }
        if self.handle.is_none() {
            self.message = "could not start file worker".to_owned();
            return;
        }
        self.cancel = CancelToken::new();
        self.worker.submit(FileRequest {
            generation: self.generation,
            root: self.root.clone(),
            path,
            preview,
            cancel: self.cancel.clone(),
        });
    }
    pub(super) fn cancel(&mut self) {
        self.pending_tree = None;
        self.pending_compare = false;
        self.comparison = None;
        self.cancel.cancel();
        self.generation = self.generation.wrapping_add(1);
        self.worker.cancel_pending();
    }
    pub(super) fn dismiss_comparison(&mut self) {
        if self.pending_compare {
            self.cancel();
        } else {
            self.comparison = None;
        }
    }
    pub(super) fn close(&mut self) {
        self.pending_line = None;
        self.restore_queue.clear();
        self.restore_position = None;
        self.restore_active = None;
        self.editor = None;
        self.documents.clear();
        self.active_document = None;
        self.pending_leave = None;
        self.blocked_project = None;
        self.cancel();
        self.root.clear();
        self.directory.clear();
        self.entries.clear();
        self.expanded.clear();
        self.preview = None;
        self.preview_path = None;
        self.stop_media();
        self.media_cache.clear();
        self.positions.clear();
        self.restore = None;
        self.message.clear();
    }

    pub(super) fn stop_media(&mut self) {
        self.media = None;
        self.video = None;
        self.gif = None;
        self.gif_failed = false;
        self.video_fullscreen = false;
        self.max_scroll.set(0);
        self.max_horizontal.set(0);
    }

    pub(super) fn stop_video(&mut self) {
        self.video = None;
        self.gif = None;
        self.gif_failed = false;
        self.video_fullscreen = false;
    }

    pub(super) fn ensure_media_video(&mut self) {
        let Some(media) = self.media.as_ref() else {
            self.video = None;
            self.gif = None;
            return;
        };
        let kind = media.kind;
        let is_gif = kind == MediaKind::Image && crate::video::is_gif_path(&media.path);
        if kind == MediaKind::Video {
            self.gif = None;
            if self.video.is_some() {
                return;
            }
            let (cols, rows) = self.media_viewport.get();
            let (cols, rows) = if cols == 0 || rows == 0 {
                (36, 12)
            } else {
                (cols, rows)
            };
            let mut video = MediaVideo::new(&media.path, media.info.clone(), cols, rows);
            if !self.reduce_motion {
                video.play();
            }
            self.video = Some(video);
            return;
        }
        self.video = None;
        if !is_gif {
            self.gif = None;
            return;
        }
        if self.gif.is_some() || self.gif_failed {
            return;
        }
        let (cols, rows) = self.media_viewport.get();
        let (cols, rows) = if cols == 0 || rows == 0 {
            (36, 12)
        } else {
            (cols, rows)
        };
        match MediaGif::load(
            &media.path,
            media.dimensions,
            cols,
            rows,
            self.reduce_motion,
        ) {
            Some(gif) => self.gif = Some(gif),
            None => self.gif_failed = true,
        }
    }

    pub(in crate::right_panel) fn poll_media(&mut self) -> bool {
        let Some(media) = self.media.as_ref() else {
            return false;
        };
        let kind = media.kind;
        let is_gif = kind == MediaKind::Image && crate::video::is_gif_path(&media.path);
        if kind != MediaKind::Video && !is_gif {
            return false;
        }
        if kind == MediaKind::Video && self.video.is_none() {
            self.ensure_media_video();
        } else if is_gif && self.gif.is_none() && !self.gif_failed {
            self.ensure_media_video();
        }
        let (cols, rows) = self.media_viewport.get();
        let now = std::time::Instant::now();
        let mut changed = false;
        if kind == MediaKind::Video {
            if let Some(video) = self.video.as_mut() {
                if cols > 0 && rows > 0 && video.resize(cols, rows) {
                    changed = true;
                }
                if video.drain_latest() {
                    changed = true;
                }
            }
        } else if let Some(gif) = self.gif.as_mut() {
            if cols > 0 && rows > 0 && gif.resize(cols, rows) {
                changed = true;
            }
            if gif.poll(now) {
                changed = true;
            }
        }
        changed
    }

    pub(in crate::right_panel) fn media_playing(&self) -> bool {
        self.video.as_ref().is_some_and(MediaVideo::is_playing)
            || self.gif.as_ref().is_some_and(MediaGif::is_playing)
    }

    pub(super) fn sync(&mut self, root: &Path) {
        if self.root != root {
            if self
                .documents
                .iter()
                .any(|d| d.editor.as_ref().is_some_and(Editor::dirty))
                || self.dirty()
            {
                if self.blocked_project.as_deref() != Some(root) && self.pending_leave.is_none() {
                    self.pending_leave = Some(Leave::Project(root.to_path_buf()));
                }
                return;
            }
            self.blocked_project = None;
            self.positions.clear();
            self.documents.clear();
            self.active_document = None;
            self.restore = None;
            self.directory.clear();
            self.stop_media();
            self.root = root.to_path_buf();
            self.load(root.to_path_buf(), false);
        }
        let update = self.worker.take_result();
        if let Some(update) = update {
            if update.generation != self.generation {
                return;
            }
            if self.pending_compare {
                self.pending_compare = false;
                match update.result {
                    Ok(FileData::Document {
                        preview,
                        editor,
                        reason,
                    }) => {
                        let draft = self
                            .editor
                            .as_ref()
                            .map(|editor| editor.text())
                            .unwrap_or("");
                        self.comparison = Some(FileComparison {
                            lines: comparison_lines(
                                draft,
                                editor.as_ref().map(Editor::text).unwrap_or(&preview),
                            ),
                            scroll: 0,
                            disk: editor,
                            preview: preview.clone(),
                            path: self.preview_path.clone().unwrap_or_default(),
                        });
                        self.message = reason;
                    }
                    Err(error) => self.message = error,
                    _ => {}
                }
                return;
            }
            if let Some(parent) = self.pending_tree.take() {
                match update.result {
                    Ok(FileData::List(children)) => {
                        if let Some(index) =
                            self.entries.iter().position(|entry| entry.path == parent)
                        {
                            self.expanded.insert(parent);
                            self.entries.splice(index + 1..index + 1, children);
                        }
                    }
                    Err(error) => self.message = error,
                    _ => {}
                }
                return;
            }
            match update.result {
                Ok(FileData::List(entries)) => {
                    self.entries = entries;
                    if let Some(path) = self.restore.take() {
                        if let Some(index) =
                            self.entries.iter().position(|entry| entry.path == path)
                        {
                            self.selected = index;
                        }
                    }
                    self.selected = self.selected.min(self.entries.len().saturating_sub(1));
                    self.message = if self.entries.is_empty() {
                        i18n::tr("right.empty", "空目录")
                    } else {
                        String::new()
                    };
                }
                Ok(FileData::Document {
                    preview,
                    editor,
                    reason,
                }) => {
                    self.preview = Some(preview);
                    if let Some(editor) = editor {
                        if let Some(wake) = self.background_wake() {
                            editor.set_wake(wake);
                        }
                        self.editor = Some(editor);
                    } else {
                        self.editor = None;
                    }
                    if let Some((row, column, scroll, horizontal)) = self.restore_position.take() {
                        if let Some(editor) = &mut self.editor {
                            editor.goto_line(row + 1);
                            let start = editor.cursor();
                            let line = editor.text()[start..]
                                .split(['\r', '\n'])
                                .next()
                                .unwrap_or("");
                            let cursor = start
                                + line
                                    .char_indices()
                                    .nth(column)
                                    .map_or(line.len(), |(byte, _)| byte);
                            editor.set_cursor(cursor);
                        }
                        self.scroll = scroll;
                        self.horizontal = horizontal;
                    }
                    if let Some(line) = self.pending_line.take() {
                        if let Some(editor) = &mut self.editor {
                            editor.goto_line(line);
                        }
                        self.scroll = line.saturating_sub(1);
                    }
                    self.message = reason;
                    if let Some(path) = self.preview_path.clone() {
                        self.register_active_document(path);
                    }
                }
                Ok(FileData::Preview(text)) => {
                    self.restore_position = None;
                    self.pending_line = None;
                    self.preview = Some(text);
                    self.message = String::new();
                    if let Some(path) = self.preview_path.clone() {
                        self.register_active_document(path);
                    }
                }
                Ok(FileData::Media(media)) => {
                    self.restore_position = None;
                    self.pending_line = None;
                    self.preview = None;
                    self.editor = None;
                    self.stop_video();
                    self.media = Some(media);
                    self.message = String::new();
                    self.ensure_media_video();
                    if let Some(path) = self.preview_path.clone() {
                        self.register_active_document(path);
                    }
                }
                Err(error) => {
                    self.restore_position = None;
                    self.pending_line = None;
                    self.preview = None;
                    self.stop_media();
                    self.entries.clear();
                    self.selected = 0;
                    self.message = error;
                }
            }
            self.restore_next_document();
        }
    }
    pub(super) fn open(&mut self, index: usize) {
        if let Some(entry) = self.entries.get(index) {
            let path = entry.path.clone();
            let preview = !entry.directory;
            self.selected = index;
            if preview
                && let Some(existing) = self
                    .documents
                    .iter()
                    .position(|doc| doc.path == path && doc.root == self.root)
            {
                self.activate_document(existing);
                return;
            }
            self.load(path, preview);
        }
    }
    // Explorer expansion uses the existing bounded background reader, while
    // leaving the active document, cursor, undo history and viewport intact.
    pub(super) fn open_in_explorer(&mut self, index: usize) {
        let Some(entry) = self.entries.get(index) else {
            return;
        };
        if !entry.directory {
            self.open(index);
            return;
        }
        let path = entry.path.clone();
        self.selected = index;
        self.cancel();
        if self.expanded.remove(&path) {
            self.entries
                .retain(|entry| entry.path == path || !entry.path.starts_with(&path));
            self.expanded
                .retain(|expanded| !expanded.starts_with(&path));
            return;
        }
        if self.handle.is_none() {
            self.message = "could not start file worker".to_owned();
            return;
        }
        self.pending_tree = Some(path.clone());
        self.cancel = CancelToken::new();
        self.worker.submit(FileRequest {
            generation: self.generation,
            root: self.root.clone(),
            path,
            preview: false,
            cancel: self.cancel.clone(),
        });
    }
    pub(super) fn select_in_explorer(&mut self, index: usize) -> bool {
        let directory = self.entries.get(index).is_some_and(|entry| entry.directory);
        self.open_in_explorer(index);
        directory
    }
    pub(super) fn tree_horizontal(&mut self, expand: bool) {
        let Some(entry) = self.entries.get(self.selected) else {
            return;
        };
        let path = entry.path.clone();
        let expanded = self.expanded.contains(&path);
        if entry.directory && expanded != expand {
            self.open_in_explorer(self.selected);
        } else if expand && expanded {
            if self
                .entries
                .get(self.selected + 1)
                .is_some_and(|entry| entry.path.starts_with(&path))
            {
                self.selected += 1;
            }
        } else if !expand {
            if let Some(parent) = path
                .parent()
                .and_then(|parent| self.entries.iter().position(|entry| entry.path == parent))
            {
                self.selected = parent;
            }
        }
    }
    pub(super) fn navigate_explorer(&mut self, code: crossterm::event::KeyCode) {
        use crossterm::event::KeyCode;

        match code {
            KeyCode::Left => self.tree_horizontal(false),
            KeyCode::Right => self.tree_horizontal(true),
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.selected = self.entries.len().saturating_sub(1),
            KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down => {
                self.selected = (self.selected + 1).min(self.entries.len().saturating_sub(1));
            }
            KeyCode::PageUp => self.move_selection(-10),
            KeyCode::PageDown => self.move_selection(10),
            _ => {}
        }
    }
    pub(super) fn move_selection(&mut self, delta: isize) {
        self.selected = self
            .selected
            .saturating_add_signed(delta)
            .min(self.entries.len().saturating_sub(1));
    }
    pub(super) fn capture_active_document(&mut self) {
        let Some(index) = self.active_document else {
            return;
        };
        let wake = self.background_wake();
        let snapshot = self.editor.as_ref().map(Editor::clone_state);
        if let (Some(wake), Some(editor)) = (wake, snapshot.as_ref()) {
            editor.set_wake(wake);
        }
        if let Some(document) = self.documents.get_mut(index) {
            document.editor = snapshot;
            document.preview = self.preview.clone().unwrap_or_default();
            document.reason = self.message.clone();
            document.media = self.media.clone();
            document.scroll = self.scroll;
            document.horizontal = self.horizontal;
        }
    }
    pub(super) fn activate_document(&mut self, index: usize) {
        if index >= self.documents.len() {
            return;
        }
        self.capture_active_document();
        self.cancel();
        self.stop_media();
        let (root, path, editor, preview, reason, media, scroll, horizontal) = {
            let document = &self.documents[index];
            (
                document.root.clone(),
                document.path.clone(),
                document.editor.as_ref().map(Editor::clone_state),
                document.preview.clone(),
                document.reason.clone(),
                document.media.clone(),
                document.scroll,
                document.horizontal,
            )
        };
        self.root = root;
        self.preview_path = Some(path);
        self.editor = editor;
        self.preview = Some(preview);
        self.message = reason;
        self.media = media;
        self.ensure_media_video();
        self.scroll = scroll;
        self.horizontal = horizontal;
        self.active_document = Some(index);
    }
    pub(super) fn register_active_document(&mut self, path: PathBuf) {
        if !self
            .preview_path
            .as_ref()
            .is_some_and(|active| active == &path)
        {
            return;
        }
        if let Some(index) = self
            .documents
            .iter()
            .position(|doc| doc.path == path && doc.root == self.root)
        {
            self.active_document = Some(index);
            self.capture_active_document();
        } else {
            let editor = self.editor.as_ref().map(Editor::clone_state);
            if let Some(wake) = self.background_wake() {
                if let Some(editor) = editor.as_ref() {
                    editor.set_wake(wake.clone());
                }
            }
            self.documents.push(OpenDocument {
                path: path.clone(),
                root: self.root.clone(),
                editor,
                preview: self.preview.clone().unwrap_or_default(),
                reason: self.message.clone(),
                media: self.media.clone(),
                scroll: self.scroll,
                horizontal: self.horizontal,
            });
            self.active_document = Some(self.documents.len() - 1);
        }
    }
    pub(super) fn activate_path(&mut self, path: &Path) -> bool {
        let Some(index) = self
            .documents
            .iter()
            .position(|d| d.path == path && d.root == self.root)
        else {
            return false;
        };
        self.activate_document(index);
        true
    }
    pub(super) fn open_ready_document(&mut self, path: PathBuf, editor: Editor) -> bool {
        if self.activate_path(&path) {
            return true;
        }
        if self.documents.len() >= 64 {
            return false;
        }
        self.capture_active_document();
        self.cancel();
        self.stop_media();
        self.active_document = None;
        self.preview_path = Some(path.clone());
        self.preview = None;
        if let Some(wake) = self.background_wake() {
            editor.set_wake(wake);
        }
        self.editor = Some(editor);
        self.scroll = 0;
        self.horizontal = 0;
        self.message.clear();
        self.register_active_document(path);
        true
    }
    pub(super) fn set_editor_wake(&self) {
        let Some(wake) = self.background_wake() else {
            return;
        };
        if let Some(editor) = self.editor.as_ref() {
            editor.set_wake(wake.clone());
        }
        for document in &self.documents {
            if let Some(editor) = document.editor.as_ref() {
                editor.set_wake(wake.clone());
            }
        }
    }
    pub(super) fn request_close_document(&mut self, path: PathBuf) {
        if let Some(index) = self
            .documents
            .iter()
            .position(|document| document.path == path)
        {
            if self.document_dirty(index) {
                self.pending_leave = Some(Leave::CloseDocument(path));
            } else {
                self.close_document(index);
            }
        }
    }
    pub(super) fn open_search_result(&mut self, path: PathBuf, line: Option<usize>) {
        if !self.activate_path(&path) {
            self.load(path, true);
            self.pending_line = line;
        } else if let Some(line) = line {
            if let Some(editor) = &mut self.editor {
                editor.goto_line(line);
            }
            self.scroll = line.saturating_sub(1);
        }
    }
    pub(super) fn close_document(&mut self, index: usize) -> bool {
        self.capture_active_document();
        self.remove_document(index, true)
    }
    fn remove_document(&mut self, index: usize, guard_dirty: bool) -> bool {
        if index >= self.documents.len() {
            return false;
        }
        let active = self.active_document == Some(index);
        if guard_dirty
            && self.documents[index]
                .editor
                .as_ref()
                .is_some_and(Editor::dirty)
        {
            return false;
        }
        self.documents.remove(index);
        self.active_document = match self.active_document {
            Some(current) if current == index => None,
            Some(current) if current > index => Some(current - 1),
            other => other,
        };
        if active {
            self.stop_media();
            self.editor = None;
            self.preview = None;
            self.preview_path = None;
            self.active_document = None;
            if !self.documents.is_empty() {
                let next = index.min(self.documents.len() - 1);
                self.activate_document(next);
            }
        }
        true
    }
    pub(super) fn dirty(&self) -> bool {
        self.editor.as_ref().is_some_and(Editor::dirty)
    }
    pub(super) fn document_dirty(&self, index: usize) -> bool {
        if self.active_document == Some(index) {
            self.dirty()
        } else {
            self.documents
                .get(index)
                .is_some_and(|document| document.editor.as_ref().is_some_and(Editor::dirty))
        }
    }
    pub(super) fn any_dirty(&self) -> bool {
        self.dirty() || (0..self.documents.len()).any(|index| self.document_dirty(index))
    }
    pub(super) fn save(&mut self) -> bool {
        if let Some(editor) = &mut self.editor {
            match editor.save(&self.root) {
                Ok(()) => {
                    self.message = i18n::tr("right.file_saved", "已保存");
                    self.capture_active_document();
                    return true;
                }
                Err(error) => {
                    self.compare_disk();
                    self.message = error;
                }
            }
        }
        false
    }
    pub(super) fn compare_disk(&mut self) {
        let Some(path) = self.preview_path.clone() else {
            return;
        };
        self.cancel();
        if self.handle.is_none() {
            return;
        }
        self.pending_compare = true;
        self.cancel = CancelToken::new();
        self.worker.submit(FileRequest {
            generation: self.generation,
            root: self.root.clone(),
            path,
            preview: true,
            cancel: self.cancel.clone(),
        });
    }
    pub(super) fn reload_compared(&mut self) {
        let Some(comparison) = self.comparison.as_ref() else {
            return;
        };
        if comparison.path != self.preview_path.clone().unwrap_or_default() {
            return;
        }
        let Some(disk) = comparison.disk.as_ref() else {
            self.message = "磁盘内容不可编辑，保留草稿".into();
            return;
        };
        if let Err(error) = disk.check(&self.root) {
            self.message = error;
            self.compare_disk();
            return;
        }
        let comparison = self.comparison.take().unwrap();
        self.editor = comparison.disk;
        self.pending_leave = None;
        self.preview = Some(comparison.preview);
        self.scroll = 0;
        self.horizontal = 0;
        self.message = "已重新加载磁盘内容".into();
        self.capture_active_document();
    }
    pub(super) fn confirm(&mut self, save: bool) -> Option<Leave> {
        self.capture_active_document();
        if save {
            let project_leave = matches!(self.pending_leave, Some(Leave::Project(_)));
            if project_leave {
                for document in &mut self.documents {
                    if document.editor.as_ref().is_some_and(Editor::dirty) {
                        let Some(editor) = document.editor.as_mut() else {
                            return None;
                        };
                        if let Err(error) = editor.save(&document.root) {
                            self.message = error;
                            return None;
                        }
                    }
                }
            } else if let Some(Leave::CloseDocument(path)) = &self.pending_leave {
                if let Some(document) = self.documents.iter_mut().find(|d| &d.path == path) {
                    if let Some(editor) = document.editor.as_mut() {
                        if let Err(error) = editor.save(&document.root) {
                            self.message = error;
                            return None;
                        }
                    }
                }
            } else if !self.save() {
                return None;
            }
        }
        let leave = self.pending_leave.take()?;
        match &leave {
            Leave::CloseDocument(path) => {
                if let Some(index) = self.documents.iter().position(|d| &d.path == path) {
                    self.remove_document(index, save);
                }
            }
            Leave::Project(_) => {
                self.documents.clear();
                self.active_document = None;
                self.editor = None;
                self.stop_media();
            }
            _ => {
                self.capture_active_document();
                self.editor = None;
            }
        }
        Some(leave)
    }
    pub(super) fn cancel_leave(&mut self) {
        if let Some(Leave::Project(root)) = self.pending_leave.take() {
            self.blocked_project = Some(root);
        }
    }
    pub(super) fn refresh(&mut self) {
        if self.dirty() {
            self.pending_leave = Some(Leave::Refresh);
            return;
        }
        let path = self
            .preview_path
            .clone()
            .unwrap_or_else(|| self.directory.clone());
        let preview = self.preview_path.is_some();
        self.restore = self
            .entries
            .get(self.selected)
            .map(|entry| entry.path.clone());
        self.load(path, preview);
    }
    pub(super) fn back(&mut self) {
        if self.dirty() {
            self.pending_leave = Some(Leave::Back);
            return;
        }
        self.capture_active_document();
        self.active_document = None;
        self.editor = None;
        self.stop_media();
        self.cancel();
        self.message.clear();
        if self.preview_path.take().is_some() {
            self.preview = None;
            self.scroll = 0;
            self.horizontal = 0;
            if self.entries.is_empty() {
                self.load(self.directory.clone(), false);
            }
        } else if self.directory != self.root {
            let child = self.directory.clone();
            if let Some(parent) = child.parent() {
                self.restore = Some(child.clone());
                self.load(parent.to_path_buf(), false);
            }
        }
    }
    pub(super) fn show_explorer(&mut self) {
        self.capture_active_document();
        self.active_document = None;
        self.editor = None;
        self.stop_media();
        self.preview = None;
        self.preview_path = None;
        self.scroll = 0;
        self.horizontal = 0;
        self.message.clear();
        self.load(self.directory.clone(), false);
    }
}
#[cfg(test)]
mod editor_tests {
    use super::*;
    use std::fs;
    #[test]
    fn read_errors_identify_path_and_permission_recovery() {
        let path = Path::new("/project/private");
        let denied = file_read_error(path, std::io::ErrorKind::PermissionDenied.into());
        assert!(denied.contains(&path.display().to_string()));
        assert!(denied.contains(&i18n::tr("right.file_access_denied", "没有权限读取此路径")));
        assert!(denied.contains(&i18n::tr(
            "right.file_access_help",
            "请检查目录权限及终端应用的文件访问授权，恢复访问后点击刷新（r）。",
        )));
        let missing = file_read_error(path, std::io::ErrorKind::NotFound.into());
        assert!(missing.contains(&path.display().to_string()));
        assert!(missing.contains(&i18n::tr("right.file_read_failed", "无法读取此路径")));
        let root = tempfile::tempdir().unwrap();
        let missing_path = root.path().join("missing");
        let error =
            read_file_data_cancelled(root.path(), &missing_path, false, &CancelToken::new(), None)
                .err()
                .unwrap();
        assert!(error.contains(&missing_path.display().to_string()));
    }
    #[test]
    fn external_changes_can_be_compared_kept_and_reloaded_without_stale_overwrite() {
        let (root, mut files) = opened(b"original\n");
        let path = root.path().join("example.rs");
        files.register_active_document(path.clone());
        files.editor.as_mut().unwrap().insert("draft ");
        fs::write(&path, "external\n").unwrap();
        assert!(!files.save());
        let wait = |files: &mut Files| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while files.pending_compare {
                files.sync(root.path());
                assert!(std::time::Instant::now() < deadline);
                thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        wait(&mut files);
        let comparison = files.comparison.as_ref().unwrap();
        assert!(
            comparison
                .lines
                .iter()
                .any(|line| line == "-draft original")
        );
        assert!(comparison.lines.iter().any(|line| line == "+external"));
        assert_eq!(files.editor.as_ref().unwrap().text(), "draft original\n");
        files.comparison = None;
        assert!(files.dirty());
        files.compare_disk();
        wait(&mut files);
        fs::write(&path, "newer\n").unwrap();
        files.reload_compared();
        assert!(files.pending_compare);
        assert!(files.dirty());
        wait(&mut files);
        files.reload_compared();
        assert_eq!(files.editor.as_ref().unwrap().text(), "newer\n");
        assert!(!files.dirty());
        assert_eq!(fs::read_to_string(&path).unwrap(), "newer\n");
        assert_eq!(
            files.documents[0].editor.as_ref().unwrap().text(),
            "newer\n"
        );
        assert!(
            comparison_lines("a", "a\n")
                .iter()
                .any(|line| line.contains("末尾换行"))
        );
    }
    #[test]
    fn find_replace_layout_keeps_tabs_code_and_utf8_input_cursor_visible() {
        use ratatui::{Terminal, backend::TestBackend};
        let (_root, mut files) = opened("中文 match match\nsecond".as_bytes());
        files.register_active_document(files.preview_path.clone().unwrap());
        let mut panel = RightPanel::default();
        panel.files = files;
        panel.focused = true;
        let editor = panel.files.editor.as_mut().unwrap();
        editor.find_open(true);
        for ch in "match".chars() {
            editor.find_key(crossterm::event::KeyEvent::new(
                KeyCode::Char(ch),
                KeyModifiers::NONE,
            ));
        }
        editor.find_key(crossterm::event::KeyEvent::new(
            KeyCode::Tab,
            KeyModifiers::NONE,
        ));
        for ch in "很长的中文替换内容🙂".repeat(5).chars() {
            editor.find_key(crossterm::event::KeyEvent::new(
                KeyCode::Char(ch),
                KeyModifiers::NONE,
            ));
        }
        use ratatui::style::Modifier;
        for (width, theme) in [12, 24, 44, 100].into_iter().flat_map(|width| {
            [Theme::plain(), Theme::dark(), Theme::light()]
                .into_iter()
                .map(move |theme| (width, theme))
        }) {
            let mut terminal = Terminal::new(TestBackend::new(width, 18)).unwrap();
            let mut hits = vec![];
            let mut content = None;
            terminal
                .draw(|frame| {
                    content = panel.draw_files(
                        frame,
                        None,
                        Rect::new(0, 0, width, 18),
                        &mut hits,
                        true,
                        false,
                        theme,
                    );
                })
                .unwrap();
            let code = content.unwrap();
            assert_eq!(code.y, 4);
            let cursor = terminal.get_cursor_position().unwrap();
            assert_eq!(cursor.y, 3);
            assert!(cursor.x < width);
            assert!(
                hits.iter()
                    .any(|(_, action)| matches!(action, Action::Document(_)))
            );
            let buffer = terminal.backend().buffer();
            assert_eq!(buffer[(code.x, 2)].symbol(), "找");
            assert_eq!(buffer[(code.x, 3)].symbol(), "替");
            let first = &buffer[(code.x + 7, code.y)];
            assert_eq!(first.symbol(), "m");
            if theme.bg_select == ratatui::style::Color::Reset {
                assert!(first.modifier.contains(Modifier::REVERSED));
            } else {
                assert_eq!(first.bg, theme.amber);
            }
            if width >= 24 {
                let second = &buffer[(code.x + 13, code.y)];
                assert_eq!(second.symbol(), "m");
                if theme.bg_select == ratatui::style::Color::Reset {
                    assert!(second.modifier.contains(Modifier::UNDERLINED));
                } else {
                    assert_eq!(second.bg, theme.bg_select);
                }
            }
        }
    }
    #[test]
    fn content_result_opens_document_at_matching_line() {
        let (root, files) = opened(b"original");
        let path = root.path().join("other.rs");
        fs::write(&path, "first\nsecond\nneedle here").unwrap();
        let path = std::fs::canonicalize(&path).unwrap();
        let mut panel = RightPanel::default();
        panel.files = files;
        let mut picker = DocumentPicker::search(&panel.files);
        picker.query = "needle".into();
        picker.submit(&panel.files);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while picker.search_running() {
            picker.sync();
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(picker.results.len(), 1);
        panel.document_picker = Some(picker);
        panel.open_picked_document(0);
        while panel.files.editor.is_none() {
            panel.files.sync(root.path());
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(panel.files.preview_path, Some(path));
        assert_eq!(panel.files.editor.as_ref().unwrap().position(), (2, 0));
        assert_eq!(panel.files.scroll, 2);
    }
    fn opened(text: &[u8]) -> (tempfile::TempDir, Files) {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("example.rs");
        fs::write(&path, text).unwrap();
        let FileData::Document {
            preview,
            editor,
            reason,
        } = read_file_data_cancelled(root.path(), &path, true, &CancelToken::new(), None).unwrap()
        else {
            panic!("expected document")
        };
        let mut files = Files::new();
        files.root = root.path().into();
        files.directory = root.path().into();
        files.preview_path = Some(path);
        files.preview = Some(preview);
        files.editor = editor;
        files.message = reason;
        (root, files)
    }
    #[test]
    fn tree_expansion_preserves_document_and_cancels_stale_children() {
        let (root, mut files) = opened(b"hello");
        let root_path = std::fs::canonicalize(root.path()).unwrap();
        let path = root_path.join("example.rs");
        files.root = root_path.clone();
        files.directory = root_path.clone();
        files.preview_path = Some(path.clone());
        files.register_active_document(path.clone());
        files.editor.as_mut().unwrap().insert("draft");
        files.scroll = 5;
        let folder = root.path().join("folder");
        let nested = folder.join("nested");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("child.rs"), "child").unwrap();
        let folder = folder.canonicalize().unwrap();
        let nested = nested.canonicalize().unwrap();
        files.entries = vec![FileEntry {
            path: folder.clone(),
            directory: true,
        }];
        let wait = |files: &mut Files| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while files.pending_tree.is_some() {
                files.sync(&root_path);
                assert!(
                    std::time::Instant::now() < deadline,
                    "tree reader timed out"
                );
                thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        files.open_in_explorer(0);
        wait(&mut files);
        assert_eq!(files.entries[1].path, nested);
        assert!(files.expanded.contains(&folder));
        files.open_in_explorer(1);
        wait(&mut files);
        assert_eq!(files.entries[2].path, nested.join("child.rs"));
        files.selected = 0;
        files.tree_horizontal(true);
        assert_eq!(files.selected, 1);
        files.tree_horizontal(true);
        assert_eq!(files.selected, 2);
        files.tree_horizontal(false);
        assert_eq!(files.selected, 1);
        files.tree_horizontal(false);
        assert_eq!(files.entries.len(), 2);
        files.tree_horizontal(false);
        assert_eq!(files.selected, 0);
        files.open_in_explorer(0);
        assert_eq!(files.entries.len(), 1);
        assert!(files.expanded.is_empty());
        files.open_in_explorer(0);
        wait(&mut files);
        files.open_in_explorer(1);
        files.open_in_explorer(0);
        files.sync(&root_path);
        assert_eq!(files.entries.len(), 1);
        assert!(files.pending_tree.is_none());
        assert_eq!(
            files
                .preview_path
                .as_ref()
                .and_then(|p| p.canonicalize().ok()),
            Some(path.clone())
        );
        assert_eq!(files.active_document, Some(0));
        assert_eq!(files.scroll, 5);
        assert_eq!(files.editor.as_ref().unwrap().text(), "drafthello");
        files
            .editor
            .as_mut()
            .unwrap()
            .key(crossterm::event::KeyEvent::new(
                KeyCode::Char('z'),
                KeyModifiers::CONTROL,
            ));
        assert_eq!(files.editor.as_ref().unwrap().text(), "hello");
    }
    #[test]
    fn explorer_navigation_clamps_empty_and_nonempty_lists() {
        use crossterm::event::KeyCode;

        let mut files = Files::new();
        files.navigate_explorer(KeyCode::Down);
        files.navigate_explorer(KeyCode::End);
        assert_eq!(files.selected, 0);

        files.entries = (0..3)
            .map(|index| FileEntry {
                path: PathBuf::from(format!("file-{index}")),
                directory: false,
            })
            .collect();
        files.navigate_explorer(KeyCode::Down);
        files.navigate_explorer(KeyCode::Down);
        files.navigate_explorer(KeyCode::Down);
        assert_eq!(files.selected, 2);
        files.navigate_explorer(KeyCode::Up);
        assert_eq!(files.selected, 1);
        files.navigate_explorer(KeyCode::Home);
        assert_eq!(files.selected, 0);
        files.navigate_explorer(KeyCode::End);
        assert_eq!(files.selected, 2);
        files.navigate_explorer(KeyCode::Up);
        assert_eq!(files.selected, 1);
    }
    #[test]
    fn only_complete_utf8_text_is_editable() {
        for bytes in [vec![b'a'; 65537], vec![0, 1], vec![0xff, b'a']] {
            let (_root, files) = opened(&bytes);
            assert!(files.editor.is_none());
            assert!(files.message.contains("只读"));
        }
        let (_root, files) = opened(b"");
        assert_eq!(files.editor.as_ref().unwrap().text(), "");
    }
    #[test]
    fn loading_another_file_preserves_active_draft_and_undo() {
        let (root, mut files) = opened(b"hello");
        let path = root.path().join("example.rs");
        files.register_active_document(path.clone());
        files.editor.as_mut().unwrap().insert("draft");
        files.load(root.path().join("other.rs"), true);
        assert!(files.activate_path(&path));
        assert_eq!(files.editor.as_ref().unwrap().text(), "drafthello");
        files
            .editor
            .as_mut()
            .unwrap()
            .key(crossterm::event::KeyEvent::new(
                KeyCode::Char('z'),
                KeyModifiers::CONTROL,
            ));
        assert_eq!(files.editor.as_ref().unwrap().text(), "hello");
    }
    #[test]
    fn explorer_keeps_dirty_document_and_last_tab_closes_safely() {
        let (root, mut files) = opened(b"hello");
        let path = root.path().join("example.rs");
        files.register_active_document(path.clone());
        files.editor.as_mut().unwrap().insert("draft");
        files.show_explorer();
        assert!(files.pending_leave.is_none());
        assert!(files.activate_path(&path));
        assert_eq!(files.editor.as_ref().unwrap().text(), "drafthello");
        files.request_close_document(path);
        assert!(files.confirm(false).is_some());
        assert!(files.documents.is_empty());
        assert!(files.active_document.is_none());
    }
    #[test]
    fn closing_dirty_documents_requires_confirmation_and_keeps_other_tabs() {
        let (root, mut files) = opened(b"first");
        let first = root.path().join("example.rs");
        files.register_active_document(first.clone());
        files.editor.as_mut().unwrap().insert("draft ");
        files.capture_active_document();

        let second = root.path().join("second.rs");
        fs::write(&second, "second").unwrap();
        let FileData::Document {
            preview,
            editor,
            reason,
        } = read_file_data_cancelled(root.path(), &second, true, &CancelToken::new(), None)
            .unwrap()
        else {
            panic!("expected document")
        };
        files.preview_path = Some(second.clone());
        files.preview = Some(preview);
        files.editor = editor;
        files.message = reason;
        files.register_active_document(second.clone());

        assert_eq!(files.documents.len(), 2);
        assert!(files.documents[0].editor.as_ref().unwrap().dirty());
        assert!(!files.close_document(0));
        files.request_close_document(first.clone());
        assert!(matches!(files.pending_leave, Some(Leave::CloseDocument(_))));
        assert!(matches!(files.confirm(true), Some(Leave::CloseDocument(_))));
        assert_eq!(files.documents.len(), 1);
        assert_eq!(files.active_document, Some(0));
        assert_eq!(files.preview_path.as_ref(), Some(&second));
        assert_eq!(fs::read_to_string(first).unwrap(), "draft first");
    }

    #[test]
    fn back_cancel_and_project_change_preserve_draft() {
        let (root, mut files) = opened(b"hello");
        files.editor.as_mut().unwrap().insert("draft");
        files.back();
        assert!(files.pending_leave.is_some());
        assert!(files.dirty());
        files.cancel_leave();
        assert!(files.pending_leave.is_none());
        assert!(files.dirty());
        let next = tempfile::tempdir().unwrap();
        files.sync(next.path());
        assert_eq!(files.root, root.path());
        assert!(matches!(files.pending_leave, Some(Leave::Project(_))));
        files.cancel_leave();
        files.sync(next.path());
        assert!(files.pending_leave.is_none());
        assert!(files.dirty());
    }
    #[test]
    fn failed_save_keeps_confirmation_and_draft() {
        let (root, mut files) = opened(b"hello");
        files.editor.as_mut().unwrap().insert("draft");
        files.pending_leave = Some(Leave::Close);
        fs::write(root.path().join("example.rs"), "external").unwrap();
        assert!(files.confirm(true).is_none());
        assert!(files.pending_leave.is_some());
        assert!(files.dirty());
        assert!(matches!(files.confirm(false), Some(Leave::Close)));
        assert_eq!(
            fs::read_to_string(root.path().join("example.rs")).unwrap(),
            "external"
        );
    }
}
