// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Shared media classification for workspace previews.

use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MediaKind {
    Image,
    Video,
    Audio,
}

const IMAGE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "tif", "tiff", "avif", "qoi",
];
const AUDIO_EXTENSIONS: &[&str] = &[
    "mp3", "wav", "flac", "aac", "m4a", "ogg", "oga", "opus", "wma", "aiff", "aif",
];

pub(crate) fn media_kind_for_path(path: &Path) -> Option<MediaKind> {
    if crate::video::is_video_path(path) {
        return Some(MediaKind::Video);
    }
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    if IMAGE_EXTENSIONS.contains(&extension.as_str()) {
        return Some(MediaKind::Image);
    }
    if AUDIO_EXTENSIONS.contains(&extension.as_str()) {
        return Some(MediaKind::Audio);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_image_video_and_audio_extensions() {
        assert_eq!(
            media_kind_for_path(Path::new("photo.PNG")),
            Some(MediaKind::Image)
        );
        assert_eq!(
            media_kind_for_path(Path::new("clip.mp4")),
            Some(MediaKind::Video)
        );
        assert_eq!(
            media_kind_for_path(Path::new("song.mp3")),
            Some(MediaKind::Audio)
        );
        assert_eq!(media_kind_for_path(Path::new("notes.txt")), None);
    }
}
