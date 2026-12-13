use std::process::{Command, Stdio};

use crate::jump::{JumpOutcome, JumpTarget, Jumper, command_exists};
use crate::sys::read_process_env_lazy;

pub struct CmuxJumper;

impl Jumper for CmuxJumper {
    fn name(&self) -> &'static str {
        "cmux"
    }

    fn is_available(&self) -> bool {
        command_exists("cmux")
    }

    fn try_jump(&self, target: &JumpTarget) -> JumpOutcome {
        if !self.is_available() {
            return JumpOutcome::NotApplicable;
        }

        // Amendment #8: fetch target process CMUX_* environ lazily on jump only!
        let env_map = read_process_env_lazy(target.pid);
        let Some(workspace_id) = env_map.get("CMUX_WORKSPACE_ID").filter(|v| is_safe_id(v)) else {
            return JumpOutcome::NotApplicable;
        };

        let mut cmd = Command::new("cmux");
        cmd.args(["workspace", "select", "--", workspace_id])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        // Strip parent CMUX_* env vars and forward target socket if present
        for (k, _) in std::env::vars() {
            if k.starts_with("CMUX_") {
                cmd.env_remove(&k);
            }
        }
        for (k, v) in &env_map {
            if k.starts_with("CMUX_SOCKET") {
                cmd.env(k, v);
            }
        }

        match cmd.output() {
            Ok(out) if out.status.success() => JumpOutcome::Jumped {
                via: "cmux",
                detail: format!("workspace {workspace_id}"),
            },
            Ok(out) => {
                let err_txt = String::from_utf8_lossy(&out.stderr);
                #[cfg(target_os = "macos")]
                if err_txt.to_ascii_lowercase().contains("broken pipe")
                    && activate_cmux_macos_app(workspace_id)
                {
                    return JumpOutcome::Jumped {
                        via: "cmux",
                        detail: format!("workspace {workspace_id} (macOS fallback)"),
                    };
                }
                JumpOutcome::Failed {
                    via: "cmux",
                    reason: err_txt.trim().to_string(),
                }
            }
            Err(e) => JumpOutcome::Failed {
                via: "cmux",
                reason: e.to_string(),
            },
        }
    }
}

fn is_safe_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

#[cfg(target_os = "macos")]
fn activate_cmux_macos_app(workspace_id: &str) -> bool {
    if !is_safe_id(workspace_id) {
        return false;
    }
    // Amendment #8: Always pass arguments via `on run argv` — never interpolate!
    let script = r#"on run argv
    tell application "cmux" to activate
end run"#;
    Command::new("osascript")
        .args(["-e", script, "--", workspace_id])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}
