use serde::{Deserialize, Serialize};

use super::session::AgentSession;
use super::system::{McpServer, OrphanPort};
use super::usage::QuotaInfo;

pub const SNAPSHOT_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub schema_version: u32,
    pub generated_at_ms: u64,
    pub interval_ms: u64,
    pub host: Option<HostMetrics>,
    pub aggregate: AggregateMetrics,
    pub sessions: Vec<AgentSession>,
    pub quotas: Vec<QuotaInfo>,
    pub orphan_ports: Vec<OrphanPort>,
    pub mcp_servers: Vec<McpServer>,
    pub schema_drift: Vec<SchemaDriftWarning>,
}

impl Snapshot {
    pub fn empty(interval_ms: u64) -> Self {
        Self {
            schema_version: SNAPSHOT_SCHEMA_VERSION,
            generated_at_ms: now_ms(),
            interval_ms,
            host: None,
            aggregate: AggregateMetrics::default(),
            sessions: Vec::new(),
            quotas: Vec::new(),
            orphan_ports: Vec::new(),
            mcp_servers: Vec::new(),
            schema_drift: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostMetrics {
    pub cpu_percent: f32,
    pub mem_used_bytes: u64,
    pub mem_total_bytes: u64,
    pub load_avg_1m: Option<f64>,
    pub cpu_cores: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AggregateMetrics {
    pub total_sessions: usize,
    pub active_sessions: usize,
    pub waiting_approval_sessions: usize,
    pub total_tokens: u64,
    pub active_token_rate_per_sec: f64,
    pub total_cost_usd: f64,
    pub burn_rate_usd_per_hour: f64,
    pub total_cache_savings_usd: f64,
    pub total_tree_mem_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SchemaDriftWarning {
    pub provider: String,
    pub live_pids: Vec<u32>,
    pub data_path: String,
    pub reason: String,
    pub hint: String,
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
