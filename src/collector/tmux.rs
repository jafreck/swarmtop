use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::model::TmuxLocation;
use crate::sys::ProcessTable;
use crate::sys::sanitize::sanitize_terminal_text;

static NONCE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Generate a fresh 16-hex-digit nonce per `tmux list-panes` invocation (#193).
pub fn generate_nonce() -> String {
    let rs = RandomState::new();
    let mut h = rs.build_hasher();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    h.write_u128(nanos);
    h.write_u64(NONCE_COUNTER.fetch_add(1, Ordering::Relaxed));
    h.write_u32(std::process::id());
    let hi = h.finish();
    format!("__ATOP{hi:016x}__")
}

/// Parse nonce-delimited `tmux list-panes -a -F` output safely (#193).
///
/// Format string per pane:
/// `<N>#{pane_pid}<N>#{session_name}<N>#{window_index}<N>#{pane_index}<N>#{window_name}<N>`
///
/// Adversarial window names containing `\t`, `\n`, fake PIDs, ANSI CSI/OSC sequences,
/// or C1 control characters cannot forge extra records or inject escapes!
pub fn parse_tmux_panes_output(stdout: &str, nonce: &str) -> HashMap<u32, TmuxLocation> {
    let mut map = HashMap::new();
    if nonce.is_empty() || !stdout.contains(nonce) {
        return map;
    }

    // Split strictly on the per-call nonce. Because each pane emits 6 nonces wrapping 5 fields:
    // leading text (discarded) | pid | session | win_idx | pane_idx | win_name | between-line '\n' ...
    let tokens: Vec<&str> = stdout.split(nonce).collect();
    // Tokens start at index 1 (index 0 is before the first nonce).
    // Each valid pane consumes 5 field tokens followed by 1 separator token (6 tokens per pane).
    let mut idx = 1usize;
    while idx + 4 < tokens.len() {
        let pid_raw = tokens[idx].trim();
        let sess_raw = tokens[idx + 1];
        let win_idx_raw = tokens[idx + 2].trim();
        let pane_idx_raw = tokens[idx + 3].trim();
        let win_name_raw = tokens[idx + 4];

        if let (Ok(pid), Ok(window_index), Ok(pane_index)) = (
            pid_raw.parse::<u32>(),
            win_idx_raw.parse::<u32>(),
            pane_idx_raw.parse::<u32>(),
        ) {
            let session = sanitize_terminal_text(sess_raw);
            let window_name = sanitize_terminal_text(win_name_raw);
            if pid > 0 && !session.is_empty() {
                map.insert(
                    pid,
                    TmuxLocation {
                        session,
                        window_index,
                        window_name,
                        pane_index,
                    },
                );
            }
            // Advance past the 5 fields + 1 inter-record separator token
            idx += 6;
        } else {
            // Desync recovery: advance by 1 token
            idx += 1;
        }
    }

    map
}

/// Run `tmux list-panes` asynchronously with nonce framing, `kill_on_drop`, and 2s timeout.
/// Returns `None` on timeout/failure so the caller can preserve its last cached map.
pub async fn async_query_tmux_panes() -> Option<HashMap<u32, TmuxLocation>> {
    let nonce = generate_nonce();
    let fmt = format!(
        "{nonce}#{{pane_pid}}{nonce}#{{session_name}}{nonce}#{{window_index}}{nonce}#{{pane_index}}{nonce}#{{window_name}}{nonce}"
    );

    let mut cmd = tokio::process::Command::new("tmux");
    cmd.args(["list-panes", "-a", "-F", &fmt])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let output = tokio::time::timeout(Duration::from_secs(2), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return Some(HashMap::new());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Some(parse_tmux_panes_output(&stdout, &nonce))
}

/// Resolve the `TmuxLocation` for `pid` by walking its ancestor chain in `ProcessTable`.
pub fn resolve_tmux_for_pid(
    pid: u32,
    procs: &ProcessTable,
    panes: &HashMap<u32, TmuxLocation>,
) -> Option<TmuxLocation> {
    if panes.is_empty() {
        return None;
    }
    for anc in procs.ancestors(pid) {
        if let Some(loc) = panes.get(&anc) {
            return Some(loc.clone());
        }
    }
    None
}
