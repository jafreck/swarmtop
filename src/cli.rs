use std::path::PathBuf;

use clap::Parser;

/// Zero-config, provably offline async Rust btop for AI coding agents.
///
/// PRIVACY NOTICE: `--json` outputs local session metadata including `summary`, `cwd`,
/// `tool_peek`, and redacted `chat_tail`. `swarmtop` never sends data over the network;
/// treat JSON snapshots as private local output.
#[derive(Debug, Clone, Parser)]
#[command(name = "swarmtop", version, about, long_about = None)]
pub struct Cli {
    /// Collect once, print a formatted summary table, and exit.
    #[arg(long)]
    pub once: bool,

    /// Emit versioned JSON snapshot (schema_version = 1) to stdout.
    #[arg(long)]
    pub json: bool,

    /// Stream newline-delimited JSON snapshots until interrupted or the reader closes (requires --json).
    #[arg(long, requires = "json")]
    pub watch: bool,

    /// Run with a rich synthetic multi-agent demo dataset (all 4 agents + subagents + approval + drift).
    #[arg(long)]
    pub demo: bool,

    /// Override UI theme name (btop, dracula, catppuccin, tokyo-night, gruvbox, nord, light, white, high-contrast, protanopia, deuteranopia, tritanopia).
    #[arg(long)]
    pub theme: Option<String>,

    /// Enable opt-in mouse click/scroll capture in TUI mode.
    #[arg(long)]
    pub mouse: bool,

    /// Custom TOML configuration file path.
    #[arg(long)]
    pub config: Option<PathBuf>,

    /// Fast refresh interval in milliseconds (minimum 500ms).
    #[arg(long, default_value_t = 2000)]
    pub interval_ms: u64,

    /// Enable Waiting-for-Approval terminal BEL + OSC 9 notifications.
    #[arg(long, conflicts_with = "no_bell")]
    pub bell: bool,

    /// Disable Waiting-for-Approval terminal BEL + OSC 9 notifications.
    #[arg(long, conflicts_with = "bell")]
    pub no_bell: bool,

    /// Exit the TUI cleanly after a successful terminal jump.
    #[arg(long)]
    pub exit_on_jump: bool,

    /// Safely install the non-destructive Claude Code StatusLine rate-limit hook.
    #[arg(long)]
    pub setup: bool,

    /// Run offline environment, database/JSONL schema, schema-drift, and jumper diagnostics.
    #[arg(long)]
    pub doctor: bool,

    /// Write diagnostic tracing logs to a file (keeps TUI stdout/stderr completely clean).
    #[arg(long, env = "AGENTTOP_LOG_FILE")]
    pub log_file: Option<PathBuf>,
}

impl Cli {
    pub fn clamped_interval_ms(&self) -> u64 {
        self.interval_ms.max(500)
    }
}
