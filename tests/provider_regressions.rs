use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use rusqlite::Connection;
use serde_json::json;
use swarmtop::model::{LaunchSurface, SessionStatus};
use swarmtop::provider::claude::{ClaudeProvider, classify_claude_launch_surface};
use swarmtop::provider::codex::CodexProvider;
use swarmtop::provider::copilot::CopilotProvider;
use swarmtop::provider::opencode::OpenCodeProvider;
use swarmtop::provider::{Provider, ProviderContext};
use swarmtop::sys::{ProcessInfo, ProcessTable};
use tempfile::TempDir;

fn make_proc(pid: u32, ppid: u32, comm: &str, exe: &str, cmdline: &str, cwd: &str) -> ProcessInfo {
    ProcessInfo {
        pid,
        ppid,
        uid: None,
        start_time_ms: 1_700_000_000_000,
        comm: comm.to_string(),
        exe: exe.to_string(),
        cmdline: cmdline.to_string(),
        cwd: cwd.to_string(),
        rss_bytes: 128 * 1024 * 1024,
        tty: None,
    }
}

#[test]
fn claude_launch_surface_classification_175() {
    let app_mac = make_proc(
        10,
        1,
        "claude",
        "/Users/dev/Library/Application Support/Claude/claude-code/2.1.48/claude",
        "claude",
        "/tmp",
    );
    let app_win = make_proc(
        11,
        1,
        "claude.exe",
        r"C:\Users\dev\AppData\Roaming\Claude\claude-code\2.1.48\claude.exe",
        "claude.exe",
        r"C:\repo",
    );
    let ide = make_proc(
        12,
        1,
        "claude",
        "/Users/dev/.vscode/extensions/anthropic.claude-code-2.1.0/resources/claude",
        "claude --ide",
        "/repo",
    );
    let cli = make_proc(13, 1, "claude", "/usr/local/bin/claude", "claude", "/repo");

    assert_eq!(classify_claude_launch_surface(&app_mac), LaunchSurface::App);
    assert_eq!(classify_claude_launch_surface(&app_win), LaunchSurface::App);
    assert_eq!(classify_claude_launch_surface(&ide), LaunchSurface::Ide);
    assert_eq!(classify_claude_launch_surface(&cli), LaunchSurface::Cli);
}

#[test]
fn claude_regressions_157_178_180_191_194_and_message_id_dedup() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join(".claude");
    let cwd = "/Users/dev/src/alpha";
    let session_id = "sess-claude-01";
    let encoded_dir = "-Users-dev-src-alpha";

    fs::create_dir_all(root.join("sessions")).unwrap();
    let proj_dir = root.join("projects").join(encoded_dir);
    fs::create_dir_all(&proj_dir).unwrap();

    // Live session registration
    fs::write(
        root.join("sessions/5001.json"),
        format!(
            r#"{{"pid":5001,"sessionId":"{session_id}","cwd":"{cwd}","startedAt":1765000000000}}"#
        ),
    )
    .unwrap();

    // Long prompt (> 80 chars, #191), duplicate streaming message.id usage lines (Amendment #3),
    // /rename custom-title (#178, last wins), away_summary + ai-title (#194), and long tool preview (#191)
    let long_prompt = "Investigate incremental tailer inode rotation edge case when transcript files are truncated mid-write across rapid concurrent tool executions without clipping at 50 chars";
    let long_cmd = "cargo test --workspace --all-targets -- --nocapture --test-threads=1 verify_long_command_argument_is_never_clipped_at_40_characters";

    let transcript = proj_dir.join(format!("{session_id}.jsonl"));
    let lines = [
        format!(
            r#"{{"type":"user","timestamp":"2026-12-13T00:00:01Z","sessionId":"{session_id}","cwd":"{cwd}","version":"2.1.48","message":{{"role":"user","content":"{long_prompt}"}}}}"#
        ),
        // Streaming duplicate message.id "msg_001": first partial chunk, then final chunk!
        format!(
            r#"{{"type":"assistant","timestamp":"2026-12-13T00:00:02Z","message":{{"id":"msg_001","model":"claude-sonnet-4-5","usage":{{"input_tokens":1000,"output_tokens":50,"cache_read_input_tokens":4000,"cache_creation_input_tokens":500}},"content":[{{"type":"tool_use","id":"tu_1","name":"Bash","input":{{"command":"{long_cmd}"}}}}]}}}}"#
        ),
        format!(
            r#"{{"type":"assistant","timestamp":"2026-12-13T00:00:03Z","message":{{"id":"msg_001","model":"claude-sonnet-4-5","usage":{{"input_tokens":1000,"output_tokens":200,"cache_read_input_tokens":4000,"cache_creation_input_tokens":500}},"content":[{{"type":"tool_use","id":"tu_1","name":"Bash","input":{{"command":"{long_cmd}"}}}}]}}}}"#
        ),
        r#"{"type":"user","timestamp":"2026-12-13T00:00:04Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_1","content":"ok"}]}}"#.to_string(),
        r#"{"type":"assistant","timestamp":"2026-12-13T00:00:05Z","message":{"id":"msg_002","model":"claude-sonnet-4-5","usage":{"input_tokens":500,"output_tokens":100,"cache_read_input_tokens":5000,"cache_creation_input_tokens":0},"content":[{"type":"text","text":"Launched async workflow subagent."}]}}"#.to_string(),
        r#"{"type":"ai-title","timestamp":"2026-12-13T00:00:06Z","title":"AI Fallback Title"}"#.to_string(),
        r#"{"type":"system","subtype":"away_summary","timestamp":"2026-12-13T00:00:07Z","content":"You were working on hardening the incremental JSONL tailer. All unit checks are queued next."}"#.to_string(),
        r#"{"type":"custom-title","timestamp":"2026-12-13T00:00:08Z","customTitle":"First Rename"}"#.to_string(),
        r#"{"type":"custom-title","timestamp":"2026-12-13T00:00:09Z","customTitle":"Final User Rename"}"#.to_string(),
    ];
    fs::write(&transcript, lines.join("\n") + "\n").unwrap();

    // Nested workflow subagent (#180) still working (#157)
    let sub_dir = proj_dir.join(session_id).join("subagents/workflows/wf-99");
    fs::create_dir_all(&sub_dir).unwrap();
    let sub_file = sub_dir.join("agent-sub1.jsonl");
    let sub_lines = [
        r#"{"type":"user","timestamp":"2026-12-13T00:00:05Z","agentId":"sub1","agentName":"workflow-checker","message":{"role":"user","content":"run checks"}}"#,
        r#"{"type":"assistant","timestamp":"2026-12-13T00:00:06Z","agentId":"sub1","message":{"id":"smsg_1","model":"claude-haiku-4-5","usage":{"input_tokens":2000,"output_tokens":300,"cache_read_input_tokens":1000,"cache_creation_input_tokens":0},"content":[{"type":"tool_use","id":"stu_1","name":"Bash","input":{"command":"cargo check"}}]}}"#,
    ];
    fs::write(&sub_file, sub_lines.join("\n") + "\n").unwrap();

    let procs = ProcessTable::from_processes(vec![make_proc(
        5001,
        1,
        "claude",
        "/usr/local/bin/claude",
        "claude",
        cwd,
    )]);
    let ctx = ProviderContext {
        procs: &procs,
        now_ms: 1_765_584_020_000,
        hide_mcp_in_sessions: true,
    };

    let mut provider = ClaudeProvider::with_roots(vec![root]);
    let out = provider.collect(&ctx);
    assert_eq!(out.sessions.len(), 1);
    let s = &out.sessions[0];

    // #157: Parent emitted text-only turn, but async subagent has unclosed tool -> parent MUST stay Executing!
    assert_eq!(s.status, SessionStatus::Executing);

    // #178: Latest custom-title wins
    assert_eq!(s.custom_title.as_deref(), Some("Final User Rename"));

    // #194: away_summary reduced to goal headline + full recap preserved
    assert!(s.summary.contains("hardening the incremental JSONL tailer"));
    assert!(
        s.recap
            .as_deref()
            .is_some_and(|r| r.contains("All unit checks are queued next"))
    );

    // #191: Long tool arg preview NOT clipped to 40 chars
    assert!(s.tool_peek[0].arg_preview.len() > 80);

    // Message-ID dedup + #180 subagent token rollup:
    // Parent deduped: msg_001 (in=1000, out=200, cr=4000, cw=500) + msg_002 (in=500, out=100, cr=5000, cw=0)
    // Subagent: smsg_1 (in=2000, out=300, cr=1000, cw=0)
    // Rolled up: in=3500, out=600, cr=10000, cw=500
    assert!(s.usage.subagent_tokens_included);
    assert_eq!(s.usage.input_tokens, 3500);
    assert_eq!(s.usage.output_tokens, 600);
    assert_eq!(s.usage.cache_read_tokens, 10_000);
    assert_eq!(s.usage.cache_write_tokens, 500);
    // Parent own context_used_tokens = msg_002 total input (500 + 5000 = 5500), unaffected by subagent!
    assert_eq!(s.context_used_tokens, 5500);
    assert_eq!(s.turn_count, 1);

    // #180: If finished subagent file disappears on next tick, retained tokens MUST NOT drop!
    fs::remove_file(&sub_file).unwrap();
    let out2 = provider.collect(&ctx);
    let s2 = &out2.sessions[0];
    assert_eq!(s2.usage.input_tokens, 3500);
    assert_eq!(s2.usage.output_tokens, 600);
    assert_eq!(s2.subagents.len(), 1);
    assert_eq!(s2.subagents[0].status, SessionStatus::Done);
    // Now that subagent finished and parent has no open tools -> parent returns to Waiting
    assert_eq!(s2.status, SessionStatus::Waiting);
}

#[test]
fn claude_approval_heuristics_amendment_6() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join(".claude");
    let cwd = "/repo/app";
    fs::create_dir_all(root.join("sessions")).unwrap();
    let proj_dir = root.join("projects/-repo-app");
    fs::create_dir_all(&proj_dir).unwrap();

    // Session A: AskUserQuestion -> immediate WaitingForApproval
    fs::write(
        root.join("sessions/6001.json"),
        r#"{"pid":6001,"sessionId":"s-ask","cwd":"/repo/app"}"#,
    )
    .unwrap();
    fs::write(
        proj_dir.join("s-ask.jsonl"),
        r#"{"type":"assistant","timestamp":"2026-12-13T00:00:10Z","message":{"id":"m1","model":"claude-sonnet-4-5","content":[{"type":"tool_use","id":"t1","name":"AskUserQuestion","input":{"question":"Deploy to prod?"}}]}}"#.to_string() + "\n",
    )
    .unwrap();

    // Session B: Read unclosed > 5s -> NEVER WaitingForApproval (stays Executing)
    fs::write(
        root.join("sessions/6002.json"),
        r#"{"pid":6002,"sessionId":"s-read","cwd":"/repo/app"}"#,
    )
    .unwrap();
    fs::write(
        proj_dir.join("s-read.jsonl"),
        r#"{"type":"assistant","timestamp":"2026-12-13T00:00:01Z","message":{"id":"m2","model":"claude-sonnet-4-5","content":[{"type":"tool_use","id":"t2","name":"Read","input":{"file_path":"src/main.rs"}}]}}"#.to_string() + "\n",
    )
    .unwrap();

    let procs = ProcessTable::from_processes(vec![
        make_proc(6001, 1, "claude", "/usr/bin/claude", "claude", cwd),
        make_proc(6002, 1, "claude", "/usr/bin/claude", "claude", cwd),
    ]);
    let now_ms = swarmtop::sys::sanitize::parse_timestamp_ms("2026-12-13T00:00:11Z").unwrap();
    let ctx = ProviderContext {
        procs: &procs,
        now_ms,
        hide_mcp_in_sessions: true,
    };

    let mut provider = ClaudeProvider::with_roots(vec![root]);
    let out = provider.collect(&ctx);
    let ask = out
        .sessions
        .iter()
        .find(|s| s.session_id == "s-ask")
        .unwrap();
    let read = out
        .sessions
        .iter()
        .find(|s| s.session_id == "s-read")
        .unwrap();

    assert_eq!(ask.status, SessionStatus::WaitingForApproval);
    assert!(ask.pending_approval.is_some());
    assert_eq!(read.status, SessionStatus::Executing);
    assert!(read.pending_approval.is_none());
}

#[test]
fn codex_app_server_179_185_custom_tool_call_item_completed_and_rate_limits() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join(".codex");
    let day_dir = root.join("sessions/2026/12/13");
    fs::create_dir_all(&day_dir).unwrap();

    let r1 = day_dir.join("rollout-desktop.jsonl");
    let r2 = day_dir.join("rollout-future.jsonl");

    let r1_lines = [
        r#"{"type":"session_meta","timestamp":"2026-12-13T00:00:01Z","payload":{"id":"cx-1","cwd":"/repo/one","cli_version":"0.149.1","originator":"codex_work_desktop","thread_name":"Desktop Thread Rename","git":{"branch":"feat/cx"}}}"#,
        r#"{"type":"turn_context","timestamp":"2026-12-13T00:00:02Z","payload":{"model":"gpt-5.3-codex","effort":"high"}}"#,
        r#"{"type":"response_item","timestamp":"2026-12-13T00:00:03Z","payload":{"type":"custom_tool_call","call_id":"ct_1","name":"apply_patch","input":"*** Update File: src/app.rs\n@@ -1 +1 @@\n"}}"#,
        r#"{"type":"response_item","timestamp":"2026-12-13T00:00:04Z","payload":{"type":"custom_tool_call_output","call_id":"ct_1","output":"ok"}}"#,
        r#"{"type":"event_msg","timestamp":"2026-12-13T00:00:05Z","payload":{"type":"item_completed","item":{"id":"ic_1","type":"file_change","changes":[{"path":"src/lib.rs","kind":"edit"}]}}}"#,
        // Account-level limit_id="codex" with 30-day window (43200m) -> MUST be kept!
        r#"{"type":"event_msg","timestamp":"2026-12-13T00:00:06Z","payload":{"type":"token_count","info":{"model_context_window":400000,"last_token_usage":{"input_tokens":20000,"cached_input_tokens":15000,"output_tokens":1200,"reasoning_output_tokens":400},"total_token_usage":{"input_tokens":20000,"cached_input_tokens":15000,"output_tokens":1200,"reasoning_output_tokens":400}},"rate_limits":{"limit_id":"codex","primary":{"used_percent":22.0,"window_minutes":300},"secondary":{"used_percent":14.0,"window_minutes":43200}}}}"#,
        // Model-specific bucket -> MUST be ignored!
        r#"{"type":"event_msg","timestamp":"2026-12-13T00:00:07Z","payload":{"type":"token_count","rate_limits":{"limit_id":"codex_bengalfox","primary":{"used_percent":99.0,"window_minutes":300}}}}"#,
    ];
    fs::write(&r1, r1_lines.join("\n") + "\n").unwrap();

    // Arbitrary future originator held open by same app-server -> MUST be live (#185) and owns_process_tree=false!
    let r2_lines = [
        r#"{"type":"session_meta","timestamp":"2026-12-13T00:00:01Z","payload":{"id":"cx-2","cwd":"/repo/two","cli_version":"0.149.1","originator":"codex_future_host_v9"}}"#,
        r#"{"type":"event_msg","timestamp":"2026-12-13T00:00:02Z","payload":{"type":"user_message","message":"Run tests"}}"#,
    ];
    fs::write(&r2, r2_lines.join("\n") + "\n").unwrap();

    // Two app-server PIDs (7010 & 7020) both holding r1 -> dedup MUST pick lowest PID (7010)!
    let mut procs = ProcessTable::from_processes(vec![
        make_proc(
            7010,
            1,
            "codex",
            "/Applications/Codex.app/codex",
            "codex app-server",
            "/repo/one",
        ),
        make_proc(
            7020,
            1,
            "codex",
            "/Applications/Codex.app/codex",
            "codex app-server",
            "/repo/one",
        ),
        make_proc(
            7030,
            1,
            "codex",
            "/usr/bin/codex",
            "codex mcp-server",
            "/repo/one",
        ),
    ]);
    let mut open_map: HashMap<u32, Vec<PathBuf>> = HashMap::new();
    open_map.insert(7010, vec![r1.clone(), r2.clone()]);
    open_map.insert(7020, vec![r1.clone()]);
    procs.set_open_files(open_map);

    let ctx = ProviderContext {
        procs: &procs,
        now_ms: 1_765_584_020_000,
        hide_mcp_in_sessions: true,
    };

    let mut provider = CodexProvider::with_root(root);
    let out = provider.collect(&ctx);

    // 2 live threads (mcp-server excluded), both owned by lowest PID 7010
    assert_eq!(out.sessions.len(), 2);
    assert!(out.sessions.iter().all(|s| s.pid == 7010));

    // Exactly ONE session anchored to shared app-server PID owns the process tree (#189/#193)
    let owners: usize = out.sessions.iter().filter(|s| s.owns_process_tree).count();
    assert_eq!(owners, 1);

    let s1 = out
        .sessions
        .iter()
        .find(|s| s.session_id == "cx-1")
        .unwrap();
    assert_eq!(s1.launch_surface, LaunchSurface::App);
    assert_eq!(s1.custom_title.as_deref(), Some("Desktop Thread Rename"));
    assert_eq!(s1.usage.input_tokens, 5_000); // 20000 - 15000 cached
    assert_eq!(s1.usage.cache_read_tokens, 15_000);
    assert_eq!(s1.context_used_tokens, 20_000);
    assert!(s1.file_accesses.iter().any(|f| f.path == "src/app.rs"));
    assert!(s1.file_accesses.iter().any(|f| f.path == "src/lib.rs"));

    // Account-level quota preserved, model-specific codex_bengalfox ignored!
    assert_eq!(out.quotas.len(), 1);
    assert_eq!(out.quotas[0].primary.as_ref().unwrap().used_percent, 22.0);
    assert_eq!(
        out.quotas[0].secondary.as_ref().unwrap().window_minutes,
        43_200
    );
}

#[test]
fn opencode_v2_subagents_v1_fallback_and_schema_drift_184() {
    let tmp = TempDir::new().unwrap();

    // 1. OpenCode v2 DB with parent + child subagent + session_message
    let db_v2 = tmp.path().join("opencode-v2.db");
    {
        let conn = Connection::open(&db_v2).unwrap();
        conn.execute_batch(
            "CREATE TABLE project (id TEXT PRIMARY KEY, name TEXT);
             CREATE TABLE session_v2 (
                 id TEXT PRIMARY KEY, parent_id TEXT, project_id TEXT, title TEXT,
                 directory TEXT, version TEXT, time_created INTEGER, time_updated INTEGER,
                 tokens_input INTEGER, tokens_output INTEGER, tokens_cache_read INTEGER,
                 tokens_cache_write INTEGER, model TEXT
             );
             CREATE TABLE session_message (
                 id TEXT PRIMARY KEY, session_id TEXT, type TEXT, data TEXT,
                 tokens_input INTEGER, tokens_output INTEGER, tokens_cache_read INTEGER,
                 tokens_cache_write INTEGER, model TEXT, time_created INTEGER
             );
             INSERT INTO project VALUES ('p1', 'web-app');
             INSERT INTO session_v2 VALUES (
                 'oc-parent', NULL, 'p1', 'Optimize bundle', '/repo/web', '2.3.1',
                 1765584000000, 1765584015000, 10000, 2000, 30000, 0,
                 '{\"id\":\"claude-sonnet-4-5\",\"providerID\":\"anthropic\"}'
             );
             INSERT INTO session_v2 VALUES (
                 'oc-child', 'oc-parent', 'p1', 'Inspect vite chunks', '/repo/web', '2.3.1',
                 1765584005000, 1765584012000, 3000, 500, 2000, 0,
                 '{\"id\":\"claude-haiku-4-5\",\"providerID\":\"anthropic\"}'
             );
             INSERT INTO session_message VALUES (
                 'm1', 'oc-parent', 'assistant',
                 '{\"parts\":[{\"type\":\"tool\",\"tool\":\"bash\",\"callID\":\"c1\",\"state\":{\"status\":\"running\",\"title\":\"npm run build\"}}]}',
                 10000, 2000, 30000, 0,
                 '{\"id\":\"claude-sonnet-4-5\",\"providerID\":\"anthropic\"}',
                 1765584015000
             );",
        )
        .unwrap();
    }

    // Live-PID gate: with 0 live PIDs -> returns empty!
    let empty_procs = ProcessTable::default();
    let mut oc = OpenCodeProvider::with_db_path(db_v2.clone());
    let empty_out = oc.collect(&ProviderContext {
        procs: &empty_procs,
        now_ms: 1_765_584_018_000,
        hide_mcp_in_sessions: true,
    });
    assert!(empty_out.sessions.is_empty());

    // With 1 live opencode PID -> 1 top-level parent, child attached as SubagentInfo (#184)
    let live_procs = ProcessTable::from_processes(vec![make_proc(
        8100,
        1,
        "opencode",
        "/usr/local/bin/opencode",
        "opencode",
        "/repo/web",
    )]);
    let out_v2 = oc.collect(&ProviderContext {
        procs: &live_procs,
        now_ms: 1_765_584_018_000,
        hide_mcp_in_sessions: true,
    });
    assert_eq!(out_v2.sessions.len(), 1);
    let s = &out_v2.sessions[0];
    assert_eq!(s.session_id, "oc-parent");
    assert_eq!(s.model, "claude-sonnet-4-5");
    assert_eq!(s.subagents.len(), 1);
    assert_eq!(s.subagents[0].id, "oc-child");
    assert_eq!(s.context_used_tokens, 40_000);
    assert!(s.context_percent > 19.0 && s.context_percent < 21.0);
    assert!(
        s.current_task
            .as_deref()
            .is_some_and(|t| t.contains("npm run build"))
    );

    // 2. OpenCode v1 legacy schema compatibility
    let db_v1 = tmp.path().join("opencode-v1.db");
    {
        let conn = Connection::open(&db_v1).unwrap();
        conn.execute_batch(
            "CREATE TABLE session (
                 id TEXT PRIMARY KEY, parent_id TEXT, title TEXT, directory TEXT,
                 version TEXT, time_created INTEGER, time_updated INTEGER
             );
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, data TEXT);
             INSERT INTO session VALUES ('v1-s1', NULL, 'Legacy Task', '/repo/web', '1.9.0', 1765584000, 1765584010);
             INSERT INTO message VALUES (
                 'v1-m1', 'v1-s1',
                 '{\"role\":\"assistant\",\"modelID\":\"gpt-5\",\"providerID\":\"openai\",\"tokens\":{\"input\":4000,\"output\":800,\"cache\":{\"read\":12000,\"write\":0}}}'
             );",
        )
        .unwrap();
    }
    let mut oc_v1 = OpenCodeProvider::with_db_path(db_v1);
    let out_v1 = oc_v1.collect(&ProviderContext {
        procs: &live_procs,
        now_ms: 1_765_584_050_000,
        hide_mcp_in_sessions: true,
    });
    assert_eq!(out_v1.sessions.len(), 1);
    assert_eq!(out_v1.sessions[0].model, "gpt-5");
    assert_eq!(out_v1.sessions[0].context_used_tokens, 16_000);

    // 3. Schema drift detection when DB lacks both session_v2 and session
    let db_broken = tmp.path().join("opencode-v3.db");
    {
        let conn = Connection::open(&db_broken).unwrap();
        conn.execute_batch("CREATE TABLE session_v3 (id TEXT);")
            .unwrap();
    }
    let mut oc_broken = OpenCodeProvider::with_db_path(db_broken);
    let out_broken = oc_broken.collect(&ProviderContext {
        procs: &live_procs,
        now_ms: 1_765_584_050_000,
        hide_mcp_in_sessions: true,
    });
    assert!(out_broken.sessions.is_empty());
    assert!(!out_broken.parse_errors.is_empty());
}

#[test]
fn copilot_live_subagents_use_scoped_events_and_authoritative_per_agent_usage() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join(".copilot");
    let sid = "live-child-test";
    let sdir = root.join("session-state").join(sid);
    fs::create_dir_all(&sdir).unwrap();
    fs::write(sdir.join("inuse.9001.lock"), "9001\n").unwrap();
    let event = |kind, agent, second, data| {
        let mut event = json!({
            "type": kind, "timestamp": format!("2026-12-13T00:00:{second:02}Z"), "data": data
        });
        if let Some(agent) = agent {
            event["agentId"] = json!(agent);
        }
        event.to_string()
    };
    let usage = json!({
        "usage": {
            "model": "claude-haiku-4-5",
            "accounting": { "usageId": "child-call-1" },
            "inputTokens": 10000, "outputTokens": 500, "cacheReadTokens": 8000,
            "copilotUsage": { "tokenDetails": [
                { "tokenType": "input", "tokenCount": 2000 },
                { "tokenType": "cache_read", "tokenCount": 8000 }
            ] }
        }
    });
    let events = [
        event(
            "session.start",
            None,
            1,
            json!({
                "sessionId": sid, "selectedModel": "claude-sonnet-4-5", "context": { "cwd": "/repo/test" }
            }),
        ),
        event(
            "session.usage_record",
            None,
            2,
            json!({
                "usage": { "inputTokens": 50000, "outputTokens": 1000, "cacheReadTokens": 40000 }
            }),
        ),
        event(
            "subagent.started",
            Some("runtime-child-id"),
            3,
            json!({
                "toolCallId": "task-tool-id", "agentDisplayName": "Live worker", "model": "claude-haiku-4-5"
            }),
        ),
        event(
            "assistant.message",
            Some("runtime-child-id"),
            4,
            json!({ "model": "claude-haiku-4-5" }),
        ),
        event(
            "tool.execution_start",
            Some("runtime-child-id"),
            5,
            json!({
                "toolCallId": "child-edit", "toolName": "edit", "arguments": { "path": "child.rs" }
            }),
        ),
        event(
            "tool.execution_start",
            Some("runtime-child-id"),
            5,
            json!({
                "toolCallId": "child-edit", "toolName": "edit", "arguments": { "path": "child.rs" }
            }),
        ),
        event(
            "session.usage_record",
            Some("runtime-child-id"),
            6,
            usage.clone(),
        ),
        event("session.usage_record", Some("runtime-child-id"), 6, usage),
    ];
    let events_path = sdir.join("events.jsonl");
    fs::write(&events_path, events.join("\n") + "\n").unwrap();
    let procs = ProcessTable::from_processes(vec![make_proc(
        9001,
        1,
        "copilot",
        "/bin/copilot",
        "copilot",
        "/repo/test",
    )]);
    let now = swarmtop::sys::sanitize::parse_timestamp_ms("2026-12-13T00:00:10Z").unwrap();
    let ctx = ProviderContext {
        procs: &procs,
        now_ms: now,
        hide_mcp_in_sessions: true,
    };
    let mut provider = CopilotProvider::with_root(root.clone());
    let out = provider.collect(&ctx);
    assert!(out.parse_errors.is_empty(), "{:?}", out.parse_errors);
    let session = &out.sessions[0];
    let child = &session.subagents[0];
    assert_eq!(child.id, "runtime-child-id");
    assert_eq!(child.status, SessionStatus::Executing);
    assert_eq!(child.tokens, 10500);
    assert_eq!(child.tool_calls, 1);
    assert_eq!(child.duration_ms, Some(7000));
    assert!(child.cost.as_ref().unwrap().total_usd > 0.0);
    assert_eq!(
        session.model, "claude-sonnet-4-5",
        "Child model must not replace the parent model"
    );
    assert_eq!(session.context_used_tokens, 50000);
    assert_eq!(
        session.usage.total(),
        61500,
        "Child usage must be included exactly once"
    );
    assert!(session.usage.subagent_tokens_included);
    assert!(
        session.tool_peek.is_empty(),
        "Child tools must not appear as parent-owned tools"
    );
    let repeat = provider.collect(&ctx);
    assert_eq!(repeat.sessions[0].subagents[0].tokens, child.tokens);
    assert_eq!(repeat.sessions[0].subagents[0].tool_calls, child.tool_calls);
    assert_eq!(
        repeat.sessions[0].subagents[0]
            .cost
            .as_ref()
            .unwrap()
            .total_usd,
        child.cost.as_ref().unwrap().total_usd
    );

    let conn = Connection::open(root.join("session-store.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE sessions (id TEXT, cwd TEXT, branch TEXT, summary TEXT, created_at TEXT, updated_at TEXT);
         INSERT INTO sessions VALUES ('live-child-test', '/repo/test', '', '', '', '');
         CREATE TABLE assistant_usage_events (
             id INTEGER PRIMARY KEY, session_id TEXT, model TEXT, agent_id TEXT,
             input_tokens INTEGER, output_tokens INTEGER, cache_read_tokens INTEGER,
             cache_write_tokens INTEGER, reasoning_tokens INTEGER
         );
         INSERT INTO assistant_usage_events VALUES
             (1, 'live-child-test', 'claude-sonnet-4-5', NULL, 40000, 1000, 30000, 0, 0),
             (2, 'live-child-test', 'claude-haiku-4-5', 'runtime-child-id', 20000, 800, 15000, 0, 0);"
    ).unwrap();
    let authoritative = provider.collect(&ctx);
    let session = &authoritative.sessions[0];
    assert_eq!(session.usage.total(), 61800);
    assert_eq!(session.context_used_tokens, 40000);
    assert_eq!(
        session.subagents[0].tokens, 20800,
        "Per-agent DB usage overrides JSONL, not adds to it"
    );
    assert_eq!(session.subagents[0].tool_calls, 1);
    assert!(
        session.subagents[0].cost.as_ref().unwrap().total_usd
            > child.cost.as_ref().unwrap().total_usd
    );

    use std::io::Write;
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(events_path)
        .unwrap();
    writeln!(file, "{}", event("subagent.completed", Some("runtime-child-id"), 9, json!({
        "toolCallId": "task-tool-id", "totalTokens": 99999, "totalToolCalls": 4, "durationMs": 6000
    }))).unwrap();
    let completed = provider.collect(&ctx);
    assert_eq!(completed.sessions[0].subagents.len(), 1);
    let child = &completed.sessions[0].subagents[0];
    assert_eq!(child.status, SessionStatus::Done);
    assert_eq!(child.duration_ms, Some(6000));
    assert_eq!(child.tool_calls, 4);
    assert_eq!(child.tokens, 20800);
}

#[test]
fn copilot_cli_lock_events_and_inclusive_input_tokens_db() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join(".copilot");
    let sid = "0a2439bf-test-copilot";
    let sdir = root.join("session-state").join(sid);
    fs::create_dir_all(&sdir).unwrap();

    // Live lockfile for PID 9001
    fs::write(sdir.join("inuse.9001.lock"), "9001\n").unwrap();

    // Events JSONL including approval request, subagent, and fallback usage_record
    let events = [
        format!(
            r#"{{"type":"session.start","timestamp":"2026-12-13T00:00:01Z","data":{{"sessionId":"{sid}","selectedModel":"claude-sonnet-4-5","reasoningEffort":"high","copilotVersion":"1.0.29","context":{{"cwd":"/repo/swarmtop","branch":"main"}}}}}}"#
        ),
        r#"{"type":"user.message","timestamp":"2026-12-13T00:00:02Z","data":{"content":"Build swarmtop Copilot provider"}}"#.to_string(),
        r#"{"type":"tool.execution_start","timestamp":"2026-12-13T00:00:03Z","data":{"toolCallId":"tc-edit","toolName":"edit","arguments":{"path":"src/provider/copilot.rs"}}}"#.to_string(),
        r#"{"type":"tool.execution_complete","timestamp":"2026-12-13T00:00:04Z","data":{"toolCallId":"tc-edit","success":true,"durationMs":180}}"#.to_string(),
        r#"{"type":"subagent.started","timestamp":"2026-12-13T00:00:05Z","data":{"agentId":"ag-1","agentDisplayName":"Explore DB","model":"claude-haiku-4-5"}}"#.to_string(),
        r#"{"type":"subagent.completed","timestamp":"2026-12-13T00:00:06Z","data":{"agentId":"ag-1","totalTokens":12000,"totalToolCalls":3,"durationMs":1100}}"#.to_string(),
        r#"{"type":"session.usage_record","timestamp":"2026-12-13T00:00:07Z","data":{"usage":{"inputTokens":999999,"outputTokens":999999}}}"#.to_string(),
        r#"{"type":"external_tool.requested","timestamp":"2026-12-13T00:00:08Z","data":{"toolCallId":"req-1","toolName":"bash","arguments":{"command":"gh repo create jafreck/swarmtop --private"}}}"#.to_string(),
    ];
    fs::write(sdir.join("events.jsonl"), events.join("\n") + "\n").unwrap();

    // Authoritative `session-store.db` with inclusive `input_tokens` (Amendment #3)
    // and SQLite `datetime('now')` timestamp format!
    let db_path = root.join("session-store.db");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                 id TEXT PRIMARY KEY, cwd TEXT, repository TEXT, branch TEXT,
                 summary TEXT, host_type TEXT, created_at TEXT, updated_at TEXT
             );
             CREATE TABLE assistant_usage_events (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 session_id TEXT, model TEXT, agent_id TEXT,
                 input_tokens INTEGER, output_tokens INTEGER,
                 cache_read_tokens INTEGER, cache_write_tokens INTEGER,
                 reasoning_tokens INTEGER
             );
             INSERT INTO sessions VALUES (
                 '0a2439bf-test-copilot', '/repo/swarmtop', 'jafreck/swarmtop', 'main',
                 'Build swarmtop', 'cli', '2026-12-13 00:00:01', '2026-12-13 00:00:08'
             );
             -- Top-level call: input_tokens=50000 ALREADY INCLUDES cache_read=40000 + cache_write=5000!
             INSERT INTO assistant_usage_events
                 (session_id, model, agent_id, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, reasoning_tokens)
             VALUES
                 ('0a2439bf-test-copilot', 'claude-sonnet-4-5', NULL, 50000, 1500, 40000, 5000, 0);
             -- Subagent call:
             INSERT INTO assistant_usage_events
                 (session_id, model, agent_id, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, reasoning_tokens)
             VALUES
                 ('0a2439bf-test-copilot', 'claude-haiku-4-5', 'ag-1', 10000, 500, 8000, 0, 0);",
        )
        .unwrap();
    }

    let procs = ProcessTable::from_processes(vec![make_proc(
        9001,
        1,
        "copilot",
        "/usr/local/bin/copilot",
        "copilot",
        "/repo/swarmtop",
    )]);
    let ctx = ProviderContext {
        procs: &procs,
        now_ms: 1_765_584_010_000,
        hide_mcp_in_sessions: true,
    };

    let mut provider = CopilotProvider::with_root(root);
    let out = provider.collect(&ctx);
    assert_eq!(out.sessions.len(), 1);
    let s = &out.sessions[0];

    // Explicit approval request -> WaitingForApproval!
    assert_eq!(s.status, SessionStatus::WaitingForApproval);
    assert!(
        s.pending_approval
            .as_ref()
            .is_some_and(|p| p.arg_preview.contains("gh repo create"))
    );

    // Inclusive `input_tokens` normalized cleanly AND authoritative over events.jsonl (NOT 999999!):
    // Row 1 uncached = 50000 - 40000 - 5000 = 5000; Row 2 uncached = 10000 - 8000 = 2000 -> total uncached = 7000
    assert_eq!(s.usage.input_tokens, 7_000);
    assert_eq!(s.usage.cache_read_tokens, 48_000);
    assert_eq!(s.usage.cache_write_tokens, 5_000);
    assert_eq!(s.usage.output_tokens, 2_000);
    assert!(s.usage.subagent_tokens_included);

    // Context used = top-level row `input_tokens` = 50_000 (NOT 50_000 + 40_000 = 90_000!)
    assert_eq!(s.context_used_tokens, 50_000);
    assert!(s.cost.pricing_matched);
    assert!(s.cost.total_usd > 0.0);
    assert!(s.cost.cache_savings_usd > 0.0);
    assert_eq!(s.subagents.len(), 1);
    assert!(
        s.file_accesses
            .iter()
            .any(|f| f.path == "src/provider/copilot.rs")
    );
}

#[test]
fn copilot_runtime_ide_idle_status_shared_pid_compaction_and_host_tools() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join(".copilot");
    let state_dir = root.join("session-state");

    // Session 1: idle VS Code SDK session with compaction, host-handled external_tool, and resolved ask_user
    let sid1 = "sess-ide-1";
    let dir1 = state_dir.join(sid1);
    fs::create_dir_all(&dir1).unwrap();
    fs::write(dir1.join("inuse.57369.lock"), "57369\n").unwrap();
    let ev1 = [
        r#"{"type":"session.start","timestamp":"2026-12-14T10:00:00Z","data":{"sessionId":"sess-ide-1","selectedModel":"gemini-4-neon","context":{"cwd":"/repo/app","branch":"main"}}}"#,
        r#"{"type":"user.message","timestamp":"2026-12-14T10:00:01Z","data":{"content":"Check bugs"}}"#,
        r#"{"type":"external_tool.requested","timestamp":"2026-12-14T10:00:02Z","data":{"toolCallId":"ext-1","toolName":"rename_chat","hasHandler":true,"arguments":{"title":"Check bugs"}}}"#,
        r#"{"type":"external_tool.completed","timestamp":"2026-12-14T10:00:03Z","data":{"toolCallId":"ext-1","success":true}}"#,
        r#"{"type":"session.compaction_complete","timestamp":"2026-12-14T10:00:04Z","data":{"success":true}}"#,
        r#"{"type":"assistant.turn_end","timestamp":"2026-12-14T10:00:05Z","data":{"turnId":"1"}}"#,
    ];
    fs::write(dir1.join("events.jsonl"), ev1.join("\n") + "\n").unwrap();

    // Session 2: shared same PID 57369, currently waiting on ask_user after shutdown+resume
    let sid2 = "sess-ide-2";
    let dir2 = state_dir.join(sid2);
    fs::create_dir_all(&dir2).unwrap();
    fs::write(dir2.join("inuse.57369.lock"), "57369\n").unwrap();
    let ev2 = [
        r#"{"type":"session.start","timestamp":"2026-12-14T10:00:00Z","data":{"sessionId":"sess-ide-2","selectedModel":"gemini-4-neon","context":{"cwd":"/repo/app2"}}}"#,
        r#"{"type":"session.shutdown","timestamp":"2026-12-14T10:01:00Z","data":{}}"#,
        r#"{"type":"session.resume","timestamp":"2026-12-14T10:02:00Z","data":{}}"#,
        r#"{"type":"tool.execution_start","timestamp":"2026-12-14T10:02:05Z","data":{"toolCallId":"ask-1","toolName":"ask_user","arguments":{"message":"Proceed with deploy?"}}}"#,
    ];
    fs::write(dir2.join("events.jsonl"), ev2.join("\n") + "\n").unwrap();

    // Session 3: empty lock-only ghost dir (no events.jsonl, no DB row) -> must be skipped!
    let dir_empty = state_dir.join("sess-empty-ghost");
    fs::create_dir_all(&dir_empty).unwrap();
    fs::write(dir_empty.join("inuse.57369.lock"), "57369\n").unwrap();

    // VS Code copilot-runtime PID 57369 WITH a running child process (must NOT force idle sessions to Executing!)
    let procs = ProcessTable::from_processes(vec![
        make_proc(
            57369,
            1,
            "copilot-runtime",
            "/Applications/Visual Studio Code.app/Contents/Resources/app/node_modules/@microsoft/copilot-sdk-darwin-arm64/prebuilds/darwin-arm64/copilot-runtime",
            "copilot-runtime --stdio",
            "/",
        ),
        make_proc(
            57400,
            57369,
            "node",
            "/usr/bin/node",
            "node dev-server",
            "/repo/app",
        ),
    ]);
    let ctx = ProviderContext {
        procs: &procs,
        now_ms: 1_765_706_600_000,
        hide_mcp_in_sessions: true,
    };

    let mut provider = CopilotProvider::with_root(root);
    assert!(provider.matches_process(procs.get(57369).unwrap()));

    let out = provider.collect(&ctx);
    assert_eq!(
        out.sessions.len(),
        2,
        "Ghost empty lock dir must be skipped"
    );

    let s1 = out.sessions.iter().find(|s| s.session_id == sid1).unwrap();
    let s2 = out.sessions.iter().find(|s| s.session_id == sid2).unwrap();

    assert_eq!(s1.launch_surface, LaunchSurface::Ide);
    assert_eq!(s1.display_badge(), "GHi");
    assert_eq!(
        s1.status,
        SessionStatus::Waiting,
        "Idle Copilot session with host child procs must not be stuck in Executing"
    );
    assert!(s1.pending_approval.is_none());
    assert_eq!(s1.compaction_count, 1);

    assert_eq!(s2.status, SessionStatus::WaitingForApproval);
    assert!(
        s2.pending_approval
            .as_ref()
            .is_some_and(|p| p.arg_preview.contains("Proceed with deploy?"))
    );

    // Exactly one session owns the shared host process tree
    let owners = out.sessions.iter().filter(|s| s.owns_process_tree).count();
    assert_eq!(owners, 1);
}

#[test]
fn tree_mem_preserves_listening_ports_orphan_drop_provider_and_bell_clearing() {
    use swarmtop::collector::ports::OrphanPortTracker;
    use swarmtop::demo::build_demo_snapshot;
    use swarmtop::format_once_table;
    use swarmtop::model::{ListeningPort, MemoryMetricKind, Snapshot};
    use swarmtop::notify_bell::ApprovalBellTracker;
    use swarmtop::sys::sanitize::{format_duration_ms, format_usd};
    use swarmtop::sys::{ProcessInspector, TreeMemAllocator};

    // 1. format_usd(-0.0) and format_once_table formatting
    assert_eq!(format_usd(-0.0), "$0.00");
    assert_eq!(format_usd(0.0), "$0.00");
    assert_eq!(format_duration_ms(2_497_000), "41m");
    let empty_table = format_once_table(&Snapshot::empty(2000));
    assert!(!empty_table.contains("$-0.00"));
    assert!(empty_table.contains("Cache saved $0.00"));

    // 2. TreeMemAllocator preserves low-RAM listening-port child beyond 32-child cap
    struct DummyInspector;
    impl ProcessInspector for DummyInspector {
        fn snapshot_processes(&mut self) -> ProcessTable {
            ProcessTable::default()
        }
        fn read_precise_mem(&mut self, _pid: u32) -> Option<(u64, u64, MemoryMetricKind)> {
            None
        }
        fn open_files_for_pids(&self, _pids: &[u32], _suffix: &str) -> HashMap<u32, Vec<PathBuf>> {
            HashMap::new()
        }
        fn listening_tcp_ports(
            &self,
            _target_pids: Option<&std::collections::HashSet<u32>>,
        ) -> Vec<ListeningPort> {
            Vec::new()
        }
        fn kill_pid(
            &mut self,
            _pid: u32,
            _expected_start_ms: u64,
            _table: &ProcessTable,
        ) -> Result<(), swarmtop::error::SysError> {
            Ok(())
        }
        fn memory_metric_capability(&self) -> MemoryMetricKind {
            MemoryMetricKind::RssFallback
        }
    }

    let mut plist = vec![make_proc(100, 1, "copilot", "/bin/copilot", "copilot", "/")];
    for i in 0..36u32 {
        let mut p = make_proc(200 + i, 100, "worker", "/bin/worker", "worker", "/");
        p.rss_bytes = (100 + i as u64) * 1024 * 1024;
        plist.push(p);
    }
    let mut low_ram_server = make_proc(999, 100, "node", "/bin/node", "node server", "/");
    low_ram_server.rss_bytes = 1024;
    plist.push(low_ram_server);

    let table = ProcessTable::from_processes(plist);
    let mut ports_by_pid = HashMap::new();
    ports_by_pid.insert(999u32, vec![4173u16]);

    let mut alloc = TreeMemAllocator::new();
    let mut insp = DummyInspector;
    let (_stats, children, _pids) =
        alloc.compute_session_tree(100, &table, &mut insp, &ports_by_pid);
    assert_eq!(children.len(), 32);
    assert!(
        children
            .iter()
            .any(|c| c.pid == 999 && c.listening_ports == vec![4173]),
        "Listening-port child must not be truncated out by RAM cap"
    );

    // 3. OrphanPortTracker::drop_provider prevents false orphans when hiding a provider
    let mut snap = build_demo_snapshot(2000);
    snap.sessions.truncate(1);
    snap.sessions[0].provider = "copilot".into();
    snap.sessions[0].pid = 100;
    let mut tree_map = HashMap::new();
    tree_map.insert(
        ("copilot".to_string(), snap.sessions[0].session_id.clone()),
        vec![100, 999],
    );
    let live_ports = vec![ListeningPort {
        port: 4173,
        pid: 999,
        bind_addr: "127.0.0.1".into(),
        command: "node".into(),
    }];
    let mut tracker = OrphanPortTracker::new();
    assert!(
        tracker
            .update(&snap.sessions, &tree_map, &live_ports, &table, 1000)
            .is_empty()
    );
    tracker.drop_provider("copilot");
    assert!(
        tracker
            .update(&[], &HashMap::new(), &live_ports, &table, 2000)
            .is_empty(),
        "Hiding a provider must not classify its live child ports as orphans"
    );

    // 4. ApprovalBellTracker clears resolved session and jumps to remaining waiting session
    let mut bell = ApprovalBellTracker::new();
    let mut bsnap = build_demo_snapshot(2000);
    bsnap.sessions[0].status = SessionStatus::WaitingForApproval;
    bsnap.sessions[1].status = SessionStatus::WaitingForApproval;
    bell.observe(&bsnap);
    assert_eq!(bell.find_session_index(&bsnap.sessions), Some(1));

    // Resolve session 1 (the last_ringing target); session 0 is still waiting -> must jump to 0!
    bsnap.sessions[1].status = SessionStatus::Executing;
    bell.observe(&bsnap);
    assert_eq!(bell.find_session_index(&bsnap.sessions), Some(0));

    // Resolve session 0 too -> no waiting session
    bsnap.sessions[0].status = SessionStatus::Waiting;
    bell.observe(&bsnap);
    assert_eq!(bell.find_session_index(&bsnap.sessions), None);
}
