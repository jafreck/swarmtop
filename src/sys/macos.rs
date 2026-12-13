use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use libproc::libproc::pid_rusage::{RUsageInfoV4, pidrusage};
use rustix::process::{Pid, Signal, kill_process};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::error::SysError;
use crate::model::{ListeningPort, MemoryMetricKind};
use crate::sys::{ProcessInfo, ProcessInspector, ProcessTable, validate_kill_safety};

pub struct MacOsProcessInspector {
    sys: System,
}

impl Default for MacOsProcessInspector {
    fn default() -> Self {
        Self::new()
    }
}

impl MacOsProcessInspector {
    pub fn new() -> Self {
        Self { sys: System::new() }
    }
}

impl ProcessInspector for MacOsProcessInspector {
    fn snapshot_processes(&mut self) -> ProcessTable {
        let refresh = ProcessRefreshKind::nothing()
            .with_cmd(UpdateKind::Always)
            .with_exe(UpdateKind::Always)
            .with_cwd(UpdateKind::Always)
            .with_memory()
            .with_user(UpdateKind::Always);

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
                let uid = proc_.user_id().map(|u| **u);

                ProcessInfo {
                    pid: pid.as_u32(),
                    ppid: proc_.parent().map(|p| p.as_u32()).unwrap_or(0),
                    uid,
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
        let raw_pid = i32::try_from(pid).ok()?;
        match pidrusage::<RUsageInfoV4>(raw_pid) {
            Ok(info) => {
                if info.ri_phys_footprint > 0 {
                    Some((
                        info.ri_phys_footprint,
                        0,
                        MemoryMetricKind::MacOsPhysFootprint,
                    ))
                } else if info.ri_resident_size > 0 {
                    Some((info.ri_resident_size, 0, MemoryMetricKind::RssFallback))
                } else {
                    None
                }
            }
            Err(_) => None,
        }
    }

    fn open_files_for_pids(&self, _pids: &[u32], _suffix: &str) -> HashMap<u32, Vec<PathBuf>> {
        // Populated asynchronously via `async_lsof_open_files` on the slow timer.
        HashMap::new()
    }

    fn listening_tcp_ports(&self, _target_pids: Option<&HashSet<u32>>) -> Vec<ListeningPort> {
        // Populated asynchronously via `async_lsof_listening_ports` on the slow timer.
        Vec::new()
    }

    fn kill_pid(
        &mut self,
        pid: u32,
        expected_start_ms: u64,
        table: &ProcessTable,
    ) -> Result<(), SysError> {
        validate_kill_safety(pid, expected_start_ms, table)?;
        let raw = i32::try_from(pid).map_err(|_| SysError::InvalidPid(pid))?;
        let rpid = Pid::from_raw(raw).ok_or(SysError::InvalidPid(pid))?;
        kill_process(rpid, Signal::TERM).map_err(|e| match e {
            rustix::io::Errno::PERM => SysError::PermissionDenied(pid),
            rustix::io::Errno::SRCH => SysError::NotFound(pid),
            other => SysError::Os(other.to_string()),
        })
    }

    fn memory_metric_capability(&self) -> MemoryMetricKind {
        MemoryMetricKind::MacOsPhysFootprint
    }
}

/// Async bounded `lsof -i -P -n -sTCP:LISTEN -F pcn` (2s timeout, kill_on_drop).
pub async fn async_lsof_listening_ports() -> Vec<ListeningPort> {
    let mut cmd = tokio::process::Command::new("lsof");
    cmd.args(["-i", "-P", "-n", "-sTCP:LISTEN", "-F", "pcn"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let Ok(Ok(output)) = tokio::time::timeout(Duration::from_secs(2), cmd.output()).await else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    parse_lsof_listening_ports(&text)
}

pub fn parse_lsof_listening_ports(text: &str) -> Vec<ListeningPort> {
    let mut out = Vec::new();
    let mut current_pid: Option<u32> = None;
    let mut current_cmd = String::new();
    let mut seen: HashSet<(u32, u16)> = HashSet::new();

    for line in text.lines() {
        if let Some(rest) = line.strip_prefix('p') {
            current_pid = rest.trim().parse::<u32>().ok();
            current_cmd.clear();
        } else if let Some(rest) = line.strip_prefix('c') {
            current_cmd = rest.trim().to_string();
        } else if let Some(rest) = line.strip_prefix('n')
            && let Some(pid) = current_pid
            && let Some((bind_addr, port)) = parse_lsof_host_port(rest)
            && seen.insert((pid, port))
        {
            out.push(ListeningPort {
                port,
                pid,
                bind_addr,
                command: current_cmd.clone(),
            });
        }
    }
    out
}

fn parse_lsof_host_port(field: &str) -> Option<(String, u16)> {
    let clean = field.split_whitespace().next().unwrap_or(field);
    let idx = clean.rfind(':')?;
    let port = clean[idx + 1..].parse::<u16>().ok()?;
    let host = clean[..idx].trim_matches(['[', ']']);
    let bind = if host == "*" || host.is_empty() {
        "0.0.0.0".to_string()
    } else {
        host.to_string()
    };
    Some((bind, port))
}

/// Async bounded `lsof -n -P -p <pids> -F pn` (2s timeout, kill_on_drop).
pub async fn async_lsof_open_files(pids: &[u32], suffix: &str) -> HashMap<u32, Vec<PathBuf>> {
    if pids.is_empty() {
        return HashMap::new();
    }
    let pid_arg = pids
        .iter()
        .take(32)
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");

    let mut cmd = tokio::process::Command::new("lsof");
    cmd.args(["-n", "-P", "-p", &pid_arg, "-F", "pn"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let Ok(Ok(output)) = tokio::time::timeout(Duration::from_secs(2), cmd.output()).await else {
        return HashMap::new();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    parse_lsof_open_files(&text, suffix)
}

pub fn parse_lsof_open_files(text: &str, suffix: &str) -> HashMap<u32, Vec<PathBuf>> {
    let mut map: HashMap<u32, Vec<PathBuf>> = HashMap::new();
    let mut current_pid: Option<u32> = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix('p') {
            current_pid = rest.trim().parse::<u32>().ok();
        } else if let Some(rest) = line.strip_prefix('n')
            && let Some(pid) = current_pid
            && rest.starts_with('/')
            && (suffix.is_empty() || rest.ends_with(suffix))
        {
            map.entry(pid).or_default().push(PathBuf::from(rest));
        }
    }
    map
}

/// Lazily inspect controlling TTY for a macOS PID (used only when jumping via iTerm2).
pub fn read_process_tty(pid: u32) -> Option<String> {
    let output = std::process::Command::new("ps")
        .args(["-o", "tty=", "-p", &pid.to_string()])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let tty = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if tty.is_empty() || tty == "??" || tty == "?" {
        return None;
    }
    if tty.starts_with("/dev/") {
        Some(tty)
    } else {
        Some(format!("/dev/{tty}"))
    }
}

/// Lazily inspect CMUX_* environment variables on macOS via `ps eww` (only invoked on jump!).
pub fn read_ps_environ(pid: u32) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(output) = std::process::Command::new("ps")
        .args(["eww", "-o", "command=", "-p", &pid.to_string()])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return map;
    };
    let text = String::from_utf8_lossy(&output.stdout);
    for token in text.split_whitespace() {
        if let Some((k, v)) = token.split_once('=')
            && k.starts_with("CMUX_")
        {
            map.insert(k.to_string(), v.to_string());
        }
    }
    map
}
