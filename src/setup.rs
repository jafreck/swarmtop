use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::config::{atomic_write_string, atomic_write_with_mode, new_private_file};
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
/// Validates both files before making changes. Exact released hooks can be
/// upgraded in place; custom scripts and commands are never rewritten. The
/// first settings change backs up the original JSON without replacing a backup.
pub fn run_setup_in(claude_root: &Path) -> Result<SetupReport, AgentTopError> {
    let root = std::path::absolute(claude_root)?;
    let script_name = "agenttop-statusline.sh";
    let capture_name = "agenttop-rate-limits.json";
    let script_path = root.join(script_name);
    let settings_path = root.join("settings.json");
    let script_cmd = shell_path(&script_path)?;
    let script_contents = build_statusline_script(&shell_path(&root.join(capture_name))?);

    let raw_settings = read_regular_file(&settings_path)?;
    let mut settings: Map<String, Value> = if let Some(raw) = &raw_settings {
        serde_json::from_slice(raw).map_err(|e| {
            AgentTopError::Setup(format!(
                "Refusing to modify {}: expected a JSON object ({e})",
                settings_path.display()
            ))
        })?
    } else {
        Map::new()
    };

    let installed = read_regular_file(&script_path)?;
    if let Some(bytes) = &installed
        && bytes != script_contents.as_bytes()
        && !["agenttop", "swarmtop"]
            .iter()
            .any(|name| bytes == legacy_script(name, &claude_root.join(capture_name)).as_bytes())
    {
        return Err(AgentTopError::Setup(format!(
            "Refusing to overwrite custom script at {}",
            script_path.display()
        )));
    }

    let legacy_path = claude_root.join(script_name);
    let is_managed =
        |cmd: &str| cmd == script_cmd || (installed.is_some() && Some(cmd) == legacy_path.to_str());
    let updated_settings = match settings.get_mut("statusLine") {
        Some(Value::Object(hook))
            if hook.get("type").and_then(Value::as_str) == Some("command")
                && hook
                    .get("command")
                    .and_then(Value::as_str)
                    .is_some_and(is_managed) =>
        {
            let changed = hook["command"] != script_cmd;
            if changed {
                hook.insert("command".into(), Value::String(script_cmd));
            }
            changed
        }
        None => {
            settings.insert(
                "statusLine".into(),
                json!({"type": "command", "command": script_cmd}),
            );
            true
        }
        _ => {
            return Err(AgentTopError::Setup(format!(
                "Existing custom `statusLine` detected in {}. Refusing to overwrite; manually chain {} if desired.",
                settings_path.display(),
                script_path.display()
            )));
        }
    };

    let backup_path = if updated_settings && let Some(raw) = &raw_settings {
        backup_settings(&root.join("settings.json.bak"), raw)?
    } else {
        None
    };

    let write_script = installed.as_deref() != Some(script_contents.as_bytes());
    #[cfg(unix)]
    let write_script = write_script || {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(&script_path)?.permissions().mode() & 0o7777 != 0o700
    };
    if write_script {
        atomic_write_with_mode(&script_path, &script_contents, Some(0o700))?;
    }
    if updated_settings {
        let pretty = serde_json::to_string_pretty(&settings)?;
        atomic_write_string(&settings_path, &(pretty + "\n"))?;
    }

    #[cfg(windows)]
    let win_note = " (Note: Windows detected; POSIX sh hook requires Git Bash / WSL to execute.)";
    #[cfg(not(windows))]
    let win_note = "";

    Ok(SetupReport {
        claude_root: claude_root.to_path_buf(),
        script_path: script_path.clone(),
        settings_path: settings_path.clone(),
        backup_path,
        updated_settings,
        message: format!(
            "Claude Code rate-limit hook installed at {} (settings: {}).{win_note}",
            script_path.display(),
            settings_path.display()
        ),
    })
}

fn read_regular_file(path: &Path) -> Result<Option<Vec<u8>>, AgentTopError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Some(fs::read(path)?)),
        Ok(_) => Err(AgentTopError::Setup(format!(
            "Refusing to replace non-regular file at {}",
            path.display()
        ))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn backup_settings(path: &Path, contents: &[u8]) -> Result<Option<PathBuf>, AgentTopError> {
    match new_private_file(path) {
        Ok(mut file) => {
            if let Err(e) = file.write_all(contents).and_then(|_| file.sync_all()) {
                drop(file);
                let _ = fs::remove_file(path);
                return Err(e.into());
            }
            Ok(Some(path.to_owned()))
        }
        Err(e)
            if e.kind() == io::ErrorKind::AlreadyExists
                && fs::symlink_metadata(path)?.is_file() =>
        {
            Ok(None)
        }
        Err(e) => Err(e.into()),
    }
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

fn shell_path(path: &Path) -> Result<String, AgentTopError> {
    let path = path
        .to_str()
        .ok_or_else(|| AgentTopError::Setup("Hook paths must be valid Unicode".into()))?;
    #[cfg(windows)]
    let path = path.replace('\\', "/");
    Ok(format!("'{}'", path.replace('\'', "'\\''")))
}

fn build_statusline_script(quoted_target: &str) -> String {
    format!(
        r#"#!/bin/sh
# Installed by swarmtop --setup (jq-free, atomic rate-limit capture for Claude Code)
set -eu
umask 077
OUT={quoted_target}
TMP="${{OUT}}.tmp.$$"
mkdir "$TMP"
trap 'rm -f "$TMP/payload"; rmdir "$TMP"' 0
trap 'exit 1' HUP INT TERM
cat > "$TMP/payload"
if [ -s "$TMP/payload" ]; then
    mv -f "$TMP/payload" "$OUT"
fi
"#
    )
}

// Match the complete released scripts, not just a filename or installer comment:
// user-edited/chained scripts at our old install path belong to the user.
fn legacy_script(installer: &str, target: &Path) -> String {
    let target_str = target.display();
    format!(
        r#"#!/bin/sh
# Installed by {installer} --setup (jq-free, atomic rate-limit capture for Claude Code)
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
