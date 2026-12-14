pub mod git;
pub mod mcp;
pub mod ports;
pub mod tmux;
pub mod watcher;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, watch};

use crate::config::AppConfig;
use crate::model::{
    AggregateMetrics, ListeningPort, McpServer, SNAPSHOT_SCHEMA_VERSION, SchemaDriftWarning,
    Snapshot, TmuxLocation, snapshot::now_ms,
};
use crate::pricing::BurnRateTracker;
use crate::provider::{Provider, ProviderContext, ProviderRegistry};
use crate::sys::{
    HostMetricsProvider, ProcessInspector, ProcessTable, TreeMemAllocator,
    async_listening_tcp_ports, async_open_files_for_pids, default_host_metrics_provider,
    default_process_inspector,
};

use self::git::{GitCache, GitInfo};
use self::mcp::collect_mcp_servers;
use self::ports::OrphanPortTracker;
use self::tmux::{async_query_tmux_panes, resolve_tmux_for_pid};
use self::watcher::DynamicFsWatcher;

/// Cached outputs produced by independent async slow-tick subprocess tasks
/// (`git`, `tmux`, `lsof`/`netstat`). Never blocks UI or fast ticks.
#[derive(Debug, Clone, Default)]
pub struct SlowCaches {
    pub git_by_cwd: HashMap<String, GitInfo>,
    pub tmux_panes: HashMap<u32, TmuxLocation>,
    pub listening_ports: Vec<ListeningPort>,
    pub open_files_by_pid: HashMap<u32, Vec<PathBuf>>,
    pub mcp_servers: Vec<McpServer>,
}

/// Owned mutable collector state moved cleanly into `tokio::task::spawn_blocking`
/// per pass and returned afterward (Section 11 Amendment #1).
pub struct CollectorState {
    pub providers: Vec<Box<dyn Provider>>,
    pub inspector: Box<dyn ProcessInspector>,
    pub host_metrics: Box<dyn HostMetricsProvider>,
    pub mem_alloc: TreeMemAllocator,
    pub burn_tracker: BurnRateTracker,
    pub orphan_tracker: OrphanPortTracker,
    pub interval_ms: u64,
    pub hide_mcp_in_sessions: bool,
    prev_session_tokens: HashMap<String, (u64, u64)>,
}

pub struct PassResult {
    pub snapshot: Snapshot,
    pub active_watch_dirs: Vec<PathBuf>,
    pub active_cwds: Vec<String>,
    pub open_file_target_pids: Vec<u32>,
    pub session_tree_pids: HashSet<u32>,
    pub last_process_table: ProcessTable,
}

impl CollectorState {
    pub fn new(config: &AppConfig, interval_ms: u64) -> Self {
        Self {
            providers: ProviderRegistry::default_providers(config),
            inspector: default_process_inspector(),
            host_metrics: default_host_metrics_provider(),
            mem_alloc: TreeMemAllocator::new(),
            burn_tracker: BurnRateTracker::new(BurnRateTracker::DEFAULT_WINDOW_MS),
            orphan_tracker: OrphanPortTracker::new(),
            interval_ms,
            hide_mcp_in_sessions: config.hide_mcp_in_sessions,
            prev_session_tokens: HashMap::new(),
        }
    }

    /// Apply live configuration changes without dropping warm tailers for still-enabled providers.
    pub fn apply_config(&mut self, config: &AppConfig) {
        self.hide_mcp_in_sessions = config.hide_mcp_in_sessions;
        for &id in &ProviderRegistry::ALL_IDS {
            if !config.is_agent_enabled(id) {
                self.orphan_tracker.drop_provider(id);
            }
        }
        self.providers.retain(|p| config.is_agent_enabled(p.id()));
        let existing: HashSet<&'static str> = self.providers.iter().map(|p| p.id()).collect();
        for &id in &ProviderRegistry::ALL_IDS {
            if config.is_agent_enabled(id)
                && !existing.contains(id)
                && let Some(provider) = ProviderRegistry::provider_by_id(id, config)
            {
                self.providers.push(provider);
            }
        }
    }

    pub fn watch_roots(&self) -> Vec<PathBuf> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for p in &self.providers {
            for r in p.watch_roots() {
                if seen.insert(r.clone()) {
                    out.push(r);
                }
            }
        }
        out
    }

    /// Execute one complete synchronous collection pass (called inside `spawn_blocking`).
    pub fn collect_pass(&mut self, slow: &SlowCaches, refresh_mcp: bool) -> PassResult {
        self.collect_pass_with_options(slow, refresh_mcp, true)
    }

    /// Execute a collection pass with optional rate-tracking (`record_rates = false` for one-shot).
    pub fn collect_pass_with_options(
        &mut self,
        slow: &SlowCaches,
        refresh_mcp: bool,
        record_rates: bool,
    ) -> PassResult {
        let ts_ms = now_ms();

        // Step A: Single OS ProcessTable snapshot
        let mut procs = self.inspector.snapshot_processes();
        if !slow.open_files_by_pid.is_empty() {
            procs.set_open_files(slow.open_files_by_pid.clone());
        } else {
            // On Linux, `/proc/<pid>/fd` is pure Rust & fast — collect directly for Codex/Copilot PIDs
            #[cfg(target_os = "linux")]
            {
                let mut target_pids = Vec::new();
                for p in procs.all() {
                    let c = p.comm.to_ascii_lowercase();
                    if c == "codex" || c == "copilot" || c == "copilot-runtime" {
                        target_pids.push(p.pid);
                    }
                }
                if !target_pids.is_empty() {
                    let fds = self.inspector.open_files_for_pids(&target_pids, "");
                    procs.set_open_files(fds);
                }
            }
        }
        self.mem_alloc.advance_tick(&procs);

        let host = self.host_metrics.sample();

        let ctx = ProviderContext {
            procs: &procs,
            now_ms: ts_ms,
            hide_mcp_in_sessions: self.hide_mcp_in_sessions,
        };

        let mut all_sessions = Vec::new();
        let mut all_quotas = Vec::new();
        let mut schema_drift = Vec::new();
        let mut active_watch_dirs = Vec::new();
        let mut open_file_target_pids = Vec::new();

        // Step B & C: Run each enabled provider + Schema-Drift cross-check (Differentiator #5)
        for provider in &mut self.providers {
            let live_pids: Vec<u32> = procs
                .all()
                .filter(|p| provider.matches_process(p))
                .map(|p| p.pid)
                .collect();

            let out = provider.collect(&ctx);

            if !live_pids.is_empty() && (out.sessions.is_empty() || !out.parse_errors.is_empty()) {
                let reason = if !out.parse_errors.is_empty() {
                    out.parse_errors.join("; ")
                } else {
                    format!(
                        "{} live {} PID(s) running, but 0 sessions parsed from {}",
                        live_pids.len(),
                        provider.id(),
                        out.data_path
                    )
                };
                schema_drift.push(SchemaDriftWarning {
                    provider: provider.id().to_string(),
                    live_pids,
                    data_path: out.data_path.clone(),
                    reason,
                    hint: "Run `swarmtop --doctor` for schema details".to_string(),
                });
            }

            active_watch_dirs.extend(out.active_watch_dirs);
            open_file_target_pids.extend(out.open_file_target_pids);
            all_sessions.extend(out.sessions);
            all_quotas.extend(out.quotas);
        }

        // Index listening ports by PID
        let mut ports_by_pid: HashMap<u32, Vec<u16>> = HashMap::new();
        for lp in &slow.listening_ports {
            ports_by_pid.entry(lp.pid).or_default().push(lp.port);
        }

        // Step D & E: Enrich with whole-tree memory, git, tmux, burn rate, and deduplicate aggregate RAM
        let mut session_tree_map: HashMap<(String, String), Vec<u32>> = HashMap::new();
        let mut tree_cache_by_pid: HashMap<
            u32,
            (
                crate::model::MemoryStats,
                Vec<crate::model::ChildProcess>,
                Vec<u32>,
            ),
        > = HashMap::new();
        let mut all_tree_pids_flat: HashSet<u32> = HashSet::new();
        let mut active_burn_keys: HashSet<String> = HashSet::new();
        let mut active_cwds_set: HashSet<String> = HashSet::new();
        let mut active_token_rate_per_sec = 0.0_f64;

        for s in &mut all_sessions {
            if !s.cwd.is_empty() {
                active_cwds_set.insert(s.cwd.clone());
            }

            if let Some(git) = slow.git_by_cwd.get(&s.cwd) {
                if git.branch.is_some() {
                    s.git_branch = git.branch.clone();
                }
                s.git_dirty = git.dirty;
                s.git_added = git.added;
                s.git_modified = git.modified;
            }

            s.tmux = resolve_tmux_for_pid(s.pid, &procs, &slow.tmux_panes);

            let (mem, children, tree_pids) = tree_cache_by_pid
                .entry(s.pid)
                .or_insert_with(|| {
                    self.mem_alloc.compute_session_tree(
                        s.pid,
                        &procs,
                        self.inspector.as_mut(),
                        &ports_by_pid,
                    )
                })
                .clone();
            s.memory = mem;
            s.children = children;
            for &tp in &tree_pids {
                all_tree_pids_flat.insert(tp);
            }
            session_tree_map.insert((s.provider.clone(), s.session_id.clone()), tree_pids);

            let bkey = format!("{}:{}", s.provider, s.session_id);
            active_burn_keys.insert(bkey.clone());
            if record_rates {
                s.cost.burn_rate_usd_per_hour =
                    self.burn_tracker.record(&bkey, ts_ms, s.cost.total_usd);

                let billed = s.usage.active_billed_tokens();
                if let Some(&(prev_ts, prev_tok)) = self.prev_session_tokens.get(&bkey) {
                    let dt_secs = (ts_ms.saturating_sub(prev_ts) as f64) / 1000.0;
                    if dt_secs > 0.1 && billed >= prev_tok {
                        active_token_rate_per_sec += (billed - prev_tok) as f64 / dt_secs;
                    }
                }
                self.prev_session_tokens.insert(bkey, (ts_ms, billed));
            } else {
                s.cost.burn_rate_usd_per_hour = 0.0;
            }
        }

        if record_rates {
            self.burn_tracker.retain_keys(&active_burn_keys);
            self.prev_session_tokens
                .retain(|k, _| active_burn_keys.contains(k));
        }

        // Sort sessions cleanly: active/approval first, then newest activity
        all_sessions.sort_by(|a, b| {
            a.status
                .sort_rank()
                .cmp(&b.status.sort_rank())
                .then_with(|| b.last_activity_ms.cmp(&a.last_activity_ms))
                .then_with(|| a.pid.cmp(&b.pid))
        });

        // Deduplicated aggregate RAM across shared app-server & nested sessions
        let pid_sets: Vec<(bool, Vec<u32>)> = all_sessions
            .iter()
            .map(|s| {
                let pids = session_tree_map
                    .get(&(s.provider.clone(), s.session_id.clone()))
                    .cloned()
                    .unwrap_or_default();
                (s.owns_process_tree, pids)
            })
            .collect();
        let pid_slices: Vec<(bool, &[u32])> = pid_sets
            .iter()
            .map(|(owns, v)| (*owns, v.as_slice()))
            .collect();
        let total_tree_mem_bytes =
            self.mem_alloc
                .deduplicated_total_bytes(&pid_slices, &procs, self.inspector.as_mut());

        let total_tokens: u64 = all_sessions.iter().map(|s| s.total_tokens()).sum();

        let total_cost_usd: f64 = all_sessions
            .iter()
            .map(|s| s.cost.total_usd)
            .fold(0.0_f64, |a, b| a + b);
        let total_cache_savings_usd: f64 = all_sessions
            .iter()
            .map(|s| s.cost.cache_savings_usd)
            .fold(0.0_f64, |a, b| a + b);
        let global_burn_rate: f64 = all_sessions
            .iter()
            .map(|s| s.cost.burn_rate_usd_per_hour)
            .fold(0.0_f64, |a, b| a + b);

        let aggregate = AggregateMetrics {
            total_sessions: all_sessions.len(),
            active_sessions: all_sessions.iter().filter(|s| s.status.is_active()).count(),
            waiting_approval_sessions: all_sessions
                .iter()
                .filter(|s| s.status == crate::model::SessionStatus::WaitingForApproval)
                .count(),
            total_tokens,
            active_token_rate_per_sec,
            total_cost_usd,
            burn_rate_usd_per_hour: global_burn_rate,
            total_cache_savings_usd,
            total_tree_mem_bytes,
        };

        let orphan_ports = self.orphan_tracker.update(
            &all_sessions,
            &session_tree_map,
            &slow.listening_ports,
            &procs,
            ts_ms,
        );

        let mcp_servers = if refresh_mcp || slow.mcp_servers.is_empty() {
            collect_mcp_servers(&procs)
        } else {
            slow.mcp_servers.clone()
        };

        // Deduplicate quotas by source (keeping latest updated_at_ms)
        let mut quota_by_src: HashMap<String, crate::model::QuotaInfo> = HashMap::new();
        for q in all_quotas {
            quota_by_src
                .entry(q.source.clone())
                .and_modify(|existing| {
                    if q.updated_at_ms.unwrap_or(0) >= existing.updated_at_ms.unwrap_or(0) {
                        *existing = q.clone();
                    }
                })
                .or_insert(q);
        }
        let mut quotas: Vec<_> = quota_by_src.into_values().collect();
        quotas.sort_by(|a, b| a.source.cmp(&b.source));

        let snapshot = Snapshot {
            schema_version: SNAPSHOT_SCHEMA_VERSION,
            generated_at_ms: ts_ms,
            interval_ms: self.interval_ms,
            host,
            aggregate,
            sessions: all_sessions,
            quotas,
            orphan_ports,
            mcp_servers,
            schema_drift,
        };

        PassResult {
            snapshot,
            active_watch_dirs,
            active_cwds: active_cwds_set.into_iter().collect(),
            open_file_target_pids,
            session_tree_pids: all_tree_pids_flat,
            last_process_table: procs,
        }
    }
}

/// Handle to control the background async `CollectorEngine`.
pub struct CollectorHandle {
    pub snap_rx: watch::Receiver<Arc<Snapshot>>,
    pub manual_refresh_tx: mpsc::Sender<()>,
    pub config_tx: watch::Sender<AppConfig>,
    pub stop_tx: watch::Sender<bool>,
}

/// Spawn the full event-driven async `CollectorEngine` on the Tokio runtime.
pub fn spawn_collector_engine(config: AppConfig, interval_ms: u64) -> CollectorHandle {
    let initial = Arc::new(Snapshot::empty(interval_ms));
    let (snap_tx, snap_rx) = watch::channel(initial);
    let (manual_tx, mut manual_rx) = mpsc::channel::<()>(8);
    let (config_tx, mut config_rx) = watch::channel(config.clone());
    let (stop_tx, mut stop_rx) = watch::channel(false);

    tokio::spawn(async move {
        let mut state_opt = Some(CollectorState::new(&config, interval_ms));
        let static_roots = state_opt
            .as_ref()
            .map(CollectorState::watch_roots)
            .unwrap_or_default();

        let (fs_tx, mut fs_rx) = mpsc::channel::<()>(32);
        let mut fs_watcher = DynamicFsWatcher::start(static_roots, fs_tx);

        let mut git_cache = GitCache::new();
        let mut slow_caches = SlowCaches::default();

        // Prime initial tmux & port caches asynchronously on startup
        let (init_tmux, init_ports) =
            tokio::join!(async_query_tmux_panes(), async_listening_tcp_ports(None),);
        if let Some(panes) = init_tmux {
            slow_caches.tmux_panes = panes;
        }
        slow_caches.listening_ports = init_ports;

        let mut fast_timer = tokio::time::interval(Duration::from_millis(interval_ms));
        fast_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        let mut slow_timer = tokio::time::interval(Duration::from_millis(
            interval_ms.saturating_mul(5).max(5000),
        ));
        slow_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        let mut last_pass = Instant::now() - Duration::from_secs(10);
        let mut last_cwds: Vec<String> = Vec::new();
        let mut last_open_file_pids: Vec<u32> = Vec::new();
        let mut last_tree_pids: HashSet<u32> = HashSet::new();

        loop {
            let mut do_slow = false;
            let mut is_fs_wake = false;
            let mut pending_config: Option<AppConfig> = None;

            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                    continue;
                }
                res = config_rx.changed() => {
                    if res.is_err() {
                        break;
                    }
                    pending_config = Some(config_rx.borrow().clone());
                    do_slow = true;
                }
                _ = fast_timer.tick() => {}
                _ = slow_timer.tick() => {
                    do_slow = true;
                }
                Some(()) = fs_rx.recv() => {
                    is_fs_wake = true;
                }
                Some(()) = manual_rx.recv() => {
                    do_slow = true;
                }
            }

            // Debounce rapid FS wakeups (>= 250ms cooldown)
            if is_fs_wake && last_pass.elapsed() < Duration::from_millis(250) {
                continue;
            }

            if do_slow {
                fs_watcher.sync_static_roots();
                let cwds_clone = last_cwds.clone();
                let of_pids = last_open_file_pids.clone();
                let tree_pids = if last_tree_pids.is_empty() {
                    None
                } else {
                    Some(last_tree_pids.clone())
                };

                let (tmux_res, ports_res, open_files_res, _) = tokio::join!(
                    async_query_tmux_panes(),
                    async_listening_tcp_ports(tree_pids),
                    async_open_files_for_pids(of_pids, ""),
                    git_cache.refresh_cwds(cwds_clone),
                );
                if let Some(panes) = tmux_res {
                    slow_caches.tmux_panes = panes;
                }
                slow_caches.listening_ports = ports_res;
                slow_caches.open_files_by_pid = open_files_res;
                slow_caches.git_by_cwd = git_cache.snapshot_map();
            }

            let Some(mut state) = state_opt.take() else {
                break;
            };
            if let Some(new_cfg) = pending_config {
                state.apply_config(&new_cfg);
                fs_watcher.add_static_roots(&state.watch_roots());
            }
            let slow_clone = slow_caches.clone();
            let join_res = tokio::task::spawn_blocking(move || {
                let res = state.collect_pass(&slow_clone, do_slow);
                (state, res)
            })
            .await;

            match join_res {
                Ok((returned_state, pass)) => {
                    state_opt = Some(returned_state);
                    last_pass = Instant::now();
                    last_cwds = pass.active_cwds;
                    last_open_file_pids = pass.open_file_target_pids;
                    last_tree_pids = pass.session_tree_pids;
                    slow_caches.mcp_servers = pass.snapshot.mcp_servers.clone();
                    fs_watcher.sync_dynamic_dirs(&pass.active_watch_dirs);

                    // Prime open-files + git right after first pass discovers live sessions
                    if !last_cwds.is_empty() && slow_caches.git_by_cwd.is_empty() {
                        git_cache.refresh_cwds(last_cwds.clone()).await;
                        slow_caches.git_by_cwd = git_cache.snapshot_map();
                    }

                    let _ = snap_tx.send(Arc::new(pass.snapshot));
                }
                Err(e) => {
                    tracing::error!(error = %e, "Collector blocking task panicked");
                    break;
                }
            }
        }
    });

    CollectorHandle {
        snap_rx,
        manual_refresh_tx: manual_tx,
        config_tx,
        stop_tx,
    }
}

/// Run a single complete collection pass (used by `--once`, `--json`, and tests).
pub async fn collect_once(config: &AppConfig, interval_ms: u64) -> Snapshot {
    let mut state = CollectorState::new(config, interval_ms);
    let mut slow = SlowCaches::default();

    let (tmux_res, ports_res) =
        tokio::join!(async_query_tmux_panes(), async_listening_tcp_ports(None),);
    if let Some(panes) = tmux_res {
        slow.tmux_panes = panes;
    }
    slow.listening_ports = ports_res;

    // First pass discovers active CWDs and live Codex/Copilot PIDs (no synthetic rate delta)
    let slow_first = slow.clone();
    let (mut state, pass1) = tokio::task::spawn_blocking(move || {
        let r = state.collect_pass_with_options(&slow_first, true, false);
        (state, r)
    })
    .await
    .expect("collect_once pass1 failed");

    // Enrich with git & open-files if any live sessions/PIDs were discovered
    let mut git_cache = GitCache::new();
    let (open_files, _) = tokio::join!(
        async_open_files_for_pids(pass1.open_file_target_pids, ""),
        git_cache.refresh_cwds(pass1.active_cwds),
    );
    slow.git_by_cwd = git_cache.snapshot_map();
    let need_second_pass = !slow.git_by_cwd.is_empty() || !open_files.is_empty();
    slow.open_files_by_pid = open_files;

    if need_second_pass {
        let (_, pass2) = tokio::task::spawn_blocking(move || {
            let r = state.collect_pass_with_options(&slow, true, false);
            (state, r)
        })
        .await
        .expect("collect_once pass2 failed");
        pass2.snapshot
    } else {
        pass1.snapshot
    }
}
