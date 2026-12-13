use std::process::{Command, Stdio};

use crate::jump::{JumpOutcome, JumpTarget, Jumper, command_exists};

pub struct TmuxJumper;

impl Jumper for TmuxJumper {
    fn name(&self) -> &'static str {
        "tmux"
    }

    fn is_available(&self) -> bool {
        command_exists("tmux")
    }

    fn try_jump(&self, target: &JumpTarget) -> JumpOutcome {
        let Some(loc) = &target.tmux else {
            return JumpOutcome::NotApplicable;
        };
        if !self.is_available() {
            return JumpOutcome::NotApplicable;
        }

        let win_target = format!("{}:{}", loc.session, loc.window_index);
        let pane_target = format!("{}:{}.{}", loc.session, loc.window_index, loc.pane_index);

        // Select window and pane first
        let sel_win = Command::new("tmux")
            .args(["select-window", "-t", &win_target])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let sel_pane = Command::new("tmux")
            .args(["select-pane", "-t", &pane_target])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        // Switch client when inside tmux
        let switched = if std::env::var_os("TMUX").is_some() {
            Command::new("tmux")
                .args(["switch-client", "-t", &loc.session])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        } else {
            true
        };

        if sel_win.is_ok_and(|s| s.success()) && sel_pane.is_ok_and(|s| s.success()) && switched {
            JumpOutcome::Jumped {
                via: "tmux",
                detail: pane_target,
            }
        } else {
            JumpOutcome::Failed {
                via: "tmux",
                reason: format!("Could not focus tmux pane {pane_target}"),
            }
        }
    }
}
