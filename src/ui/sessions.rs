use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Cell, Paragraph, Row, Table, Wrap};

use crate::model::{ChatRole, SessionStatus, Snapshot, ToolPeekState};
use crate::sys::sanitize::{
    format_age, format_bytes, format_tokens, format_usd, truncate_display_width,
};
use crate::theme::Theme;
use crate::ui::state::{DetailTab, SessionRow, UiState};
use crate::ui::widgets::notch_block;

/// Render Panel 6 (Sessions table + expandable subagent tree) and optional Panel 8 (Inline Peek/Detail).
pub fn render_sessions_and_peek(
    frame: &mut Frame<'_>,
    area: Rect,
    snap: &Snapshot,
    state: &mut UiState,
    theme: &Theme,
) {
    let show_peek = state.panels.peek && area.height >= 12;
    let (table_area, peek_area) = if show_peek {
        let peek_h = (area.height / 3).clamp(6, 12);
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(6), Constraint::Length(peek_h)])
            .split(area);
        (chunks[0], Some(chunks[1]))
    } else {
        (area, None)
    };

    render_sessions_table(frame, table_area, snap, state, theme);

    if let Some(pa) = peek_area {
        let selected = state.selected_row(snap);
        render_detail_peek_pane(frame, pa, selected, state, theme);
    }
}

fn render_sessions_table(
    frame: &mut Frame<'_>,
    area: Rect,
    snap: &Snapshot,
    state: &mut UiState,
    theme: &Theme,
) {
    let title = format!(
        "sessions ({}) · sort:{} · done:{} [d]",
        snap.sessions.len(),
        state.sort.label(),
        if state.hide_completed_subagents {
            "hidden"
        } else {
            "shown"
        },
    );
    let block = notch_block(Some(6), &title, true, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height == 0 || inner.width < 20 {
        return;
    }

    let visible = state.visible_rows(snap);
    state.clamp_selection(visible.len());
    if visible.is_empty() {
        state.session_table.select(None);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                if state.filter_text.is_empty() {
                    " No live AI coding agent sessions detected (try `swarmtop --demo` or `--doctor`)"
                } else {
                    " No sessions match the current filter (Esc to clear)"
                },
                Style::default().fg(theme.muted),
            ))),
            inner,
        );
        return;
    }

    let show_tmux = area.width >= 140 && visible.iter().any(|row| row.session().tmux.is_some());

    let mut header_cells = vec![
        Cell::from("AGT"),
        Cell::from("ST"),
        Cell::from("PROJECT / GIT"),
    ];
    if show_tmux {
        header_cells.push(Cell::from("TMUX"));
    }
    header_cells.extend([
        Cell::from("MODEL"),
        Cell::from("CTX%"),
        Cell::from("TOKENS"),
        Cell::from("COST"),
        Cell::from("RAM"),
        Cell::from("AGE"),
        Cell::from("SUMMARY"),
    ]);

    let header = Row::new(header_cells)
        .style(
            Style::default()
                .fg(theme.muted)
                .add_modifier(Modifier::BOLD),
        )
        .bottom_margin(0);

    let mut constraints = vec![
        Constraint::Length(5),
        Constraint::Length(3),
        Constraint::Length(20),
    ];
    if show_tmux {
        constraints.push(Constraint::Length(10));
    }
    constraints.extend([
        Constraint::Length(16),
        Constraint::Length(6),
        Constraint::Length(8),
        Constraint::Length(8),
        Constraint::Length(7),
        Constraint::Length(6),
        Constraint::Min(12),
    ]);

    let fixed_w: u16 = 5 + 3 + 20 + if show_tmux { 10 } else { 0 } + 16 + 6 + 8 + 8 + 7 + 6 + 10;
    let summary_budget = (inner.width.saturating_sub(fixed_w) as usize).max(12);

    let mut rows: Vec<Row<'_>> = Vec::new();
    for (idx, row) in visible.iter().copied().enumerate() {
        let is_sel = idx == state.selected;
        let base_style = if is_sel {
            Style::default()
                .bg(theme.sel_bg)
                .fg(theme.sel_fg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.fg)
        };

        if let SessionRow::Subagent {
            agent: sub, last, ..
        } = row
        {
            let branch_glyph = if last { "└─" } else { "├─" };
            let sub_color = if sub.status.is_active() {
                theme.ok
            } else {
                theme.muted
            };
            let mut cells = vec![
                Cell::from(format!("  {branch_glyph}")).style(Style::default().fg(theme.border)),
                Cell::from(sub.status.icon()).style(Style::default().fg(sub_color)),
                Cell::from(truncate_display_width(&sub.name, 20))
                    .style(Style::default().fg(theme.muted)),
            ];
            if show_tmux {
                cells.push(Cell::from(""));
            }
            cells.extend([
                Cell::from(truncate_display_width(
                    sub.model.as_deref().unwrap_or("—"),
                    16,
                ))
                .style(Style::default().fg(theme.muted)),
                Cell::from(""),
                Cell::from(format_tokens(sub.tokens)).style(Style::default().fg(theme.muted)),
                Cell::from(subagent_cost_label(sub.cost.as_ref()))
                    .style(Style::default().fg(theme.warn)),
                Cell::from(""),
                Cell::from(
                    sub.duration_ms
                        .map(|d| format!("{}s", d / 1000))
                        .unwrap_or_default(),
                )
                .style(Style::default().fg(theme.muted)),
                Cell::from(format!("subagent · {} tool calls", sub.tool_calls))
                    .style(Style::default().fg(theme.muted)),
            ]);
            rows.push(Row::new(cells).style(base_style));
            continue;
        }

        let s = row.session();
        let status_color = match s.status {
            SessionStatus::Executing | SessionStatus::Thinking => theme.ok,
            SessionStatus::WaitingForApproval => theme.approval,
            SessionStatus::RateLimited => theme.warn,
            SessionStatus::Error => theme.err,
            _ => theme.muted,
        };

        let active_marker = if s.status.is_active() { "*" } else { " " };
        let badge_txt = format!("{active_marker}{}", s.display_badge());

        let proj_git = match &s.git_branch {
            Some(b) => format!(
                "{} {}",
                truncate_display_width(&s.project_name, 11),
                truncate_display_width(b, 8)
            ),
            None => truncate_display_width(&s.project_name, 20),
        };

        let cost_txt = if s.cost.pricing_matched {
            format_usd(s.cost.total_usd)
        } else {
            "~$?".to_string()
        };

        let summary_txt = truncate_display_width(s.display_summary(), summary_budget);

        let mut cells = vec![
            Cell::from(badge_txt).style(Style::default().fg(theme.accent)),
            Cell::from(s.status.icon()).style(Style::default().fg(status_color)),
            Cell::from(proj_git),
        ];
        if show_tmux {
            let t_txt = s
                .tmux
                .as_ref()
                .map(|t| truncate_display_width(&t.compact_label(), 10))
                .unwrap_or_else(|| "—".to_string());
            cells.push(Cell::from(t_txt).style(Style::default().fg(theme.muted)));
        }
        cells.extend([
            Cell::from(truncate_display_width(&s.model, 16)),
            Cell::from(format!("{:4.0}%", s.context_percent))
                .style(Style::default().fg(Theme::grad_at(&theme.used_grad, s.context_percent))),
            Cell::from(format_tokens(s.total_tokens())),
            Cell::from(cost_txt).style(Style::default().fg(theme.warn)),
            Cell::from(format_bytes(s.memory.tree_bytes)),
            Cell::from(format_age(snap.generated_at_ms, s.started_at_ms))
                .style(Style::default().fg(theme.muted)),
            Cell::from(summary_txt),
        ]);

        rows.push(Row::new(cells).style(base_style));
    }

    let table = Table::new(rows, constraints)
        .header(header)
        .column_spacing(1);
    state.session_table.select(Some(state.selected));
    frame.render_stateful_widget(table, inner, &mut state.session_table);
}

fn subagent_cost_label(cost: Option<&crate::model::CostBreakdown>) -> String {
    match cost {
        Some(cost) if cost.pricing_matched => format_usd(cost.total_usd),
        Some(_) => "~$?".into(),
        None => "—".into(),
    }
}

/// Panel 8: Inline Tool-Call & Pending-Approval Peek / Chat / Timeline / File Audit pane.
fn render_detail_peek_pane(
    frame: &mut Frame<'_>,
    area: Rect,
    selected: Option<SessionRow<'_>>,
    state: &UiState,
    theme: &Theme,
) {
    let tab_title = format!(
        "detail: {}  [p:Peek · l:Timeline/Chat · f:Files · [/]:scroll]",
        state.detail_tab.label()
    );
    let block = notch_block(Some(8), &tab_title, false, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width < 12 {
        return;
    }

    let Some(selected) = selected else {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                " Select a session to inspect tool calls, pending approvals, and file accesses.",
                Style::default().fg(theme.muted),
            ))),
            inner,
        );
        return;
    };

    let s = selected.session();
    if let Some(sub) = selected.subagent() {
        let lines = vec![
            Line::from(format!(" Subagent: {} · {}", sub.name, sub.status.label())),
            Line::from(format!(
                " Parent: {} · {}",
                s.project_name,
                s.display_summary()
            )),
            Line::from(format!(
                " Model: {} · Tokens: {} · Tool calls: {} · Cost: {}",
                sub.model.as_deref().unwrap_or("—"),
                format_tokens(sub.tokens),
                sub.tool_calls,
                subagent_cost_label(sub.cost.as_ref()),
            )),
            Line::from(format!(
                " Duration: {} · Enter jumps to the parent terminal",
                sub.duration_ms
                    .map(|d| format!("{}s", d / 1000))
                    .unwrap_or_else(|| "—".into()),
            )),
        ];
        frame.render_widget(
            Paragraph::new(lines)
                .style(Style::default().fg(theme.fg))
                .wrap(Wrap { trim: false })
                .scroll((state.peek_scroll, 0)),
            inner,
        );
        return;
    }

    let mut lines: Vec<Line<'_>> = Vec::new();

    // Always surface Pending Approval prominently at the top (Differentiator #1)
    if let Some(pa) = &s.pending_approval {
        lines.push(Line::from(vec![
            Span::styled(
                " 🔔 PENDING APPROVAL ",
                Style::default()
                    .bg(theme.approval)
                    .fg(theme.bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" {}: {}", pa.name, pa.arg_preview),
                Style::default()
                    .fg(theme.approval)
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
    }

    // Surface Claude `away_summary` recap if present (#194)
    if let Some(recap) = &s.recap {
        lines.push(Line::from(vec![
            Span::styled(
                " Recap: ",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(recap.as_str(), Style::default().fg(theme.muted)),
        ]));
    }

    match state.detail_tab {
        DetailTab::Peek | DetailTab::Timeline => {
            if s.tool_peek.is_empty() {
                lines.push(Line::from(Span::styled(
                    format!(
                        " {} ({}) · pid={} · model={} · no tool calls recorded yet",
                        s.project_name,
                        s.display_badge(),
                        s.pid,
                        s.model
                    ),
                    Style::default().fg(theme.muted),
                )));
            } else {
                for entry in s.tool_peek.iter().rev() {
                    let st_color = match entry.state {
                        ToolPeekState::PendingApproval => theme.approval,
                        ToolPeekState::Running => theme.accent,
                        ToolPeekState::Succeeded => theme.ok,
                        ToolPeekState::Failed => theme.err,
                    };
                    let dur = entry
                        .duration_ms
                        .map(|d| format!(" ({d}ms)"))
                        .unwrap_or_default();
                    lines.push(Line::from(vec![
                        Span::styled(
                            format!(" {} ", entry.state.icon()),
                            Style::default().fg(st_color).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!("{:<14}", truncate_display_width(&entry.name, 14)),
                            Style::default().fg(theme.title),
                        ),
                        Span::styled(entry.arg_preview.as_str(), Style::default().fg(theme.fg)),
                        Span::styled(dur, Style::default().fg(theme.muted)),
                    ]));
                }
            }
        }
        DetailTab::Chat => {
            if s.chat_tail.is_empty() {
                lines.push(Line::from(Span::styled(
                    " No recent chat messages captured for this session.",
                    Style::default().fg(theme.muted),
                )));
            } else {
                for msg in s.chat_tail.iter().rev() {
                    let (label, color) = match msg.role {
                        ChatRole::User => ("USER ", theme.accent),
                        ChatRole::Assistant => ("ASST ", theme.ok),
                        ChatRole::System => ("SYS  ", theme.muted),
                    };
                    lines.push(Line::from(vec![
                        Span::styled(
                            format!(" {label}"),
                            Style::default().fg(color).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(msg.text.as_str(), Style::default().fg(theme.fg)),
                    ]));
                }
            }
        }
        DetailTab::Files => {
            if s.file_accesses.is_empty() {
                lines.push(Line::from(Span::styled(
                    " No file accesses recorded for this session.",
                    Style::default().fg(theme.muted),
                )));
            } else {
                for fa in s.file_accesses.iter().rev().take(32) {
                    let op_color = match fa.op {
                        crate::model::FileAccessOp::Read => theme.accent,
                        crate::model::FileAccessOp::Write => theme.ok,
                        crate::model::FileAccessOp::Edit => theme.warn,
                        crate::model::FileAccessOp::Delete => theme.err,
                    };
                    lines.push(Line::from(vec![
                        Span::styled(
                            format!(" [{}] ", fa.op.tag()),
                            Style::default().fg(op_color).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(fa.path.as_str(), Style::default().fg(theme.fg)),
                    ]));
                }
            }
        }
    }

    let para = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .scroll((state.peek_scroll, 0));
    frame.render_widget(para, inner);
}
