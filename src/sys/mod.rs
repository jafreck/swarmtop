pub mod sanitize;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "windows")]
pub mod windows;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;

use crate::error::SysError;
use crate::model::{ChildProcess, HostMetrics, ListeningPort, MemoryMetricKind, MemoryStats};

#[derive(Debug, Clone)]
pub struct ProcessInfo {
    pub pid: u32,
    pub ppid: u32,
    pub uid: Option<u32>,
    pub start_time_ms: u64,
    pub comm: String,
    pub exe: String,
    pub cmdline: String,
    pub cwd: String,
    pub rss_bytes: u64,
    pub tty: Option<String>,
}

impl ProcessInfo {
    pub fn display_cmd(&self) -> &str {
        if !self.cmdline.is_empty() {
            &self.cmdline
        } else if !self.exe.is_empty() {
            &self.exe
        } else {
            &self.comm
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ProcessTable {
    by_pid: HashMap<u32, ProcessInfo>,
    children_map: HashMap<u32, Vec<u32>>,
    open_files_by_pid: HashMap<u32, Vec<PathBuf>>,
}

impl ProcessTable {
    pub fn from_processes(procs: Vec<ProcessInfo>) -> Self {
        let mut by_pid = HashMap::with_capacity(procs.len());
        let mut children_map: HashMap<u32, Vec<u32>> = HashMap::new();
        for p in procs {
            if p.ppid != 0 && p.ppid != p.pid {
                children_map.entry(p.ppid).or_default().push(p.pid);
            }
            by_pid.insert(p.pid, p);
        }
        Self {
            by_pid,
            children_map,
            open_files_by_pid: HashMap::new(),
        }
    }

    pub fn set_open_files(&mut self, map: HashMap<u32, Vec<PathBuf>>) {
        self.open_files_by_pid = map;
    }

    pub fn open_files(&self, pid: u32) -> &[PathBuf] {
        self.open_files_by_pid
            .get(&pid)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn is_alive(&self, pid: u32) -> bool {
        pid > 0 && self.by_pid.contains_key(&pid)
    }

    pub fn get(&self, pid: u32) -> Option<&ProcessInfo> {
        self.by_pid.get(&pid)
    }

    pub fn all(&self) -> impl Iterator<Item = &ProcessInfo> {
        self.by_pid.values()
    }

    pub fn len(&self) -> usize {
        self.by_pid.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_pid.is_empty()
    }

    pub fn direct_children(&self, pid: u32) -> &[u32] {
        self.children_map
            .get(&pid)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Return all strict descendants of `root_pid` (excluding `root_pid` itself).
    pub fn descendants(&self, root_pid: u32) -> Vec<u32> {
        let mut out = Vec::new();
        let mut visited = HashSet::new();
        let mut queue = VecDeque::new();
        visited.insert(root_pid);
        queue.push_back(root_pid);

        while let Some(cur) = queue.pop_front() {
            if let Some(kids) = self.children_map.get(&cur) {
                for &k in kids {
                    if visited.insert(k) {
                        out.push(k);
                        queue.push_back(k);
                    }
                }
            }
        }
        out
    }

    /// Return ancestor chain of `pid` starting with `pid` itself up to PID 1 / root.
    pub fn ancestors(&self, pid: u32) -> Vec<u32> {
        let mut out = Vec::new();
        let mut visited = HashSet::new();
        let mut cur = pid;
        while cur > 0 && visited.insert(cur) {
            out.push(cur);
            match self.by_pid.get(&cur) {
                Some(info) if info.ppid > 0 && info.ppid != cur => cur = info.ppid,
                _ => break,
            }
        }
        out
    }

    /// Returns `swarmtop`'s own PID and every ancestor PID up to init/launchd.
    pub fn self_protected_pids(&self) -> HashSet<u32> {
        let me = std::process::id();
        let mut set: HashSet<u32> = self.ancestors(me).into_iter().collect();
        set.insert(0);
        set.insert(1);
        set.insert(me);
        set
    }

    /// Check if `candidate` is a descendant of `ancestor`.
    pub fn is_descendant_of(&self, candidate: u32, ancestor: u32) -> bool {
        if candidate == ancestor {
            return false;
        }
        let mut visited = HashSet::new();
        let mut cur = candidate;
        while cur > 0 && visited.insert(cur) {
            match self.by_pid.get(&cur) {
                Some(info) => {
                    if info.ppid == ancestor {
                        return true;
                    }
                    cur = info.ppid;
                }
                None => break,
            }
        }
        false
    }
}

pub trait ProcessInspector: Send {
    fn snapshot_processes(&mut self) -> ProcessTable;
    fn read_precise_mem(&mut self, pid: u32) -> Option<(u64, u64, MemoryMetricKind)>;
    fn open_files_for_pids(&self, pids: &[u32], suffix: &str) -> HashMap<u32, Vec<PathBuf>>;
    fn listening_tcp_ports(&self, target_pids: Option<&HashSet<u32>>) -> Vec<ListeningPort>;
    fn kill_pid(
        &mut self,
        pid: u32,
        expected_start_ms: u64,
        table: &ProcessTable,
    ) -> Result<(), SysError>;
    fn memory_metric_capability(&self) -> MemoryMetricKind;
}

pub trait HostMetricsProvider: Send {
    fn sample(&mut self) -> Option<HostMetrics>;
}

pub fn default_process_inspector() -> Box<dyn ProcessInspector> {
    #[cfg(target_os = "linux")]
    {
        Box::new(linux::LinuxProcessInspector::new())
    }
    #[cfg(target_os = "macos")]
    {
        Box::new(macos::MacOsProcessInspector::new())
    }
    #[cfg(target_os = "windows")]
    {
        Box::new(windows::WindowsProcessInspector::new())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        Box::new(FallbackProcessInspector::new())
    }
}

pub fn default_host_metrics_provider() -> Box<dyn HostMetricsProvider> {
    Box::new(SysinfoHostMetrics::new())
}

/// Shared cross-platform host CPU/RAM/load provider backed by `sysinfo 0.38`.
pub struct SysinfoHostMetrics {
    sys: sysinfo::System,
    initialized: bool,
}

impl Default for SysinfoHostMetrics {
    fn default() -> Self {
        Self::new()
    }
}

impl SysinfoHostMetrics {
    pub fn new() -> Self {
        let mut sys = sysinfo::System::new();
        sys.refresh_cpu_usage();
        sys.refresh_memory();
        Self {
            sys,
            initialized: false,
        }
    }
}

impl HostMetricsProvider for SysinfoHostMetrics {
    fn sample(&mut self) -> Option<HostMetrics> {
        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();
        let cpu_percent = if self.initialized {
            self.sys.global_cpu_usage()
        } else {
            self.initialized = true;
            self.sys.global_cpu_usage()
        };
        let load_avg_1m = {
            #[cfg(windows)]
            {
                None
            }
            #[cfg(not(windows))]
            {
                Some(sysinfo::System::load_average().one)
            }
        };
        Some(HostMetrics {
            cpu_percent: cpu_percent.clamp(0.0, 100.0),
            mem_used_bytes: self.sys.used_memory(),
            mem_total_bytes: self.sys.total_memory(),
            load_avg_1m,
            cpu_cores: self.sys.cpus().len().max(1),
        })
    }
}

/// Common safety check enforced before sending a kill signal on every OS.
pub fn validate_kill_safety(
    pid: u32,
    expected_start_ms: u64,
    table: &ProcessTable,
) -> Result<&ProcessInfo, SysError> {
    if pid <= 1 {
        return Err(SysError::ProtectedPid(pid, "system init/kernel PID"));
    }
    if pid == std::process::id() {
        return Err(SysError::ProtectedPid(pid, "swarmtop self PID"));
    }
    let protected = table.self_protected_pids();
    if protected.contains(&pid) {
        return Err(SysError::ProtectedPid(pid, "swarmtop ancestor process"));
    }

    let info = table.get(pid).ok_or(SysError::NotFound(pid))?;

    #[cfg(unix)]
    if let Some(target_uid) = info.uid {
        let my_uid = rustix::process::getuid().as_raw();
        if target_uid != my_uid {
            return Err(SysError::UidMismatch(pid));
        }
    }

    if expected_start_ms == 0 {
        return Err(SysError::PidReused(
            pid,
            expected_start_ms,
            info.start_time_ms,
        ));
    }
    let drift = info.start_time_ms.abs_diff(expected_start_ms);
    if drift > 2500 {
        return Err(SysError::PidReused(
            pid,
            expected_start_ms,
            info.start_time_ms,
        ));
    }

    Ok(info)
}

/// Staggered whole-process-tree memory cache & aggregate deduplicator.
#[derive(Debug, Default)]
pub struct TreeMemAllocator {
    cache: HashMap<u32, (u64, u64, MemoryMetricKind)>,
    tick_index: u64,
}

impl TreeMemAllocator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn advance_tick(&mut self, table: &ProcessTable) {
        self.tick_index = self.tick_index.wrapping_add(1);
        self.cache.retain(|pid, _| table.is_alive(*pid));
    }

    pub fn measure_pid(
        &mut self,
        pid: u32,
        table: &ProcessTable,
        inspector: &mut dyn ProcessInspector,
    ) -> (u64, u64, MemoryMetricKind) {
        let needs_refresh =
            !self.cache.contains_key(&pid) || (pid as u64 % 5 == self.tick_index % 5);
        if needs_refresh {
            if let Some(val) = inspector.read_precise_mem(pid) {
                self.cache.insert(pid, val);
                return val;
            }
            let fallback_rss = table.get(pid).map(|p| p.rss_bytes).unwrap_or(0);
            let val = (fallback_rss, 0, MemoryMetricKind::RssFallback);
            self.cache.insert(pid, val);
            return val;
        }
        self.cache.get(&pid).copied().unwrap_or_else(|| {
            let rss = table.get(pid).map(|p| p.rss_bytes).unwrap_or(0);
            (rss, 0, MemoryMetricKind::RssFallback)
        })
    }

    /// Compute whole-tree `MemoryStats` and `ChildProcess` entries for a session rooted at `root_pid`.
    /// `ports_by_pid` attaches any listening TCP ports onto each child process.
    pub fn compute_session_tree(
        &mut self,
        root_pid: u32,
        table: &ProcessTable,
        inspector: &mut dyn ProcessInspector,
        ports_by_pid: &HashMap<u32, Vec<u16>>,
    ) -> (MemoryStats, Vec<ChildProcess>, Vec<u32>) {
        if !table.is_alive(root_pid) {
            return (MemoryStats::default(), Vec::new(), Vec::new());
        }

        let (self_bytes, self_swap, metric) = self.measure_pid(root_pid, table, inspector);
        let descendants = table.descendants(root_pid);

        let mut tree_bytes = self_bytes;
        let mut swap_bytes = self_swap;
        let mut children = Vec::with_capacity(descendants.len());
        let mut all_tree_pids = Vec::with_capacity(descendants.len() + 1);
        all_tree_pids.push(root_pid);

        for child_pid in descendants {
            let (c_mem, c_swap, _) = self.measure_pid(child_pid, table, inspector);
            tree_bytes = tree_bytes.saturating_add(c_mem);
            swap_bytes = swap_bytes.saturating_add(c_swap);
            all_tree_pids.push(child_pid);

            if let Some(info) = table.get(child_pid) {
                children.push(ChildProcess {
                    pid: child_pid,
                    ppid: info.ppid,
                    start_time_ms: info.start_time_ms,
                    command: sanitize::truncate_chars(
                        &sanitize::sanitize_terminal_text(info.display_cmd()),
                        160,
                    ),
                    mem_bytes: c_mem,
                    listening_ports: ports_by_pid.get(&child_pid).cloned().unwrap_or_default(),
                });
            }
        }

        // Prioritize children holding listening ports so they are never truncated out by RAM cap
        children.sort_by_key(|a| (a.listening_ports.is_empty(), std::cmp::Reverse(a.mem_bytes)));
        children.truncate(32);

        let stats = MemoryStats {
            self_bytes,
            tree_bytes,
            swap_bytes,
            metric,
            process_count: all_tree_pids.len(),
        };

        (stats, children, all_tree_pids)
    }

    /// Deduplicated total memory across all sessions (handles shared `codex app-server` PIDs
    /// where `owns_process_tree == false` and nested sessions like Claude spawning Codex).
    pub fn deduplicated_total_bytes(
        &mut self,
        session_pid_sets: &[(bool, &[u32])],
        table: &ProcessTable,
        inspector: &mut dyn ProcessInspector,
    ) -> u64 {
        let mut seen = HashSet::new();
        let mut total = 0u64;
        for &(owns_tree, pids) in session_pid_sets {
            if !owns_tree && pids.is_empty() {
                continue;
            }
            for &pid in pids {
                if seen.insert(pid) {
                    let (mem, _, _) = self.measure_pid(pid, table, inspector);
                    total = total.saturating_add(mem);
                }
            }
        }
        total
    }
}

/// Async bounded helper to read listening TCP ports without blocking UI or collector.
pub async fn async_listening_tcp_ports(target_pids: Option<HashSet<u32>>) -> Vec<ListeningPort> {
    #[cfg(target_os = "macos")]
    {
        let _ = target_pids;
        macos::async_lsof_listening_ports().await
    }
    #[cfg(target_os = "windows")]
    {
        let _ = target_pids;
        windows::async_netstat_listening_ports().await
    }
    #[cfg(target_os = "linux")]
    {
        tokio::task::spawn_blocking(move || linux::read_proc_listening_ports(target_pids.as_ref()))
            .await
            .unwrap_or_default()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = target_pids;
        Vec::new()
    }
}

/// Async bounded helper to inspect open files for specific PIDs (e.g., Codex rollouts, Copilot locks).
pub async fn async_open_files_for_pids(
    pids: Vec<u32>,
    suffix: &'static str,
) -> HashMap<u32, Vec<PathBuf>> {
    if pids.is_empty() {
        return HashMap::new();
    }
    #[cfg(target_os = "macos")]
    {
        macos::async_lsof_open_files(&pids, suffix).await
    }
    #[cfg(target_os = "linux")]
    {
        tokio::task::spawn_blocking(move || linux::read_proc_open_files(&pids, suffix))
            .await
            .unwrap_or_default()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (pids, suffix);
        HashMap::new()
    }
}

/// Lazily read environment variables for a specific PID (used only when jumping via `cmux`).
pub fn read_process_env_lazy(pid: u32) -> HashMap<String, String> {
    #[cfg(target_os = "linux")]
    {
        linux::read_proc_environ(pid)
    }
    #[cfg(target_os = "macos")]
    {
        macos::read_ps_environ(pid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        HashMap::new()
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
struct FallbackProcessInspector;

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
impl FallbackProcessInspector {
    fn new() -> Self {
        Self
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
impl ProcessInspector for FallbackProcessInspector {
    fn snapshot_processes(&mut self) -> ProcessTable {
        ProcessTable::default()
    }
    fn read_precise_mem(&mut self, _pid: u32) -> Option<(u64, u64, MemoryMetricKind)> {
        None
    }
    fn open_files_for_pids(&self, _pids: &[u32], _suffix: &str) -> HashMap<u32, Vec<PathBuf>> {
        HashMap::new()
    }
    fn listening_tcp_ports(&self, _target_pids: Option<&HashSet<u32>>) -> Vec<ListeningPort> {
        Vec::new()
    }
    fn kill_pid(
        &mut self,
        pid: u32,
        expected_start_ms: u64,
        table: &ProcessTable,
    ) -> Result<(), SysError> {
        validate_kill_safety(pid, expected_start_ms, table)?;
        Err(SysError::Os("Unsupported OS".into()))
    }
    fn memory_metric_capability(&self) -> MemoryMetricKind {
        MemoryMetricKind::RssFallback
    }
}
