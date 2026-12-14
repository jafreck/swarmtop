use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, ErrorCode, OpenFlags, params_from_iter};
use serde_json::Value;

use crate::model::{
    AgentSession, CallUsage, CostBreakdown, LaunchSurface, MemoryStats, SessionStatus,
    SubagentInfo, TokenUsage, ToolPeekEntry, ToolPeekState,
};
use crate::pricing::{context_window_for_model, price_call};
use crate::provider::{Provider, ProviderContext, ProviderDiagnostic, ProviderOutput};
use crate::sys::ProcessInfo;
use crate::sys::sanitize::{
    abbreviate_home, normalize_slashes, project_name_from_cwd, sanitize_terminal_text,
    truncate_chars,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenCodeSchema {
    V2,
    V1,
    Unknown,
}

pub struct OpenCodeProvider {
    db_candidates: Vec<PathBuf>,
}

impl OpenCodeProvider {
    pub fn from_env() -> Self {
        let mut candidates = Vec::new();
        if let Ok(dir) = std::env::var("OPENCODE_DATA_DIR")
            && !dir.trim().is_empty()
        {
            candidates.push(PathBuf::from(dir).join("opencode.db"));
        }
        if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
            && !xdg.trim().is_empty()
        {
            candidates.push(PathBuf::from(xdg).join("opencode").join("opencode.db"));
        }
        if let Some(home) = dirs::home_dir() {
            candidates.push(home.join(".local/share/opencode/opencode.db"));
            #[cfg(target_os = "macos")]
            candidates.push(home.join("Library/Application Support/opencode/opencode.db"));
        }
        if let Some(data_local) = dirs::data_local_dir() {
            let p = data_local.join("opencode").join("opencode.db");
            if !candidates.contains(&p) {
                candidates.push(p);
            }
        }
        Self {
            db_candidates: candidates,
        }
    }

    pub fn with_db_path(db_path: PathBuf) -> Self {
        Self {
            db_candidates: vec![db_path],
        }
    }

    fn resolve_db_path(&self) -> Option<PathBuf> {
        self.db_candidates.iter().find(|p| p.exists()).cloned()
    }
}

impl Provider for OpenCodeProvider {
    fn id(&self) -> &'static str {
        "opencode"
    }

    fn badge(&self) -> &'static str {
        "OC"
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        self.db_candidates
            .iter()
            .filter_map(|p| p.parent().map(Path::to_path_buf))
            .collect()
    }

    fn matches_process(&self, proc: &ProcessInfo) -> bool {
        let comm = proc.comm.to_ascii_lowercase();
        let exe = normalize_slashes(&proc.exe).to_ascii_lowercase();
        let cmd = normalize_slashes(&proc.cmdline).to_ascii_lowercase();
        comm == "opencode"
            || comm == "opencode.exe"
            || exe.ends_with("/opencode")
            || exe.ends_with("/opencode.exe")
            || cmd.contains("/opencode ")
            || cmd.starts_with("opencode ")
    }

    fn collect(&mut self, ctx: &ProviderContext<'_>) -> ProviderOutput {
        let db_path_opt = self.resolve_db_path();
        let mut output = ProviderOutput {
            data_path: db_path_opt
                .as_deref()
                .map(|p| abbreviate_home(&p.to_string_lossy()))
                .unwrap_or_else(|| "~/.local/share/opencode/opencode.db".to_string()),
            ..Default::default()
        };

        // MANDATORY LIVE-PID GATE (Section 11 Amendment #3):
        // Never open `opencode.db` when zero live `opencode` processes exist!
        let live_procs: Vec<&ProcessInfo> = ctx
            .procs
            .all()
            .filter(|p| self.matches_process(p))
            .collect();
        if live_procs.is_empty() {
            return output;
        }

        let Some(db_path) = db_path_opt else {
            output.parse_errors.push(format!(
                "{} live opencode PID(s) found, but opencode.db was not found",
                live_procs.len()
            ));
            return output;
        };

        if let Some(parent) = db_path.parent() {
            output.active_watch_dirs.push(parent.to_path_buf());
        }

        let conn = match open_readonly_sqlite(&db_path) {
            Ok(c) => c,
            Err(e) if is_transient_sqlite_busy(&e) => {
                // Transient SQLITE_BUSY / SQLITE_LOCKED is NOT schema drift (Amendment #3)
                tracing::debug!(error = %e, "Transient SQLite busy on opencode.db");
                return output;
            }
            Err(e) => {
                output
                    .parse_errors
                    .push(format!("Failed to open {}: {e}", db_path.display()));
                return output;
            }
        };

        let schema = match detect_schema(&conn) {
            Ok(s) => s,
            Err(e) if is_transient_sqlite_busy(&e) => return output,
            Err(e) => {
                output
                    .parse_errors
                    .push(format!("Failed to inspect opencode.db schema: {e}"));
                return output;
            }
        };

        let res = match schema {
            OpenCodeSchema::V2 => collect_v2(&conn, &db_path, &live_procs, ctx.now_ms),
            OpenCodeSchema::V1 => collect_v1(&conn, &db_path, &live_procs, ctx.now_ms),
            OpenCodeSchema::Unknown => {
                output.parse_errors.push(format!(
                    "{} live opencode PID(s) found, but opencode.db has neither `session_v2` nor `session` tables",
                    live_procs.len()
                ));
                return output;
            }
        };

        match res {
            Ok(sessions) => output.sessions = sessions,
            Err(e) if is_transient_sqlite_busy(&e) => {
                tracing::debug!(error = %e, "Transient SQLite lock during opencode query");
            }
            Err(e) => {
                output
                    .parse_errors
                    .push(format!("opencode.db query error: {e}"));
            }
        }

        output
    }

    fn diagnose(&self, ctx: &ProviderContext<'_>) -> ProviderDiagnostic {
        let roots: Vec<(PathBuf, bool)> = self
            .db_candidates
            .iter()
            .map(|p| (p.clone(), p.exists()))
            .collect();
        let live_pids: Vec<u32> = ctx
            .procs
            .all()
            .filter(|p| self.matches_process(p))
            .map(|p| p.pid)
            .collect();
        let mut warnings = Vec::new();
        let schema_info = if let Some(db) = self.resolve_db_path() {
            match open_readonly_sqlite(&db).and_then(|c| detect_schema(&c)) {
                Ok(OpenCodeSchema::V2) => {
                    "SQLite OpenCode v2 (`session_v2` + `session_message`)".to_string()
                }
                Ok(OpenCodeSchema::V1) => "SQLite OpenCode v1 (`session` + `message`)".to_string(),
                Ok(OpenCodeSchema::Unknown) => {
                    warnings.push(
                        "opencode.db exists but has neither `session_v2` nor `session` tables"
                            .to_string(),
                    );
                    "SQLite unknown schema".to_string()
                }
                Err(e) => {
                    warnings.push(format!("Could not read opencode.db: {e}"));
                    "SQLite unreadable".to_string()
                }
            }
        } else {
            "opencode.db not found".to_string()
        };

        ProviderDiagnostic {
            provider: "opencode".to_string(),
            badge: "OC".to_string(),
            roots,
            live_pids,
            schema_info,
            warnings,
        }
    }
}

pub(crate) fn open_readonly_sqlite(path: &Path) -> rusqlite::Result<Connection> {
    // Reject symlinks on the DB file itself before canonicalizing ancestor dirs (e.g. macOS /var -> /private/var).
    let meta = std::fs::symlink_metadata(path).map_err(|_| {
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
            Some(format!("cannot stat {}", path.display())),
        )
    })?;
    if !meta.file_type().is_file() {
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
            Some(format!(
                "refusing to open non-regular SQLite path {}",
                path.display()
            )),
        ));
    }
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let conn = Connection::open_with_flags(&canonical, flags)?;
    conn.busy_timeout(Duration::from_millis(250))?;
    let _ = conn.execute_batch("PRAGMA query_only = ON;");
    Ok(conn)
}

pub(crate) fn is_transient_sqlite_busy(err: &rusqlite::Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

fn detect_schema(conn: &Connection) -> rusqlite::Result<OpenCodeSchema> {
    let mut stmt = conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?;
    let tables: HashSet<String> = stmt
        .query_map([], |row| row.get::<_, String>(0))?
        .filter_map(Result::ok)
        .collect();
    if tables.contains("session_v2") {
        Ok(OpenCodeSchema::V2)
    } else if tables.contains("session") {
        Ok(OpenCodeSchema::V1)
    } else {
        Ok(OpenCodeSchema::Unknown)
    }
}

#[derive(Debug)]
struct ParentRow {
    id: String,
    title: String,
    directory: String,
    version: String,
    time_created: u64,
    time_updated: u64,
    project_name: String,
    tokens_in: u64,
    tokens_out: u64,
    tokens_cache_read: u64,
    tokens_cache_write: u64,
    model_raw: String,
}

fn collect_v2(
    conn: &Connection,
    db_path: &Path,
    live_procs: &[&ProcessInfo],
    now_ms: u64,
) -> rusqlite::Result<Vec<AgentSession>> {
    let has_project_table = table_exists(conn, "project")?;
    let sql = if has_project_table {
        "SELECT s.id, COALESCE(s.title,''), COALESCE(s.directory,''), COALESCE(s.version,''), \
         COALESCE(s.time_created,0), COALESCE(s.time_updated,0), COALESCE(p.name,''), \
         COALESCE(s.tokens_input,0), COALESCE(s.tokens_output,0), \
         COALESCE(s.tokens_cache_read,0), COALESCE(s.tokens_cache_write,0), COALESCE(s.model,'') \
         FROM session_v2 s LEFT JOIN project p ON s.project_id = p.id \
         WHERE s.parent_id IS NULL ORDER BY s.time_updated DESC LIMIT 64"
    } else {
        "SELECT id, COALESCE(title,''), COALESCE(directory,''), COALESCE(version,''), \
         COALESCE(time_created,0), COALESCE(time_updated,0), '', \
         COALESCE(tokens_input,0), COALESCE(tokens_output,0), \
         COALESCE(tokens_cache_read,0), COALESCE(tokens_cache_write,0), COALESCE(model,'') \
         FROM session_v2 WHERE parent_id IS NULL ORDER BY time_updated DESC LIMIT 64"
    };

    let mut stmt = conn.prepare(sql)?;
    let all_parents: Vec<ParentRow> = stmt
        .query_map([], |row| {
            Ok(ParentRow {
                id: row.get(0)?,
                title: row.get(1)?,
                directory: row.get(2)?,
                version: row.get(3)?,
                time_created: normalize_epoch_ms(row.get::<_, i64>(4)?),
                time_updated: normalize_epoch_ms(row.get::<_, i64>(5)?),
                project_name: row.get(6)?,
                tokens_in: row.get::<_, i64>(7)?.max(0) as u64,
                tokens_out: row.get::<_, i64>(8)?.max(0) as u64,
                tokens_cache_read: row.get::<_, i64>(9)?.max(0) as u64,
                tokens_cache_write: row.get::<_, i64>(10)?.max(0) as u64,
                model_raw: row.get(11)?,
            })
        })?
        .filter_map(Result::ok)
        .collect();

    let matched = match_sessions_to_live_pids(&all_parents, live_procs);
    if matched.is_empty() {
        return Ok(Vec::new());
    }

    let parent_ids: Vec<String> = matched.iter().map(|(r, _)| r.id.clone()).collect();
    let placeholders = build_placeholders(parent_ids.len());

    // Fetch child subagents via strictly parameterized IN (?, ...) (#184)
    let mut subagents_map: HashMap<String, Vec<SubagentInfo>> = HashMap::new();
    let sub_sql = format!(
        "SELECT id, parent_id, COALESCE(title,''), COALESCE(model,''), \
         COALESCE(tokens_input,0) + COALESCE(tokens_output,0) + COALESCE(tokens_cache_read,0) + COALESCE(tokens_cache_write,0), \
         COALESCE(time_created,0), COALESCE(time_updated,0) \
         FROM session_v2 WHERE parent_id IN ({placeholders})"
    );
    if let Ok(mut sub_stmt) = conn.prepare(&sub_sql) {
        let rows = sub_stmt.query_map(params_from_iter(parent_ids.iter()), |row| {
            let id: String = row.get(0)?;
            let parent_id: String = row.get(1)?;
            let title: String = row.get(2)?;
            let model_raw: String = row.get(3)?;
            let tokens = row.get::<_, i64>(4)?.max(0) as u64;
            let tc = normalize_epoch_ms(row.get::<_, i64>(5)?);
            let tu = normalize_epoch_ms(row.get::<_, i64>(6)?);
            Ok((id, parent_id, title, model_raw, tokens, tc, tu))
        })?;
        for r in rows.flatten() {
            let (model, _) = parse_opencode_model(&r.3);
            let recent = now_ms.saturating_sub(r.6) < 15_000;
            subagents_map.entry(r.1).or_default().push(SubagentInfo {
                id: r.0.clone(),
                name: if r.2.is_empty() {
                    r.0
                } else {
                    sanitize_terminal_text(&r.2)
                },
                model: if model.is_empty() { None } else { Some(model) },
                status: if recent {
                    SessionStatus::Executing
                } else {
                    SessionStatus::Done
                },
                tokens: r.4,
                cost: None,
                tool_calls: 0,
                duration_ms: if r.6 >= r.5 && r.5 > 0 {
                    Some(r.6 - r.5)
                } else {
                    None
                },
            });
        }
    }

    // Fetch session_message rows for turn_count, per-row pricing, context %, current_task, tool_peek
    let msg_stats = if table_exists(conn, "session_message")? {
        query_v2_messages(conn, &parent_ids)?
    } else {
        HashMap::new()
    };

    let config_root = db_path
        .parent()
        .map(|p| abbreviate_home(&p.to_string_lossy()))
        .unwrap_or_else(|| "~/.local/share/opencode".to_string());

    let mut sessions = Vec::with_capacity(matched.len());
    for (row, proc_info) in matched {
        let (parsed_model, parsed_provider) = parse_opencode_model(&row.model_raw);
        let ms = msg_stats.get(&row.id);

        let model = if !parsed_model.is_empty() {
            parsed_model
        } else {
            ms.and_then(|m| m.latest_model.clone())
                .unwrap_or_else(|| "opencode".to_string())
        };
        let model_provider = if !parsed_provider.is_empty() {
            parsed_provider
        } else {
            ms.and_then(|m| m.latest_provider.clone())
                .unwrap_or_default()
        };

        let context_window = context_window_for_model(&model);
        let context_used_tokens = ms.map(|m| m.latest_context_tokens).unwrap_or(0);
        let context_percent = if context_window > 0 {
            ((context_used_tokens as f64 / context_window as f64) * 100.0).min(100.0)
        } else {
            0.0
        };

        let usage = if let Some(m) = ms
            && m.usage.total() > 0
        {
            m.usage.clone()
        } else {
            TokenUsage {
                input_tokens: row.tokens_in,
                output_tokens: row.tokens_out,
                cache_read_tokens: row.tokens_cache_read,
                cache_write_tokens: row.tokens_cache_write,
                reasoning_tokens: 0,
                subagent_tokens_included: false,
            }
        };

        let cost = if let Some(m) = ms
            && m.cost.pricing_matched
        {
            m.cost.clone()
        } else {
            price_call(&CallUsage {
                model: model.clone(),
                model_provider: model_provider.clone(),
                uncached_input_tokens: usage.input_tokens,
                output_tokens: usage.output_tokens,
                cache_read_tokens: usage.cache_read_tokens,
                cache_write_tokens: usage.cache_write_tokens,
                reasoning_tokens: usage.reasoning_tokens,
            })
        };

        let subagents = subagents_map.remove(&row.id).unwrap_or_default();
        let any_sub_active = subagents.iter().any(|s| s.status.is_active());
        let recently_active = now_ms.saturating_sub(row.time_updated) < 10_000;
        let status = if any_sub_active || ms.is_some_and(|m| m.has_running_tool) || recently_active
        {
            SessionStatus::Executing
        } else {
            SessionStatus::Waiting
        };

        let project_name = if !row.project_name.is_empty() {
            sanitize_terminal_text(&row.project_name)
        } else {
            project_name_from_cwd(&row.directory)
        };

        sessions.push(AgentSession {
            provider: "opencode".to_string(),
            badge: "OC".to_string(),
            launch_surface: LaunchSurface::Cli,
            pid: proc_info.pid,
            process_start_ms: proc_info.start_time_ms,
            session_id: row.id.clone(),
            cwd: row.directory.clone(),
            project_name,
            config_root: config_root.clone(),
            version: row.version.clone(),
            started_at_ms: if row.time_created > 0 {
                row.time_created
            } else {
                proc_info.start_time_ms
            },
            last_activity_ms: if row.time_updated > 0 {
                row.time_updated
            } else {
                now_ms
            },
            status,
            model,
            model_provider,
            effort: String::new(),
            custom_title: None,
            summary: sanitize_terminal_text(&row.title),
            recap: None,
            current_task: ms.and_then(|m| m.current_task.clone()),
            context_used_tokens,
            context_window,
            context_percent,
            compaction_count: 0,
            turn_count: ms.map(|m| m.turn_count).unwrap_or(0),
            usage,
            cost,
            memory: MemoryStats::default(),
            owns_process_tree: true,
            git_branch: None,
            git_dirty: false,
            git_added: 0,
            git_modified: 0,
            tmux: None,
            subagents,
            children: Vec::new(),
            tool_peek: ms.map(|m| m.tool_peek.clone()).unwrap_or_default(),
            pending_approval: None,
            chat_tail: Vec::new(),
            file_accesses: Vec::new(),
            token_history: Vec::new(),
            context_history: Vec::new(),
        });
    }

    Ok(sessions)
}

#[derive(Debug, Default)]
struct OpenCodeMsgStats {
    turn_count: u32,
    latest_context_tokens: u64,
    latest_model: Option<String>,
    latest_provider: Option<String>,
    current_task: Option<String>,
    has_running_tool: bool,
    usage: TokenUsage,
    cost: CostBreakdown,
    tool_peek: Vec<ToolPeekEntry>,
}

fn query_v2_messages(
    conn: &Connection,
    parent_ids: &[String],
) -> rusqlite::Result<HashMap<String, OpenCodeMsgStats>> {
    let mut map: HashMap<String, OpenCodeMsgStats> = HashMap::new();
    let placeholders = build_placeholders(parent_ids.len());

    // Inspect available columns on `session_message` for graceful schema tolerance
    let cols = table_columns(conn, "session_message")?;
    let has_data = cols.contains("data");
    let has_type = cols.contains("type");
    let has_tokens = cols.contains("tokens_input");
    let has_model = cols.contains("model");
    let has_time = cols.contains("time_created");

    let sql = format!(
        "SELECT session_id, {}, {}, {}, {}, {}, {}, {} FROM session_message \
         WHERE session_id IN ({placeholders}) ORDER BY {} ASC",
        if has_type { "COALESCE(type,'')" } else { "''" },
        if has_data { "COALESCE(data,'')" } else { "''" },
        if has_tokens {
            "COALESCE(tokens_input,0)"
        } else {
            "0"
        },
        if cols.contains("tokens_output") {
            "COALESCE(tokens_output,0)"
        } else {
            "0"
        },
        if cols.contains("tokens_cache_read") {
            "COALESCE(tokens_cache_read,0)"
        } else {
            "0"
        },
        if cols.contains("tokens_cache_write") {
            "COALESCE(tokens_cache_write,0)"
        } else {
            "0"
        },
        if has_model {
            "COALESCE(model,'')"
        } else {
            "''"
        },
        if has_time { "time_created" } else { "rowid" }
    );

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(parent_ids.iter()), |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, i64>(3)?.max(0) as u64,
            row.get::<_, i64>(4)?.max(0) as u64,
            row.get::<_, i64>(5)?.max(0) as u64,
            row.get::<_, i64>(6)?.max(0) as u64,
            row.get::<_, String>(7)?,
        ))
    })?;

    for row in rows.flatten() {
        let (sid, mtype, data_raw, mut t_in, mut t_out, mut t_cr, mut t_cw, model_col) = row;
        let entry = map.entry(sid).or_default();
        let data_json = serde_json::from_str::<Value>(&data_raw).ok();

        let role = if !mtype.is_empty() {
            mtype.as_str()
        } else {
            data_json
                .as_ref()
                .and_then(|v| v.get("role"))
                .and_then(Value::as_str)
                .unwrap_or("")
        };

        let (mut model, mut provider) = parse_opencode_model(&model_col);
        if let Some(v) = &data_json {
            if model.is_empty()
                && let Some(m) = v
                    .get("modelID")
                    .or_else(|| v.get("model"))
                    .and_then(Value::as_str)
            {
                let (pm, pp) = parse_opencode_model(m);
                model = pm;
                if provider.is_empty() {
                    provider = pp;
                }
            }
            if provider.is_empty()
                && let Some(p) = v.get("providerID").and_then(Value::as_str)
            {
                provider = p.to_string();
            }
            if t_in == 0
                && t_out == 0
                && t_cr == 0
                && t_cw == 0
                && let Some(tok) = v.get("tokens")
            {
                t_in = tok.get("input").and_then(Value::as_u64).unwrap_or(0);
                t_out = tok.get("output").and_then(Value::as_u64).unwrap_or(0);
                t_cr = tok
                    .get("cache")
                    .and_then(|c| c.get("read"))
                    .or_else(|| tok.get("cache_read"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                t_cw = tok
                    .get("cache")
                    .and_then(|c| c.get("write"))
                    .or_else(|| tok.get("cache_write"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
            }
            // Extract tool calls from `data` JSON if present
            if let Some(parts) = v.get("parts").and_then(Value::as_array) {
                for p in parts {
                    if p.get("type").and_then(Value::as_str) == Some("tool") {
                        let tname = p
                            .get("tool")
                            .or_else(|| p.get("name"))
                            .and_then(Value::as_str)
                            .unwrap_or("tool")
                            .to_string();
                        let state_str = p
                            .get("state")
                            .and_then(|s| s.get("status").or(Some(s)))
                            .and_then(Value::as_str)
                            .unwrap_or("completed");
                        let running = state_str == "running" || state_str == "pending";
                        let preview = p
                            .get("state")
                            .and_then(|s| s.get("title").or_else(|| s.get("input")))
                            .map(|x| {
                                x.as_str()
                                    .map(ToOwned::to_owned)
                                    .unwrap_or_else(|| x.to_string())
                            })
                            .unwrap_or_default();
                        let clean_preview = truncate_chars(&sanitize_terminal_text(&preview), 240);
                        if running {
                            entry.has_running_tool = true;
                            entry.current_task = Some(format!("{tname}: {clean_preview}"));
                        }
                        if entry.tool_peek.len() >= 16 {
                            entry.tool_peek.remove(0);
                        }
                        entry.tool_peek.push(ToolPeekEntry {
                            tool_call_id: p
                                .get("callID")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            name: tname,
                            arg_preview: clean_preview,
                            state: if running {
                                ToolPeekState::Running
                            } else if state_str == "error" {
                                ToolPeekState::Failed
                            } else {
                                ToolPeekState::Succeeded
                            },
                            started_at_ms: 0,
                            duration_ms: None,
                        });
                    }
                }
            }
            if entry.current_task.is_none()
                && let Some(summary) = v.get("summary").and_then(Value::as_str)
            {
                let clean = sanitize_terminal_text(summary);
                if !clean.is_empty() {
                    entry.current_task = Some(truncate_chars(&clean, 160));
                }
            }
        }

        if role == "assistant" {
            entry.turn_count = entry.turn_count.saturating_add(1);
            if !model.is_empty() {
                entry.latest_model = Some(model.clone());
            }
            if !provider.is_empty() {
                entry.latest_provider = Some(provider.clone());
            }
            let call = CallUsage {
                model: if !model.is_empty() {
                    model
                } else {
                    entry.latest_model.clone().unwrap_or_default()
                },
                model_provider: if !provider.is_empty() {
                    provider
                } else {
                    entry.latest_provider.clone().unwrap_or_default()
                },
                uncached_input_tokens: t_in,
                output_tokens: t_out,
                cache_read_tokens: t_cr,
                cache_write_tokens: t_cw,
                reasoning_tokens: 0,
            };
            if !call.is_empty() {
                entry.usage.add_call(&call);
                entry.cost.add_assign(&price_call(&call));
                entry.latest_context_tokens = call.total_input_tokens();
            }
        }
    }

    Ok(map)
}

fn collect_v1(
    conn: &Connection,
    db_path: &Path,
    live_procs: &[&ProcessInfo],
    now_ms: u64,
) -> rusqlite::Result<Vec<AgentSession>> {
    let cols = table_columns(conn, "session")?;
    let parent_filter = if cols.contains("parent_id") {
        "WHERE parent_id IS NULL"
    } else {
        ""
    };
    let sql = format!(
        "SELECT id, COALESCE(title,''), COALESCE(directory,''), COALESCE(version,''), \
         COALESCE(time_created,0), COALESCE(time_updated,0) \
         FROM session {parent_filter} ORDER BY time_updated DESC LIMIT 64"
    );
    let mut stmt = conn.prepare(&sql)?;
    let parents: Vec<ParentRow> = stmt
        .query_map([], |row| {
            Ok(ParentRow {
                id: row.get(0)?,
                title: row.get(1)?,
                directory: row.get(2)?,
                version: row.get(3)?,
                time_created: normalize_epoch_ms(row.get::<_, i64>(4)?),
                time_updated: normalize_epoch_ms(row.get::<_, i64>(5)?),
                project_name: String::new(),
                tokens_in: 0,
                tokens_out: 0,
                tokens_cache_read: 0,
                tokens_cache_write: 0,
                model_raw: String::new(),
            })
        })?
        .filter_map(Result::ok)
        .collect();

    let matched = match_sessions_to_live_pids(&parents, live_procs);
    if matched.is_empty() {
        return Ok(Vec::new());
    }

    let parent_ids: Vec<String> = matched.iter().map(|(r, _)| r.id.clone()).collect();
    let placeholders = build_placeholders(parent_ids.len());

    // Query v1 `message` table via json_extract
    let mut msg_map: HashMap<String, OpenCodeMsgStats> = HashMap::new();
    if table_exists(conn, "message")? {
        let msg_sql = format!(
            "SELECT session_id, COALESCE(data,'') FROM message \
             WHERE session_id IN ({placeholders}) ORDER BY rowid ASC"
        );
        if let Ok(mut mstmt) = conn.prepare(&msg_sql) {
            let rows = mstmt.query_map(params_from_iter(parent_ids.iter()), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for (sid, raw) in rows.flatten() {
                let Ok(v) = serde_json::from_str::<Value>(&raw) else {
                    continue;
                };
                let entry = msg_map.entry(sid).or_default();
                if v.get("role").and_then(Value::as_str) == Some("assistant") {
                    entry.turn_count = entry.turn_count.saturating_add(1);
                    let model = v
                        .get("modelID")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let provider = v
                        .get("providerID")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if !model.is_empty() {
                        entry.latest_model = Some(model.clone());
                    }
                    if !provider.is_empty() {
                        entry.latest_provider = Some(provider.clone());
                    }
                    if let Some(tok) = v.get("tokens") {
                        let call = CallUsage {
                            model,
                            model_provider: provider,
                            uncached_input_tokens: tok
                                .get("input")
                                .and_then(Value::as_u64)
                                .unwrap_or(0),
                            output_tokens: tok.get("output").and_then(Value::as_u64).unwrap_or(0),
                            cache_read_tokens: tok
                                .get("cache")
                                .and_then(|c| c.get("read"))
                                .and_then(Value::as_u64)
                                .unwrap_or(0),
                            cache_write_tokens: tok
                                .get("cache")
                                .and_then(|c| c.get("write"))
                                .and_then(Value::as_u64)
                                .unwrap_or(0),
                            reasoning_tokens: 0,
                        };
                        if !call.is_empty() {
                            entry.usage.add_call(&call);
                            entry.cost.add_assign(&price_call(&call));
                            entry.latest_context_tokens = call.total_input_tokens();
                        }
                    }
                }
            }
        }
    }

    let config_root = db_path
        .parent()
        .map(|p| abbreviate_home(&p.to_string_lossy()))
        .unwrap_or_else(|| "~/.local/share/opencode".to_string());

    let mut sessions = Vec::with_capacity(matched.len());
    for (row, proc_info) in matched {
        let ms = msg_map.get(&row.id);
        let model = ms
            .and_then(|m| m.latest_model.clone())
            .unwrap_or_else(|| "opencode".to_string());
        let model_provider = ms
            .and_then(|m| m.latest_provider.clone())
            .unwrap_or_default();
        let context_window = context_window_for_model(&model);
        let context_used_tokens = ms.map(|m| m.latest_context_tokens).unwrap_or(0);
        let context_percent = if context_window > 0 {
            ((context_used_tokens as f64 / context_window as f64) * 100.0).min(100.0)
        } else {
            0.0
        };

        let recently_active = now_ms.saturating_sub(row.time_updated) < 10_000;
        sessions.push(AgentSession {
            provider: "opencode".to_string(),
            badge: "OC".to_string(),
            launch_surface: LaunchSurface::Cli,
            pid: proc_info.pid,
            process_start_ms: proc_info.start_time_ms,
            session_id: row.id.clone(),
            project_name: project_name_from_cwd(&row.directory),
            cwd: row.directory.clone(),
            config_root: config_root.clone(),
            version: row.version.clone(),
            started_at_ms: if row.time_created > 0 {
                row.time_created
            } else {
                proc_info.start_time_ms
            },
            last_activity_ms: if row.time_updated > 0 {
                row.time_updated
            } else {
                now_ms
            },
            status: if recently_active {
                SessionStatus::Executing
            } else {
                SessionStatus::Waiting
            },
            model,
            model_provider,
            effort: String::new(),
            custom_title: None,
            summary: sanitize_terminal_text(&row.title),
            recap: None,
            current_task: None,
            context_used_tokens,
            context_window,
            context_percent,
            compaction_count: 0,
            turn_count: ms.map(|m| m.turn_count).unwrap_or(0),
            usage: ms.map(|m| m.usage.clone()).unwrap_or_default(),
            cost: ms.map(|m| m.cost.clone()).unwrap_or_default(),
            memory: MemoryStats::default(),
            owns_process_tree: true,
            git_branch: None,
            git_dirty: false,
            git_added: 0,
            git_modified: 0,
            tmux: None,
            subagents: Vec::new(),
            children: Vec::new(),
            tool_peek: Vec::new(),
            pending_approval: None,
            chat_tail: Vec::new(),
            file_accesses: Vec::new(),
            token_history: Vec::new(),
            context_history: Vec::new(),
        });
    }
    Ok(sessions)
}

fn match_sessions_to_live_pids<'a, 'b>(
    parents: &'a [ParentRow],
    live_procs: &[&'b ProcessInfo],
) -> Vec<(&'a ParentRow, &'b ProcessInfo)> {
    let mut matched = Vec::new();
    let mut used_sessions = HashSet::new();

    for &proc_info in live_procs {
        let p_cwd = normalize_slashes(&proc_info.cwd);
        // Exact CWD match first, then nearest ancestor match, then most recent unmatched session.
        let best = parents
            .iter()
            .find(|r| {
                !used_sessions.contains(&r.id)
                    && !p_cwd.is_empty()
                    && normalize_slashes(&r.directory) == p_cwd
            })
            .or_else(|| {
                parents.iter().find(|r| {
                    let r_dir = normalize_slashes(&r.directory);
                    !used_sessions.contains(&r.id)
                        && !p_cwd.is_empty()
                        && !r_dir.is_empty()
                        && (p_cwd.starts_with(&r_dir) || r_dir.starts_with(&p_cwd))
                })
            })
            .or_else(|| parents.iter().find(|r| !used_sessions.contains(&r.id)));

        if let Some(row) = best {
            used_sessions.insert(row.id.clone());
            matched.push((row, proc_info));
        }
    }

    matched
}

pub fn parse_opencode_model(raw: &str) -> (String, String) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (String::new(), String::new());
    }
    if trimmed.starts_with('{')
        && let Ok(v) = serde_json::from_str::<Value>(trimmed)
    {
        let id = v
            .get("id")
            .or_else(|| v.get("modelID"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let prov = v
            .get("providerID")
            .or_else(|| v.get("provider"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        return (id, prov);
    }
    if let Some((p, m)) = trimmed.split_once('/') {
        (m.to_string(), p.to_string())
    } else {
        (trimmed.to_string(), String::new())
    }
}

fn table_exists(conn: &Connection, table: &str) -> rusqlite::Result<bool> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [table],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

fn table_columns(conn: &Connection, table: &str) -> rusqlite::Result<HashSet<String>> {
    let sql = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&sql)?;
    let cols = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .filter_map(Result::ok)
        .collect();
    Ok(cols)
}

fn build_placeholders(n: usize) -> String {
    vec!["?"; n].join(", ")
}

fn normalize_epoch_ms(v: i64) -> u64 {
    if v <= 0 {
        0
    } else if v > 10_000_000_000 {
        v as u64
    } else {
        (v as u64).saturating_mul(1000)
    }
}
