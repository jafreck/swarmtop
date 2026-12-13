use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::Semaphore;

use crate::sys::sanitize::sanitize_terminal_text;

#[derive(Debug, Clone, Default)]
pub struct GitInfo {
    pub branch: Option<String>,
    pub dirty: bool,
    pub added: u32,
    pub modified: u32,
}

#[derive(Debug, Default)]
pub struct GitCache {
    entries: HashMap<String, (Instant, GitInfo)>,
}

impl GitCache {
    pub const TTL: Duration = Duration::from_secs(10);

    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, cwd: &str) -> Option<&GitInfo> {
        self.entries.get(cwd).map(|(_, info)| info)
    }

    pub fn snapshot_map(&self) -> HashMap<String, GitInfo> {
        self.entries
            .iter()
            .map(|(k, (_, v))| (k.clone(), v.clone()))
            .collect()
    }

    /// Refresh stale `cwd` entries asynchronously with bounded concurrency (max 4) and 2s timeout.
    pub async fn refresh_cwds(&mut self, cwds: Vec<String>) {
        let now = Instant::now();
        let stale: Vec<String> = cwds
            .into_iter()
            .filter(|c| !c.is_empty())
            .filter(|c| {
                self.entries
                    .get(c)
                    .is_none_or(|(ts, _)| now.duration_since(*ts) >= Self::TTL)
            })
            .collect();

        if stale.is_empty() {
            return;
        }

        let sem = Arc::new(Semaphore::new(4));
        let mut handles = Vec::with_capacity(stale.len());

        for cwd in stale {
            let permit_sem = Arc::clone(&sem);
            handles.push(tokio::spawn(async move {
                let _permit = permit_sem.acquire_owned().await.ok()?;
                let info = query_git_status(&cwd).await?;
                Some((cwd, info))
            }));
        }

        for h in handles {
            if let Ok(Some((cwd, info))) = h.await {
                self.entries.insert(cwd, (Instant::now(), info));
            }
        }
    }
}

async fn query_git_status(cwd: &str) -> Option<GitInfo> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.args(["status", "--porcelain=v2", "--branch"])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let output = tokio::time::timeout(Duration::from_secs(2), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }

    let text = String::from_utf8_lossy(&output.stdout);
    Some(parse_git_porcelain_v2(&text))
}

pub fn parse_git_porcelain_v2(text: &str) -> GitInfo {
    let mut info = GitInfo::default();
    for line in text.lines() {
        if let Some(head) = line.strip_prefix("# branch.head ") {
            let b = head.trim();
            if !b.is_empty() && b != "(detached)" {
                info.branch = Some(sanitize_terminal_text(b));
            }
        } else if line.starts_with("? ") {
            info.added = info.added.saturating_add(1);
            info.dirty = true;
        } else if line.starts_with("1 ") || line.starts_with("2 ") || line.starts_with("u ") {
            let xy = line.split_whitespace().nth(1).unwrap_or("");
            if xy.contains('A') {
                info.added = info.added.saturating_add(1);
            } else {
                info.modified = info.modified.saturating_add(1);
            }
            info.dirty = true;
        }
    }
    info
}
