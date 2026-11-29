// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors

//! Git workspace status parsing and presentation data.

use super::*;

pub(super) fn git_status_from_indicator(info: blora_runtime::GitIndicator) -> view::GitStatusInfo {
    view::GitStatusInfo {
        branch: info.branch,
        added: info.added,
        removed: info.removed,
        ahead: info.ahead,
        behind: info.behind,
        stashes: info.stashes,
        clean: info.clean,
        raw: String::new(),
        files: None,
        diff: String::new(),
        log: String::new(),
    }
}

pub(super) fn parse_git_status(info: &blora_runtime::WorkspaceInfo) -> view::GitStatusInfo {
    let mut branch = info.git_branch.trim().to_owned();
    if branch.is_empty() {
        branch = info
            .git_status
            .lines()
            .next()
            .unwrap_or("未检测到 Git")
            .to_owned();
    }
    let mut added = 0usize;
    let mut removed = 0usize;
    for line in info.git_numstat.lines() {
        let mut columns = line.split('\t');
        let (Some(additions), Some(deletions), Some(_path)) =
            (columns.next(), columns.next(), columns.next())
        else {
            continue;
        };
        added += additions.parse::<usize>().unwrap_or(0);
        removed += deletions.parse::<usize>().unwrap_or(0);
    }
    let (ahead, behind) = git_branch_counts(&info.git_branch_counts);
    let stashes = info
        .git_stashes
        .lines()
        .filter(|line| line.starts_with("stash@{"))
        .count();
    let clean = info
        .git_status
        .lines()
        .next()
        .is_some_and(|line| line.starts_with("## "))
        && info.git_status.lines().skip(1).all(str::is_empty);
    view::GitStatusInfo {
        branch,
        added,
        removed,
        ahead,
        behind,
        stashes,
        clean,
        raw: info.git_status.clone(),
        files: None,
        diff: info.git_diff.clone(),
        log: info.git_log.clone(),
    }
}

pub(super) fn git_branch_counts(status: &str) -> (usize, usize) {
    status
        .lines()
        .find_map(|line| {
            let counts = line.strip_prefix("# branch.ab ")?;
            let mut parts = counts.split_whitespace();
            let ahead = parts.next()?.strip_prefix('+')?.parse().ok()?;
            let behind = parts.next()?.strip_prefix('-')?.parse().ok()?;
            Some((ahead, behind))
        })
        .unwrap_or((0, 0))
}

#[cfg(test)]
mod tool_summary_click_tests {
    use super::*;

    #[test]
    fn summary_double_click_does_not_cross_session_owners() {
        let mut click = ToolSummaryClick::default();
        let now = Instant::now();
        let main = view::Hit::ToolSummary(vec![0]);
        let side = view::Hit::SideToolSummary(blora_types::SessionId::generate(), vec![0]);
        assert!(!click.register(Some(&main), now));
        assert!(!click.register(Some(&side), now));
        assert!(click.register(Some(&side), now));
    }

    #[test]
    fn opens_only_after_two_clicks_on_the_same_summary() {
        let mut click = ToolSummaryClick::default();
        let now = Instant::now();
        let first = view::Hit::ToolSummary(vec![2, 3]);
        let other = view::Hit::ToolSummary(vec![4]);
        assert!(!click.register(Some(&first), now));
        assert!(!click.register(Some(&other), now + Duration::from_millis(100)));
        assert!(!click.register(Some(&first), now + Duration::from_millis(200)));
        assert!(click.register(Some(&first), now + Duration::from_millis(300)));
        assert!(!click.register(Some(&first), now + Duration::from_millis(350)));
    }

    #[test]
    fn ignores_expired_or_interrupted_clicks() {
        let mut click = ToolSummaryClick::default();
        let now = Instant::now();
        let summary = view::Hit::ToolSummary(vec![1]);
        assert!(!click.register(Some(&summary), now));
        assert!(!click.register(
            Some(&summary),
            now + TOOL_SUMMARY_DOUBLE_CLICK + Duration::from_millis(1)
        ));
        assert!(!click.register(
            None,
            now + TOOL_SUMMARY_DOUBLE_CLICK + Duration::from_millis(2)
        ));
        assert!(!click.register(
            Some(&summary),
            now + TOOL_SUMMARY_DOUBLE_CLICK + Duration::from_millis(3)
        ));
        assert!(click.register(
            Some(&summary),
            now + TOOL_SUMMARY_DOUBLE_CLICK + Duration::from_millis(4)
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_clean_tracking_and_stash_counts() {
        let info = blora_runtime::WorkspaceInfo {
            git_status: "## main...origin/main [领先 5，落后 2]".into(),
            git_branch_counts: "# branch.head main\n# branch.ab +5 -2".into(),
            git_stashes: "stash@{0}\nstash@{1}".into(),
            ..Default::default()
        };
        let status = parse_git_status(&info);
        assert!(status.clean);
        assert_eq!((status.ahead, status.behind, status.stashes), (5, 2, 2));
        assert_eq!(git_branch_counts("# branch.ab +154 -0"), (154, 0));
        assert_eq!(git_branch_counts("# branch.head main"), (0, 0));
    }

    #[test]
    fn parses_numstat_with_binary_files_and_skips_summary() {
        let info = blora_runtime::WorkspaceInfo {
            git_status: "## main\n M src/lib.rs".into(),
            git_numstat: "12\t3\tsrc/lib.rs\n-\t-\timage.png\n4\t0\tnew file.rs\n 2 files changed, 16 insertions(+)".into(),
            ..Default::default()
        };
        let status = parse_git_status(&info);
        assert!(!status.clean);
        assert_eq!((status.added, status.removed), (16, 3));
    }
}
