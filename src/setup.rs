use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::config::atomic_write_string;
use crate::error::AgentTopError;

#[derive(Debug, Clone)]
pub struct SetupReport {
    pub claude_root: PathBuf,
    pub script_path: PathBuf,
    pub settings_path: PathBuf,
    pub backup_path: Option<PathBuf>,
    pub updated_settings: bool,
    pub message: String,
}

/// Safely install the non-destructive Claude Code StatusLine rate-limit hook (`--setup`).
///
/// Follows Section 11 Amendment #8 strictly:
/// - Writes a `jq`-free atomic `agenttop-statusline.sh` (`chmod 0700` on Unix).
/// - Parses existing `settings.json` strictly as a JSON object (`Map<String, Value>`); aborts untouched on error.
/// - Refuses to overwrite an existing custom `statusLine` unless unset or already `agenttop-statusline.sh`.
/// - Creates `settings.json.bak` if absent before modifying `settings.json`.
/// - Persists atomically via temp file + `sync_all()` + `rename()`.
pub fn run_setup_in(claude_root: &Path) -> Result<SetupReport, AgentTopError> {
    fs::create_dir_all(claude_root)?;

    let script_path = claude_root.join("agenttop-statusline.sh");
    let settings_path = claude_root.join("settings.json");

    let script_contents = build_statusline_script(claude_root);
    atomic_write_string(&script_path, &script_contents)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o700))?;
    }

    // Parse existing settings.json strictly as a JSON object
    let mut settings_map: Map<String, Value> = if settings_path.exists() {
        let raw = fs::read_to_string(&settings_path)?;
        let parsed: Value = serde_json::from_str(&raw).map_err(|e| {
            AgentTopError::Setup(format!(
                "Refusing to modify {}: invalid JSON ({e})",
                settings_path.display()
            ))
        })?;
        match parsed {
            Value::Object(m) => m,
            _ => {
                return Err(AgentTopError::Setup(format!(
                    "Refusing to modify {}: top-level JSON value is not an object",
                    settings_path.display()
                )));
            }
        }
    } else {
        Map::new()
    };

    let script_cmd = script_path.to_string_lossy().to_string();
    if let Some(existing_sl) = settings_map.get("statusLine") {
        let existing_cmd = existing_sl
            .get("command")
            .and_then(Value::as_str)
            .or_else(|| existing_sl.as_str())
            .unwrap_or("");
        if !existing_cmd.is_empty() && !existing_cmd.contains("agenttop-statusline.sh") {
            return Err(AgentTopError::Setup(format!(
                "Existing custom `statusLine` detected in {} ('{existing_cmd}'). \
                 Refusing to overwrite; manually chain {} if desired.",
                settings_path.display(),
                script_path.display()
            )));
        }
    }

    let backup_path = if settings_path.exists() {
        let bak = claude_root.join("settings.json.bak");
        if !bak.exists() {
            fs::copy(&settings_path, &bak)?;
            Some(bak)
        } else {
            None
        }
    } else {
        None
    };

    settings_map.insert(
        "statusLine".to_string(),
        json!({
            "type": "command",
            "command": script_cmd,
        }),
    );

    let pretty = serde_json::to_string_pretty(&Value::Object(settings_map))?;
    atomic_write_string(&settings_path, &(pretty + "\n"))?;

    #[cfg(windows)]
    let win_note = " (Note: Windows detected; POSIX sh hook requires Git Bash / WSL to execute.)";
    #[cfg(not(windows))]
    let win_note = "";

    Ok(SetupReport {
        claude_root: claude_root.to_path_buf(),
        script_path: script_path.clone(),
        settings_path: settings_path.clone(),
        backup_path,
        updated_settings: true,
        message: format!(
            "Installed Claude Code rate-limit hook at {} and updated {}.{win_note}",
            script_path.display(),
            settings_path.display()
        ),
    })
}

pub fn run_setup_default() -> Result<SetupReport, AgentTopError> {
    let root = std::env::var("CLAUDE_CONFIG_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            dirs::home_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join(".claude")
        });
    run_setup_in(&root)
}

fn build_statusline_script(claude_root: &Path) -> String {
    let target = claude_root.join("agenttop-rate-limits.json");
    let target_str = target.to_string_lossy();
    format!(
        r#"#!/bin/sh
# Installed by agenttop --setup (jq-free, atomic rate-limit capture for Claude Code)
set -eu
OUT="{target_str}"
TMP="${{OUT}}.tmp.$$"
PAYLOAD="$(cat)"
if [ -n "$PAYLOAD" ]; then
    printf '%s\n' "$PAYLOAD" > "$TMP"
    mv -f "$TMP" "$OUT"
fi
"#
    )
}
