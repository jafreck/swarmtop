use std::fmt::Write;

use crate::collector::{CollectorState, SlowCaches};
use crate::config::AppConfig;
use crate::jump::JumpRegistry;
use crate::model::snapshot::now_ms;
use crate::provider::ProviderContext;
use crate::sys::sanitize::abbreviate_home;

/// Run `swarmtop --doctor`: completely offline environment, provider schema,
/// schema-drift, memory-metric capability, and jumper diagnostic report.
pub fn run_doctor(config: &AppConfig) -> String {
    let mut state = CollectorState::new(config, 2000);
    let pass = state.collect_pass_with_options(&SlowCaches::default(), true, false);
    let ctx = ProviderContext {
        procs: &pass.last_process_table,
        now_ms: now_ms(),
        hide_mcp_in_sessions: config.hide_mcp_in_sessions,
    };

    let mut out = String::new();
    let _ = writeln!(
        out,
        "swarmtop v{} — Offline Diagnostics (--doctor)",
        env!("CARGO_PKG_VERSION")
    );
    let _ = writeln!(
        out,
        "================================================================"
    );
    let _ = writeln!(
        out,
        "OS / Arch        : {} / {}",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    let _ = writeln!(
        out,
        "Memory metric    : {:?}",
        state.inspector.memory_metric_capability()
    );
    let _ = writeln!(
        out,
        "Offline pricing  : genai-prices 0.3 bundled (zero HTTP crates)"
    );
    let _ = writeln!(out, "Live OS processes: {}", pass.last_process_table.len());

    let _ = writeln!(out, "\nProviders:");
    for provider in &state.providers {
        let diag = provider.diagnose(&ctx);
        let _ = writeln!(
            out,
            "  [{}] {} — live PIDs: {:?}",
            diag.badge, diag.provider, diag.live_pids
        );
        for (root, exists) in &diag.roots {
            let _ = writeln!(
                out,
                "      path: {} ({})",
                abbreviate_home(&root.to_string_lossy()),
                if *exists { "exists" } else { "missing" }
            );
        }
        let _ = writeln!(out, "      schema: {}", diag.schema_info);
        for w in &diag.warnings {
            let _ = writeln!(out, "      note: {w}");
        }
    }

    let _ = writeln!(out, "\nSchema-Drift Check:");
    if pass.snapshot.schema_drift.is_empty() {
        let _ = writeln!(
            out,
            "  OK — no schema drift detected across active providers."
        );
    } else {
        for d in &pass.snapshot.schema_drift {
            let _ = writeln!(
                out,
                "  ⚠ [{}] PIDs {:?} ({}): {}",
                d.provider, d.live_pids, d.data_path, d.reason
            );
        }
    }

    let _ = writeln!(out, "\nTerminal Jumpers:");
    let registry = JumpRegistry::new();
    for (name, avail) in registry.availability_report() {
        let _ = writeln!(
            out,
            "  {:<10}: {}",
            name,
            if avail { "available" } else { "unavailable" }
        );
    }

    let _ = writeln!(
        out,
        "\nDetected Sessions: {} active / {} total | MCP servers: {}",
        pass.snapshot.aggregate.active_sessions,
        pass.snapshot.aggregate.total_sessions,
        pass.snapshot.mcp_servers.len()
    );

    out
}
