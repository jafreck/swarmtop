use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_mini::{Debouncer, new_debouncer};
use tokio::sync::mpsc;

/// Linux `inotify`-safe dynamic filesystem watcher (Section 11 Amendment #4).
///
/// - NEVER watches `~/.copilot/session-state` or large roots with `RecursiveMode::Recursive`.
/// - Watches provider parent roots `NonRecursive` + dynamically adds/removes active session dirs.
/// - Retries previously missing roots on slow ticks.
/// - Degrades gracefully to timer-only polling on `ENOSPC` / watcher errors (reported in `--doctor`).
pub struct DynamicFsWatcher {
    debouncer: Option<Debouncer<RecommendedWatcher>>,
    static_roots: Vec<PathBuf>,
    watched_static: HashSet<PathBuf>,
    watched_dynamic: HashSet<PathBuf>,
    pub degraded_reason: Option<String>,
}

impl DynamicFsWatcher {
    pub fn start(static_roots: Vec<PathBuf>, wake_tx: mpsc::Sender<()>) -> Self {
        let debouncer_res = new_debouncer(
            Duration::from_millis(150),
            move |res: Result<Vec<notify_debouncer_mini::DebouncedEvent>, notify::Error>| {
                if let Ok(events) = res
                    && !events.is_empty()
                {
                    let _ = wake_tx.try_send(());
                }
            },
        );

        match debouncer_res {
            Ok(debouncer) => {
                let mut w = Self {
                    debouncer: Some(debouncer),
                    static_roots,
                    watched_static: HashSet::new(),
                    watched_dynamic: HashSet::new(),
                    degraded_reason: None,
                };
                w.sync_static_roots();
                w
            }
            Err(e) => Self {
                debouncer: None,
                static_roots,
                watched_static: HashSet::new(),
                watched_dynamic: HashSet::new(),
                degraded_reason: Some(format!("FS watcher unavailable (timer fallback): {e}")),
            },
        }
    }

    /// Add any newly enabled provider roots and watch them immediately if present.
    pub fn add_static_roots(&mut self, roots: &[PathBuf]) {
        for r in roots {
            if !self.static_roots.contains(r) {
                self.static_roots.push(r.clone());
            }
        }
        self.sync_static_roots();
    }

    /// Retry previously missing static roots on slow ticks.
    pub fn sync_static_roots(&mut self) {
        let Some(deb) = self.debouncer.as_mut() else {
            return;
        };
        for root in &self.static_roots {
            if self.watched_static.contains(root) || !root.exists() {
                continue;
            }
            match deb.watcher().watch(root, RecursiveMode::NonRecursive) {
                Ok(()) => {
                    self.watched_static.insert(root.clone());
                }
                Err(e) => {
                    self.degraded_reason = Some(format!(
                        "Watch limit/error on {} (falling back to polling): {e}",
                        root.display()
                    ));
                    tracing::debug!(path = %root.display(), error = %e, "FS watch failed");
                }
            }
        }
    }

    /// Dynamically watch only currently active session directories and unwatch stale ones.
    pub fn sync_dynamic_dirs(&mut self, active_dirs: &[PathBuf]) {
        let Some(deb) = self.debouncer.as_mut() else {
            return;
        };
        let desired: HashSet<PathBuf> = active_dirs
            .iter()
            .filter(|d| d.is_dir() && !self.watched_static.contains(*d))
            .cloned()
            .collect();

        // Unwatch stale active dirs
        let stale: Vec<PathBuf> = self.watched_dynamic.difference(&desired).cloned().collect();
        for dir in stale {
            let _ = deb.watcher().unwatch(&dir);
            self.watched_dynamic.remove(&dir);
        }

        // Watch newly active dirs (NonRecursive to stay well within inotify limits)
        for dir in desired {
            if self.watched_dynamic.contains(&dir) {
                continue;
            }
            match deb.watcher().watch(&dir, RecursiveMode::NonRecursive) {
                Ok(()) => {
                    self.watched_dynamic.insert(dir);
                }
                Err(e) => {
                    self.degraded_reason = Some(format!(
                        "Dynamic watch degraded on {} (timer fallback): {e}",
                        dir.display()
                    ));
                }
            }
        }
    }
}
