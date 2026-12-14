use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::model::Snapshot;
use crate::sys::sanitize::{format_bytes, format_usd};
use crate::theme::Theme;

pub fn render_header(
    frame: &mut Frame<'_>,
    area: Rect,
    snap: &Snapshot,
    theme: &Theme,
    demo: bool,
) {
    let narrow = area.width < 95;
    let very_narrow = area.width < 72;

    let mut spans = vec![Span::styled(
        if very_narrow {
            " swarmtop".to_string()
        } else {
            format!(" swarmtop v{}", env!("CARGO_PKG_VERSION"))
        },
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    )];

    if demo {
        spans.push(Span::styled(
            " [DEMO]",
            Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
        ));
    }

    if let Some(host) = &snap.host {
        let cpu_color = Theme::grad_at(&theme.cpu_grad, host.cpu_percent as f64);
        let mem_pct = if host.mem_total_bytes > 0 {
            (host.mem_used_bytes as f64 / host.mem_total_bytes as f64) * 100.0
        } else {
            0.0
        };
        let mem_color = Theme::grad_at(&theme.used_grad, mem_pct);

        spans.push(Span::styled(" │ ", Style::default().fg(theme.border)));
        spans.push(Span::styled("CPU ", Style::default().fg(theme.muted)));
        spans.push(Span::styled(
            format!("{:4.1}%", host.cpu_percent),
            Style::default().fg(cpu_color).add_modifier(Modifier::BOLD),
        ));
        if !very_narrow {
            spans.push(Span::styled(" RAM ", Style::default().fg(theme.muted)));
            let ram_str = if narrow {
                format_bytes(host.mem_used_bytes)
            } else {
                format!(
                    "{}/{}",
                    format_bytes(host.mem_used_bytes),
                    format_bytes(host.mem_total_bytes)
                )
            };
            spans.push(Span::styled(ram_str, Style::default().fg(mem_color)));
        }
        if !narrow && let Some(load) = host.load_avg_1m {
            spans.push(Span::styled(
                format!(" load {load:.2}"),
                Style::default().fg(theme.muted),
            ));
        }
    }

    let agg = &snap.aggregate;
    spans.push(Span::styled(" │ ", Style::default().fg(theme.border)));
    spans.push(Span::styled(
        if very_narrow {
            format!("{}/{}", agg.active_sessions, agg.total_sessions)
        } else {
            format!("{}/{} active", agg.active_sessions, agg.total_sessions)
        },
        Style::default()
            .fg(if agg.active_sessions > 0 {
                theme.ok
            } else {
                theme.muted
            })
            .add_modifier(Modifier::BOLD),
    ));

    if !very_narrow {
        spans.push(Span::styled(" │ Σ ", Style::default().fg(theme.border)));
        spans.push(Span::styled(
            format_bytes(agg.total_tree_mem_bytes),
            Style::default().fg(theme.fg),
        ));
    }

    spans.push(Span::styled(" │ ", Style::default().fg(theme.border)));
    spans.push(Span::styled(
        format_usd(agg.total_cost_usd),
        Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
    ));
    if !narrow && agg.burn_rate_usd_per_hour > 0.005 {
        spans.push(Span::styled(
            format!(" ({}/h)", format_usd(agg.burn_rate_usd_per_hour)),
            Style::default().fg(theme.muted),
        ));
    }

    if agg.waiting_approval_sessions > 0 {
        let label = if very_narrow {
            format!(" [🔔{}]", agg.waiting_approval_sessions)
        } else {
            format!("  [🔔 {} waiting]", agg.waiting_approval_sessions)
        };
        spans.push(Span::styled(
            label,
            Style::default()
                .fg(theme.approval)
                .add_modifier(Modifier::BOLD),
        ));
    }

    if !snap.schema_drift.is_empty() {
        let label = if very_narrow {
            format!(" [⚠{}]", snap.schema_drift.len())
        } else {
            format!("  [⚠ drift({})]", snap.schema_drift.len())
        };
        spans.push(Span::styled(
            label,
            Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
        ));
    }

    let bar =
        Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.surface).fg(theme.fg));
    frame.render_widget(bar, area);
}
