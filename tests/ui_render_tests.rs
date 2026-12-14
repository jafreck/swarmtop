use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use swarmtop::config::AppConfig;
use swarmtop::demo::build_demo_snapshot;
use swarmtop::error::SysError;
use swarmtop::model::{CostBreakdown, SessionStatus, Snapshot, SubagentInfo};
use swarmtop::sys::{ProcessInfo, ProcessTable, validate_kill_safety};
use swarmtop::theme::{THEME_NAMES, Theme};
use swarmtop::ui::render_frame;
use swarmtop::ui::state::{ActiveModal, DetailTab, NarrowTab, SortColumn, UiAction, UiState};

fn render_to_string(width: u16, height: u16, theme_name: &str, state: &mut UiState) -> String {
    let snap = build_demo_snapshot(2000);
    render_snapshot_to_string(width, height, theme_name, &snap, state)
}

fn render_snapshot_to_string(
    width: u16,
    height: u16,
    theme_name: &str,
    snap: &Snapshot,
    state: &mut UiState,
) -> String {
    let theme = Theme::by_name(theme_name).unwrap();
    let backend = TestBackend::new(width, height);
    let mut term = Terminal::new(backend).unwrap();
    term.draw(|f| render_frame(f, snap, state, &theme, true))
        .unwrap();

    let buf = term.backend().buffer();
    let mut out = String::new();
    for y in 0..height {
        for x in 0..width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

#[test]
fn renders_demo_across_all_12_themes_without_panic() {
    let cfg = AppConfig::default();
    assert_eq!(THEME_NAMES.len(), 12);
    for &name in &THEME_NAMES {
        let mut state = UiState::from_config(&cfg, Some(name), None);
        let rendered = render_to_string(140, 45, name, &mut state);
        assert!(rendered.contains("swarmtop"), "theme {name} missing header");
        assert!(
            rendered.contains("ironmill"),
            "theme {name} missing session"
        );
    }
}

#[test]
fn renders_responsive_breakpoints_desktop_standard_narrow_and_toosmall() {
    let cfg = AppConfig::default();
    let mut state = UiState::from_config(&cfg, Some("btop"), None);

    // 140x45 Desktop: Tmux column + Pending Approval Peek + USD/cache savings + schema drift badge
    let desktop = render_to_string(140, 45, "btop", &mut state);
    assert!(desktop.contains("TMUX"));
    assert!(desktop.contains("PENDING APPROVAL"));
    assert!(desktop.contains("saved"));
    assert!(desktop.contains("schema drift"));

    // 100x30 Standard desktop (no TMUX column below 140 cols)
    let standard = render_to_string(100, 30, "catppuccin", &mut state);
    assert!(standard.contains("sessions"));
    assert!(!standard.contains("TMUX"));

    // 80x24 Narrow mode with tabs & zoom
    state.narrow_tab = NarrowTab::Usage;
    let narrow = render_to_string(80, 24, "tokyo-night", &mut state);
    assert!(narrow.contains("[W]ork"));
    assert!(narrow.contains("[U]sage"));
    assert!(narrow.contains("[S]ystem"));

    // 50x15 TooSmall guard
    let tiny = render_to_string(50, 15, "btop", &mut state);
    assert!(tiny.contains("terminal too small"));
}

#[test]
fn keybindings_overlays_and_release_filtering() {
    let snap = build_demo_snapshot(2000);
    let cfg = AppConfig::default();
    let mut state = UiState::from_config(&cfg, Some("btop"), None);

    let press = |code| KeyEvent::new(code, KeyModifiers::NONE);

    // Release events MUST be ignored (Windows double-toggle fix, Amendment #8)
    let mut rel = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE);
    rel.kind = KeyEventKind::Release;
    state.handle_key(rel, &snap);
    assert_eq!(state.sort, SortColumn::StatusRecent);

    // Sort cycle
    state.handle_key(press(KeyCode::Char('s')), &snap);
    assert_eq!(state.sort, SortColumn::CostDesc);

    // Navigation
    state.handle_key(press(KeyCode::Char('j')), &snap);
    assert_eq!(state.selected, 1);
    state.handle_key(press(KeyCode::Char('k')), &snap);
    assert_eq!(state.selected, 0);

    // Detail tabs (Timeline / Files / Peek)
    state.handle_key(press(KeyCode::Char('f')), &snap);
    assert_eq!(state.detail_tab, DetailTab::Files);
    state.handle_key(press(KeyCode::Char('l')), &snap);
    assert_eq!(state.detail_tab, DetailTab::Timeline);

    // Filter mode
    state.handle_key(press(KeyCode::Char('/')), &snap);
    state.handle_key(press(KeyCode::Char('c')), &snap);
    state.handle_key(press(KeyCode::Char('o')), &snap);
    state.handle_key(press(KeyCode::Enter), &snap);
    assert_eq!(state.filter_text, "co");
    state.handle_key(press(KeyCode::Esc), &snap);
    assert!(state.filter_text.is_empty());

    // Modals: View, Theme (preview + Esc revert), Help, Kill-confirm & cancel
    state.handle_key(press(KeyCode::Char('v')), &snap);
    assert_eq!(state.modal, ActiveModal::View);
    state.handle_key(press(KeyCode::Esc), &snap);

    state.handle_key(press(KeyCode::Char('t')), &snap);
    assert!(matches!(state.modal, ActiveModal::Theme { .. }));
    state.handle_key(press(KeyCode::Down), &snap);
    assert_eq!(state.theme_name, "dracula");
    state.handle_key(press(KeyCode::Esc), &snap);
    assert_eq!(state.theme_name, "btop");

    state.handle_key(press(KeyCode::Char('?')), &snap);
    assert_eq!(state.modal, ActiveModal::Help);
    state.handle_key(press(KeyCode::Esc), &snap);

    state.handle_key(press(KeyCode::Char('x')), &snap);
    assert!(matches!(
        state.modal,
        ActiveModal::ConfirmKillSession { .. }
    ));
    let act = state.handle_key(press(KeyCode::Char('n')), &snap);
    assert_eq!(act, UiAction::None);
    assert_eq!(state.modal, ActiveModal::None);

    // Bell jump action
    assert_eq!(
        state.handle_key(press(KeyCode::Char('b')), &snap),
        UiAction::JumpLastBell
    );
}

#[test]
fn standard_navigation_and_function_keys() {
    let mut snap = build_demo_snapshot(2000);
    let mut state = UiState::from_config(&AppConfig::default(), None, None);
    let press = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let last = state.visible_rows(&snap).len() - 1;
    for (code, expected) in [
        (KeyCode::End, last),
        (KeyCode::Home, 0),
        (KeyCode::Char('G'), last),
        (KeyCode::Char('g'), 0),
    ] {
        state.peek_scroll = 5;
        state.handle_key(press(code), &snap);
        assert_eq!(state.selected, expected);
        assert_eq!(state.peek_scroll, 0);
    }

    state.handle_key(press(KeyCode::F(1)), &snap);
    assert_eq!(state.modal, ActiveModal::Help);
    state.handle_key(press(KeyCode::F(1)), &snap);
    assert_eq!(state.modal, ActiveModal::None);
    assert_eq!(
        state.handle_key(press(KeyCode::F(5)), &snap),
        UiAction::ManualRefresh
    );

    state.handle_key(press(KeyCode::Char('/')), &snap);
    state.handle_key(press(KeyCode::Char('q')), &snap);
    assert_eq!(state.filter_text, "q");
    for key in [
        press(KeyCode::F(10)),
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
    ] {
        assert_eq!(state.handle_key(key, &snap), UiAction::Quit);
    }
    state.handle_key(press(KeyCode::Esc), &snap);
    snap.sessions.clear();
    state.handle_key(press(KeyCode::End), &snap);
    assert_eq!(state.selected, 0);
}

#[test]
fn orphan_dialog_displays_frozen_process_count_not_refreshed_port_count() {
    let mut snap = build_demo_snapshot(5_000_000);
    let mut another_port = snap.orphan_ports[0].clone();
    another_port.port += 1;
    snap.orphan_ports.push(another_port);
    let mut state = UiState::from_config(&AppConfig::default(), None, None);
    state.handle_key(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::NONE), &snap);

    snap.orphan_ports[1].pid += 1;
    let rendered = render_snapshot_to_string(140, 45, "btop", &snap, &mut state);
    assert!(rendered.contains("Terminate 1 orphan"));
}

#[test]
fn modal_cancellation_and_safe_confirmation_defaults() {
    let snap = build_demo_snapshot(5_000_000);
    let mut state = UiState::from_config(&AppConfig::default(), None, None);
    let press = |code| KeyEvent::new(code, KeyModifiers::NONE);

    state.handle_key(press(KeyCode::Char('t')), &snap);
    state.handle_key(press(KeyCode::End), &snap);
    assert_eq!(state.theme_name, THEME_NAMES[THEME_NAMES.len() - 1]);
    state.handle_key(press(KeyCode::Home), &snap);
    assert_eq!(state.theme_name, THEME_NAMES[0]);
    state.handle_key(press(KeyCode::Down), &snap);
    state.handle_key(press(KeyCode::Char('q')), &snap);
    assert_eq!(state.theme_name, AppConfig::default().theme);
    assert_eq!(state.modal, ActiveModal::None);

    for code in [KeyCode::Char('v'), KeyCode::Char('c'), KeyCode::F(1)] {
        state.handle_key(press(code), &snap);
        state.handle_key(press(KeyCode::Char('q')), &snap);
        assert_eq!(state.modal, ActiveModal::None);
    }
    for open in [KeyCode::Char('x'), KeyCode::Char('X')] {
        for cancel in [KeyCode::Enter, KeyCode::Esc, KeyCode::Char('q')] {
            state.handle_key(press(open), &snap);
            assert_ne!(state.modal, ActiveModal::None);
            let modified_yes = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::ALT);
            assert_eq!(state.handle_key(modified_yes, &snap), UiAction::None);
            assert_ne!(state.modal, ActiveModal::None);
            assert_eq!(state.handle_key(press(cancel), &snap), UiAction::None);
            assert_eq!(state.modal, ActiveModal::None);
        }
    }
}

#[test]
fn navigation_scrolls_every_parent_and_subagent_into_view() {
    let mut snap = build_demo_snapshot(2000);
    let parent = snap.sessions[0].clone();
    snap.sessions = (0..12)
        .map(|i| {
            let mut session = parent.clone();
            session.session_id = format!("parent-{i:02}");
            session.project_name = format!("root-{i:02}");
            session.pid = 1000 + i;
            session.status = SessionStatus::Executing;
            session.last_activity_ms = 1;
            session.subagents.clear();
            session
        })
        .collect();
    snap.sessions[0].subagents = (0..30)
        .map(|i| SubagentInfo {
            id: format!("child-{i:02}"),
            name: format!("child-{i:02}"),
            model: None,
            status: SessionStatus::Executing,
            tokens: 1,
            cost: None,
            tool_calls: 1,
            duration_ms: None,
        })
        .collect();
    let press = |code| KeyEvent::new(code, KeyModifiers::NONE);

    for (width, height) in [(140, 20), (80, 18)] {
        let mut state = UiState::from_config(&AppConfig::default(), None, None);
        state.panels.peek = false;
        let row_count = state.visible_rows(&snap).len();
        for index in 0..row_count {
            assert_eq!(state.selected, index);
            let row = state.selected_row(&snap).unwrap();
            let name = row
                .subagent()
                .map(|agent| &agent.name)
                .unwrap_or(&row.session().project_name);
            let rendered = render_snapshot_to_string(width, height, "btop", &snap, &mut state);
            assert!(
                rendered.contains(name),
                "Selected {name} is offscreen at {width}x{height}"
            );
            state.handle_key(press(KeyCode::Down), &snap);
        }
        assert!(state.session_table.offset() > 0);
        for index in (0..row_count).rev() {
            assert_eq!(state.selected, index);
            let row = state.selected_row(&snap).unwrap();
            let name = row
                .subagent()
                .map(|agent| &agent.name)
                .unwrap_or(&row.session().project_name);
            assert!(
                render_snapshot_to_string(width, height, "btop", &snap, &mut state).contains(name)
            );
            state.handle_key(press(KeyCode::Up), &snap);
        }
        assert_eq!(state.session_table.offset(), 0);
        state.handle_key(press(KeyCode::End), &snap);
        let resized = render_snapshot_to_string(80, 18, "btop", &snap, &mut state);
        assert!(resized.contains("root-11"), "{resized}");
        assert!(render_snapshot_to_string(140, 45, "btop", &snap, &mut state).contains("root-11"));
        state.handle_key(press(KeyCode::Char('/')), &snap);
        for c in "root-02".chars() {
            state.handle_key(press(KeyCode::Char(c)), &snap);
        }
        state.handle_key(press(KeyCode::Enter), &snap);
        assert!(
            render_snapshot_to_string(width, height, "btop", &snap, &mut state).contains("root-02")
        );
        assert_eq!(state.selected, 0);
    }
}

#[test]
fn completed_subagent_filter_preserves_unfinished_rows_and_selection() {
    let mut snap = build_demo_snapshot(2000);
    snap.sessions.truncate(1);
    snap.sessions[0].subagents = [
        SessionStatus::Done,
        SessionStatus::Executing,
        SessionStatus::Waiting,
        SessionStatus::WaitingForApproval,
        SessionStatus::RateLimited,
        SessionStatus::Error,
        SessionStatus::Unknown,
    ]
    .into_iter()
    .map(|status| SubagentInfo {
        id: status.label().into(),
        name: format!("child-{}", status.label()),
        status,
        model: None,
        tokens: 1,
        cost: None,
        tool_calls: 1,
        duration_ms: None,
    })
    .collect();
    let mut state = UiState::from_config(&AppConfig::default(), None, None);
    let press = |code| KeyEvent::new(code, KeyModifiers::NONE);
    assert_eq!(state.visible_rows(&snap).len(), 8);
    state.selected = 3;
    assert_eq!(
        state.handle_key(press(KeyCode::Char('d')), &snap),
        UiAction::SaveConfig
    );
    assert_eq!(
        state
            .selected_row(&snap)
            .unwrap()
            .subagent()
            .unwrap()
            .status,
        SessionStatus::Waiting
    );
    let rows = state.visible_rows(&snap);
    assert_eq!(rows.len(), 7);
    assert!(
        rows.iter()
            .filter_map(|row| row.subagent())
            .all(|agent| agent.status != SessionStatus::Done)
    );
    state.panels.peek = false;
    let rendered = render_snapshot_to_string(140, 45, "btop", &snap, &mut state);
    assert!(!rendered.contains("child-Done"));
    assert!(rendered.contains("child-Waiting"));
    state.handle_key(press(KeyCode::Char('d')), &snap);
    state.selected = 1;
    state.handle_key(press(KeyCode::Char('d')), &snap);
    assert_eq!(
        state.selected, 0,
        "Hiding the selected completed child selects its parent"
    );

    state.handle_key(press(KeyCode::Char('c')), &snap);
    state.handle_key(press(KeyCode::End), &snap);
    assert_eq!(state.modal, ActiveModal::Config { cursor: 6 });
    assert_eq!(
        state.handle_key(press(KeyCode::Enter), &snap),
        UiAction::SaveConfig
    );
    assert!(!state.hide_completed_subagents);
    state.handle_key(press(KeyCode::Esc), &snap);
    state.selected = 2;
    state.handle_key(press(KeyCode::Char('T')), &snap);
    assert_eq!(state.selected, 0);
    assert_eq!(state.visible_rows(&snap).len(), 1);
}

#[test]
fn subagent_selection_survives_refresh_and_does_not_kill_parent() {
    let mut snap = build_demo_snapshot(2000);
    snap.sessions.truncate(1);
    let mut state = UiState::from_config(&AppConfig::default(), None, None);
    let press = |code| KeyEvent::new(code, KeyModifiers::NONE);
    state.handle_key(press(KeyCode::Down), &snap);
    let selected = state.selected_row(&snap).unwrap();
    let agent = selected.subagent().unwrap();
    let rendered = render_snapshot_to_string(140, 45, "btop", &snap, &mut state);
    assert!(rendered.contains(&format!("Subagent: {}", agent.name)));
    assert_eq!(
        state.selected_session(&snap).unwrap().session_id,
        snap.sessions[0].session_id
    );
    assert_eq!(
        state.handle_key(press(KeyCode::Enter), &snap),
        UiAction::JumpSelected
    );
    assert_eq!(
        state.handle_key(press(KeyCode::Char('x')), &snap),
        UiAction::None
    );
    assert_eq!(state.modal, ActiveModal::None);
    assert!(
        state
            .status_message
            .as_deref()
            .unwrap()
            .contains("no independent PID")
    );
    let mut refreshed = snap.clone();
    let mut added = agent.clone();
    added.id = "new-child".into();
    refreshed.sessions[0].subagents.insert(0, added);
    state.reconcile_selection(&refreshed, Some(selected));
    assert_eq!(state.selected, 2);
    assert_eq!(
        state
            .selected_row(&refreshed)
            .unwrap()
            .subagent()
            .unwrap()
            .id,
        agent.id
    );
    state.reconcile_selection(
        &refreshed,
        Some(swarmtop::ui::state::SessionRow::Session(&snap.sessions[0])),
    );
    assert_eq!(
        state.selected, 0,
        "Bell jumps select the parent row, not its first child"
    );
    state.selected = 1;
    let previous_child = state.selected_row(&snap);
    refreshed.sessions[0].subagents.clear();
    state.reconcile_selection(&refreshed, previous_child);
    assert_eq!(state.selected, 0);
    assert_eq!(
        state.handle_key(press(KeyCode::Char('x')), &refreshed),
        UiAction::None
    );
    assert!(matches!(
        state.modal,
        ActiveModal::ConfirmKillSession { .. }
    ));
}

#[test]
fn subagent_spend_is_rendered_and_unavailable_cost_is_not_zero() {
    let mut snap = build_demo_snapshot(2000);
    snap.sessions.truncate(1);
    snap.sessions[0].subagents[0].cost = Some(CostBreakdown {
        total_usd: 1.23,
        pricing_matched: true,
        ..Default::default()
    });
    let mut state = UiState::from_config(&AppConfig::default(), None, None);
    state.selected = 1;
    let rendered = render_snapshot_to_string(140, 45, "btop", &snap, &mut state);
    assert!(rendered.contains("Cost: $1.23"));
    snap.sessions[0].subagents[0].cost = None;
    let rendered = render_snapshot_to_string(140, 45, "btop", &snap, &mut state);
    assert!(rendered.contains("Cost: —"));
}

#[test]
fn kill_safety_guardrails_reject_protected_and_reused_pids() {
    let me = std::process::id();
    let table = ProcessTable::from_processes(vec![
        ProcessInfo {
            pid: 1,
            ppid: 0,
            uid: None,
            start_time_ms: 1000,
            comm: "init".into(),
            exe: String::new(),
            cmdline: String::new(),
            cwd: String::new(),
            rss_bytes: 0,
            tty: None,
        },
        ProcessInfo {
            pid: 500,
            ppid: 1,
            uid: None,
            start_time_ms: 2000,
            comm: "parent-shell".into(),
            exe: String::new(),
            cmdline: String::new(),
            cwd: String::new(),
            rss_bytes: 0,
            tty: None,
        },
        ProcessInfo {
            pid: me,
            ppid: 500,
            uid: None,
            start_time_ms: 3000,
            comm: "swarmtop".into(),
            exe: String::new(),
            cmdline: String::new(),
            cwd: String::new(),
            rss_bytes: 0,
            tty: None,
        },
        ProcessInfo {
            pid: 9999,
            ppid: 1,
            uid: None,
            start_time_ms: 50_000,
            comm: "claude".into(),
            exe: String::new(),
            cmdline: String::new(),
            cwd: String::new(),
            rss_bytes: 0,
            tty: None,
        },
    ]);

    assert!(matches!(
        validate_kill_safety(1, 1000, &table),
        Err(SysError::ProtectedPid(1, _))
    ));
    assert!(matches!(
        validate_kill_safety(me, 3000, &table),
        Err(SysError::ProtectedPid(_, _))
    ));
    assert!(matches!(
        validate_kill_safety(500, 2000, &table),
        Err(SysError::ProtectedPid(500, _))
    ));
    // Reused PID (mismatched start_time_ms) MUST abort!
    assert!(matches!(
        validate_kill_safety(9999, 10_000, &table),
        Err(SysError::PidReused(9999, 10_000, 50_000))
    ));
    // Matching start_time_ms on non-protected PID passes!
    assert!(validate_kill_safety(9999, 50_000, &table).is_ok());
}

#[test]
fn hidden_agents_mouse_scroll_timeline_sort_and_narrow_rendering() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

    let snap = build_demo_snapshot(2000);
    let cfg = AppConfig {
        hidden_agents: vec!["COPILOT".into()],
        ..AppConfig::default()
    };
    let mut state = UiState::from_config(&cfg, Some("btop"), None);
    let press = |code| KeyEvent::new(code, KeyModifiers::NONE);

    // 1. Case-insensitive live hidden_agents filtering + filtered count in title
    assert!(
        state
            .visible_sessions(&snap)
            .iter()
            .all(|s| s.provider != "copilot")
    );
    let rendered = render_snapshot_to_string(120, 34, "btop", &snap, &mut state);
    assert!(rendered.contains("sessions (3/4)"));

    // Config modal reflects case-insensitive hidden_agents cleanly
    state.handle_key(press(KeyCode::Char('c')), &snap);
    let cfg_render = render_snapshot_to_string(120, 34, "btop", &snap, &mut state);
    assert!(cfg_render.contains("[ ] Enable GitHub Copilot (GH)"));
    state.handle_key(press(KeyCode::Esc), &snap);

    // Re-enable all agents for remaining UI checks
    state.hidden_agents.clear();
    state.selected = 0;

    // 2. Sort cycling preserves selected session identity via reconcile_selection
    state.handle_key(press(KeyCode::Char('T')), &snap); // collapse trees for direct session selection
    state.selected = 2;
    let before_id = state.selected_session(&snap).unwrap().session_id.clone();
    state.handle_key(press(KeyCode::Char('s')), &snap);
    assert_eq!(state.selected_session(&snap).unwrap().session_id, before_id);
    state.handle_key(press(KeyCode::Char('T')), &snap);

    // 3. Clamped peek_scroll + distinct Timeline tab + reset on filter
    state.selected = 0;
    let _ = render_snapshot_to_string(120, 34, "btop", &snap, &mut state);
    for _ in 0..40 {
        state.handle_key(press(KeyCode::Char(']')), &snap);
    }
    let after_scroll = render_snapshot_to_string(120, 34, "btop", &snap, &mut state);
    assert!(state.peek_scroll <= state.peek_max_scroll);
    assert!(after_scroll.contains("bash") || after_scroll.contains("edit"));

    state.handle_key(press(KeyCode::Char('l')), &snap);
    assert_eq!(state.detail_tab, DetailTab::Timeline);
    let timeline_render = render_snapshot_to_string(120, 34, "btop", &snap, &mut state);
    assert!(
        timeline_render.contains("USER")
            || timeline_render.contains("ASST")
            || timeline_render.contains("FILE [")
    );

    // 4. Mouse click on table row & scroll on detail pane
    let _ = render_snapshot_to_string(120, 34, "btop", &snap, &mut state);
    let tbl = state.sessions_table_inner;
    assert!(tbl.height > 2);
    state.handle_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: tbl.x + 2,
            row: tbl.y + 2, // second visible row (index 1)
            modifiers: KeyModifiers::NONE,
        },
        &snap,
    );
    assert_eq!(state.selected, 1);

    // 5. Narrow 60x18 keeps full numeric units and scrollable Help modal reaches Quit
    let mut narrow_state = UiState::from_config(&AppConfig::default(), Some("btop"), None);
    let narrow_60 = render_snapshot_to_string(60, 18, "btop", &snap, &mut narrow_state);
    assert!(
        narrow_60.contains("520.7k"),
        "Narrow table truncated tokens:\n{narrow_60}"
    );
    assert!(
        narrow_60.contains("$1.09"),
        "Narrow table truncated cost:\n{narrow_60}"
    );
    assert!(
        narrow_60.contains("$2.71"),
        "Narrow header clipped spend:\n{narrow_60}"
    );

    narrow_state.handle_key(press(KeyCode::Char('?')), &snap);
    let _ = render_snapshot_to_string(60, 18, "btop", &snap, &mut narrow_state);
    assert!(narrow_state.help_max_scroll > 0);
    narrow_state.handle_key(press(KeyCode::End), &snap);
    let help_bottom = render_snapshot_to_string(60, 18, "btop", &snap, &mut narrow_state);
    assert!(
        help_bottom.contains("Quit"),
        "Scrolled help modal missing Quit:\n{help_bottom}"
    );

    // 6. Footer at 120 cols never clips status_message or filter
    let mut footer_state = UiState::from_config(&AppConfig::default(), Some("btop"), None);
    footer_state.filter_text = "ironmill".into();
    footer_state.status_message = Some("Completed subagents hidden (d to show)".into());
    let footer_render = render_snapshot_to_string(120, 34, "btop", &snap, &mut footer_state);
    assert!(footer_render.contains("filter='ironmill'"));
    assert!(footer_render.contains("Completed subagents hidden (d to show)"));

    // 7. Startup loading indicator when live collector hasn't delivered first snapshot yet
    let empty_live = Snapshot::empty(2000);
    let mut loading_state = UiState::from_config(&AppConfig::default(), Some("btop"), None);
    let theme = Theme::by_name("btop").unwrap();
    let backend = TestBackend::new(120, 30);
    let mut term = Terminal::new(backend).unwrap();
    term.draw(|f| render_frame(f, &empty_live, &mut loading_state, &theme, false))
        .unwrap();
    let buf = term.backend().buffer();
    let mut loading_txt = String::new();
    for y in 0..30 {
        for x in 0..120 {
            loading_txt.push_str(buf[(x, y)].symbol());
        }
        loading_txt.push('\n');
    }
    assert!(loading_txt.contains("Discovering live"));
}
