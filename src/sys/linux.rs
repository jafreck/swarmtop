use std::collections::{HashMap, HashSet};
use std::fs;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};

use rustix::process::{Pid, Signal, kill_process};

use crate::error::SysError;
use crate::model::{ListeningPort, MemoryMetricKind};
use crate::sys::{ProcessInfo, ProcessInspector, ProcessTable, validate_kill_safety};

pub struct LinuxProcessInspector {
    boot_time_secs: u64,
    page_size: u64,
    ticks_per_sec: u64,
}

impl Default for LinuxProcessInspector {
    fn default() -> Self {
        Self::new()
    }
}

impl LinuxProcessInspector {
    pub fn new() -> Self {
        Self {
            boot_time_secs: read_boot_time_secs(),
            page_size: 4096,
            ticks_per_sec: 100,
        }
    }
}

impl ProcessInspector for LinuxProcessInspector {
    fn snapshot_processes(&mut self) -> ProcessTable {
        let mut procs = Vec::new();
        let Ok(entries) = fs::read_dir("/proc") else {
            return ProcessTable::default();
        };

        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            let Ok(pid) = name_str.parse::<u32>() else {
                continue;
            };

            let proc_dir = entry.path();
            let Ok(stat_raw) = fs::read_to_string(proc_dir.join("stat")) else {
                continue;
            };
            let Some((comm, ppid, start_ticks, rss_pages)) = parse_proc_stat(&stat_raw) else {
                continue;
            };

            let start_time_ms = self
                .boot_time_secs
                .saturating_mul(1000)
                .saturating_add(start_ticks.saturating_mul(1000) / self.ticks_per_sec.max(1));

            let cmdline = fs::read(proc_dir.join("cmdline"))
                .ok()
                .map(|bytes| {
                    bytes
                        .split(|&b| b == 0)
                        .filter(|s| !s.is_empty())
                        .map(|s| String::from_utf8_lossy(s).into_owned())
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();

            let exe = fs::read_link(proc_dir.join("exe"))
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();

            let cwd = fs::read_link(proc_dir.join("cwd"))
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();

            let uid = read_proc_uid(&proc_dir.join("status"));

            procs.push(ProcessInfo {
                pid,
                ppid,
                uid,
                start_time_ms,
                comm,
                exe,
                cmdline,
                cwd,
                rss_bytes: rss_pages.saturating_mul(self.page_size),
                tty: None,
            });
        }

        ProcessTable::from_processes(procs)
    }

    fn read_precise_mem(&mut self, pid: u32) -> Option<(u64, u64, MemoryMetricKind)> {
        let rollup_path = format!("/proc/{pid}/smaps_rollup");
        if let Ok(raw) = fs::read_to_string(&rollup_path) {
            let mut pss_kib: u64 = 0;
            let mut swap_pss_kib: u64 = 0;
            let mut found_pss = false;
            for line in raw.lines() {
                if let Some(rest) = line.strip_prefix("Pss:") {
                    if let Some(kb) = parse_kib_field(rest) {
                        pss_kib = kb;
                        found_pss = true;
                    }
                } else if let Some(rest) = line.strip_prefix("SwapPss:")
                    && let Some(kb) = parse_kib_field(rest)
                {
                    swap_pss_kib = kb;
                }
            }
            if found_pss {
                return Some((
                    pss_kib.saturating_mul(1024),
                    swap_pss_kib.saturating_mul(1024),
                    MemoryMetricKind::LinuxPss,
                ));
            }
        }

        // Fallback to /proc/<pid>/statm resident pages
        let statm_path = format!("/proc/{pid}/statm");
        if let Ok(raw) = fs::read_to_string(&statm_path)
            && let Some(rss_pages) = raw
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse::<u64>().ok())
        {
            return Some((
                rss_pages.saturating_mul(self.page_size),
                0,
                MemoryMetricKind::RssFallback,
            ));
        }

        None
    }

    fn open_files_for_pids(&self, pids: &[u32], suffix: &str) -> HashMap<u32, Vec<PathBuf>> {
        read_proc_open_files(pids, suffix)
    }

    fn listening_tcp_ports(&self, target_pids: Option<&HashSet<u32>>) -> Vec<ListeningPort> {
        read_proc_listening_ports(target_pids)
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
        MemoryMetricKind::LinuxPss
    }
}

/// Safely parse `/proc/<pid>/stat` using first `(` and `rfind(')')` so comm names containing
/// spaces or parentheses never corrupt field offsets (Section 11 Amendment #4).
pub fn parse_proc_stat(raw: &str) -> Option<(String, u32, u64, u64)> {
    let open = raw.find('(')?;
    let close = raw.rfind(')')?;
    if close <= open {
        return None;
    }
    let comm = raw[open + 1..close].to_string();
    let after = raw[close + 1..].trim_start();
    let fields: Vec<&str> = after.split_whitespace().collect();
    // fields[0] = state (field 3), fields[1] = ppid (field 4),
    // fields[19] = starttime (field 22), fields[21] = rss (field 24)
    if fields.len() < 22 {
        return None;
    }
    let ppid = fields[1].parse::<u32>().ok()?;
    let start_ticks = fields[19].parse::<u64>().ok()?;
    let rss_pages = fields[21].parse::<u64>().unwrap_or(0);
    Some((comm, ppid, start_ticks, rss_pages))
}

fn read_proc_uid(status_path: &Path) -> Option<u32> {
    let raw = fs::read_to_string(status_path).ok()?;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            return rest.split_whitespace().next()?.parse::<u32>().ok();
        }
    }
    None
}

fn read_boot_time_secs() -> u64 {
    let Ok(raw) = fs::read_to_string("/proc/stat") else {
        return 0;
    };
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("btime ")
            && let Ok(v) = rest.trim().parse::<u64>()
        {
            return v;
        }
    }
    0
}

fn parse_kib_field(rest: &str) -> Option<u64> {
    rest.split_whitespace().next()?.parse::<u64>().ok()
}

pub fn read_proc_open_files(pids: &[u32], suffix: &str) -> HashMap<u32, Vec<PathBuf>> {
    let mut map: HashMap<u32, Vec<PathBuf>> = HashMap::new();
    for &pid in pids {
        let fd_dir = format!("/proc/{pid}/fd");
        let Ok(entries) = fs::read_dir(&fd_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if let Ok(target) = fs::read_link(entry.path()) {
                let target_str = target.to_string_lossy();
                if suffix.is_empty() || target_str.ends_with(suffix) {
                    map.entry(pid).or_default().push(target);
                }
            }
        }
    }
    map
}

pub fn read_proc_listening_ports(target_pids: Option<&HashSet<u32>>) -> Vec<ListeningPort> {
    // 1. Parse listening sockets from /proc/net/tcp and /proc/net/tcp6 (state 0A = TCP_LISTEN).
    let mut inode_to_port: HashMap<u64, (u16, String)> = HashMap::new();
    for (path, is_v6) in [("/proc/net/tcp", false), ("/proc/net/tcp6", true)] {
        if let Ok(raw) = fs::read_to_string(path) {
            for line in raw.lines().skip(1) {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() < 10 || cols[3] != "0A" {
                    continue;
                }
                let Some((addr_hex, port_hex)) = cols[1].split_once(':') else {
                    continue;
                };
                let Ok(port) = u16::from_str_radix(port_hex, 16) else {
                    continue;
                };
                let Ok(inode) = cols[9].parse::<u64>() else {
                    continue;
                };
                let bind_addr = decode_proc_addr(addr_hex, is_v6);
                inode_to_port.insert(inode, (port, bind_addr));
            }
        }
    }

    if inode_to_port.is_empty() {
        return Vec::new();
    }

    // 2. Map socket inodes via /proc/<pid>/fd (only scanning target_pids when provided!).
    let pids_to_scan: Vec<u32> = if let Some(targets) = target_pids {
        targets.iter().copied().collect()
    } else {
        fs::read_dir("/proc")
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
            .collect()
    };

    let mut out = Vec::new();
    for pid in pids_to_scan {
        let fd_dir = format!("/proc/{pid}/fd");
        let Ok(entries) = fs::read_dir(&fd_dir) else {
            continue;
        };
        let mut seen_ports = HashSet::new();
        for entry in entries.flatten() {
            let Ok(link) = fs::read_link(entry.path()) else {
                continue;
            };
            let s = link.to_string_lossy();
            let Some(inode_str) = s.strip_prefix("socket:[").and_then(|r| r.strip_suffix(']'))
            else {
                continue;
            };
            let Ok(inode) = inode_str.parse::<u64>() else {
                continue;
            };
            if let Some((port, bind_addr)) = inode_to_port.get(&inode)
                && seen_ports.insert(*port)
            {
                let command = fs::read_to_string(format!("/proc/{pid}/comm"))
                    .map(|c| c.trim().to_string())
                    .unwrap_or_default();
                out.push(ListeningPort {
                    port: *port,
                    pid,
                    bind_addr: bind_addr.clone(),
                    command,
                });
            }
        }
    }
    out
}

fn decode_proc_addr(hex: &str, is_v6: bool) -> String {
    if !is_v6 {
        if let Ok(v) = u32::from_str_radix(hex, 16) {
            return Ipv4Addr::from(v.to_le_bytes()).to_string();
        }
        return "0.0.0.0".to_string();
    }
    if hex.len() == 32 {
        let mut bytes = [0u8; 16];
        for (i, chunk) in hex.as_bytes().as_chunks::<8>().0.iter().enumerate() {
            if let Ok(s) = std::str::from_utf8(chunk)
                && let Ok(word) = u32::from_str_radix(s, 16)
            {
                bytes[i * 4..(i + 1) * 4].copy_from_slice(&word.to_le_bytes());
            }
        }
        return Ipv6Addr::from(bytes).to_string();
    }
    "::".to_string()
}

pub fn read_proc_environ(pid: u32) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(bytes) = fs::read(format!("/proc/{pid}/environ")) else {
        return map;
    };
    for part in bytes.split(|&b| b == 0) {
        if part.is_empty() {
            continue;
        }
        let s = String::from_utf8_lossy(part);
        if let Some((k, v)) = s.split_once('=') {
            map.insert(k.to_string(), v.to_string());
        }
    }
    map
}
