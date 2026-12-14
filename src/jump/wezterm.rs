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

        let Some(pane_id) = matching_pane(&panes, target) else {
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

fn matching_pane(panes: &[Value], target: &JumpTarget) -> Option<u64> {
    let pane_id = |p: &Value| p.get("pane_id")?.as_u64();
    if target.pid != 0
        && let Some(id) = panes
            .iter()
            .filter(|p| p.get("pid").and_then(Value::as_u64) == Some(u64::from(target.pid)))
            .find_map(pane_id)
    {
        return Some(id);
    }

    let mut candidates = panes.iter().filter(|p| {
        p.get("cwd")
            .and_then(Value::as_str)
            .is_some_and(|cwd| cwd_matches(cwd, &target.cwd))
    });
    let id = pane_id(candidates.next()?)?;
    candidates.next().is_none().then_some(id)
}

fn windows_drive(path: &str) -> bool {
    matches!(path.as_bytes(), [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic())
}

fn cwd_matches(cwd: &str, target: &str) -> bool {
    let unc = target.starts_with(r"\\") || target.starts_with("//");
    let drive = windows_drive(target);
    if !drive && !unc && !target.starts_with('/') {
        return false;
    }
    let path;
    let cwd = if let Some((_, rest)) = cwd
        .split_once(':')
        .filter(|(s, _)| s.eq_ignore_ascii_case("file"))
    {
        let Some(decoded_path) = file_url_path(rest, unc) else {
            return false;
        };
        path = decoded_path;
        // A drive in a file URL has a leading slash: file:///C:/Users/...
        if drive {
            path.strip_prefix('/').unwrap_or(&path)
        } else {
            &path
        }
    } else {
        cwd
    };
    if drive && !windows_drive(cwd) {
        return false;
    }
    if drive || unc {
        normalize_slashes(cwd)
            .trim_end_matches('/')
            .eq_ignore_ascii_case(normalize_slashes(target).trim_end_matches('/'))
    } else {
        cwd.starts_with('/') && cwd.trim_end_matches('/') == target.trim_end_matches('/')
    }
}

fn file_url_path(rest: &str, unc: bool) -> Option<String> {
    let rest = rest.split(['?', '#']).next()?;
    let (host, path) = match rest.strip_prefix("//") {
        Some(authority_path) => authority_path.split_at(authority_path.find('/')?),
        None if rest.starts_with('/') => ("", rest),
        None => return None,
    };
    let mut decoded = Vec::new();
    if unc && !host.is_empty() {
        decoded.extend_from_slice(b"//");
        decoded.extend_from_slice(host.as_bytes());
    }
    let mut bytes = path.bytes();
    while let Some(b) = bytes.next() {
        decoded.push(if b == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            (high * 16 + low) as u8
        } else {
            b
        });
    }
    String::from_utf8(decoded).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pid_precedes_cwd_and_shared_cwd_is_not_enough() {
        let mut panes = vec![
            json!({"pane_id": 1, "cwd": "file://host/a%20b"}),
            json!({"pane_id": 2, "pid": 42, "cwd": "/another/project"}),
            json!({"pane_id": 3, "cwd": "/a b"}),
        ];
        let mut target = JumpTarget {
            pid: 42,
            cwd: "/a b".into(),
            tmux: None,
        };
        assert_eq!(matching_pane(&panes, &target), Some(2));
        panes.reverse();
        assert_eq!(matching_pane(&panes, &target), Some(2));
        target.pid = 43;
        assert_eq!(matching_pane(&panes, &target), None);
        assert_eq!(matching_pane(&panes[2..], &target), Some(1));
    }

    #[test]
    fn compares_file_urls_and_literal_native_paths() {
        for (pane, target) in [
            ("file://host/home/%E2%98%83+%20%2520%23/", "/home/☃+ %20#"),
            ("file:///C:/Program%20Files/Repo", r"c:\Program Files\Repo\"),
            ("file://server/share/a%20b", r"\\server\share\a b"),
            (r"C:\a%20b", "C:/a%20b/"),
            ("file:/", "/"),
            ("/repo/%20", "/repo/%20"),
            ("file:///C:/a%5Cb", r"/C:/a\b"),
        ] {
            assert!(cwd_matches(pane, target), "{pane}: {target}");
        }
        for (pane, target) in [
            ("file://host", "/"),
            ("", "/"),
            ("file:///repo/%FF", "/repo/�"),
            ("file:///repo/%2", "/repo/%2"),
            ("C:", r"C:\"),
            ("file:///tmp/a%5Cb", "/tmp/a/b"),
            ("file://server/share/a", r"\\other\share\a"),
            ("https://host/project", "/project"),
        ] {
            assert!(!cwd_matches(pane, target), "{pane}: {target}");
        }
    }
}
