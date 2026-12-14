use std::collections::{BTreeMap, HashSet};

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::model::Snapshot;
use crate::sys::sanitize::{
    format_age, format_bytes, format_tokens, format_usd, truncate_display_width,
};
use crate::theme::Theme;
use crate::ui::widgets::{
    braille_sparkline, meter_bar, multi_row_braille_graph, notch_block, remaining_bar,
};

/// Panel 1: Context Window fill, compaction badges, and braille context evolution.
pub fn render_context_panel(
    frame: &mut Frame<'_>,
    area: Rect,
    snap: &Snapshot,
    loading: bool,
    theme: &Theme,
) {
    let block = notch_block(Some(1), "context", false, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width < 10 {
        return;
    }

    if snap.sessions.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                if loading {
                    " Discovering live agent sessions…"
                } else {
                    " No live agent sessions"
                },
                Style::default().fg(theme.muted),
            ))),
            inner,
        );
        return;
    }

    let mut lines = Vec::new();
    let max_rows = inner.height as usize;
    let bar_w = (inner.width as usize).saturating_sub(42).clamp(8, 24);
    let spark_w = (inner.width as usize).saturating_sub(44 + bar_w).min(18);

    for s in snap.sessions.iter().take(max_rows) {
        let mut spans = vec![
            Span::styled(
                format!("{:<4}", s.display_badge()),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{:<14} ", truncate_display_width(&s.project_name, 14)),
                Style::default().fg(theme.fg),
            ),
        ];
        spans.extend(meter_bar(
            s.context_percent,
            bar_w,
            &theme.used_grad,
            theme.muted,
        ));
        spans.push(Span::styled(
            format!(
                " {:4.1}% ({}/{})",
                s.context_percent,
                format_tokens(s.context_used_tokens),
                format_tokens(s.context_window)
            ),
            Style::default().fg(Theme::grad_at(&theme.used_grad, s.context_percent)),
        ));
        if s.compaction_count > 0 {
            spans.push(Span::styled(
                format!(" ↻{}", s.compaction_count),
                Style::default().fg(theme.warn),
            ));
        }
        if spark_w >= 4 && !s.context_history.is_empty() {
            spans.push(Span::raw(" "));
            spans.push(braille_sparkline(&s.context_history, spark_w, theme.accent));
        }
        lines.push(Line::from(spans));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

/// Panel 2: Claude & Codex rate-limit windows with remaining-quota bars and reset countdown.
pub fn render_quota_panel(frame: &mut Frame<'_>, area: Rect, snap: &Snapshot, theme: &Theme) {
    let block = notch_block(Some(2), "quota", false, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width < 10 {
        return;
    }

    if snap.quotas.is_empty() {
        let msg = Paragraph::new(vec![
            Line::from(Span::styled(
                " No quota data yet.",
                Style::default().fg(theme.muted),
            )),
            Line::from(Span::styled(
                if inner.width < 28 {
                    " Run: swarmtop --setup"
                } else {
                    " Run `swarmtop --setup` for Claude."
                },
                Style::default().fg(theme.muted),
            )),
        ]);
        frame.render_widget(msg, inner);
        return;
    }

    let mut lines = Vec::new();
    let bar_w = (inner.width as usize).saturating_sub(24).clamp(6, 18);

    for q in &snap.quotas {
        let stale = q
            .updated_at_ms
            .map(|t| format!(" ({} ago)", format_age(snap.generated_at_ms, t)))
            .unwrap_or_default();
        lines.push(Line::from(vec![
            Span::styled(
                q.source.to_ascii_uppercase(),
                Style::default()
                    .fg(theme.title)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(stale, Style::default().fg(theme.muted)),
        ]));

        for win in [q.primary.as_ref(), q.secondary.as_ref()]
            .into_iter()
            .flatten()
        {
            let label = format_window_label(win.window_minutes);
            let rem = (100.0 - win.used_percent).clamp(0.0, 100.0);
            let reset_str = win
                .resets_at_ms
                .filter(|&r| r > snap.generated_at_ms)
                .map(|r| format!(" ⟳{}", format_age(r, snap.generated_at_ms)))
                .unwrap_or_default();

            let mut spans = vec![Span::styled(
                format!(" {label:<4} "),
                Style::default().fg(theme.muted),
            )];
            spans.extend(remaining_bar(win.used_percent, bar_w, theme));
            spans.push(Span::styled(
                format!(" {:3.0}% left{reset_str}", rem),
                Style::default().fg(Theme::grad_at(&theme.free_grad, rem)),
            ));
            lines.push(Line::from(spans));
        }
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn format_window_label(mins: u64) -> String {
    if mins >= 1440 {
        format!("{}d", mins / 1440)
    } else if mins >= 60 {
        format!("{}h", mins / 60)
    } else {
        format!("{mins}m")
    }
}

/// Panel 3: Tokens, multi-row braille rate graph, Offline USD Cost, $/hr Burn & Cache Savings.
pub fn render_tokens_panel(frame: &mut Frame<'_>, area: Rect, snap: &Snapshot, theme: &Theme) {
    let block = notch_block(Some(3), "tokens & usd", false, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width < 10 {
        return;
    }

    let agg = &snap.aggregate;
    let mut lines = Vec::new();

    lines.push(Line::from(vec![
        Span::styled("Total ", Style::default().fg(theme.muted)),
        Span::styled(
            format_tokens(agg.total_tokens),
            Style::default().fg(theme.fg).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" ({:.0}/s)", agg.active_token_rate_per_sec),
            Style::default().fg(theme.accent),
        ),
    ]));

    let burn_unit = if inner.width < 24 { "/h" } else { "/hr" };
    let spend_label = if inner.width < 24 { "USD " } else { "Spend " };
    lines.push(Line::from(vec![
        Span::styled(spend_label, Style::default().fg(theme.muted)),
        Span::styled(
            format_usd(agg.total_cost_usd),
            Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" · {}{burn_unit}", format_usd(agg.burn_rate_usd_per_hour)),
            Style::default().fg(theme.muted),
        ),
    ]));

    lines.push(Line::from(vec![
        Span::styled("Cache ", Style::default().fg(theme.muted)),
        Span::styled(
            format!("{} saved", format_usd(agg.total_cache_savings_usd)),
            Style::default().fg(theme.ok).add_modifier(Modifier::BOLD),
        ),
    ]));

    // Multi-row braille graph of right-aligned per-step token activity deltas
    let remaining_rows = (inner.height as usize).saturating_sub(lines.len());
    if remaining_rows >= 2 {
        let combined = combined_token_activity_series(snap);
        if !combined.is_empty() {
            let graph_rows = remaining_rows.min(3);
            lines.extend(multi_row_braille_graph(
                &combined,
                inner.width as usize,
                graph_rows,
                &theme.cached_grad,
            ));
        }
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

/// Build a right-aligned per-step token activity series from cumulative session histories
/// so established multi-million-token sessions show actual activity waves instead of solid blocks.
fn combined_token_activity_series(snap: &Snapshot) -> Vec<u64> {
    let mut per_session: Vec<Vec<u64>> = Vec::new();
    let mut max_len = 0usize;

    for s in &snap.sessions {
        if s.token_history.is_empty() {
            continue;
        }
        let series: Vec<u64> = if s.token_history.len() >= 2 {
            s.token_history
                .windows(2)
                .map(|w| w[1].saturating_sub(w[0]))
                .collect()
        } else {
            s.token_history.clone()
        };
        max_len = max_len.max(series.len());
        per_session.push(series);
    }

    if max_len == 0 {
        return Vec::new();
    }

    let mut combined = vec![0u64; max_len];
    for series in per_session {
        let offset = max_len - series.len();
        for (i, v) in series.into_iter().enumerate() {
            combined[offset + i] = combined[offset + i].saturating_add(v);
        }
    }
    combined
}

/// Panel 4: Per-project async git branch & dirty/added/modified summary.
pub fn render_projects_panel(frame: &mut Frame<'_>, area: Rect, snap: &Snapshot, theme: &Theme) {
    let block = notch_block(Some(4), "projects", false, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width < 10 {
        return;
    }

    let mut by_proj: BTreeMap<String, (usize, Option<String>, bool, u32, u32)> = BTreeMap::new();
    for s in &snap.sessions {
        let entry = by_proj.entry(s.project_name.clone()).or_insert((
            0,
            s.git_branch.clone(),
            s.git_dirty,
            s.git_added,
            s.git_modified,
        ));
        entry.0 += 1;
        if entry.1.is_none() && s.git_branch.is_some() {
            entry.1 = s.git_branch.clone();
        }
        entry.2 |= s.git_dirty;
        entry.3 = entry.3.max(s.git_added);
        entry.4 = entry.4.max(s.git_modified);
    }

    if by_proj.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                " No active workspaces",
                Style::default().fg(theme.muted),
            ))),
            inner,
        );
        return;
    }

    let mut lines = Vec::new();
    let w = inner.width as usize;
    let max_name = if w < 26 {
        (w / 3).clamp(6, 10)
    } else {
        (w / 2).clamp(8, 18)
    };
    for (name, (count, branch, dirty, added, modified)) in
        by_proj.into_iter().take(inner.height as usize)
    {
        let status_str = if dirty {
            format!(" +{added} ~{modified}")
        } else {
            " ✓".to_string()
        };
        let count_str = format!(" ({count}) ");
        let branch_budget = w
            .saturating_sub(max_name + count_str.len() + status_str.len())
            .min(16);

        let mut spans = vec![
            Span::styled(
                format!(
                    "{:<width$}",
                    truncate_display_width(&name, max_name),
                    width = max_name
                ),
                Style::default().fg(theme.fg).add_modifier(Modifier::BOLD),
            ),
            Span::styled(count_str, Style::default().fg(theme.muted)),
        ];
        if branch_budget >= 3
            && let Some(b) = branch
        {
            spans.push(Span::styled(
                truncate_display_width(&b, branch_budget),
                Style::default().fg(theme.accent),
            ));
        }
        if dirty {
            spans.push(Span::styled(status_str, Style::default().fg(theme.warn)));
        } else {
            spans.push(Span::styled(status_str, Style::default().fg(theme.ok)));
        }
        lines.push(Line::from(spans));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

/// Panel 5: Child processes, live listening TCP ports, and provenance-tracked Orphan Ports.
pub fn render_ports_panel(frame: &mut Frame<'_>, area: Rect, snap: &Snapshot, theme: &Theme) {
    let block = notch_block(Some(5), "ports & children", false, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width < 10 {
        return;
    }

    let mut lines = Vec::new();

    if !snap.orphan_ports.is_empty() {
        for o in &snap.orphan_ports {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("ORPHAN :{}", o.port),
                    Style::default().fg(theme.err).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(
                        " pid={} {} ({}) [X]",
                        o.pid,
                        truncate_display_width(&o.command, 14),
                        truncate_display_width(&o.last_project_name, 10)
                    ),
                    Style::default().fg(theme.warn),
                ),
            ]));
        }
    }

    let mut seen_port_pids: HashSet<u32> = HashSet::new();
    for s in &snap.sessions {
        for c in &s.children {
            if !c.listening_ports.is_empty() && seen_port_pids.insert(c.pid) {
                let pstr = c
                    .listening_ports
                    .iter()
                    .map(|p| format!(":{p}"))
                    .collect::<Vec<_>>()
                    .join(",");
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("{pstr:<7}"),
                        Style::default().fg(theme.ok).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!(
                            " {} ({})",
                            truncate_display_width(&c.command, 18),
                            format_bytes(c.mem_bytes)
                        ),
                        Style::default().fg(theme.fg),
                    ),
                ]));
            }
        }
    }

    if lines.is_empty() {
        // Show top deduplicated child processes if no listening ports
        let mut seen_child_pids: HashSet<u32> = HashSet::new();
        for s in &snap.sessions {
            for c in s.children.iter().take(4) {
                if !seen_child_pids.insert(c.pid) {
                    continue;
                }
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("{:>6} ", format_bytes(c.mem_bytes)),
                        Style::default().fg(theme.accent),
                    ),
                    Span::styled(
                        truncate_display_width(
                            &c.command,
                            (inner.width as usize).saturating_sub(8),
                        ),
                        Style::default().fg(theme.muted),
                    ),
                ]));
            }
        }
    }

    if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            " No ports or children",
            Style::default().fg(theme.muted),
        )));
    }

    lines.truncate(inner.height as usize);
    frame.render_widget(Paragraph::new(lines), inner);
}

/// Panel 7: Discovered MCP servers across all 4 agents correlated with live processes.
pub fn render_mcp_panel(frame: &mut Frame<'_>, area: Rect, snap: &Snapshot, theme: &Theme) {
    let block = notch_block(Some(7), "mcp servers", false, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width < 10 {
        return;
    }

    if snap.mcp_servers.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                " No MCP servers",
                Style::default().fg(theme.muted),
            ))),
            inner,
        );
        return;
    }

    let mut lines = Vec::new();
    for m in snap.mcp_servers.iter().take(inner.height as usize) {
        let live = m.pid.is_some();
        let dot = if live { "●" } else { "○" };
        let dot_color = if live { theme.ok } else { theme.muted };
        let mem_str = if m.mem_bytes > 0 {
            format!(" {}", format_bytes(m.mem_bytes))
        } else {
            String::new()
        };
        lines.push(Line::from(vec![
            Span::styled(format!("{dot} "), Style::default().fg(dot_color)),
            Span::styled(
                truncate_display_width(&m.name, (inner.width as usize).saturating_sub(16).max(6)),
                Style::default().fg(theme.fg),
            ),
            Span::styled(
                format!(" [{}]{mem_str}", m.source_agent),
                Style::default().fg(theme.muted),
            ),
        ]));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}
