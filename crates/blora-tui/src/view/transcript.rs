// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Transcript projection formatting, caching, and rendering helpers.

use super::*;
use blora_content::AttachmentRef;
use blora_session::{SessionProjection, TranscriptItem};
use ratatui::buffer::Buffer;
use ratatui::text::{Line, Span};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(crate) fn render_transcript(
    frame: &mut Frame<'_>,
    area: Rect,
    model: &FrameModel<'_>,
    theme: &Theme,
    hits: &mut HitMap,
    cache: &mut TranscriptCache,
) {
    let inner = inset(area);
    let (tool_summary_rows, jump_bottom) =
        crate::conversation::render_transcript(frame, inner, model, theme, cache);
    hits.tool_summary_rows = tool_summary_rows;
    hits.transcript_jump_bottom = jump_bottom;
    if model.projection.is_some() && !cache.lines.is_empty() {
        let reveal_active = cache.reveal_active(std::time::Instant::now());
        if !reveal_active || model.text_selection.is_some() {
            let total = cache.lines.len() + usize::from(model.running && !cache.lines.is_empty());
            hits.image_rows
                .extend(cache.visible_image_regions(inner, total, model.scroll));
        }
    }
}

/// Whether reasoning blocks are expanded. Toggled by `/reasoning`.
static SHOW_REASONING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Flip reasoning visibility and return the new state.
pub(crate) fn toggle_reasoning() -> bool {
    !SHOW_REASONING.fetch_xor(true, std::sync::atomic::Ordering::Relaxed)
}

fn show_reasoning() -> bool {
    SHOW_REASONING.load(std::sync::atomic::Ordering::Relaxed)
}

fn line_is_blank(line: &Line<'static>) -> bool {
    line.spans
        .iter()
        .all(|span| span.content.chars().all(char::is_whitespace))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TranscriptCacheKey {
    session_id: String,
    sequence: u64,
    width: usize,
    search: String,
    hide_tools: bool,
    message_roles: bool,
    show_reasoning: bool,
    user_message_tint: bool,
    markdown_block_spacing: bool,
    user_label: String,
    theme: Theme,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BaseCacheKey {
    session_id: String,
    transcript_len: usize,
    transcript_head: u64,
    transcript_tail: u64,
    last_sequence: u64,
    width: usize,
    search: String,
    hide_tools: bool,
    message_roles: bool,
    show_reasoning: bool,
    user_message_tint: bool,
    markdown_block_spacing: bool,
    user_label: String,
    theme: Theme,
}

#[derive(Clone, Debug)]
pub(crate) struct ToolSummaryMark {
    line: usize,
    column: usize,
    width: usize,
    indices: Vec<usize>,
}

pub(super) struct RenderedTranscript {
    pub(super) lines: Vec<Line<'static>>,
    pub(super) marks: Vec<ToolSummaryMark>,
    pub(super) live_visible: bool,
    pub(super) assistant_blocks: Vec<AssistantBlock>,
    /// Kitty image placements occupying line ranges in `lines`.
    pub(super) image_lines: Vec<ImagePlacement>,
    /// Indices of transcript lines whose leading cell is a star spinner that
    /// must be repainted every tick while an interface is streaming in.
    pub(super) ui_spinner_lines: Vec<usize>,
}

#[derive(Clone, Debug)]
pub(crate) struct ImagePlacement {
    pub(crate) start_line: usize,
    pub(crate) end_line: usize,
    /// Leading indentation columns before the image cells.
    pub(crate) offset: usize,
    /// Clickable width override (video covers include their caption row).
    pub(crate) hit_width: Option<usize>,
    pub(crate) image: Arc<crate::terminal_image::RenderedImage>,
    /// Local file and display label for hover bubbles and zoom previews.
    pub(crate) target: ImageTarget,
}

fn hash_attachments(attachments: &[AttachmentRef], hasher: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    for attachment in attachments {
        attachment.id.hash(hasher);
        attachment.kind.hash(hasher);
        attachment.mime.hash(hasher);
        attachment.name.hash(hasher);
        attachment.path.hash(hasher);
        attachment.sha256.hash(hasher);
        attachment.bytes.hash(hasher);
    }
}

const FINGERPRINT_FULL_LIMIT: usize = 512;
const FINGERPRINT_SAMPLE_BYTES: usize = 64;
const FINGERPRINT_SAMPLES: usize = 4;

/// Hash large payloads with a bounded sample so cache validation stays O(1)
/// for multi-megabyte tool outputs while still noticing content edits.
fn hash_bounded_str(text: &str, hasher: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    text.len().hash(hasher);
    if text.len() <= FINGERPRINT_FULL_LIMIT {
        text.hash(hasher);
        return;
    }
    let bytes = text.as_bytes();
    bytes[..FINGERPRINT_SAMPLE_BYTES].hash(hasher);
    bytes[bytes.len() - FINGERPRINT_SAMPLE_BYTES..].hash(hasher);
    let span = bytes.len() - FINGERPRINT_SAMPLE_BYTES * 2;
    for index in 1..=FINGERPRINT_SAMPLES {
        let start = FINGERPRINT_SAMPLE_BYTES + span * index / (FINGERPRINT_SAMPLES + 1);
        bytes[start..start + FINGERPRINT_SAMPLE_BYTES].hash(hasher);
    }
}

fn hash_bounded_opt(text: &Option<String>, hasher: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    match text {
        Some(text) => {
            1u8.hash(hasher);
            hash_bounded_str(text, hasher);
        }
        None => 0u8.hash(hasher),
    }
}

fn transcript_item_fingerprint(item: &TranscriptItem, seed: u64) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    seed.hash(&mut hasher);
    match item {
        TranscriptItem::User {
            text,
            attachments,
            event_id,
            origin,
        } => {
            1u8.hash(&mut hasher);
            hash_bounded_str(text, &mut hasher);
            attachments.len().hash(&mut hasher);
            hash_attachments(attachments, &mut hasher);
            event_id.hash(&mut hasher);
            origin.hash(&mut hasher);
        }
        TranscriptItem::Assistant { text, event_id } => {
            2u8.hash(&mut hasher);
            hash_bounded_str(text, &mut hasher);
            event_id.hash(&mut hasher);
        }
        TranscriptItem::Tool {
            name,
            status,
            event_id,
            arguments,
            output,
            call_id,
            attachments,
        } => {
            3u8.hash(&mut hasher);
            name.hash(&mut hasher);
            status.hash(&mut hasher);
            event_id.hash(&mut hasher);
            hash_bounded_opt(arguments, &mut hasher);
            hash_bounded_opt(output, &mut hasher);
            call_id.hash(&mut hasher);
            attachments.len().hash(&mut hasher);
            hash_attachments(attachments, &mut hasher);
        }
        TranscriptItem::System { summary, event_id } => {
            4u8.hash(&mut hasher);
            hash_bounded_str(summary, &mut hasher);
            event_id.hash(&mut hasher);
        }
        TranscriptItem::Routing {
            from_provider,
            to_provider,
            from_model,
            to_model,
            event_id,
            ..
        } => {
            5u8.hash(&mut hasher);
            from_provider.hash(&mut hasher);
            to_provider.hash(&mut hasher);
            from_model.hash(&mut hasher);
            to_model.hash(&mut hasher);
            event_id.hash(&mut hasher);
        }
        TranscriptItem::Reasoning { text, event_id } => {
            6u8.hash(&mut hasher);
            hash_bounded_str(text, &mut hasher);
            event_id.hash(&mut hasher);
        }
        TranscriptItem::Question {
            request_id,
            question,
            options,
            answer,
            status,
            event_id,
            ..
        } => {
            7u8.hash(&mut hasher);
            request_id.hash(&mut hasher);
            hash_bounded_str(question, &mut hasher);
            options.hash(&mut hasher);
            answer.hash(&mut hasher);
            status.hash(&mut hasher);
            event_id.hash(&mut hasher);
        }
        TranscriptItem::Ui {
            document,
            event_id,
            streaming,
        } => {
            8u8.hash(&mut hasher);
            event_id.hash(&mut hasher);
            streaming.hash(&mut hasher);
            document.revision.hash(&mut hasher);
            document
                .program
                .as_ref()
                .map_or(0, |program| program.source.len())
                .hash(&mut hasher);
        }
    }
    hasher.finish()
}

fn transcript_fingerprints(projection: &SessionProjection) -> (u64, u64) {
    let head = projection.transcript.first().map_or(0, |item| {
        transcript_item_fingerprint(item, 0x6a09_e667_f3bc_c909)
    });
    let tail = projection.transcript.last().map_or(0, |item| {
        transcript_item_fingerprint(item, 0xbb67_ae85_84ca_a73b)
    });
    (head, tail)
}

struct GroupDisplayProjection {
    projection: SessionProjection,
    /// For each item in `projection.transcript`, the corresponding index in the
    /// raw session transcript (`usize::MAX` for synthetic group timeline rows).
    original_index: Vec<usize>,
}

impl std::ops::Deref for GroupDisplayProjection {
    type Target = SessionProjection;

    fn deref(&self) -> &SessionProjection {
        &self.projection
    }
}

/// Build the transcript shown inside a group chat session:
/// - Persisted group messages are shown as per-sender chat bubbles in chronological order,
///   including messages that arrived while the model stayed silent (`[SILENT]`).
/// - Synthetic proactive-wake prompts (`群聊主动唤醒`) and `[SILENT]` markers are hidden.
/// - Tool calls / reasoning from model turns are preserved with their original transcript
///   indices mapped so tool-detail clicks still resolve the right item.
fn group_chat_display_projection(
    projection: &SessionProjection,
    records: &[blora_storage::GroupMessageRecord],
) -> Option<GroupDisplayProjection> {
    use blora_types::group_timeline::{
        is_silent_marker, parse_group_timelines, strip_group_timeline,
    };

    let is_group_session = projection
        .session
        .as_ref()
        .is_some_and(|session| session.mode == Mode::Group);
    if !is_group_session && records.is_empty() {
        return None;
    }

    struct Row {
        original_index: usize,
        timestamp: Option<chrono::DateTime<chrono::Utc>>,
        seq_order: usize,
        is_assistant_reply: bool,
        item: TranscriptItem,
    }

    let mut rows: Vec<Row> = Vec::new();
    let mut seq_order = 0usize;
    let mut fallback_counter = 0u32;

    for (idx, item) in projection.transcript.iter().enumerate() {
        match item {
            TranscriptItem::User { text, origin, .. } if origin.is_user() => {
                let is_wake_prompt =
                    text.contains("群聊主动唤醒") || text.contains("请根据 <group-timeline>");
                let entries = if records.is_empty() {
                    parse_group_timelines(text)
                } else {
                    Vec::new()
                };
                let stripped = if is_wake_prompt && !records.is_empty() {
                    String::new()
                } else {
                    strip_group_timeline(text)
                };
                if records.is_empty() {
                    for entry in &entries {
                        fallback_counter += 1;
                        let time_label = entry
                            .timestamp
                            .map(|ts| ts.with_timezone(&chrono::Local).format("%H:%M").to_string())
                            .unwrap_or_default();
                        let body = if time_label.is_empty() {
                            entry.content.clone()
                        } else {
                            format!("`{time_label}`  {}", entry.content)
                        };
                        let row_item = if entry.is_bot {
                            TranscriptItem::Assistant {
                                text: entry.content.clone(),
                                event_id: event_id_for_key(&format!("fallback-{fallback_counter}")),
                            }
                        } else {
                            let meta = blora_types::im_sender::ImSenderMeta {
                                name: entry.sender_name.clone(),
                                id: entry.sender_id.clone(),
                                platform: String::new(),
                                chat_type: "group".to_owned(),
                                dm_authorized: false,
                                is_owner: false,
                                guide: None,
                                sender_role: None,
                                chat_name: None,
                                chat_member_count: None,
                            };
                            TranscriptItem::User {
                                text: blora_types::im_sender::encode_prompt(&meta, &body),
                                attachments: Vec::new(),
                                event_id: event_id_for_key(&format!("fallback-{fallback_counter}")),
                                origin: blora_session::UserInputOrigin::User,
                            }
                        };
                        seq_order += 1;
                        rows.push(Row {
                            original_index: usize::MAX,
                            timestamp: entry.timestamp,
                            seq_order,
                            is_assistant_reply: entry.is_bot,
                            item: row_item,
                        });
                    }
                }
                if is_wake_prompt {
                    continue;
                }
                // Preserve non-wake envelope messages (e.g. user typed directly in this session).
                if let Some(segments) = blora_types::im_sender::split_envelope_segments(&stripped)
                    .filter(|s| !s.is_empty())
                {
                    for (meta, body) in segments {
                        if !body.trim().is_empty() {
                            seq_order += 1;
                            rows.push(Row {
                                original_index: idx,
                                timestamp: None,
                                seq_order,
                                is_assistant_reply: false,
                                item: TranscriptItem::User {
                                    text: blora_types::im_sender::encode_prompt(&meta, &body),
                                    attachments: Vec::new(),
                                    event_id: event_id_for_key(&format!("env-{idx}-{}", meta.id)),
                                    origin: *origin,
                                },
                            });
                        }
                    }
                } else if records.is_empty() && entries.is_empty() && !stripped.trim().is_empty() {
                    seq_order += 1;
                    rows.push(Row {
                        original_index: idx,
                        timestamp: None,
                        seq_order,
                        is_assistant_reply: false,
                        item: item.clone(),
                    });
                }
            }
            TranscriptItem::Assistant { text, .. } => {
                let clean = strip_group_timeline(text);
                if clean.is_empty() || is_silent_marker(&clean) {
                    continue;
                }
                seq_order += 1;
                rows.push(Row {
                    original_index: idx,
                    timestamp: None,
                    seq_order,
                    is_assistant_reply: true,
                    item: item.clone(),
                });
            }
            _ => {
                seq_order += 1;
                rows.push(Row {
                    original_index: idx,
                    timestamp: None,
                    seq_order,
                    is_assistant_reply: false,
                    item: item.clone(),
                });
            }
        }
    }

    for record in records {
        let is_bot = record.sender_id == "bot"
            || record.sender_name.as_deref() == Some("Blora")
            || record.sender_role.as_deref() == Some("bot");
        let content = record.content.replace("\r\n", "\n");
        if content.trim().is_empty() || (is_bot && is_silent_marker(&content)) {
            continue;
        }
        let record_attachments: Vec<AttachmentRef> = {
            let raw = record.attachments.trim();
            if raw.is_empty() || raw == "[]" {
                Vec::new()
            } else {
                serde_json::from_str(raw).unwrap_or_default()
            }
        };
        seq_order += 1;
        let ts = record.timestamp;
        let row_item = if is_bot {
            TranscriptItem::Assistant {
                text: content,
                event_id: event_id_for_key(&format!("bot-{}", record.id)),
            }
        } else {
            let sender_name = record
                .sender_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&record.sender_id)
                .to_owned();
            let meta = blora_types::im_sender::ImSenderMeta {
                name: sender_name,
                id: record.sender_id.clone(),
                platform: String::new(),
                chat_type: "group".to_owned(),
                dm_authorized: false,
                is_owner: false,
                guide: None,
                sender_role: record.sender_role.clone(),
                chat_name: None,
                chat_member_count: None,
            };
            let local_time = ts.with_timezone(&chrono::Local).format("%H:%M").to_string();
            let body = format!("`{local_time}`  {content}");
            TranscriptItem::User {
                text: blora_types::im_sender::encode_prompt(&meta, &body),
                attachments: record_attachments,
                event_id: event_id_for_key(&format!("gm-{}", record.id)),
                origin: blora_session::UserInputOrigin::User,
            }
        };
        rows.push(Row {
            original_index: usize::MAX,
            timestamp: Some(ts),
            seq_order,
            is_assistant_reply: is_bot,
            item: row_item,
        });
    }

    // Stable sort: rows with timestamps sort by timestamp; undated model rows keep relative
    // order and sit between adjacent dated group records according to their position.
    // Concretely: date each undated model row with the timestamp of the most recent dated row
    // that precedes it (or the first dated row minus 1s if none), preserving model step order.
    let first_ts = rows.iter().filter_map(|r| r.timestamp).min();
    let mut last_ts = first_ts.map(|t| t - chrono::Duration::milliseconds(500));
    for row in &mut rows {
        if let Some(ts) = row.timestamp {
            last_ts = Some(ts);
        } else {
            row.timestamp = last_ts;
        }
    }
    rows.sort_by_key(|row| (row.timestamp, row.seq_order));

    // Deduplicate assistant replies that were persisted into the bot timeline records:
    // if a persisted bot record has the same (trimmed) text as an assistant reply, prefer the
    // persisted record (already rendered in order).
    let bot_texts: HashSet<String> = records
        .iter()
        .filter(|r| {
            r.sender_id == "bot"
                || r.sender_name.as_deref() == Some("Blora")
                || r.sender_role.as_deref() == Some("bot")
        })
        .map(|r| r.content.trim().to_owned())
        .collect();
    if !bot_texts.is_empty() {
        rows.retain(|row| {
            !(row.original_index != usize::MAX
                && row.is_assistant_reply
                && match &row.item {
                    TranscriptItem::Assistant { text, .. } => {
                        bot_texts.contains(strip_group_timeline(text).trim())
                    }
                    _ => false,
                })
        });
    }

    // When only synthetic assistant turns existed and no group rows survived, keep normal view.
    if rows.is_empty() {
        return None;
    }

    // Interleave non-group rows (e.g. tool calls, reasoning, assistant replies) close to the group
    // messages of their turn by stable seq_order; group rows themselves already sort by time.
    let mut full = projection.clone();
    full.transcript = rows.iter().map(|r| r.item.clone()).collect();
    let original_index = rows.iter().map(|r| r.original_index).collect();
    Some(GroupDisplayProjection {
        projection: full,
        original_index,
    })
}

fn event_id_for_key(key: &str) -> blora_types::EventId {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut h);
    let hash = h.finish();
    let hex = format!("{:016x}{:016x}", hash, hash ^ 0x9e3779b97f4a7c15);
    blora_types::EventId::parse(format!("evt_{hex}"))
        .unwrap_or_else(|_| blora_types::EventId::generate())
}

/// Cached transcript layout. `tick` repaints only the trailing spinner.
#[derive(Default)]
pub(crate) struct TranscriptCache {
    key: Option<Box<TranscriptCacheKey>>,
    base_key: Option<BaseCacheKey>,
    base_lines: Vec<Line<'static>>,
    base_marks: Vec<ToolSummaryMark>,
    base_blocks: Vec<AssistantBlock>,
    live_render_state: crate::markdown::RenderState,
    live_text: String,
    live_key: String,
    live_grapheme_count: usize,
    unit_cache: UnitRenderCache,
    last_sequence: u64,
    pub(crate) lines: Vec<Line<'static>>,
    pub(crate) marks: Vec<ToolSummaryMark>,
    pub(crate) live_visible: bool,
    base_image_lines: Vec<ImagePlacement>,
    image_lines: Vec<ImagePlacement>,
    protocol: Option<crate::terminal_image::ImageProtocol>,
    inline_video: Option<crate::video::InlineVideoMode>,
    transmitted_images: HashMap<u32, (usize, usize)>,
    ui_spinner_lines: Vec<usize>,
    assistant_blocks: Vec<AssistantBlock>,
    reveal: RevealState,
    rebuilds: u64,
    group_timeline: Vec<blora_storage::GroupMessageRecord>,
    group_timeline_key: u64,
    group_mode_active: bool,
    /// Snapshot of the trailing reasoning item captured by the last base render,
    /// used to throttle full transcript rebuilds while reasoning streams.
    last_reasoning_tail: Option<(usize, String)>,
    last_reasoning_render_at: Option<Instant>,
}

impl TranscriptCache {
    /// Attach the persisted group timeline for the currently selected group
    /// session. Records are merged with the session's model turns at render time.
    pub(crate) fn set_group_timeline(&mut self, records: Vec<blora_storage::GroupMessageRecord>) {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        records.len().hash(&mut hasher);
        if let (Some(first), Some(last)) = (records.first(), records.last()) {
            first.seq.hash(&mut hasher);
            last.seq.hash(&mut hasher);
            last.content.hash(&mut hasher);
        }
        let key = hasher.finish();
        if self.group_timeline_key != key || self.group_timeline != records {
            self.group_timeline = records;
            self.group_timeline_key = key;
            self.key = None;
            self.base_key = None;
        }
    }

    pub(crate) fn clear_group_timeline(&mut self) {
        if !self.group_timeline.is_empty() {
            self.group_timeline.clear();
            self.group_timeline_key = 0;
            self.key = None;
            self.base_key = None;
        }
    }

    #[cfg(test)]
    pub(super) fn rebuilds(&self) -> u64 {
        self.rebuilds
    }

    #[cfg(test)]
    pub(super) fn unit_cache_stats(&self) -> (u64, u64, u64) {
        let (hits, misses) = self.unit_cache.stats();
        (hits, misses, self.unit_cache.clears())
    }

    pub(crate) fn ensure(
        &mut self,
        projection: &SessionProjection,
        session_id: &str,
        search: Option<&str>,
        hide_tools: bool,
        message_roles: bool,
        width: usize,
        user_label: &str,
        theme: &Theme,
    ) {
        self.ensure_with_workspace(
            projection,
            Path::new("."),
            session_id,
            search,
            hide_tools,
            message_roles,
            width,
            user_label,
            theme,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ensure_with_workspace(
        &mut self,
        projection: &SessionProjection,
        workspace: &Path,
        session_id: &str,
        search: Option<&str>,
        hide_tools: bool,
        message_roles: bool,
        width: usize,
        user_label: &str,
        theme: &Theme,
    ) {
        let protocol = crate::settings::image_protocol();
        let inline_video = crate::settings::inline_video_mode();
        let mut media_changed = false;
        if self.protocol != Some(protocol) {
            self.transmitted_images.clear();
            self.protocol = Some(protocol);
            media_changed = true;
        }
        if self.inline_video != Some(inline_video) {
            self.transmitted_images.clear();
            self.inline_video = Some(inline_video);
            media_changed = true;
        }
        if media_changed {
            self.key = None;
            self.base_key = None;
        }
        let sequence = projection
            .last_sequence
            .wrapping_add((self.group_timeline.len() as u64) << 32)
            .wrapping_add(projection.transcript.len() as u64);
        let live = projection.live_assistant().unwrap_or("");
        let group_mode_active = projection
            .session
            .as_ref()
            .is_some_and(|session| session.mode == Mode::Group);
        let group_mode_changed = group_mode_active != self.group_mode_active;
        let search_text = search.unwrap_or("");
        let show_reasoning = show_reasoning();
        let user_message_tint = crate::settings::user_message_tint();
        let markdown_block_spacing = crate::settings::markdown_block_spacing();
        let key_changed = group_mode_changed
            || self.key.as_deref().is_some_and(|key| {
                key.session_id != session_id
                    || key.width != width
                    || key.search != search_text
                    || key.hide_tools != hide_tools
                    || key.message_roles != message_roles
                    || key.show_reasoning != show_reasoning
                    || key.user_message_tint != user_message_tint
                    || key.markdown_block_spacing != markdown_block_spacing
                    || key.user_label != user_label
                    || key.theme != *theme
            });
        let transcript_len = projection.transcript.len();
        let (transcript_head, transcript_tail) = transcript_fingerprints(projection);
        let base_changed = group_mode_changed
            || self.base_key.as_ref().is_none_or(|key| {
                key.session_id != session_id
                    || key.transcript_len != transcript_len
                    || key.transcript_head != transcript_head
                    || key.transcript_tail != transcript_tail
                    || key.last_sequence > sequence
                    || key.width != width
                    || key.search != search_text
                    || key.hide_tools != hide_tools
                    || key.message_roles != message_roles
                    || key.show_reasoning != show_reasoning
                    || key.user_message_tint != user_message_tint
                    || key.markdown_block_spacing != markdown_block_spacing
                    || key.user_label != user_label
                    || key.theme != *theme
            });
        let reasoning_tail_extended = !key_changed
            && self.base_key.as_ref().is_some_and(|key| {
                key.session_id == session_id
                    && key.transcript_len == transcript_len
                    && key.transcript_head == transcript_head
                    && key.last_sequence <= sequence
                    && key.width == width
                    && key.search == search_text
                    && key.hide_tools == hide_tools
                    && key.message_roles == message_roles
                    && key.show_reasoning == show_reasoning
                    && key.user_message_tint == user_message_tint
                    && key.markdown_block_spacing == markdown_block_spacing
                    && key.user_label == user_label
                    && key.theme == *theme
            })
            && self
                .last_reasoning_tail
                .as_ref()
                .is_some_and(|(len, previous)| {
                    *len == transcript_len
                        && projection.transcript.last().is_some_and(|item| match item {
                            TranscriptItem::Reasoning { text, .. } => {
                                text.len() > previous.len() && text.starts_with(previous)
                            }
                            _ => false,
                        })
                });
        if reasoning_tail_extended
            && self.live_text == live
            && self
                .last_reasoning_render_at
                .is_some_and(|at| at.elapsed() < Duration::from_millis(120))
        {
            return;
        }
        let live_key = format!("live:{session_id}");
        let only_streaming_delta = !key_changed
            && !base_changed
            && self.live_key == live_key
            && self.live_text != live
            && (sequence == self.last_sequence || live.starts_with(&self.live_text));
        if only_streaming_delta {
            self.rebuild_live_tail(live, &live_key, width, message_roles, search, theme);
            if let Some(key) = self.key.as_mut() {
                key.sequence = sequence;
            }
            self.last_sequence = sequence;
            self.rebuilds += 1;
            return;
        }
        let hit = self
            .key
            .as_deref()
            .is_some_and(|key| key.sequence == sequence)
            && !key_changed
            && !base_changed
            && self.live_text == live;
        if hit {
            return;
        }
        let effective = group_chat_display_projection(projection, &self.group_timeline);
        let (render_projection, orig_index_map): (&SessionProjection, &[usize]) = match &effective {
            Some(g) => (&g.projection, &g.original_index),
            None => (projection, &[]),
        };
        let rendered = transcript_lines_cached(
            render_projection,
            search,
            hide_tools,
            message_roles,
            width,
            user_label,
            theme,
            workspace,
            protocol,
            Some(&mut self.unit_cache),
            orig_index_map,
        );
        let live_visible = rendered.live_visible;
        let mut lines = rendered.lines;
        let mut marks = rendered.marks;
        let mut blocks = rendered.assistant_blocks;
        if let Some(last) = blocks.last()
            && last.live
        {
            lines.truncate(last.start_line);
            if lines.last().is_some_and(line_is_blank) {
                lines.pop();
            }
            let live_text = last.text.clone();
            let live_key = last.key.clone();
            self.live_grapheme_count = last.grapheme_count;
            blocks.pop();
            self.live_text = live_text;
            self.live_key = live_key;
        } else {
            self.live_text.clear();
            self.live_key.clear();
            self.live_grapheme_count = 0;
        }
        self.ui_spinner_lines = rendered.ui_spinner_lines;
        let image_lines = rendered.image_lines;
        self.base_lines = std::mem::take(&mut lines);
        self.base_marks = std::mem::take(&mut marks);
        self.base_blocks = std::mem::take(&mut blocks);
        self.base_image_lines = image_lines
            .into_iter()
            .filter(|placement| placement.end_line <= self.base_lines.len())
            .collect();
        self.image_lines.clone_from(&self.base_image_lines);
        self.live_render_state = crate::markdown::RenderState::default();
        self.lines.clone_from(&self.base_lines);
        self.marks.clone_from(&self.base_marks);
        self.assistant_blocks.clone_from(&self.base_blocks);
        if !self.live_text.is_empty() {
            let live = self.live_text.clone();
            let live_key = self.live_key.clone();
            self.rebuild_live_tail(&live, &live_key, width, message_roles, search, theme);
        }
        self.live_visible = live_visible;
        self.base_key = Some(BaseCacheKey {
            session_id: session_id.to_owned(),
            transcript_len,
            transcript_head,
            transcript_tail,
            last_sequence: sequence,
            width,
            search: search_text.to_owned(),
            hide_tools,
            message_roles,
            show_reasoning,
            user_message_tint,
            markdown_block_spacing,
            user_label: user_label.to_owned(),
            theme: *theme,
        });
        self.last_sequence = sequence;
        self.group_mode_active = group_mode_active;
        self.last_reasoning_tail = match projection.transcript.last() {
            Some(TranscriptItem::Reasoning { text, .. }) => Some((transcript_len, text.clone())),
            _ => None,
        };
        self.last_reasoning_render_at = Some(Instant::now());
        self.key = Some(Box::new(TranscriptCacheKey {
            session_id: session_id.to_owned(),
            sequence,
            width,
            search: search_text.to_owned(),
            hide_tools,
            message_roles,
            show_reasoning,
            user_message_tint,
            markdown_block_spacing,
            user_label: user_label.to_owned(),
            theme: *theme,
        }));
        self.rebuilds += 1;
    }

    fn rebuild_live_tail(
        &mut self,
        live: &str,
        live_key: &str,
        width: usize,
        message_roles: bool,
        search: Option<&str>,
        theme: &Theme,
    ) {
        let previous_graphemes = self.live_grapheme_count;
        let extends_previous = live.starts_with(&self.live_text);
        let grapheme_count = if live.is_empty() {
            0
        } else if extends_previous {
            let previous_text = self.live_text.as_str();
            let suffix = &live[previous_text.len()..];
            if suffix.is_empty() {
                previous_graphemes
            } else if previous_graphemes == 0 {
                suffix.graphemes(true).count()
            } else {
                let last = previous_text.graphemes(true).next_back().unwrap_or("");
                let boundary = &live[previous_text.len() - last.len()..];
                previous_graphemes - 1 + boundary.graphemes(true).count()
            }
        } else {
            live.graphemes(true).count()
        };
        self.live_grapheme_count = grapheme_count;
        self.lines.truncate(self.base_lines.len());
        self.marks.truncate(self.base_marks.len());
        self.assistant_blocks.truncate(self.base_blocks.len());
        self.image_lines.clone_from(&self.base_image_lines);
        if !extends_previous {
            self.live_render_state = crate::markdown::RenderState::default();
        }
        self.live_text.clear();
        self.live_key.clear();
        if live.is_empty() {
            self.live_visible = false;
            return;
        }
        let needle = search.map(str::to_lowercase);
        let show = needle
            .as_deref()
            .is_none_or(|needle| live.to_lowercase().contains(needle));
        self.live_visible = show;
        if !show {
            self.live_key.push_str(live_key);
            self.live_text.push_str(live);
            return;
        }
        if !self.lines.is_empty() {
            self.lines.push(Line::default());
        }
        let start_line = self.lines.len();
        push_block_incremental(
            &mut self.lines,
            &mut self.live_render_state,
            "blora",
            theme.sage,
            live,
            width,
            needle.as_deref(),
            message_roles,
            theme,
        );
        self.assistant_blocks.push(AssistantBlock {
            start_line,
            body_start_line: assistant_body_start_line(start_line, message_roles),
            end_line: self.lines.len(),
            text: live.to_owned(),
            grapheme_count,
            key: live_key.to_owned(),
            live: true,
            body_column: assistant_body_column(width),
        });
        self.live_key.push_str(live_key);
        self.live_text.push_str(live);
    }

    #[cfg(test)]
    pub(crate) fn render_in(
        &mut self,
        frame: &mut Frame<'_>,
        inner: Rect,
        model: &FrameModel<'_>,
        theme: &Theme,
    ) -> Vec<(Rect, Vec<usize>)> {
        self.render_with_reduce_motion(frame, inner, model, theme, model.reduce_motion)
            .0
    }

    pub(crate) fn render_with_reduce_motion(
        &mut self,
        frame: &mut Frame<'_>,
        inner: Rect,
        model: &FrameModel<'_>,
        theme: &Theme,
        reduce_motion: bool,
    ) -> (Vec<(Rect, Vec<usize>)>, Option<Rect>) {
        let width = inner.width.saturating_sub(2).max(8) as usize;
        let session_id = model
            .projection
            .and_then(|projection| projection.session.as_ref())
            .map(|session| session.id.as_str())
            .unwrap_or_default();
        if let Some(projection) = model.projection {
            self.ensure_with_workspace(
                projection,
                model.workspace,
                &session_id,
                model.search,
                model.hide_tools,
                model.message_roles,
                width,
                model.user_label,
                theme,
            );
        }
        let show_cached = model.projection.is_some() && !self.lines.is_empty();
        let spinner = show_cached && model.running;
        let line_count = if show_cached {
            self.lines.len() + usize::from(spinner)
        } else {
            0
        };
        let start_row = if show_cached {
            window_start(line_count, inner.height as usize, model.scroll)
        } else {
            0
        };
        if show_cached {
            let reveal_now = Instant::now();
            self.reveal.advance(
                &session_id,
                &self.assistant_blocks,
                reveal_now,
                reduce_motion,
            );
            if model.text_selection.is_none() && !self.reveal.reveal_active(reveal_now) {
                render_cached_transcript(
                    frame,
                    inner,
                    &self.lines,
                    spinner.then_some(model.tick),
                    line_count,
                    model.scroll,
                    theme,
                    if self.ui_spinner_lines.is_empty() {
                        None
                    } else {
                        Some((&self.ui_spinner_lines[..], model.tick))
                    },
                );
                let jump_bottom =
                    render_transcript_scrollbar(frame, inner, line_count, model.scroll, theme);
                return (
                    tool_summary_hit_rows(&self.marks, line_count, inner, model.scroll),
                    jump_bottom,
                );
            }
        }

        let mut visible = if show_cached {
            transcript_window(
                &self.lines,
                spinner.then(|| spinner_line(model.tick, theme)),
                inner.height as usize,
                model.scroll,
            )
        } else {
            welcome_lines(inner.width as usize, inner.height as usize, theme)
        };
        if show_cached {
            let reveal_now = Instant::now();
            if self.reveal.reveal_active(reveal_now) {
                let counts = self.reveal.counts(
                    &session_id,
                    &self.assistant_blocks,
                    reveal_now,
                    reduce_motion,
                );
                for (block_index, count) in counts.into_iter().enumerate() {
                    let Some(block) = self.assistant_blocks.get(block_index) else {
                        break;
                    };
                    if let Some(visible_limit) = count {
                        let visible_start = block.body_start_line.max(start_row);
                        let visible_end = block.end_line.min(start_row + inner.height as usize);
                        let mut remaining = visible_limit;
                        if visible_start > block.body_start_line {
                            let hidden_end = visible_start.min(self.lines.len());
                            for line in &self.lines[block.body_start_line..hidden_end] {
                                remaining = remaining.saturating_sub(line_visible_graphemes(
                                    line,
                                    block.body_column,
                                ));
                            }
                        }
                        for line_index in visible_start..visible_end {
                            if self.is_image_line(line_index) {
                                continue;
                            }
                            if let Some(line) = visible.get_mut(line_index - start_row) {
                                let consumed =
                                    conceal_line_consume(line, block.body_column, remaining);
                                remaining = remaining.saturating_sub(consumed);
                            }
                        }
                    }
                }
            }
        }
        let visible = highlight_selection(visible, inner, model.text_selection, theme);
        frame.render_widget(Paragraph::new(visible).style(theme.base()), inner);
        if show_cached {
            let jump_bottom =
                render_transcript_scrollbar(frame, inner, line_count, model.scroll, theme);
            (
                tool_summary_hit_rows(&self.marks, line_count, inner, model.scroll),
                jump_bottom,
            )
        } else {
            (Vec::new(), None)
        }
    }

    pub(crate) fn reveal_active(&self, now: Instant) -> bool {
        let _ = now;
        self.reveal.reveal_active(now)
    }

    fn visible_image_regions(
        &self,
        inner: Rect,
        total: usize,
        scroll: usize,
    ) -> Vec<(Rect, ImageTarget)> {
        let height = usize::from(inner.height);
        if height == 0 || total == 0 {
            return Vec::new();
        }
        let start = window_start(total, height, scroll);
        let end = (start + height).min(self.lines.len());
        let mut rows = Vec::new();
        for placement in &self.image_lines {
            if placement.end_line <= start || placement.start_line >= end {
                continue;
            }
            let first = placement.start_line.max(start);
            let last = placement.end_line.min(end);
            if last <= first {
                continue;
            }
            let x = inner
                .x
                .saturating_add(u16::try_from(placement.offset).unwrap_or(u16::MAX));
            let target_cols = placement.hit_width.unwrap_or(placement.image.cols);
            let width = u16::try_from(target_cols)
                .unwrap_or(inner.width)
                .min(inner.width.saturating_sub(x.saturating_sub(inner.x)));
            if width == 0 {
                continue;
            }
            let rect = Rect::new(
                x,
                inner.y.saturating_add((first - start) as u16),
                width,
                (last - first) as u16,
            );
            rows.push((rect, placement.target.clone()));
        }
        rows
    }

    fn is_image_line(&self, line_index: usize) -> bool {
        self.image_lines
            .iter()
            .any(|placement| line_index >= placement.start_line && line_index < placement.end_line)
    }

    /// Collect Kitty APC payloads for images inside the window that is about to
    /// be drawn. Writing these before `terminal.draw` guarantees the terminal
    /// holds the pixels before it paints the placeholder cells.
    pub(crate) fn prepare_visible_transmits(
        &mut self,
        height: usize,
        scroll: usize,
    ) -> Vec<String> {
        if self.lines.is_empty() || height == 0 {
            return Vec::new();
        }
        let start_row = window_start(self.lines.len(), height, scroll);
        let visible_end = (start_row + height).min(self.lines.len());
        let mut sequences = Vec::new();
        for placement in &self.image_lines {
            if placement.end_line <= start_row || placement.start_line >= visible_end {
                continue;
            }
            let Some(sequence) = placement.image.transmit_sequence() else {
                continue;
            };
            let size = (placement.image.cols, placement.image.rows);
            if self.transmitted_images.get(&placement.image.image_id) == Some(&size) {
                continue;
            }
            self.transmitted_images
                .insert(placement.image.image_id, size);
            sequences.push(sequence.to_owned());
        }
        sequences
    }

    /// Visible image/video placements in the current scroll window.
    pub(crate) fn visible_image_targets(
        &self,
        height: usize,
        scroll: usize,
    ) -> Vec<(ImageTarget, Arc<crate::terminal_image::RenderedImage>)> {
        if self.lines.is_empty() || height == 0 {
            return Vec::new();
        }
        let start = window_start(self.lines.len(), height, scroll);
        let end = (start + height).min(self.lines.len());
        let mut out = Vec::new();
        for placement in &self.image_lines {
            if placement.end_line <= start || placement.start_line >= end {
                continue;
            }
            out.push((placement.target.clone(), Arc::clone(&placement.image)));
        }
        out
    }

    pub(crate) fn image_placement_for_path(&self, path: &Path) -> Option<ImagePlacement> {
        self.image_lines
            .iter()
            .find(|placement| placement.target.path == path)
            .cloned()
    }

    /// Replace one placement's rendered frame. For half-block terminals the
    /// cached transcript lines are rewritten in place; Kitty keeps placeholders
    /// and only streams pixels.
    pub(crate) fn replace_image_frame(
        &mut self,
        path: &Path,
        image: Arc<crate::terminal_image::RenderedImage>,
        replace_lines: bool,
    ) {
        if replace_lines {
            let Some(placement) = self
                .image_lines
                .iter()
                .find(|placement| placement.target.path == path)
                .cloned()
            else {
                return;
            };
            let new_lines = image.lines();
            let expected = placement.end_line.saturating_sub(placement.start_line);
            if new_lines.len() != expected {
                return;
            }
            let prefix = " ".repeat(placement.offset);
            let prefix_style = self
                .lines
                .get(placement.start_line)
                .and_then(|line| line.spans.first())
                .map(|span| span.style)
                .unwrap_or_default();
            let apply = |lines: &mut Vec<Line<'static>>| {
                if placement.end_line > lines.len() {
                    return;
                }
                for (offset, line) in new_lines.iter().enumerate() {
                    let mut spans = Vec::with_capacity(line.spans.len() + 1);
                    spans.push(Span::styled(prefix.clone(), prefix_style));
                    spans.extend(line.spans.clone());
                    lines[placement.start_line + offset] = Line::from(spans);
                }
            };
            apply(&mut self.lines);
            apply(&mut self.base_lines);
        }
        for placement in &mut self.image_lines {
            if placement.target.path == path {
                placement.image = Arc::clone(&image);
            }
        }
        for placement in &mut self.base_image_lines {
            if placement.target.path == path {
                placement.image = Arc::clone(&image);
            }
        }
    }

    /// Kitty image ids currently referenced by the transcript.
    pub(crate) fn kitty_image_ids(&self) -> Vec<u32> {
        let mut ids = Vec::new();
        for placement in &self.image_lines {
            if placement.image.mode == crate::terminal_image::ImageProtocol::Kitty
                && placement.image.image_id != 0
                && !ids.contains(&placement.image.image_id)
            {
                ids.push(placement.image.image_id);
            }
        }
        for id in self.transmitted_images.keys() {
            if !ids.contains(id) {
                ids.push(*id);
            }
        }
        ids
    }
}

/// Fast path for the common transcript frame: render cached lines straight
/// into the buffer without cloning the visible window.
fn render_cached_transcript(
    frame: &mut Frame<'_>,
    inner: Rect,
    lines: &[Line<'static>],
    spinner_tick: Option<u64>,
    total: usize,
    scroll: usize,
    theme: &Theme,
    ui_spinners: Option<(&[usize], u64)>,
) {
    let height = inner.height as usize;
    let start = window_start(total, height, scroll);
    let theme_style = theme.base();
    let buf = frame.buffer_mut();
    buf.set_style(inner, theme_style);
    if height == 0 || total == 0 {
        return;
    }
    let visible_end = (start + height).min(lines.len());
    for (row, line) in lines[start..visible_end].iter().enumerate() {
        let area = Rect::new(inner.x, inner.y + row as u16, inner.width, 1);
        render_cached_line(area, buf, line, theme_style);
    }
    if let Some((indices, tick)) = ui_spinners {
        let mut symbol = [0u8; 4];
        let symbol = spinner(tick).encode_utf8(&mut symbol);
        for &line_index in indices {
            if line_index < start || line_index >= visible_end {
                continue;
            }
            let area = Rect::new(
                inner.x,
                inner.y + (line_index - start) as u16,
                inner.width,
                1,
            );
            for x in area.x..area.right() {
                let is_spinner = buf
                    .cell((x, area.y))
                    .is_some_and(|cell| is_spinner_symbol(cell.symbol()));
                if is_spinner {
                    if let Some(cell) = buf.cell_mut((x, area.y)) {
                        cell.set_symbol(symbol);
                    }
                    break;
                }
            }
        }
    }
    let shown_lines = visible_end.saturating_sub(start);
    if let Some(tick) = spinner_tick
        && shown_lines < height
        && start + shown_lines < total
    {
        render_cached_spinner(
            Rect::new(inner.x, inner.y + shown_lines as u16, inner.width, 1),
            buf,
            tick,
            theme,
        );
    }
}

fn is_spinner_symbol(symbol: &str) -> bool {
    symbol.chars().count() == 1
        && symbol
            .chars()
            .next()
            .is_some_and(|ch| crate::view::text_helpers::SPINNER_SEQUENCE.contains(&ch))
}

fn render_cached_line(area: Rect, buf: &mut Buffer, line: &Line<'static>, base_style: Style) {
    let line_style = base_style.patch(line.style);
    render_line_to_buffer(line, area, buf, line_style);
}

/// Render one left-aligned line with the same truncation and style behavior
/// as `Paragraph::new(line).style(base)` without cloning spans or lines.
pub(crate) fn render_line_to_buffer(
    line: &Line<'_>,
    area: Rect,
    buf: &mut Buffer,
    base_style: Style,
) {
    let area = area.intersection(buf.area);
    if area.is_empty() || area.height == 0 {
        return;
    }
    let max_width = area.width as usize;
    let mut x = area.x;
    let limit = area.right();
    for span in &line.spans {
        let style = base_style.patch(span.style);
        x = render_span_graphemes(&span.content, x, area.y, limit, max_width, buf, style);
        if x >= limit {
            break;
        }
    }
}

fn render_span_graphemes(
    content: &str,
    mut x: u16,
    y: u16,
    limit: u16,
    max_width: usize,
    buf: &mut Buffer,
    style: Style,
) -> u16 {
    for grapheme in content.graphemes(true) {
        if grapheme == "\n" {
            continue;
        }
        let width = grapheme.width();
        if width == 0 {
            continue;
        }
        if width > max_width {
            continue;
        }
        let next_x = x.saturating_add(width as u16);
        if next_x > limit {
            break;
        }
        if let Some(cell) = buf.cell_mut((x, y)) {
            cell.set_symbol(grapheme).set_style(style);
        }
        x = next_x;
    }
    x
}

fn render_cached_spinner(area: Rect, buf: &mut Buffer, tick: u64, theme: &Theme) {
    let area = area.intersection(buf.area);
    if area.is_empty() {
        return;
    }
    let style = theme.base();
    buf.set_style(area, style);
    if area.width >= 2 {
        let mute = style.patch(theme.mute());
        for x in area.x..area.x + 2 {
            if let Some(cell) = buf.cell_mut((x, area.y)) {
                cell.set_symbol(" ").set_style(mute);
            }
        }
    }
    if area.width >= 3 {
        let mut symbol = [0u8; 4];
        let symbol = spinner(tick).encode_utf8(&mut symbol);
        if let Some(cell) = buf.cell_mut((area.x + 2, area.y)) {
            cell.set_symbol(symbol)
                .set_style(style.patch(theme.rose_bold()));
        }
    }
}

pub(crate) fn tool_summary_hit_rows(
    marks: &[ToolSummaryMark],
    line_count: usize,
    rect: Rect,
    scroll: usize,
) -> Vec<(Rect, Vec<usize>)> {
    let height = rect.height as usize;
    if height == 0 || line_count == 0 {
        return Vec::new();
    }
    let start = window_start(line_count, height, scroll);
    let mut rows = Vec::new();
    for mark in marks {
        if mark.line < start {
            continue;
        }
        let visible_row = mark.line - start;
        if visible_row >= height {
            continue;
        }
        let offset = u16::try_from(mark.column)
            .unwrap_or(TOOL_SUMMARY_TEXT_OFFSET)
            .min(rect.width);
        let width = u16::try_from(mark.width)
            .unwrap_or(u16::MAX)
            .min(rect.width.saturating_sub(offset));
        if width > 0 {
            rows.push((
                Rect::new(rect.x + offset, rect.y + visible_row as u16, width, 1),
                mark.indices.clone(),
            ));
        }
    }
    rows
}

fn render_transcript_scrollbar(
    frame: &mut Frame<'_>,
    area: Rect,
    total_lines: usize,
    scroll: usize,
    theme: &Theme,
) -> Option<Rect> {
    let height = area.height as usize;
    if height < 3 || area.width < 8 || total_lines <= height {
        return None;
    }
    let max_scroll = total_lines - height;
    let clamped_scroll = scroll.min(max_scroll);
    let thumb_len = ((height * height) / total_lines).clamp(1, height);
    let track_span = height.saturating_sub(thumb_len);
    let from_top = max_scroll.saturating_sub(clamped_scroll);
    let thumb_start = if max_scroll == 0 {
        0
    } else {
        (from_top * track_span) / max_scroll
    };
    let bar_x = area.right().saturating_sub(1);
    let thumb_style = if clamped_scroll > 0 {
        theme.fg(theme.sage)
    } else {
        theme.fg(theme.text_dim)
    };
    let track_style = theme.fg(theme.hairline);
    let buffer = frame.buffer_mut();
    for row in 0..height {
        let y = area.y + row as u16;
        let is_thumb = row >= thumb_start && row < thumb_start + thumb_len;
        let style = if is_thumb { thumb_style } else { track_style };
        if let Some(cell) = buffer.cell_mut((bar_x, y)) {
            cell.set_symbol(if is_thumb { "┃" } else { "│" });
            cell.set_style(style);
        }
    }
    let mut badge_rect = None;
    if clamped_scroll > 0 && area.width >= 20 {
        let badge = format!(" ↓ {clamped_scroll}L ");
        let badge_w = u16::try_from(UnicodeWidthStr::width(badge.as_str())).unwrap_or(0);
        if badge_w > 0 && badge_w < area.width.saturating_sub(2) {
            let rect = Rect::new(
                bar_x.saturating_sub(badge_w + 1),
                area.bottom().saturating_sub(1),
                badge_w,
                1,
            );
            frame.render_widget(
                Paragraph::new(badge).style(
                    ratatui::style::Style::default()
                        .fg(theme.amber)
                        .bg(theme.bg_raised)
                        .add_modifier(Modifier::BOLD),
                ),
                rect,
            );
            badge_rect = Some(rect);
        }
    }
    badge_rect
}

const LIVE_REVEAL_MS_PER_GRAPHEME: u64 = 24;
/// Upper bound on how long newly streamed text may stay concealed. Fast model
/// output would otherwise build an unbounded backlog at the base reveal rate
/// and only finish revealing long after generation completed.
const REVEAL_CATCH_UP_WINDOW_MS: u64 = 180;
const MIN_REVEAL_MICROS_PER_GRAPHEME: u64 = 1;
const BASE_REVEAL_MICROS_PER_GRAPHEME: u64 = LIVE_REVEAL_MS_PER_GRAPHEME * 1_000;

fn reveal_micros_per_grapheme(backlog: usize) -> u64 {
    if backlog == 0 {
        return BASE_REVEAL_MICROS_PER_GRAPHEME;
    }
    let window_micros = REVEAL_CATCH_UP_WINDOW_MS * 1_000;
    (window_micros / backlog as u64).clamp(
        MIN_REVEAL_MICROS_PER_GRAPHEME,
        BASE_REVEAL_MICROS_PER_GRAPHEME,
    )
}

#[derive(Clone, Debug)]
struct RevealEntry {
    started: Instant,
    visible_base: usize,
    total: usize,
    text: String,
    live: bool,
    micros_per_grapheme: u64,
    carry_micros: u64,
}

impl RevealEntry {
    fn new(started: Instant, visible_base: usize, block: &AssistantBlock) -> Self {
        let total = block_grapheme_count(block);
        Self::from_count(started, visible_base, total, block)
    }

    fn from_count(
        started: Instant,
        visible_base: usize,
        total: usize,
        block: &AssistantBlock,
    ) -> Self {
        let visible_base = visible_base.min(total);
        Self {
            started,
            visible_base,
            total,
            text: block.text.clone(),
            live: block.live,
            micros_per_grapheme: reveal_micros_per_grapheme(total.saturating_sub(visible_base)),
            carry_micros: 0,
        }
    }

    fn progress_micros(&self, now: Instant) -> u128 {
        u128::from(self.carry_micros) + now.saturating_duration_since(self.started).as_micros()
    }

    fn progress_parts(&self, now: Instant) -> (usize, u128) {
        let rate = u128::from(self.micros_per_grapheme.max(1));
        let progress = self.progress_micros(now);
        let steps = usize::try_from(progress / rate).unwrap_or(usize::MAX);
        (steps, progress % rate)
    }

    fn target(&self, now: Instant) -> usize {
        let rate = u128::from(self.micros_per_grapheme.max(1));
        let steps = self.progress_micros(now) / rate;
        let steps = usize::try_from(steps).unwrap_or(usize::MAX);
        self.visible_base.saturating_add(steps).min(self.total)
    }
}

#[derive(Debug)]
pub(crate) struct RevealState {
    session_id: String,
    entries: HashMap<String, RevealEntry>,
    seen: HashSet<String>,
    baseline_pending: bool,
    reduced_motion_baseline: bool,
    blocks_len: usize,
    first_block_key: String,
    first_block_live: bool,
    last_block_key: String,
    last_block_text_len: usize,
    last_block_live: bool,
    last_block_empty: bool,
}

impl Default for RevealState {
    fn default() -> Self {
        Self {
            session_id: String::new(),
            entries: HashMap::new(),
            seen: HashSet::new(),
            baseline_pending: false,
            reduced_motion_baseline: false,
            blocks_len: 0,
            first_block_key: String::new(),
            first_block_live: false,
            last_block_key: String::new(),
            last_block_text_len: 0,
            last_block_live: false,
            last_block_empty: true,
        }
    }
}

impl RevealState {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Prepare reveal tracking for a session. Repeated calls for the same
    /// session preserve in-flight progress; switching sessions starts fresh.
    pub(crate) fn begin(&mut self, session_id: &str) {
        self.begin_at(session_id, Instant::now());
    }

    fn begin_at(&mut self, session_id: &str, now: Instant) {
        if self.session_id == session_id {
            return;
        }
        self.reset_at(session_id, now);
    }

    fn reset_at(&mut self, session_id: &str, _now: Instant) {
        self.entries.clear();
        self.seen.clear();
        self.session_id = session_id.to_owned();
        self.baseline_pending = true;
        self.reduced_motion_baseline = false;
        self.blocks_len = 0;
        self.first_block_key.clear();
        self.first_block_live = false;
        self.last_block_key.clear();
        self.last_block_text_len = 0;
        self.last_block_live = false;
        self.last_block_empty = true;
    }

    #[cfg(test)]
    pub(crate) fn reset_session(&mut self, session_id: &str) {
        self.reset_at(session_id, Instant::now());
    }

    pub(crate) fn reset_session_at(&mut self, session_id: &str, now: Instant) {
        self.reset_at(session_id, now);
    }

    pub(crate) fn counts(
        &self,
        session_id: &str,
        blocks: &[AssistantBlock],
        now: Instant,
        reduce_motion: bool,
    ) -> Vec<Option<usize>> {
        if reduce_motion {
            return vec![None; blocks.len()];
        }
        if self.session_id != session_id {
            return vec![None; blocks.len()];
        }
        blocks
            .iter()
            .map(|block| self.visible_count_for(block, now))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn counts_at(
        &self,
        session_id: &str,
        blocks: &[AssistantBlock],
        now: Instant,
        reduce_motion: bool,
    ) -> Vec<Option<usize>> {
        self.counts(session_id, blocks, now, reduce_motion)
    }

    pub(crate) fn advance(
        &mut self,
        session_id: &str,
        blocks: &[AssistantBlock],
        now: Instant,
        reduce_motion: bool,
    ) {
        if self.session_id != session_id {
            self.reset_at(session_id, now);
        }
        let snapshot = block_snapshot(blocks);
        if reduce_motion {
            self.entries.clear();
            self.baseline_pending = false;
            self.reduced_motion_baseline = true;
            self.record_snapshot(&snapshot);
            return;
        }
        if self.reduced_motion_baseline {
            self.reduced_motion_baseline = false;
            self.entries.clear();
            self.seen
                .extend(blocks.iter().map(|block| block.key.clone()));
            for block in blocks.iter().filter(|block| block.live) {
                let total = block_grapheme_count(block);
                if total > 0 {
                    self.entries.insert(
                        block.key.clone(),
                        RevealEntry::from_count(now, total, total, block),
                    );
                }
            }
            self.baseline_pending = false;
            self.record_snapshot(&snapshot);
            return;
        }
        if self.baseline_pending {
            self.baseline_pending = false;
            self.seed_baseline(blocks, now);
            self.record_snapshot(&snapshot);
            return;
        }

        if !snapshot.changed(self) {
            return;
        }

        let last_changed_index = if snapshot.changed_prefix(self) || blocks.len() < self.blocks_len
        {
            0
        } else if blocks.len() > self.blocks_len {
            self.blocks_len
        } else {
            blocks.len().saturating_sub(1)
        };
        let needs_lookup = blocks[last_changed_index..].iter().any(|block| {
            !block.live && !self.entries.contains_key(&block.key) && !self.seen.contains(&block.key)
        });
        let active_live_keys: HashSet<&str> = if needs_lookup {
            blocks
                .iter()
                .filter(|block| block.live)
                .map(|block| block.key.as_str())
                .collect()
        } else {
            HashSet::new()
        };

        // Completed blocks keep reveal progress from a matching live block, even
        // when the completion event assigns a new stable key.
        for block in blocks[last_changed_index..]
            .iter()
            .filter(|block| !block.live)
        {
            if block.text.is_empty() {
                self.entries.remove(&block.key);
                self.seen.insert(block.key.clone());
                continue;
            }
            if let Some(entry) = self.entries.get_mut(&block.key) {
                update_entry(entry, block, now, false);
                self.seen.insert(block.key.clone());
                continue;
            }
            if self.seen.contains(&block.key) {
                continue;
            }
            let donor = self.entries.iter().find_map(|(key, entry)| {
                ((entry.live || key.starts_with("live:"))
                    && !active_live_keys.contains(key.as_str())
                    && text_prefix_compatible(&block.text, &entry.text))
                .then(|| key.clone())
            });
            self.seen.insert(block.key.clone());
            if let Some(donor) = donor {
                if let Some(mut entry) = self.entries.remove(&donor) {
                    update_entry(&mut entry, block, now, false);
                    self.entries.insert(block.key.clone(), entry);
                }
            } else {
                // A newly observed completed block starts revealing from its
                // first grapheme, even when no deltas preceded it. Historical
                // blocks are handled by `seed_baseline` and remain visible.
                self.entries
                    .insert(block.key.clone(), RevealEntry::new(now, 0, block));
            }
        }

        for block in blocks[last_changed_index..]
            .iter()
            .filter(|block| block.live)
        {
            if block.text.is_empty() {
                self.seen.insert(block.key.clone());
                self.entries
                    .insert(block.key.clone(), RevealEntry::from_count(now, 0, 0, block));
                continue;
            }
            if self.seen.insert(block.key.clone()) {
                match self.entries.entry(block.key.clone()) {
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert(RevealEntry::new(now, 0, block));
                    }
                    std::collections::hash_map::Entry::Occupied(mut slot) => {
                        update_entry(slot.get_mut(), block, now, true);
                    }
                }
            } else {
                // A previously seen live block may have been fully revealed
                // and dropped from `entries`; recreate it at the current
                // visible prefix so subsequent deltas continue smoothly.
                let mut entry = self.entries.remove(&block.key).unwrap_or_else(|| {
                    let total = block.text.graphemes(true).count();
                    RevealEntry::from_count(now, total.saturating_sub(1), total, block)
                });
                update_entry(&mut entry, block, now, true);
                self.entries.insert(block.key.clone(), entry);
            }
        }

        self.entries.retain(|key, entry| {
            if entry.live {
                return blocks.iter().any(|block| block.live && &block.key == key);
            }
            if blocks
                .iter()
                .rev()
                .find(|block| &block.key == key)
                .is_none()
            {
                self.seen.remove(key);
                return false;
            }
            if entry.target(now) >= entry.total {
                self.seen.insert(key.clone());
                return false;
            }
            true
        });
        self.record_snapshot(&snapshot);
    }

    fn record_snapshot(&mut self, snapshot: &BlockSnapshot) {
        self.blocks_len = snapshot.len;
        self.first_block_key.clear();
        self.first_block_key.push_str(snapshot.first_key);
        self.first_block_live = snapshot.first_live;
        self.last_block_key.clear();
        self.last_block_key.push_str(snapshot.last_key);
        self.last_block_text_len = snapshot.last_text_len;
        self.last_block_live = snapshot.last_live;
        self.last_block_empty = snapshot.last_empty;
    }

    fn seed_baseline(&mut self, blocks: &[AssistantBlock], now: Instant) {
        for block in blocks {
            self.seen.insert(block.key.clone());
            if block.live && !block.text.is_empty() {
                self.entries
                    .insert(block.key.clone(), RevealEntry::new(now, 0, block));
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn reset_and_advance(
        &mut self,
        session_id: &str,
        blocks: &[AssistantBlock],
        now: Instant,
        reduce_motion: bool,
    ) {
        if self.session_id != session_id {
            self.reset_at(session_id, now);
        }
        self.advance(session_id, blocks, now, reduce_motion);
    }

    pub(crate) fn reveal_active(&self, now: Instant) -> bool {
        self.entries
            .values()
            .any(|entry| entry.target(now) < entry.total)
    }

    pub(crate) fn rebase_at(
        &mut self,
        session_id: &str,
        blocks: &[AssistantBlock],
        live_started: Option<Instant>,
        reduce_motion: bool,
    ) {
        if self.session_id != session_id {
            self.reset_at(session_id, live_started.unwrap_or_else(Instant::now));
        }
        self.entries.clear();
        self.seen.clear();
        self.baseline_pending = false;
        self.reduced_motion_baseline = reduce_motion;
        let snapshot = block_snapshot(blocks);
        for block in blocks {
            self.seen.insert(block.key.clone());
            if !reduce_motion
                && block.live
                && let Some(started) = live_started
                && !block.text.is_empty()
            {
                self.entries
                    .insert(block.key.clone(), RevealEntry::new(started, 0, block));
            }
        }
        self.record_snapshot(&snapshot);
    }

    pub(crate) fn reveal_active_for(&self, session_id: &str, now: Instant) -> bool {
        self.session_id == session_id && self.reveal_active(now)
    }

    pub(crate) fn visible_count_for(&self, block: &AssistantBlock, now: Instant) -> Option<usize> {
        let Some(entry) = self.entries.get(&block.key) else {
            return (block.live && !block.text.is_empty() && !self.seen.contains(&block.key))
                .then_some(0);
        };
        if entry.total == 0 {
            return None;
        }
        let visible = entry.target(now).min(entry.total);
        (visible < entry.total).then_some(visible)
    }

    #[cfg(test)]
    pub(crate) fn synthetic_started(&mut self, key: &str, now: Instant, total: usize, text: &str) {
        self.entries.insert(
            key.to_owned(),
            RevealEntry {
                started: now,
                visible_base: 0,
                total,
                text: text.to_owned(),
                live: false,
                micros_per_grapheme: reveal_micros_per_grapheme(total),
                carry_micros: 0,
            },
        );
    }
}

fn update_entry(entry: &mut RevealEntry, block: &AssistantBlock, now: Instant, live: bool) {
    if block.text == entry.text {
        entry.live = live;
        return;
    }
    let old_rate = u128::from(entry.micros_per_grapheme.max(1));
    let (steps, old_remainder) = entry.progress_parts(now);
    let old_visible = entry.visible_base.saturating_add(steps);
    let caught_up = old_visible >= entry.total;
    let old_visible = old_visible.min(entry.total);
    let (new_total, visible, remainder) = if block.text.starts_with(&entry.text) {
        let added = block.text[entry.text.len()..].graphemes(true).count();
        let remainder = if caught_up { 0 } else { old_remainder };
        (entry.total + added, old_visible, remainder)
    } else if entry.text.starts_with(&block.text) {
        let removed = entry.text[block.text.len()..].graphemes(true).count();
        let total = entry.total.saturating_sub(removed);
        (total, old_visible.min(total), old_remainder)
    } else {
        (block.text.graphemes(true).count(), 0, 0)
    };
    entry.text.clone_from(&block.text);
    entry.total = new_total;
    entry.live = live;
    let visible = visible.min(new_total);
    let backlog = new_total.saturating_sub(visible);
    let new_rate = reveal_micros_per_grapheme(backlog);
    let carry = if visible >= new_total {
        0
    } else {
        u64::try_from(remainder * u128::from(new_rate) / old_rate)
            .unwrap_or(0)
            .min(new_rate.saturating_sub(1))
    };
    entry.started = now;
    entry.visible_base = visible;
    entry.micros_per_grapheme = new_rate;
    entry.carry_micros = carry;
}

fn block_grapheme_count(block: &AssistantBlock) -> usize {
    block.grapheme_count
}

#[derive(Clone, Copy, Debug, Default)]
struct BlockSnapshot<'a> {
    len: usize,
    first_key: &'a str,
    first_live: bool,
    last_key: &'a str,
    last_live: bool,
    last_empty: bool,
    last_text_len: usize,
}

impl BlockSnapshot<'_> {
    fn changed(&self, state: &RevealState) -> bool {
        state.blocks_len != self.len
            || state.first_block_key != self.first_key
            || state.first_block_live != self.first_live
            || state.last_block_key != self.last_key
            || state.last_block_live != self.last_live
            || state.last_block_text_len != self.last_text_len
            || state.last_block_empty != self.last_empty
    }

    fn changed_prefix(&self, state: &RevealState) -> bool {
        state.first_block_key != self.first_key || state.first_block_live != self.first_live
    }
}

fn block_snapshot(blocks: &[AssistantBlock]) -> BlockSnapshot<'_> {
    let first = blocks.first();
    let last = blocks.last();
    BlockSnapshot {
        len: blocks.len(),
        first_key: first.map_or("", |block| block.key.as_str()),
        first_live: first.is_some_and(|block| block.live),
        last_key: last.map_or("", |block| block.key.as_str()),
        last_live: last.is_some_and(|block| block.live),
        last_empty: last.is_none_or(|block| block.text.is_empty()),
        last_text_len: last.map_or(0, |block| block.text.len()),
    }
}

fn text_prefix_compatible(left: &str, right: &str) -> bool {
    left.starts_with(right) || right.starts_with(left)
}

fn scan_body_graphemes(
    line: &Line<'static>,
    body_column: usize,
    visit: impl FnMut(&str, usize),
) -> usize {
    if line.spans.len() == 1 {
        return scan_body_graphemes_str(&line.spans[0].content, body_column, visit);
    }
    let capacity: usize = line.spans.iter().map(|span| span.content.len()).sum();
    let mut joined = String::with_capacity(capacity);
    for span in &line.spans {
        joined.push_str(&span.content);
    }
    scan_body_graphemes_str(&joined, body_column, visit)
}

fn scan_body_graphemes_str(
    text: &str,
    body_column: usize,
    mut visit: impl FnMut(&str, usize),
) -> usize {
    let mut column = 0usize;
    let mut body_count = 0usize;
    for grapheme in text.graphemes(true) {
        let width = grapheme.width();
        if column >= body_column || column + width > body_column {
            visit(grapheme, width);
            body_count += usize::from(width > 0);
        }
        column += width;
    }
    body_count
}

#[derive(Clone, Debug)]
pub(crate) struct AssistantBlock {
    pub(crate) start_line: usize,
    pub(crate) body_start_line: usize,
    pub(crate) end_line: usize,
    pub(crate) text: String,
    pub(crate) key: String,
    pub(crate) live: bool,
    pub(crate) body_column: usize,
    pub(crate) grapheme_count: usize,
}

fn conceal_line(line: &mut Line<'static>, body_column: usize, visible: &mut usize) {
    let mut column = 0usize;
    for span in &mut line.spans {
        let span_width = span.width();
        if column <= body_column && column.saturating_add(span_width) <= body_column {
            column = column.saturating_add(span_width);
            continue;
        }
        let old = std::mem::replace(&mut span.content, std::borrow::Cow::Borrowed(""));
        let mut next = String::with_capacity(old.len());
        for grapheme in old.graphemes(true) {
            let width = grapheme.width();
            if column >= body_column {
                if width == 0 {
                    next.push_str(grapheme);
                    continue;
                }
                if *visible > 0 {
                    next.push_str(grapheme);
                    *visible -= 1;
                } else {
                    for _ in 0..width {
                        next.push(' ');
                    }
                }
            } else if column + width <= body_column {
                next.push_str(grapheme);
            } else {
                // A grapheme that crosses the rail/text boundary is treated as
                // body content so it can never leak before its reveal time.
                if width == 0 {
                    next.push_str(grapheme);
                } else if *visible > 0 {
                    next.push_str(grapheme);
                    *visible -= 1;
                } else {
                    for _ in 0..width {
                        next.push(' ');
                    }
                }
            }
            column += width;
        }
        span.content = std::borrow::Cow::Owned(next);
    }
}

pub(crate) fn conceal_line_consume(
    line: &mut Line<'static>,
    body_column: usize,
    visible_graphemes: usize,
) -> usize {
    let available = line_body_grapheme_count(line, body_column);
    if visible_graphemes >= available {
        return available;
    }
    let consumed = visible_graphemes;
    let mut remaining = visible_graphemes;
    conceal_line(line, body_column, &mut remaining);
    consumed
}

fn line_body_grapheme_count(line: &Line<'static>, body_column: usize) -> usize {
    scan_body_graphemes(line, body_column, |_, _| {})
}

pub(crate) fn line_visible_graphemes(line: &Line<'static>, body_column: usize) -> usize {
    line_body_grapheme_count(line, body_column)
}

pub(crate) fn welcome_lines(width: usize, height: usize, theme: &Theme) -> Vec<Line<'static>> {
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let compact = width < 52 || height < 11;
    if compact {
        let mut lines = vec![
            Line::from(Span::styled(ellipsize("✦ Blora", width), theme.rose_bold())),
            Line::from(Span::styled(
                ellipsize(&i18n::tr("canvas.start", "输入消息开始，/ 查看命令"), width),
                theme.dim(),
            )),
        ];
        if width >= 40 && height >= 7 {
            lines.insert(
                1,
                Line::from(Span::styled(
                    ellipsize(
                        &i18n::tr("canvas.tagline", "本地优先 · 编程 · 工作 · 智能体"),
                        width,
                    ),
                    theme.mute(),
                )),
            );
            lines.push(Line::default());
            lines.push(Line::from(Span::styled(
                ellipsize(
                    &i18n::tr("canvas.shortcuts", "Ctrl+N 新建会话 · ↑/↓ 输入历史"),
                    width,
                ),
                theme.mute(),
            )));
            lines.insert(0, Line::default());
        }
        lines.truncate(height);
        return lines;
    }

    // Liquid empty state: an accent droplet, the name, a tagline and the
    // shortcuts as keycaps, all centered on the sheet.
    let center = |spans: Vec<Span<'static>>| {
        let used: usize = spans.iter().map(|span| span.content.width()).sum();
        let mut line = vec![Span::raw(" ".repeat(width.saturating_sub(used) / 2))];
        line.extend(spans);
        Line::from(line)
    };
    let droplet = Style::default()
        .fg(theme.on_accent)
        .bg(theme.accent)
        .add_modifier(Modifier::BOLD);
    let cap = theme.fg(theme.accent);
    let keycap = |key: &str, label: &str| {
        vec![
            Span::styled(
                format!(" {key} "),
                theme
                    .fg(theme.text)
                    .bg(theme.bg_raised)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" {label}"), theme.dim()),
        ]
    };
    let mut shortcuts = Vec::new();
    for (index, (key, label)) in [
        ("Enter", "发送"),
        ("/", "命令"),
        ("@", "文件"),
        ("Ctrl+N", "新会话"),
    ]
    .into_iter()
    .enumerate()
    {
        if index > 0 {
            shortcuts.push(Span::raw("   "));
        }
        shortcuts.extend(keycap(key, label));
    }
    let mut lines = vec![
        center(vec![
            Span::styled("▐", cap),
            Span::styled(" ✦ ", droplet),
            Span::styled("▌", cap),
        ]),
        Line::default(),
        center(vec![Span::styled(
            "Blora",
            theme.fg(theme.text).add_modifier(Modifier::BOLD),
        )]),
        center(vec![Span::styled(
            i18n::tr("canvas.tagline", "本地优先 · 编程 · 工作 · 智能体"),
            theme.dim(),
        )]),
        Line::default(),
        center(shortcuts),
    ];
    if !theme.painted() {
        lines.remove(0);
    }
    let top = height.saturating_sub(lines.len()) / 3;
    let mut out = vec![Line::default(); top];
    out.extend(lines);
    out.truncate(height);
    out
}

pub(crate) fn composer_placeholder(imagine: bool, running: bool, width: usize) -> String {
    let (key, fallback) = if running {
        ("composer.queued", "输入补充，Enter 排队发送")
    } else if imagine {
        ("composer.imagine", "描述画面，或输入 / 命令")
    } else if width < 30 {
        ("composer.compact", "输入消息 / 命令")
    } else {
        ("composer.message", "输入消息，或 / 查看命令")
    };
    ellipsize(&i18n::tr(key, fallback), width)
}

pub(super) fn workspace_status(workspace: &Path, status: &str, width: usize) -> String {
    let label = if status.is_empty() {
        workspace
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| workspace.display().to_string())
    } else {
        status.to_owned()
    };
    ellipsize(&label, width)
}

/// Imagine sessions list saved files instead of a coding transcript.
fn imagine_lines(
    projection: &SessionProjection,
    width: usize,
    theme: &Theme,
    workspace: &Path,
    protocol: crate::terminal_image::ImageProtocol,
    image_lines: &mut Vec<ImagePlacement>,
) -> RenderedTranscript {
    let mut out = vec![Line::from(Span::styled(
        "已生成",
        theme.fg(theme.text).add_modifier(Modifier::BOLD),
    ))];
    let mut prompt = String::new();
    let mut any = false;
    for item in &projection.transcript {
        match item {
            TranscriptItem::User { text, origin, .. } if origin.is_user() => {
                let stripped = blora_types::group_timeline::strip_group_timeline(text);
                let body = blora_types::im_sender::strip_envelope(&stripped);
                prompt = body.lines().next().unwrap_or("").trim().to_owned();
            }
            TranscriptItem::Tool {
                status,
                output,
                attachments,
                ..
            } => {
                let output = output.as_deref().unwrap_or("");
                let mut images = Vec::new();
                for line in output.lines() {
                    if let Some(path) = image_path_token(line) {
                        images.push((path.to_owned(), line.trim().to_owned()));
                    }
                }
                let videos = attachments
                    .iter()
                    .filter(|attachment| crate::video::is_video_attachment(attachment))
                    .collect::<Vec<_>>();
                if !images.is_empty() || !videos.is_empty() {
                    any = true;
                    for (path, line) in images {
                        out.push(Line::default());
                        let caption = if prompt.is_empty() {
                            path.clone()
                        } else {
                            prompt.clone()
                        };
                        for wrapped in wrap_text(&caption, width.saturating_sub(2).max(8)) {
                            out.push(Line::from(Span::styled(wrapped, theme.fg(theme.text))));
                        }
                        push_local_image(
                            &mut out,
                            image_lines,
                            &workspace.join(&path),
                            &path,
                            width,
                            protocol,
                            theme,
                            2,
                            false,
                        );
                        for wrapped in wrap_text(&line, width.saturating_sub(2).max(8)) {
                            out.push(Line::from(Span::styled(wrapped, theme.mute())));
                        }
                    }
                    for attachment in videos {
                        let path = attachment.path.clone();
                        let label = attachment.name.as_deref().unwrap_or(&path);
                        out.push(Line::default());
                        let caption = if prompt.is_empty() {
                            label.to_owned()
                        } else {
                            prompt.clone()
                        };
                        for wrapped in wrap_text(&caption, width.saturating_sub(2).max(8)) {
                            out.push(Line::from(Span::styled(wrapped, theme.fg(theme.text))));
                        }
                        push_local_video(
                            &mut out,
                            image_lines,
                            &workspace.join(&path),
                            label,
                            width,
                            protocol,
                            theme,
                            2,
                            false,
                        );
                        if !output.trim().is_empty() {
                            for wrapped in wrap_text(output.trim(), width.saturating_sub(2).max(8))
                                .into_iter()
                                .take(4)
                            {
                                out.push(Line::from(Span::styled(wrapped, theme.mute())));
                            }
                        }
                    }
                } else if (status == "failed" || status == "error")
                    && !output.contains("missing string field path")
                {
                    any = true;
                    let message = if output.trim().is_empty() {
                        "生成失败".to_owned()
                    } else {
                        output.trim().to_owned()
                    };
                    out.push(Line::default());
                    for wrapped in wrap_text(&message, width.saturating_sub(2).max(8))
                        .into_iter()
                        .take(4)
                    {
                        out.push(Line::from(Span::styled(wrapped, theme.fg(theme.rust))));
                    }
                }
            }
            _ => {}
        }
    }
    if !any {
        out.push(Line::default());
        out.push(Line::from(Span::styled(
            "还没有图片。在下面描述画面。",
            theme.mute(),
        )));
    }
    RenderedTranscript {
        lines: out,
        marks: Vec::new(),
        live_visible: false,
        assistant_blocks: Vec::new(),
        image_lines: std::mem::take(image_lines),
        ui_spinner_lines: Vec::new(),
    }
}

fn image_path_token(line: &str) -> Option<&str> {
    let start = line.find(".blora/images/")?;
    let rest = &line[start..];
    let end = rest
        .find(|ch: char| ch.is_whitespace())
        .unwrap_or(rest.len());
    Some(rest[..end].trim_end_matches(|ch: char| matches!(ch, ',' | ')' | ']' | '.')))
}

/// Whether a `System` transcript summary reports a failure. Covers the
/// `run failed:` / `task failed:` prefixes emitted by replay projection and
/// the free-form error wording that survives in `error` fields.
pub(crate) fn is_error_summary(summary: &str) -> bool {
    if summary.starts_with("run failed:")
        || summary.starts_with("task failed:")
        || summary.starts_with("subagent failed")
    {
        return true;
    }
    let lower = summary.to_ascii_lowercase();
    lower.contains("error")
        || lower.contains("failed")
        || lower.contains("http 4")
        || lower.contains("http 5")
        || summary.contains("错误")
        || summary.contains("失败")
        || summary.contains("报错")
        || summary.contains("超时")
        || summary.contains("被拒绝")
        || summary.contains("无权限")
        || summary.starts_with("拒绝访问")
}

/// Reasoning and tool calls form one collapsible block so each round of
/// thinking and tool use costs a single transcript line.
fn is_activity(item: &TranscriptItem) -> bool {
    matches!(
        item,
        TranscriptItem::Tool { .. } | TranscriptItem::Reasoning { .. }
    ) || is_skill_update(item)
}

fn is_skill_update(item: &TranscriptItem) -> bool {
    matches!(
        item,
        TranscriptItem::System { summary, .. } if summary.starts_with("skill.")
    )
}

struct ActivityChip {
    icon: &'static str,
    icon_color: Color,
    text: String,
    text_style: Style,
    indices: Vec<usize>,
}

fn push_chip_line(
    out: &mut Vec<Line<'static>>,
    marks: &mut Vec<ToolSummaryMark>,
    chips: Vec<ActivityChip>,
    width: usize,
    theme: &Theme,
) {
    let mut spans = Vec::new();
    let mut column = 0usize;
    let chip = theme.bg_raised;
    let cap = if theme.painted() { "▐" } else { " " };
    let end_cap = if theme.painted() { "▌" } else { " " };
    for (position, item) in chips.into_iter().enumerate() {
        let separator = usize::from(position > 0);
        if column + separator >= width {
            break;
        }
        let available = width - column - separator;
        let text = if item.text.width() + 5 <= available {
            item.text
        } else if available >= 6 {
            ellipsize(&item.text, available - 5)
        } else {
            break;
        };
        if position > 0 {
            spans.push(Span::raw(" "));
            column += 1;
        }
        let text_width = text.width();
        marks.push(ToolSummaryMark {
            line: out.len(),
            column: column + 3,
            width: text_width,
            indices: item.indices,
        });
        spans.push(Span::styled(cap, theme.fg(chip)));
        spans.push(Span::styled(
            format!("{} ", item.icon),
            theme.fg(item.icon_color).bg(chip),
        ));
        spans.push(Span::styled(text, item.text_style.bg(chip)));
        spans.push(Span::styled(" ", theme.fg(theme.text).bg(chip)));
        spans.push(Span::styled(end_cap, theme.fg(chip)));
        column += 5 + text_width;
        if column >= width {
            break;
        }
    }
    out.push(Line::from(spans));
}

fn reasoning_chip(
    reasoning: &[(usize, &str)],
    words: usize,
    theme: &Theme,
) -> Option<ActivityChip> {
    if reasoning.is_empty() {
        return None;
    }
    let label = format!(
        "{} · {words} {}",
        crate::i18n::tr("reasoning.label", "思考过程"),
        crate::i18n::tr("reasoning.chars", "字"),
    );
    Some(ActivityChip {
        icon: "◇",
        icon_color: theme.amber,
        text: label,
        text_style: theme.fg(theme.text_dim).add_modifier(Modifier::ITALIC),
        indices: reasoning.iter().map(|(index, _)| *index).collect(),
    })
}

fn tool_chip(group: &[(usize, &TranscriptItem)], theme: &Theme) -> ActivityChip {
    let items = group.iter().map(|(_, item)| *item).collect::<Vec<_>>();
    let summary = blora_session::summarize_tool_run(&items, false);
    let failed = group.iter().any(|(_, item)| {
        matches!(item, TranscriptItem::Tool { status, .. } if status == "failed" || status == "error")
    });
    let running = group.iter().any(|(_, item)| {
        matches!(item, TranscriptItem::Tool { status, .. } if status == "running" || status == "requested")
    });
    let (icon, color) = if failed {
        ("✕", theme.rust)
    } else if running {
        ("⋯", theme.amber)
    } else {
        ("✓", theme.sage)
    };
    ActivityChip {
        icon,
        icon_color: color,
        text: summary,
        text_style: theme.fg(theme.text_dim),
        indices: group.iter().map(|(item_index, _)| *item_index).collect(),
    }
}

fn skill_chip(group: &[(usize, &TranscriptItem)], theme: &Theme) -> Option<ActivityChip> {
    let updates = group
        .iter()
        .filter_map(|(index, item)| match item {
            TranscriptItem::System { summary, .. } if summary.starts_with("skill.") => {
                Some((*index, summary.as_str()))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    if updates.is_empty() {
        return None;
    }
    Some(ActivityChip {
        icon: "◆",
        icon_color: theme.sage,
        text: updates
            .iter()
            .map(|(_, summary)| *summary)
            .collect::<Vec<_>>()
            .join("，"),
        text_style: theme.fg(theme.text_dim),
        indices: updates.iter().map(|(index, _)| *index).collect(),
    })
}

fn push_activity_group(
    out: &mut Vec<Line<'static>>,
    marks: &mut Vec<ToolSummaryMark>,
    group: &[(usize, &TranscriptItem)],
    show_reasoning: bool,
    width: usize,
    theme: &Theme,
) {
    let tools = group
        .iter()
        .filter(|(_, item)| matches!(item, TranscriptItem::Tool { .. }))
        .copied()
        .collect::<Vec<_>>();
    let reasoning = group
        .iter()
        .filter_map(|(index, item)| match item {
            TranscriptItem::Reasoning { text, .. } => Some((*index, text.as_str())),
            _ => None,
        })
        .collect::<Vec<_>>();
    let words = reasoning
        .iter()
        .map(|(_, text)| text.chars().filter(|ch| !ch.is_whitespace()).count())
        .sum::<usize>();

    if show_reasoning {
        for (index, (_, text)) in reasoning.iter().enumerate() {
            if index > 0 {
                out.push(Line::default());
            }
            push_expanded_reasoning(out, text, width, theme);
        }
        let mut chips = Vec::new();
        if !tools.is_empty() {
            chips.push(tool_chip(&tools, theme));
        }
        if let Some(chip) = skill_chip(group, theme) {
            chips.push(chip);
        }
        if !chips.is_empty() {
            if !reasoning.is_empty() && !out.is_empty() {
                out.push(Line::default());
            }
            push_chip_line(out, marks, chips, width, theme);
        }
        return;
    }

    let mut chips = Vec::new();
    if !tools.is_empty() {
        chips.push(tool_chip(&tools, theme));
    }
    if let Some(chip) = skill_chip(group, theme) {
        chips.push(chip);
    }
    if let Some(chip) = reasoning_chip(&reasoning, words, theme) {
        chips.push(chip);
    }
    push_chip_line(out, marks, chips, width, theme);
}

fn push_expanded_reasoning(out: &mut Vec<Line<'static>>, text: &str, width: usize, theme: &Theme) {
    out.push(Line::from(vec![Span::styled(
        format!("  {}", crate::i18n::tr("reasoning.label", "思考过程")),
        theme.mute().add_modifier(Modifier::ITALIC),
    )]));
    let body_width = width.saturating_sub(4).max(8);
    for line in wrap_text(text, body_width) {
        out.push(Line::from(vec![
            Span::styled("  │ ", theme.mute()),
            Span::styled(line, theme.mute().add_modifier(Modifier::ITALIC)),
        ]));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecapKind {
    Completed,
    Paused,
    Impossible,
    Incomplete,
    Failed,
}

struct RecapSummary<'a> {
    kind: RecapKind,
    body: &'a str,
}

fn parse_recap_summary(summary: &str) -> Option<RecapSummary<'_>> {
    let rest = summary.strip_prefix("recap: ")?;
    let (kind, body) = if let Some(body) = rest.strip_prefix("已完成 — ") {
        (RecapKind::Completed, body)
    } else if let Some(body) = rest.strip_prefix("已暂停 — ") {
        (RecapKind::Paused, body)
    } else if let Some(body) = rest.strip_prefix("无法完成 — ") {
        (RecapKind::Impossible, body)
    } else if let Some(body) = rest.strip_prefix("未完成，继续工作 — ") {
        (RecapKind::Incomplete, body)
    } else if let Some(body) = rest.strip_prefix("复核失败，按完成处理 — ") {
        (RecapKind::Failed, body)
    } else {
        return None;
    };
    Some(RecapSummary { kind, body })
}

fn push_recap_card(
    out: &mut Vec<Line<'static>>,
    recap: &RecapSummary<'_>,
    width: usize,
    theme: &Theme,
) {
    let (icon, color, status_key, status_fallback) = match recap.kind {
        RecapKind::Completed => ("✓", theme.sage, "recap.status.completed", "已完成"),
        RecapKind::Paused => ("⏸", theme.amber, "recap.status.paused", "已暂停"),
        RecapKind::Impossible => ("✕", theme.rust, "recap.status.impossible", "无法完成"),
        RecapKind::Incomplete => (
            "↻",
            theme.amber,
            "recap.status.incomplete",
            "未完成，继续工作",
        ),
        RecapKind::Failed => ("✕", theme.rust, "recap.status.failed", "复核失败"),
    };
    let title = crate::i18n::tr("recap.title", "完成度复核");
    let header = format!("{title} · {}", crate::i18n::tr(status_key, status_fallback));
    let chip = theme.bg_raised;
    let cap = if theme.painted() { "▐" } else { " " };
    let end_cap = if theme.painted() { "▌" } else { " " };
    out.push(Line::from(vec![
        Span::styled(cap, theme.fg(chip)),
        Span::styled(
            format!(" {icon} "),
            theme.fg(color).bg(chip).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            header,
            theme.fg(color).bg(chip).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" ", theme.fg(theme.text).bg(chip)),
        Span::styled(end_cap, theme.fg(chip)),
    ]));
    let body = recap.body.trim();
    if body.is_empty() {
        return;
    }
    let body_width = width.saturating_sub(4).max(8);
    let mut wrapped = wrap_text(body, body_width);
    if wrapped.len() > 2 {
        wrapped.truncate(2);
        if let Some(last) = wrapped.last_mut() {
            *last = ellipsize(last, body_width);
        }
    }
    for line in wrapped {
        out.push(Line::from(vec![
            Span::styled("  │ ", theme.fg(color)),
            Span::styled(line, theme.fg(theme.text_dim)),
        ]));
    }
}

/// Text a terminal shows for a generated interface: the program's own
/// plain-text rendering when there is one, else the document summary.
fn ui_fallback_text(document: &blora_ui_protocol::UiDocument, streaming: bool) -> String {
    if let Some(program) = &document.program {
        let body = if program.fallback_text.trim().is_empty() {
            blora_ui_lang::parse(&program.source)
                .ok()
                .and_then(|parsed| blora_ui_lang::fallback_text(&parsed).ok())
                .unwrap_or_default()
        } else {
            program.fallback_text.clone()
        };
        if streaming && !body.trim().is_empty() {
            return format!(
                "{} {}",
                crate::view::text_helpers::spinner(0),
                crate::i18n::tr("ui.generating", "正在生成界面…")
            );
        }
        if !body.trim().is_empty() {
            return body;
        }
    }
    blob_plain(document)
}

fn blob_plain(document: &blora_ui_protocol::UiDocument) -> String {
    blora_ui_protocol::plain_text(document)
}

#[cfg(test)]
pub(super) fn transcript_lines(
    projection: &SessionProjection,
    search: Option<&str>,
    hide_tools: bool,
    message_roles: bool,
    width: usize,
    user_label: &str,
    theme: &Theme,
) -> RenderedTranscript {
    transcript_lines_with_options(
        projection,
        search,
        hide_tools,
        message_roles,
        width,
        user_label,
        theme,
        Path::new("."),
        crate::terminal_image::resolve_protocol(),
    )
}

#[derive(Debug, PartialEq, Eq)]
struct UnitCacheSettings {
    width: usize,
    search: String,
    hide_tools: bool,
    message_roles: bool,
    show_reasoning: bool,
    user_message_tint: bool,
    markdown_block_spacing: bool,
    user_label: String,
    theme: Theme,
    workspace: PathBuf,
    protocol: crate::terminal_image::ImageProtocol,
    inline_video: crate::video::InlineVideoMode,
}

impl UnitCacheSettings {
    #[allow(clippy::too_many_arguments)]
    fn new(
        width: usize,
        search: Option<&str>,
        hide_tools: bool,
        message_roles: bool,
        show_reasoning: bool,
        user_label: &str,
        theme: &Theme,
        workspace: &Path,
        protocol: crate::terminal_image::ImageProtocol,
    ) -> Self {
        Self {
            width,
            search: search.unwrap_or("").to_owned(),
            hide_tools,
            message_roles,
            show_reasoning,
            user_message_tint: crate::settings::user_message_tint(),
            markdown_block_spacing: crate::settings::markdown_block_spacing(),
            user_label: user_label.to_owned(),
            theme: *theme,
            workspace: workspace.to_path_buf(),
            protocol,
            inline_video: crate::settings::inline_video_mode(),
        }
    }
}

#[derive(Clone)]
struct UnitRender {
    lines: Vec<Line<'static>>,
    marks: Vec<ToolSummaryMark>,
    blocks: Vec<AssistantBlock>,
    image_lines: Vec<ImagePlacement>,
    ui_spinner_lines: Vec<usize>,
}

struct CachedUnit {
    fingerprints: Vec<u64>,
    render: UnitRender,
}

const MAX_CACHED_UNITS: usize = 4096;

#[derive(Default)]
pub(crate) struct UnitRenderCache {
    settings: Option<UnitCacheSettings>,
    entries: HashMap<u64, CachedUnit>,
    #[cfg(test)]
    hits: u64,
    #[cfg(test)]
    misses: u64,
    #[cfg(test)]
    clears: u64,
}

impl UnitRenderCache {
    #[cfg(test)]
    pub(crate) fn stats(&self) -> (u64, u64) {
        (self.hits, self.misses)
    }

    #[cfg(test)]
    pub(crate) fn clears(&self) -> u64 {
        self.clears
    }

    fn sync_settings(&mut self, settings: UnitCacheSettings) {
        if self.settings.as_ref() != Some(&settings) {
            #[cfg(test)]
            {
                self.clears += 1;
            }
            self.entries.clear();
            self.settings = Some(settings);
        }
    }

    fn unit_for(
        &mut self,
        fingerprints: &[u64],
        render: impl FnOnce() -> UnitRender,
    ) -> UnitRender {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        fingerprints.hash(&mut hasher);
        let key = hasher.finish();
        if let Some(entry) = self.entries.get(&key)
            && entry.fingerprints == fingerprints
        {
            #[cfg(test)]
            {
                self.hits += 1;
            }
            return entry.render.clone();
        }
        #[cfg(test)]
        {
            self.misses += 1;
        }
        let rendered = render();
        if self.entries.len() >= MAX_CACHED_UNITS {
            self.entries.clear();
        }
        self.entries.insert(
            key,
            CachedUnit {
                fingerprints: fingerprints.to_vec(),
                render: rendered.clone(),
            },
        );
        rendered
    }
}

#[allow(clippy::too_many_arguments)]
fn render_visible_unit(
    visible: &[(usize, &TranscriptItem)],
    activity: bool,
    show_reasoning: bool,
    width: usize,
    theme: &Theme,
    workspace: &Path,
    protocol: crate::terminal_image::ImageProtocol,
    needle: Option<&str>,
    message_roles: bool,
    user_label: &str,
) -> UnitRender {
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut marks: Vec<ToolSummaryMark> = Vec::new();
    let mut assistant_blocks: Vec<AssistantBlock> = Vec::new();
    let mut image_lines: Vec<ImagePlacement> = Vec::new();
    let mut ui_spinner_lines: Vec<usize> = Vec::new();
    if activity {
        push_activity_group(&mut out, &mut marks, visible, show_reasoning, width, theme);
        push_tool_images(
            &mut out,
            &mut image_lines,
            visible,
            width,
            workspace,
            protocol,
            theme,
        );
    } else if let Some((_, item)) = visible.first() {
        let item = *item;
        match item {
            TranscriptItem::User {
                text,
                origin,
                attachments,
                ..
            } => {
                let stripped = blora_types::group_timeline::strip_group_timeline(text);
                if origin.is_user()
                    && let Some(segments) =
                        blora_types::im_sender::split_envelope_segments(&stripped)
                    && !segments.is_empty()
                {
                    for (meta, body) in &segments {
                        let label = if meta.name.trim().is_empty() {
                            user_label.to_owned()
                        } else {
                            meta.name.trim().to_owned()
                        };
                        let accent = sender_palette_color(theme, &meta.name);
                        push_text_with_images(
                            &mut out,
                            &mut image_lines,
                            &label,
                            accent,
                            body,
                            workspace,
                            protocol,
                            true,
                            width,
                            needle.as_deref(),
                            message_roles,
                            theme,
                        );
                    }
                } else if origin.is_user() {
                    let label = if user_label.trim().is_empty() {
                        "you"
                    } else {
                        user_label
                    };
                    push_text_with_images(
                        &mut out,
                        &mut image_lines,
                        label,
                        theme.rose,
                        text,
                        workspace,
                        protocol,
                        true,
                        width,
                        needle.as_deref(),
                        message_roles,
                        theme,
                    );
                } else {
                    let label = user_input_origin_label(*origin, text);
                    push_text_with_images(
                        &mut out,
                        &mut image_lines,
                        &label,
                        theme.sage,
                        text,
                        workspace,
                        protocol,
                        false,
                        width,
                        needle.as_deref(),
                        message_roles,
                        theme,
                    );
                }
                push_attachment_media(
                    &mut out,
                    &mut image_lines,
                    attachments,
                    width,
                    workspace,
                    protocol,
                    theme,
                    2,
                );
            }
            TranscriptItem::Assistant { text, event_id } => {
                let start_line = out.len();
                push_text_with_images(
                    &mut out,
                    &mut image_lines,
                    "Blora",
                    theme.sage,
                    text,
                    workspace,
                    protocol,
                    false,
                    width,
                    needle.as_deref(),
                    message_roles,
                    theme,
                );
                assistant_blocks.push(AssistantBlock {
                    start_line,
                    body_start_line: assistant_body_start_line(start_line, message_roles),
                    end_line: out.len(),
                    text: text.clone(),
                    grapheme_count: text.graphemes(true).count(),
                    key: format!("assistant:{event_id}"),
                    live: false,
                    body_column: assistant_body_column(width),
                });
            }
            TranscriptItem::Tool { .. } => {
                // Tool runs and reasoning are rendered together by the
                // activity group above.
            }
            TranscriptItem::System { summary, event_id } => {
                if let Some(recap) = parse_recap_summary(summary) {
                    let start_line = out.len();
                    push_recap_card(&mut out, &recap, width, theme);
                    if out.len() > start_line {
                        let text = out[start_line..]
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join("\n");
                        let grapheme_count = out[start_line..]
                            .iter()
                            .map(|line| line_visible_graphemes(line, 0))
                            .sum();
                        assistant_blocks.push(AssistantBlock {
                            start_line,
                            body_start_line: start_line,
                            end_line: out.len(),
                            text,
                            grapheme_count,
                            key: format!("recap:{event_id}"),
                            live: false,
                            body_column: 0,
                        });
                    }
                } else if !summary.starts_with("checkpoint.")
                    && !summary.starts_with("approval required:")
                {
                    // Request failures are red and wrapped: the full error
                    // stays visible (and drag-selectable for copying) instead
                    // of being clipped to a single muted line.
                    let error = is_error_summary(summary);
                    let body_width = width.saturating_sub(2).max(8);
                    for line in wrap_text(summary, body_width) {
                        if error {
                            out.push(Line::from(vec![
                                Span::styled("  ", theme.fg(theme.rust)),
                                Span::styled(line, theme.fg(theme.rust)),
                            ]));
                        } else {
                            out.push(Line::from(vec![
                                Span::styled("  ", theme.mute()),
                                Span::styled(line, theme.mute().add_modifier(Modifier::ITALIC)),
                            ]));
                        }
                    }
                }
            }
            TranscriptItem::Reasoning { .. } => {
                // Folded into the activity group above.
            }
            TranscriptItem::Question {
                question,
                options,
                answer,
                status,
                ..
            } => {
                let accent = if status == "pending" {
                    theme.amber
                } else {
                    theme.text_dim
                };
                out.push(Line::from(vec![
                    Span::styled("┃ ", theme.fg(accent)),
                    Span::styled(
                        crate::i18n::tr("question.label", "Blora 提问"),
                        theme.fg(accent).add_modifier(Modifier::BOLD),
                    ),
                ]));
                let body_width = width.saturating_sub(2).max(8);
                for line in wrap_text(question, body_width) {
                    out.push(Line::from(vec![
                        Span::styled("  ", theme.mute()),
                        Span::styled(line, theme.fg(theme.text)),
                    ]));
                }
                if status == "pending" {
                    for (index, option) in options.iter().enumerate() {
                        out.push(Line::from(vec![Span::styled(
                            format!("  {}. {option}", index + 1),
                            theme.fg(theme.text_dim),
                        )]));
                    }
                }
                match (status.as_str(), answer) {
                    (_, Some(answer)) => out.push(Line::from(vec![
                        Span::styled("  → ", theme.fg(theme.sage)),
                        Span::styled(answer.clone(), theme.fg(theme.sage)),
                    ])),
                    ("dismissed", None) => out.push(Line::from(vec![Span::styled(
                        format!("  {}", crate::i18n::tr("question.dismissed", "已跳过")),
                        theme.mute(),
                    )])),
                    _ => {}
                }
            }
            TranscriptItem::Ui {
                document,
                event_id,
                streaming,
            } => {
                let start_line = out.len();
                let text = ui_fallback_text(document, *streaming);
                if *streaming {
                    let line = Line::from(vec![
                        Span::styled(
                            format!("{} ", crate::view::text_helpers::spinner(0)),
                            theme.rose_bold(),
                        ),
                        Span::styled(
                            crate::i18n::tr("ui.generating", "正在生成界面…"),
                            theme.mute(),
                        ),
                    ]);
                    ui_spinner_lines.push(out.len());
                    out.push(line);
                } else {
                    push_block(
                        &mut out,
                        "Blora",
                        theme.sage,
                        &text,
                        width,
                        needle.as_deref(),
                        message_roles,
                        theme,
                    );
                }
                assistant_blocks.push(AssistantBlock {
                    start_line,
                    body_start_line: assistant_body_start_line(start_line, message_roles),
                    end_line: out.len(),
                    grapheme_count: text.graphemes(true).count(),
                    text,
                    key: format!("ui:{event_id}"),
                    live: false,
                    body_column: assistant_body_column(width),
                });
            }
            TranscriptItem::Routing {
                from_provider,
                to_provider,
                from_model,
                to_model,
                at,
                ..
            } => {
                let when = blora_session::relative_zh(*at, chrono::Utc::now());
                let from_p = from_provider.as_deref().map(pretty_route_id);
                let to_p = pretty_route_id(to_provider);
                let from_model_label =
                    from_model
                        .as_deref()
                        .filter(|value| !value.is_empty())
                        .map(|value| {
                            display_model_name(value, from_provider.as_deref().unwrap_or_default())
                        });
                let to_model_label = display_model_name(to_model, to_provider);
                let body = blora_session::format_routing_switch(
                    from_p.as_deref(),
                    &to_p,
                    from_model_label.as_deref(),
                    &to_model_label,
                );
                out.push(Line::from(vec![
                    Span::styled("┃ ", theme.fg(theme.amber)),
                    Span::styled(when, theme.fg(theme.amber)),
                ]));
                let body_width = width.saturating_sub(2).max(8);
                for line in wrap_text(&body, body_width) {
                    out.push(Line::from(vec![
                        Span::styled("  ", theme.mute()),
                        Span::styled(line, theme.fg(theme.text_dim)),
                    ]));
                }
            }
        }
    }
    UnitRender {
        lines: out,
        marks,
        blocks: assistant_blocks,
        image_lines,
        ui_spinner_lines,
    }
}

fn append_unit(
    out: &mut Vec<Line<'static>>,
    marks: &mut Vec<ToolSummaryMark>,
    blocks: &mut Vec<AssistantBlock>,
    image_lines: &mut Vec<ImagePlacement>,
    ui_spinner_lines: &mut Vec<usize>,
    unit: UnitRender,
) {
    let base = out.len();
    out.extend(unit.lines);
    for mut mark in unit.marks {
        mark.line += base;
        marks.push(mark);
    }
    for mut block in unit.blocks {
        block.start_line += base;
        block.body_start_line += base;
        block.end_line += base;
        blocks.push(block);
    }
    for mut placement in unit.image_lines {
        placement.start_line += base;
        placement.end_line += base;
        image_lines.push(placement);
    }
    for line in unit.ui_spinner_lines {
        ui_spinner_lines.push(base + line);
    }
}

#[cfg(test)]
fn transcript_lines_with_options(
    projection: &SessionProjection,
    search: Option<&str>,
    hide_tools: bool,
    message_roles: bool,
    width: usize,
    user_label: &str,
    theme: &Theme,
    workspace: &Path,
    protocol: crate::terminal_image::ImageProtocol,
) -> RenderedTranscript {
    transcript_lines_cached(
        projection,
        search,
        hide_tools,
        message_roles,
        width,
        user_label,
        theme,
        workspace,
        protocol,
        None,
        &[],
    )
}

#[allow(clippy::too_many_arguments)]
fn transcript_lines_cached(
    projection: &SessionProjection,
    search: Option<&str>,
    hide_tools: bool,
    message_roles: bool,
    width: usize,
    user_label: &str,
    theme: &Theme,
    workspace: &Path,
    protocol: crate::terminal_image::ImageProtocol,
    mut cache: Option<&mut UnitRenderCache>,
    original_index_map: &[usize],
) -> RenderedTranscript {
    let mut image_lines = Vec::new();
    if projection
        .session
        .as_ref()
        .is_some_and(|session| session.mode == Mode::Imagine)
    {
        return imagine_lines(
            projection,
            width,
            theme,
            workspace,
            protocol,
            &mut image_lines,
        );
    }
    let needle = search.map(str::to_lowercase);
    let show_reasoning = show_reasoning();
    let mut out = Vec::new();
    let mut marks = Vec::new();
    let mut assistant_blocks = Vec::new();
    let mut ui_spinner_lines = Vec::new();
    let visible: Vec<(usize, &TranscriptItem)> = projection
        .transcript
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            !(hide_tools && matches!(item, TranscriptItem::Tool { .. }))
                && item_matches(item, needle.as_deref())
        })
        .collect();
    let mut index = 0usize;
    if let Some(cache) = cache.as_deref_mut() {
        cache.sync_settings(UnitCacheSettings::new(
            width,
            needle.as_deref(),
            hide_tools,
            message_roles,
            show_reasoning,
            user_label,
            theme,
            workspace,
            protocol,
        ));
    }
    while index < visible.len() {
        let activity = is_activity(visible[index].1);
        let start = index;
        if activity {
            while index < visible.len() && is_activity(visible[index].1) {
                index += 1;
            }
        } else {
            index += 1;
        }
        let end = index;
        let mut fingerprints: Vec<u64> = visible[start..end]
            .iter()
            .map(|(_, item)| transcript_item_fingerprint(item, 0x243f_6a88_85a3_08d3))
            .collect();
        // Include the transcript index so a cached unit never reuses marks or
        // block ranges pointing at a shifted position after an insertion.
        fingerprints.push(visible[start].0 as u64);
        let render_unit = || {
            render_visible_unit(
                &visible[start..end],
                activity,
                show_reasoning,
                width,
                theme,
                workspace,
                protocol,
                needle.as_deref(),
                message_roles,
                user_label,
            )
        };
        let unit = if let Some(cache) = cache.as_deref_mut() {
            cache.unit_for(&fingerprints, render_unit)
        } else {
            render_unit()
        };
        let marks_start = marks.len();
        if !out.is_empty() {
            out.push(Line::default());
        }
        append_unit(
            &mut out,
            &mut marks,
            &mut assistant_blocks,
            &mut image_lines,
            &mut ui_spinner_lines,
            unit,
        );
        if !original_index_map.is_empty() {
            for mark in &mut marks[marks_start..] {
                let mut mapped: Vec<usize> = Vec::new();
                for &idx in &mark.indices {
                    let orig = original_index_map.get(idx).copied().unwrap_or(usize::MAX);
                    if orig != usize::MAX && !mapped.contains(&orig) {
                        mapped.push(orig);
                    }
                }
                mark.indices = mapped;
            }
        }
        marks.retain(|m| !m.indices.is_empty());
    }
    let mut live_visible = false;
    let session_key = projection
        .session
        .as_ref()
        .map(|session| session.id.to_string())
        .unwrap_or_default();
    if let Some(live) = projection.live_assistant() {
        let show = match needle.as_deref() {
            None => true,
            Some(needle) => live.to_lowercase().contains(needle),
        };
        if show {
            live_visible = true;
            if !out.is_empty() {
                out.push(Line::default());
            }
            let start_line = out.len();
            push_block(
                &mut out,
                "blora",
                theme.sage,
                live,
                width,
                needle.as_deref(),
                message_roles,
                theme,
            );
            assistant_blocks.push(AssistantBlock {
                start_line,
                body_start_line: assistant_body_start_line(start_line, message_roles),
                end_line: out.len(),
                text: live.to_owned(),
                grapheme_count: live.graphemes(true).count(),
                key: format!("live:{session_key}"),
                live: true,
                body_column: assistant_body_column(width),
            });
        }
    }
    RenderedTranscript {
        lines: out,
        marks,
        live_visible,
        assistant_blocks,
        image_lines,
        ui_spinner_lines,
    }
}

pub(crate) fn spinner_line(tick: u64, theme: &Theme) -> Line<'static> {
    Line::from(vec![
        Span::styled("  ", theme.mute()),
        Span::styled(spinner(tick).to_string(), theme.rose_bold()),
    ])
}

/// Keep the latest lines in view. `scroll` is how many lines above the bottom
/// to reveal; 0 always shows the newest message.
pub(crate) fn highlight_selection(
    lines: Vec<Line<'static>>,
    rect: Rect,
    selection: Option<Selection>,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let Some(selection) = selection else {
        return lines;
    };
    let start_row = selection.start.1.min(selection.end.1);
    let end_row = selection.start.1.max(selection.end.1);
    lines
        .into_iter()
        .enumerate()
        .map(|(index, line)| {
            let row = rect.y.saturating_add(index as u16);
            if row < start_row || row > end_row {
                return line;
            }
            let start_col = if row == start_row {
                if selection.start.1 <= selection.end.1 {
                    selection.start.0
                } else {
                    selection.end.0
                }
            } else {
                rect.x
            };
            let end_col = if row == end_row {
                if selection.start.1 <= selection.end.1 {
                    selection.end.0
                } else {
                    selection.start.0
                }
            } else {
                rect.right()
            };
            let from = start_col.saturating_sub(rect.x) as usize;
            let to = end_col.saturating_sub(rect.x) as usize;
            let text = line
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>();
            // Same cell-width slice as copy (selection::slice_by_cells):
            // columns are terminal cells, so a CJK char counts as two.
            let (before, inside, after) = crate::selection::slice_by_cells(&text, from, to);
            let mut spans = Vec::new();
            if !before.is_empty() {
                spans.push(Span::styled(before, theme.base()));
            }
            if !inside.is_empty() {
                spans.push(Span::styled(
                    inside,
                    theme
                        .fg(theme.bg)
                        .bg(theme.sage)
                        .add_modifier(Modifier::BOLD),
                ));
            }
            if !after.is_empty() {
                spans.push(Span::styled(after, theme.base()));
            }
            Line::from(spans)
        })
        .collect()
}

fn item_matches(item: &TranscriptItem, needle: Option<&str>) -> bool {
    let Some(needle) = needle else {
        return true;
    };
    match item {
        TranscriptItem::User { text, .. } | TranscriptItem::Assistant { text, .. } => {
            text.to_lowercase().contains(needle)
        }
        TranscriptItem::Tool {
            name,
            arguments,
            output,
            ..
        } => {
            name.to_ascii_lowercase().contains(needle)
                || arguments
                    .as_deref()
                    .is_some_and(|text| text.to_ascii_lowercase().contains(needle))
                || output
                    .as_deref()
                    .is_some_and(|text| text.to_ascii_lowercase().contains(needle))
        }
        TranscriptItem::System { summary, .. } => summary.to_lowercase().contains(needle),
        TranscriptItem::Reasoning { text, .. } => text.to_lowercase().contains(needle),
        TranscriptItem::Question {
            question, answer, ..
        } => {
            question.to_ascii_lowercase().contains(needle)
                || answer
                    .as_deref()
                    .is_some_and(|text| text.to_ascii_lowercase().contains(needle))
        }
        TranscriptItem::Ui {
            document,
            streaming,
            ..
        } => ui_fallback_text(document, *streaming)
            .to_ascii_lowercase()
            .contains(needle),
        TranscriptItem::Routing {
            to_provider,
            to_model,
            from_provider,
            from_model,
            ..
        } => {
            to_provider.to_ascii_lowercase().contains(needle)
                || to_model.to_ascii_lowercase().contains(needle)
                || from_provider
                    .as_deref()
                    .is_some_and(|value| value.to_ascii_lowercase().contains(needle))
                || from_model
                    .as_deref()
                    .is_some_and(|value| value.to_ascii_lowercase().contains(needle))
        }
    }
}

fn window_start(total: usize, height: usize, scroll: usize) -> usize {
    if height == 0 || total <= height {
        return 0;
    }
    let max_scroll = total - height;
    let from_bottom = scroll.min(max_scroll);
    total - height - from_bottom
}

pub(crate) fn transcript_window(
    lines: &[Line<'static>],
    spinner: Option<Line<'static>>,
    height: usize,
    scroll: usize,
) -> Vec<Line<'static>> {
    if height == 0 {
        return Vec::new();
    }
    let total = lines.len() + usize::from(spinner.is_some());
    if total == 0 {
        return Vec::new();
    }
    let start = window_start(total, height, scroll);
    let mut visible = Vec::new();
    if start < lines.len() {
        let end = (start + height).min(lines.len());
        visible.extend(lines[start..end].iter().cloned());
    }
    if let Some(spinner) = spinner
        && visible.len() < height
        && start + visible.len() < total
    {
        visible.push(spinner);
    }
    visible
}

pub(crate) fn window_bounds(total: usize, height: usize, scroll: usize) -> (usize, usize) {
    let start = window_start(total, height, scroll);
    (start, (start + height).min(total))
}

/// Plain text for rendered transcript rows, in the exact wrapped shape the
/// screen shows. Drag-selection copy builds its rows from these lines so a
/// wrapped `run failed: …` request error copies in full.
pub(crate) fn plain_transcript_lines(lines: &[Line<'static>]) -> Vec<String> {
    lines
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect()
}

fn sender_palette_color(theme: &Theme, name: &str) -> ratatui::style::Color {
    match blora_types::im_sender::color_slot(name) {
        0 => theme.accent,
        1 => theme.sage,
        2 => theme.amber,
        3 => theme.rose,
        _ => theme.rust,
    }
}

/// Header label for a `user.input` row that was produced by a subagent or
/// another agent rather than typed by the user.
fn user_input_origin_label(origin: blora_session::UserInputOrigin, text: &str) -> String {
    use blora_session::UserInputOrigin;
    match origin {
        UserInputOrigin::User => "you".to_owned(),
        UserInputOrigin::SubagentBrief => {
            let role = text
                .strip_prefix("[subagent:")
                .and_then(|rest| rest.split_once(']'))
                .map(|(role, _)| role.trim())
                .filter(|role| !role.is_empty());
            match role {
                Some(role) => format!(
                    "{} {role}",
                    crate::i18n::tr("transcript.subagent", "子代理")
                ),
                None => crate::i18n::tr("transcript.subagent", "子代理"),
            }
        }
        UserInputOrigin::SubagentResult => {
            let role = text
                .strip_prefix("[subagent-result]")
                .and_then(|rest| rest.trim_start().split_whitespace().next())
                .filter(|role| !role.is_empty());
            let label = crate::i18n::tr("transcript.subagent_result", "子代理结果");
            match role {
                Some(role) => format!("{label} · {role}"),
                None => label,
            }
        }
        UserInputOrigin::AgentMessage => {
            let sender = text
                .strip_prefix("[agent message from ")
                .and_then(|rest| rest.split_once(']'))
                .map(|(sender, _)| sender.trim())
                .filter(|sender| !sender.is_empty());
            let label = crate::i18n::tr("transcript.agent_message", "代理消息");
            match sender {
                Some(sender) => format!("{label} · {sender}"),
                None => label,
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn push_text_with_images(
    out: &mut Vec<Line<'static>>,
    image_lines: &mut Vec<ImagePlacement>,
    role: &str,
    accent: ratatui::style::Color,
    text: &str,
    workspace: &Path,
    protocol: crate::terminal_image::ImageProtocol,
    user: bool,
    width: usize,
    needle: Option<&str>,
    message_roles: bool,
    theme: &Theme,
) {
    let segments = split_markdown_images(text);
    if !segments
        .iter()
        .any(|segment| matches!(segment, MarkdownSegment::Image { .. }))
    {
        if user {
            push_block(out, role, accent, text, width, needle, message_roles, theme);
        } else {
            push_block_non_user_text(out, role, accent, text, width, needle, message_roles, theme);
        }
        return;
    }
    for segment in segments {
        match segment {
            MarkdownSegment::Text(part) => {
                if part.trim().is_empty() {
                    continue;
                }
                if user {
                    push_block(
                        out,
                        role,
                        accent,
                        part.trim(),
                        width,
                        needle,
                        message_roles,
                        theme,
                    );
                } else {
                    push_block_non_user_text(
                        out,
                        role,
                        accent,
                        part.trim(),
                        width,
                        needle,
                        message_roles,
                        theme,
                    );
                }
            }
            MarkdownSegment::Image { alt, path } => {
                let full = resolve_workspace_image_path(workspace, path);
                if crate::video::is_video_path(&full) {
                    push_local_video(
                        out,
                        image_lines,
                        &full,
                        alt,
                        width,
                        protocol,
                        theme,
                        2,
                        true,
                    );
                } else {
                    let _ = push_local_image(
                        out,
                        image_lines,
                        &full,
                        alt,
                        width,
                        protocol,
                        theme,
                        2,
                        true,
                    );
                }
            }
        }
    }
}

fn push_block_non_user_text(
    out: &mut Vec<Line<'static>>,
    role: &str,
    accent: ratatui::style::Color,
    text: &str,
    width: usize,
    needle: Option<&str>,
    message_roles: bool,
    theme: &Theme,
) {
    out.extend(role_block_lines_non_user(
        role,
        accent,
        text,
        width,
        needle,
        message_roles,
        theme,
    ));
}

enum MarkdownSegment<'a> {
    Text(&'a str),
    Image { alt: &'a str, path: &'a str },
}

fn split_markdown_images(text: &str) -> Vec<MarkdownSegment<'_>> {
    let mut segments = Vec::new();
    let mut cursor = 0usize;
    let mut search_from = 0usize;
    while let Some(relative) = text[search_from..].find('[') {
        let bracket = search_from + relative;
        let is_image = bracket > 0 && text.as_bytes()[bracket - 1] == b'!';
        let marker_start = if is_image { bracket - 1 } else { bracket };
        let after = &text[bracket + 1..];
        let Some(close_bracket) = after.find(']') else {
            break;
        };
        let Some(after_bracket) = after[close_bracket + 1..].strip_prefix('(') else {
            search_from = bracket + 1;
            continue;
        };
        let Some(close_paren) = after_bracket.find(')') else {
            search_from = bracket + 1;
            continue;
        };
        let alt = &after[..close_bracket];
        let path = after_bracket[..close_paren]
            .trim()
            .trim_matches('<')
            .trim_matches('>');
        let remote_or_empty = path.is_empty()
            || path.starts_with("http://")
            || path.starts_with("https://")
            || path.starts_with("data:");
        let video_link =
            !is_image && !remote_or_empty && crate::video::is_video_path(Path::new(path));
        if remote_or_empty || (!is_image && !video_link) {
            search_from = bracket + 1;
            continue;
        }
        if marker_start > cursor {
            segments.push(MarkdownSegment::Text(&text[cursor..marker_start]));
        }
        segments.push(MarkdownSegment::Image { alt, path });
        cursor = bracket + close_bracket + close_paren + 3;
        search_from = cursor;
    }
    if cursor < text.len() {
        segments.push(MarkdownSegment::Text(&text[cursor..]));
    }
    segments
}

fn resolve_workspace_image_path(workspace: &Path, candidate: &str) -> std::path::PathBuf {
    let unescaped = candidate.replace("%20", " ");
    let candidate_path = Path::new(&unescaped);
    if candidate_path.is_absolute() {
        candidate_path.to_path_buf()
    } else {
        workspace.join(candidate_path)
    }
}

fn image_target_label(label: &str, path: &Path) -> String {
    let trimmed = label.trim();
    if !trimmed.is_empty() && !trimmed.contains('\n') && trimmed.width() <= 60 {
        return trimmed.to_owned();
    }
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.trim().is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| path.display().to_string())
}

fn image_fallback_text(label: &str, path: &Path) -> String {
    let shown = if label.trim().is_empty() {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string())
    } else {
        label.trim().to_owned()
    };
    format!("[图片: {shown} · {}]", path.display())
}

#[allow(clippy::too_many_arguments)]
fn push_local_image(
    out: &mut Vec<Line<'static>>,
    image_lines: &mut Vec<ImagePlacement>,
    path: &Path,
    label: &str,
    width: usize,
    protocol: crate::terminal_image::ImageProtocol,
    theme: &Theme,
    indent: usize,
    show_fallback: bool,
) -> bool {
    let image = if protocol == crate::terminal_image::ImageProtocol::Off {
        None
    } else {
        let max_cols = width.saturating_sub(indent).min(64);
        crate::terminal_image::render_image(path, max_cols, 16, protocol)
    };
    if let Some(image) = image {
        let start_line = out.len();
        let prefix = " ".repeat(indent);
        for line in image.lines() {
            let mut spans = Vec::with_capacity(line.spans.len() + 1);
            spans.push(Span::styled(prefix.clone(), theme.mute()));
            spans.extend(line.spans);
            out.push(Line::from(spans));
        }
        image_lines.push(ImagePlacement {
            start_line,
            end_line: out.len(),
            offset: indent,
            hit_width: None,
            image,
            target: ImageTarget::image(path.to_path_buf(), image_target_label(label, path)),
        });
        return true;
    }
    if !show_fallback {
        return false;
    }
    push_fallback_image_text(out, label, path, width, indent, theme);
    false
}

fn video_caption(name: &str, info: Option<&crate::video::VideoInfo>) -> String {
    match info {
        Some(info) => {
            let label = crate::video::video_info_label(info);
            if label.is_empty() {
                format!("▶ {name}")
            } else {
                format!("▶ {name} · {label}")
            }
        }
        None => format!("▶ {name}"),
    }
}

fn video_fallback_text(name: &str, info: Option<&crate::video::VideoInfo>) -> String {
    match info {
        Some(info) => {
            let label = crate::video::video_info_label(info);
            if label.is_empty() {
                format!("[视频: {name}]")
            } else {
                format!("[视频: {name} · {label}]")
            }
        }
        None => format!("[视频: {name}]"),
    }
}

#[allow(clippy::too_many_arguments)]
fn push_local_video(
    out: &mut Vec<Line<'static>>,
    image_lines: &mut Vec<ImagePlacement>,
    path: &Path,
    label: &str,
    width: usize,
    protocol: crate::terminal_image::ImageProtocol,
    theme: &Theme,
    indent: usize,
    show_fallback: bool,
) -> bool {
    let info = crate::video::probe_cached(path);
    let name = image_target_label(label, path);
    let max_cols = width.saturating_sub(indent).min(64);
    let poster = if protocol == crate::terminal_image::ImageProtocol::Off
        || crate::settings::inline_video_mode() == crate::video::InlineVideoMode::Off
    {
        None
    } else {
        crate::video::render_poster(path, max_cols, 16, protocol)
    };
    if let Some(image) = poster {
        let start_line = out.len();
        let prefix = " ".repeat(indent);
        for line in image.lines() {
            let mut spans = Vec::with_capacity(line.spans.len() + 1);
            spans.push(Span::styled(prefix.clone(), theme.mute()));
            spans.extend(line.spans);
            out.push(Line::from(spans));
        }
        let caption = video_caption(&name, info.as_ref());
        let caption_width = caption.width().min(width.saturating_sub(indent).max(1));
        out.push(Line::from(vec![
            Span::styled(prefix, theme.mute()),
            Span::styled(caption, theme.fg(theme.text_dim)),
        ]));
        let hit_width = image.cols.max(caption_width);
        image_lines.push(ImagePlacement {
            start_line,
            end_line: out.len(),
            offset: indent,
            hit_width: Some(hit_width),
            image,
            target: ImageTarget::video(path.to_path_buf(), name),
        });
        return true;
    }
    if !show_fallback {
        return false;
    }
    let fallback = video_fallback_text(&name, info.as_ref());
    push_fallback_text_lines(out, &fallback, path, width, indent, theme);
    false
}

fn push_fallback_image_text(
    out: &mut Vec<Line<'static>>,
    label: &str,
    path: &Path,
    width: usize,
    indent: usize,
    theme: &Theme,
) {
    let fallback = image_fallback_text(label, path);
    push_fallback_text_lines(out, &fallback, path, width, indent, theme);
}

fn push_fallback_text_lines(
    out: &mut Vec<Line<'static>>,
    fallback: &str,
    _path: &Path,
    width: usize,
    indent: usize,
    theme: &Theme,
) {
    for wrapped in wrap_text(fallback, width.saturating_sub(indent).max(8)) {
        out.push(Line::from(vec![
            Span::styled(" ".repeat(indent), theme.mute()),
            Span::styled(wrapped, theme.mute()),
        ]));
    }
}

fn push_attachment_media(
    out: &mut Vec<Line<'static>>,
    image_lines: &mut Vec<ImagePlacement>,
    attachments: &[AttachmentRef],
    width: usize,
    workspace: &Path,
    protocol: crate::terminal_image::ImageProtocol,
    theme: &Theme,
    indent: usize,
) {
    for attachment in attachments {
        let full = resolve_workspace_image_path(workspace, &attachment.path);
        let label = attachment.name.as_deref().unwrap_or(&attachment.path);
        if crate::video::is_video_attachment(attachment) {
            push_local_video(
                out,
                image_lines,
                &full,
                label,
                width,
                protocol,
                theme,
                indent,
                true,
            );
        } else if attachment.is_image() {
            push_local_image(
                out,
                image_lines,
                &full,
                label,
                width,
                protocol,
                theme,
                indent,
                true,
            );
        }
    }
}

fn push_tool_images(
    out: &mut Vec<Line<'static>>,
    image_lines: &mut Vec<ImagePlacement>,
    group: &[(usize, &TranscriptItem)],
    width: usize,
    workspace: &Path,
    protocol: crate::terminal_image::ImageProtocol,
    theme: &Theme,
) {
    let mut attachments = Vec::new();
    for (_, item) in group {
        if let TranscriptItem::Tool {
            name,
            status,
            attachments: item_attachments,
            ..
        } = item
        {
            if status == "failed"
                || status == "error"
                || !matches!(
                    name.as_str(),
                    "view_image"
                        | "read_file"
                        | "edit_image"
                        | "browser"
                        | "computer"
                        | "generate_image"
                        | "generate_video"
                )
            {
                continue;
            }
            attachments.extend(
                item_attachments
                    .iter()
                    .filter(|attachment| {
                        attachment.is_image() || crate::video::is_video_attachment(attachment)
                    })
                    .cloned(),
            );
        }
    }
    push_attachment_media(
        out,
        image_lines,
        &attachments,
        width,
        workspace,
        protocol,
        theme,
        4,
    );
}

fn push_block(
    out: &mut Vec<Line<'static>>,
    role: &str,
    accent: ratatui::style::Color,
    text: &str,
    width: usize,
    needle: Option<&str>,
    message_roles: bool,
    theme: &Theme,
) {
    out.extend(role_block_lines(
        role,
        accent,
        text,
        width,
        needle,
        message_roles,
        theme,
    ));
}

fn push_block_incremental(
    out: &mut Vec<Line<'static>>,
    state: &mut crate::markdown::RenderState,
    role: &str,
    accent: ratatui::style::Color,
    text: &str,
    width: usize,
    needle: Option<&str>,
    message_roles: bool,
    theme: &Theme,
) {
    out.extend(role_block_lines_with_state(
        role,
        accent,
        text,
        width,
        needle,
        message_roles,
        theme,
        Some(state),
        accent == theme.rose,
    ));
}

/// Column where a tool-summary chip's text starts (after `▐✓ `).
pub(super) const TOOL_SUMMARY_TEXT_OFFSET: u16 = 3;

/// A chat message rendered in the transcript.
/// When `message_roles` is enabled, both user (`● <role>`) and Blora (`✦ Blora`)
/// render their role header and `│ ` rail; when `user_message_tint` is enabled,
/// user blocks also receive a subtle full-width background tint (and a compact `>`
/// prompt when `message_roles` is off).
pub(crate) fn role_block_lines(
    role: &str,
    accent: ratatui::style::Color,
    text: &str,
    width: usize,
    needle: Option<&str>,
    message_roles: bool,
    theme: &Theme,
) -> Vec<Line<'static>> {
    role_block_lines_with_state(
        role,
        accent,
        text,
        width,
        needle,
        message_roles,
        theme,
        None,
        accent == theme.rose,
    )
}

/// Render a chat block that is known not to be a user message. Unlike
/// `role_block_lines`, the role style never depends on the accent color, so
/// plain/no-color themes cannot misclassify subagent or agent rows as user
/// messages.
pub(crate) fn role_block_lines_non_user(
    role: &str,
    accent: ratatui::style::Color,
    text: &str,
    width: usize,
    needle: Option<&str>,
    message_roles: bool,
    theme: &Theme,
) -> Vec<Line<'static>> {
    role_block_lines_with_state(
        role,
        accent,
        text,
        width,
        needle,
        message_roles,
        theme,
        None,
        false,
    )
}

fn role_block_lines_with_state(
    role: &str,
    accent: ratatui::style::Color,
    text: &str,
    width: usize,
    needle: Option<&str>,
    message_roles: bool,
    theme: &Theme,
    mut state: Option<&mut crate::markdown::RenderState>,
    user: bool,
) -> Vec<Line<'static>> {
    let mut render_markdown = |text: &str, width: usize| {
        state.as_deref_mut().map_or_else(
            || crate::markdown::render(text, width, needle, theme),
            |state| crate::markdown::render_incremental(text, width, needle, theme, state),
        )
    };
    if user {
        let tint = crate::settings::user_message_tint();
        let bg = tint.then(|| theme.user_message_bg());
        let pad_style = match bg {
            Some(bg) => Style::default().bg(bg),
            None => Style::default(),
        };
        let finish_line = |mut spans: Vec<Span<'static>>| -> Line<'static> {
            if let Some(bg) = bg {
                for s in &mut spans {
                    if s.style.bg.is_none() {
                        s.style = s.style.bg(bg);
                    }
                }
                let used: usize = spans.iter().map(|s| s.content.width()).sum();
                if width > used {
                    spans.push(Span::styled(" ".repeat(width - used), pad_style));
                }
                Line::from(spans).style(pad_style)
            } else {
                Line::from(spans)
            }
        };

        let mut lines = Vec::new();
        if message_roles {
            lines.push(finish_line(vec![
                Span::styled("● ", theme.fg(theme.accent)),
                Span::styled(
                    role.to_owned(),
                    theme.fg(theme.text).add_modifier(Modifier::BOLD),
                ),
            ]));
            if width < 16 {
                let rendered = render_markdown(text, width.max(8));
                lines.extend(rendered.into_iter().map(|l| finish_line(l.spans)));
                return lines;
            }
            let body_width = width.saturating_sub(4).max(8);
            let rendered = render_markdown(text, body_width);
            let rail = theme.fg(theme.accent);
            for line in rendered {
                let mut spans = vec![Span::styled("│ ", rail)];
                spans.extend(line.spans);
                lines.push(finish_line(spans));
            }
            return lines;
        }

        let body_width = width.saturating_sub(2).max(8);
        let rendered = render_markdown(text, body_width);
        let prompt_style = theme.fg(theme.accent).add_modifier(Modifier::BOLD);
        for (idx, line) in rendered.into_iter().enumerate() {
            let mut spans = Vec::new();
            let lead = if idx == 0 {
                Span::styled("> ", prompt_style)
            } else {
                Span::styled("  ", pad_style)
            };
            spans.push(lead);
            let mut body_spans = line.spans.into_iter();
            if let Some(first) = body_spans.next()
                && first.content != "  "
            {
                spans.push(first);
            }
            spans.extend(body_spans);
            lines.push(finish_line(spans));
        }
        return lines;
    }

    let mut lines = Vec::new();
    if message_roles {
        lines.push(Line::from(vec![
            Span::styled("✦ ", theme.fg(accent).add_modifier(Modifier::BOLD)),
            Span::styled(
                role.to_owned(),
                theme.fg(theme.text).add_modifier(Modifier::BOLD),
            ),
        ]));
    }
    if width < 16 {
        let rendered = render_markdown(text, width.max(8));
        lines.extend(rendered);
        return lines;
    }
    let body_width = width.saturating_sub(4).max(8);
    let rendered = render_markdown(text, body_width);
    let rail = theme.fg(theme.hairline);
    for line in rendered {
        let mut spans = vec![Span::styled("│ ", rail)];
        spans.extend(line.spans);
        lines.push(Line::from(spans));
    }
    lines
}

pub(crate) fn role_block_lines_incremental(
    role: &str,
    accent: ratatui::style::Color,
    text: &str,
    width: usize,
    needle: Option<&str>,
    message_roles: bool,
    theme: &Theme,
    state: &mut crate::markdown::RenderState,
) -> Vec<Line<'static>> {
    role_block_lines_with_state(
        role,
        accent,
        text,
        width,
        needle,
        message_roles,
        theme,
        Some(state),
        accent == theme.rose,
    )
}

/// Body column used by `role_block_lines` for an assistant block.
pub(crate) fn assistant_body_column(width: usize) -> usize {
    if width < 16 { 0 } else { 2 }
}

pub(crate) fn assistant_body_start_line(start_line: usize, message_roles: bool) -> usize {
    start_line + usize::from(message_roles)
}

pub(super) fn highlight_spans(
    text: &str,
    needle: Option<&str>,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let Some(needle) = needle.filter(|item| !item.is_empty()) else {
        return vec![Span::styled(text.to_owned(), theme.fg(theme.text))];
    };
    let lower = text.to_ascii_lowercase();
    let mut spans = Vec::new();
    let mut rest = text;
    let mut rest_lower = lower.as_str();
    while let Some(at) = rest_lower.find(needle) {
        if at > 0 {
            spans.push(Span::styled(rest[..at].to_owned(), theme.fg(theme.text)));
        }
        let end = at + needle.len();
        spans.push(Span::styled(
            rest[at..end].to_owned(),
            theme.fg(theme.amber).add_modifier(Modifier::BOLD),
        ));
        rest = &rest[end..];
        rest_lower = &rest_lower[end..];
    }
    if !rest.is_empty() {
        spans.push(Span::styled(rest.to_owned(), theme.fg(theme.text)));
    }
    if spans.is_empty() {
        spans.push(Span::styled(text.to_owned(), theme.fg(theme.text)));
    }
    spans
}

#[cfg(test)]
mod tests {
    #[test]
    fn long_activity_chip_lines_stay_within_width() {
        use blora_session::{SessionProjection, TranscriptItem};
        let mut projection = SessionProjection::new();
        projection.transcript.push(TranscriptItem::Tool {
            name: "shell".to_owned(),
            status: "completed".to_owned(),
            event_id: blora_types::EventId::generate(),
            arguments: Some("{\"command\":\"git log\"}".to_owned()),
            output: Some(
                "[main 2147483647] a\n[main 4028236692] b\n[main 1000000007] c\n\
                 [main 0023334455] d\n[main 0020123456] e"
                    .to_owned(),
            ),
            call_id: None,
            attachments: Vec::new(),
        });
        let width = 40;
        let rendered = super::transcript_lines(
            &projection,
            None,
            false,
            true,
            width,
            "you",
            &crate::theme::Theme::dark(),
        );
        let text = rendered
            .lines
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(rendered.lines.len(), 1, "{text}");
        assert!(
            unicode_width::UnicodeWidthStr::width(rendered.lines[0].to_string().as_str()) <= width,
            "activity line overflows {width}: {text}"
        );
    }

    #[test]
    fn scrollbar_badge_is_clickable_and_only_visible_when_scrolled() {
        use crate::view::{Hit, HitMap};
        let theme = Theme::dark();
        let area = ratatui::layout::Rect::new(0, 0, 30, 6);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(30, 6)).unwrap();
        let mut badge = None;
        terminal
            .draw(|frame| {
                badge = super::render_transcript_scrollbar(frame, area, 20, 5, &theme);
            })
            .unwrap();
        let badge = badge.expect("scrolled transcript shows the jump badge");
        assert_eq!(badge.y, area.bottom() - 1);
        assert_eq!(badge.width, 6);
        let hits = HitMap {
            transcript: area,
            transcript_jump_bottom: Some(badge),
            ..HitMap::default()
        };
        assert_eq!(hits.hit(badge.x, badge.y), Some(Hit::TranscriptJumpBottom));
        assert_eq!(hits.hit(badge.right(), badge.y), Some(Hit::Transcript));
        let mut no_badge = None;
        terminal
            .draw(|frame| {
                no_badge = super::render_transcript_scrollbar(frame, area, 20, 0, &theme);
            })
            .unwrap();
        assert!(no_badge.is_none());
    }

    #[test]
    fn envelope_user_messages_render_sender_labels_and_clean_bodies() {
        let mut proj = blora_session::SessionProjection::default();
        for (name, id, body) in [
            ("小明", "OPENID_A", "大家好"),
            ("小红", "OPENID_B", "你好呀\n第二行"),
        ] {
            let meta = blora_types::im_sender::ImSenderMeta {
                name: name.to_owned(),
                id: id.to_owned(),
                platform: "qq".to_owned(),
                chat_type: "group".to_owned(),
                guide: Some("写<@openid>提及".to_owned()),
                dm_authorized: false,
                is_owner: false,
                sender_role: None,
                chat_name: None,
                chat_member_count: None,
            };
            proj.transcript.push(blora_session::TranscriptItem::User {
                text: blora_types::im_sender::encode_prompt(&meta, body),
                attachments: Vec::new(),
                event_id: blora_types::EventId::generate(),
                origin: blora_session::UserInputOrigin::User,
            });
        }
        let theme = crate::theme::Theme::dark();
        let rendered = super::transcript_lines(&proj, None, false, true, 80, "本地用户", &theme);
        let text = rendered
            .lines
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("小明"), "{text}");
        assert!(text.contains("小红"), "{text}");
        assert!(text.contains("大家好"), "{text}");
        assert!(text.contains("你好呀"), "{text}");
        assert!(!text.contains("<im-meta>"), "{text}");
        assert!(!text.contains("im-meta"), "{text}");
        assert!(!text.contains("写<@openid>提及"), "{text}");
        // Envelope should not use generic viewer label.
        assert!(!text.contains("本地用户"), "{text}");
    }

    use super::{
        AssistantBlock, REVEAL_CATCH_UP_WINDOW_MS, RevealState, conceal_line_consume, spinner,
        spinner_line,
    };
    use crate::theme::Theme;
    use unicode_segmentation::UnicodeSegmentation;

    fn spinner_line_text(tick: u64) -> String {
        let theme = Theme::dark();
        spinner_line(tick, &theme)
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn spinner_line_shows_only_the_current_star() {
        for tick in [0_u64, 1, 19, 20, 38, 39] {
            let text = spinner_line_text(tick);
            let trimmed = text.trim();
            assert_eq!(trimmed, spinner(tick).to_string(), "tick {tick}: {text:?}");
            assert_eq!(trimmed.chars().count(), 1, "tick {tick}: {text:?}");
            assert!(!text.contains("正在处理"), "tick {tick}: {text:?}");
            assert!(!text.contains('●'), "tick {tick}: {text:?}");
            assert!(!text.contains('·'), "tick {tick}: {text:?}");
        }
        assert_eq!(spinner_line_text(0).trim(), "✦");
        assert_eq!(spinner_line_text(19).trim(), "✽");
        assert_eq!(spinner_line_text(20).trim(), "✼");
        assert_eq!(spinner_line_text(38).trim(), "✦");
    }

    #[test]
    fn conceal_consumes_exact_visible_grapheme_budget_across_short_lines() {
        let theme = Theme::dark();
        let mut lines = vec![
            ratatui::text::Line::from("│ abc"),
            ratatui::text::Line::from("│ de"),
        ];
        let first = conceal_line_consume(&mut lines[0], 2, 1);
        assert_eq!(first, 1);
        assert_eq!(lines[0].to_string(), "│ a  ");
        let second = conceal_line_consume(&mut lines[1], 2, 0);
        assert_eq!(second, 0);
        assert_eq!(lines[1].to_string(), "│   ");
        let _ = theme;
    }

    #[test]
    fn body_column_preserves_rail_and_counts_spaces() {
        let mut line = ratatui::text::Line::from("│ a b");
        let consumed = conceal_line_consume(&mut line, 2, 2);
        assert_eq!(consumed, 2);
        assert_eq!(line.to_string(), "│ a  ");
    }

    #[test]
    fn reveal_counts_advance_with_elapsed_time_and_clamp() {
        let start = std::time::Instant::now();
        let mut state = RevealState::new();
        state.begin_at("ses", start);
        let block = AssistantBlock {
            start_line: 0,
            body_start_line: 1,
            end_line: 2,
            text: "abcd".to_owned(),
            grapheme_count: 4,
            key: "live:ses".to_owned(),
            live: true,
            body_column: 2,
        };
        state.advance("ses", std::slice::from_ref(&block), start, false);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), start, false),
            vec![Some(0)]
        );
        let later = start + std::time::Duration::from_millis(48);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), later, false),
            vec![Some(2)]
        );
        let done = start + std::time::Duration::from_millis(24 * 10);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), done, false),
            vec![None]
        );
    }

    #[test]
    fn reduce_motion_clears_reveal_progress() {
        let start = std::time::Instant::now();
        let mut state = RevealState::new();
        let block = AssistantBlock {
            start_line: 0,
            body_start_line: 1,
            end_line: 2,
            text: "abcd".to_owned(),
            grapheme_count: 4,
            key: "live:ses".to_owned(),
            live: true,
            body_column: 2,
        };
        state.advance("ses", std::slice::from_ref(&block), start, false);
        state.advance("ses", std::slice::from_ref(&block), start, true);
        assert!(state.entries.is_empty());
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), start, true),
            vec![None]
        );
    }

    #[test]
    fn reduce_motion_rebase_suppresses_live_reveal_until_motion_returns() {
        let start = std::time::Instant::now();
        let mut state = RevealState::new();
        let mut block = AssistantBlock {
            start_line: 0,
            body_start_line: 1,
            end_line: 2,
            text: "abcd".to_owned(),
            grapheme_count: 4,
            key: "live:ses".to_owned(),
            live: true,
            body_column: 2,
        };
        state.rebase_at("ses", std::slice::from_ref(&block), Some(start), true);
        assert!(!state.reveal_active(start));
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), start, true),
            vec![None]
        );

        let next = start + std::time::Duration::from_millis(24);
        block.text.push_str("e");
        state.advance("ses", std::slice::from_ref(&block), next, false);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), next, false),
            vec![None]
        );
    }

    #[test]
    fn live_reveal_keeps_progress_after_full_display_and_continues_with_delta() {
        let start = std::time::Instant::now();
        let mut state = RevealState::new();
        state.reset_session_at("ses", start);
        let mut block = AssistantBlock {
            start_line: 0,
            body_start_line: 1,
            end_line: 2,
            text: "abcd".to_owned(),
            grapheme_count: 4,
            key: "live:ses".to_owned(),
            live: true,
            body_column: 2,
        };
        state.advance("ses", std::slice::from_ref(&block), start, false);
        let done = start + std::time::Duration::from_millis(24 * 10);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), done, false),
            vec![None]
        );
        assert!(state.entries.contains_key(&block.key));

        block.text.push_str("ef");
        let next = done + std::time::Duration::from_millis(1);
        state.advance("ses", std::slice::from_ref(&block), next, false);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), next, false),
            vec![Some(4)]
        );
        let later = next + std::time::Duration::from_millis(48);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), later, false),
            vec![None]
        );
    }

    #[test]
    fn live_to_completed_preserves_reveal_progress() {
        let start = std::time::Instant::now();
        let mut state = RevealState::new();
        state.reset_session_at("ses", start);
        let live = AssistantBlock {
            start_line: 0,
            body_start_line: 1,
            end_line: 2,
            text: "hello".to_owned(),
            grapheme_count: 5,
            key: "live:daemon:1".to_owned(),
            live: true,
            body_column: 2,
        };
        state.advance("ses", std::slice::from_ref(&live), start, false);
        let completed = AssistantBlock {
            key: "assistant:1".to_owned(),
            live: false,
            ..live.clone()
        };
        let later = start + std::time::Duration::from_millis(48);
        state.advance("ses", std::slice::from_ref(&completed), later, false);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&completed), later, false),
            vec![Some(2)]
        );
    }

    #[test]
    fn live_reveal_resumes_from_visible_prefix_when_seen_key_lost_entry() {
        let start = std::time::Instant::now();
        let mut state = RevealState::new();
        state.reset_session_at("ses", start);
        let mut block = AssistantBlock {
            start_line: 0,
            body_start_line: 1,
            end_line: 2,
            text: "abcd".to_owned(),
            grapheme_count: 4,
            key: "live:ses".to_owned(),
            live: true,
            body_column: 2,
        };
        state.advance("ses", std::slice::from_ref(&block), start, false);
        state.entries.clear();
        block.text.push_str("e");
        let next = start + std::time::Duration::from_millis(48);
        state.advance("ses", std::slice::from_ref(&block), next, false);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), next, false),
            vec![Some(4)]
        );
        let later = next + std::time::Duration::from_millis(24);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), later, false),
            vec![None]
        );
    }

    #[test]
    fn reduce_motion_toggle_back_does_not_hide_running_live_text() {
        let start = std::time::Instant::now();
        let mut state = RevealState::new();
        state.reset_session_at("ses", start);
        let mut block = AssistantBlock {
            start_line: 0,
            body_start_line: 1,
            end_line: 2,
            text: "abcd".to_owned(),
            grapheme_count: 4,
            key: "live:ses".to_owned(),
            live: true,
            body_column: 2,
        };
        state.advance("ses", std::slice::from_ref(&block), start, true);
        let next = start + std::time::Duration::from_millis(24);
        block.text.push_str("e");
        state.advance("ses", std::slice::from_ref(&block), next, false);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), next, false),
            vec![None]
        );
    }

    #[test]
    fn historical_blocks_are_baseline_and_new_completed_blocks_reveal_from_start() {
        let start = std::time::Instant::now();
        let mut state = RevealState::new();
        state.reset_session_at("ses", start);
        let historical = AssistantBlock {
            start_line: 0,
            body_start_line: 1,
            end_line: 2,
            text: "history".to_owned(),
            grapheme_count: 7,
            key: "assistant:history".to_owned(),
            live: false,
            body_column: 2,
        };
        state.advance("ses", std::slice::from_ref(&historical), start, false);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&historical), start, false),
            vec![None]
        );
        let fresh = AssistantBlock {
            key: "assistant:fresh".to_owned(),
            text: "fresh reply".to_owned(),
            ..historical.clone()
        };
        let next = start + std::time::Duration::from_millis(1);
        state.advance("ses", &[historical.clone(), fresh.clone()], next, false);
        assert_eq!(
            state.counts("ses", &[historical, fresh], next, false),
            vec![None, Some(0)]
        );
    }

    #[test]
    fn fast_stream_reveal_keeps_up_with_generation_instead_of_waiting_for_completion() {
        let start = std::time::Instant::now();
        let mut state = RevealState::new();
        state.reset_session_at("ses", start);
        let mut text = String::new();
        let mut block = AssistantBlock {
            start_line: 0,
            body_start_line: 1,
            end_line: 2,
            text: String::new(),
            grapheme_count: 0,
            key: "live:ses".to_owned(),
            live: true,
            body_column: 2,
        };
        let mut now = start;
        let mut saw_visible_during_generation = false;
        for step in 0..20 {
            text.push_str("abcdefghijklmnopqrstuvwxyz0123456789abcd");
            block.text.clone_from(&text);
            block.grapheme_count = text.graphemes(true).count();
            state.advance("ses", std::slice::from_ref(&block), now, false);
            now += std::time::Duration::from_millis(40);
            let counts = state.counts("ses", std::slice::from_ref(&block), now, false);
            let visible = match counts[0] {
                Some(visible) => visible,
                None => block.grapheme_count,
            };
            if visible > 0 {
                saw_visible_during_generation = true;
            }
            assert!(
                block.grapheme_count - visible <= 260,
                "step {step}: only {visible}/{} graphemes visible while streaming",
                block.grapheme_count
            );
        }
        assert!(saw_visible_during_generation);
        let done = now + std::time::Duration::from_millis(REVEAL_CATCH_UP_WINDOW_MS + 20);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), done, false),
            vec![None]
        );
    }

    #[test]
    fn completed_block_without_deltas_reveals_within_catch_up_window() {
        let start = std::time::Instant::now();
        let mut state = RevealState::new();
        state.reset_session_at("ses", start);
        state.advance("ses", &[], start, false);
        let text = "x".repeat(400);
        let block = AssistantBlock {
            start_line: 0,
            body_start_line: 1,
            end_line: 2,
            text,
            grapheme_count: 400,
            key: "assistant:big".to_owned(),
            live: false,
            body_column: 2,
        };
        state.advance("ses", std::slice::from_ref(&block), start, false);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), start, false),
            vec![Some(0)]
        );
        let mid = start + std::time::Duration::from_millis(90);
        let counts = state.counts("ses", std::slice::from_ref(&block), mid, false);
        assert!(matches!(counts[0], Some(visible) if visible > 100 && visible < 400));
        let done = start + std::time::Duration::from_millis(REVEAL_CATCH_UP_WINDOW_MS);
        assert_eq!(
            state.counts("ses", std::slice::from_ref(&block), done, false),
            vec![None]
        );
    }
    use super::{
        SessionProjection, TranscriptCache, TranscriptItem, plain_transcript_lines,
        transcript_lines_with_options,
    };
    #[test]
    fn transcript_renders_image_attachment_lines_and_fallbacks() {
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = Vec::new();
        image::DynamicImage::new_rgba8(80, 40)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        let relative = ".blora/attachments/s1/cat.png";
        let full = dir.path().join(relative);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, &bytes).unwrap();

        let mut projection = SessionProjection::new();
        projection.transcript.push(TranscriptItem::User {
            text: "看看这张图".to_owned(),
            attachments: vec![blora_content::AttachmentRef {
                id: "att_cat".to_owned(),
                kind: "image".to_owned(),
                mime: "image/png".to_owned(),
                name: Some("cat.png".to_owned()),
                path: relative.to_owned(),
                sha256: "hash".to_owned(),
                bytes: bytes.len() as u64,
                width: Some(80),
                height: Some(40),
            }],
            event_id: blora_types::EventId::generate(),
            origin: blora_session::UserInputOrigin::User,
        });
        let rendered = transcript_lines_with_options(
            &projection,
            None,
            false,
            true,
            80,
            "you",
            &Theme::plain(),
            dir.path(),
            crate::terminal_image::ImageProtocol::Unicode,
        );
        assert_eq!(rendered.image_lines.len(), 1);
        let placement = &rendered.image_lines[0];
        assert!(placement.end_line - placement.start_line >= 2);
        assert!(placement.end_line <= rendered.lines.len());

        let off = transcript_lines_with_options(
            &projection,
            None,
            false,
            true,
            80,
            "you",
            &Theme::plain(),
            dir.path(),
            crate::terminal_image::ImageProtocol::Off,
        );
        assert!(off.image_lines.is_empty());
        let text = plain_transcript_lines(&off.lines).join("\n");
        assert!(
            text.contains("图片"),
            "fallback should mention image: {text}"
        );
    }

    #[test]
    fn local_markdown_images_and_tool_attachments_are_rendered() {
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = Vec::new();
        image::DynamicImage::new_rgba8(32, 32)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        std::fs::write(dir.path().join("shot.png"), &bytes).unwrap();

        let mut projection = SessionProjection::new();
        projection.transcript.push(TranscriptItem::Assistant {
            text: "结果如下\n\n![截图](shot.png)".to_owned(),
            event_id: blora_types::EventId::generate(),
        });
        projection.transcript.push(TranscriptItem::Tool {
            name: "view_image".to_owned(),
            status: "completed".to_owned(),
            event_id: blora_types::EventId::generate(),
            arguments: Some(r#"{"path":"shot.png"}"#.to_owned()),
            output: Some("image shot.png".to_owned()),
            call_id: Some("call-1".to_owned()),
            attachments: vec![blora_content::AttachmentRef {
                id: "att_shot".to_owned(),
                kind: "image".to_owned(),
                mime: "image/png".to_owned(),
                name: Some("shot.png".to_owned()),
                path: "shot.png".to_owned(),
                sha256: "hash".to_owned(),
                bytes: bytes.len() as u64,
                width: Some(32),
                height: Some(32),
            }],
        });
        let rendered = transcript_lines_with_options(
            &projection,
            None,
            false,
            true,
            80,
            "you",
            &Theme::plain(),
            dir.path(),
            crate::terminal_image::ImageProtocol::Kitty,
        );
        assert_eq!(
            rendered.image_lines.len(),
            2,
            "assistant markdown image and tool image"
        );
        assert!(rendered.lines.iter().any(|line| {
            line.spans
                .iter()
                .any(|span| span.content.contains("\u{10eeee}"))
        }));
    }

    fn plain_text(lines: &[ratatui::text::Line<'static>]) -> String {
        lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn transcript_unit_cache_reuses_unchanged_items_and_matches_full_render() {
        use blora_session::{SessionProjection, TranscriptItem};
        use std::path::Path;
        let mut projection = SessionProjection::new();
        for index in 0..6 {
            projection.transcript.push(TranscriptItem::User {
                text: format!("question {index}"),
                attachments: Vec::new(),
                event_id: blora_types::EventId::generate(),
                origin: blora_session::UserInputOrigin::User,
            });
            projection.transcript.push(TranscriptItem::Assistant {
                text: format!("answer {index} with **bold** and `code`"),
                event_id: blora_types::EventId::generate(),
            });
        }
        let theme = Theme::current();
        let width = 72;
        let mut cache = TranscriptCache::default();
        cache.ensure_with_workspace(
            &projection,
            Path::new("."),
            "ses",
            None,
            false,
            true,
            width,
            "you",
            &theme,
        );
        let expected = plain_text(
            &super::transcript_lines_with_options(
                &projection,
                None,
                false,
                true,
                width,
                "you",
                &theme,
                Path::new("."),
                crate::terminal_image::ImageProtocol::Off,
            )
            .lines,
        );
        assert_eq!(plain_text(&cache.lines), expected);
        let (hits_before, misses_before, clears_before) = cache.unit_cache_stats();
        assert_eq!(hits_before, 0);
        assert!(misses_before > 0);
        assert_eq!(clears_before, 1);

        projection.transcript.push(TranscriptItem::Assistant {
            text: "fresh appended answer".to_owned(),
            event_id: blora_types::EventId::generate(),
        });
        cache.ensure_with_workspace(
            &projection,
            Path::new("."),
            "ses",
            None,
            false,
            true,
            width,
            "you",
            &theme,
        );
        let expected = plain_text(
            &super::transcript_lines_with_options(
                &projection,
                None,
                false,
                true,
                width,
                "you",
                &theme,
                Path::new("."),
                crate::terminal_image::ImageProtocol::Off,
            )
            .lines,
        );
        assert_eq!(plain_text(&cache.lines), expected);
        let (hits_after, misses_after, clears_after) = cache.unit_cache_stats();
        assert!(hits_after > hits_before, "unchanged items must be reused");
        assert!(misses_after - misses_before <= 2, "only new units render");
        assert_eq!(clears_after, clears_before);

        // In-place edits to an earlier item must invalidate that unit when the
        // projection advances (sequence change bypasses the outer cache).
        if let Some(TranscriptItem::Assistant { text, .. }) = projection.transcript.get_mut(3) {
            *text = "edited earlier answer".to_owned();
        }
        projection.last_sequence += 1;
        cache.ensure_with_workspace(
            &projection,
            Path::new("."),
            "ses",
            None,
            false,
            true,
            width,
            "you",
            &theme,
        );
        let expected = plain_text(
            &super::transcript_lines_with_options(
                &projection,
                None,
                false,
                true,
                width,
                "you",
                &theme,
                Path::new("."),
                crate::terminal_image::ImageProtocol::Off,
            )
            .lines,
        );
        assert_eq!(plain_text(&cache.lines), expected);
        assert!(plain_text(&cache.lines).contains("edited earlier answer"));

        // Width changes clear the unit cache and still match a full render.
        cache.ensure_with_workspace(
            &projection,
            Path::new("."),
            "ses",
            None,
            false,
            true,
            width + 13,
            "you",
            &theme,
        );
        let expected = plain_text(
            &super::transcript_lines_with_options(
                &projection,
                None,
                false,
                true,
                width + 13,
                "you",
                &theme,
                Path::new("."),
                crate::terminal_image::ImageProtocol::Off,
            )
            .lines,
        );
        assert_eq!(plain_text(&cache.lines), expected);
        assert!(cache.unit_cache_stats().2 > clears_after);
    }

    #[test]
    fn transcript_unit_cache_matches_full_render_for_activity_groups_and_search() {
        use blora_session::{SessionProjection, TranscriptItem};
        use std::path::Path;
        let mut projection = SessionProjection::new();
        projection.transcript.push(TranscriptItem::User {
            text: "run the tests".to_owned(),
            attachments: Vec::new(),
            event_id: blora_types::EventId::generate(),
            origin: blora_session::UserInputOrigin::User,
        });
        projection.transcript.push(TranscriptItem::Reasoning {
            text: "checking the test suite".to_owned(),
            event_id: blora_types::EventId::generate(),
        });
        for index in 0..2 {
            projection.transcript.push(TranscriptItem::Tool {
                name: "shell".to_owned(),
                status: "completed".to_owned(),
                event_id: blora_types::EventId::generate(),
                arguments: Some(format!("{{\"command\":\"cargo test {index}\"}}")),
                output: Some(format!("ok {index}")),
                call_id: Some(format!("call-{index}")),
                attachments: Vec::new(),
            });
        }
        projection.transcript.push(TranscriptItem::Assistant {
            text: "Tests answer is ready".to_owned(),
            event_id: blora_types::EventId::generate(),
        });
        projection.transcript.push(TranscriptItem::System {
            summary: "run failed: boom".to_owned(),
            event_id: blora_types::EventId::generate(),
        });
        let theme = Theme::current();
        let mut cache = TranscriptCache::default();
        let compare = |cache: &TranscriptCache,
                       projection: &SessionProjection,
                       search: Option<&str>,
                       hide_tools: bool,
                       width: usize| {
            let fresh = super::transcript_lines_with_options(
                projection,
                search,
                hide_tools,
                true,
                width,
                "you",
                &theme,
                Path::new("."),
                crate::terminal_image::ImageProtocol::Off,
            );
            assert_eq!(plain_text(&cache.lines), plain_text(&fresh.lines));
            assert_eq!(cache.marks.len(), fresh.marks.len());
            for (cached, expected) in cache.marks.iter().zip(&fresh.marks) {
                assert_eq!(cached.line, expected.line);
                assert_eq!(cached.column, expected.column);
                assert_eq!(cached.width, expected.width);
                assert_eq!(cached.indices, expected.indices);
            }
            assert_eq!(cache.assistant_blocks.len(), fresh.assistant_blocks.len());
            for (cached, expected) in cache.assistant_blocks.iter().zip(&fresh.assistant_blocks) {
                assert_eq!(cached.start_line, expected.start_line);
                assert_eq!(cached.body_start_line, expected.body_start_line);
                assert_eq!(cached.end_line, expected.end_line);
                assert_eq!(cached.key, expected.key);
            }
        };
        cache.ensure_with_workspace(
            &projection,
            Path::new("."),
            "ses",
            None,
            false,
            true,
            80,
            "you",
            &theme,
        );
        compare(&cache, &projection, None, false, 80);

        // Appending another tool joins the trailing activity group; the cached
        // group must be invalidated and re-rendered as one combined unit.
        projection.transcript.insert(
            4,
            TranscriptItem::Tool {
                name: "shell".to_owned(),
                status: "completed".to_owned(),
                event_id: blora_types::EventId::generate(),
                arguments: Some("{\"command\":\"cargo clippy\"}".to_owned()),
                output: Some("ok clippy".to_owned()),
                call_id: Some("call-2".to_owned()),
                attachments: Vec::new(),
            },
        );
        projection.last_sequence += 1;
        cache.ensure_with_workspace(
            &projection,
            Path::new("."),
            "ses",
            None,
            false,
            true,
            80,
            "you",
            &theme,
        );
        compare(&cache, &projection, None, false, 80);

        // Search and hide_tools settings each invalidate the cached units.
        cache.ensure_with_workspace(
            &projection,
            Path::new("."),
            "ses",
            Some("answer"),
            false,
            true,
            80,
            "you",
            &theme,
        );
        compare(&cache, &projection, Some("answer"), false, 80);
        cache.ensure_with_workspace(
            &projection,
            Path::new("."),
            "ses",
            None,
            true,
            true,
            80,
            "you",
            &theme,
        );
        compare(&cache, &projection, None, true, 80);
    }

    #[test]
    fn live_tail_incremental_grapheme_count_matches_full_segmentation() {
        use blora_events::{EventEnvelope, KnownPayload, NewEvent};
        use blora_session::SessionProjection;
        use std::path::Path;
        use unicode_segmentation::UnicodeSegmentation;

        let session_id = blora_types::SessionId::generate();
        let run_id = blora_types::RunId::generate();
        let mut projection = SessionProjection::new();
        let created = EventEnvelope::stamped(
            NewEvent::new(
                session_id.clone(),
                KnownPayload::SessionCreated(blora_events::SessionCreated {
                    title: None,
                    workspace_path: "/tmp".to_owned(),
                    mode: blora_types::Mode::Code,
                    parent_session_id: None,
                }),
            ),
            1,
        )
        .unwrap();
        projection.apply(&created).unwrap();
        let mut run = EventEnvelope::stamped(
            NewEvent::new(
                session_id.clone(),
                KnownPayload::RunCreated(blora_events::RunCreated {
                    mode: blora_types::Mode::Code,
                    model: Some("m".to_owned()),
                    permission_mode: None,
                }),
            ),
            2,
        )
        .unwrap();
        run.run_id = Some(run_id.clone());
        projection.apply(&run).unwrap();

        let theme = Theme::current();
        let mut cache = TranscriptCache::default();
        let mut sequence = 2u64;
        let mut live = String::new();
        let deltas = [
            "a",
            "\u{301}",
            "bc",
            "👩",
            "\u{200d}",
            "👩",
            "\u{200d}💻",
            " \u{4e2d}\u{6587}",
            "\nnext line",
        ];
        for delta in deltas {
            live.push_str(delta);
            sequence += 1;
            let mut event = EventEnvelope::stamped(
                NewEvent::new(
                    session_id.clone(),
                    KnownPayload::AssistantDelta(blora_events::AssistantDelta {
                        text: delta.to_owned(),
                    }),
                ),
                sequence,
            )
            .unwrap();
            event.run_id = Some(run_id.clone());
            projection.apply(&event).unwrap();
            cache.ensure_with_workspace(
                &projection,
                Path::new("."),
                session_id.as_str(),
                None,
                false,
                true,
                60,
                "you",
                &theme,
            );
            let expected = live.graphemes(true).count();
            assert_eq!(
                cache.live_grapheme_count, expected,
                "live text {live:?} must report the exact grapheme count"
            );
            let block = cache.assistant_blocks.last().expect("live assistant block");
            assert_eq!(block.grapheme_count, expected);
        }
    }

    #[test]
    fn transcript_cache_tracks_image_placements_and_pending_transmits() {
        let _lock = crate::video::test_tool_lock();
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = Vec::new();
        image::DynamicImage::new_rgba8(64, 32)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        let relative = "img.png";
        std::fs::write(dir.path().join(relative), &bytes).unwrap();

        let mut projection = SessionProjection::new();
        projection.transcript.push(TranscriptItem::Tool {
            name: "view_image".to_owned(),
            status: "completed".to_owned(),
            event_id: blora_types::EventId::generate(),
            arguments: None,
            output: Some("ok".to_owned()),
            call_id: None,
            attachments: vec![blora_content::AttachmentRef {
                id: "att_1".to_owned(),
                kind: "image".to_owned(),
                mime: "image/png".to_owned(),
                name: None,
                path: relative.to_owned(),
                sha256: "h".to_owned(),
                bytes: bytes.len() as u64,
                width: Some(64),
                height: Some(32),
            }],
        });
        // Force a single ensure with kitty protocol through workspace helper.
        let mut cache = TranscriptCache::default();
        crate::settings::IMAGE_PROTOCOL_MODE.store(1, std::sync::atomic::Ordering::Relaxed);
        cache.ensure_with_workspace(
            &projection,
            dir.path(),
            "ses-img",
            None,
            false,
            true,
            80,
            "you",
            &Theme::plain(),
        );
        assert!(!cache.image_lines.is_empty());
        let first = cache.prepare_visible_transmits(24, 0);
        assert!(!first.is_empty());
        let second = cache.prepare_visible_transmits(24, 0);
        assert!(
            second.is_empty(),
            "already-transmitted image ids must not re-send APC"
        );
        crate::settings::IMAGE_PROTOCOL_MODE.store(0, std::sync::atomic::Ordering::Relaxed);
    }

    #[test]
    fn image_layout_is_stable_across_widths_and_protocol_switches() {
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = Vec::new();
        image::DynamicImage::new_rgba8(1000, 500)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        std::fs::write(dir.path().join("wide.png"), &bytes).unwrap();

        let mut projection = SessionProjection::new();
        projection.transcript.push(TranscriptItem::Tool {
            name: "view_image".to_owned(),
            status: "completed".to_owned(),
            event_id: blora_types::EventId::generate(),
            arguments: None,
            output: Some("ok".to_owned()),
            call_id: None,
            attachments: vec![blora_content::AttachmentRef {
                id: "att_wide".to_owned(),
                kind: "image".to_owned(),
                mime: "image/png".to_owned(),
                name: Some("wide.png".to_owned()),
                path: "wide.png".to_owned(),
                sha256: "h".to_owned(),
                bytes: bytes.len() as u64,
                width: Some(1000),
                height: Some(500),
            }],
        });
        let mut prev_width = 0;
        for width in [24, 48, 120] {
            let rendered = transcript_lines_with_options(
                &projection,
                None,
                false,
                true,
                width,
                "you",
                &Theme::plain(),
                dir.path(),
                crate::terminal_image::ImageProtocol::Unicode,
            );
            assert_eq!(rendered.image_lines.len(), 1);
            for line in &rendered.lines {
                assert!(
                    line.width() <= width.max(8),
                    "line width {} exceeds {width}",
                    line.width()
                );
            }
            if prev_width > 0 {
                let prev = transcript_lines_with_options(
                    &projection,
                    None,
                    false,
                    true,
                    prev_width,
                    "you",
                    &Theme::plain(),
                    dir.path(),
                    crate::terminal_image::ImageProtocol::Unicode,
                );
                assert_ne!(
                    prev.image_lines[0].image.cols,
                    rendered.image_lines[0].image.cols
                );
            }
            prev_width = width;
        }
    }

    #[cfg(unix)]
    fn fake_script(dir: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&path, permissions).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn video_attachments_and_markdown_render_posters_and_fallbacks() {
        let _lock = crate::video::test_tool_lock();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("clip.mp4"), b"fake video").unwrap();
        let probe = fake_script(
            dir.path(),
            "ffprobe",
            r#"printf '%s' '{"streams":[{"width":1280,"height":720,"duration":"12.5","r_frame_rate":"30/1"}]}'"#,
        );
        let mut png = Vec::new();
        image::DynamicImage::new_rgba8(160, 90)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let poster = dir.path().join("poster.png");
        std::fs::write(&poster, &png).unwrap();
        let ffmpeg = fake_script(dir.path(), "ffmpeg", &format!("cat '{}'", poster.display()));
        crate::video::set_test_tools(
            Some(ffmpeg.to_string_lossy().into_owned()),
            Some(probe.to_string_lossy().into_owned()),
        );

        let mut projection = SessionProjection::new();
        projection.transcript.push(TranscriptItem::User {
            text: "看看视频".to_owned(),
            attachments: vec![blora_content::AttachmentRef {
                id: "att_video".to_owned(),
                kind: "file".to_owned(),
                mime: "video/mp4".to_owned(),
                name: Some("clip.mp4".to_owned()),
                path: "clip.mp4".to_owned(),
                sha256: "hash".to_owned(),
                bytes: 10,
                width: None,
                height: None,
            }],
            event_id: blora_types::EventId::generate(),
            origin: blora_session::UserInputOrigin::User,
        });
        projection.transcript.push(TranscriptItem::Assistant {
            text: "回放：[演示](clip.mp4)".to_owned(),
            event_id: blora_types::EventId::generate(),
        });
        projection.transcript.push(TranscriptItem::Tool {
            name: "generate_video".to_owned(),
            status: "completed".to_owned(),
            event_id: blora_types::EventId::generate(),
            arguments: Some(r#"{"prompt":"demo"}"#.to_owned()),
            output: Some("video saved to clip.mp4".to_owned()),
            call_id: Some("call-video".to_owned()),
            attachments: vec![blora_content::AttachmentRef {
                id: "att_generated".to_owned(),
                kind: "file".to_owned(),
                mime: "video/mp4".to_owned(),
                name: Some("video.mp4".to_owned()),
                path: "clip.mp4".to_owned(),
                sha256: "hash2".to_owned(),
                bytes: 10,
                width: None,
                height: None,
            }],
        });

        let rendered = transcript_lines_with_options(
            &projection,
            None,
            false,
            true,
            80,
            "you",
            &Theme::plain(),
            dir.path(),
            crate::terminal_image::ImageProtocol::Unicode,
        );
        assert_eq!(rendered.image_lines.len(), 3);
        for placement in &rendered.image_lines {
            assert_eq!(placement.target.kind, crate::view::ImageKind::Video);
            assert!(placement.hit_width.is_some());
            assert!(placement.end_line - placement.start_line >= 2);
        }
        let text = plain_transcript_lines(&rendered.lines).join("\n");
        assert!(text.contains("▶ clip.mp4 · 0:12 · 1280x720"), "{text}");
        assert!(text.contains("▶ 演示 · 0:12 · 1280x720"), "{text}");
        assert!(text.contains("▶ video.mp4 · 0:12 · 1280x720"), "{text}");

        let off = transcript_lines_with_options(
            &projection,
            None,
            false,
            true,
            80,
            "you",
            &Theme::plain(),
            dir.path(),
            crate::terminal_image::ImageProtocol::Off,
        );
        assert!(off.image_lines.is_empty());
        let off_text = plain_transcript_lines(&off.lines).join("\n");
        assert!(
            off_text.contains("[视频: clip.mp4 · 0:12 · 1280x720]"),
            "{off_text}"
        );

        crate::settings::INLINE_VIDEO_MODE.store(3, std::sync::atomic::Ordering::Relaxed);
        let disabled = transcript_lines_with_options(
            &projection,
            None,
            false,
            true,
            80,
            "you",
            &Theme::plain(),
            dir.path(),
            crate::terminal_image::ImageProtocol::Unicode,
        );
        crate::settings::INLINE_VIDEO_MODE.store(0, std::sync::atomic::Ordering::Relaxed);
        assert!(disabled.image_lines.is_empty());
        let disabled_text = plain_transcript_lines(&disabled.lines).join("\n");
        assert!(
            disabled_text.contains("[视频: clip.mp4 · 0:12 · 1280x720]"),
            "{disabled_text}"
        );

        crate::video::clear_test_tools();
    }

    #[test]
    fn gif_frame_replacement_updates_cached_unicode_lines() {
        let _lock = crate::video::test_tool_lock();
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new_with_speed(
                std::io::Cursor::new(&mut bytes),
                10,
            );
            let frame1 = image::Frame::from_parts(
                image::RgbaImage::from_pixel(16, 16, image::Rgba([255, 0, 0, 255])),
                0,
                0,
                image::Delay::from_numer_denom_ms(100, 1),
            );
            let frame2 = image::Frame::from_parts(
                image::RgbaImage::from_pixel(16, 16, image::Rgba([0, 255, 0, 255])),
                0,
                0,
                image::Delay::from_numer_denom_ms(100, 1),
            );
            encoder.encode_frames([frame1, frame2]).unwrap();
        }
        let path = dir.path().join("anim.gif");
        std::fs::write(&path, &bytes).unwrap();
        let mut projection = SessionProjection::new();
        projection.transcript.push(TranscriptItem::Assistant {
            text: "![动图](anim.gif)".to_owned(),
            event_id: blora_types::EventId::generate(),
        });
        crate::settings::IMAGE_PROTOCOL_MODE.store(2, std::sync::atomic::Ordering::Relaxed);
        let mut cache = TranscriptCache::default();
        cache.ensure_with_workspace(
            &projection,
            dir.path(),
            "ses-gif",
            None,
            false,
            true,
            80,
            "you",
            &Theme::plain(),
        );
        crate::settings::IMAGE_PROTOCOL_MODE.store(0, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(cache.image_lines.len(), 1);
        let poster = cache.image_placement_for_path(&path).unwrap().image;
        let visible = cache.visible_image_targets(24, 0);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].0.kind, crate::view::ImageKind::Image);

        let mut playback = crate::video::GifPlayback::load(
            &path,
            poster.cols,
            poster.rows,
            poster.image_id,
            crate::terminal_image::ImageProtocol::Unicode,
        )
        .unwrap();
        assert_eq!(playback.frame_count(), 2);
        let frame = playback
            .poll(std::time::Instant::now() + std::time::Duration::from_millis(150))
            .unwrap();
        assert_ne!(frame.cells, poster.cells);
        let expected_cells = frame.cells.clone();
        cache.replace_image_frame(&path, frame, true);
        let updated = cache.image_placement_for_path(&path).unwrap().image;
        assert_eq!(updated.image_id, poster.image_id);
        assert_eq!(updated.cells, expected_cells);
        assert_eq!(cache.visible_image_targets(24, 0)[0].1.cells, updated.cells);
    }

    #[cfg(unix)]
    #[test]
    fn imagine_video_attachments_render_poster_and_caption() {
        let _lock = crate::video::test_tool_lock();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("clip.mp4"), b"fake video").unwrap();
        let probe = fake_script(
            dir.path(),
            "ffprobe",
            r#"printf '%s' '{"streams":[{"width":320,"height":180,"duration":"3.0","r_frame_rate":"10/1"}]}'"#,
        );
        let mut png = Vec::new();
        image::DynamicImage::new_rgba8(160, 90)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let poster = dir.path().join("poster.png");
        std::fs::write(&poster, &png).unwrap();
        let ffmpeg = fake_script(dir.path(), "ffmpeg", &format!("cat '{}'", poster.display()));
        crate::video::set_test_tools(
            Some(ffmpeg.to_string_lossy().into_owned()),
            Some(probe.to_string_lossy().into_owned()),
        );

        let mut projection = SessionProjection::new();
        projection.session = Some(blora_session::SessionRecord {
            id: blora_types::SessionId::generate(),
            title: None,
            workspace_path: dir.path().display().to_string(),
            mode: blora_types::Mode::Imagine,
            status: blora_types::SessionStatus::Active,
            parent_session_id: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        });
        projection.transcript.push(TranscriptItem::User {
            text: "一段海浪视频".to_owned(),
            event_id: blora_types::EventId::generate(),
            origin: blora_session::UserInputOrigin::User,
            attachments: Vec::new(),
        });
        projection.transcript.push(TranscriptItem::Tool {
            name: "generate_video".to_owned(),
            status: "completed".to_owned(),
            event_id: blora_types::EventId::generate(),
            arguments: None,
            output: Some("video saved to clip.mp4".to_owned()),
            call_id: None,
            attachments: vec![blora_content::AttachmentRef {
                id: "att_v".to_owned(),
                kind: "video".to_owned(),
                mime: "video/mp4".to_owned(),
                name: Some("clip.mp4".to_owned()),
                path: "clip.mp4".to_owned(),
                sha256: "hash".to_owned(),
                bytes: 10,
                width: None,
                height: None,
            }],
        });
        let rendered = transcript_lines_with_options(
            &projection,
            None,
            false,
            true,
            80,
            "you",
            &Theme::plain(),
            dir.path(),
            crate::terminal_image::ImageProtocol::Unicode,
        );
        assert_eq!(rendered.image_lines.len(), 1);
        assert_eq!(
            rendered.image_lines[0].target.kind,
            crate::view::ImageKind::Video
        );
        let text = plain_transcript_lines(&rendered.lines).join("\n");
        assert!(text.contains("一段海浪视频"), "{text}");
        assert!(text.contains("▶ clip.mp4 · 0:03 · 320x180"), "{text}");
        crate::video::clear_test_tools();
    }

    #[test]
    fn video_without_ffmpeg_falls_back_to_text() {
        let _lock = crate::video::test_tool_lock();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("missing.mp4"), b"fake video").unwrap();
        crate::video::set_test_tools(
            Some("/nonexistent/ffmpeg".to_owned()),
            Some("/nonexistent/ffprobe".to_owned()),
        );
        let mut projection = SessionProjection::new();
        projection.transcript.push(TranscriptItem::Assistant {
            text: "视频：[片段](missing.mp4)".to_owned(),
            event_id: blora_types::EventId::generate(),
        });
        let rendered = transcript_lines_with_options(
            &projection,
            None,
            false,
            true,
            80,
            "you",
            &Theme::plain(),
            dir.path(),
            crate::terminal_image::ImageProtocol::Unicode,
        );
        assert!(rendered.image_lines.is_empty());
        let text = plain_transcript_lines(&rendered.lines).join("\n");
        assert!(text.contains("[视频: 片段]"), "{text}");
        crate::video::clear_test_tools();
    }

    #[test]
    fn group_session_renders_full_persisted_messages_and_hides_wake_noise() {
        let sid = blora_types::SessionId::generate();
        let mut projection = blora_session::SessionProjection::default();
        projection.session = Some(blora_session::SessionRecord {
            id: sid.clone(),
            title: Some("QQ群 · 测试群".to_owned()),
            workspace_path: "/tmp".to_owned(),
            mode: blora_types::Mode::Group,
            status: blora_types::SessionStatus::Active,
            parent_session_id: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        });

        // User prompt from a proactive wake: must NOT show as a wake prompt bubble.
        let wake_meta = blora_types::im_sender::ImSenderMeta {
            name: "群聊主动唤醒".to_owned(),
            id: "system".to_owned(),
            platform: "qq".to_owned(),
            chat_type: "group".to_owned(),
            guide: None,
            dm_authorized: false,
            is_owner: false,
            sender_role: None,
            chat_name: None,
            chat_member_count: None,
        };
        let timeline_block = "<group-timeline>\n[2027-01-01 14:49:03] 小明 (openid: u1, role: member): 第一句话 [message_id: m1]\n</group-timeline>\n\n";
        projection.transcript.push(TranscriptItem::User {
            text: format!(
                "{timeline_block}{}",
                blora_types::im_sender::encode_prompt(
                    &wake_meta,
                    "请根据 <group-timeline> 判断是否需要在群里发言或回应；不需要时只输出 [SILENT]。",
                )
            ),
            attachments: Vec::new(),
            event_id: blora_types::EventId::generate(),
            origin: blora_session::UserInputOrigin::User,
        });
        // Silent model turn + a tool call + a real bot reply.
        projection.transcript.push(TranscriptItem::Reasoning {
            text: "nobody asked me".to_owned(),
            event_id: blora_types::EventId::generate(),
        });
        projection.transcript.push(TranscriptItem::Assistant {
            text: "[SILENT]".to_owned(),
            event_id: blora_types::EventId::generate(),
        });
        projection.transcript.push(TranscriptItem::Tool {
            name: "im_send".to_owned(),
            status: "completed".to_owned(),
            event_id: blora_types::EventId::generate(),
            arguments: Some("{}".to_owned()),
            output: None,
            call_id: Some("call-1".to_owned()),
            attachments: Vec::new(),
        });
        projection.transcript.push(TranscriptItem::Assistant {
            text: "主动回了一句话".to_owned(),
            event_id: blora_types::EventId::generate(),
        });
        let tool_idx_in_raw = projection
            .transcript
            .iter()
            .position(|i| matches!(i, TranscriptItem::Tool { .. }))
            .unwrap();

        let now = chrono::Utc::now();
        let record =
            |id: &str, sender_id: &str, name: &str, content: &str, offset: i64, bot: bool| {
                let ts = now + chrono::Duration::seconds(offset);
                blora_storage::GroupMessageRecord {
                    seq: offset,
                    id: id.to_owned(),
                    channel_id: "qq-main".to_owned(),
                    group_id: "G1".to_owned(),
                    message_id: id.to_owned(),
                    timestamp: ts,
                    sender_id: sender_id.to_owned(),
                    sender_name: Some(name.to_owned()),
                    sender_role: if bot { Some("bot".to_owned()) } else { None },
                    content: content.to_owned(),
                    mentions: Vec::new(),
                    reply_to_message_id: None,
                    attachments: "[]".to_owned(),
                    mentioned_bot: false,
                    consumed_at: Some(ts),
                    created_at: ts,
                    recalled_at: None,
                }
            };
        let records = vec![
            record("gm-1", "u1", "小明", "第一句话", -10, false),
            record("gm-2", "bot", "Blora", "主动回了一句话", -5, true),
            // Message that arrived while model did NOT reply (silent) must still be visible.
            record("gm-3", "u2", "小红", "沉默期间的新消息", 0, false),
        ];

        let mut cache = TranscriptCache::default();
        cache.set_group_timeline(records);
        cache.ensure_with_workspace(
            &projection,
            std::path::Path::new("."),
            &sid.to_string(),
            None,
            false,
            true,
            100,
            "you",
            &Theme::plain(),
        );
        let text = plain_transcript_lines(&cache.lines).join("\n");
        assert!(text.contains("小明"), "{text}");
        assert!(text.contains("第一句话"), "{text}");
        assert!(text.contains("小红"), "{text}");
        assert!(text.contains("沉默期间的新消息"), "{text}");
        // Bot reply rendered once (from persisted record, not duplicated by assistant turn).
        assert_eq!(text.matches("主动回了一句话").count(), 1, "{text}");
        // Noise hidden.
        assert!(!text.contains("群聊主动唤醒"), "{text}");
        assert!(!text.contains("请根据 <group-timeline>"), "{text}");
        assert!(!text.contains("[SILENT]"), "{text}");
        assert!(!text.contains("<group-timeline>"), "{text}");

        // Tool summary mark points back to the ORIGINAL projection transcript index.
        assert!(!cache.marks.is_empty());
        assert!(
            cache
                .marks
                .iter()
                .any(|m| m.indices.contains(&tool_idx_in_raw)),
            "expected mark to reference original tool index {tool_idx_in_raw}: {:?}",
            cache.marks
        );
    }
}
