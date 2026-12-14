use std::fs;
use std::time::Instant;

use swarmtop::provider::claude::ClaudeProvider;
use swarmtop::provider::{Provider, ProviderContext};
use swarmtop::sys::{ProcessInfo, ProcessTable};
use tempfile::TempDir;

/// Regression test for abtop#188:
/// 200 dead `sessions/<dead_pid>.json` entries pointing to large multi-KB/MB transcripts
/// alongside 2 live sessions MUST incur ZERO transcript opens and ZERO bytes read for dead
/// sessions across consecutive collection ticks.
#[test]
fn dead_sessions_incur_zero_transcript_opens_and_reads_188() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join(".claude");
    let sessions_dir = root.join("sessions");
    let proj_dir = root.join("projects/-repo-perf");
    fs::create_dir_all(&sessions_dir).unwrap();
    fs::create_dir_all(&proj_dir).unwrap();

    // 200 dead sessions with chunky transcripts (~50 KB each = ~10 MB total dead data)
    let dead_line = r#"{"type":"assistant","timestamp":"2026-12-13T00:00:01Z","message":{"id":"dead","model":"claude-sonnet-4-5","usage":{"input_tokens":500,"output_tokens":100},"content":[{"type":"text","text":"dead session padding payload 0123456789abcdef0123456789abcdef"}]}}"#;
    let dead_blob = format!("{dead_line}\n").repeat(200);

    for i in 0..200u32 {
        let dead_pid = 80_000 + i;
        let sid = format!("dead-sess-{i}");
        fs::write(
            sessions_dir.join(format!("{dead_pid}.json")),
            format!(r#"{{"pid":{dead_pid},"sessionId":"{sid}","cwd":"/repo/perf"}}"#),
        )
        .unwrap();
        fs::write(proj_dir.join(format!("{sid}.jsonl")), &dead_blob).unwrap();
    }

    // 2 live sessions
    for (idx, live_pid) in [91_001u32, 91_002u32].into_iter().enumerate() {
        let sid = format!("live-sess-{idx}");
        fs::write(
            sessions_dir.join(format!("{live_pid}.json")),
            format!(r#"{{"pid":{live_pid},"sessionId":"{sid}","cwd":"/repo/perf"}}"#),
        )
        .unwrap();
        fs::write(
            proj_dir.join(format!("{sid}.jsonl")),
            format!(
                r#"{{"type":"user","timestamp":"2026-12-13T00:00:01Z","sessionId":"{sid}","cwd":"/repo/perf","message":{{"role":"user","content":"Live session {idx}"}}}}"#
            ) + "\n",
        )
        .unwrap();
    }

    let procs = ProcessTable::from_processes(vec![
        ProcessInfo {
            pid: 91_001,
            ppid: 1,
            uid: None,
            start_time_ms: 1_700_000_000_000,
            comm: "claude".into(),
            exe: "/usr/local/bin/claude".into(),
            cmdline: "claude".into(),
            cwd: "/repo/perf".into(),
            rss_bytes: 100_000_000,
            tty: None,
        },
        ProcessInfo {
            pid: 91_002,
            ppid: 1,
            uid: None,
            start_time_ms: 1_700_000_000_000,
            comm: "claude".into(),
            exe: "/usr/local/bin/claude".into(),
            cmdline: "claude".into(),
            cwd: "/repo/perf".into(),
            rss_bytes: 100_000_000,
            tty: None,
        },
    ]);

    let ctx = ProviderContext {
        procs: &procs,
        now_ms: 1_765_584_010_000,
        hide_mcp_in_sessions: true,
    };

    let mut provider = ClaudeProvider::with_roots(vec![root]);

    // Tick 1: opens ONLY the 2 live transcripts (never any of the 200 dead ones!)
    let out1 = provider.collect(&ctx);
    assert_eq!(out1.sessions.len(), 2);
    let (main_metrics, _) = provider.tailer_metrics();
    assert_eq!(
        main_metrics.opens(),
        2,
        "Only the 2 live transcripts should be opened on tick 1"
    );
    assert!(
        main_metrics.bytes_read() < 2_048,
        "Zero bytes from the 10MB of dead transcripts should be read"
    );

    // Ticks 2..=5: no transcript reads; Windows opens only the live files to check identity.
    main_metrics.reset();
    let start = Instant::now();
    for _ in 0..4 {
        let out = provider.collect(&ctx);
        assert_eq!(out.sessions.len(), 2);
    }
    let elapsed = start.elapsed();

    let (main_metrics_after, _) = provider.tailer_metrics();
    assert_eq!(
        main_metrics_after.opens(),
        if cfg!(windows) { 8 } else { 0 }
    );
    assert_eq!(main_metrics_after.bytes_read(), 0);
    assert!(
        elapsed.as_millis() < 200,
        "4 ticks over 200 dead sessions took too long: {elapsed:?}"
    );
}
