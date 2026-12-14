use std::collections::{HashMap, HashSet};

use crate::model::{AgentSession, ListeningPort, OrphanPort};
use crate::sys::ProcessTable;
use crate::sys::sanitize::sanitize_terminal_text;

#[derive(Debug, Clone)]
struct OwnedPortRecord {
    pid: u32,
    port: u16,
    process_start_ms: u64,
    command: String,
    owner_session_key: (String, String),
    project_name: String,
}

/// Provenance-strict orphan port tracker (Section 11 Amendment #7):
/// Only a `(pid, port, start_time_ms)` previously observed as a non-ancestor descendant
/// of a `swarmtop`-tracked session that subsequently exited is classified as an orphan port.
#[derive(Debug, Default)]
pub struct OrphanPortTracker {
    observed_descendant_ports: HashMap<(u32, u16), OwnedPortRecord>,
    orphans: HashMap<(u32, u16), OrphanPort>,
}

impl OrphanPortTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Forget tracked provenance for a provider when the user hides it in configuration
    /// so its still-running child servers are not misclassified as orphaned.
    pub fn drop_provider(&mut self, provider_id: &str) {
        let mut dropped_keys = Vec::new();
        self.observed_descendant_ports.retain(|k, rec| {
            let keep = !rec.owner_session_key.0.eq_ignore_ascii_case(provider_id);
            if !keep {
                dropped_keys.push(*k);
            }
            keep
        });
        for k in dropped_keys {
            self.orphans.remove(&k);
        }
    }

    pub fn update(
        &mut self,
        sessions: &[AgentSession],
        session_tree_pids: &HashMap<(String, String), Vec<u32>>,
        listening_ports: &[ListeningPort],
        procs: &ProcessTable,
        now_ms: u64,
    ) -> Vec<OrphanPort> {
        let protected = procs.self_protected_pids();
        let active_session_keys: HashSet<(String, String)> = sessions
            .iter()
            .map(|s| (s.provider.clone(), s.session_id.clone()))
            .collect();

        // Map currently active descendant PIDs -> owning session metadata
        let mut pid_to_owner: HashMap<u32, ((String, String), String)> = HashMap::new();
        for s in sessions {
            let key = (s.provider.clone(), s.session_id.clone());
            if let Some(tree) = session_tree_pids.get(&key) {
                for &p in tree {
                    if p != s.pid && !protected.contains(&p) {
                        pid_to_owner.insert(p, (key.clone(), s.project_name.clone()));
                    }
                }
            }
        }

        let live_port_map: HashMap<(u32, u16), &ListeningPort> = listening_ports
            .iter()
            .map(|lp| ((lp.pid, lp.port), lp))
            .collect();

        // 1. Record newly observed descendant listening ports with strict start_time provenance
        for (&(pid, port), lp) in &live_port_map {
            if protected.contains(&pid) {
                continue;
            }
            if let Some((owner_key, project_name)) = pid_to_owner.get(&pid)
                && let Some(pinfo) = procs.get(pid)
                && pinfo.start_time_ms > 0
            {
                let cmd = if !lp.command.is_empty() {
                    lp.command.clone()
                } else {
                    pinfo.comm.clone()
                };
                self.observed_descendant_ports.insert(
                    (pid, port),
                    OwnedPortRecord {
                        pid,
                        port,
                        process_start_ms: pinfo.start_time_ms,
                        command: sanitize_terminal_text(&cmd),
                        owner_session_key: owner_key.clone(),
                        project_name: project_name.clone(),
                    },
                );
                // If it was previously marked orphan and re-owned, clear orphan flag
                self.orphans.remove(&(pid, port));
            }
        }

        // 2. Promote previously observed descendant ports whose parent session exited
        let mut to_remove = Vec::new();
        for (&(pid, port), rec) in &self.observed_descendant_ports {
            let still_listening = live_port_map.contains_key(&(pid, port));
            let same_process = procs
                .get(pid)
                .is_some_and(|p| p.start_time_ms.abs_diff(rec.process_start_ms) <= 2500);

            if !still_listening || !same_process || protected.contains(&pid) {
                to_remove.push((pid, port));
                self.orphans.remove(&(pid, port));
                continue;
            }

            if !active_session_keys.contains(&rec.owner_session_key) {
                self.orphans
                    .entry((pid, port))
                    .or_insert_with(|| OrphanPort {
                        port: rec.port,
                        pid: rec.pid,
                        process_start_ms: rec.process_start_ms,
                        command: rec.command.clone(),
                        last_project_name: rec.project_name.clone(),
                        orphaned_since_ms: now_ms,
                    });
            }
        }

        for k in to_remove {
            self.observed_descendant_ports.remove(&k);
        }

        // 3. Prune dead orphans
        self.orphans.retain(|&(pid, port), orp| {
            !protected.contains(&pid)
                && live_port_map.contains_key(&(pid, port))
                && procs
                    .get(pid)
                    .is_some_and(|p| p.start_time_ms.abs_diff(orp.process_start_ms) <= 2500)
        });

        let mut list: Vec<OrphanPort> = self.orphans.values().cloned().collect();
        list.sort_by_key(|o| (o.port, o.pid));
        list
    }
}
