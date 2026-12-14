use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Wrap};

use crate::theme::{THEME_NAMES, Theme};
use crate::ui::state::{ActiveModal, UiState};
use crate::ui::widgets::notch_block;

pub fn render_overlay(frame: &mut Frame<'_>, area: Rect, state: &mut UiState, theme: &Theme) {
    match state.modal.clone() {
        ActiveModal::None => {}
        ActiveModal::View => render_view_modal(frame, area, state, theme),
        ActiveModal::Theme { cursor, .. } => render_theme_modal(frame, area, cursor, theme),
        ActiveModal::Config { cursor } => render_config_modal(frame, area, state, cursor, theme),
        ActiveModal::Help => render_help_modal(frame, area, state, theme),
        ActiveModal::ConfirmKillSession {
            pid,
            project_name,
            shared_session_count,
            ..
        } => render_confirm_kill_session(
            frame,
            area,
            pid,
            &project_name,
            shared_session_count,
            theme,
        ),
        ActiveModal::ConfirmKillOrphans { count } => {
            render_confirm_kill_orphans(frame, area, count, theme)
        }
    }
}

fn centered_rect(width: u16, height: u16, area: Rect) -> Rect {
    let w = width.min(area.width.saturating_sub(2)).max(10);
    let h = height.min(area.height.saturating_sub(2)).max(6);
    let v = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(area.height.saturating_sub(h) / 2),
            Constraint::Length(h),
            Constraint::Min(0),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(area.width.saturating_sub(w) / 2),
            Constraint::Length(w),
            Constraint::Min(0),
        ])
        .split(v[1])[1]
}

fn render_view_modal(frame: &mut Frame<'_>, area: Rect, state: &UiState, theme: &Theme) {
    let rect = centered_rect(44, 13, area);
    frame.render_widget(Clear, rect);
    let block = notch_block(None, "panels (press 1-8 to toggle)", true, theme);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    let items = [
        ("1", "Context Window", state.panels.context),
        ("2", "Quota (Claude/Codex)", state.panels.quota),
        ("3", "Tokens & Offline USD", state.panels.tokens),
        ("4", "Projects / Git", state.panels.projects),
        ("5", "Ports & Children", state.panels.ports),
        ("6", "Sessions Table", state.panels.sessions),
        ("7", "MCP Servers", state.panels.mcp),
        ("8", "Inline Detail / Peek", state.panels.peek),
    ];

    let mut lines: Vec<Line<'_>> = items
        .iter()
        .map(|(k, name, on)| {
            Line::from(vec![
                Span::styled(
                    format!(" [{k}] "),
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    if *on { "[x] " } else { "[ ] " },
                    Style::default().fg(if *on { theme.ok } else { theme.muted }),
                ),
                Span::styled(*name, Style::default().fg(theme.fg)),
            ])
        })
        .collect();
    lines.push(Line::from(Span::styled(
        " Enter / Esc / q to close & save",
        Style::default().fg(theme.muted),
    )));
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_theme_modal(frame: &mut Frame<'_>, area: Rect, cursor: usize, theme: &Theme) {
    let rect = centered_rect(38, 17, area);
    frame.render_widget(Clear, rect);
    let block = notch_block(None, "theme (live preview)", true, theme);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    let mut lines: Vec<Line<'_>> = THEME_NAMES
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let sel = i == cursor;
            let style = if sel {
                Style::default()
                    .bg(theme.sel_bg)
                    .fg(theme.sel_fg)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.fg)
            };
            Line::from(Span::styled(
                format!(" {} {}", if sel { "▸" } else { " " }, name),
                style,
            ))
        })
        .collect();
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        " ↑↓ preview · Enter save · Esc/q back",
        Style::default().fg(theme.muted),
    )));

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_config_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &UiState,
    cursor: usize,
    theme: &Theme,
) {
    let rect = centered_rect(48, 13, area);
    frame.render_widget(Clear, rect);
    let block = notch_block(None, "configuration", true, theme);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    let is_enabled = |id: &str| {
        !state
            .hidden_agents
            .iter()
            .any(|a| a.eq_ignore_ascii_case(id))
    };
    let rows = [
        ("Waiting-for-Approval Bell + OSC 9", state.bell_enabled),
        (
            "Hide codex mcp-server in Sessions",
            state.hide_mcp_in_sessions,
        ),
        ("Enable Claude Code (CC)", is_enabled("claude")),
        ("Enable Codex (CX)", is_enabled("codex")),
        ("Enable OpenCode (OC)", is_enabled("opencode")),
        ("Enable GitHub Copilot (GH)", is_enabled("copilot")),
        (
            "Hide completed subagents (d)",
            state.hide_completed_subagents,
        ),
    ];

    let mut lines: Vec<Line<'_>> = rows
        .iter()
        .enumerate()
        .map(|(i, (label, on))| {
            let sel = i == cursor;
            let st = if sel {
                Style::default()
                    .bg(theme.sel_bg)
                    .fg(theme.sel_fg)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.fg)
            };
            Line::from(Span::styled(
                format!(
                    " {} [{}] {}",
                    if sel { "▸" } else { " " },
                    if *on { "x" } else { " " },
                    label
                ),
                st,
            ))
        })
        .collect();
    lines.push(Line::from(Span::styled(
        " ↑↓ select · Space/Enter toggle · Esc/q close",
        Style::default().fg(theme.muted),
    )));

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_help_modal(frame: &mut Frame<'_>, area: Rect, state: &mut UiState, theme: &Theme) {
    let rect = centered_rect(78, 23, area);
    frame.render_widget(Clear, rect);

    let narrow = rect.width < 72;
    let lines = if narrow {
        vec![
            Line::from(Span::styled(
                " CC=Claude CX=Codex OC=OpenCode GH=Copilot (a=App i=IDE)",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                " ● Active  🔔 Approval  ◐ Wait  ⊘ Limit  ✖ Err",
                Style::default().fg(theme.fg),
            )),
            Line::from(""),
            Line::from("  ↑/↓ or j/k    Select agent row"),
            Line::from("  Home/g End/G  First / last row"),
            Line::from("  Enter         Jump to parent terminal"),
            Line::from("  b             Jump to last approval"),
            Line::from("  /             Filter sessions (Esc clears)"),
            Line::from("  s             Cycle sort column"),
            Line::from("  T / d         Toggle tree / hide done subagents"),
            Line::from("  p / 8         Toggle Tool-Call Peek"),
            Line::from("  l / f         Timeline/Chat / File audit"),
            Line::from("  PgUp/Dn [/]   Scroll detail pane"),
            Line::from("  1-7 / v       Toggle panels / View dialog"),
            Line::from("  t / c         Theme / Config"),
            Line::from("  r / F5        Force refresh"),
            Line::from("  x / X         Kill session / orphan ports"),
            Line::from("  W / U / S     Narrow tabs (+/- zoom)"),
            Line::from("  ? / F1        Help · Esc/q close"),
            Line::from("  q / F10 / ^C  Quit"),
            Line::from(""),
            Line::from(Span::styled(
                " 100% offline: bundled genai-prices & SQLite.",
                Style::default().fg(theme.ok),
            )),
        ]
    } else {
        vec![
            Line::from(Span::styled(
                " Badges: CC=Claude  CCa=App  CCi=IDE  CX=Codex  OC=OpenCode  GH/GHi=Copilot",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                " Status: ● Active  🔔 WaitingForApproval  ◐ Waiting  ⊘ RateLimit  ✖ Error",
                Style::default().fg(theme.fg),
            )),
            Line::from(""),
            Line::from("  ↑/↓ or j/k    Select agent row       Enter   Jump to parent terminal"),
            Line::from("  Home/g End/G  First / last row       PgUp/Dn Scroll detail pane"),
            Line::from("  b             Jump to last approval   /      Filter sessions"),
            Line::from("  s             Cycle sort column       T      Toggle subagent tree"),
            Line::from("  d             Hide/show completed subagents (saved)"),
            Line::from("  p / 8         Toggle Tool-Call Peek   l / f  Timeline / File audit"),
            Line::from("  [ / ]         Scroll detail pane      1-7    Toggle panels"),
            Line::from("  v / t / c     View / Theme / Config   r/F5   Force refresh"),
            Line::from("  x / X         Kill session / orphans  W/U/S  Narrow mode tabs"),
            Line::from("  ? / F1        Help                    q/F10/Ctrl-C  Quit"),
            Line::from("  Esc / q       Close modal             Enter  Default No on kill"),
            Line::from(""),
            Line::from(Span::styled(
                " Zero-network guarantee: 100% offline, bundled genai-prices & SQLite.",
                Style::default().fg(theme.ok),
            )),
        ]
    };

    let inner_w = rect.width.saturating_sub(2).max(1) as usize;
    let inner_h = rect.height.saturating_sub(2) as usize;
    let total_lines: usize = lines
        .iter()
        .map(|l| {
            let lw = l.width();
            if lw == 0 { 1 } else { lw.div_ceil(inner_w) }
        })
        .sum();
    let max_scroll = total_lines.saturating_sub(inner_h).min(u16::MAX as usize) as u16;
    state.help_max_scroll = max_scroll;
    state.help_scroll = state.help_scroll.min(max_scroll);

    let title = if max_scroll > 0 {
        "help & legend (↑↓ scroll · Esc/q close)"
    } else {
        "help & legend"
    };
    let block = notch_block(None, title, true, theme);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((state.help_scroll, 0)),
        inner,
    );
}

fn render_confirm_kill_session(
    frame: &mut Frame<'_>,
    area: Rect,
    pid: u32,
    project_name: &str,
    shared_session_count: usize,
    theme: &Theme,
) {
    let rect = centered_rect(58, 8, area);
    frame.render_widget(Clear, rect);
    let block = notch_block(None, "confirm terminate process", true, theme);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    let msg = if shared_session_count > 1 {
        format!(" Shared host PID {pid} owns {shared_session_count} sessions — kill all? [y/N]")
    } else {
        format!(" Send SIGTERM to PID {pid} ({project_name})? [y/N]")
    };

    let lines = vec![
        Line::from(""),
        Line::from(Span::styled(
            msg,
            Style::default().fg(theme.err).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(Span::styled(
            " Protected against PID reuse via mandatory start-time & UID checks.",
            Style::default().fg(theme.muted),
        )),
    ];
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn render_confirm_kill_orphans(frame: &mut Frame<'_>, area: Rect, count: usize, theme: &Theme) {
    let rect = centered_rect(54, 7, area);
    frame.render_widget(Clear, rect);
    let block = notch_block(None, "confirm kill orphan ports", true, theme);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    let lines = vec![
        Line::from(""),
        Line::from(Span::styled(
            format!(" Terminate {count} orphaned listening port process(es)? [y/N]"),
            Style::default().fg(theme.err).add_modifier(Modifier::BOLD),
        )),
    ];
    frame.render_widget(Paragraph::new(lines), inner);
}
