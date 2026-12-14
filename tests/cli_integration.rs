use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};
use swarmtop::config::AppConfig;
use swarmtop::model::SNAPSHOT_SCHEMA_VERSION;
use swarmtop::setup::run_setup_in;
use tempfile::TempDir;

fn swarmtop_bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_swarmtop"))
}

#[test]
fn watch_exits_cleanly_when_its_reader_closes() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;

    let tmp = TempDir::new().unwrap();
    let mut child = swarmtop_bin()
        .args([
            "--demo",
            "--json",
            "--watch",
            "--interval-ms",
            "500",
            "--config",
        ])
        .arg(tmp.path().join("config.toml"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first_record = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut first_record)
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        serde_json::from_str::<Value>(&first_record).unwrap()["schema_version"],
        1
    );
}

#[test]
fn explicit_log_file_open_error_is_reported() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("missing").join("diagnostics.log");
    let output = swarmtop_bin()
        .args(["--demo", "--once", "--log-file"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains(path.to_str().unwrap()));
}

#[test]
fn cli_demo_once_and_json_schema_v1() {
    let once_out = swarmtop_bin()
        .args(["--demo", "--once"])
        .output()
        .expect("failed to execute swarmtop --demo --once");
    assert!(once_out.status.success());
    let stdout = String::from_utf8_lossy(&once_out.stdout);
    assert!(stdout.contains("ironmill"));
    assert!(stdout.contains("swarmtop"));
    assert!(stdout.contains("Orphan Listening Ports"));
    assert!(stdout.contains("Schema-Drift Warnings"));

    let json_out = swarmtop_bin()
        .args(["--demo", "--json"])
        .output()
        .expect("failed to execute swarmtop --demo --json");
    assert!(json_out.status.success());
    let val: Value = serde_json::from_slice(&json_out.stdout).expect("valid JSON snapshot");
    assert_eq!(
        val["schema_version"].as_u64(),
        Some(SNAPSHOT_SCHEMA_VERSION as u64)
    );
    assert!(val["generated_at_ms"].as_u64().unwrap() > 0);
    assert_eq!(val["sessions"].as_array().unwrap().len(), 4);
    assert!(!val["quotas"].as_array().unwrap().is_empty());
    assert!(!val["orphan_ports"].as_array().unwrap().is_empty());
    assert!(!val["mcp_servers"].as_array().unwrap().is_empty());
    assert!(!val["schema_drift"].as_array().unwrap().is_empty());
}

#[test]
fn cli_doctor_and_invalid_theme() {
    let tmp = TempDir::new().unwrap();
    let doc_out = swarmtop_bin()
        .arg("--doctor")
        .env("HOME", tmp.path())
        .output()
        .expect("failed to run --doctor");
    assert!(doc_out.status.success());
    let text = String::from_utf8_lossy(&doc_out.stdout);
    assert!(text.contains("Offline Diagnostics (--doctor)"));
    assert!(text.contains("genai-prices 0.3 bundled"));
    assert!(text.contains("Terminal Jumpers"));

    let bad_theme = swarmtop_bin()
        .args(["--demo", "--once", "--theme", "nonexistent-palette"])
        .output()
        .expect("failed to run invalid theme");
    assert!(!bad_theme.status.success());
    let err = String::from_utf8_lossy(&bad_theme.stderr);
    assert!(err.contains("Invalid theme"));
}

#[test]
fn setup_atomic_non_destructive_and_custom_statusline_guard() {
    let tmp = TempDir::new().unwrap();
    let claude_root = tmp.path().join(".claude");
    fs::create_dir_all(&claude_root).unwrap();

    // 1. Existing settings.json without statusLine -> creates .bak + installs hook cleanly
    fs::write(
        claude_root.join("settings.json"),
        r#"{"permissions":{"allow":["Bash(cargo test:*)"]}}"#,
    )
    .unwrap();

    let rep = run_setup_in(&claude_root).unwrap();
    assert!(rep.script_path.exists());
    assert!(claude_root.join("settings.json.bak").exists());
    let updated: Value =
        serde_json::from_str(&fs::read_to_string(claude_root.join("settings.json")).unwrap())
            .unwrap();
    assert!(updated["permissions"]["allow"].is_array());
    assert!(
        updated["statusLine"]["command"]
            .as_str()
            .unwrap()
            .contains("agenttop-statusline.sh")
    );

    // 2. Idempotent second run succeeds cleanly
    let rerun = run_setup_in(&claude_root).unwrap();
    assert!(!rerun.updated_settings);
    assert!(rerun.backup_path.is_none());

    // 3. Existing custom statusLine -> MUST refuse without overwriting!
    fs::write(
        claude_root.join("settings.json"),
        r#"{"statusLine":{"type":"command","command":"/usr/local/bin/my-custom-bar.sh"}}"#,
    )
    .unwrap();
    let err = run_setup_in(&claude_root);
    assert!(err.is_err());
    let still_custom = fs::read_to_string(claude_root.join("settings.json")).unwrap();
    assert!(still_custom.contains("my-custom-bar.sh"));

    // 4. Malformed settings.json -> MUST refuse untouched!
    fs::write(claude_root.join("settings.json"), "{ invalid json").unwrap();
    assert!(run_setup_in(&claude_root).is_err());
    assert_eq!(
        fs::read_to_string(claude_root.join("settings.json")).unwrap(),
        "{ invalid json"
    );
}

fn legacy_hook(root: &Path, installer: &str) -> String {
    format!(
        r#"#!/bin/sh
# Installed by {installer} --setup (jq-free, atomic rate-limit capture for Claude Code)
set -eu
OUT="{}"
TMP="${{OUT}}.tmp.$$"
PAYLOAD="$(cat)"
if [ -n "$PAYLOAD" ]; then
    printf '%s\n' "$PAYLOAD" > "$TMP"
    mv -f "$TMP" "$OUT"
fi
"#,
        root.join("agenttop-rate-limits.json").display()
    )
}

#[test]
fn setup_refusals_leave_scripts_and_backups_untouched() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let script = root.join("agenttop-statusline.sh");
    let settings = root.join("settings.json");
    let backup = root.join("settings.json.bak");
    let legacy = legacy_hook(root, "swarmtop");
    fs::write(&script, &legacy).unwrap();

    for existing in [
        "{ invalid json".to_owned(), "[]".into(),
        json!({"statusLine":{"type":"command","command":"/other/agenttop-statusline.sh"}}).to_string(),
        json!({"statusLine":{"type":"command","command": format!("{} && custom-bar", script.display())}}).to_string(),
        json!({"statusLine":{"type":"custom","command":script}}).to_string(),
        json!({"statusLine":{"padding":3}}).to_string(),
    ] {
        fs::write(&settings, &existing).unwrap();
        assert!(run_setup_in(root).is_err());
        assert_eq!(fs::read_to_string(&settings).unwrap(), existing);
        assert_eq!(fs::read_to_string(&script).unwrap(), legacy);
        assert!(!backup.exists());
    }

    // Even the correct path and installer header aren't proof an edited file is ours.
    let edited = format!("{legacy}custom-bar\n");
    fs::write(&script, &edited).unwrap();
    for existing in [
        "{}".to_owned(),
        json!({"statusLine":{"type":"command","command":script}}).to_string(),
    ] {
        fs::write(&settings, &existing).unwrap();
        assert!(run_setup_in(root).is_err());
        assert_eq!(fs::read_to_string(&script).unwrap(), edited);
        assert_eq!(fs::read_to_string(&settings).unwrap(), existing);
        assert!(!backup.exists());
    }
}

#[test]
fn setup_upgrades_released_hooks_without_losing_statusline_options() {
    let tmp = TempDir::new().unwrap();
    for installer in ["agenttop", "swarmtop"] {
        let root = tmp.path().join(installer);
        fs::create_dir(&root).unwrap();
        let script = root.join("agenttop-statusline.sh");
        let legacy = legacy_hook(&root, installer);
        fs::write(&script, &legacy).unwrap();
        let settings = root.join("settings.json");
        let options =
            json!({"type":"command","command":script,"padding":4,"future":{"custom":true}});
        let original = json!({"statusLine":options}).to_string();
        fs::write(&settings, &original).unwrap();
        let backup = root.join("settings.json.bak");
        if installer == "agenttop" {
            fs::write(&backup, "original backup").unwrap();
        }

        let report = run_setup_in(&root).unwrap();
        assert!(report.updated_settings);
        if installer == "agenttop" {
            assert!(report.backup_path.is_none());
            assert_eq!(fs::read_to_string(backup).unwrap(), "original backup");
        } else {
            assert_eq!(
                fs::read_to_string(report.backup_path.unwrap()).unwrap(),
                original
            );
        }
        assert_ne!(fs::read_to_string(&script).unwrap(), legacy);
        let mut saved: Value = serde_json::from_slice(&fs::read(&settings).unwrap()).unwrap();
        assert_ne!(saved["statusLine"]["command"], options["command"]);
        saved["statusLine"]["command"] = options["command"].clone();
        assert_eq!(saved["statusLine"], options);
        assert!(!run_setup_in(&root).unwrap().updated_settings);
    }
}

#[cfg(unix)]
#[test]
fn setup_hook_runs_from_quoted_paths_and_captures_privately() {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;

    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("workspace's \"dir\" $HOME");
    let report = run_setup_in(&root).unwrap();
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(report.settings_path.as_path()), 0o600);
    assert_eq!(mode(report.script_path.as_path()), 0o700);
    let settings: Value =
        serde_json::from_slice(&fs::read(&report.settings_path).unwrap()).unwrap();
    let payload = br#"{"rate_limits":{"five_hour":{"used_percentage":42}}}"#;
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(settings["statusLine"]["command"].as_str().unwrap())
        .current_dir(tmp.path())
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(payload).unwrap();
    assert!(child.wait().unwrap().success());
    let capture = root.join("agenttop-rate-limits.json");
    assert_eq!(fs::read(&capture).unwrap(), payload);
    assert_eq!(mode(&capture), 0o600);
    assert!(!run_setup_in(&root).unwrap().updated_settings);
    assert!(!root.join("settings.json.bak").exists());
}

#[cfg(unix)]
#[test]
fn settings_and_config_replacements_preserve_access_modes() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let settings = root.join("settings.json");
    fs::write(&settings, "{}").unwrap();
    fs::set_permissions(&settings, fs::Permissions::from_mode(0o640)).unwrap();
    let backup = run_setup_in(root).unwrap().backup_path.unwrap();
    assert_eq!(
        fs::metadata(settings).unwrap().permissions().mode() & 0o777,
        0o640
    );
    assert_eq!(
        fs::metadata(backup).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let cfg = root.join("config.toml");
    AppConfig::default().save_preserving_comments(&cfg).unwrap();
    assert_eq!(
        fs::metadata(&cfg).unwrap().permissions().mode() & 0o777,
        0o600
    );
    fs::set_permissions(&cfg, fs::Permissions::from_mode(0o400)).unwrap();
    AppConfig::default().save_preserving_comments(&cfg).unwrap();
    assert_eq!(
        fs::metadata(&cfg).unwrap().permissions().mode() & 0o777,
        0o400
    );
}

#[test]
fn config_save_refuses_malformed_live_edits() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("config.toml");
    let cfg = AppConfig::load(&path).unwrap();
    for invalid in ["theme = ", "panels = false", "[panels]\nquota = 'oops'"] {
        fs::write(&path, invalid).unwrap();
        assert!(cfg.save_preserving_comments(&path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
    }
}

#[test]
fn config_toml_edit_preserves_comments_and_unknown_keys() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    fs::write(
        &cfg_path,
        "# User top comment\ntheme = \"btop\" # inline comment\ncustom_user_key = \"keep-me\"\nhidden_agents = [\n  'codex', # inactive\n] # agents\npanels = { quota = true, other = 42 } # panel choices\n",
    )
    .unwrap();

    let mut cfg = AppConfig::load(&cfg_path).unwrap();
    assert!(!cfg.hide_completed_subagents);
    cfg.theme = "dracula".to_string();
    cfg.bell = true;
    cfg.hide_completed_subagents = true;
    cfg.panels.quota = false;
    cfg.save_preserving_comments(&cfg_path).unwrap();

    let saved = fs::read_to_string(&cfg_path).unwrap();
    assert!(saved.contains("# User top comment"));
    assert!(saved.contains("custom_user_key = \"keep-me\""));
    assert!(saved.contains("theme = \"dracula\" # inline comment"));
    assert!(saved.contains("other = 42"));
    assert!(saved.contains("# panel choices"));
    assert!(saved.contains("hidden_agents = [\n  'codex', # inactive\n] # agents"));
    assert!(saved.contains("bell = true"));
    let loaded = AppConfig::load(&cfg_path).unwrap();
    assert!(loaded.hide_completed_subagents);
    assert!(!loaded.panels.quota);

    cfg.hidden_agents.clear();
    cfg.save_preserving_comments(&cfg_path).unwrap();
    assert!(AppConfig::load(&cfg_path).unwrap().hidden_agents.is_empty());
}
