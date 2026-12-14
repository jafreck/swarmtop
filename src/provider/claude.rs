use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::config::AppConfig;
use crate::model::{
    AgentSession, CallUsage, ChatEntry, ChatRole, CostBreakdown, FileAccess, FileAccessOp,
    LaunchSurface, MemoryStats, QuotaInfo, QuotaWindow, SessionStatus, SubagentInfo, TokenUsage,
    ToolPeekEntry, ToolPeekState,
};
use crate::pricing::{context_window_for_model, price_call};
use crate::provider::{Provider, ProviderContext, ProviderDiagnostic, ProviderOutput};
use crate::sys::ProcessInfo;
use crate::sys::sanitize::{
    abbreviate_home, normalize_slashes, parse_timestamp_ms, project_name_from_cwd, redact_secrets,
    sanitize_terminal_text, truncate_chars,
};
use crate::tailer::{TailerCache, TailerMetrics};

const APPROVAL_DELAY_MS: u64 = 3_000;
const MAX_CHAT_TAIL: usize = 12;
const MAX_TOOL_PEEK: usize = 16;
const MAX_FILE_ACCESSES: usize = 200;
const MAX_HISTORY: usize = 64;

#[derive(Debug, Default)]
struct ClaudeTranscriptState {
    session_id: String,
    cwd: String,
    version: String,
    model: String,
    effort: String,
    started_at_ms: u64,
    last_activity_ms: u64,
    custom_title: Option<String>,
    away_summary_headline: Option<String>,
    recap: Option<String>,
    ai_title: Option<String>,
    first_prompt: Option<String>,
    turn_count: u32,
    compaction_count: u32,
    context_used_tokens: u64,
    usage: TokenUsage,
    cost: CostBreakdown,
    /// Deduplicates Claude streaming usage lines by `message.id` (Amendment #3).
    seen_messages: HashMap<String, (CallUsage, CostBreakdown)>,
    /// Retained subagent totals so disappearing finished subagents keep their rollup (#180).
    retained_subagents: HashMap<PathBuf, RetainedSubagent>,
    open_tools: HashMap<String, ToolPeekEntry>,
    tool_peek: Vec<ToolPeekEntry>,
    chat_tail: Vec<ChatEntry>,
    file_accesses: Vec<FileAccess>,
    token_history: Vec<u64>,
    context_history: Vec<u64>,
    last_event_kind: ClaudeLastEvent,
    parse_errors: usize,
    lines_seen: usize,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum ClaudeLastEvent {
    #[default]
    None,
    UserTurn,
    AssistantText,
    AssistantToolUse,
    RateLimited,
    Error,
}

#[derive(Debug, Clone, Default)]
struct RetainedSubagent {
    id: String,
    name: String,
    model: Option<String>,
    usage: TokenUsage,
    cost: CostBreakdown,
    tool_calls: u32,
    started_at_ms: u64,
    last_activity_ms: u64,
    active: bool,
}

#[derive(Debug, Default)]
struct SubagentTranscriptState {
    id: String,
    name: String,
    model: Option<String>,
    started_at_ms: u64,
    last_activity_ms: u64,
    usage: TokenUsage,
    cost: CostBreakdown,
    seen_messages: HashMap<String, (CallUsage, CostBreakdown)>,
    open_tool_ids: HashSet<String>,
    tool_calls: u32,
    last_event_kind: ClaudeLastEvent,
}

pub struct ClaudeProvider {
    roots: Vec<PathBuf>,
    main_tailer: TailerCache<ClaudeTranscriptState>,
    subagent_tailer: TailerCache<SubagentTranscriptState>,
}

impl ClaudeProvider {
    pub fn from_config(config: &AppConfig) -> Self {
        let mut raw_roots = Vec::new();
        if let Ok(env_dir) = std::env::var("CLAUDE_CONFIG_DIR")
            && !env_dir.trim().is_empty()
        {
            raw_roots.push(PathBuf::from(env_dir));
        }
        if let Some(home) = dirs::home_dir() {
            raw_roots.push(home.join(".claude"));
        }
        raw_roots.extend(config.claude_config_dirs.iter().cloned());

        let mut seen = HashSet::new();
        let mut roots = Vec::new();
        for r in raw_roots {
            let key = fs::canonicalize(&r).unwrap_or_else(|_| r.clone());
            if seen.insert(key) {
                roots.push(r);
            }
        }
        Self::with_roots(roots)
    }

    pub fn with_roots(roots: Vec<PathBuf>) -> Self {
        Self {
            roots,
            main_tailer: TailerCache::new(),
            subagent_tailer: TailerCache::new(),
        }
    }

    pub fn tailer_metrics(&self) -> (&TailerMetrics, &TailerMetrics) {
        (&self.main_tailer.metrics, &self.subagent_tailer.metrics)
    }

    fn resolve_transcript_path(root: &Path, cwd: &str, session_id: &str) -> Option<PathBuf> {
        let projects_dir = root.join("projects");
        let encoded = encode_claude_project_dir(cwd);
        let direct = projects_dir
            .join(&encoded)
            .join(format!("{session_id}.jsonl"));
        if fs::symlink_metadata(&direct).is_ok_and(|m| m.file_type().is_file()) {
            return Some(direct);
        }

        // Amendment #3 fallback: stat-probe `<root>/projects/*/<session_id>.jsonl`
        if let Ok(entries) = fs::read_dir(&projects_dir) {
            for entry in entries.flatten() {
                let candidate = entry.path().join(format!("{session_id}.jsonl"));
                if fs::symlink_metadata(&candidate).is_ok_and(|m| m.file_type().is_file()) {
                    return Some(candidate);
                }
            }
        }
        None
    }

    fn collect_subagent_files(transcript_path: &Path, session_id: &str) -> Vec<PathBuf> {
        let Some(project_dir) = transcript_path.parent() else {
            return Vec::new();
        };
        let subagents_root = project_dir.join(session_id).join("subagents");
        let mut files = Vec::new();
        walk_subagent_jsonl(&subagents_root, &mut files, 0);
        files.sort();
        files
    }

    fn read_rate_limits(root: &Path) -> Option<QuotaInfo> {
        for name in ["agenttop-rate-limits.json", "abtop-rate-limits.json"] {
            let path = root.join(name);
            let Ok(raw) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(val) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            if let Some(q) = parse_claude_rate_limits(&val) {
                return Some(q);
            }
        }
        None
    }
}

impl Provider for ClaudeProvider {
    fn id(&self) -> &'static str {
        "claude"
    }

    fn badge(&self) -> &'static str {
        "CC"
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for root in &self.roots {
            out.push(root.join("sessions"));
            out.push(root.clone());
        }
        out
    }

    fn matches_process(&self, proc: &ProcessInfo) -> bool {
        let comm = proc.comm.to_ascii_lowercase();
        let exe = normalize_slashes(&proc.exe).to_ascii_lowercase();
        let cmd = normalize_slashes(&proc.cmdline).to_ascii_lowercase();

        if comm == "claude" || comm == "claude.exe" {
            return true;
        }
        if exe.ends_with("/claude")
            || exe.ends_with("/claude.exe")
            || exe.contains("/claude/claude-code/")
            || exe.contains("/extensions/anthropic.claude-code")
        {
            return true;
        }
        cmd.contains("@anthropic-ai/claude-code")
            || cmd.contains("/claude/claude-code/")
            || cmd.contains("/extensions/anthropic.claude-code")
    }

    fn collect(&mut self, ctx: &ProviderContext<'_>) -> ProviderOutput {
        let mut output = ProviderOutput {
            data_path: self
                .roots
                .first()
                .map(|p| abbreviate_home(&p.to_string_lossy()))
                .unwrap_or_else(|| "~/.claude".to_string()),
            ..Default::default()
        };

        let mut active_main_paths = HashSet::new();
        let mut active_sub_paths = HashSet::new();
        let mut seen_sessions = HashSet::new();

        for root in &self.roots {
            if let Some(q) = Self::read_rate_limits(root) {
                output.quotas.push(q);
            }

            let sessions_dir = root.join("sessions");
            let Ok(entries) = fs::read_dir(&sessions_dir) else {
                continue;
            };

            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }

                // #188 LIVE-PID GATE: Parse PID from filename BEFORE opening ANY file!
                let stem_pid = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .and_then(|s| s.parse::<u32>().ok());
                if let Some(pid) = stem_pid
                    && !ctx.procs.is_alive(pid)
                {
                    continue;
                }

                let Ok(raw) = fs::read_to_string(&path) else {
                    continue;
                };
                let Ok(meta) = serde_json::from_str::<Value>(&raw) else {
                    continue;
                };

                let pid = meta
                    .get("pid")
                    .and_then(Value::as_u64)
                    .map(|p| p as u32)
                    .or(stem_pid)
                    .unwrap_or(0);

                // Second live-PID gate in case filename wasn't numeric.
                if !ctx.procs.is_alive(pid) {
                    continue;
                }

                let session_id = meta
                    .get("sessionId")
                    .or_else(|| meta.get("session_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if session_id.is_empty() || !seen_sessions.insert((pid, session_id.clone())) {
                    continue;
                }

                let proc_info = ctx.procs.get(pid);
                let cwd = meta
                    .get("cwd")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .or_else(|| proc_info.map(|p| p.cwd.clone()).filter(|s| !s.is_empty()))
                    .unwrap_or_default();

                let started_at_ms = meta
                    .get("startedAt")
                    .or_else(|| meta.get("started_at"))
                    .and_then(|v| {
                        v.as_u64()
                            .or_else(|| v.as_str().and_then(parse_timestamp_ms))
                    })
                    .unwrap_or_else(|| proc_info.map(|p| p.start_time_ms).unwrap_or(ctx.now_ms));

                let launch_surface = proc_info
                    .map(classify_claude_launch_surface)
                    .unwrap_or(LaunchSurface::Cli);

                let transcript_path = Self::resolve_transcript_path(root, &cwd, &session_id);
                if let Some(tp) = &transcript_path {
                    active_main_paths.insert(tp.clone());
                    if let Some(parent_dir) = tp.parent() {
                        output.active_watch_dirs.push(parent_dir.to_path_buf());
                    }
                    let sub_dir = tp.parent().map(|p| p.join(&session_id).join("subagents"));
                    if let Some(sd) = sub_dir
                        && sd.is_dir()
                    {
                        output.active_watch_dirs.push(sd);
                    }
                    if let Err(e) = self.main_tailer.tail_file(tp, fold_claude_line) {
                        output
                            .parse_errors
                            .push(format!("claude tail {}: {e}", tp.display()));
                    }
                }

                // Collect & tail nested subagents (#157, #180)
                let sub_files = transcript_path
                    .as_deref()
                    .map(|tp| Self::collect_subagent_files(tp, &session_id))
                    .unwrap_or_default();

                let mut current_subagent_infos = Vec::new();
                let mut any_subagent_working = false;

                for sf in &sub_files {
                    active_sub_paths.insert(sf.clone());
                    let _ = self.subagent_tailer.tail_file(sf, fold_subagent_line);
                    if let Some(cursor) = self.subagent_tailer.get(sf) {
                        let st = &cursor.state;
                        let is_active = !st.open_tool_ids.is_empty()
                            || matches!(
                                st.last_event_kind,
                                ClaudeLastEvent::UserTurn | ClaudeLastEvent::AssistantToolUse
                            );
                        if is_active {
                            any_subagent_working = true;
                        }
                        let sub_id = if !st.id.is_empty() {
                            st.id.clone()
                        } else {
                            sf.file_stem()
                                .and_then(|s| s.to_str())
                                .unwrap_or("agent")
                                .to_string()
                        };
                        let sub_name = if !st.name.is_empty() {
                            st.name.clone()
                        } else {
                            sub_id.clone()
                        };
                        let duration_ms =
                            if st.last_activity_ms >= st.started_at_ms && st.started_at_ms > 0 {
                                Some(st.last_activity_ms - st.started_at_ms)
                            } else {
                                None
                            };

                        current_subagent_infos.push(SubagentInfo {
                            id: sub_id.clone(),
                            name: sub_name.clone(),
                            model: st.model.clone(),
                            status: if is_active {
                                SessionStatus::Executing
                            } else {
                                SessionStatus::Done
                            },
                            tokens: st.usage.total(),
                            cost: None,
                            tool_calls: st.tool_calls,
                            duration_ms,
                        });

                        // Update retained subagent map on parent cursor (#180 disappearing subagent fix)
                        if let Some(tp) = &transcript_path
                            && let Some(parent_cursor) = self.main_tailer.get_mut(tp)
                        {
                            parent_cursor.state.retained_subagents.insert(
                                sf.clone(),
                                RetainedSubagent {
                                    id: sub_id,
                                    name: sub_name,
                                    model: st.model.clone(),
                                    usage: st.usage.clone(),
                                    cost: st.cost.clone(),
                                    tool_calls: st.tool_calls,
                                    started_at_ms: st.started_at_ms,
                                    last_activity_ms: st.last_activity_ms,
                                    active: is_active,
                                },
                            );
                        }
                    }
                }

                // Mark vanished subagents as Done while retaining their rolled-up tokens & cost (#180)
                let live_sf_set: HashSet<&PathBuf> = sub_files.iter().collect();
                if let Some(tp) = &transcript_path
                    && let Some(parent_cursor) = self.main_tailer.get_mut(tp)
                {
                    for (sf_path, retained) in &mut parent_cursor.state.retained_subagents {
                        if !live_sf_set.contains(sf_path) {
                            retained.active = false;
                            current_subagent_infos.push(SubagentInfo {
                                id: retained.id.clone(),
                                name: retained.name.clone(),
                                model: retained.model.clone(),
                                status: SessionStatus::Done,
                                tokens: retained.usage.total(),
                                cost: None,
                                tool_calls: retained.tool_calls,
                                duration_ms: if retained.last_activity_ms >= retained.started_at_ms
                                    && retained.started_at_ms > 0
                                {
                                    Some(retained.last_activity_ms - retained.started_at_ms)
                                } else {
                                    None
                                },
                            });
                        }
                    }
                }

                let state_ref = transcript_path
                    .as_deref()
                    .and_then(|tp| self.main_tailer.get(tp))
                    .map(|c| &c.state);

                if let Some(st) = state_ref
                    && st.lines_seen > 0
                    && st.parse_errors == st.lines_seen
                {
                    output.parse_errors.push(format!(
                        "claude transcript parse errors on {}/{} lines",
                        st.parse_errors, st.lines_seen
                    ));
                }

                let model = state_ref
                    .map(|s| s.model.clone())
                    .filter(|m| !m.is_empty())
                    .unwrap_or_else(|| "claude".to_string());
                let context_window = context_window_for_model(&model);
                let context_used_tokens = state_ref.map(|s| s.context_used_tokens).unwrap_or(0);
                let context_percent = if context_window > 0 {
                    ((context_used_tokens as f64 / context_window as f64) * 100.0).min(100.0)
                } else {
                    0.0
                };

                // Roll up retained subagent tokens & costs into parent (#180)
                let mut total_usage = state_ref.map(|s| s.usage.clone()).unwrap_or_default();
                let mut total_cost = state_ref.map(|s| s.cost.clone()).unwrap_or_default();
                if let Some(st) = state_ref
                    && !st.retained_subagents.is_empty()
                {
                    total_usage.subagent_tokens_included = true;
                    for sub in st.retained_subagents.values() {
                        total_usage.input_tokens = total_usage
                            .input_tokens
                            .saturating_add(sub.usage.input_tokens);
                        total_usage.output_tokens = total_usage
                            .output_tokens
                            .saturating_add(sub.usage.output_tokens);
                        total_usage.cache_read_tokens = total_usage
                            .cache_read_tokens
                            .saturating_add(sub.usage.cache_read_tokens);
                        total_usage.cache_write_tokens = total_usage
                            .cache_write_tokens
                            .saturating_add(sub.usage.cache_write_tokens);
                        total_usage.reasoning_tokens = total_usage
                            .reasoning_tokens
                            .saturating_add(sub.usage.reasoning_tokens);
                        total_cost.add_assign(&sub.cost);
                    }
                }

                // Evaluate tool peek, pending approval, and status (subagents evaluated BEFORE parent status #157)
                let has_children = !ctx.procs.direct_children(pid).is_empty();
                let (status, pending_approval, tool_peek, current_task) = evaluate_claude_status(
                    state_ref,
                    any_subagent_working,
                    has_children,
                    ctx.now_ms,
                );

                // Title & summary priority (#178, #191, #194)
                let custom_title = state_ref.and_then(|s| s.custom_title.clone());
                let summary = state_ref
                    .and_then(|s| {
                        s.away_summary_headline
                            .clone()
                            .or_else(|| s.ai_title.clone())
                            .or_else(|| s.first_prompt.clone())
                    })
                    .unwrap_or_default();
                let recap = state_ref.and_then(|s| s.recap.clone());

                let effective_cwd = if !cwd.is_empty() {
                    cwd
                } else {
                    state_ref.map(|s| s.cwd.clone()).unwrap_or_default()
                };

                output.sessions.push(AgentSession {
                    provider: "claude".to_string(),
                    badge: "CC".to_string(),
                    launch_surface,
                    pid,
                    process_start_ms: proc_info.map(|p| p.start_time_ms).unwrap_or(started_at_ms),
                    session_id,
                    project_name: project_name_from_cwd(&effective_cwd),
                    cwd: effective_cwd,
                    config_root: abbreviate_home(&root.to_string_lossy()),
                    version: state_ref.map(|s| s.version.clone()).unwrap_or_default(),
                    started_at_ms: state_ref
                        .map(|s| s.started_at_ms)
                        .filter(|&t| t > 0)
                        .unwrap_or(started_at_ms),
                    last_activity_ms: state_ref
                        .map(|s| s.last_activity_ms)
                        .filter(|&t| t > 0)
                        .unwrap_or(started_at_ms),
                    status,
                    model,
                    model_provider: "anthropic".to_string(),
                    effort: state_ref.map(|s| s.effort.clone()).unwrap_or_default(),
                    custom_title,
                    summary,
                    recap,
                    current_task,
                    context_used_tokens,
                    context_window,
                    context_percent,
                    compaction_count: state_ref.map(|s| s.compaction_count).unwrap_or(0),
                    turn_count: state_ref.map(|s| s.turn_count).unwrap_or(0),
                    usage: total_usage,
                    cost: total_cost,
                    memory: MemoryStats::default(),
                    owns_process_tree: true,
                    git_branch: None,
                    git_dirty: false,
                    git_added: 0,
                    git_modified: 0,
                    tmux: None,
                    subagents: current_subagent_infos,
                    children: Vec::new(),
                    tool_peek,
                    pending_approval,
                    chat_tail: state_ref.map(|s| s.chat_tail.clone()).unwrap_or_default(),
                    file_accesses: state_ref
                        .map(|s| s.file_accesses.clone())
                        .unwrap_or_default(),
                    token_history: state_ref
                        .map(|s| s.token_history.clone())
                        .unwrap_or_default(),
                    context_history: state_ref
                        .map(|s| s.context_history.clone())
                        .unwrap_or_default(),
                });
            }
        }

        // Evict cursors for exited sessions
        self.main_tailer.retain_paths(&active_main_paths);
        self.subagent_tailer.retain_paths(&active_sub_paths);

        output
    }

    fn diagnose(&self, ctx: &ProviderContext<'_>) -> ProviderDiagnostic {
        let roots: Vec<(PathBuf, bool)> =
            self.roots.iter().map(|r| (r.clone(), r.exists())).collect();
        let live_pids: Vec<u32> = ctx
            .procs
            .all()
            .filter(|p| self.matches_process(p))
            .map(|p| p.pid)
            .collect();
        let mut warnings = Vec::new();
        let mut hook_found = false;
        for (r, exists) in &roots {
            if *exists
                && (r.join("agenttop-rate-limits.json").exists()
                    || r.join("abtop-rate-limits.json").exists())
            {
                hook_found = true;
            }
        }
        if !hook_found && roots.iter().any(|(_, e)| *e) {
            warnings.push(
                "Claude quota hook not detected (run `swarmtop --setup` to enable live 5h/7d quota)"
                    .to_string(),
            );
        }
        ProviderDiagnostic {
            provider: "claude".to_string(),
            badge: "CC".to_string(),
            roots,
            live_pids,
            schema_info: format!(
                "JSONL transcripts + sessions/<pid>.json (rate-limit hook: {})",
                if hook_found {
                    "configured"
                } else {
                    "not configured"
                }
            ),
            warnings,
        }
    }
}

pub fn classify_claude_launch_surface(proc: &ProcessInfo) -> LaunchSurface {
    let exe = normalize_slashes(&proc.exe).to_ascii_lowercase();
    let cmd = normalize_slashes(&proc.cmdline).to_ascii_lowercase();
    if exe.contains("/claude/claude-code/") || cmd.contains("/claude/claude-code/") {
        LaunchSurface::App
    } else if exe.contains("/extensions/anthropic.claude-code")
        || cmd.contains("/extensions/anthropic.claude-code")
    {
        LaunchSurface::Ide
    } else {
        LaunchSurface::Cli
    }
}

pub fn encode_claude_project_dir(cwd: &str) -> String {
    cwd.chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '.' => '-',
            other => other,
        })
        .collect()
}

fn walk_subagent_jsonl(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if depth > 8 {
        return;
    }
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return;
    };
    if !meta.file_type().is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        let Ok(m) = fs::symlink_metadata(&p) else {
            continue;
        };
        if m.file_type().is_symlink() {
            continue;
        }
        if m.file_type().is_dir() {
            walk_subagent_jsonl(&p, out, depth + 1);
        } else if m.file_type().is_file()
            && let Some(name) = p.file_name().and_then(|n| n.to_str())
            && name.starts_with("agent-")
            && name.ends_with(".jsonl")
        {
            out.push(p);
        }
    }
}

fn fold_claude_line(state: &mut ClaudeTranscriptState, line: &str) {
    state.lines_seen += 1;
    let Ok(val) = serde_json::from_str::<Value>(line) else {
        state.parse_errors += 1;
        return;
    };

    let ts = val
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(parse_timestamp_ms)
        .unwrap_or(0);
    if ts > 0 {
        if state.started_at_ms == 0 || ts < state.started_at_ms {
            state.started_at_ms = ts;
        }
        if ts > state.last_activity_ms {
            state.last_activity_ms = ts;
        }
    }

    if state.cwd.is_empty()
        && let Some(c) = val.get("cwd").and_then(Value::as_str)
    {
        state.cwd = c.to_string();
    }
    if state.version.is_empty()
        && let Some(v) = val.get("version").and_then(Value::as_str)
    {
        state.version = v.to_string();
    }
    if state.session_id.is_empty()
        && let Some(sid) = val.get("sessionId").and_then(Value::as_str)
    {
        state.session_id = sid.to_string();
    }

    let Some(kind) = val.get("type").and_then(Value::as_str) else {
        state.parse_errors += 1;
        return;
    };

    match kind {
        // #178: /rename custom-title (latest wins)
        "custom-title" => {
            if let Some(t) = val
                .get("customTitle")
                .or_else(|| val.get("title"))
                .and_then(Value::as_str)
            {
                let clean = sanitize_terminal_text(t);
                if !clean.is_empty() {
                    state.custom_title = Some(clean);
                }
            }
        }
        // #194: ai-title
        "ai-title" => {
            if let Some(t) = val
                .get("title")
                .or_else(|| val.get("aiTitle"))
                .and_then(Value::as_str)
            {
                let clean = sanitize_terminal_text(t);
                if !clean.is_empty() {
                    state.ai_title = Some(clean);
                }
            }
        }
        // #194: away_summary + compaction system entries
        "system" => {
            let subtype = val.get("subtype").and_then(Value::as_str).unwrap_or("");
            match subtype {
                "away_summary" => {
                    if let Some(content) = val.get("content").and_then(Value::as_str) {
                        let clean = sanitize_terminal_text(content);
                        if !clean.is_empty() {
                            state.away_summary_headline = Some(extract_goal_headline(&clean));
                            state.recap = Some(truncate_chars(&clean, 600));
                        }
                    }
                }
                "compact_boundary" | "compaction" | "microcompact_boundary" => {
                    state.compaction_count = state.compaction_count.saturating_add(1);
                }
                "api_error" => {
                    if let Some(msg) = val.get("content").and_then(Value::as_str)
                        && msg.to_ascii_lowercase().contains("rate")
                    {
                        state.last_event_kind = ClaudeLastEvent::RateLimited;
                    } else {
                        state.last_event_kind = ClaudeLastEvent::Error;
                    }
                }
                _ => {}
            }
        }
        "user" => {
            let msg = val.get("message");
            let content = msg.and_then(|m| m.get("content"));

            let mut had_tool_result = false;
            if let Some(arr) = content.and_then(Value::as_array) {
                for item in arr {
                    if item.get("type").and_then(Value::as_str) == Some("tool_result") {
                        had_tool_result = true;
                        if let Some(tid) = item.get("tool_use_id").and_then(Value::as_str) {
                            let is_err = item
                                .get("is_error")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            close_tool_call(
                                &mut state.open_tools,
                                &mut state.tool_peek,
                                tid,
                                is_err,
                                ts,
                            );
                        }
                    }
                }
            }

            let user_text = extract_message_text(content);
            if !user_text.is_empty() && !had_tool_result {
                let clean = sanitize_terminal_text(&user_text);
                if state.first_prompt.is_none() && !clean.is_empty() {
                    // #191: Never clip to 50 chars at collection time! Retain up to 240 chars.
                    state.first_prompt = Some(truncate_chars(&clean, 240));
                }
                push_bounded(
                    &mut state.chat_tail,
                    ChatEntry {
                        role: ChatRole::User,
                        text: truncate_chars(&redact_secrets(&clean), 240),
                        timestamp_ms: ts,
                    },
                    MAX_CHAT_TAIL,
                );
                state.turn_count = state.turn_count.saturating_add(1);
            }
            state.last_event_kind = ClaudeLastEvent::UserTurn;
        }
        "assistant" => {
            let Some(msg) = val.get("message") else {
                return;
            };
            if let Some(m) = msg.get("model").and_then(Value::as_str)
                && !m.is_empty()
            {
                state.model = m.to_string();
            }

            // Streaming usage dedup by `message.id` (Section 11 Amendment #3)
            if let Some(u) = msg.get("usage") {
                let uncached_input = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                let output = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                let cache_read = u
                    .get("cache_read_input_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let cache_write = u
                    .get("cache_creation_input_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);

                let call = CallUsage {
                    model: state.model.clone(),
                    model_provider: "anthropic".to_string(),
                    uncached_input_tokens: uncached_input,
                    output_tokens: output,
                    cache_read_tokens: cache_read,
                    cache_write_tokens: cache_write,
                    reasoning_tokens: 0,
                };

                if !call.is_empty() {
                    let new_cost = price_call(&call);
                    if let Some(msg_id) = msg.get("id").and_then(Value::as_str) {
                        if let Some((prev_call, prev_cost)) = state.seen_messages.get(msg_id) {
                            state.usage.sub_call(prev_call);
                            state.cost.sub_assign(prev_cost);
                        }
                        state.usage.add_call(&call);
                        state.cost.add_assign(&new_cost);
                        state
                            .seen_messages
                            .insert(msg_id.to_string(), (call.clone(), new_cost));
                    } else {
                        state.usage.add_call(&call);
                        state.cost.add_assign(&new_cost);
                    }

                    state.context_used_tokens = call.total_input_tokens();
                    push_bounded(&mut state.token_history, state.usage.total(), MAX_HISTORY);
                    push_bounded(
                        &mut state.context_history,
                        state.context_used_tokens,
                        MAX_HISTORY,
                    );
                }
            }

            let content = msg.get("content");
            let mut saw_tool_use = false;
            if let Some(arr) = content.and_then(Value::as_array) {
                for item in arr {
                    if item.get("type").and_then(Value::as_str) == Some("tool_use") {
                        saw_tool_use = true;
                        let id = item
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let name = item
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("tool")
                            .to_string();
                        let input = item.get("input");
                        let arg_preview = format_tool_arg_preview(&name, input);
                        record_claude_file_access(&mut state.file_accesses, &name, input, ts);

                        let entry = ToolPeekEntry {
                            tool_call_id: id.clone(),
                            name,
                            arg_preview,
                            state: ToolPeekState::Running,
                            started_at_ms: ts,
                            duration_ms: None,
                        };
                        if !id.is_empty() {
                            state.open_tools.insert(id, entry.clone());
                        }
                        upsert_tool_peek(&mut state.tool_peek, entry);
                    }
                }
            }

            let text = extract_message_text(content);
            if !text.is_empty() {
                push_bounded(
                    &mut state.chat_tail,
                    ChatEntry {
                        role: ChatRole::Assistant,
                        text: truncate_chars(&redact_secrets(&text), 240),
                        timestamp_ms: ts,
                    },
                    MAX_CHAT_TAIL,
                );
            }

            state.last_event_kind = if saw_tool_use {
                ClaudeLastEvent::AssistantToolUse
            } else {
                ClaudeLastEvent::AssistantText
            };
        }
        _ => {}
    }
}

fn fold_subagent_line(state: &mut SubagentTranscriptState, line: &str) {
    let Ok(val) = serde_json::from_str::<Value>(line) else {
        return;
    };
    let ts = val
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(parse_timestamp_ms)
        .unwrap_or(0);
    if ts > 0 {
        if state.started_at_ms == 0 || ts < state.started_at_ms {
            state.started_at_ms = ts;
        }
        if ts > state.last_activity_ms {
            state.last_activity_ms = ts;
        }
    }
    if state.id.is_empty()
        && let Some(aid) = val.get("agentId").and_then(Value::as_str)
    {
        state.id = aid.to_string();
    }
    if state.name.is_empty()
        && let Some(n) = val
            .get("agentName")
            .or_else(|| val.get("slug"))
            .and_then(Value::as_str)
    {
        state.name = sanitize_terminal_text(n);
    }

    match val.get("type").and_then(Value::as_str) {
        Some("user") => {
            if let Some(arr) = val
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(Value::as_array)
            {
                for item in arr {
                    if item.get("type").and_then(Value::as_str) == Some("tool_result")
                        && let Some(tid) = item.get("tool_use_id").and_then(Value::as_str)
                    {
                        state.open_tool_ids.remove(tid);
                    }
                }
            }
            state.last_event_kind = ClaudeLastEvent::UserTurn;
        }
        Some("assistant") => {
            let Some(msg) = val.get("message") else {
                return;
            };
            if let Some(m) = msg.get("model").and_then(Value::as_str)
                && !m.is_empty()
            {
                state.model = Some(m.to_string());
            }
            if let Some(u) = msg.get("usage") {
                let call = CallUsage {
                    model: state.model.clone().unwrap_or_default(),
                    model_provider: "anthropic".to_string(),
                    uncached_input_tokens: u
                        .get("input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    output_tokens: u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0),
                    cache_read_tokens: u
                        .get("cache_read_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    cache_write_tokens: u
                        .get("cache_creation_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    reasoning_tokens: 0,
                };
                if !call.is_empty() {
                    let cost = price_call(&call);
                    if let Some(msg_id) = msg.get("id").and_then(Value::as_str) {
                        if let Some((prev_call, prev_cost)) = state.seen_messages.get(msg_id) {
                            state.usage.sub_call(prev_call);
                            state.cost.sub_assign(prev_cost);
                        }
                        state.usage.add_call(&call);
                        state.cost.add_assign(&cost);
                        state.seen_messages.insert(msg_id.to_string(), (call, cost));
                    } else {
                        state.usage.add_call(&call);
                        state.cost.add_assign(&cost);
                    }
                }
            }

            let mut saw_tool = false;
            if let Some(arr) = msg.get("content").and_then(Value::as_array) {
                for item in arr {
                    if item.get("type").and_then(Value::as_str) == Some("tool_use") {
                        saw_tool = true;
                        state.tool_calls = state.tool_calls.saturating_add(1);
                        if let Some(id) = item.get("id").and_then(Value::as_str) {
                            state.open_tool_ids.insert(id.to_string());
                        }
                    }
                }
            }
            state.last_event_kind = if saw_tool {
                ClaudeLastEvent::AssistantToolUse
            } else {
                ClaudeLastEvent::AssistantText
            };
        }
        _ => {}
    }
}

fn evaluate_claude_status(
    state: Option<&ClaudeTranscriptState>,
    any_subagent_working: bool,
    has_children: bool,
    now_ms: u64,
) -> (
    SessionStatus,
    Option<ToolPeekEntry>,
    Vec<ToolPeekEntry>,
    Option<String>,
) {
    let Some(st) = state else {
        return (
            if any_subagent_working {
                SessionStatus::Executing
            } else {
                SessionStatus::Waiting
            },
            None,
            Vec::new(),
            None,
        );
    };

    let mut peek = st.tool_peek.clone();
    let mut pending_approval: Option<ToolPeekEntry> = None;

    // Inspect unclosed tool calls using Section 11 Amendment #6 rules
    let mut open_list: Vec<&ToolPeekEntry> = st.open_tools.values().collect();
    open_list.sort_by_key(|t| t.started_at_ms);

    for tool in open_list.iter().rev() {
        let immediate_prompt = matches!(tool.name.as_str(), "AskUserQuestion" | "ExitPlanMode");
        let approval_gated = matches!(
            tool.name.as_str(),
            "Bash" | "Edit" | "Write" | "NotebookEdit"
        );
        let elapsed = if tool.started_at_ms > 0 {
            now_ms.saturating_sub(tool.started_at_ms)
        } else {
            0
        };

        if immediate_prompt || (approval_gated && !has_children && elapsed >= APPROVAL_DELAY_MS) {
            let mut marked = (*tool).clone();
            marked.state = ToolPeekState::PendingApproval;
            for item in &mut peek {
                if item.tool_call_id == marked.tool_call_id {
                    item.state = ToolPeekState::PendingApproval;
                }
            }
            pending_approval = Some(marked);
            break;
        }
    }

    let current_task = pending_approval
        .as_ref()
        .map(|p| format!("Approve {}: {}", p.name, p.arg_preview))
        .or_else(|| {
            open_list
                .last()
                .map(|t| format!("{}: {}", t.name, t.arg_preview))
        })
        .or_else(|| {
            if any_subagent_working {
                Some("Running background subagent".to_string())
            } else {
                None
            }
        });

    let status = if pending_approval.is_some() {
        SessionStatus::WaitingForApproval
    } else if !st.open_tools.is_empty() || any_subagent_working || has_children {
        // #157: Evaluate subagents BEFORE finalizing parent idle status!
        SessionStatus::Executing
    } else {
        match st.last_event_kind {
            ClaudeLastEvent::UserTurn => SessionStatus::Thinking,
            ClaudeLastEvent::AssistantToolUse => SessionStatus::Executing,
            ClaudeLastEvent::RateLimited => SessionStatus::RateLimited,
            ClaudeLastEvent::Error => SessionStatus::Error,
            ClaudeLastEvent::AssistantText | ClaudeLastEvent::None => SessionStatus::Waiting,
        }
    };

    (status, pending_approval, peek, current_task)
}

fn close_tool_call(
    open_tools: &mut HashMap<String, ToolPeekEntry>,
    peek: &mut [ToolPeekEntry],
    tool_id: &str,
    is_error: bool,
    ts: u64,
) {
    let new_state = if is_error {
        ToolPeekState::Failed
    } else {
        ToolPeekState::Succeeded
    };
    let duration = open_tools.remove(tool_id).and_then(|t| {
        if ts >= t.started_at_ms && t.started_at_ms > 0 {
            Some(ts - t.started_at_ms)
        } else {
            None
        }
    });
    for entry in peek.iter_mut() {
        if entry.tool_call_id == tool_id {
            entry.state = new_state;
            entry.duration_ms = duration;
        }
    }
}

fn upsert_tool_peek(peek: &mut Vec<ToolPeekEntry>, entry: ToolPeekEntry) {
    if !entry.tool_call_id.is_empty()
        && let Some(existing) = peek
            .iter_mut()
            .find(|e| e.tool_call_id == entry.tool_call_id)
    {
        *existing = entry;
        return;
    }
    push_bounded(peek, entry, MAX_TOOL_PEEK);
}

fn format_tool_arg_preview(name: &str, input: Option<&Value>) -> String {
    let Some(inp) = input else {
        return String::new();
    };
    let raw = match name {
        "Bash" => inp
            .get("command")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => inp
            .get("file_path")
            .or_else(|| inp.get("path"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        "Grep" | "Glob" => inp
            .get("pattern")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        "Agent" | "Task" => inp
            .get("description")
            .or_else(|| inp.get("prompt"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        "AskUserQuestion" => inp
            .get("question")
            .or_else(|| {
                inp.get("questions")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
                    .and_then(|q| q.get("question"))
            })
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        _ => inp
            .get("command")
            .or_else(|| inp.get("path"))
            .or_else(|| inp.get("query"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
    }
    .unwrap_or_else(|| inp.to_string());

    // #191: Never clip tool previews to 40 chars! Retain up to 240 chars.
    truncate_chars(&sanitize_terminal_text(&raw), 240)
}

fn record_claude_file_access(
    list: &mut Vec<FileAccess>,
    tool_name: &str,
    input: Option<&Value>,
    ts: u64,
) {
    let op = match tool_name {
        "Read" => FileAccessOp::Read,
        "Write" => FileAccessOp::Write,
        "Edit" | "MultiEdit" | "NotebookEdit" => FileAccessOp::Edit,
        _ => return,
    };
    let Some(path) = input
        .and_then(|v| v.get("file_path").or_else(|| v.get("path")))
        .and_then(Value::as_str)
    else {
        return;
    };
    push_bounded(
        list,
        FileAccess {
            path: sanitize_terminal_text(path),
            op,
            timestamp_ms: ts,
        },
        MAX_FILE_ACCESSES,
    );
}

fn extract_message_text(content: Option<&Value>) -> String {
    let Some(c) = content else {
        return String::new();
    };
    if let Some(s) = c.as_str() {
        return s.to_string();
    }
    if let Some(arr) = c.as_array() {
        let mut parts = Vec::new();
        for item in arr {
            if item.get("type").and_then(Value::as_str) == Some("text")
                && let Some(t) = item.get("text").and_then(Value::as_str)
            {
                parts.push(t);
            }
        }
        return parts.join(" ");
    }
    String::new()
}

/// Reduce a multi-sentence Claude `away_summary` recap into a clean goal-clause headline (#194).
pub fn extract_goal_headline(recap: &str) -> String {
    let first_sentence = recap
        .split(['.', '!', '\n'])
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or(recap);
    let stripped = first_sentence
        .strip_prefix("You were working on ")
        .or_else(|| first_sentence.strip_prefix("Working on "))
        .or_else(|| first_sentence.strip_prefix("We were "))
        .or_else(|| first_sentence.strip_prefix("Goal: "))
        .unwrap_or(first_sentence);
    truncate_chars(&sanitize_terminal_text(stripped), 160)
}

fn parse_claude_rate_limits(val: &Value) -> Option<QuotaInfo> {
    let updated_at_ms = val
        .get("updated_at_ms")
        .or_else(|| val.get("timestamp_ms"))
        .and_then(Value::as_u64)
        .or_else(|| {
            val.get("updated_at")
                .and_then(Value::as_str)
                .and_then(parse_timestamp_ms)
        });

    let rl = val.get("rate_limits").unwrap_or(val);
    let primary = parse_claude_window(
        rl.get("five_hour")
            .or_else(|| rl.get("primary"))
            .or_else(|| rl.get("session")),
        300,
    );
    let secondary = parse_claude_window(
        rl.get("seven_day")
            .or_else(|| rl.get("secondary"))
            .or_else(|| rl.get("weekly")),
        10_080,
    );
    if primary.is_none() && secondary.is_none() {
        return None;
    }
    Some(QuotaInfo {
        source: "claude".to_string(),
        primary,
        secondary,
        updated_at_ms,
    })
}

fn parse_claude_window(v: Option<&Value>, default_window_min: u64) -> Option<QuotaWindow> {
    let obj = v?;
    let used_percent = obj
        .get("used_percentage")
        .or_else(|| obj.get("used_percent"))
        .or_else(|| obj.get("utilization"))
        .and_then(Value::as_f64)?;
    let resets_at_ms = obj.get("resets_at_ms").and_then(Value::as_u64).or_else(|| {
        obj.get("resets_at").and_then(|r| {
            r.as_u64()
                .map(|n| if n > 10_000_000_000 { n } else { n * 1000 })
                .or_else(|| r.as_str().and_then(parse_timestamp_ms))
        })
    });
    let window_minutes = obj
        .get("window_minutes")
        .and_then(Value::as_u64)
        .unwrap_or(default_window_min);
    Some(QuotaWindow {
        used_percent: used_percent.clamp(0.0, 100.0),
        resets_at_ms,
        window_minutes,
    })
}

fn push_bounded<T>(vec: &mut Vec<T>, item: T, max_len: usize) {
    if vec.len() >= max_len {
        let excess = vec.len() + 1 - max_len;
        vec.drain(0..excess);
    }
    vec.push(item);
}
