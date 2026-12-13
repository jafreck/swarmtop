pub mod cmux;
pub mod iterm2;
pub mod tmux;
pub mod wezterm;

use crate::model::{AgentSession, TmuxLocation};

#[derive(Debug, Clone)]
pub struct JumpTarget {
    pub pid: u32,
    pub cwd: String,
    pub tmux: Option<TmuxLocation>,
}

impl JumpTarget {
    pub fn from_session(s: &AgentSession) -> Self {
        Self {
            pid: s.pid,
            cwd: s.cwd.clone(),
            tmux: s.tmux.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JumpOutcome {
    Jumped { via: &'static str, detail: String },
    NotApplicable,
    Failed { via: &'static str, reason: String },
}

pub trait Jumper: Send + Sync {
    fn name(&self) -> &'static str;
    fn is_available(&self) -> bool;
    fn try_jump(&self, target: &JumpTarget) -> JumpOutcome;
}

/// Ordered terminal jumper registry: `cmux` -> `tmux` -> `WezTerm` -> `iTerm2 (macOS)`.
pub struct JumpRegistry {
    jumpers: Vec<Box<dyn Jumper>>,
}

impl Default for JumpRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl JumpRegistry {
    pub fn new() -> Self {
        let mut jumpers: Vec<Box<dyn Jumper>> = vec![
            Box::new(cmux::CmuxJumper),
            Box::new(tmux::TmuxJumper),
            Box::new(wezterm::WezTermJumper),
        ];
        #[cfg(target_os = "macos")]
        {
            jumpers.push(Box::new(iterm2::ITerm2Jumper));
        }
        Self { jumpers }
    }

    pub fn availability_report(&self) -> Vec<(&'static str, bool)> {
        self.jumpers
            .iter()
            .map(|j| (j.name(), j.is_available()))
            .collect()
    }

    pub fn jump(&self, target: &JumpTarget) -> JumpOutcome {
        let mut last_failure: Option<JumpOutcome> = None;
        for jumper in &self.jumpers {
            match jumper.try_jump(target) {
                ok @ JumpOutcome::Jumped { .. } => return ok,
                JumpOutcome::NotApplicable => continue,
                fail @ JumpOutcome::Failed { .. } => {
                    last_failure = Some(fail);
                }
            }
        }
        last_failure.unwrap_or(JumpOutcome::NotApplicable)
    }
}

pub(crate) fn command_exists(bin: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return true;
        }
        #[cfg(windows)]
        {
            let exe = dir.join(format!("{bin}.exe"));
            if exe.is_file() {
                return true;
            }
        }
    }
    false
}
