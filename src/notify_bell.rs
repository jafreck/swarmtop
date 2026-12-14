use std::collections::{HashMap, HashSet};
use std::io::Write;

use crate::model::{AgentSession, SessionStatus, Snapshot};
use crate::sys::sanitize::sanitize_terminal_text;

#[derive(Debug, Clone)]
pub struct BellAlert {
    pub provider: String,
    pub session_id: String,
    pub pid: u32,
    pub badge: String,
    pub project_name: String,
    pub tool_call_id: String,
}

/// Tracks `(Thinking | Executing) -> WaitingForApproval` transitions, deduplicates alerts
/// per `(provider, session_id, tool_call_id)`, and remembers the last ringing session for `b`.
#[derive(Debug, Default)]
pub struct ApprovalBellTracker {
    prev_status: HashMap<(String, String), SessionStatus>,
    emitted_approvals: HashSet<(String, String, String)>,
    last_ringing: Option<BellAlert>,
}

impl ApprovalBellTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn last_ringing(&self) -> Option<&BellAlert> {
        self.last_ringing.as_ref()
    }

    /// Process a new `Snapshot` and return newly triggered `BellAlert`s.
    pub fn observe(&mut self, snapshot: &Snapshot) -> Vec<BellAlert> {
        let mut alerts = Vec::new();
        let mut live_keys = HashSet::new();

        for s in &snapshot.sessions {
            let key = (s.provider.clone(), s.session_id.clone());
            live_keys.insert(key.clone());

            let prev = self.prev_status.get(&key).copied();
            let transitioned_from_active = matches!(
                prev,
                Some(SessionStatus::Thinking | SessionStatus::Executing)
            );

            if s.status == SessionStatus::WaitingForApproval {
                let tool_id = s
                    .pending_approval
                    .as_ref()
                    .map(|p| p.tool_call_id.clone())
                    .filter(|id| !id.is_empty())
                    .unwrap_or_else(|| "pending".to_string());
                let dedup_key = (s.provider.clone(), s.session_id.clone(), tool_id.clone());

                if (transitioned_from_active || prev.is_none())
                    && self.emitted_approvals.insert(dedup_key)
                {
                    let alert = BellAlert {
                        provider: s.provider.clone(),
                        session_id: s.session_id.clone(),
                        pid: s.pid,
                        badge: s.display_badge(),
                        project_name: sanitize_terminal_text(&s.project_name),
                        tool_call_id: tool_id,
                    };
                    self.last_ringing = Some(alert.clone());
                    // Only ring bell/OSC9 on active transition (not initial startup snapshot)
                    if transitioned_from_active {
                        alerts.push(alert);
                    }
                }
            }

            self.prev_status.insert(key, s.status);
        }

        // Retain state only for live sessions
        self.prev_status.retain(|k, _| live_keys.contains(k));
        self.emitted_approvals
            .retain(|(p, sid, _)| live_keys.contains(&(p.clone(), sid.clone())));

        // Clear stale `last_ringing` once that session exits or is no longer awaiting approval
        if let Some(last) = &self.last_ringing {
            let still_waiting = snapshot.sessions.iter().any(|s| {
                s.provider == last.provider
                    && s.session_id == last.session_id
                    && s.status == SessionStatus::WaitingForApproval
            });
            if !still_waiting {
                self.last_ringing = None;
            }
        }

        // If no session ever transitioned yet, point `last_ringing` at any current approval session
        if self.last_ringing.is_none()
            && let Some(s) = snapshot
                .sessions
                .iter()
                .find(|s| s.status == SessionStatus::WaitingForApproval)
        {
            self.last_ringing = Some(BellAlert {
                provider: s.provider.clone(),
                session_id: s.session_id.clone(),
                pid: s.pid,
                badge: s.display_badge(),
                project_name: sanitize_terminal_text(&s.project_name),
                tool_call_id: s
                    .pending_approval
                    .as_ref()
                    .map(|p| p.tool_call_id.clone())
                    .unwrap_or_default(),
            });
        }

        alerts
    }

    pub fn find_session_index(&self, sessions: &[AgentSession]) -> Option<usize> {
        if let Some(alert) = &self.last_ringing
            && let Some(idx) = sessions.iter().position(|s| {
                s.provider == alert.provider
                    && s.session_id == alert.session_id
                    && s.status == SessionStatus::WaitingForApproval
            })
        {
            return Some(idx);
        }
        sessions
            .iter()
            .position(|s| s.status == SessionStatus::WaitingForApproval)
    }
}

/// Emit terminal BEL (`\x07`) and OSC 9 desktop notification synchronously on the TUI loop.
pub fn emit_bell_and_osc9<W: Write>(
    writer: &mut W,
    alert: &BellAlert,
    tmux_passthrough: bool,
) -> std::io::Result<()> {
    let clean_proj = sanitize_terminal_text(&alert.project_name);
    let clean_badge = sanitize_terminal_text(&alert.badge);
    let msg = format!("swarmtop: {clean_proj} ({clean_badge}) waiting for approval");

    // BEL
    writer.write_all(b"\x07")?;

    // OSC 9 (optionally wrapped in tmux DCS passthrough)
    if tmux_passthrough && std::env::var_os("TMUX").is_some() {
        write!(writer, "\x1bPtmux;\x1b\x1b]9;{msg}\x07\x1b\\")?;
    } else {
        write!(writer, "\x1b]9;{msg}\x07")?;
    }
    writer.flush()
}
