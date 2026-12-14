pub mod claude;
pub mod codex;
pub mod copilot;
pub mod opencode;

use std::path::PathBuf;

use crate::config::AppConfig;
use crate::model::{AgentSession, QuotaInfo};
use crate::sys::{ProcessInfo, ProcessTable};

pub struct ProviderContext<'a> {
    pub procs: &'a ProcessTable,
    pub now_ms: u64,
    pub hide_mcp_in_sessions: bool,
}

#[derive(Debug, Default)]
pub struct ProviderOutput {
    pub sessions: Vec<AgentSession>,
    pub quotas: Vec<QuotaInfo>,
    pub parse_errors: Vec<String>,
    pub active_watch_dirs: Vec<PathBuf>,
    pub data_path: String,
    /// Live PIDs that benefit from slow-tick open-file inspection (`lsof`/`/proc/<pid>/fd`).
    pub open_file_target_pids: Vec<u32>,
}

#[derive(Debug, Clone)]
pub struct ProviderDiagnostic {
    pub provider: String,
    pub badge: String,
    pub roots: Vec<(PathBuf, bool)>,
    pub live_pids: Vec<u32>,
    pub schema_info: String,
    pub warnings: Vec<String>,
}

/// Core extensibility trait: adding a 5th coding agent requires implementing this trait
/// in a single file and registering it in `ProviderRegistry::default_providers`.
pub trait Provider: Send {
    fn id(&self) -> &'static str;
    fn badge(&self) -> &'static str;
    fn watch_roots(&self) -> Vec<PathBuf>;
    fn matches_process(&self, proc: &ProcessInfo) -> bool;
    fn collect(&mut self, ctx: &ProviderContext<'_>) -> ProviderOutput;
    fn diagnose(&self, ctx: &ProviderContext<'_>) -> ProviderDiagnostic;
}

pub struct ProviderRegistry;

impl ProviderRegistry {
    pub const ALL_IDS: [&'static str; 4] = ["claude", "codex", "opencode", "copilot"];

    pub fn provider_by_id(id: &str, config: &AppConfig) -> Option<Box<dyn Provider>> {
        match id {
            "claude" => Some(Box::new(claude::ClaudeProvider::from_config(config))),
            "codex" => Some(Box::new(codex::CodexProvider::from_env())),
            "opencode" => Some(Box::new(opencode::OpenCodeProvider::from_env())),
            "copilot" => Some(Box::new(copilot::CopilotProvider::from_env())),
            _ => None,
        }
    }

    pub fn default_providers(config: &AppConfig) -> Vec<Box<dyn Provider>> {
        Self::ALL_IDS
            .iter()
            .filter(|&&id| config.is_agent_enabled(id))
            .filter_map(|&id| Self::provider_by_id(id, config))
            .collect()
    }
}
