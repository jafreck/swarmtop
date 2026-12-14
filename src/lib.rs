#![forbid(unsafe_code)]

pub mod cli;
pub mod collector;
pub mod config;
pub mod demo;
pub mod doctor;
pub mod error;
pub mod jump;
pub mod model;
pub mod notify_bell;
pub mod pricing;
pub mod provider;
pub mod setup;
pub mod sys;
pub mod tailer;
pub mod theme;
pub mod ui;

use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::io::{self, Write as _};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tracing_subscriber::EnvFilter;

use crate::cli::Cli;
use crate::collector::{collect_once, spawn_collector_engine};
use crate::config::AppConfig;
use crate::demo::build_demo_snapshot;
use crate::doctor::run_doctor;
use crate::error::AgentTopError;
use crate::model::Snapshot;
use crate::setup::run_setup_default;
use crate::sys::sanitize::{
    format_age, format_bytes, format_tokens, format_usd, truncate_display_width,
};
use crate::theme::Theme;
use crate::ui::{TuiRunOptions, run_tui};

pub async fn run(cli: Cli) -> Result<(), AgentTopError> {
    let is_tui_mode = !cli.once && !cli.json && !cli.doctor && !cli.setup;
    init_tracing(&cli, is_tui_mode)?;

    // Validate --theme immediately so invalid themes exit with clear error
    if let Some(t) = cli.theme.as_deref() {
        let _ = Theme::by_name(t)?;
    }

    let config_path = cli.config.clone().unwrap_or_else(AppConfig::default_path);
    let config = AppConfig::load(&config_path)?;
    let interval_ms = cli.clamped_interval_ms();

    if cli.setup {
        let report = run_setup_default()?;
        println!("{}", report.message);
        if let Some(bak) = report.backup_path {
            println!("Backup saved to {}", bak.display());
        }
        return Ok(());
    }

    if cli.doctor {
        let report = run_doctor(&config);
        print!("{report}");
        return Ok(());
    }

    if cli.json {
        return run_json_mode(&cli, &config, interval_ms).await;
    }

    if cli.once {
        let snap = if cli.demo {
            build_demo_snapshot(interval_ms)
        } else {
            collect_once(&config, interval_ms).await
        };
        print!("{}", format_once_table(&snap));
        return Ok(());
    }

    // Interactive async TUI mode
    let bell_override = if cli.bell {
        Some(true)
    } else if cli.no_bell {
        Some(false)
    } else {
        None
    };

    let opts = TuiRunOptions {
        config: config.clone(),
        config_path: &config_path,
        theme_override: cli.theme.as_deref(),
        bell_override,
        mouse: cli.mouse,
        exit_on_jump: cli.exit_on_jump,
        demo: cli.demo,
    };

    if cli.demo {
        let demo_snap = Arc::new(build_demo_snapshot(interval_ms));
        let (_tx, rx) = watch::channel(demo_snap);
        run_tui(opts, rx, None, None, None).await
    } else {
        let handle = spawn_collector_engine(config, interval_ms);
        run_tui(
            opts,
            handle.snap_rx,
            Some(handle.manual_refresh_tx),
            Some(handle.config_tx),
            Some(handle.stop_tx),
        )
        .await
    }
}

async fn run_json_mode(
    cli: &Cli,
    config: &AppConfig,
    interval_ms: u64,
) -> Result<(), AgentTopError> {
    if !cli.watch {
        let snap = if cli.demo {
            build_demo_snapshot(interval_ms)
        } else {
            collect_once(config, interval_ms).await
        };
        println!("{}", serde_json::to_string_pretty(&snap)?);
        return Ok(());
    }

    // Streaming NDJSON mode (`--json --watch`) backed by a persistent stateful collector
    if cli.demo {
        let mut ticker = tokio::time::interval(Duration::from_millis(interval_ms));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => break,
                _ = ticker.tick() => {
                    let snap = build_demo_snapshot(interval_ms);
                    if !write_watch_snapshot(&snap)? {
                        break;
                    }
                }
            }
        }
        return Ok(());
    }

    let handle = spawn_collector_engine(config.clone(), interval_ms);
    let mut snap_rx = handle.snap_rx;
    let mut ticker = tokio::time::interval(Duration::from_millis(interval_ms));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    // Wait for the first real snapshot from the collector before emitting tick 0
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {
            let _ = handle.stop_tx.send(true);
            return Ok(());
        }
        res = snap_rx.changed() => {
            if res.is_err() {
                return Ok(());
            }
        }
    }

    // Consume the immediate initial tick so subsequent emissions are spaced by `interval_ms`.
    ticker.tick().await;

    loop {
        let snap = snap_rx.borrow().clone();
        if !write_watch_snapshot(&snap)? {
            break;
        }
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = ticker.tick() => {}
        }
    }
    let _ = handle.stop_tx.send(true);
    Ok(())
}

/// A closed downstream reader is a normal end to an NDJSON stream.
fn write_watch_snapshot(snap: &Snapshot) -> Result<bool, AgentTopError> {
    let record = serde_json::to_string(snap)?;
    match writeln!(io::stdout().lock(), "{record}") {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(false),
        Err(err) => Err(err.into()),
    }
}

/// Format a crisp human-readable table for `swarmtop --once`.
pub fn format_once_table(snap: &Snapshot) -> String {
    let mut out = String::new();
    let agg = &snap.aggregate;
    let _ = writeln!(
        out,
        "swarmtop v{} | active {}/{} | waiting_approval {} | Σ MEM {} | Spend {} ({}/hr) | Cache saved {}",
        env!("CARGO_PKG_VERSION"),
        agg.active_sessions,
        agg.total_sessions,
        agg.waiting_approval_sessions,
        format_bytes(agg.total_tree_mem_bytes),
        format_usd(agg.total_cost_usd),
        format_usd(agg.burn_rate_usd_per_hour),
        format_usd(agg.total_cache_savings_usd),
    );
    let _ = writeln!(
        out,
        "{:<5} {:<10} {:<16} {:<18} {:>6} {:>8} {:>8} {:>7} {:>6}  SUMMARY",
        "AGT", "STATUS", "PROJECT", "MODEL", "CTX%", "TOKENS", "COST", "RAM", "AGE"
    );
    let _ = writeln!(out, "{}", "-".repeat(110));

    if snap.sessions.is_empty() {
        let _ = writeln!(out, "(no live agent sessions detected)");
    } else {
        for s in &snap.sessions {
            let cost_str = if s.cost.pricing_matched {
                format_usd(s.cost.total_usd)
            } else {
                "~$?".to_string()
            };
            let _ = writeln!(
                out,
                "{:<5} {:<10} {:<16} {:<18} {:>5.1}% {:>8} {:>8} {:>7} {:>6}  {}",
                s.display_badge(),
                s.status.label(),
                truncate_display_width(&s.project_name, 16),
                truncate_display_width(&s.model, 18),
                s.context_percent,
                format_tokens(s.total_tokens()),
                cost_str,
                format_bytes(s.memory.tree_bytes),
                format_age(snap.generated_at_ms, s.started_at_ms),
                truncate_display_width(s.display_summary(), 48),
            );
        }
    }

    if !snap.orphan_ports.is_empty() {
        let _ = writeln!(out, "\nOrphan Listening Ports:");
        for o in &snap.orphan_ports {
            let _ = writeln!(
                out,
                "  :{}  pid={}  {}  (from {})",
                o.port, o.pid, o.command, o.last_project_name
            );
        }
    }

    if !snap.schema_drift.is_empty() {
        let _ = writeln!(out, "\nSchema-Drift Warnings:");
        for d in &snap.schema_drift {
            let _ = writeln!(out, "  ⚠ [{}] {}: {}", d.provider, d.data_path, d.reason);
        }
    }

    out
}

/// Initialize tracing cleanly (Section 11 Amendment #8):
/// - In TUI mode: NEVER write to stdout or stderr; only write when `--log-file` is explicitly given.
/// - In CLI/--json mode: write to stderr ONLY when `RUST_LOG` is set (or to `--log-file` if given).
fn init_tracing(cli: &Cli, is_tui_mode: bool) -> Result<(), AgentTopError> {
    if let Some(log_path) = &cli.log_file {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)
            .map_err(|err| {
                io::Error::new(
                    err.kind(),
                    format!("opening log file {}: {err}", log_path.display()),
                )
            })?;
        let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_ansi(false)
            .with_writer(file)
            .try_init()
            .map_err(|err| AgentTopError::Config(format!("initializing file logging: {err}")))?;
        return Ok(());
    }

    if !is_tui_mode
        && std::env::var_os("RUST_LOG").is_some()
        && let Ok(filter) = EnvFilter::try_from_default_env()
    {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .try_init();
    }
    Ok(())
}
