use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::model::McpServer;
use crate::sys::ProcessTable;
use crate::sys::sanitize::{abbreviate_home, sanitize_terminal_text};

struct DiscoveredMcp {
    server: McpServer,
    match_hints: Vec<String>,
}

/// Discover configured MCP servers across Claude Code, Codex, OpenCode, and Copilot CLI,
/// and correlate them with live running processes in `ProcessTable`.
pub fn collect_mcp_servers(procs: &ProcessTable) -> Vec<McpServer> {
    let mut discovered: Vec<DiscoveredMcp> = Vec::new();
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };

    // 1. Claude Code (~/.claude.json & ~/.claude/settings.json)
    for path in [
        home.join(".claude.json"),
        home.join(".claude/settings.json"),
    ] {
        parse_json_mcp_servers(&path, "claude", &mut discovered);
    }

    // 2. GitHub Copilot CLI ($COPILOT_HOME/mcp-config.json or ~/.copilot/mcp-config.json)
    let copilot_root = std::env::var("COPILOT_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".copilot"));
    parse_json_mcp_servers(
        &copilot_root.join("mcp-config.json"),
        "copilot",
        &mut discovered,
    );

    // 3. OpenCode (~/.config/opencode/opencode.json)
    parse_json_mcp_servers(
        &home.join(".config/opencode/opencode.json"),
        "opencode",
        &mut discovered,
    );

    // 4. Codex ($CODEX_HOME/config.toml or ~/.codex/config.toml)
    let codex_root = std::env::var("CODEX_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".codex"));
    parse_codex_toml_mcp(&codex_root.join("config.toml"), &mut discovered);

    // 5. Correlate configured servers with live processes + detect live `codex mcp-server`
    let mut matched_pids: HashMap<u32, bool> = HashMap::new();
    let mut servers: Vec<McpServer> = Vec::with_capacity(discovered.len());
    for mut item in discovered {
        let name_needle = item.server.name.to_ascii_lowercase();
        if let Some(p) = procs.all().find(|p| {
            let cmd = p.cmdline.to_ascii_lowercase();
            let looks_like_mcp_proc = cmd.contains("mcp")
                || cmd.contains("server")
                || cmd.contains("npx")
                || cmd.contains("uvx");
            if !looks_like_mcp_proc {
                return false;
            }
            if !item.match_hints.is_empty()
                && item.match_hints.iter().any(|hint| cmd.contains(hint))
            {
                return true;
            }
            cmd.contains(&name_needle)
        }) {
            item.server.pid = Some(p.pid);
            item.server.mem_bytes = p.rss_bytes;
            matched_pids.insert(p.pid, true);
        }
        servers.push(item.server);
    }

    for p in procs.all() {
        if matched_pids.contains_key(&p.pid) {
            continue;
        }
        let cmd = p.cmdline.to_ascii_lowercase();
        if cmd.contains("codex") && cmd.contains("mcp-server") {
            servers.push(McpServer {
                name: format!("codex-mcp-{}", p.pid),
                source_agent: "codex".to_string(),
                config_path: None,
                pid: Some(p.pid),
                profile: None,
                mem_bytes: p.rss_bytes,
                active_rollouts: 1,
                total_rollouts: 1,
                last_activity_ms: Some(p.start_time_ms),
            });
        }
    }

    // Deduplicate by (source_agent, name) keeping entries with live PID first
    servers.sort_by(|a, b| {
        b.pid
            .is_some()
            .cmp(&a.pid.is_some())
            .then_with(|| a.source_agent.cmp(&b.source_agent))
            .then_with(|| a.name.cmp(&b.name))
    });
    let mut seen = std::collections::HashSet::new();
    servers.retain(|s| seen.insert((s.source_agent.clone(), s.name.clone())));
    servers
}

fn extract_arg_hints(command: Option<&str>, args: &[&str]) -> Vec<String> {
    let mut hints = Vec::new();
    if let Some(cmd) = command {
        let base = Path::new(cmd)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(cmd)
            .to_ascii_lowercase();
        if !matches!(
            base.as_str(),
            "" | "npx" | "uvx" | "node" | "python" | "python3" | "sh" | "bash" | "docker"
        ) && base.len() >= 3
        {
            hints.push(base);
        }
    }
    for &arg in args {
        let trimmed = arg.trim();
        if trimmed.is_empty() || trimmed.starts_with('-') || trimmed.starts_with('/') {
            continue;
        }
        let cleaned = trimmed
            .rsplit_once('@')
            .filter(|(pkg, _)| !pkg.is_empty())
            .map(|(pkg, _)| pkg)
            .unwrap_or(trimmed)
            .to_ascii_lowercase();
        if cleaned.len() >= 3 {
            hints.push(cleaned);
        }
    }
    hints
}

fn parse_json_mcp_servers(path: &Path, agent: &str, out: &mut Vec<DiscoveredMcp>) {
    let Ok(raw) = fs::read_to_string(path) else {
        return;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    let map = val
        .get("mcpServers")
        .or_else(|| val.get("mcp"))
        .and_then(Value::as_object);
    let Some(obj) = map else {
        return;
    };
    let cfg_label = abbreviate_home(&path.to_string_lossy());
    for (name, cfg) in obj {
        if cfg.get("disabled").and_then(Value::as_bool) == Some(true)
            || cfg.get("enabled").and_then(Value::as_bool) == Some(false)
        {
            continue;
        }
        let command = cfg.get("command").and_then(Value::as_str);
        let args: Vec<&str> = cfg
            .get("args")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        out.push(DiscoveredMcp {
            server: McpServer {
                name: sanitize_terminal_text(name),
                source_agent: agent.to_string(),
                config_path: Some(cfg_label.clone()),
                pid: None,
                profile: None,
                mem_bytes: 0,
                active_rollouts: 0,
                total_rollouts: 0,
                last_activity_ms: None,
            },
            match_hints: extract_arg_hints(command, &args),
        });
    }
}

fn parse_codex_toml_mcp(path: &Path, out: &mut Vec<DiscoveredMcp>) {
    let Ok(raw) = fs::read_to_string(path) else {
        return;
    };
    let Ok(val) = toml::from_str::<toml::Value>(&raw) else {
        return;
    };
    let Some(mcp_table) = val.get("mcp_servers").and_then(toml::Value::as_table) else {
        return;
    };
    let cfg_label = abbreviate_home(&path.to_string_lossy());
    for (name, cfg) in mcp_table {
        if cfg.get("disabled").and_then(toml::Value::as_bool) == Some(true)
            || cfg.get("enabled").and_then(toml::Value::as_bool) == Some(false)
        {
            continue;
        }
        let command = cfg.get("command").and_then(toml::Value::as_str);
        let args: Vec<&str> = cfg
            .get("args")
            .and_then(toml::Value::as_array)
            .map(|arr| arr.iter().filter_map(toml::Value::as_str).collect())
            .unwrap_or_default();
        out.push(DiscoveredMcp {
            server: McpServer {
                name: sanitize_terminal_text(name),
                source_agent: "codex".to_string(),
                config_path: Some(cfg_label.clone()),
                pid: None,
                profile: None,
                mem_bytes: 0,
                active_rollouts: 0,
                total_rollouts: 0,
                last_activity_ms: None,
            },
            match_hints: extract_arg_hints(command, &args),
        });
    }
}
