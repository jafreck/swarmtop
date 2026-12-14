use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::config::atomic_write_string;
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
use crate::tailer::TailerCache;

const APPROVAL_DELAY_MS: u64 = 3_000;
const MAX_CHAT_TAIL: usize = 12;
const MAX_TOOL_PEEK: usize = 16;
const MAX_FILE_ACCESSES: usize = 200;
const MAX_HISTORY: usize = 64;

#[derive(Debug, Default)]
struct CodexRolloutState {
    session_id: String,
    parent_thread_id: Option<String>,
    cwd: String,
    cli_version: String,
    originator: String,
    thread_name: Option<String>,
    git_branch: Option<String>,
    model: String,
    effort: String,
    started_at_ms: u64,
    last_activity_ms: u64,
    first_prompt: Option<String>,
    turn_count: u32,
    compaction_count: u32,
    context_used_tokens: u64,
    context_window: u64,
    usage: TokenUsage,
    cost: CostBreakdown,
    /// Previous cumulative totals for delta computation when `last_token_usage` is absent.
    prev_total_input: u64,
    prev_total_output: u64,
    prev_total_cache_read: u64,
    prev_total_reasoning: u64,
    open_tools: HashMap<String, ToolPeekEntry>,
    explicit_approval: Option<ToolPeekEntry>,
    tool_peek: Vec<ToolPeekEntry>,
    chat_tail: Vec<ChatEntry>,
    file_accesses: Vec<FileAccess>,
    token_history: Vec<u64>,
    context_history: Vec<u64>,
    last_quota: Option<QuotaInfo>,
    status_hint: CodexStatusHint,
    parse_errors: usize,
    lines_seen: usize,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum CodexStatusHint {
    #[default]
    Idle,
    Working,
    RateLimited,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CodexProcKind {
    Cli,
    AppServer,
    McpServer,
}

pub struct CodexProvider {
    root: PathBuf,
    rate_limit_cache_path: PathBuf,
    tailer: TailerCache<CodexRolloutState>,
    cached_quota: Option<QuotaInfo>,
}

impl CodexProvider {
    pub fn from_env() -> Self {
        let root = std::env::var("CODEX_HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                dirs::home_dir()
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join(".codex")
            });
        let cache_path = dirs::cache_dir()
            .unwrap_or_else(|| root.clone())
            .join("agenttop")
            .join("codex-rate-limits.json");
        Self::with_root_and_cache(root, cache_path)
    }

    pub fn with_root(root: PathBuf) -> Self {
        let cache_path = root.join("agenttop-codex-rate-limits.json");
        Self::with_root_and_cache(root, cache_path)
    }

    pub fn with_root_and_cache(root: PathBuf, rate_limit_cache_path: PathBuf) -> Self {
        let cached_quota = fs::read_to_string(&rate_limit_cache_path)
            .ok()
            .and_then(|s| serde_json::from_str::<QuotaInfo>(&s).ok());
        Self {
            root,
            rate_limit_cache_path,
            tailer: TailerCache::new(),
            cached_quota,
        }
    }

    fn classify_proc(proc: &ProcessInfo) -> Option<CodexProcKind> {
        let comm = proc.comm.to_ascii_lowercase();
        let exe = normalize_slashes(&proc.exe).to_ascii_lowercase();
        let cmd = normalize_slashes(&proc.cmdline).to_ascii_lowercase();

        let is_codex = comm == "codex"
            || comm == "codex.exe"
            || exe.ends_with("/codex")
            || exe.ends_with("/codex.exe")
            || cmd.contains("/codex ")
            || cmd.starts_with("codex ");
        if !is_codex {
            return None;
        }
        if cmd.contains("mcp-server") {
            Some(CodexProcKind::McpServer)
        } else if cmd.contains("app-server") {
            Some(CodexProcKind::AppServer)
        } else {
            Some(CodexProcKind::Cli)
        }
    }

    fn find_recent_rollouts(&self, limit: usize) -> Vec<PathBuf> {
        let sessions_dir = self.root.join("sessions");
        let mut found: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
        collect_rollout_files(&sessions_dir, &mut found, 0);
        found.sort_by_key(|a| std::cmp::Reverse(a.0));
        found.into_iter().take(limit).map(|(_, p)| p).collect()
    }
}

impl Provider for CodexProvider {
    fn id(&self) -> &'static str {
        "codex"
    }

    fn badge(&self) -> &'static str {
        "CX"
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        vec![self.root.join("sessions")]
    }

    fn matches_process(&self, proc: &ProcessInfo) -> bool {
        matches!(
            Self::classify_proc(proc),
            Some(CodexProcKind::Cli | CodexProcKind::AppServer)
        )
    }

    fn collect(&mut self, ctx: &ProviderContext<'_>) -> ProviderOutput {
        let mut output = ProviderOutput {
            data_path: abbreviate_home(&self.root.to_string_lossy()),
            ..Default::default()
        };

        // 1. Classify live Codex processes (#179, #185)
        let mut cli_pids: Vec<u32> = Vec::new();
        let mut app_server_pids: Vec<u32> = Vec::new();
        for p in ctx.procs.all() {
            match Self::classify_proc(p) {
                Some(CodexProcKind::Cli) => cli_pids.push(p.pid),
                Some(CodexProcKind::AppServer) => app_server_pids.push(p.pid),
                Some(CodexProcKind::McpServer) if !ctx.hide_mcp_in_sessions => {
                    cli_pids.push(p.pid);
                }
                _ => {}
            }
        }
        cli_pids.sort_unstable();
        app_server_pids.sort_unstable();

        output.open_file_target_pids.extend(&cli_pids);
        output.open_file_target_pids.extend(&app_server_pids);

        if cli_pids.is_empty() && app_server_pids.is_empty() {
            if let Some(q) = &self.cached_quota {
                output.quotas.push(q.clone());
            }
            self.tailer.retain_paths(&HashSet::new());
            return output;
        }

        // 2. Map open `rollout-*.jsonl` fds held by live CLI & app-server PIDs (#185).
        // Deduplicate dual app-servers under the LOWEST PID!
        let mut rollout_owner: HashMap<PathBuf, (u32, CodexProcKind)> = HashMap::new();
        for &pid in &app_server_pids {
            for path in ctx.procs.open_files(pid) {
                if is_rollout_jsonl(path) {
                    rollout_owner
                        .entry(path.clone())
                        .and_modify(|(existing_pid, _)| {
                            if pid < *existing_pid {
                                *existing_pid = pid;
                            }
                        })
                        .or_insert((pid, CodexProcKind::AppServer));
                }
            }
        }
        for &pid in &cli_pids {
            for path in ctx.procs.open_files(pid) {
                if is_rollout_jsonl(path) {
                    rollout_owner
                        .entry(path.clone())
                        .or_insert((pid, CodexProcKind::Cli));
                }
            }
        }

        // Fallback for Windows or when open-fd inspection yielded nothing for a live PID:
        // match recent rollout files by cwd (or recency for app-server).
        let assigned_pids: HashSet<u32> = rollout_owner.values().map(|(p, _)| *p).collect();
        let need_fallback = cli_pids.iter().any(|p| !assigned_pids.contains(p))
            || (!app_server_pids.is_empty() && rollout_owner.is_empty());

        if need_fallback {
            let recent = self.find_recent_rollouts(24);
            for path in recent {
                if rollout_owner.contains_key(&path) {
                    continue;
                }
                if self.tailer.tail_file(&path, fold_codex_line).is_err() {
                    continue;
                }
                let Some(st) = self.tailer.get(&path).map(|c| &c.state) else {
                    continue;
                };
                // Try matching a CLI PID by cwd first
                if let Some(&pid) = cli_pids.iter().find(|&&pid| {
                    !assigned_pids.contains(&pid)
                        && ctx
                            .procs
                            .get(pid)
                            .is_some_and(|p| !p.cwd.is_empty() && p.cwd == st.cwd)
                }) {
                    rollout_owner.insert(path, (pid, CodexProcKind::Cli));
                } else if let Some(&app_pid) = app_server_pids.first() {
                    // Only attach recently active rollouts (< 30 min) in fallback mode
                    let recent_enough = st.last_activity_ms > 0
                        && ctx.now_ms.saturating_sub(st.last_activity_ms) <= 30 * 60 * 1000;
                    if recent_enough {
                        rollout_owner.insert(path, (app_pid, CodexProcKind::AppServer));
                    }
                }
            }
        }

        // 3. Tail all live-owned rollout files
        let active_paths: HashSet<PathBuf> = rollout_owner.keys().cloned().collect();
        let mut latest_quota: Option<QuotaInfo> = None;

        for path in &active_paths {
            if let Some(parent) = path.parent() {
                output.active_watch_dirs.push(parent.to_path_buf());
            }
            if let Err(e) = self.tailer.tail_file(path, fold_codex_line) {
                output
                    .parse_errors
                    .push(format!("codex tail {}: {e}", path.display()));
            }
            if let Some(st) = self.tailer.get(path).map(|c| &c.state)
                && let Some(q) = &st.last_quota
            {
                let newer = latest_quota
                    .as_ref()
                    .and_then(|lq| lq.updated_at_ms)
                    .unwrap_or(0)
                    <= q.updated_at_ms.unwrap_or(0);
                if newer {
                    latest_quota = Some(q.clone());
                }
            }
        }

        if let Some(q) = latest_quota {
            self.cached_quota = Some(q.clone());
            if let Ok(json) = serde_json::to_string_pretty(&q) {
                let _ = atomic_write_string(&self.rate_limit_cache_path, &json);
            }
        }
        if let Some(q) = &self.cached_quota {
            output.quotas.push(q.clone());
        }

        // 4. Separate subagent rollouts (`parent_thread_id`) from top-level sessions
        let mut subagents_by_parent: HashMap<String, Vec<SubagentInfo>> = HashMap::new();
        let mut top_level_entries: Vec<(PathBuf, u32, CodexProcKind)> = Vec::new();

        for (path, (pid, kind)) in rollout_owner {
            if let Some(st) = self.tailer.get(&path).map(|c| &c.state)
                && let Some(parent_id) = &st.parent_thread_id
            {
                let is_active =
                    !st.open_tools.is_empty() || st.status_hint == CodexStatusHint::Working;
                subagents_by_parent
                    .entry(parent_id.clone())
                    .or_default()
                    .push(SubagentInfo {
                        id: st.session_id.clone(),
                        name: st.thread_name.clone().unwrap_or_else(|| {
                            format!("subagent-{}", truncate_chars(&st.session_id, 8))
                        }),
                        model: if st.model.is_empty() {
                            None
                        } else {
                            Some(st.model.clone())
                        },
                        status: if is_active {
                            SessionStatus::Executing
                        } else {
                            SessionStatus::Done
                        },
                        tokens: st.usage.total(),
                        cost: None,
                        tool_calls: st.tool_peek.len() as u32,
                        duration_ms: if st.last_activity_ms >= st.started_at_ms
                            && st.started_at_ms > 0
                        {
                            Some(st.last_activity_ms - st.started_at_ms)
                        } else {
                            None
                        },
                    });
                continue;
            }
            top_level_entries.push((path, pid, kind));
        }

        // Sort deterministically by (pid, path) so `owns_process_tree` anchor is stable
        top_level_entries.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));

        let mut app_server_anchored: HashSet<u32> = HashSet::new();

        for (path, pid, kind) in top_level_entries {
            let Some(st) = self.tailer.get(&path).map(|c| &c.state) else {
                continue;
            };
            if st.lines_seen > 0 && st.parse_errors == st.lines_seen {
                output.parse_errors.push(format!(
                    "codex rollout parse errors on {}/{} lines",
                    st.parse_errors, st.lines_seen
                ));
            }

            let proc_info = ctx.procs.get(pid);
            let session_id = if !st.session_id.is_empty() {
                st.session_id.clone()
            } else {
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("codex")
                    .to_string()
            };

            let launch_surface = classify_codex_launch_surface(&st.originator, proc_info);
            // #189 / #193: Only the first session on a shared `codex app-server` owns the process tree!
            let owns_process_tree = match kind {
                CodexProcKind::Cli | CodexProcKind::McpServer => true,
                CodexProcKind::AppServer => app_server_anchored.insert(pid),
            };

            let subagents = subagents_by_parent.remove(&session_id).unwrap_or_default();
            let any_subagent_working = subagents.iter().any(|s| s.status.is_active());
            let has_children = owns_process_tree && !ctx.procs.direct_children(pid).is_empty();

            let (status, pending_approval, tool_peek, current_task) =
                evaluate_codex_status(st, any_subagent_working, has_children, ctx.now_ms);

            let model = if !st.model.is_empty() {
                st.model.clone()
            } else {
                "gpt-5".to_string()
            };
            let context_window = if st.context_window > 0 {
                st.context_window
            } else {
                context_window_for_model(&model)
            };
            let context_percent = if context_window > 0 {
                ((st.context_used_tokens as f64 / context_window as f64) * 100.0).min(100.0)
            } else {
                0.0
            };

            let cwd = if !st.cwd.is_empty() {
                st.cwd.clone()
            } else {
                proc_info.map(|p| p.cwd.clone()).unwrap_or_default()
            };

            output.sessions.push(AgentSession {
                provider: "codex".to_string(),
                badge: "CX".to_string(),
                launch_surface,
                pid,
                process_start_ms: proc_info
                    .map(|p| p.start_time_ms)
                    .unwrap_or(st.started_at_ms),
                session_id,
                project_name: project_name_from_cwd(&cwd),
                cwd,
                config_root: abbreviate_home(&self.root.to_string_lossy()),
                version: st.cli_version.clone(),
                started_at_ms: if st.started_at_ms > 0 {
                    st.started_at_ms
                } else {
                    proc_info.map(|p| p.start_time_ms).unwrap_or(ctx.now_ms)
                },
                last_activity_ms: if st.last_activity_ms > 0 {
                    st.last_activity_ms
                } else {
                    ctx.now_ms
                },
                status,
                model,
                model_provider: "openai".to_string(),
                effort: st.effort.clone(),
                custom_title: st.thread_name.clone(),
                summary: st.first_prompt.clone().unwrap_or_default(),
                recap: None,
                current_task,
                context_used_tokens: st.context_used_tokens,
                context_window,
                context_percent,
                compaction_count: st.compaction_count,
                turn_count: st.turn_count,
                usage: st.usage.clone(),
                cost: st.cost.clone(),
                memory: MemoryStats::default(),
                owns_process_tree,
                git_branch: st.git_branch.clone(),
                git_dirty: false,
                git_added: 0,
                git_modified: 0,
                tmux: None,
                subagents,
                children: Vec::new(),
                tool_peek,
                pending_approval,
                chat_tail: st.chat_tail.clone(),
                file_accesses: st.file_accesses.clone(),
                token_history: st.token_history.clone(),
                context_history: st.context_history.clone(),
            });
        }

        self.tailer.retain_paths(&active_paths);
        output
    }

    fn diagnose(&self, ctx: &ProviderContext<'_>) -> ProviderDiagnostic {
        let live_pids: Vec<u32> = ctx
            .procs
            .all()
            .filter(|p| self.matches_process(p))
            .map(|p| p.pid)
            .collect();
        let sessions_dir = self.root.join("sessions");
        ProviderDiagnostic {
            provider: "codex".to_string(),
            badge: "CX".to_string(),
            roots: vec![(self.root.clone(), self.root.exists())],
            live_pids,
            schema_info: format!(
                "rollout-*.jsonl (0.144+ custom_tool_call, 0.149+ item_completed; sessions dir exists: {})",
                sessions_dir.exists()
            ),
            warnings: Vec::new(),
        }
    }
}

pub fn classify_codex_launch_surface(
    originator: &str,
    proc_info: Option<&ProcessInfo>,
) -> LaunchSurface {
    let orig = originator.to_ascii_lowercase();
    if orig.contains("vscode") || orig.contains("cursor") || orig.contains("ide") {
        return LaunchSurface::Ide;
    }
    if orig.contains("desktop") || orig.contains("codex.app") {
        return LaunchSurface::App;
    }
    if let Some(p) = proc_info {
        let exe = normalize_slashes(&p.exe).to_ascii_lowercase();
        let cmd = normalize_slashes(&p.cmdline).to_ascii_lowercase();
        if exe.contains("codex.app") || cmd.contains("codex.app") {
            return LaunchSurface::App;
        }
        if exe.contains("/extensions/") || cmd.contains("vscode") {
            return LaunchSurface::Ide;
        }
    }
    LaunchSurface::Cli
}

fn is_rollout_jsonl(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("rollout-") && n.ends_with(".jsonl"))
}

fn collect_rollout_files(
    dir: &Path,
    out: &mut Vec<(std::time::SystemTime, PathBuf)>,
    depth: usize,
) {
    if depth > 5 {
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
            collect_rollout_files(&p, out, depth + 1);
        } else if m.file_type().is_file() && is_rollout_jsonl(&p) {
            let mtime = m.modified().unwrap_or(std::time::UNIX_EPOCH);
            out.push((mtime, p));
        }
    }
}

fn fold_codex_line(state: &mut CodexRolloutState, line: &str) {
    state.lines_seen += 1;
    let Ok(val) = serde_json::from_str::<Value>(line) else {
        state.parse_errors += 1;
        return;
    };

    let ts = val
        .get("timestamp")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(parse_timestamp_ms))
        })
        .unwrap_or(0);
    if ts > 0 {
        if state.started_at_ms == 0 || ts < state.started_at_ms {
            state.started_at_ms = ts;
        }
        if ts > state.last_activity_ms {
            state.last_activity_ms = ts;
        }
    }

    let Some(kind) = val.get("type").and_then(Value::as_str) else {
        state.parse_errors += 1;
        return;
    };
    let payload = val.get("payload").unwrap_or(&val);

    match kind {
        "session_meta" => {
            if let Some(id) = payload.get("id").and_then(Value::as_str) {
                state.session_id = id.to_string();
            }
            if let Some(cwd) = payload.get("cwd").and_then(Value::as_str) {
                state.cwd = cwd.to_string();
            }
            if let Some(v) = payload.get("cli_version").and_then(Value::as_str) {
                state.cli_version = v.to_string();
            }
            if let Some(orig) = payload.get("originator").and_then(Value::as_str) {
                state.originator = orig.to_string();
            }
            // #178: thread_name populates custom_title
            if let Some(tn) = payload.get("thread_name").and_then(Value::as_str) {
                let clean = sanitize_terminal_text(tn);
                if !clean.is_empty() {
                    state.thread_name = Some(clean);
                }
            }
            if let Some(branch) = payload
                .get("git")
                .and_then(|g| g.get("branch"))
                .and_then(Value::as_str)
            {
                state.git_branch = Some(sanitize_terminal_text(branch));
            }
            if let Some(parent) = payload
                .get("parent_thread_id")
                .or_else(|| payload.get("forked_from_id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                state.parent_thread_id = Some(parent.to_string());
            }
            if let Some(m) = payload.get("model").and_then(Value::as_str)
                && !m.is_empty()
            {
                state.model = m.to_string();
            }
        }
        "turn_context" => {
            if let Some(m) = payload.get("model").and_then(Value::as_str)
                && !m.is_empty()
            {
                state.model = m.to_string();
            }
            if let Some(eff) = payload
                .get("effort")
                .or_else(|| payload.get("reasoning_effort"))
                .and_then(Value::as_str)
            {
                state.effort = eff.to_string();
            }
            if let Some(cwd) = payload.get("cwd").and_then(Value::as_str)
                && !cwd.is_empty()
            {
                state.cwd = cwd.to_string();
            }
        }
        "event_msg" => {
            let ev_type = payload.get("type").and_then(Value::as_str).unwrap_or("");
            match ev_type {
                "task_started" => {
                    state.status_hint = CodexStatusHint::Working;
                }
                "task_complete" | "turn_complete" | "task_end" => {
                    state.status_hint = CodexStatusHint::Idle;
                    state.explicit_approval = None;
                }
                "user_message" => {
                    if let Some(msg) = payload
                        .get("message")
                        .or_else(|| payload.get("text"))
                        .and_then(Value::as_str)
                    {
                        let clean = sanitize_terminal_text(msg);
                        if state.first_prompt.is_none() && !clean.is_empty() {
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
                    }
                    state.turn_count = state.turn_count.saturating_add(1);
                    state.status_hint = CodexStatusHint::Working;
                }
                "agent_message" => {
                    if let Some(msg) = payload
                        .get("message")
                        .or_else(|| payload.get("text"))
                        .and_then(Value::as_str)
                    {
                        push_bounded(
                            &mut state.chat_tail,
                            ChatEntry {
                                role: ChatRole::Assistant,
                                text: truncate_chars(&redact_secrets(msg), 240),
                                timestamp_ms: ts,
                            },
                            MAX_CHAT_TAIL,
                        );
                    }
                }
                "token_count" => {
                    fold_codex_token_count(state, payload, ts);
                }
                "exec_approval_request" | "apply_patch_approval_request" => {
                    let id = payload
                        .get("call_id")
                        .or_else(|| payload.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or("approval")
                        .to_string();
                    let preview = payload
                        .get("command")
                        .and_then(|c| {
                            c.as_str().map(ToOwned::to_owned).or_else(|| {
                                c.as_array().map(|a| {
                                    a.iter()
                                        .filter_map(Value::as_str)
                                        .collect::<Vec<_>>()
                                        .join(" ")
                                })
                            })
                        })
                        .or_else(|| {
                            payload
                                .get("reason")
                                .and_then(Value::as_str)
                                .map(ToOwned::to_owned)
                        })
                        .unwrap_or_else(|| ev_type.to_string());
                    let entry = ToolPeekEntry {
                        tool_call_id: id,
                        name: ev_type.to_string(),
                        arg_preview: truncate_chars(&sanitize_terminal_text(&preview), 240),
                        state: ToolPeekState::PendingApproval,
                        started_at_ms: ts,
                        duration_ms: None,
                    };
                    state.explicit_approval = Some(entry.clone());
                    upsert_tool_peek(&mut state.tool_peek, entry);
                }
                // 0.149+ event_msg.item_completed
                "item_completed" => {
                    fold_codex_item_completed(state, payload, ts);
                }
                "context_compacted" => {
                    state.compaction_count = state.compaction_count.saturating_add(1);
                }
                "error" => {
                    let msg = payload
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if msg.contains("rate limit") || msg.contains("429") {
                        state.status_hint = CodexStatusHint::RateLimited;
                    } else {
                        state.status_hint = CodexStatusHint::Error;
                    }
                }
                _ => {
                    if ev_type.ends_with("_end") {
                        state.status_hint = CodexStatusHint::Idle;
                    }
                }
            }
        }
        // 0.144+ custom_tool_call & standard function_call
        "response_item" => {
            let item_type = payload.get("type").and_then(Value::as_str).unwrap_or("");
            match item_type {
                "function_call" | "custom_tool_call" => {
                    let call_id = payload
                        .get("call_id")
                        .or_else(|| payload.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let name = payload
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or(item_type)
                        .to_string();
                    let raw_args = payload
                        .get("arguments")
                        .or_else(|| payload.get("input"))
                        .map(|v| {
                            v.as_str()
                                .map(ToOwned::to_owned)
                                .unwrap_or_else(|| v.to_string())
                        })
                        .unwrap_or_default();
                    let arg_preview = format_codex_tool_preview(&name, &raw_args);
                    extract_codex_file_access(&mut state.file_accesses, &name, &raw_args, ts);

                    let entry = ToolPeekEntry {
                        tool_call_id: call_id.clone(),
                        name,
                        arg_preview,
                        state: ToolPeekState::Running,
                        started_at_ms: ts,
                        duration_ms: None,
                    };
                    if !call_id.is_empty() {
                        state.open_tools.insert(call_id, entry.clone());
                    }
                    upsert_tool_peek(&mut state.tool_peek, entry);
                    state.status_hint = CodexStatusHint::Working;
                }
                "function_call_output" | "custom_tool_call_output" => {
                    if let Some(call_id) = payload.get("call_id").and_then(Value::as_str) {
                        let is_err = payload
                            .get("is_error")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let dur = state.open_tools.remove(call_id).and_then(|t| {
                            if ts >= t.started_at_ms && t.started_at_ms > 0 {
                                Some(ts - t.started_at_ms)
                            } else {
                                None
                            }
                        });
                        if state
                            .explicit_approval
                            .as_ref()
                            .is_some_and(|e| e.tool_call_id == call_id)
                        {
                            state.explicit_approval = None;
                        }
                        for entry in &mut state.tool_peek {
                            if entry.tool_call_id == call_id {
                                entry.state = if is_err {
                                    ToolPeekState::Failed
                                } else {
                                    ToolPeekState::Succeeded
                                };
                                entry.duration_ms = dur;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }
}

fn fold_codex_token_count(state: &mut CodexRolloutState, payload: &Value, ts: u64) {
    // 1. Parse account-level rate limits (ignore model-specific buckets like `codex_bengalfox`)
    if let Some(rl) = payload.get("rate_limits") {
        let limit_id = rl.get("limit_id").and_then(Value::as_str);
        if limit_id.is_none() || limit_id == Some("codex") {
            let primary = parse_codex_quota_window(rl.get("primary"), 300);
            let secondary = parse_codex_quota_window(rl.get("secondary"), 10_080);
            if primary.is_some() || secondary.is_some() {
                state.last_quota = Some(QuotaInfo {
                    source: "codex".to_string(),
                    primary,
                    secondary,
                    updated_at_ms: Some(if ts > 0 {
                        ts
                    } else {
                        crate::model::snapshot::now_ms()
                    }),
                });
            }
        }
    }

    let Some(info) = payload.get("info") else {
        return;
    };
    if let Some(cw) = info.get("model_context_window").and_then(Value::as_u64)
        && cw > 0
    {
        state.context_window = cw;
    }

    // Per-call pricing using `last_token_usage` (or delta of `total_token_usage`)
    let call_opt = if let Some(last) = info.get("last_token_usage") {
        let raw_in = last
            .get("input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cache_read = last
            .get("cached_input_tokens")
            .or_else(|| last.get("cache_read_input_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let out = last
            .get("output_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let reasoning = last
            .get("reasoning_output_tokens")
            .or_else(|| last.get("reasoning_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0);

        // Codex `input_tokens` is inclusive of `cached_input_tokens`
        state.context_used_tokens = raw_in;
        let uncached = raw_in.saturating_sub(cache_read);

        Some(CallUsage {
            model: if state.model.is_empty() {
                "gpt-5".to_string()
            } else {
                state.model.clone()
            },
            model_provider: "openai".to_string(),
            uncached_input_tokens: uncached,
            output_tokens: out.max(reasoning),
            cache_read_tokens: cache_read,
            cache_write_tokens: 0,
            reasoning_tokens: reasoning,
        })
    } else {
        None
    };

    if let Some(tot) = info.get("total_token_usage") {
        let tot_in = tot.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
        let tot_cache = tot
            .get("cached_input_tokens")
            .or_else(|| tot.get("cache_read_input_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let tot_out = tot
            .get("output_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let tot_reason = tot
            .get("reasoning_output_tokens")
            .or_else(|| tot.get("reasoning_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0);

        let delta_in = tot_in.saturating_sub(state.prev_total_input);
        let delta_cache = tot_cache.saturating_sub(state.prev_total_cache_read);
        let delta_out = tot_out.saturating_sub(state.prev_total_output);
        let delta_reason = tot_reason.saturating_sub(state.prev_total_reasoning);

        let had_delta = delta_in > 0 || delta_out > 0 || delta_cache > 0 || delta_reason > 0;
        if had_delta {
            let call = call_opt.unwrap_or_else(|| CallUsage {
                model: if state.model.is_empty() {
                    "gpt-5".to_string()
                } else {
                    state.model.clone()
                },
                model_provider: "openai".to_string(),
                uncached_input_tokens: delta_in.saturating_sub(delta_cache),
                output_tokens: delta_out.max(delta_reason),
                cache_read_tokens: delta_cache,
                cache_write_tokens: 0,
                reasoning_tokens: delta_reason,
            });
            let c = price_call(&call);
            state.cost.add_assign(&c);
        }

        state.prev_total_input = tot_in;
        state.prev_total_cache_read = tot_cache;
        state.prev_total_output = tot_out;
        state.prev_total_reasoning = tot_reason;

        // Canonical session usage from cumulative totals
        state.usage.input_tokens = tot_in.saturating_sub(tot_cache);
        state.usage.output_tokens = tot_out.max(tot_reason);
        state.usage.cache_read_tokens = tot_cache;
        state.usage.reasoning_tokens = tot_reason;
    } else if let Some(call) = call_opt
        && !call.is_empty()
    {
        state.usage.add_call(&call);
        let c = price_call(&call);
        state.cost.add_assign(&c);
    }

    push_bounded(&mut state.token_history, state.usage.total(), MAX_HISTORY);
    push_bounded(
        &mut state.context_history,
        state.context_used_tokens,
        MAX_HISTORY,
    );
}

fn fold_codex_item_completed(state: &mut CodexRolloutState, payload: &Value, ts: u64) {
    let item = payload.get("item").unwrap_or(payload);
    let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
    let id = item
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    if let Some(changes) = item.get("changes").and_then(Value::as_array) {
        for ch in changes {
            if let Some(path) = ch.get("path").and_then(Value::as_str) {
                let kind = ch.get("kind").and_then(Value::as_str).unwrap_or("edit");
                let op = match kind {
                    "add" | "create" => FileAccessOp::Write,
                    "delete" | "remove" => FileAccessOp::Delete,
                    "read" => FileAccessOp::Read,
                    _ => FileAccessOp::Edit,
                };
                push_bounded(
                    &mut state.file_accesses,
                    FileAccess {
                        path: sanitize_terminal_text(path),
                        op,
                        timestamp_ms: ts,
                    },
                    MAX_FILE_ACCESSES,
                );
            }
        }
    }

    if let Some(path) = item.get("path").and_then(Value::as_str) {
        let op = if item_type.contains("read") {
            FileAccessOp::Read
        } else if item_type.contains("create") || item_type.contains("write") {
            FileAccessOp::Write
        } else {
            FileAccessOp::Edit
        };
        push_bounded(
            &mut state.file_accesses,
            FileAccess {
                path: sanitize_terminal_text(path),
                op,
                timestamp_ms: ts,
            },
            MAX_FILE_ACCESSES,
        );
    }

    let preview = item
        .get("command")
        .or_else(|| item.get("path"))
        .or_else(|| item.get("summary"))
        .and_then(Value::as_str)
        .map(sanitize_terminal_text)
        .unwrap_or_else(|| item_type.to_string());

    if !preview.is_empty() && !item_type.is_empty() && item_type != "reasoning" {
        let failed = item
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("failed") || s.eq_ignore_ascii_case("error"));
        upsert_tool_peek(
            &mut state.tool_peek,
            ToolPeekEntry {
                tool_call_id: id,
                name: item_type.to_string(),
                arg_preview: truncate_chars(&preview, 240),
                state: if failed {
                    ToolPeekState::Failed
                } else {
                    ToolPeekState::Succeeded
                },
                started_at_ms: ts,
                duration_ms: item.get("duration_ms").and_then(Value::as_u64),
            },
        );
    }
}

fn parse_codex_quota_window(v: Option<&Value>, default_window_min: u64) -> Option<QuotaWindow> {
    let obj = v?;
    let used_percent = obj
        .get("used_percent")
        .or_else(|| obj.get("used_percentage"))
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

fn evaluate_codex_status(
    st: &CodexRolloutState,
    any_subagent_working: bool,
    has_children: bool,
    now_ms: u64,
) -> (
    SessionStatus,
    Option<ToolPeekEntry>,
    Vec<ToolPeekEntry>,
    Option<String>,
) {
    let mut peek = st.tool_peek.clone();
    let mut pending_approval = st.explicit_approval.clone();

    let mut open_list: Vec<&ToolPeekEntry> = st.open_tools.values().collect();
    open_list.sort_by_key(|t| t.started_at_ms);

    if pending_approval.is_none() {
        for tool in open_list.iter().rev() {
            let approval_gated = matches!(
                tool.name.as_str(),
                "shell" | "exec_command" | "apply_patch" | "custom_tool_call" | "local_shell"
            );
            let elapsed = if tool.started_at_ms > 0 {
                now_ms.saturating_sub(tool.started_at_ms)
            } else {
                0
            };
            if approval_gated && !has_children && elapsed >= APPROVAL_DELAY_MS {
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
    }

    let current_task = pending_approval
        .as_ref()
        .map(|p| format!("Approve {}: {}", p.name, p.arg_preview))
        .or_else(|| {
            open_list
                .last()
                .map(|t| format!("{}: {}", t.name, t.arg_preview))
        });

    let status = if pending_approval.is_some() {
        SessionStatus::WaitingForApproval
    } else if !st.open_tools.is_empty() || any_subagent_working || has_children {
        SessionStatus::Executing
    } else {
        match st.status_hint {
            CodexStatusHint::Working => SessionStatus::Thinking,
            CodexStatusHint::RateLimited => SessionStatus::RateLimited,
            CodexStatusHint::Error => SessionStatus::Error,
            CodexStatusHint::Idle => SessionStatus::Waiting,
        }
    };

    (status, pending_approval, peek, current_task)
}

fn format_codex_tool_preview(name: &str, raw_args: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(raw_args) {
        if let Some(cmd) = v.get("cmd").or_else(|| v.get("command")) {
            if let Some(s) = cmd.as_str() {
                return truncate_chars(&sanitize_terminal_text(s), 240);
            }
            if let Some(arr) = cmd.as_array() {
                let joined = arr
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ");
                return truncate_chars(&sanitize_terminal_text(&joined), 240);
            }
        }
        if let Some(p) = v
            .get("path")
            .or_else(|| v.get("file_path"))
            .and_then(Value::as_str)
        {
            return truncate_chars(&sanitize_terminal_text(p), 240);
        }
    }
    if name == "apply_patch"
        && let Some(file_line) = raw_args.lines().find(|l| {
            l.starts_with("*** Update File:")
                || l.starts_with("*** Add File:")
                || l.starts_with("*** Delete File:")
        })
    {
        return truncate_chars(&sanitize_terminal_text(file_line), 240);
    }
    truncate_chars(&sanitize_terminal_text(raw_args), 240)
}

fn extract_codex_file_access(list: &mut Vec<FileAccess>, tool_name: &str, raw_args: &str, ts: u64) {
    if tool_name == "apply_patch" {
        for line in raw_args.lines() {
            if let Some(p) = line.strip_prefix("*** Update File:") {
                push_bounded(
                    list,
                    FileAccess {
                        path: sanitize_terminal_text(p.trim()),
                        op: FileAccessOp::Edit,
                        timestamp_ms: ts,
                    },
                    MAX_FILE_ACCESSES,
                );
            } else if let Some(p) = line.strip_prefix("*** Add File:") {
                push_bounded(
                    list,
                    FileAccess {
                        path: sanitize_terminal_text(p.trim()),
                        op: FileAccessOp::Write,
                        timestamp_ms: ts,
                    },
                    MAX_FILE_ACCESSES,
                );
            } else if let Some(p) = line.strip_prefix("*** Delete File:") {
                push_bounded(
                    list,
                    FileAccess {
                        path: sanitize_terminal_text(p.trim()),
                        op: FileAccessOp::Delete,
                        timestamp_ms: ts,
                    },
                    MAX_FILE_ACCESSES,
                );
            }
        }
        return;
    }

    if let Ok(v) = serde_json::from_str::<Value>(raw_args)
        && let Some(p) = v
            .get("file_path")
            .or_else(|| v.get("path"))
            .and_then(Value::as_str)
    {
        let op = if tool_name.contains("read") || tool_name.contains("view") {
            FileAccessOp::Read
        } else if tool_name.contains("write") || tool_name.contains("create") {
            FileAccessOp::Write
        } else {
            FileAccessOp::Edit
        };
        push_bounded(
            list,
            FileAccess {
                path: sanitize_terminal_text(p),
                op,
                timestamp_ms: ts,
            },
            MAX_FILE_ACCESSES,
        );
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

fn push_bounded<T>(vec: &mut Vec<T>, item: T, max_len: usize) {
    if vec.len() >= max_len {
        let excess = vec.len() + 1 - max_len;
        vec.drain(0..excess);
    }
    vec.push(item);
}
