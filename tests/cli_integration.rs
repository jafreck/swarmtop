use std::fs;
use std::process::Command;

use serde_json::Value;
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
    assert!(run_setup_in(&claude_root).is_ok());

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

#[test]
fn config_toml_edit_preserves_comments_and_unknown_keys() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    fs::write(
        &cfg_path,
        "# User top comment\ntheme = \"btop\" # inline comment\ncustom_user_key = \"keep-me\"\n",
    )
    .unwrap();

    let mut cfg = AppConfig::load(&cfg_path).unwrap();
    assert!(!cfg.hide_completed_subagents);
    cfg.theme = "dracula".to_string();
    cfg.bell = true;
    cfg.hide_completed_subagents = true;
    cfg.save_preserving_comments(&cfg_path).unwrap();

    let saved = fs::read_to_string(&cfg_path).unwrap();
    assert!(saved.contains("# User top comment"));
    assert!(saved.contains("custom_user_key = \"keep-me\""));
    assert!(saved.contains("theme = \"dracula\""));
    assert!(saved.contains("bell = true"));
    assert!(AppConfig::load(&cfg_path).unwrap().hide_completed_subagents);
}
