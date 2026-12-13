use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use sysinfo::{Pid as SysPid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::error::SysError;
use crate::model::{ListeningPort, MemoryMetricKind};
use crate::sys::{ProcessInfo, ProcessInspector, ProcessTable, validate_kill_safety};

pub struct WindowsProcessInspector {
    sys: System,
}

impl Default for WindowsProcessInspector {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsProcessInspector {
    pub fn new() -> Self {
        Self { sys: System::new() }
    }
}

impl ProcessInspector for WindowsProcessInspector {
    fn snapshot_processes(&mut self) -> ProcessTable {
        let refresh = ProcessRefreshKind::nothing()
            .with_cmd(UpdateKind::Always)
            .with_exe(UpdateKind::Always)
            .with_cwd(UpdateKind::Always)
            .with_memory();

        self.sys
            .refresh_processes_specifics(ProcessesToUpdate::All, true, refresh);

        let procs: Vec<ProcessInfo> = self
            .sys
            .processes()
            .iter()
            .map(|(pid, proc_)| {
                let cmdline = proc_
                    .cmd()
                    .iter()
                    .map(|s| s.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join(" ");
                let exe = proc_
                    .exe()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let cwd = proc_
                    .cwd()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();

                ProcessInfo {
                    pid: pid.as_u32(),
                    ppid: proc_.parent().map(|p| p.as_u32()).unwrap_or(0),
                    uid: None,
                    start_time_ms: proc_.start_time().saturating_mul(1000),
                    comm: proc_.name().to_string_lossy().into_owned(),
                    exe,
                    cmdline,
                    cwd,
                    rss_bytes: proc_.memory(),
                    tty: None,
                }
            })
            .collect();

        ProcessTable::from_processes(procs)
    }

    fn read_precise_mem(&mut self, pid: u32) -> Option<(u64, u64, MemoryMetricKind)> {
        self.sys
            .process(SysPid::from_u32(pid))
            .map(|p| (p.memory(), 0, MemoryMetricKind::WindowsWorkingSet))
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
        let sys_pid = SysPid::from_u32(pid);
        self.sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[sys_pid]),
            true,
            ProcessRefreshKind::nothing(),
        );
        let proc_ = self.sys.process(sys_pid).ok_or(SysError::NotFound(pid))?;
        let actual_start = proc_.start_time().saturating_mul(1000);
        if actual_start.abs_diff(expected_start_ms) > 2500 {
            return Err(SysError::PidReused(pid, expected_start_ms, actual_start));
        }
        if proc_.kill() {
            Ok(())
        } else {
            Err(SysError::PermissionDenied(pid))
        }
    }

    fn memory_metric_capability(&self) -> MemoryMetricKind {
        MemoryMetricKind::WindowsWorkingSet
    }
}

/// Async bounded `netstat -ano -p TCP` parser (localized-header agnostic, 2s timeout).
pub async fn async_netstat_listening_ports() -> Vec<ListeningPort> {
    let mut cmd = tokio::process::Command::new("netstat");
    cmd.args(["-ano", "-p", "TCP"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let Ok(Ok(output)) = tokio::time::timeout(Duration::from_secs(2), cmd.output()).await else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    parse_netstat_listening_ports(&text)
}

pub fn parse_netstat_listening_ports(text: &str) -> Vec<ListeningPort> {
    let mut out = Vec::new();
    let mut seen: HashSet<(u32, u16)> = HashSet::new();

    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        // Format: TCP  <local_addr:port>  <foreign_addr:port>  <state>  <pid>
        if cols.len() < 5 || !cols[0].eq_ignore_ascii_case("TCP") {
            continue;
        }
        let foreign = cols[2];
        let state = cols[3];
        let is_listening = state.eq_ignore_ascii_case("LISTENING")
            || state.eq_ignore_ascii_case("ABHÖREN")
            || state.eq_ignore_ascii_case("ECOUTE")
            || foreign.ends_with(":0");
        if !is_listening {
            continue;
        }
        let Ok(pid) = cols[4].parse::<u32>() else {
            continue;
        };
        if pid == 0 {
            continue;
        }
        let local = cols[1];
        let Some(colon) = local.rfind(':') else {
            continue;
        };
        let Ok(port) = local[colon + 1..].parse::<u16>() else {
            continue;
        };
        let bind_addr = local[..colon].trim_matches(['[', ']']).to_string();
        if seen.insert((pid, port)) {
            out.push(ListeningPort {
                port,
                pid,
                bind_addr,
                command: String::new(),
            });
        }
    }
    out
}
