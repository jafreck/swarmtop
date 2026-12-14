use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::model::Snapshot;
use crate::theme::Theme;
use crate::ui::state::UiState;

pub fn render_footer(
    frame: &mut Frame<'_>,
    area: Rect,
    snap: &Snapshot,
    state: &UiState,
    theme: &Theme,
) {
    let mut spans: Vec<Span<'_>> = Vec::new();

    if state.filter_editing {
        spans.push(Span::styled(
            " /",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!("{}_", state.filter_text),
            Style::default().fg(theme.fg),
        ));
        spans.push(Span::styled(
            "  (Enter apply · Esc clear)",
            Style::default().fg(theme.muted),
        ));
    } else {
        // Reserve width for high-priority dynamic indicators (filter, status, schema drift)
        // so they are never clipped off-screen at 120 or 80 columns.
        let mut trailing: Vec<Span<'_>> = Vec::new();
        if !state.filter_text.is_empty() {
            trailing.push(Span::styled(
                format!("│ filter='{}' ", state.filter_text),
                Style::default().fg(theme.warn),
            ));
        }
        if let Some(msg) = &state.status_message {
            trailing.push(Span::styled(
                format!("│ {msg} "),
                Style::default().fg(theme.ok).add_modifier(Modifier::BOLD),
            ));
        }
        if !snap.schema_drift.is_empty() {
            let drift_txt = if area.width >= 120 {
                format!(
                    "│ ⚠ schema drift ({}) — run `swarmtop --doctor`",
                    snap.schema_drift.len()
                )
            } else {
                format!("│ ⚠ schema drift ({})", snap.schema_drift.len())
            };
            trailing.push(Span::styled(
                drift_txt,
                Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
            ));
        }

        let trailing_w: usize = trailing.iter().map(Span::width).sum();
        let hint_budget = (area.width as usize).saturating_sub(trailing_w);

        let hints = [
            ("↑↓", "nav"),
            ("⏎", "jump"),
            ("b", "bell"),
            ("/", "filter"),
            ("s", "sort"),
            ("T", "tree"),
            ("d", "done"),
            ("p", "peek"),
            ("v", "view"),
            ("t", "theme"),
            ("c", "cfg"),
            ("x/X", "kill"),
            ("?/F1", "help"),
            ("q/F10", "quit"),
        ];
        spans.push(Span::raw(" "));
        let mut used_w = 1usize;
        for (k, desc) in hints {
            let k_span = Span::styled(
                k,
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            );
            let d_span = Span::styled(format!(":{desc} "), Style::default().fg(theme.muted));
            let piece_w = k_span.width() + d_span.width();
            if used_w + piece_w > hint_budget && !trailing.is_empty() {
                break;
            }
            spans.push(k_span);
            spans.push(d_span);
            used_w += piece_w;
        }
        spans.extend(trailing);
    }

    let p =
        Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.surface).fg(theme.fg));
    frame.render_widget(p, area);
}
