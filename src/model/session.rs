use serde::{Deserialize, Serialize};

use super::system::{ChildProcess, MemoryStats};
use super::usage::{CostBreakdown, TokenUsage};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionStatus {
    Thinking,
    Executing,
    WaitingForApproval,
    Waiting,
    RateLimited,
    Error,
    Done,
    Unknown,
}

impl SessionStatus {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Thinking | Self::Executing)
    }

    pub fn sort_rank(self) -> u8 {
        match self {
            Self::WaitingForApproval => 0,
            Self::Executing => 1,
            Self::Thinking => 2,
            Self::RateLimited => 3,
            Self::Error => 4,
            Self::Waiting => 5,
            Self::Unknown => 6,
            Self::Done => 7,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Thinking => "Thinking",
            Self::Executing => "Executing",
            Self::WaitingForApproval => "Approval",
            Self::Waiting => "Waiting",
            Self::RateLimited => "RateLimit",
            Self::Error => "Error",
            Self::Done => "Done",
            Self::Unknown => "Unknown",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Thinking | Self::Executing => "●",
            Self::WaitingForApproval => "🔔",
            Self::Waiting => "◐",
            Self::RateLimited => "⊘",
            Self::Error => "✖",
            Self::Done => "○",
            Self::Unknown => "?",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LaunchSurface {
    #[default]
    Cli,
    App,
    Ide,
}

impl LaunchSurface {
    pub fn suffix(self) -> &'static str {
        match self {
            Self::Cli => "",
            Self::App => "a",
            Self::Ide => "i",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSession {
    pub provider: String,
    pub badge: String,
    pub launch_surface: LaunchSurface,
    pub pid: u32,
    pub process_start_ms: u64,
    pub session_id: String,
    pub cwd: String,
    pub project_name: String,
    pub config_root: String,
    pub version: String,
    pub started_at_ms: u64,
    pub last_activity_ms: u64,
    pub status: SessionStatus,
    pub model: String,
    pub model_provider: String,
    pub effort: String,
    pub custom_title: Option<String>,
    pub summary: String,
    pub recap: Option<String>,
    pub current_task: Option<String>,
    pub context_used_tokens: u64,
    pub context_window: u64,
    pub context_percent: f64,
    pub compaction_count: u32,
    pub turn_count: u32,
    pub usage: TokenUsage,
    pub cost: CostBreakdown,
    pub memory: MemoryStats,
    pub owns_process_tree: bool,
    pub git_branch: Option<String>,
    pub git_dirty: bool,
    pub git_added: u32,
    pub git_modified: u32,
    pub tmux: Option<TmuxLocation>,
    pub subagents: Vec<SubagentInfo>,
    pub children: Vec<ChildProcess>,
    pub tool_peek: Vec<ToolPeekEntry>,
    pub pending_approval: Option<ToolPeekEntry>,
    pub chat_tail: Vec<ChatEntry>,
    pub file_accesses: Vec<FileAccess>,
    pub token_history: Vec<u64>,
    pub context_history: Vec<u64>,
}

impl AgentSession {
    pub fn display_badge(&self) -> String {
        format!("{}{}", self.badge, self.launch_surface.suffix())
    }

    pub fn display_summary(&self) -> &str {
        if let Some(title) = self.custom_title.as_deref()
            && !title.is_empty()
        {
            return title;
        }
        if !self.summary.is_empty() {
            return &self.summary;
        }
        self.current_task.as_deref().unwrap_or("(no summary)")
    }

    pub fn total_tokens(&self) -> u64 {
        self.usage.total()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentInfo {
    pub id: String,
    pub name: String,
    pub model: Option<String>,
    pub status: SessionStatus,
    pub tokens: u64,
    #[serde(default)]
    pub cost: Option<CostBreakdown>,
    pub tool_calls: u32,
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolPeekEntry {
    pub tool_call_id: String,
    pub name: String,
    pub arg_preview: String,
    pub state: ToolPeekState,
    pub started_at_ms: u64,
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolPeekState {
    Running,
    PendingApproval,
    Succeeded,
    Failed,
}

impl ToolPeekState {
    pub fn icon(self) -> &'static str {
        match self {
            Self::Running => "▶",
            Self::PendingApproval => "🔔",
            Self::Succeeded => "✓",
            Self::Failed => "✖",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChatRole {
    User,
    Assistant,
    System,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatEntry {
    pub role: ChatRole,
    pub text: String,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileAccessOp {
    Read,
    Write,
    Edit,
    Delete,
}

impl FileAccessOp {
    pub fn tag(self) -> &'static str {
        match self {
            Self::Read => "R",
            Self::Write => "W",
            Self::Edit => "E",
            Self::Delete => "D",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileAccess {
    pub path: String,
    pub op: FileAccessOp,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TmuxLocation {
    pub session: String,
    pub window_index: u32,
    pub window_name: String,
    pub pane_index: u32,
}

impl TmuxLocation {
    pub fn compact_label(&self) -> String {
        format!("{}:{}", self.session, self.window_index)
    }
}
