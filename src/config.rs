use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use toml_edit::{Array, DocumentMut, Item, TableLike, Value};

use crate::error::AgentTopError;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub theme: String,
    pub bell: bool,
    pub tmux_passthrough: bool,
    pub hide_mcp_in_sessions: bool,
    pub hide_completed_subagents: bool,
    pub hidden_agents: Vec<String>,
    pub claude_config_dirs: Vec<PathBuf>,
    pub panels: PanelVisibility,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PanelVisibility {
    pub context: bool,
    pub quota: bool,
    pub tokens: bool,
    pub projects: bool,
    pub ports: bool,
    pub sessions: bool,
    pub mcp: bool,
    pub peek: bool,
}

impl Default for PanelVisibility {
    fn default() -> Self {
        Self {
            context: true,
            quota: true,
            tokens: true,
            projects: true,
            ports: true,
            sessions: true,
            mcp: true,
            peek: true,
        }
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme: "btop".to_string(),
            bell: false,
            tmux_passthrough: false,
            hide_mcp_in_sessions: true,
            hide_completed_subagents: false,
            hidden_agents: Vec::new(),
            claude_config_dirs: Vec::new(),
            panels: PanelVisibility::default(),
        }
    }
}

impl AppConfig {
    pub fn default_path() -> PathBuf {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
            && !xdg.trim().is_empty()
        {
            return PathBuf::from(xdg).join("agenttop").join("config.toml");
        }
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".config")
            .join("agenttop")
            .join("config.toml")
    }

    pub fn load(path: &Path) -> Result<Self, AgentTopError> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        toml::from_str(&raw).map_err(|e| AgentTopError::Config(format!("{}: {e}", path.display())))
    }

    /// Comment-preserving atomic TOML persistence using `toml_edit`.
    pub fn save_preserving_comments(&self, path: &Path) -> Result<(), AgentTopError> {
        let mut doc = match fs::read_to_string(path) {
            Ok(existing) => {
                // A user may have edited the file since startup. Validate its schema as
                // well as its TOML syntax before changing any of it.
                toml::from_str::<Self>(&existing)
                    .map_err(|e| AgentTopError::Config(format!("{}: {e}", path.display())))?;
                existing
                    .parse::<DocumentMut>()
                    .map_err(|e| AgentTopError::Config(format!("{}: {e}", path.display())))?
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => default_commented_doc(),
            Err(e) => return Err(e.into()),
        };

        let table = doc.as_table_mut();
        if table.get("theme").and_then(Item::as_str) != Some(&self.theme) {
            set_value(table, "theme", self.theme.as_str().into());
        }
        set_value(table, "bell", self.bell.into());
        set_value(table, "tmux_passthrough", self.tmux_passthrough.into());
        set_value(
            table,
            "hide_mcp_in_sessions",
            self.hide_mcp_in_sessions.into(),
        );
        set_value(
            table,
            "hide_completed_subagents",
            self.hide_completed_subagents.into(),
        );
        set_strings(table, "hidden_agents", self.hidden_agents.iter());
        if !self.claude_config_dirs.is_empty() || table.contains_key("claude_config_dirs") {
            set_strings(
                table,
                "claude_config_dirs",
                self.claude_config_dirs.iter().map(|p| p.to_string_lossy()),
            );
        }

        let panels = table
            .entry("panels")
            .or_insert(Item::Table(toml_edit::Table::new()))
            .as_table_like_mut()
            .ok_or_else(|| AgentTopError::Config("panels must be a table".into()))?;
        for (key, enabled) in [
            ("context", self.panels.context),
            ("quota", self.panels.quota),
            ("tokens", self.panels.tokens),
            ("projects", self.panels.projects),
            ("ports", self.panels.ports),
            ("sessions", self.panels.sessions),
            ("mcp", self.panels.mcp),
            ("peek", self.panels.peek),
        ] {
            set_value(panels, key, enabled.into());
        }

        atomic_write_string(path, &doc.to_string())
    }

    pub fn is_agent_enabled(&self, provider_id: &str) -> bool {
        !self
            .hidden_agents
            .iter()
            .any(|h| h.eq_ignore_ascii_case(provider_id))
    }
}

fn set_value(table: &mut dyn TableLike, key: &str, mut value: Value) {
    if let Some(old) = table.get_mut(key).and_then(Item::as_value_mut) {
        *value.decor_mut() = old.decor().clone();
        *old = value;
    } else {
        table.insert(key, Item::Value(value));
    }
}

fn set_strings(
    table: &mut dyn TableLike,
    key: &str,
    values: impl IntoIterator<Item = impl AsRef<str>>,
) {
    if let Some(array) = table.get_mut(key).and_then(Item::as_array_mut) {
        // Keep the quoting and comments belonging to retained entries, including
        // when an entry is removed or moved. Keep the array's own trailing decor.
        let mut old = array.clone();
        array.clear();
        for value in values {
            let value = value.as_ref();
            let index = old.iter().position(|v| v.as_str() == Some(value));
            if let Some(index) = index {
                array.push_formatted(old.remove(index));
            } else {
                array.push(value);
            }
        }
    } else {
        let array: Array = values
            .into_iter()
            .map(|v| Value::from(v.as_ref()))
            .collect();
        table.insert(key, Item::Value(array.into()));
    }
}

fn default_commented_doc() -> DocumentMut {
    let template = "\
# swarmtop configuration
# Themes: btop, dracula, catppuccin, tokyo-night, gruvbox, nord,
#         light, white, high-contrast, protanopia, deuteranopia, tritanopia
theme = \"btop\"
bell = false
tmux_passthrough = false
hide_mcp_in_sessions = true
hide_completed_subagents = false
hidden_agents = []

[panels]
context = true
quota = true
tokens = true
projects = true
ports = true
sessions = true
mcp = true
peek = true
";
    template
        .parse::<DocumentMut>()
        .unwrap_or_else(|_| DocumentMut::new())
}

pub fn atomic_write_string(path: &Path, contents: &str) -> Result<(), AgentTopError> {
    atomic_write_with_mode(path, contents, None)
}

pub(crate) fn new_private_file(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

pub(crate) fn atomic_write_with_mode(
    path: &Path,
    contents: &str,
    unix_mode: Option<u32>,
) -> Result<(), AgentTopError> {
    let parent = path
        .parent()
        .ok_or_else(|| AgentTopError::Config("Config path has no parent directory".into()))?;
    fs::create_dir_all(parent)?;
    #[cfg(unix)]
    let mode = if let Some(mode) = unix_mode {
        mode
    } else {
        use std::os::unix::fs::PermissionsExt;
        match fs::metadata(path) {
            Ok(existing) => existing.permissions().mode() & 0o777,
            Err(e) if e.kind() == io::ErrorKind::NotFound => 0o600,
            Err(e) => return Err(e.into()),
        }
    };
    #[cfg(not(unix))]
    let _ = unix_mode;

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let (tmp_path, mut file) = loop {
        let n = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(".swarmtop-write-{}-{n}", std::process::id()));
        match new_private_file(&tmp) {
            Ok(file) => break (tmp, file),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    };
    let result = (|| {
        file.write_all(contents.as_bytes())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp_path, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp_path);
    }
    result.map_err(Into::into)
}
