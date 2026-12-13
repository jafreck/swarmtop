use std::process::{Command, Stdio};

use serde_json::Value;

use crate::jump::{JumpOutcome, JumpTarget, Jumper, command_exists};
use crate::sys::sanitize::normalize_slashes;

pub struct WezTermJumper;

impl Jumper for WezTermJumper {
    fn name(&self) -> &'static str {
        "wezterm"
    }

    fn is_available(&self) -> bool {
        command_exists("wezterm")
    }

    fn try_jump(&self, target: &JumpTarget) -> JumpOutcome {
        if !self.is_available() {
            return JumpOutcome::NotApplicable;
        }
        // Avoid spawning wezterm mux if neither socket nor TERM_PROGRAM indicates WezTerm
        let in_wezterm = std::env::var_os("WEZTERM_UNIX_SOCKET").is_some()
            || std::env::var("TERM_PROGRAM")
                .ok()
                .is_some_and(|t| t.eq_ignore_ascii_case("WezTerm"));
        if !in_wezterm {
            return JumpOutcome::NotApplicable;
        }

        let Ok(out) = Command::new("wezterm")
            .args(["cli", "list", "--format", "json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
        else {
            return JumpOutcome::NotApplicable;
        };
        if !out.status.success() {
            return JumpOutcome::NotApplicable;
        }

        let Ok(panes) = serde_json::from_slice::<Vec<Value>>(&out.stdout) else {
            return JumpOutcome::NotApplicable;
        };

        let target_cwd = normalize_slashes(&target.cwd);
        let matched_pane_id = panes.iter().find_map(|p| {
            let pane_id = p.get("pane_id")?.as_u64()?;
            if p.get("pid").and_then(Value::as_u64) == Some(target.pid as u64) {
                return Some(pane_id);
            }
            if !target_cwd.is_empty()
                && let Some(cwd_uri) = p.get("cwd").and_then(Value::as_str)
            {
                let stripped = cwd_uri
                    .strip_prefix("file://")
                    .and_then(|s| s.find('/').map(|i| &s[i..]))
                    .unwrap_or(cwd_uri);
                if normalize_slashes(stripped).trim_end_matches('/')
                    == target_cwd.trim_end_matches('/')
                {
                    return Some(pane_id);
                }
            }
            None
        });

        let Some(pane_id) = matched_pane_id else {
            return JumpOutcome::NotApplicable;
        };

        let status = Command::new("wezterm")
            .args(["cli", "activate-pane", "--pane-id", &pane_id.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        if status.is_ok_and(|s| s.success()) {
            JumpOutcome::Jumped {
                via: "wezterm",
                detail: format!("pane {pane_id}"),
            }
        } else {
            JumpOutcome::Failed {
                via: "wezterm",
                reason: format!("wezterm cli activate-pane {pane_id} failed"),
            }
        }
    }
}
