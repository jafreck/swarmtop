use std::collections::BTreeSet;

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::widgets::TableState;

use crate::config::{AppConfig, PanelVisibility};
use crate::model::{AgentSession, SessionStatus, Snapshot, SubagentInfo};
use crate::theme::THEME_NAMES;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SortColumn {
    #[default]
    StatusRecent,
    CostDesc,
    MemoryDesc,
    ContextDesc,
    TokensDesc,
}

impl SortColumn {
    pub fn next(self) -> Self {
        match self {
            Self::StatusRecent => Self::CostDesc,
            Self::CostDesc => Self::MemoryDesc,
            Self::MemoryDesc => Self::ContextDesc,
            Self::ContextDesc => Self::TokensDesc,
            Self::TokensDesc => Self::StatusRecent,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::StatusRecent => "status",
            Self::CostDesc => "cost",
            Self::MemoryDesc => "mem",
            Self::ContextDesc => "ctx%",
            Self::TokensDesc => "tokens",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DetailTab {
    #[default]
    Peek,
    Chat,
    Timeline,
    Files,
}

impl DetailTab {
    pub fn label(self) -> &'static str {
        match self {
            Self::Peek => "Peek",
            Self::Chat => "Chat",
            Self::Timeline => "Timeline",
            Self::Files => "Files",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum NarrowTab {
    #[default]
    Work,
    Usage,
    System,
}

pub type OrphanTargets = BTreeSet<(u32, u64)>;

pub(super) fn orphan_targets(snap: &Snapshot) -> OrphanTargets {
    snap.orphan_ports
        .iter()
        .filter(|o| o.pid > 1 && o.process_start_ms != 0)
        .map(|o| (o.pid, o.process_start_ms))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveModal {
    None,
    View,
    Theme {
        cursor: usize,
        original_theme: String,
    },
    Config {
        cursor: usize,
    },
    Help,
    ConfirmKillSession {
        pid: u32,
        process_start_ms: u64,
        project_name: String,
        shared_session_count: usize,
    },
    ConfirmKillOrphans {
        targets: OrphanTargets,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiAction {
    None,
    Quit,
    ManualRefresh,
    JumpSelected,
    JumpLastBell,
    SaveConfig,
    KillPid { pid: u32, expected_start_ms: u64 },
    KillOrphans(OrphanTargets),
}

#[derive(Debug, Clone, Copy)]
pub enum SessionRow<'a> {
    Session(&'a AgentSession),
    Subagent {
        parent: &'a AgentSession,
        agent: &'a SubagentInfo,
        last: bool,
    },
}

impl<'a> SessionRow<'a> {
    pub fn session(self) -> &'a AgentSession {
        match self {
            Self::Session(session)
            | Self::Subagent {
                parent: session, ..
            } => session,
        }
    }

    pub fn subagent(self) -> Option<&'a SubagentInfo> {
        match self {
            Self::Session(_) => None,
            Self::Subagent { agent, .. } => Some(agent),
        }
    }
}

pub struct UiState {
    pub selected: usize,
    pub session_table: TableState,
    pub filter_text: String,
    pub filter_editing: bool,
    pub sort: SortColumn,
    pub tree_expanded: bool,
    pub detail_tab: DetailTab,
    pub narrow_tab: NarrowTab,
    pub narrow_zoom: i8,
    pub peek_scroll: u16,
    pub peek_max_scroll: u16,
    pub help_scroll: u16,
    pub help_max_scroll: u16,
    pub has_collected: bool,
    pub sessions_table_inner: Rect,
    pub detail_pane_rect: Rect,
    pub narrow_tab_bar_rect: Rect,
    pub modal: ActiveModal,
    pub panels: PanelVisibility,
    pub theme_name: String,
    pub bell_enabled: bool,
    pub hide_mcp_in_sessions: bool,
    pub hide_completed_subagents: bool,
    pub hidden_agents: Vec<String>,
    pub status_message: Option<String>,
    pub anim_frame: u8,
}

impl UiState {
    pub fn from_config(
        cfg: &AppConfig,
        theme_override: Option<&str>,
        bell_override: Option<bool>,
    ) -> Self {
        Self {
            selected: 0,
            session_table: TableState::default(),
            filter_text: String::new(),
            filter_editing: false,
            sort: SortColumn::default(),
            tree_expanded: true,
            detail_tab: DetailTab::Peek,
            narrow_tab: NarrowTab::Work,
            narrow_zoom: 0,
            peek_scroll: 0,
            peek_max_scroll: u16::MAX,
            help_scroll: 0,
            help_max_scroll: u16::MAX,
            has_collected: false,
            sessions_table_inner: Rect::default(),
            detail_pane_rect: Rect::default(),
            narrow_tab_bar_rect: Rect::default(),
            modal: ActiveModal::None,
            panels: cfg.panels.clone(),
            theme_name: theme_override
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| cfg.theme.clone()),
            bell_enabled: bell_override.unwrap_or(cfg.bell),
            hide_mcp_in_sessions: cfg.hide_mcp_in_sessions,
            hide_completed_subagents: cfg.hide_completed_subagents,
            hidden_agents: cfg.hidden_agents.clone(),
            status_message: None,
            anim_frame: 0,
        }
    }

    pub fn apply_to_config(&self, cfg: &mut AppConfig) {
        cfg.theme = self.theme_name.clone();
        cfg.bell = self.bell_enabled;
        cfg.hide_mcp_in_sessions = self.hide_mcp_in_sessions;
        cfg.hide_completed_subagents = self.hide_completed_subagents;
        cfg.hidden_agents = self.hidden_agents.clone();
        cfg.panels = self.panels.clone();
    }

    /// Return filtered and sorted session references for display & selection.
    pub fn visible_sessions<'a>(&self, snap: &'a Snapshot) -> Vec<&'a AgentSession> {
        let q = self.filter_text.trim().to_ascii_lowercase();
        let mut list: Vec<&'a AgentSession> = snap
            .sessions
            .iter()
            .filter(|s| {
                if self
                    .hidden_agents
                    .iter()
                    .any(|h| h.eq_ignore_ascii_case(&s.provider))
                {
                    return false;
                }
                if q.is_empty() {
                    return true;
                }
                s.project_name.to_ascii_lowercase().contains(&q)
                    || s.provider.to_ascii_lowercase().contains(&q)
                    || s.model.to_ascii_lowercase().contains(&q)
                    || s.display_summary().to_ascii_lowercase().contains(&q)
                    || s.git_branch
                        .as_deref()
                        .is_some_and(|b| b.to_ascii_lowercase().contains(&q))
            })
            .collect();

        let tiebreak = |a: &&AgentSession, b: &&AgentSession| {
            b.last_activity_ms
                .cmp(&a.last_activity_ms)
                .then_with(|| a.pid.cmp(&b.pid))
                .then_with(|| a.session_id.cmp(&b.session_id))
        };

        match self.sort {
            SortColumn::StatusRecent => list.sort_by(|a, b| {
                a.status
                    .sort_rank()
                    .cmp(&b.status.sort_rank())
                    .then_with(|| tiebreak(a, b))
            }),
            SortColumn::CostDesc => list.sort_by(|a, b| {
                b.cost
                    .total_usd
                    .partial_cmp(&a.cost.total_usd)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| tiebreak(a, b))
            }),
            SortColumn::MemoryDesc => list.sort_by(|a, b| {
                b.memory
                    .tree_bytes
                    .cmp(&a.memory.tree_bytes)
                    .then_with(|| tiebreak(a, b))
            }),
            SortColumn::ContextDesc => list.sort_by(|a, b| {
                b.context_percent
                    .partial_cmp(&a.context_percent)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| tiebreak(a, b))
            }),
            SortColumn::TokensDesc => list.sort_by(|a, b| {
                b.total_tokens()
                    .cmp(&a.total_tokens())
                    .then_with(|| tiebreak(a, b))
            }),
        }
        list
    }

    pub fn visible_rows<'a>(&self, snap: &'a Snapshot) -> Vec<SessionRow<'a>> {
        let mut rows = Vec::new();
        for session in self.visible_sessions(snap) {
            rows.push(SessionRow::Session(session));
            if self.tree_expanded {
                let mut subagents = session
                    .subagents
                    .iter()
                    .filter(|agent| {
                        !self.hide_completed_subagents || agent.status != SessionStatus::Done
                    })
                    .peekable();
                while let Some(agent) = subagents.next() {
                    rows.push(SessionRow::Subagent {
                        parent: session,
                        agent,
                        last: subagents.peek().is_none(),
                    });
                }
            }
        }
        rows
    }

    pub fn clamp_selection(&mut self, len: usize) {
        if len == 0 {
            self.selected = 0;
        } else if self.selected >= len {
            self.selected = len - 1;
        }
    }

    pub fn selected_session<'a>(&self, snap: &'a Snapshot) -> Option<&'a AgentSession> {
        self.selected_row(snap).map(SessionRow::session)
    }

    pub fn selected_row<'a>(&self, snap: &'a Snapshot) -> Option<SessionRow<'a>> {
        let rows = self.visible_rows(snap);
        rows.get(self.selected.min(rows.len().saturating_sub(1)))
            .copied()
    }

    pub fn reconcile_selection(&mut self, snap: &Snapshot, previous: Option<SessionRow<'_>>) {
        let rows = self.visible_rows(snap);
        if let Some(previous) = previous {
            let same_session = |row: &SessionRow<'_>| {
                row.session().provider == previous.session().provider
                    && row.session().session_id == previous.session().session_id
            };
            if let Some(index) = rows
                .iter()
                .position(|row| {
                    same_session(row)
                        && row.subagent().map(|agent| &agent.id)
                            == previous.subagent().map(|agent| &agent.id)
                })
                .or_else(|| {
                    rows.iter()
                        .position(|row| same_session(row) && row.subagent().is_none())
                })
            {
                self.selected = index;
            }
        }
        self.clamp_selection(rows.len());
    }

    fn toggle_completed_subagents(&mut self, snap: &Snapshot) -> UiAction {
        let previous = self.selected_row(snap);
        self.hide_completed_subagents = !self.hide_completed_subagents;
        self.reconcile_selection(snap, previous);
        self.status_message = Some(if self.hide_completed_subagents {
            "Completed subagents hidden (d to show)".into()
        } else {
            "Completed subagents shown (d to hide)".into()
        });
        UiAction::SaveConfig
    }

    /// Handle a crossterm `KeyEvent` cleanly (Section 11 Amendment #8: ignore `Release`,
    /// allow `Repeat` only for navigation/scroll so Windows never double-fires toggles!).
    pub fn handle_key(&mut self, key: KeyEvent, snap: &Snapshot) -> UiAction {
        let is_nav = matches!(
            key.code,
            KeyCode::Up
                | KeyCode::Down
                | KeyCode::Char('j')
                | KeyCode::Char('k')
                | KeyCode::PageUp
                | KeyCode::PageDown
                | KeyCode::Home
                | KeyCode::End
                | KeyCode::Char('g')
                | KeyCode::Char('G')
                | KeyCode::Char('[')
                | KeyCode::Char(']')
        );
        if key.kind == KeyEventKind::Release || (key.kind == KeyEventKind::Repeat && !is_nav) {
            return UiAction::None;
        }

        if key.code == KeyCode::F(10)
            || (key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c'))
        {
            return UiAction::Quit;
        }

        if key.modifiers.intersects(
            KeyModifiers::CONTROL
                | KeyModifiers::ALT
                | KeyModifiers::SUPER
                | KeyModifiers::HYPER
                | KeyModifiers::META,
        ) {
            return UiAction::None;
        }

        // Handle active filter editing first
        if self.filter_editing {
            match key.code {
                KeyCode::Esc => {
                    self.filter_editing = false;
                    self.filter_text.clear();
                    self.selected = 0;
                    self.peek_scroll = 0;
                }
                KeyCode::Enter => {
                    self.filter_editing = false;
                }
                KeyCode::Backspace => {
                    self.filter_text.pop();
                    self.selected = 0;
                    self.peek_scroll = 0;
                }
                KeyCode::Char(c) if !c.is_control() => {
                    self.filter_text.push(c);
                    self.selected = 0;
                    self.peek_scroll = 0;
                }
                _ => {}
            }
            return UiAction::None;
        }

        // Handle modal dialogs
        match self.modal.clone() {
            ActiveModal::Help => {
                match key.code {
                    KeyCode::Esc | KeyCode::Char('?') | KeyCode::F(1) | KeyCode::Char('q') => {
                        self.modal = ActiveModal::None;
                        self.help_scroll = 0;
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        self.help_scroll = self.help_scroll.saturating_sub(1);
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        self.help_scroll =
                            self.help_scroll.saturating_add(1).min(self.help_max_scroll);
                    }
                    KeyCode::PageUp => {
                        self.help_scroll = self.help_scroll.saturating_sub(5);
                    }
                    KeyCode::PageDown => {
                        self.help_scroll =
                            self.help_scroll.saturating_add(5).min(self.help_max_scroll);
                    }
                    KeyCode::Home | KeyCode::Char('g') => {
                        self.help_scroll = 0;
                    }
                    KeyCode::End | KeyCode::Char('G') => {
                        self.help_scroll = self.help_max_scroll;
                    }
                    _ => {}
                }
                return UiAction::None;
            }
            ActiveModal::View => {
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('v') | KeyCode::Enter => {
                        self.modal = ActiveModal::None;
                        return UiAction::SaveConfig;
                    }
                    KeyCode::Char('1') => self.panels.context = !self.panels.context,
                    KeyCode::Char('2') => self.panels.quota = !self.panels.quota,
                    KeyCode::Char('3') => self.panels.tokens = !self.panels.tokens,
                    KeyCode::Char('4') => self.panels.projects = !self.panels.projects,
                    KeyCode::Char('5') => self.panels.ports = !self.panels.ports,
                    KeyCode::Char('6') => self.panels.sessions = !self.panels.sessions,
                    KeyCode::Char('7') => self.panels.mcp = !self.panels.mcp,
                    KeyCode::Char('8') | KeyCode::Char('p') => self.panels.peek = !self.panels.peek,
                    _ => {}
                }
                return UiAction::None;
            }
            ActiveModal::Theme {
                mut cursor,
                original_theme,
            } => {
                match key.code {
                    KeyCode::Up | KeyCode::Char('k') => {
                        cursor = cursor.saturating_sub(1);
                        self.theme_name = THEME_NAMES[cursor].to_string();
                        self.modal = ActiveModal::Theme {
                            cursor,
                            original_theme,
                        };
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        cursor = (cursor + 1).min(THEME_NAMES.len() - 1);
                        self.theme_name = THEME_NAMES[cursor].to_string();
                        self.modal = ActiveModal::Theme {
                            cursor,
                            original_theme,
                        };
                    }
                    KeyCode::Home | KeyCode::Char('g') | KeyCode::End | KeyCode::Char('G') => {
                        cursor = if matches!(key.code, KeyCode::Home | KeyCode::Char('g')) {
                            0
                        } else {
                            THEME_NAMES.len() - 1
                        };
                        self.theme_name = THEME_NAMES[cursor].to_string();
                        self.modal = ActiveModal::Theme {
                            cursor,
                            original_theme,
                        };
                    }
                    KeyCode::Enter => {
                        self.theme_name = THEME_NAMES[cursor].to_string();
                        self.modal = ActiveModal::None;
                        self.status_message = Some(format!("Theme saved: {}", self.theme_name));
                        return UiAction::SaveConfig;
                    }
                    KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('t') => {
                        self.theme_name = original_theme;
                        self.modal = ActiveModal::None;
                    }
                    _ => {}
                }
                return UiAction::None;
            }
            ActiveModal::Config { mut cursor } => {
                match key.code {
                    KeyCode::Up | KeyCode::Char('k') => {
                        cursor = cursor.saturating_sub(1);
                        self.modal = ActiveModal::Config { cursor };
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        cursor = (cursor + 1).min(6);
                        self.modal = ActiveModal::Config { cursor };
                    }
                    KeyCode::Home | KeyCode::Char('g') => {
                        self.modal = ActiveModal::Config { cursor: 0 };
                    }
                    KeyCode::End | KeyCode::Char('G') => {
                        self.modal = ActiveModal::Config { cursor: 6 };
                    }
                    KeyCode::Enter | KeyCode::Char(' ') => {
                        let previous = self.selected_row(snap);
                        match cursor {
                            0 => self.bell_enabled = !self.bell_enabled,
                            1 => self.hide_mcp_in_sessions = !self.hide_mcp_in_sessions,
                            2 => {
                                toggle_hidden_agent(&mut self.hidden_agents, "claude");
                                self.reconcile_selection(snap, previous);
                                self.peek_scroll = 0;
                            }
                            3 => {
                                toggle_hidden_agent(&mut self.hidden_agents, "codex");
                                self.reconcile_selection(snap, previous);
                                self.peek_scroll = 0;
                            }
                            4 => {
                                toggle_hidden_agent(&mut self.hidden_agents, "opencode");
                                self.reconcile_selection(snap, previous);
                                self.peek_scroll = 0;
                            }
                            5 => {
                                toggle_hidden_agent(&mut self.hidden_agents, "copilot");
                                self.reconcile_selection(snap, previous);
                                self.peek_scroll = 0;
                            }
                            6 => return self.toggle_completed_subagents(snap),
                            _ => {}
                        }
                        return UiAction::SaveConfig;
                    }
                    KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('c') => {
                        self.modal = ActiveModal::None;
                    }
                    _ => {}
                }
                return UiAction::None;
            }
            ActiveModal::ConfirmKillSession {
                pid,
                process_start_ms,
                ..
            } => {
                match key.code {
                    KeyCode::Char('y') | KeyCode::Char('Y') => {
                        self.modal = ActiveModal::None;
                        return UiAction::KillPid {
                            pid,
                            expected_start_ms: process_start_ms,
                        };
                    }
                    KeyCode::Char('n')
                    | KeyCode::Char('N')
                    | KeyCode::Char('q')
                    | KeyCode::Esc
                    | KeyCode::Enter => {
                        self.modal = ActiveModal::None;
                        self.status_message = Some("Kill cancelled".into());
                    }
                    _ => {}
                }
                return UiAction::None;
            }
            ActiveModal::ConfirmKillOrphans { targets } => {
                match key.code {
                    KeyCode::Char('y') | KeyCode::Char('Y') => {
                        self.modal = ActiveModal::None;
                        return UiAction::KillOrphans(targets);
                    }
                    KeyCode::Char('n')
                    | KeyCode::Char('N')
                    | KeyCode::Char('q')
                    | KeyCode::Esc
                    | KeyCode::Enter => {
                        self.modal = ActiveModal::None;
                        self.status_message = Some("Orphan kill cancelled".into());
                    }
                    _ => {}
                }
                return UiAction::None;
            }
            ActiveModal::None => {}
        }

        // Main TUI keybindings
        let vis_len = self.visible_rows(snap).len();
        self.clamp_selection(vis_len);

        match key.code {
            KeyCode::Char('q') => return UiAction::Quit,
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
                self.peek_scroll = 0;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if vis_len > 0 {
                    self.selected = (self.selected + 1).min(vis_len - 1);
                    self.peek_scroll = 0;
                }
            }
            KeyCode::Home | KeyCode::Char('g') => {
                self.selected = 0;
                self.peek_scroll = 0;
            }
            KeyCode::End | KeyCode::Char('G') => {
                self.selected = vis_len.saturating_sub(1);
                self.peek_scroll = 0;
            }
            KeyCode::PageUp | KeyCode::Char('[') => {
                self.peek_scroll = self.peek_scroll.saturating_sub(2);
            }
            KeyCode::PageDown | KeyCode::Char(']') => {
                self.peek_scroll = self.peek_scroll.saturating_add(2).min(self.peek_max_scroll);
            }
            KeyCode::Enter => return UiAction::JumpSelected,
            KeyCode::Char('b') => return UiAction::JumpLastBell,
            KeyCode::Char('/') => {
                self.filter_editing = true;
            }
            KeyCode::Esc => {
                if !self.filter_text.is_empty() {
                    self.filter_text.clear();
                    self.selected = 0;
                    self.peek_scroll = 0;
                }
                self.status_message = None;
            }
            KeyCode::Char('s') => {
                let previous = self.selected_row(snap);
                self.sort = self.sort.next();
                self.reconcile_selection(snap, previous);
                self.status_message = Some(format!("Sort: {}", self.sort.label()));
            }
            KeyCode::Char('T') => {
                let previous = self.selected_row(snap);
                self.tree_expanded = !self.tree_expanded;
                self.reconcile_selection(snap, previous);
            }
            KeyCode::Char('d') => return self.toggle_completed_subagents(snap),
            KeyCode::Char('p') | KeyCode::Char('8') => {
                if self.panels.peek && self.detail_tab == DetailTab::Peek {
                    self.panels.peek = false;
                } else {
                    self.panels.peek = true;
                    self.detail_tab = DetailTab::Peek;
                }
                self.peek_scroll = 0;
            }
            KeyCode::Char('l') => {
                self.panels.peek = true;
                self.detail_tab = if self.detail_tab == DetailTab::Timeline {
                    DetailTab::Chat
                } else {
                    DetailTab::Timeline
                };
                self.peek_scroll = 0;
            }
            KeyCode::Char('f') => {
                self.panels.peek = true;
                self.detail_tab = if self.detail_tab == DetailTab::Files {
                    DetailTab::Peek
                } else {
                    DetailTab::Files
                };
                self.peek_scroll = 0;
            }
            KeyCode::Char('1') => self.panels.context = !self.panels.context,
            KeyCode::Char('2') => self.panels.quota = !self.panels.quota,
            KeyCode::Char('3') => self.panels.tokens = !self.panels.tokens,
            KeyCode::Char('4') => self.panels.projects = !self.panels.projects,
            KeyCode::Char('5') => self.panels.ports = !self.panels.ports,
            KeyCode::Char('6') => self.panels.sessions = !self.panels.sessions,
            KeyCode::Char('7') => self.panels.mcp = !self.panels.mcp,
            KeyCode::Char('M') => {
                self.hide_mcp_in_sessions = !self.hide_mcp_in_sessions;
                return UiAction::SaveConfig;
            }
            KeyCode::Char('v') => self.modal = ActiveModal::View,
            KeyCode::Char('t') => {
                let idx = THEME_NAMES
                    .iter()
                    .position(|n| n.eq_ignore_ascii_case(&self.theme_name))
                    .unwrap_or(0);
                self.modal = ActiveModal::Theme {
                    cursor: idx,
                    original_theme: self.theme_name.clone(),
                };
            }
            KeyCode::Char('c') => self.modal = ActiveModal::Config { cursor: 0 },
            KeyCode::Char('?') | KeyCode::F(1) => {
                self.help_scroll = 0;
                self.modal = ActiveModal::Help;
            }
            KeyCode::Char('r') | KeyCode::F(5) => {
                self.status_message = Some("Refreshing…".into());
                return UiAction::ManualRefresh;
            }
            KeyCode::Char('x') => {
                if self
                    .selected_row(snap)
                    .is_some_and(|row| row.subagent().is_some())
                {
                    self.status_message = Some(
                        "Subagent has no independent PID; select its parent session to terminate it".into(),
                    );
                    return UiAction::None;
                }
                if let Some(sel) = self.selected_session(snap) {
                    let shared_count = snap.sessions.iter().filter(|s| s.pid == sel.pid).count();
                    self.modal = ActiveModal::ConfirmKillSession {
                        pid: sel.pid,
                        process_start_ms: sel.process_start_ms,
                        project_name: sel.project_name.clone(),
                        shared_session_count: if sel.owns_process_tree && shared_count <= 1 {
                            1
                        } else {
                            shared_count.max(2)
                        },
                    };
                }
            }
            KeyCode::Char('X') => {
                let targets = orphan_targets(snap);
                if !targets.is_empty() {
                    self.modal = ActiveModal::ConfirmKillOrphans { targets };
                } else {
                    self.status_message = Some("No eligible orphan processes".into());
                }
            }
            // Narrow-mode section tabs & zoom
            KeyCode::Char('W') => self.narrow_tab = NarrowTab::Work,
            KeyCode::Char('U') => self.narrow_tab = NarrowTab::Usage,
            KeyCode::Char('S') => self.narrow_tab = NarrowTab::System,
            KeyCode::Char('+') | KeyCode::Char('=') => {
                self.narrow_zoom = (self.narrow_zoom + 1).min(3);
            }
            KeyCode::Char('-') => {
                self.narrow_zoom = (self.narrow_zoom - 1).max(-3);
            }
            _ => {}
        }

        UiAction::None
    }

    /// Handle opt-in `--mouse` click and scroll events.
    pub fn handle_mouse(&mut self, mouse: MouseEvent, snap: &Snapshot) -> UiAction {
        let col = mouse.column;
        let row = mouse.row;
        let in_rect = |r: Rect| {
            r.width > 0
                && r.height > 0
                && col >= r.x
                && col < r.x.saturating_add(r.width)
                && row >= r.y
                && row < r.y.saturating_add(r.height)
        };

        match self.modal.clone() {
            ActiveModal::Help => {
                match mouse.kind {
                    MouseEventKind::ScrollUp => {
                        self.help_scroll = self.help_scroll.saturating_sub(2);
                    }
                    MouseEventKind::ScrollDown => {
                        self.help_scroll =
                            self.help_scroll.saturating_add(2).min(self.help_max_scroll);
                    }
                    _ => {}
                }
                return UiAction::None;
            }
            ActiveModal::Theme {
                mut cursor,
                original_theme,
            } => {
                match mouse.kind {
                    MouseEventKind::ScrollUp => {
                        cursor = cursor.saturating_sub(1);
                        self.theme_name = THEME_NAMES[cursor].to_string();
                        self.modal = ActiveModal::Theme {
                            cursor,
                            original_theme,
                        };
                    }
                    MouseEventKind::ScrollDown => {
                        cursor = (cursor + 1).min(THEME_NAMES.len() - 1);
                        self.theme_name = THEME_NAMES[cursor].to_string();
                        self.modal = ActiveModal::Theme {
                            cursor,
                            original_theme,
                        };
                    }
                    _ => {}
                }
                return UiAction::None;
            }
            ActiveModal::Config { mut cursor } => {
                match mouse.kind {
                    MouseEventKind::ScrollUp => {
                        cursor = cursor.saturating_sub(1);
                        self.modal = ActiveModal::Config { cursor };
                    }
                    MouseEventKind::ScrollDown => {
                        cursor = (cursor + 1).min(6);
                        self.modal = ActiveModal::Config { cursor };
                    }
                    _ => {}
                }
                return UiAction::None;
            }
            ActiveModal::None => {}
            _ => return UiAction::None,
        }

        let vis_len = self.visible_rows(snap).len();
        self.clamp_selection(vis_len);

        match mouse.kind {
            MouseEventKind::ScrollUp => {
                if in_rect(self.detail_pane_rect) {
                    self.peek_scroll = self.peek_scroll.saturating_sub(2);
                } else if self.selected > 0 {
                    self.selected = self.selected.saturating_sub(1);
                    self.peek_scroll = 0;
                }
            }
            MouseEventKind::ScrollDown => {
                if in_rect(self.detail_pane_rect) {
                    self.peek_scroll = self.peek_scroll.saturating_add(2).min(self.peek_max_scroll);
                } else if vis_len > 0 && self.selected + 1 < vis_len {
                    self.selected += 1;
                    self.peek_scroll = 0;
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if in_rect(self.narrow_tab_bar_rect) {
                    let rel_x = col.saturating_sub(self.narrow_tab_bar_rect.x);
                    if rel_x < 10 {
                        self.narrow_tab = NarrowTab::Work;
                    } else if rel_x < 19 {
                        self.narrow_tab = NarrowTab::Usage;
                    } else if rel_x < 29 {
                        self.narrow_tab = NarrowTab::System;
                    }
                } else if in_rect(self.sessions_table_inner) && row > self.sessions_table_inner.y {
                    let clicked_idx = self.session_table.offset()
                        + (row - self.sessions_table_inner.y - 1) as usize;
                    if clicked_idx < vis_len && self.selected != clicked_idx {
                        self.selected = clicked_idx;
                        self.peek_scroll = 0;
                    }
                }
            }
            _ => {}
        }

        UiAction::None
    }
}

fn toggle_hidden_agent(hidden: &mut Vec<String>, agent: &str) {
    if let Some(pos) = hidden.iter().position(|h| h.eq_ignore_ascii_case(agent)) {
        hidden.remove(pos);
    } else {
        hidden.push(agent.to_string());
    }
}
