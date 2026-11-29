pub(super) fn daemon_usage_lines(
    activity: &blora_storage::UsageActivity,
    page: usize,
    range: usize,
    width: u16,
    height: u16,
    scroll: usize,
) -> Vec<String> {
    let summary = crate::usage_stats::summarize(activity, range, chrono::Utc::now().date_naive());
    let theme = crate::theme::Theme::current();
    let rendered = if page == 0 {
        crate::usage_stats::overview(&summary, width as usize, &theme)
    } else {
        crate::usage_stats::models(&summary, width as usize, &theme)
    };
    let mut lines = rendered
        .lines
        .into_iter()
        .map(|line| line.to_string())
        .collect::<Vec<_>>();
    let footer = format!(
        "{} · {} · ←/→ 切页 · r 切换范围 · Esc 返回",
        if page == 0 { "总览" } else { "模型" },
        ["全量", "近 30 天", "近 7 天"][range % 3]
    );
    lines.push(String::new());
    lines.push(footer);
    if lines.is_empty() {
        lines.push("暂无用量统计。".to_owned());
    }
    let max_start = lines.len().saturating_sub(height.max(1) as usize);
    let start = scroll.min(max_start);
    lines
        .into_iter()
        .skip(start)
        .take(height.max(1) as usize)
        .collect()
}
