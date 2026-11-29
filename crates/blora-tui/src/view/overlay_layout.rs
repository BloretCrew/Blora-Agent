// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Overlay precedence and vertical space allocation for the main frame.

use super::slash;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct OverlayVisibility {
    pub show_slash: bool,
    pub show_notice: bool,
    pub show_paste: bool,
}

impl OverlayVisibility {
    pub fn new(
        input: &str,
        mention_height: u16,
        notice: Option<&str>,
        paste: Option<&str>,
    ) -> Self {
        let show_slash = slash::is_open(input);
        Self {
            show_slash,
            show_notice: !show_slash && mention_height == 0 && notice.is_some(),
            show_paste: !show_slash && mention_height == 0 && paste.is_some(),
        }
    }
}

pub(super) fn allocated_height(
    requested: u16,
    minimum: u16,
    area_height: u16,
    chrome_height: u16,
    keep_approval: bool,
    compact: bool,
    tiny: bool,
    show_notice: bool,
) -> u16 {
    if tiny {
        if show_notice {
            requested.min(area_height.saturating_sub(5)).max(minimum)
        } else {
            minimum.min(1)
        }
    } else {
        requested
            .min(area_height.saturating_sub(
                chrome_height + u16::from(keep_approval) + if compact { 3 } else { 4 },
            ))
            .max(minimum)
    }
}

#[cfg(test)]
mod tests {
    use super::allocated_height;

    #[test]
    fn overlay_height_respects_tiny_notice_and_chrome_limits() {
        assert_eq!(allocated_height(8, 2, 10, 2, false, true, true, true), 5);
        assert_eq!(allocated_height(8, 1, 10, 2, false, true, true, false), 1);
        assert_eq!(allocated_height(8, 1, 20, 6, true, false, false, false), 8);
        assert_eq!(allocated_height(8, 1, 10, 6, true, false, false, false), 1);
    }
}
