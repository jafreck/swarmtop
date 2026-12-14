use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Cell, Paragraph, Row, Table, Wrap};

use crate::model::{ChatRole, SessionStatus, Snapshot, ToolPeekState};
use crate::sys::sanitize::{
    format_age, format_bytes, format_duration_ms, format_tokens, format_usd, truncate_display_width,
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
    loading: bool,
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

    render_sessions_table(frame, table_area, snap, state, loading, theme);

    if let Some(pa) = peek_area {
        state.detail_pane_rect = pa;
        let selected = state.selected_row(snap);
        render_detail_peek_pane(frame, pa, snap.generated_at_ms, selected, state, theme);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TableWidthMode {
    Full,
    Compact,
    Narrow,
}

fn render_sessions_table(
    frame: &mut Frame<'_>,
    area: Rect,
    snap: &Snapshot,
    state: &mut UiState,
    loading: bool,
    theme: &Theme,
) {
    let vis_session_count = state.visible_sessions(snap).len();
    let count_label = if vis_session_count == snap.sessions.len() {
        format!("{}", snap.sessions.len())
    } else {
        format!("{vis_session_count}/{}", snap.sessions.len())
    };
    let title = format!(
        "sessions ({count_label}) · sort:{} · done:{} [d]",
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
    state.sessions_table_inner = inner;

    if inner.height == 0 || inner.width < 20 {
        return;
    }

    let visible = state.visible_rows(snap);
    state.clamp_selection(visible.len());
    if visible.is_empty() {
        state.session_table.select(None);
        let msg = if loading {
            " Discovering live AI coding agent sessions…"
        } else if !state.filter_text.is_empty() {
            " No sessions match the current filter (Esc to clear)"
        } else if !snap.sessions.is_empty() && !state.hidden_agents.is_empty() {
            " All detected sessions are hidden by config (press c to enable agents)"
        } else {
            " No live AI coding agent sessions detected (try `swarmtop --demo` or `--doctor`)"
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                msg,
                Style::default().fg(theme.muted),
            ))),
            inner,
        );
        return;
    }

    let mode = if inner.width >= 96 {
        TableWidthMode::Full
    } else if inner.width >= 74 {
        TableWidthMode::Compact
    } else {
        TableWidthMode::Narrow
    };
    let show_tmux = mode == TableWidthMode::Full
        && area.width >= 140
        && visible.iter().any(|row| row.session().tmux.is_some());
    let show_model = mode != TableWidthMode::Narrow;
    let show_age = mode == TableWidthMode::Full;

    let (agt_w, st_w, proj_w, model_w, ctx_w, tok_w, cost_w, ram_w): (
        u16,
        u16,
        u16,
        u16,
        u16,
        u16,
        u16,
        u16,
    ) = match mode {
        TableWidthMode::Full => (5, 3, 20, 16, 6, 8, 8, 7),
        TableWidthMode::Compact => (4, 2, 13, 11, 5, 7, 7, 6),
        TableWidthMode::Narrow => (4, 2, 12, 0, 5, 7, 7, 6),
    };

    let mut header_cells = vec![
        Cell::from("AGT"),
        Cell::from("ST"),
        Cell::from(if mode == TableWidthMode::Full {
            "PROJECT / GIT"
        } else {
            "PROJECT"
        }),
    ];
    if show_tmux {
        header_cells.push(Cell::from("TMUX"));
    }
    if show_model {
        header_cells.push(Cell::from("MODEL"));
    }
    header_cells.extend([
        Cell::from("CTX%"),
        Cell::from("TOKENS"),
        Cell::from("COST"),
        Cell::from("RAM"),
    ]);
    if show_age {
        header_cells.push(Cell::from("AGE"));
    }
    header_cells.push(Cell::from("SUMMARY"));

    let header = Row::new(header_cells)
        .style(
            Style::default()
                .fg(theme.muted)
                .add_modifier(Modifier::BOLD),
        )
        .bottom_margin(0);

    let mut constraints = vec![
        Constraint::Length(agt_w),
        Constraint::Length(st_w),
        Constraint::Length(proj_w),
    ];
    if show_tmux {
        constraints.push(Constraint::Length(10));
    }
    if show_model {
        constraints.push(Constraint::Length(model_w));
    }
    constraints.extend([
        Constraint::Length(ctx_w),
        Constraint::Length(tok_w),
        Constraint::Length(cost_w),
        Constraint::Length(ram_w),
    ]);
    if show_age {
        constraints.push(Constraint::Length(6));
    }
    constraints.push(Constraint::Min(8));

    let col_count = constraints.len() as u16;
    let fixed_w: u16 = agt_w
        + st_w
        + proj_w
        + if show_tmux { 10 } else { 0 }
        + if show_model { model_w } else { 0 }
        + ctx_w
        + tok_w
        + cost_w
        + ram_w
        + if show_age { 6 } else { 0 }
        + col_count.saturating_sub(1);
    let summary_budget = (inner.width.saturating_sub(fixed_w) as usize).max(8);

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
            let prefix = if agt_w >= 5 {
                format!("  {branch_glyph}")
            } else {
                format!(" {branch_glyph}")
            };
            let mut cells = vec![
                Cell::from(prefix).style(Style::default().fg(theme.border)),
                Cell::from(sub.status.icon()).style(Style::default().fg(sub_color)),
                Cell::from(truncate_display_width(&sub.name, proj_w as usize))
                    .style(Style::default().fg(theme.muted)),
            ];
            if show_tmux {
                cells.push(Cell::from(""));
            }
            if show_model {
                cells.push(
                    Cell::from(truncate_display_width(
                        sub.model.as_deref().unwrap_or("—"),
                        model_w as usize,
                    ))
                    .style(Style::default().fg(theme.muted)),
                );
            }
            cells.extend([
                Cell::from(""),
                Cell::from(format_tokens(sub.tokens)).style(Style::default().fg(theme.muted)),
                Cell::from(subagent_cost_label(sub.cost.as_ref()))
                    .style(Style::default().fg(theme.warn)),
                Cell::from(""),
            ]);
            if show_age {
                cells.push(
                    Cell::from(sub.duration_ms.map(format_duration_ms).unwrap_or_default())
                        .style(Style::default().fg(theme.muted)),
                );
            }
            cells.push(
                Cell::from(truncate_display_width(
                    &format!("subagent · {} tool calls", sub.tool_calls),
                    summary_budget,
                ))
                .style(Style::default().fg(theme.muted)),
            );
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

        let proj_git = if mode == TableWidthMode::Full {
            match &s.git_branch {
                Some(b) => format!(
                    "{} {}",
                    truncate_display_width(&s.project_name, 11),
                    truncate_display_width(b, 8)
                ),
                None => truncate_display_width(&s.project_name, proj_w as usize),
            }
        } else {
            truncate_display_width(&s.project_name, proj_w as usize)
        };

        let cost_txt = if s.cost.pricing_matched {
            format_usd(s.cost.total_usd)
        } else {
            "~$?".to_string()
        };

        let summary_txt = truncate_display_width(s.display_summary(), summary_budget);

        let mut cells = vec![
            Cell::from(truncate_display_width(&badge_txt, agt_w as usize))
                .style(Style::default().fg(theme.accent)),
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
        if show_model {
            cells.push(Cell::from(truncate_display_width(
                &s.model,
                model_w as usize,
            )));
        }
        cells.extend([
            Cell::from(format!("{:3.0}%", s.context_percent))
                .style(Style::default().fg(Theme::grad_at(&theme.used_grad, s.context_percent))),
            Cell::from(format_tokens(s.total_tokens())),
            Cell::from(cost_txt).style(Style::default().fg(theme.warn)),
            Cell::from(format_bytes(s.memory.tree_bytes)),
        ]);
        if show_age {
            cells.push(
                Cell::from(format_age(snap.generated_at_ms, s.started_at_ms))
                    .style(Style::default().fg(theme.muted)),
            );
        }
        cells.push(Cell::from(summary_txt));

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

fn wrapped_line_count(lines: &[Line<'_>], width: u16) -> usize {
    let w = width.max(1) as usize;
    lines
        .iter()
        .map(|l| {
            let lw = l.width();
            if lw == 0 { 1 } else { lw.div_ceil(w) }
        })
        .sum()
}

/// Panel 8: Inline Tool-Call & Pending-Approval Peek / Chat / Timeline / File Audit pane.
fn render_detail_peek_pane(
    frame: &mut Frame<'_>,
    area: Rect,
    now_ms: u64,
    selected: Option<SessionRow<'_>>,
    state: &mut UiState,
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
        state.peek_max_scroll = 0;
        state.peek_scroll = 0;
        return;
    }

    let Some(selected) = selected else {
        state.peek_max_scroll = 0;
        state.peek_scroll = 0;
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
                    .map(format_duration_ms)
                    .unwrap_or_else(|| "—".into()),
            )),
        ];
        let total = wrapped_line_count(&lines, inner.width);
        let max_scroll = total
            .saturating_sub(inner.height as usize)
            .min(u16::MAX as usize) as u16;
        state.peek_max_scroll = max_scroll;
        state.peek_scroll = state.peek_scroll.min(max_scroll);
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
        DetailTab::Peek => {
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
        DetailTab::Timeline => {
            enum TimelineEvent<'a> {
                Chat(&'a crate::model::ChatEntry),
                Tool(&'a crate::model::ToolPeekEntry),
                File(&'a crate::model::FileAccess),
            }
            let mut events: Vec<(u64, TimelineEvent<'_>)> = Vec::new();
            for msg in &s.chat_tail {
                events.push((msg.timestamp_ms, TimelineEvent::Chat(msg)));
            }
            for tool in &s.tool_peek {
                events.push((tool.started_at_ms, TimelineEvent::Tool(tool)));
            }
            for fa in s.file_accesses.iter().rev().take(24) {
                events.push((fa.timestamp_ms, TimelineEvent::File(fa)));
            }
            events.sort_by_key(|(ts, _)| std::cmp::Reverse(*ts));

            if events.is_empty() {
                lines.push(Line::from(Span::styled(
                    " No timeline events recorded for this session yet.",
                    Style::default().fg(theme.muted),
                )));
            } else {
                for (ts, ev) in events.into_iter().take(48) {
                    let age = if ts > 0 {
                        format!("{:>6} ", format_age(now_ms, ts))
                    } else {
                        "     — ".to_string()
                    };
                    let mut spans = vec![Span::styled(
                        format!(" {age}"),
                        Style::default().fg(theme.muted),
                    )];
                    match ev {
                        TimelineEvent::Chat(msg) => {
                            let (tag, color) = match msg.role {
                                ChatRole::User => ("USER ", theme.accent),
                                ChatRole::Assistant => ("ASST ", theme.ok),
                                ChatRole::System => ("SYS  ", theme.muted),
                            };
                            spans.push(Span::styled(
                                tag,
                                Style::default().fg(color).add_modifier(Modifier::BOLD),
                            ));
                            spans.push(Span::styled(
                                msg.text.as_str(),
                                Style::default().fg(theme.fg),
                            ));
                        }
                        TimelineEvent::Tool(t) => {
                            let color = match t.state {
                                ToolPeekState::PendingApproval => theme.approval,
                                ToolPeekState::Running => theme.accent,
                                ToolPeekState::Succeeded => theme.ok,
                                ToolPeekState::Failed => theme.err,
                            };
                            spans.push(Span::styled(
                                format!("{} ", t.state.icon()),
                                Style::default().fg(color).add_modifier(Modifier::BOLD),
                            ));
                            spans.push(Span::styled(
                                format!("{} ", t.name),
                                Style::default().fg(theme.title),
                            ));
                            spans.push(Span::styled(
                                t.arg_preview.as_str(),
                                Style::default().fg(theme.fg),
                            ));
                        }
                        TimelineEvent::File(fa) => {
                            let op_color = match fa.op {
                                crate::model::FileAccessOp::Read => theme.accent,
                                crate::model::FileAccessOp::Write => theme.ok,
                                crate::model::FileAccessOp::Edit => theme.warn,
                                crate::model::FileAccessOp::Delete => theme.err,
                            };
                            spans.push(Span::styled(
                                format!("FILE [{}] ", fa.op.tag()),
                                Style::default().fg(op_color).add_modifier(Modifier::BOLD),
                            ));
                            spans.push(Span::styled(
                                fa.path.as_str(),
                                Style::default().fg(theme.fg),
                            ));
                        }
                    }
                    lines.push(Line::from(spans));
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

    let total = wrapped_line_count(&lines, inner.width);
    let max_scroll = total
        .saturating_sub(inner.height as usize)
        .min(u16::MAX as usize) as u16;
    state.peek_max_scroll = max_scroll;
    state.peek_scroll = state.peek_scroll.min(max_scroll);

    let para = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .scroll((state.peek_scroll, 0));
    frame.render_widget(para, inner);
}
