use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MemoryStats {
    pub self_bytes: u64,
    pub tree_bytes: u64,
    pub swap_bytes: u64,
    pub metric: MemoryMetricKind,
    pub process_count: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MemoryMetricKind {
    LinuxPss,
    MacOsPhysFootprint,
    WindowsWorkingSet,
    #[default]
    RssFallback,
}

impl MemoryMetricKind {
    pub fn short_label(self) -> &'static str {
        match self {
            Self::LinuxPss => "PSS",
            Self::MacOsPhysFootprint => "Footprint",
            Self::WindowsWorkingSet => "WorkingSet",
            Self::RssFallback => "RSS",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChildProcess {
    pub pid: u32,
    pub ppid: u32,
    pub start_time_ms: u64,
    pub command: String,
    pub mem_bytes: u64,
    pub listening_ports: Vec<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListeningPort {
    pub port: u16,
    pub pid: u32,
    pub bind_addr: String,
    pub command: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrphanPort {
    pub port: u16,
    pub pid: u32,
    pub process_start_ms: u64,
    pub command: String,
    pub last_project_name: String,
    pub orphaned_since_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServer {
    pub name: String,
    pub source_agent: String,
    pub config_path: Option<String>,
    pub pid: Option<u32>,
    pub profile: Option<String>,
    pub mem_bytes: u64,
    pub active_rollouts: usize,
    pub total_rollouts: usize,
    pub last_activity_ms: Option<u64>,
}
