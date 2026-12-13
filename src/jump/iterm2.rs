#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};

#[cfg(target_os = "macos")]
use crate::jump::{JumpOutcome, JumpTarget, Jumper, command_exists};

#[cfg(target_os = "macos")]
pub struct ITerm2Jumper;

#[cfg(target_os = "macos")]
impl Jumper for ITerm2Jumper {
    fn name(&self) -> &'static str {
        "iterm2"
    }

    fn is_available(&self) -> bool {
        command_exists("osascript") && std::path::Path::new("/Applications/iTerm.app").exists()
    }

    fn try_jump(&self, target: &JumpTarget) -> JumpOutcome {
        if !self.is_available() {
            return JumpOutcome::NotApplicable;
        }
        let Some(tty) = crate::sys::macos::read_process_tty(target.pid) else {
            return JumpOutcome::NotApplicable;
        };
        if !is_valid_tty_path(&tty) {
            return JumpOutcome::NotApplicable;
        }

        // Section 11 Amendment #8: Always pass target TTY via `on run argv` — ZERO string interpolation!
        let script = r#"on run argv
    set targetTty to item 1 of argv
    tell application "iTerm2"
        repeat with w in windows
            repeat with t in tabs of w
                repeat with s in sessions of t
                    if tty of s is targetTty then
                        select w
                        select t
                        select s
                        activate
                        return "OK"
                    end if
                end repeat
            end repeat
        end repeat
    end tell
    return "NOT_FOUND"
end run"#;

        match Command::new("osascript")
            .args(["-e", script, "--", &tty])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
        {
            Ok(out) if out.status.success() => {
                let res = String::from_utf8_lossy(&out.stdout);
                if res.trim() == "OK" {
                    JumpOutcome::Jumped {
                        via: "iterm2",
                        detail: tty,
                    }
                } else {
                    JumpOutcome::NotApplicable
                }
            }
            _ => JumpOutcome::NotApplicable,
        }
    }
}

#[cfg(target_os = "macos")]
fn is_valid_tty_path(tty: &str) -> bool {
    let Some(rest) = tty.strip_prefix("/dev/") else {
        return false;
    };
    !rest.is_empty() && rest.len() <= 32 && rest.bytes().all(|b| b.is_ascii_alphanumeric())
}
