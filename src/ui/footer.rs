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
        for (k, desc) in hints {
            spans.push(Span::styled(
                k,
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                format!(":{desc} "),
                Style::default().fg(theme.muted),
            ));
        }

        if !state.filter_text.is_empty() {
            spans.push(Span::styled(
                format!("│ filter='{}' ", state.filter_text),
                Style::default().fg(theme.warn),
            ));
        }

        if let Some(msg) = &state.status_message {
            spans.push(Span::styled(
                format!("│ {msg} "),
                Style::default().fg(theme.ok).add_modifier(Modifier::BOLD),
            ));
        }

        if !snap.schema_drift.is_empty() {
            spans.push(Span::styled(
                format!(
                    "│ ⚠ schema drift ({}) — run `swarmtop --doctor`",
                    snap.schema_drift.len()
                ),
                Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
            ));
        }
    }

    let p =
        Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.surface).fg(theme.fg));
    frame.render_widget(p, area);
}
