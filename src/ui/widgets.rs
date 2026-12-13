use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders};

use crate::theme::Theme;

/// Build a btop-style rounded notch-title block: `──┐¹title┌──`.
pub fn notch_block<'a>(num: Option<u8>, title: &'a str, focused: bool, theme: &Theme) -> Block<'a> {
    let border_color = if focused {
        theme.border_focus
    } else {
        theme.border
    };
    let mut title_spans = Vec::new();
    title_spans.push(Span::styled("┐", Style::default().fg(border_color)));
    if let Some(n) = num {
        title_spans.push(Span::styled(
            superscript_digit(n),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ));
    }
    title_spans.push(Span::styled(
        title,
        Style::default()
            .fg(theme.title)
            .add_modifier(Modifier::BOLD),
    ));
    title_spans.push(Span::styled("┌", Style::default().fg(border_color)));

    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
        .style(Style::default().bg(theme.bg).fg(theme.fg))
        .title(Line::from(title_spans))
}

fn superscript_digit(n: u8) -> &'static str {
    match n {
        1 => "¹",
        2 => "²",
        3 => "³",
        4 => "⁴",
        5 => "⁵",
        6 => "⁶",
        7 => "⁷",
        8 => "⁸",
        _ => "",
    }
}

/// Render a gradient-colored meter bar (`■` filled, `─` empty) of exact display width.
pub fn meter_bar(
    percent: f64,
    width: usize,
    grad: &[Color; 101],
    muted: Color,
) -> Vec<Span<'static>> {
    if width == 0 {
        return Vec::new();
    }
    let clamped = percent.clamp(0.0, 100.0);
    let filled = ((clamped / 100.0) * width as f64).round() as usize;
    let filled = filled.min(width);

    let mut spans = Vec::with_capacity(width);
    for i in 0..width {
        if i < filled {
            let p = if width <= 1 {
                clamped
            } else {
                (i as f64 / (width - 1) as f64) * 100.0
            };
            spans.push(Span::styled(
                "■",
                Style::default().fg(Theme::grad_at(grad, p)),
            ));
        } else {
            spans.push(Span::styled("─", Style::default().fg(muted)));
        }
    }
    spans
}

/// Render a remaining-quota bar (100% - used_percent, green when high remaining, red when low).
pub fn remaining_bar(used_percent: f64, width: usize, theme: &Theme) -> Vec<Span<'static>> {
    let remaining = (100.0 - used_percent).clamp(0.0, 100.0);
    meter_bar(remaining, width, &theme.free_grad, theme.muted)
}

/// Render a 1-row braille sparkline from a series of unsigned samples.
pub fn braille_sparkline(samples: &[u64], width: usize, color: Color) -> Span<'static> {
    if width == 0 || samples.is_empty() {
        return Span::styled(" ".repeat(width), Style::default().fg(color));
    }
    const LEVELS: [char; 8] = ['⠀', '⣀', '⣄', '⣤', '⣦', '⣶', '⣷', '⣿'];
    let max_val = samples.iter().copied().max().unwrap_or(1).max(1);

    let mut out = String::with_capacity(width * 3);
    let slice = if samples.len() > width {
        &samples[samples.len() - width..]
    } else {
        samples
    };
    let pad = width.saturating_sub(slice.len());
    for _ in 0..pad {
        out.push('⠀');
    }
    for &v in slice {
        let idx = ((v as f64 / max_val as f64) * 7.0).round() as usize;
        out.push(LEVELS[idx.min(7)]);
    }
    Span::styled(out, Style::default().fg(color))
}

/// Render a multi-row braille graph (`rows` tall × `width` cols) using gradient colors.
pub fn multi_row_braille_graph(
    samples: &[u64],
    width: usize,
    rows: usize,
    grad: &[Color; 101],
) -> Vec<Line<'static>> {
    if width == 0 || rows == 0 {
        return Vec::new();
    }
    let max_val = samples.iter().copied().max().unwrap_or(1).max(1);
    let total_dots = rows * 4;
    let slice = if samples.len() > width {
        &samples[samples.len() - width..]
    } else {
        samples
    };
    let pad = width.saturating_sub(slice.len());

    let mut lines = Vec::with_capacity(rows);
    for r in 0..rows {
        let row_bottom = (rows - 1 - r) * 4;
        let pct = ((rows - r) as f64 / rows as f64) * 100.0;
        let color = Theme::grad_at(grad, pct);
        let mut s = String::with_capacity(width * 3);

        for _ in 0..pad {
            s.push('⠀');
        }
        for &v in slice {
            let h = ((v as f64 / max_val as f64) * total_dots as f64).round() as usize;
            let local = h.saturating_sub(row_bottom).min(4);
            let ch = match local {
                0 => '⠀',
                1 => '⣀',
                2 => '⣤',
                3 => '⣶',
                _ => '⣿',
            };
            s.push(ch);
        }
        lines.push(Line::from(Span::styled(s, Style::default().fg(color))));
    }
    lines
}
