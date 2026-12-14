pub mod footer;
pub mod header;
pub mod overlays;
pub mod panels;
pub mod sessions;
pub mod state;
pub mod widgets;

use std::io::{self, Stdout, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{DisableMouseCapture, EnableMouseCapture, Event, EventStream};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use futures_util::StreamExt;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::{Frame, Terminal};
use tokio::sync::{mpsc, watch};

use crate::config::AppConfig;
use crate::error::AgentTopError;
use crate::jump::{JumpOutcome, JumpRegistry, JumpTarget};
use crate::model::Snapshot;
use crate::notify_bell::{ApprovalBellTracker, emit_bell_and_osc9};
use crate::sys::{ProcessTable, default_process_inspector};
use crate::theme::Theme;

use self::footer::render_footer;
use self::header::render_header;
use self::overlays::render_overlay;
use self::panels::{
    render_context_panel, render_mcp_panel, render_ports_panel, render_projects_panel,
    render_quota_panel, render_tokens_panel,
};
use self::sessions::render_sessions_and_peek;
use self::state::{NarrowTab, OrphanTargets, SessionRow, UiAction, UiState, orphan_targets};

/// RAII guard restoring terminal mode cleanly on exit or panic.
struct TerminalGuard {
    mouse: bool,
}

impl TerminalGuard {
    fn enter(mouse: bool) -> io::Result<Self> {
        enable_raw_mode()?;
        let mut out = io::stdout();
        execute!(out, EnterAlternateScreen)?;
        if mouse {
            execute!(out, EnableMouseCapture)?;
        }
        Ok(Self { mouse })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let mut out = io::stdout();
        if self.mouse {
            let _ = execute!(out, DisableMouseCapture);
        }
        let _ = execute!(out, LeaveAlternateScreen);
        let _ = disable_raw_mode();
        let _ = out.flush();
    }
}

/// Pure rendering entry point (used both by live TUI and `ratatui::backend::TestBackend` tests).
pub fn render_frame(
    frame: &mut Frame<'_>,
    snap: &Snapshot,
    state: &mut UiState,
    theme: &Theme,
    demo: bool,
) {
    let area = frame.area();
    state.sessions_table_inner = Rect::default();
    state.detail_pane_rect = Rect::default();
    state.narrow_tab_bar_rect = Rect::default();
    frame.render_widget(
        Paragraph::new("").style(Style::default().bg(theme.bg)),
        area,
    );

    // TooSmall guard (< 60 cols or < 18 rows)
    if area.width < 60 || area.height < 18 {
        let msg = Paragraph::new(vec![
            Line::from(""),
            Line::from(Span::styled(
                format!(
                    " swarmtop — terminal too small ({}x{})",
                    area.width, area.height
                ),
                Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                " Resize to at least 60x18 (100x30+ recommended) or press q.",
                Style::default().fg(theme.muted),
            )),
        ])
        .style(Style::default().bg(theme.bg).fg(theme.fg));
        frame.render_widget(msg, area);
        return;
    }

    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(10),
            Constraint::Length(1),
        ])
        .split(area);

    render_header(frame, root[0], snap, theme, demo);

    if area.width < 100 {
        render_narrow_body(frame, root[1], snap, state, theme, demo);
    } else {
        render_desktop_body(frame, root[1], snap, state, theme, demo);
    }

    render_footer(frame, root[2], snap, state, theme);
    render_overlay(frame, area, state, theme);
}

fn render_desktop_body(
    frame: &mut Frame<'_>,
    area: Rect,
    snap: &Snapshot,
    state: &mut UiState,
    theme: &Theme,
    demo: bool,
) {
    let show_ctx = state.panels.context;
    let mid_panels = visible_middle_panels(state);
    let show_mid = !mid_panels.is_empty();
    let show_sessions = state.panels.sessions;
    let loading = !demo && !state.has_collected && snap.sessions.is_empty() && snap.host.is_none();

    let mut v_constraints = Vec::new();
    if show_ctx {
        let ctx_h = (snap.sessions.len() as u16 + 2).clamp(4, 7);
        v_constraints.push(Constraint::Length(ctx_h));
    }
    if show_mid {
        v_constraints.push(Constraint::Length(8));
    }
    if show_sessions {
        v_constraints.push(Constraint::Min(8));
    }
    if v_constraints.is_empty() {
        v_constraints.push(Constraint::Min(8));
    }

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints(v_constraints)
        .split(area);

    let mut row_idx = 0usize;
    if show_ctx {
        render_context_panel(frame, rows[row_idx], snap, loading, theme);
        row_idx += 1;
    }

    if show_mid {
        let col_constraints: Vec<Constraint> = mid_panels
            .iter()
            .map(|_| Constraint::Ratio(1, mid_panels.len() as u32))
            .collect();
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints(col_constraints)
            .split(rows[row_idx]);
        for (i, panel_id) in mid_panels.iter().enumerate() {
            match panel_id {
                2 => render_quota_panel(frame, cols[i], snap, theme),
                3 => render_tokens_panel(frame, cols[i], snap, theme),
                4 => render_projects_panel(frame, cols[i], snap, theme),
                5 => render_ports_panel(frame, cols[i], snap, theme),
                7 => render_mcp_panel(frame, cols[i], snap, theme),
                _ => {}
            }
        }
        row_idx += 1;
    }

    if show_sessions && row_idx < rows.len() {
        render_sessions_and_peek(frame, rows[row_idx], snap, state, loading, theme);
    }
}

fn render_narrow_body(
    frame: &mut Frame<'_>,
    area: Rect,
    snap: &Snapshot,
    state: &mut UiState,
    theme: &Theme,
    demo: bool,
) {
    let loading = !demo && !state.has_collected && snap.sessions.is_empty() && snap.host.is_none();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(8)])
        .split(area);
    state.narrow_tab_bar_rect = chunks[0];

    let tab_style = |active: bool| {
        if active {
            Style::default()
                .bg(theme.sel_bg)
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.muted)
        }
    };

    let tab_bar = Paragraph::new(Line::from(vec![
        Span::raw(" "),
        Span::styled(" [W]ork ", tab_style(state.narrow_tab == NarrowTab::Work)),
        Span::raw(" "),
        Span::styled(" [U]sage ", tab_style(state.narrow_tab == NarrowTab::Usage)),
        Span::raw(" "),
        Span::styled(
            " [S]ystem ",
            tab_style(state.narrow_tab == NarrowTab::System),
        ),
        Span::styled(
            format!("  zoom:{:+} (+/-)", state.narrow_zoom),
            Style::default().fg(theme.muted),
        ),
    ]))
    .style(Style::default().bg(theme.bg));
    frame.render_widget(tab_bar, chunks[0]);

    let body = chunks[1];
    match state.narrow_tab {
        NarrowTab::Work => {
            render_sessions_and_peek(frame, body, snap, state, loading, theme);
        }
        NarrowTab::Usage => {
            let ctx_h = (7i16 + state.narrow_zoom as i16).clamp(4, 12) as u16;
            let split = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(ctx_h),
                    Constraint::Length(7),
                    Constraint::Min(6),
                ])
                .split(body);
            render_context_panel(frame, split[0], snap, loading, theme);
            render_quota_panel(frame, split[1], snap, theme);
            render_tokens_panel(frame, split[2], snap, theme);
        }
        NarrowTab::System => {
            let split = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Ratio(1, 3),
                    Constraint::Ratio(1, 3),
                    Constraint::Ratio(1, 3),
                ])
                .split(body);
            render_projects_panel(frame, split[0], snap, theme);
            render_ports_panel(frame, split[1], snap, theme);
            render_mcp_panel(frame, split[2], snap, theme);
        }
    }
}

fn visible_middle_panels(state: &UiState) -> Vec<u8> {
    let mut out = Vec::new();
    if state.panels.quota {
        out.push(2);
    }
    if state.panels.tokens {
        out.push(3);
    }
    if state.panels.projects {
        out.push(4);
    }
    if state.panels.ports {
        out.push(5);
    }
    if state.panels.mcp {
        out.push(7);
    }
    out
}

pub struct TuiRunOptions<'a> {
    pub config: AppConfig,
    pub config_path: &'a Path,
    pub theme_override: Option<&'a str>,
    pub bell_override: Option<bool>,
    pub mouse: bool,
    pub exit_on_jump: bool,
    pub demo: bool,
}

/// Run the full event-driven async TUI loop (`EventStream` + `watch::Receiver<Arc<Snapshot>>`).
/// ZERO disk I/O, ZERO SQLite queries, and ZERO process forks execute on this loop!
pub async fn run_tui(
    mut opts: TuiRunOptions<'_>,
    mut snap_rx: watch::Receiver<Arc<Snapshot>>,
    manual_refresh_tx: Option<mpsc::Sender<()>>,
    config_tx: Option<watch::Sender<AppConfig>>,
    stop_tx: Option<watch::Sender<bool>>,
) -> Result<(), AgentTopError> {
    let mut state = UiState::from_config(&opts.config, opts.theme_override, opts.bell_override);
    state.has_collected = opts.demo;
    let mut theme = Theme::by_name(&state.theme_name)?;
    let mut bell_tracker = ApprovalBellTracker::new();
    let jump_registry = Arc::new(JumpRegistry::new());

    // Install panic hook restoring terminal cleanly before entering raw mode
    let mouse_flag = opts.mouse;
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let mut out = io::stdout();
        if mouse_flag {
            let _ = execute!(out, DisableMouseCapture);
        }
        let _ = execute!(out, LeaveAlternateScreen);
        let _ = disable_raw_mode();
        let _ = out.flush();
        prev_hook(info);
    }));

    let _guard = TerminalGuard::enter(opts.mouse)?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    let mut events = EventStream::new();
    let mut anim_timer = tokio::time::interval(Duration::from_millis(250));
    anim_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    #[cfg(unix)]
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    #[cfg(unix)]
    let mut sighup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?;

    let mut current_snap = snap_rx.borrow().clone();
    bell_tracker.observe(&current_snap);

    // Initial draw
    draw_tui(&mut terminal, &current_snap, &mut state, &theme, opts.demo)?;

    loop {
        let has_active = current_snap.aggregate.active_sessions > 0;
        let mut action = UiAction::None;

        #[cfg(unix)]
        tokio::select! {
            _ = sigterm.recv() => {
                action = UiAction::Quit;
            }
            _ = sighup.recv() => {
                action = UiAction::Quit;
            }
            maybe_ev = events.next() => {
                match maybe_ev {
                    Some(Ok(Event::Key(key))) => {
                        action = state.handle_key(key, &current_snap);
                        if theme.name != state.theme_name
                            && let Ok(t) = Theme::by_name(&state.theme_name)
                        {
                            theme = t;
                        }
                    }
                    Some(Ok(Event::Mouse(mouse))) => {
                        action = state.handle_mouse(mouse, &current_snap);
                        if theme.name != state.theme_name
                            && let Ok(t) = Theme::by_name(&state.theme_name)
                        {
                            theme = t;
                        }
                    }
                    Some(Ok(Event::Resize(_, _))) => {}
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => {
                        action = UiAction::Quit;
                    }
                }
            }
            changed = snap_rx.changed() => {
                if changed.is_ok() {
                    state.has_collected = true;
                    let previous_snap = std::mem::replace(&mut current_snap, snap_rx.borrow().clone());
                    let previous = state.selected_row(&previous_snap);
                    state.reconcile_selection(&current_snap, previous);

                    let alerts = bell_tracker.observe(&current_snap);
                    if state.bell_enabled {
                        for alert in &alerts {
                            let _ = emit_bell_and_osc9(
                                terminal.backend_mut(),
                                alert,
                                opts.config.tmux_passthrough,
                            );
                        }
                    }
                }
            }
            _ = anim_timer.tick(), if has_active => {
                state.anim_frame = state.anim_frame.wrapping_add(1);
            }
        }

        #[cfg(not(unix))]
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                action = UiAction::Quit;
            }
            maybe_ev = events.next() => {
                match maybe_ev {
                    Some(Ok(Event::Key(key))) => {
                        action = state.handle_key(key, &current_snap);
                        if theme.name != state.theme_name
                            && let Ok(t) = Theme::by_name(&state.theme_name)
                        {
                            theme = t;
                        }
                    }
                    Some(Ok(Event::Mouse(mouse))) => {
                        action = state.handle_mouse(mouse, &current_snap);
                        if theme.name != state.theme_name
                            && let Ok(t) = Theme::by_name(&state.theme_name)
                        {
                            theme = t;
                        }
                    }
                    Some(Ok(Event::Resize(_, _))) => {}
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => {
                        action = UiAction::Quit;
                    }
                }
            }
            changed = snap_rx.changed() => {
                if changed.is_ok() {
                    state.has_collected = true;
                    let previous_snap = std::mem::replace(&mut current_snap, snap_rx.borrow().clone());
                    let previous = state.selected_row(&previous_snap);
                    state.reconcile_selection(&current_snap, previous);

                    let alerts = bell_tracker.observe(&current_snap);
                    if state.bell_enabled {
                        for alert in &alerts {
                            let _ = emit_bell_and_osc9(
                                terminal.backend_mut(),
                                alert,
                                opts.config.tmux_passthrough,
                            );
                        }
                    }
                }
            }
            _ = anim_timer.tick(), if has_active => {
                state.anim_frame = state.anim_frame.wrapping_add(1);
            }
        }

        match action {
            UiAction::None => {}
            UiAction::Quit => break,
            UiAction::ManualRefresh => {
                if let Some(tx) = &manual_refresh_tx {
                    let _ = tx.try_send(());
                }
            }
            UiAction::SaveConfig => {
                state.apply_to_config(&mut opts.config);
                if let Some(tx) = &config_tx {
                    let _ = tx.send(opts.config.clone());
                }
                if let Err(e) = opts.config.save_preserving_comments(opts.config_path) {
                    state.status_message = Some(format!("Config save failed: {e}"));
                }
            }
            UiAction::JumpSelected => {
                if let Some(sel) = state.selected_session(&current_snap) {
                    let target = JumpTarget::from_session(sel);
                    let outcome = perform_jump_async(Arc::clone(&jump_registry), target).await;
                    if apply_jump_outcome(&mut state, outcome) && opts.exit_on_jump {
                        break;
                    }
                }
            }
            UiAction::JumpLastBell => {
                let visible = state.visible_sessions(&current_snap);
                let owned: Vec<_> = visible.iter().map(|s| (*s).clone()).collect();
                if let Some(idx) = bell_tracker.find_session_index(&owned) {
                    state
                        .reconcile_selection(&current_snap, Some(SessionRow::Session(&owned[idx])));
                    let target = JumpTarget::from_session(&owned[idx]);
                    let outcome = perform_jump_async(Arc::clone(&jump_registry), target).await;
                    if apply_jump_outcome(&mut state, outcome) && opts.exit_on_jump {
                        break;
                    }
                } else {
                    state.status_message = Some("No ringing approval session".into());
                }
            }
            UiAction::KillPid {
                pid,
                expected_start_ms,
            } => {
                if opts.demo {
                    state.status_message = Some(format!("Demo mode: skipped kill PID {pid}"));
                } else {
                    let res = tokio::task::spawn_blocking(move || {
                        let mut insp = default_process_inspector();
                        let table = insp.snapshot_processes();
                        insp.kill_pid(pid, expected_start_ms, &table)
                    })
                    .await;
                    match res {
                        Ok(Ok(())) => {
                            state.status_message = Some(format!("Sent SIGTERM to PID {pid}"));
                            if let Some(tx) = &manual_refresh_tx {
                                let _ = tx.try_send(());
                            }
                        }
                        Ok(Err(e)) => {
                            state.status_message = Some(format!("Kill refused: {e}"));
                        }
                        Err(e) => {
                            state.status_message = Some(format!("Kill task error: {e}"));
                        }
                    }
                }
            }
            UiAction::KillOrphans(targets) => {
                if opts.demo {
                    state.status_message = Some("Demo mode: skipped orphan kill".into());
                } else {
                    let snapshots = snap_rx.clone();
                    let requested = targets.len();
                    let res = tokio::task::spawn_blocking(move || {
                        let mut insp = default_process_inspector();
                        let table = insp.snapshot_processes();
                        let latest = Arc::clone(&snapshots.borrow());
                        terminate_confirmed_orphans(targets, &latest, &table, |pid, start_ms| {
                            insp.kill_pid(pid, start_ms, &table).is_ok()
                        })
                    })
                    .await;
                    state.status_message = Some(match res {
                        Ok(Some(n)) => {
                            if let Some(tx) = &manual_refresh_tx {
                                let _ = tx.try_send(());
                            }
                            format!("Termination requested for {n} of {requested} orphan processes")
                        }
                        Ok(None) => "Orphan processes changed; press X to review again".into(),
                        Err(e) => format!("Orphan kill task error: {e}"),
                    });
                }
            }
        }

        draw_tui(&mut terminal, &current_snap, &mut state, &theme, opts.demo)?;
    }

    if let Some(tx) = stop_tx {
        let _ = tx.send(true);
    }
    Ok(())
}

fn terminate_confirmed_orphans(
    targets: OrphanTargets,
    latest: &Snapshot,
    table: &ProcessTable,
    mut terminate: impl FnMut(u32, u64) -> bool,
) -> Option<usize> {
    if targets != orphan_targets(latest) {
        return None;
    }

    // Orphan provenance uses OS start times, not approximate session timestamps.
    Some(
        targets
            .into_iter()
            .filter(|&(pid, start)| {
                table.get(pid).is_some_and(|p| p.start_time_ms == start) && terminate(pid, start)
            })
            .count(),
    )
}

fn draw_tui(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    snap: &Snapshot,
    state: &mut UiState,
    theme: &Theme,
    demo: bool,
) -> io::Result<()> {
    terminal.draw(|frame| render_frame(frame, snap, state, theme, demo))?;
    Ok(())
}

async fn perform_jump_async(registry: Arc<JumpRegistry>, target: JumpTarget) -> JumpOutcome {
    let join = tokio::task::spawn_blocking(move || registry.jump(&target));
    match tokio::time::timeout(Duration::from_secs(2), join).await {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(e)) => JumpOutcome::Failed {
            via: "jump",
            reason: e.to_string(),
        },
        Err(_) => JumpOutcome::Failed {
            via: "jump",
            reason: "Jump timed out after 2s".into(),
        },
    }
}

fn apply_jump_outcome(state: &mut UiState, outcome: JumpOutcome) -> bool {
    match outcome {
        JumpOutcome::Jumped { via, detail } => {
            state.status_message = Some(format!("Jumped via {via}: {detail}"));
            true
        }
        JumpOutcome::NotApplicable => {
            state.status_message =
                Some("Jump unavailable: not hosted by cmux/tmux/WezTerm/iTerm2".into());
            false
        }
        JumpOutcome::Failed { via, reason } => {
            state.status_message = Some(format!("Jump via {via} failed: {reason}"));
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::OrphanPort;
    use crate::sys::ProcessInfo;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn snapshot(listeners: &[(u32, u64, u16)]) -> Snapshot {
        let mut snap = Snapshot::empty(1000);
        snap.orphan_ports = listeners
            .iter()
            .map(|&(pid, process_start_ms, port)| OrphanPort {
                pid,
                process_start_ms,
                port,
                command: String::new(),
                last_project_name: String::new(),
                orphaned_since_ms: 0,
            })
            .collect();
        snap
    }

    fn confirm(opened: &Snapshot, refreshed: &Snapshot) -> OrphanTargets {
        let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        let mut state = UiState::from_config(&AppConfig::default(), None, None);
        state.handle_key(key('X'), opened);
        let UiAction::KillOrphans(targets) = state.handle_key(key('y'), refreshed) else {
            panic!("expected confirmation");
        };
        targets
    }

    #[test]
    fn orphan_confirmation_refuses_replaced_disjoint_or_expanded_target_sets() {
        let opened = snapshot(&[(42, 1000, 8000)]);
        for latest in [
            snapshot(&[]),
            snapshot(&[(43, 1000, 8000)]),
            snapshot(&[(42, 1001, 8000)]),
            snapshot(&[(42, 1000, 8000), (43, 1000, 9000)]),
        ] {
            let targets = confirm(&opened, &latest);
            assert_eq!(
                terminate_confirmed_orphans(
                    targets,
                    &latest,
                    &ProcessTable::default(),
                    |_, _| panic!("stale confirmation")
                ),
                None
            );
        }
    }

    #[test]
    fn orphan_confirmation_deduplicates_ports_and_skips_reused_live_pid() {
        let opened = snapshot(&[(42, 1000, 8000), (42, 1000, 8001), (43, 2000, 9000)]);
        let latest = snapshot(&[(43, 2000, 9000), (42, 1000, 8001)]);
        let process = |pid, start_time_ms| ProcessInfo {
            pid,
            start_time_ms,
            ppid: 0,
            uid: None,
            comm: String::new(),
            exe: String::new(),
            cmdline: String::new(),
            cwd: String::new(),
            rss_bytes: 0,
            tty: None,
        };
        let table = ProcessTable::from_processes(vec![process(42, 1000), process(43, 2001)]);
        let mut calls = Vec::new();
        assert_eq!(
            terminate_confirmed_orphans(
                confirm(&opened, &latest),
                &latest,
                &table,
                |pid, start| {
                    calls.push((pid, start));
                    true
                }
            ),
            Some(1)
        );
        assert_eq!(calls, [(42, 1000)]);
    }
}
