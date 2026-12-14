use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use swarmtop::config::AppConfig;
use swarmtop::demo::build_demo_snapshot;
use swarmtop::error::SysError;
use swarmtop::sys::{ProcessInfo, ProcessTable, validate_kill_safety};
use swarmtop::theme::{THEME_NAMES, Theme};
use swarmtop::ui::render_frame;
use swarmtop::ui::state::{ActiveModal, DetailTab, NarrowTab, SortColumn, UiAction, UiState};

fn render_to_string(width: u16, height: u16, theme_name: &str, state: &UiState) -> String {
    let snap = build_demo_snapshot(2000);
    let theme = Theme::by_name(theme_name).unwrap();
    let backend = TestBackend::new(width, height);
    let mut term = Terminal::new(backend).unwrap();
    term.draw(|f| render_frame(f, &snap, state, &theme, true))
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
        let state = UiState::from_config(&cfg, Some(name), None);
        let rendered = render_to_string(140, 45, name, &state);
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
    let desktop = render_to_string(140, 45, "btop", &state);
    assert!(desktop.contains("TMUX"));
    assert!(desktop.contains("PENDING APPROVAL"));
    assert!(desktop.contains("saved"));
    assert!(desktop.contains("schema drift"));

    // 100x30 Standard desktop (no TMUX column below 140 cols)
    let standard = render_to_string(100, 30, "catppuccin", &state);
    assert!(standard.contains("sessions"));
    assert!(!standard.contains("TMUX"));

    // 80x24 Narrow mode with tabs & zoom
    state.narrow_tab = NarrowTab::Usage;
    let narrow = render_to_string(80, 24, "tokyo-night", &state);
    assert!(narrow.contains("[W]ork"));
    assert!(narrow.contains("[U]sage"));
    assert!(narrow.contains("[S]ystem"));

    // 50x15 TooSmall guard
    let tiny = render_to_string(50, 15, "btop", &state);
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
    for (code, expected) in [
        (KeyCode::End, snap.sessions.len() - 1),
        (KeyCode::Home, 0),
        (KeyCode::Char('G'), snap.sessions.len() - 1),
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
fn modal_cancellation_and_safe_confirmation_defaults() {
    let snap = build_demo_snapshot(2000);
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
