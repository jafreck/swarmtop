use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, params_from_iter};
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::Value;

use crate::model::{
    AgentSession, CallUsage, ChatEntry, ChatRole, CostBreakdown, FileAccess, FileAccessOp,
    LaunchSurface, MemoryStats, SessionStatus, SubagentInfo, TokenUsage, ToolPeekEntry,
    ToolPeekState,
};
use crate::pricing::{context_window_for_model, price_call};
use crate::provider::opencode::{is_transient_sqlite_busy, open_readonly_sqlite};
use crate::provider::{Provider, ProviderContext, ProviderDiagnostic, ProviderOutput};
use crate::sys::ProcessInfo;
use crate::sys::sanitize::{
    abbreviate_home, normalize_slashes, parse_timestamp_ms, project_name_from_cwd, redact_secrets,
    sanitize_terminal_text, truncate_chars,
};
use crate::tailer::TailerCache;

const MAX_CHAT_TAIL: usize = 12;
const MAX_TOOL_PEEK: usize = 16;
const MAX_FILE_ACCESSES: usize = 200;
const MAX_HISTORY: usize = 64;

#[derive(Debug, Default)]
struct CopilotEventState {
    session_id: String,
    cwd: String,
    repository: Option<String>,
    branch: Option<String>,
    version: String,
    producer: String,
    model: String,
    effort: String,
    started_at_ms: u64,
    last_activity_ms: u64,
    first_prompt: Option<String>,
    turn_count: u32,
    compaction_count: u32,
    fallback_usage: TokenUsage,
    fallback_cost: CostBreakdown,
    fallback_context_used: u64,
    open_tools: HashMap<String, ToolPeekEntry>,
    pending_approval: Option<ToolPeekEntry>,
    tool_peek: Vec<ToolPeekEntry>,
    subagents: HashMap<String, CopilotSubagentState>,
    seen_usage_ids: HashSet<String>,
    chat_tail: Vec<ChatEntry>,
    file_accesses: Vec<FileAccess>,
    token_history: Vec<u64>,
    context_history: Vec<u64>,
    status_hint: CopilotStatusHint,
    parse_errors: usize,
    lines_seen: usize,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum CopilotStatusHint {
    #[default]
    Idle,
    Thinking,
    Executing,
    Done,
}

#[derive(Debug, Default)]
struct CopilotDbSessionMeta {
    cwd: String,
    branch: Option<String>,
    summary: Option<String>,
    created_at_ms: u64,
    updated_at_ms: u64,
}

#[derive(Debug, Default)]
struct CopilotDbUsage {
    row_count: usize,
    usage: TokenUsage,
    cost: CostBreakdown,
    latest_context_tokens: u64,
    latest_model: Option<String>,
    subagents: HashMap<String, CopilotDbAgentUsage>,
}

#[derive(Debug, Default)]
struct CopilotDbAgentUsage {
    usage: TokenUsage,
    cost: CostBreakdown,
}

#[derive(Debug)]
struct CopilotSubagentState {
    info: SubagentInfo,
    started_at_ms: u64,
    usage: TokenUsage,
    tool_call_ids: HashSet<String>,
}

pub struct CopilotProvider {
    root: PathBuf,
    tailer: TailerCache<CopilotEventState>,
}

impl CopilotProvider {
    pub fn from_env() -> Self {
        let root = std::env::var("COPILOT_HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                dirs::home_dir()
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join(".copilot")
            });
        Self::with_root(root)
    }

    pub fn with_root(root: PathBuf) -> Self {
        Self {
            root,
            tailer: TailerCache::new(),
        }
    }

    fn db_path(&self) -> PathBuf {
        self.root.join("session-store.db")
    }

    fn session_state_dir(&self) -> PathBuf {
        self.root.join("session-state")
    }

    /// Discover active `(session_id, pid, session_dir)` without scanning 20,000+ dead dirs!
    fn discover_live_sessions(
        &self,
        live_procs: &[&ProcessInfo],
        ctx: &ProviderContext<'_>,
        conn: Option<&Connection>,
    ) -> Vec<(String, u32, PathBuf)> {
        let state_dir = self.session_state_dir();
        if !state_dir.is_dir() {
            return Vec::new();
        }

        let mut candidate_ids: Vec<String> = Vec::new();
        let mut seen_ids: HashSet<String> = HashSet::new();

        // Strategy 1: Open fds held by live `copilot` PIDs (instant O(live_pids))
        for &p in live_procs {
            for fp in ctx.procs.open_files(p.pid) {
                if let Some(sid) = extract_session_id_from_path(fp, &state_dir)
                    && seen_ids.insert(sid.clone())
                {
                    candidate_ids.push(sid);
                }
            }
        }

        // Strategy 2: Indexed SQLite query over `session-store.db` (recent 128 + WHERE cwd IN (...))
        if let Some(c) = conn {
            for sid in query_recent_db_session_ids(c, live_procs) {
                if seen_ids.insert(sid.clone()) {
                    candidate_ids.push(sid);
                }
            }
        }

        let mut found: Vec<(String, u32, PathBuf)> = Vec::new();
        let mut found_pids: HashSet<(String, u32)> = HashSet::new();

        for sid in &candidate_ids {
            let sdir = state_dir.join(sid);
            for pid in find_live_lock_pids(&sdir, live_procs, ctx) {
                if found_pids.insert((sid.clone(), pid)) {
                    found.push((sid.clone(), pid, sdir.clone()));
                }
            }
        }

        // Strategy 3: Bounded fallback directory scan if no locks found yet (e.g. fresh DB-less setup/tests)
        if found.is_empty()
            && let Ok(entries) = fs::read_dir(&state_dir)
        {
            for entry in entries.flatten().take(512) {
                let sdir = entry.path();
                if !sdir.is_dir() {
                    continue;
                }
                let Some(sid) = sdir.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if seen_ids.contains(sid) {
                    continue;
                }
                for pid in find_live_lock_pids(&sdir, live_procs, ctx) {
                    if found_pids.insert((sid.to_string(), pid)) {
                        found.push((sid.to_string(), pid, sdir.clone()));
                    }
                }
            }
        }

        found.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        found
    }
}

/// Classify whether a Copilot process is a CLI binary or an IDE/SDK host (`copilot-runtime`).
pub fn classify_copilot_launch_surface(proc: &ProcessInfo) -> LaunchSurface {
    let comm = proc.comm.to_ascii_lowercase();
    let exe = normalize_slashes(&proc.exe).to_ascii_lowercase();
    let cmd = normalize_slashes(&proc.cmdline).to_ascii_lowercase();
    if comm == "copilot-runtime"
        || comm == "copilot-runtime.exe"
        || exe.ends_with("/copilot-runtime")
        || exe.ends_with("/copilot-runtime.exe")
        || exe.contains("visual studio code")
        || exe.contains("vscode")
        || exe.contains("copilot-sdk")
        || cmd.contains("copilot-sdk")
        || cmd.contains("copilot-runtime")
    {
        LaunchSurface::Ide
    } else {
        LaunchSurface::Cli
    }
}

impl Provider for CopilotProvider {
    fn id(&self) -> &'static str {
        "copilot"
    }

    fn badge(&self) -> &'static str {
        "GH"
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        // Amendment #4: Watch root NonRecursive ONLY (never recursive over 20k+ session-state dirs!).
        vec![self.root.clone()]
    }

    fn matches_process(&self, proc: &ProcessInfo) -> bool {
        let comm = proc.comm.to_ascii_lowercase();
        let exe = normalize_slashes(&proc.exe).to_ascii_lowercase();
        let cmd = normalize_slashes(&proc.cmdline).to_ascii_lowercase();
        comm == "copilot"
            || comm == "copilot.exe"
            || comm == "copilot-runtime"
            || comm == "copilot-runtime.exe"
            || exe.ends_with("/copilot")
            || exe.ends_with("/copilot.exe")
            || exe.ends_with("/copilot-runtime")
            || exe.ends_with("/copilot-runtime.exe")
            || cmd.contains("@github/copilot")
            || cmd.contains("/copilot-cli")
            || cmd.contains("copilot-sdk")
    }

    fn collect(&mut self, ctx: &ProviderContext<'_>) -> ProviderOutput {
        let mut output = ProviderOutput {
            data_path: abbreviate_home(&self.root.to_string_lossy()),
            ..Default::default()
        };

        // LIVE-PID GATE (Section 11 Amendment #3)
        let live_procs: Vec<&ProcessInfo> = ctx
            .procs
            .all()
            .filter(|p| self.matches_process(p))
            .collect();
        if live_procs.is_empty() {
            self.tailer.retain_paths(&HashSet::new());
            return output;
        }
        output
            .open_file_target_pids
            .extend(live_procs.iter().map(|p| p.pid));

        let db_path = self.db_path();
        let conn = if db_path.exists() {
            match open_readonly_sqlite(&db_path) {
                Ok(c) => Some(c),
                Err(e) if is_transient_sqlite_busy(&e) => None,
                Err(e) => {
                    output
                        .parse_errors
                        .push(format!("copilot session-store.db open error: {e}"));
                    None
                }
            }
        } else {
            None
        };

        let live_sessions = self.discover_live_sessions(&live_procs, ctx, conn.as_ref());
        if live_sessions.is_empty() {
            self.tailer.retain_paths(&HashSet::new());
            return output;
        }

        let active_sids: Vec<String> = live_sessions.iter().map(|(s, _, _)| s.clone()).collect();
        let db_meta = conn
            .as_ref()
            .map(|c| query_db_sessions_meta(c, &active_sids))
            .unwrap_or_default();
        let db_usage = conn
            .as_ref()
            .map(|c| query_db_usage(c, &active_sids))
            .unwrap_or_default();

        let mut active_event_paths = HashSet::new();
        let mut anchored_pids: HashSet<u32> = HashSet::new();

        for (session_id, pid, sdir) in live_sessions {
            // Dynamic per-active-session watch dir (Amendment #4)
            output.active_watch_dirs.push(sdir.clone());

            let events_path = sdir.join("events.jsonl");
            if fs::symlink_metadata(&events_path).is_ok_and(|m| m.file_type().is_file()) {
                active_event_paths.insert(events_path.clone());
                if let Err(e) = self.tailer.tail_file(&events_path, fold_copilot_event) {
                    output
                        .parse_errors
                        .push(format!("copilot tail {}: {e}", events_path.display()));
                }
            }

            let ev = self.tailer.get(&events_path).map(|c| &c.state);
            if let Some(st) = ev
                && st.lines_seen > 0
                && st.parse_errors == st.lines_seen
            {
                output.parse_errors.push(format!(
                    "copilot events.jsonl parse errors on {}/{} lines",
                    st.parse_errors, st.lines_seen
                ));
            }

            let meta = db_meta.get(&session_id);
            let usage_db = db_usage.get(&session_id);
            if ev.is_none() && meta.is_none() && usage_db.is_none() {
                continue;
            }
            let proc_info = ctx.procs.get(pid);

            let cwd = ev
                .map(|s| s.cwd.clone())
                .filter(|s| !s.is_empty())
                .or_else(|| meta.map(|m| m.cwd.clone()).filter(|s| !s.is_empty()))
                .or_else(|| proc_info.map(|p| p.cwd.clone()).filter(|s| !s.is_empty()))
                .unwrap_or_default();

            let model = ev
                .map(|s| s.model.clone())
                .filter(|m| !m.is_empty())
                .or_else(|| usage_db.and_then(|u| u.latest_model.clone()))
                .unwrap_or_else(|| "claude-sonnet-4".to_string());

            let context_window = context_window_for_model(&model);

            // Amendment #3: `assistant_usage_events` is authoritative when rows exist;
            // `input_tokens` is ALREADY inclusive of cache_read + cache_write!
            let (usage, cost, context_used_tokens) = if let Some(u) = usage_db
                && u.row_count > 0
            {
                (u.usage.clone(), u.cost.clone(), u.latest_context_tokens)
            } else if let Some(st) = ev {
                (
                    st.fallback_usage.clone(),
                    st.fallback_cost.clone(),
                    st.fallback_context_used,
                )
            } else {
                (TokenUsage::default(), CostBreakdown::default(), 0)
            };

            let context_percent = if context_window > 0 {
                ((context_used_tokens as f64 / context_window as f64) * 100.0).min(100.0)
            } else {
                0.0
            };

            let subagents: Vec<SubagentInfo> = ev
                .map(|s| {
                    let mut v: Vec<SubagentInfo> = s
                        .subagents
                        .iter()
                        .map(|(id, sub)| {
                            let mut info = sub.info.clone();
                            if let Some(usage) = usage_db.and_then(|db| {
                                db.subagents.get(id).or_else(|| db.subagents.get(&info.id))
                            }) {
                                info.tokens = usage.usage.total();
                                info.cost = Some(usage.cost.clone());
                            }
                            if info.status != SessionStatus::Done && sub.started_at_ms > 0 {
                                info.duration_ms =
                                    Some(ctx.now_ms.saturating_sub(sub.started_at_ms));
                            }
                            info
                        })
                        .collect();
                    v.sort_by(|a, b| a.id.cmp(&b.id));
                    v
                })
                .unwrap_or_default();
            let any_subagent_working = subagents.iter().any(|s| s.status.is_active());

            let pending_approval = ev.and_then(|s| s.pending_approval.clone());
            let open_tools_nonempty = ev.is_some_and(|s| !s.open_tools.is_empty());

            let status = if pending_approval.is_some() {
                SessionStatus::WaitingForApproval
            } else if open_tools_nonempty || any_subagent_working {
                SessionStatus::Executing
            } else {
                match ev.map(|s| s.status_hint).unwrap_or_default() {
                    CopilotStatusHint::Thinking => SessionStatus::Thinking,
                    CopilotStatusHint::Executing => SessionStatus::Executing,
                    CopilotStatusHint::Done => SessionStatus::Done,
                    CopilotStatusHint::Idle => SessionStatus::Waiting,
                }
            };

            let current_task = pending_approval
                .as_ref()
                .map(|p| format!("Approve {}: {}", p.name, p.arg_preview))
                .or_else(|| {
                    ev.and_then(|s| s.open_tools.values().last())
                        .map(|t| format!("{}: {}", t.name, t.arg_preview))
                });

            let custom_title = meta
                .and_then(|m| m.summary.clone())
                .filter(|s| !s.is_empty());
            let summary = ev
                .and_then(|s| s.first_prompt.clone())
                .or_else(|| custom_title.clone())
                .unwrap_or_default();

            let started_at_ms = ev
                .map(|s| s.started_at_ms)
                .filter(|&t| t > 0)
                .or_else(|| meta.map(|m| m.created_at_ms).filter(|&t| t > 0))
                .or_else(|| proc_info.map(|p| p.start_time_ms))
                .unwrap_or(ctx.now_ms);
            let last_activity_ms = ev
                .map(|s| s.last_activity_ms)
                .filter(|&t| t > 0)
                .or_else(|| meta.map(|m| m.updated_at_ms).filter(|&t| t > 0))
                .unwrap_or(started_at_ms);

            let git_branch = ev
                .and_then(|s| s.branch.clone())
                .or_else(|| meta.and_then(|m| m.branch.clone()));

            let (prov_id, _) = crate::pricing::normalize_model_and_provider("", &model);
            let launch_surface = proc_info
                .map(classify_copilot_launch_surface)
                .unwrap_or(LaunchSurface::Cli);
            let owns_process_tree = anchored_pids.insert(pid);

            output.sessions.push(AgentSession {
                provider: "copilot".to_string(),
                badge: "GH".to_string(),
                launch_surface,
                pid,
                process_start_ms: proc_info.map(|p| p.start_time_ms).unwrap_or(started_at_ms),
                session_id,
                project_name: project_name_from_cwd(&cwd),
                cwd,
                config_root: abbreviate_home(&self.root.to_string_lossy()),
                version: ev.map(|s| s.version.clone()).unwrap_or_default(),
                started_at_ms,
                last_activity_ms,
                status,
                model,
                model_provider: prov_id.unwrap_or("anthropic").to_string(),
                effort: ev.map(|s| s.effort.clone()).unwrap_or_default(),
                custom_title,
                summary,
                recap: None,
                current_task,
                context_used_tokens,
                context_window,
                context_percent,
                compaction_count: ev.map(|s| s.compaction_count).unwrap_or(0),
                turn_count: ev.map(|s| s.turn_count).unwrap_or(0),
                usage,
                cost,
                memory: MemoryStats::default(),
                owns_process_tree,
                git_branch,
                git_dirty: false,
                git_added: 0,
                git_modified: 0,
                tmux: None,
                subagents,
                children: Vec::new(),
                tool_peek: ev.map(|s| s.tool_peek.clone()).unwrap_or_default(),
                pending_approval,
                chat_tail: ev.map(|s| s.chat_tail.clone()).unwrap_or_default(),
                file_accesses: ev.map(|s| s.file_accesses.clone()).unwrap_or_default(),
                token_history: ev.map(|s| s.token_history.clone()).unwrap_or_default(),
                context_history: ev.map(|s| s.context_history.clone()).unwrap_or_default(),
            });
        }

        self.tailer.retain_paths(&active_event_paths);
        output
    }

    fn diagnose(&self, ctx: &ProviderContext<'_>) -> ProviderDiagnostic {
        let db = self.db_path();
        let state_dir = self.session_state_dir();
        let live_pids: Vec<u32> = ctx
            .procs
            .all()
            .filter(|p| self.matches_process(p))
            .map(|p| p.pid)
            .collect();
        ProviderDiagnostic {
            provider: "copilot".to_string(),
            badge: "GH".to_string(),
            roots: vec![
                (self.root.clone(), self.root.exists()),
                (db.clone(), db.exists()),
            ],
            live_pids,
            schema_info: format!(
                "inuse.<PID>.lock + events.jsonl + session-store.db (state_dir: {}, db: {})",
                state_dir.exists(),
                db.exists()
            ),
            warnings: Vec::new(),
        }
    }
}

fn extract_session_id_from_path(path: &Path, state_dir: &Path) -> Option<String> {
    let rel = path.strip_prefix(state_dir).ok()?;
    let first = rel.components().next()?;
    let s = first.as_os_str().to_str()?;
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

fn find_live_lock_pids(
    session_dir: &Path,
    live_procs: &[&ProcessInfo],
    ctx: &ProviderContext<'_>,
) -> Vec<u32> {
    let mut pids = Vec::new();
    if live_procs.len() <= 32 {
        for proc_info in live_procs {
            let pid = proc_info.pid;
            if !ctx.procs.is_alive(pid) {
                continue;
            }
            let lock_path = session_dir.join(format!("inuse.{pid}.lock"));
            if !fs::symlink_metadata(&lock_path).is_ok_and(|m| m.file_type().is_file()) {
                continue;
            }
            if let Ok(content) = fs::read_to_string(&lock_path) {
                let trimmed = content.trim();
                if let Ok(inner_pid) = trimmed.parse::<u32>()
                    && inner_pid != pid
                {
                    continue;
                }
            }
            pids.push(pid);
        }
        pids.sort_unstable();
        pids.dedup();
        return pids;
    }

    let Ok(entries) = fs::read_dir(session_dir) else {
        return pids;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(pid_part) = name_str
            .strip_prefix("inuse.")
            .and_then(|s| s.strip_suffix(".lock"))
        else {
            continue;
        };
        let Ok(pid) = pid_part.parse::<u32>() else {
            continue;
        };
        // Live-PID gate before opening lockfile or events.jsonl!
        if !ctx.procs.is_alive(pid) {
            continue;
        }
        // If lockfile has content, ensure it matches PID (if numeric)
        if let Ok(content) = fs::read_to_string(entry.path()) {
            let trimmed = content.trim();
            if let Ok(inner_pid) = trimmed.parse::<u32>()
                && inner_pid != pid
            {
                continue;
            }
        }
        pids.push(pid);
    }
    pids.sort_unstable();
    pids.dedup();
    pids
}

fn query_recent_db_session_ids(conn: &Connection, live_procs: &[&ProcessInfo]) -> Vec<String> {
    let mut ids = Vec::new();
    let mut seen = HashSet::new();

    if let Ok(mut stmt) = conn.prepare("SELECT id FROM sessions ORDER BY updated_at DESC LIMIT 512")
        && let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(0))
    {
        for id in rows.flatten() {
            if seen.insert(id.clone()) {
                ids.push(id);
            }
        }
    }

    // Amendment #3: `WHERE cwd IN (?, ...)` fallback for Windows / non-lsof environments
    let cwds: Vec<String> = live_procs
        .iter()
        .map(|p| p.cwd.clone())
        .filter(|c| !c.is_empty())
        .collect();
    if !cwds.is_empty() {
        let placeholders = vec!["?"; cwds.len()].join(", ");
        let sql = format!(
            "SELECT id FROM sessions WHERE cwd IN ({placeholders}) ORDER BY updated_at DESC LIMIT 64"
        );
        if let Ok(mut stmt) = conn.prepare(&sql)
            && let Ok(rows) =
                stmt.query_map(params_from_iter(cwds.iter()), |row| row.get::<_, String>(0))
        {
            for id in rows.flatten() {
                if seen.insert(id.clone()) {
                    ids.push(id);
                }
            }
        }
    }

    ids
}

fn query_db_sessions_meta(
    conn: &Connection,
    session_ids: &[String],
) -> HashMap<String, CopilotDbSessionMeta> {
    let mut map = HashMap::new();
    if session_ids.is_empty() {
        return map;
    }
    let placeholders = vec!["?"; session_ids.len()].join(", ");
    let sql = format!(
        "SELECT id, COALESCE(cwd,''), COALESCE(branch,''), COALESCE(summary,''), \
         COALESCE(created_at,''), COALESCE(updated_at,'') \
         FROM sessions WHERE id IN ({placeholders})"
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return map;
    };
    let Ok(rows) = stmt.query_map(params_from_iter(session_ids.iter()), |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
        ))
    }) else {
        return map;
    };

    for (id, cwd, branch, summary, created_at, updated_at) in rows.flatten() {
        map.insert(
            id,
            CopilotDbSessionMeta {
                cwd,
                branch: if branch.is_empty() {
                    None
                } else {
                    Some(sanitize_terminal_text(&branch))
                },
                summary: if summary.is_empty() {
                    None
                } else {
                    Some(sanitize_terminal_text(&summary))
                },
                created_at_ms: parse_timestamp_ms(&created_at).unwrap_or(0),
                updated_at_ms: parse_timestamp_ms(&updated_at).unwrap_or(0),
            },
        );
    }
    map
}

fn query_db_usage(conn: &Connection, session_ids: &[String]) -> HashMap<String, CopilotDbUsage> {
    let mut map: HashMap<String, CopilotDbUsage> = HashMap::new();
    if session_ids.is_empty() {
        return map;
    }
    let placeholders = vec!["?"; session_ids.len()].join(", ");
    let sql = format!(
        "SELECT session_id, COALESCE(model,''), agent_id, \
         COALESCE(input_tokens,0), COALESCE(output_tokens,0), \
         COALESCE(cache_read_tokens,0), COALESCE(cache_write_tokens,0), \
         COALESCE(reasoning_tokens,0) \
         FROM assistant_usage_events WHERE session_id IN ({placeholders}) ORDER BY id ASC"
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return map;
    };
    let Ok(rows) = stmt.query_map(params_from_iter(session_ids.iter()), |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, i64>(3)?.max(0) as u64,
            row.get::<_, i64>(4)?.max(0) as u64,
            row.get::<_, i64>(5)?.max(0) as u64,
            row.get::<_, i64>(6)?.max(0) as u64,
            row.get::<_, i64>(7)?.max(0) as u64,
        ))
    }) else {
        return map;
    };

    for (sid, model, agent_id, raw_in, out, cache_read, cache_write, reasoning) in rows.flatten() {
        let entry = map.entry(sid).or_default();
        entry.row_count += 1;

        let is_subagent = agent_id.as_deref().is_some_and(|a| !a.is_empty());
        if is_subagent {
            entry.usage.subagent_tokens_included = true;
        } else {
            // Amendment #3: Copilot `input_tokens` is ALREADY inclusive of cache_read + cache_write!
            entry.latest_context_tokens = raw_in;
            if !model.is_empty() {
                entry.latest_model = Some(model.clone());
            }
        }

        // Normalize inclusive `input_tokens` -> canonical `uncached_input_tokens`
        let uncached_input = raw_in.saturating_sub(cache_read.saturating_add(cache_write));
        let call = CallUsage {
            model,
            model_provider: String::new(),
            uncached_input_tokens: uncached_input,
            output_tokens: out.max(reasoning),
            cache_read_tokens: cache_read,
            cache_write_tokens: cache_write,
            reasoning_tokens: reasoning,
        };
        let cost = price_call(&call);
        entry.usage.add_call(&call);
        entry.cost.add_assign(&cost);
        if let Some(agent_id) = agent_id.filter(|id| !id.is_empty()) {
            let subagent = entry.subagents.entry(agent_id).or_default();
            subagent.usage.add_call(&call);
            subagent.cost.add_assign(&cost);
        }
    }

    map
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawTimestamp<'a> {
    Num(u64),
    Str(Cow<'a, str>),
    Other(IgnoredAny),
}

impl RawTimestamp<'_> {
    fn to_ms(&self) -> u64 {
        match self {
            Self::Num(n) => *n,
            Self::Str(s) => parse_timestamp_ms(s).unwrap_or(0),
            Self::Other(_) => 0,
        }
    }
}

/// Zero-allocation prefilter header that still validates full JSON syntax while skipping
/// multi-MB ignored payloads (e.g. `hook.start`, `tool.execution_complete.result`).
#[derive(Deserialize)]
struct CopilotEventHeader<'a> {
    #[serde(rename = "type", borrow)]
    ev_type: Option<Cow<'a, str>>,
    #[serde(rename = "agentId", borrow)]
    agent_id: Option<Cow<'a, str>>,
    #[serde(borrow)]
    timestamp: Option<RawTimestamp<'a>>,
}

#[derive(Deserialize)]
struct ToolCompleteEvent<'a> {
    #[serde(borrow)]
    data: Option<ToolCompleteData<'a>>,
}

#[derive(Deserialize)]
struct ToolCompleteData<'a> {
    #[serde(rename = "toolCallId", borrow)]
    tool_call_id: Option<Cow<'a, str>>,
    success: Option<bool>,
    #[serde(rename = "durationMs")]
    duration_ms: Option<u64>,
}

fn is_host_metadata_tool(name: &str) -> bool {
    matches!(
        name,
        "rename_chat"
            | "add_artifact_or_reference"
            | "remove_artifact_or_reference"
            | "list_artifacts_and_references"
            | "tool_search_tool"
            | "get_session_context"
            | "get_current_session"
            | "list_sessions"
            | "readSessionsList"
    )
}

fn fold_copilot_event(state: &mut CopilotEventState, line: &str) {
    state.lines_seen += 1;
    let Ok(header) = serde_json::from_str::<CopilotEventHeader<'_>>(line) else {
        state.parse_errors += 1;
        return;
    };

    let ts = header.timestamp.as_ref().map_or(0, RawTimestamp::to_ms);
    if ts > 0 {
        if state.started_at_ms == 0 || ts < state.started_at_ms {
            state.started_at_ms = ts;
        }
        if ts > state.last_activity_ms {
            state.last_activity_ms = ts;
        }
    }

    let Some(ev_type_cow) = header.ev_type else {
        state.parse_errors += 1;
        return;
    };
    let ev_type = ev_type_cow.as_ref();
    let header_agent_id = header.agent_id.as_deref().filter(|id| !id.is_empty());

    // Fast path: skip high-volume events we don't fold without building a serde_json::Value DOM.
    if let Some(_aid) = header_agent_id
        && !matches!(
            ev_type,
            "subagent.started"
                | "subagent.completed"
                | "session.usage_record"
                | "tool.execution_start"
                | "assistant.message"
                | "session.model_change"
        )
    {
        return;
    }

    if header_agent_id.is_none() && ev_type == "tool.execution_complete" {
        if let Ok(parsed) = serde_json::from_str::<ToolCompleteEvent<'_>>(line) {
            let id = parsed
                .data
                .as_ref()
                .and_then(|d| d.tool_call_id.as_deref())
                .unwrap_or("");
            let success = parsed.data.as_ref().and_then(|d| d.success).unwrap_or(true);
            let dur = parsed
                .data
                .as_ref()
                .and_then(|d| d.duration_ms)
                .or_else(|| {
                    state.open_tools.get(id).and_then(|t| {
                        if ts >= t.started_at_ms && t.started_at_ms > 0 {
                            Some(ts - t.started_at_ms)
                        } else {
                            None
                        }
                    })
                });
            complete_open_tool(state, id, success, dur);
        }
        return;
    }

    if header_agent_id.is_none()
        && !matches!(
            ev_type,
            "session.start"
                | "session.resume"
                | "session.context_changed"
                | "session.model_change"
                | "user.message"
                | "assistant.turn_start"
                | "assistant.message"
                | "tool.execution_start"
                | "external_tool.requested"
                | "permission.requested"
                | "human_response.recorded"
                | "external_tool.completed"
                | "permission.resolved"
                | "subagent.started"
                | "subagent.completed"
                | "session.usage_record"
                | "session.compaction_complete"
                | "assistant.turn_end"
                | "session.shutdown"
        )
    {
        return;
    }

    let Ok(val) = serde_json::from_str::<Value>(line) else {
        state.parse_errors += 1;
        return;
    };
    let data = val.get("data").unwrap_or(&val);

    let agent_id = header_agent_id;
    if let Some(agent_id) = agent_id
        && !matches!(ev_type, "subagent.started" | "subagent.completed")
    {
        let usage_call = if ev_type == "session.usage_record" {
            copilot_usage_call(state, &val, data, agent_id)
        } else {
            None
        };
        if let Some(subagent) = state.subagents.get_mut(agent_id) {
            match ev_type {
                "tool.execution_start" => {
                    if let Some(id) = data.get("toolCallId").and_then(Value::as_str)
                        && subagent.tool_call_ids.insert(id.to_string())
                    {
                        subagent.info.tool_calls = subagent.info.tool_calls.saturating_add(1);
                    }
                }
                "assistant.message" | "session.model_change" => {
                    if let Some(model) = data
                        .get("model")
                        .or_else(|| data.get("newModel"))
                        .or_else(|| data.get("selectedModel"))
                        .and_then(Value::as_str)
                        .filter(|model| !model.is_empty())
                    {
                        subagent.info.model = Some(model.to_string());
                    }
                }
                _ => {}
            }
            if let Some(call) = &usage_call {
                subagent.usage.add_call(call);
                subagent.info.tokens = subagent.usage.total();
                subagent
                    .info
                    .cost
                    .get_or_insert_with(CostBreakdown::default)
                    .add_assign(&price_call(call));
            }
        }
        if let Some(call) = usage_call {
            state.fallback_usage.add_call(&call);
            state.fallback_usage.subagent_tokens_included = true;
            state.fallback_cost.add_assign(&price_call(&call));
            push_bounded(
                &mut state.token_history,
                state.fallback_usage.total(),
                MAX_HISTORY,
            );
        }
        return;
    }

    match ev_type {
        "session.start" | "session.resume" => {
            if state.status_hint == CopilotStatusHint::Done {
                state.status_hint = CopilotStatusHint::Idle;
            }
            if let Some(sid) = data.get("sessionId").and_then(Value::as_str) {
                state.session_id = sid.to_string();
            }
            if let Some(m) = data.get("selectedModel").and_then(Value::as_str)
                && !m.is_empty()
            {
                state.model = m.to_string();
            }
            if let Some(e) = data.get("reasoningEffort").and_then(Value::as_str) {
                state.effort = e.to_string();
            }
            if let Some(v) = data.get("copilotVersion").and_then(Value::as_str) {
                state.version = v.to_string();
            }
            if let Some(p) = data.get("producer").and_then(Value::as_str) {
                state.producer = p.to_string();
            }
            if let Some(ctx_obj) = data.get("context") {
                if let Some(c) = ctx_obj.get("cwd").and_then(Value::as_str) {
                    state.cwd = c.to_string();
                }
                if let Some(r) = ctx_obj.get("repository").and_then(Value::as_str) {
                    state.repository = Some(sanitize_terminal_text(r));
                }
                if let Some(b) = ctx_obj.get("branch").and_then(Value::as_str) {
                    state.branch = Some(sanitize_terminal_text(b));
                }
            }
        }
        "session.context_changed" => {
            if let Some(c) = data
                .get("cwd")
                .or_else(|| data.get("context").and_then(|x| x.get("cwd")))
                .and_then(Value::as_str)
            {
                state.cwd = c.to_string();
            }
            if let Some(b) = data
                .get("branch")
                .or_else(|| data.get("context").and_then(|x| x.get("branch")))
                .and_then(Value::as_str)
            {
                state.branch = Some(sanitize_terminal_text(b));
            }
        }
        "session.model_change" => {
            if let Some(m) = data
                .get("newModel")
                .or_else(|| data.get("selectedModel"))
                .and_then(Value::as_str)
            {
                state.model = m.to_string();
            }
            if let Some(e) = data.get("reasoningEffort").and_then(Value::as_str) {
                state.effort = e.to_string();
            }
        }
        "user.message" => {
            state.turn_count = state.turn_count.saturating_add(1);
            state.status_hint = CopilotStatusHint::Thinking;
            if let Some(content) = data
                .get("content")
                .or_else(|| data.get("transformedContent"))
                .and_then(Value::as_str)
            {
                let clean = sanitize_terminal_text(content);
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
        }
        "assistant.turn_start" => {
            state.status_hint = CopilotStatusHint::Thinking;
        }
        "assistant.message" => {
            if let Some(m) = data.get("model").and_then(Value::as_str)
                && !m.is_empty()
            {
                state.model = m.to_string();
            }
            if let Some(content) = data.get("content").and_then(Value::as_str) {
                let clean = sanitize_terminal_text(content);
                if !clean.is_empty() {
                    push_bounded(
                        &mut state.chat_tail,
                        ChatEntry {
                            role: ChatRole::Assistant,
                            text: truncate_chars(&redact_secrets(&clean), 240),
                            timestamp_ms: ts,
                        },
                        MAX_CHAT_TAIL,
                    );
                }
            }
            if let Some(reqs) = data.get("toolRequests").and_then(Value::as_array) {
                for r in reqs {
                    let id = r
                        .get("toolCallId")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let name = r
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("tool")
                        .to_string();
                    let args = r.get("arguments");
                    let preview = format_copilot_tool_preview(&name, args);
                    let entry = ToolPeekEntry {
                        tool_call_id: id.clone(),
                        name,
                        arg_preview: preview,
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
        "tool.execution_start" => {
            let id = data
                .get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let name = data
                .get("toolName")
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string();
            let args = data.get("arguments");
            let preview = format_copilot_tool_preview(&name, args);
            record_copilot_file_access(&mut state.file_accesses, &name, args, ts);

            let is_user_prompt = name == "ask_user";
            let entry = ToolPeekEntry {
                tool_call_id: id.clone(),
                name,
                arg_preview: preview,
                state: if is_user_prompt {
                    ToolPeekState::PendingApproval
                } else {
                    ToolPeekState::Running
                },
                started_at_ms: ts,
                duration_ms: None,
            };
            if is_user_prompt {
                state.pending_approval = Some(entry.clone());
            }
            if !id.is_empty() {
                state.open_tools.insert(id, entry.clone());
            }
            upsert_tool_peek(&mut state.tool_peek, entry);
            state.status_hint = CopilotStatusHint::Executing;
        }
        "permission.requested" => {
            let id = data
                .get("toolCallId")
                .or_else(|| data.get("requestId"))
                .and_then(Value::as_str)
                .unwrap_or("approval")
                .to_string();
            let name = data
                .get("toolName")
                .or_else(|| data.get("kind"))
                .and_then(Value::as_str)
                .unwrap_or("approval")
                .to_string();
            let preview = format_copilot_tool_preview(
                &name,
                data.get("arguments").or_else(|| data.get("command")),
            );
            let entry = ToolPeekEntry {
                tool_call_id: id,
                name,
                arg_preview: preview,
                state: ToolPeekState::PendingApproval,
                started_at_ms: ts,
                duration_ms: None,
            };
            state.pending_approval = Some(entry.clone());
            upsert_tool_peek(&mut state.tool_peek, entry);
        }
        "external_tool.requested" => {
            let id = data
                .get("toolCallId")
                .or_else(|| data.get("requestId"))
                .and_then(Value::as_str)
                .unwrap_or("approval")
                .to_string();
            let name = data
                .get("toolName")
                .or_else(|| data.get("kind"))
                .and_then(Value::as_str)
                .unwrap_or("approval")
                .to_string();
            let preview = format_copilot_tool_preview(
                &name,
                data.get("arguments").or_else(|| data.get("command")),
            );
            let has_handler = data
                .get("hasHandler")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let is_approval = !has_handler && !is_host_metadata_tool(&name);
            let entry = ToolPeekEntry {
                tool_call_id: id.clone(),
                name,
                arg_preview: preview,
                state: if is_approval {
                    ToolPeekState::PendingApproval
                } else {
                    ToolPeekState::Running
                },
                started_at_ms: ts,
                duration_ms: None,
            };
            if is_approval {
                state.pending_approval = Some(entry.clone());
            } else if !id.is_empty() {
                state.open_tools.insert(id, entry.clone());
            }
            upsert_tool_peek(&mut state.tool_peek, entry);
        }
        "human_response.recorded" | "external_tool.completed" | "permission.resolved" => {
            let id = data
                .get("toolCallId")
                .or_else(|| data.get("requestId"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let success = data.get("success").and_then(Value::as_bool).unwrap_or(true);
            if !id.is_empty() {
                let dur = state.open_tools.get(id).and_then(|t| {
                    if ts >= t.started_at_ms && t.started_at_ms > 0 {
                        Some(ts - t.started_at_ms)
                    } else {
                        None
                    }
                });
                complete_open_tool(state, id, success, dur);
            }
            if state
                .pending_approval
                .as_ref()
                .is_some_and(|p| id.is_empty() || p.tool_call_id == id)
                && let Some(prev) = state.pending_approval.take()
            {
                for item in &mut state.tool_peek {
                    if item.tool_call_id == prev.tool_call_id {
                        item.state = if success {
                            ToolPeekState::Succeeded
                        } else {
                            ToolPeekState::Failed
                        };
                    }
                }
            }
        }
        "subagent.started" => {
            let aid = agent_id
                .or_else(|| data.get("agentId").and_then(Value::as_str))
                .or_else(|| data.get("toolCallId").and_then(Value::as_str))
                .unwrap_or("subagent")
                .to_string();
            let name = data
                .get("agentDisplayName")
                .or_else(|| data.get("agentName"))
                .and_then(Value::as_str)
                .map(sanitize_terminal_text)
                .unwrap_or_else(|| aid.clone());
            let model = data
                .get("model")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            state
                .subagents
                .entry(aid.clone())
                .or_insert_with(|| CopilotSubagentState {
                    info: SubagentInfo {
                        id: aid,
                        name,
                        model,
                        status: SessionStatus::Executing,
                        tokens: 0,
                        cost: None,
                        tool_calls: 0,
                        duration_ms: None,
                    },
                    started_at_ms: ts,
                    usage: TokenUsage::default(),
                    tool_call_ids: HashSet::new(),
                });
        }
        "subagent.completed" => {
            let aid = agent_id
                .or_else(|| data.get("agentId").and_then(Value::as_str))
                .or_else(|| data.get("toolCallId").and_then(Value::as_str))
                .unwrap_or("subagent")
                .to_string();
            let subagent =
                state
                    .subagents
                    .entry(aid.clone())
                    .or_insert_with(|| CopilotSubagentState {
                        info: SubagentInfo {
                            id: aid.clone(),
                            name: data
                                .get("agentDisplayName")
                                .or_else(|| data.get("agentName"))
                                .and_then(Value::as_str)
                                .map(sanitize_terminal_text)
                                .unwrap_or(aid),
                            model: data
                                .get("model")
                                .and_then(Value::as_str)
                                .map(ToOwned::to_owned),
                            status: SessionStatus::Done,
                            tokens: 0,
                            cost: None,
                            tool_calls: 0,
                            duration_ms: None,
                        },
                        started_at_ms: 0,
                        usage: TokenUsage::default(),
                        tool_call_ids: HashSet::new(),
                    });
            let entry = &mut subagent.info;
            entry.status = SessionStatus::Done;
            if let Some(t) = data.get("totalTokens").and_then(Value::as_u64) {
                entry.tokens = t;
            }
            if let Some(tc) = data.get("totalToolCalls").and_then(Value::as_u64) {
                entry.tool_calls = tc.min(u32::MAX as u64) as u32;
            }
            entry.duration_ms = data.get("durationMs").and_then(Value::as_u64).or_else(|| {
                (subagent.started_at_ms > 0).then(|| ts.saturating_sub(subagent.started_at_ms))
            });
        }
        "session.usage_record" => {
            if let Some(call) = copilot_usage_call(state, &val, data, "") {
                let context_used = call.total_input_tokens();
                state.fallback_usage.add_call(&call);
                state.fallback_cost.add_assign(&price_call(&call));
                state.fallback_context_used = context_used;
                push_bounded(
                    &mut state.token_history,
                    state.fallback_usage.total(),
                    MAX_HISTORY,
                );
                push_bounded(&mut state.context_history, context_used, MAX_HISTORY);
            }
        }
        "session.compaction_complete" => {
            if data.get("success").and_then(Value::as_bool).unwrap_or(true) {
                state.compaction_count = state.compaction_count.saturating_add(1);
            }
        }
        "assistant.turn_end" => {
            state.status_hint = CopilotStatusHint::Idle;
        }
        "session.shutdown" => {
            state.status_hint = CopilotStatusHint::Done;
            state.pending_approval = None;
            state.open_tools.clear();
        }
        _ => {}
    }
}

fn complete_open_tool(state: &mut CopilotEventState, id: &str, success: bool, dur: Option<u64>) {
    state.open_tools.remove(id);
    if state
        .pending_approval
        .as_ref()
        .is_some_and(|p| p.tool_call_id == id)
    {
        state.pending_approval = None;
    }
    for item in &mut state.tool_peek {
        if item.tool_call_id == id {
            item.state = if success {
                ToolPeekState::Succeeded
            } else {
                ToolPeekState::Failed
            };
            if dur.is_some() {
                item.duration_ms = dur;
            }
        }
    }
}

fn copilot_usage_call(
    state: &mut CopilotEventState,
    event: &Value,
    data: &Value,
    agent_id: &str,
) -> Option<CallUsage> {
    let usage = data.get("usage")?;
    let details = usage
        .get("copilotUsage")
        .and_then(|usage| usage.get("tokenDetails"))
        .filter(|details| details.is_object())
        .unwrap_or(usage);
    let tokens = |camel: &str, snake: &str| {
        details
            .get(camel)
            .or_else(|| details.get(snake))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    let cache_read = tokens("cacheReadTokens", "cache_read_tokens");
    let cache_write = tokens("cacheWriteTokens", "cache_write_tokens");
    let reasoning = tokens("reasoningTokens", "reasoning_tokens");
    let call = CallUsage {
        model: usage
            .get("model")
            .and_then(Value::as_str)
            .or_else(|| {
                state
                    .subagents
                    .get(agent_id)
                    .and_then(|sub| sub.info.model.as_deref())
            })
            .unwrap_or(&state.model)
            .to_string(),
        model_provider: String::new(),
        uncached_input_tokens: tokens("inputTokens", "input_tokens")
            .saturating_sub(cache_read.saturating_add(cache_write)),
        output_tokens: tokens("outputTokens", "output_tokens").max(reasoning),
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_write,
        reasoning_tokens: reasoning,
    };
    if call.is_empty() {
        return None;
    }
    if let Some(id) = usage
        .get("accounting")
        .and_then(|a| a.get("usageId"))
        .or_else(|| event.get("id"))
        .and_then(Value::as_str)
        && !state.seen_usage_ids.insert(format!("{agent_id}:{id}"))
    {
        return None;
    }
    Some(call)
}

fn format_copilot_tool_preview(name: &str, args: Option<&Value>) -> String {
    let Some(a) = args else {
        return String::new();
    };
    if let Some(s) = a.as_str() {
        return truncate_chars(&sanitize_terminal_text(s), 240);
    }
    let raw = match name {
        "bash" | "shell" => a
            .get("command")
            .or_else(|| a.get("description"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        "view" | "edit" | "create" => a.get("path").and_then(Value::as_str).map(ToOwned::to_owned),
        "grep" | "glob" => a
            .get("pattern")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        "ask_user" => a
            .get("message")
            .or_else(|| a.get("question"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        _ => a
            .get("command")
            .or_else(|| a.get("path"))
            .or_else(|| a.get("description"))
            .or_else(|| a.get("prompt"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
    }
    .unwrap_or_else(|| a.to_string());
    truncate_chars(&sanitize_terminal_text(&raw), 240)
}

fn record_copilot_file_access(
    list: &mut Vec<FileAccess>,
    tool_name: &str,
    args: Option<&Value>,
    ts: u64,
) {
    let op = match tool_name {
        "view" => FileAccessOp::Read,
        "create" => FileAccessOp::Write,
        "edit" => FileAccessOp::Edit,
        _ => return,
    };
    let Some(path) = args.and_then(|v| v.get("path")).and_then(Value::as_str) else {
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
