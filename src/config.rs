use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use toml_edit::{Array, DocumentMut, Item, Value};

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
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        let mut doc: DocumentMut = if path.exists() {
            let existing = fs::read_to_string(path)?;
            existing
                .parse::<DocumentMut>()
                .unwrap_or_else(|_| default_commented_doc())
        } else {
            default_commented_doc()
        };

        doc["theme"] = Item::Value(Value::from(self.theme.as_str()));
        doc["bell"] = Item::Value(Value::from(self.bell));
        doc["tmux_passthrough"] = Item::Value(Value::from(self.tmux_passthrough));
        doc["hide_mcp_in_sessions"] = Item::Value(Value::from(self.hide_mcp_in_sessions));
        doc["hide_completed_subagents"] = Item::Value(Value::from(self.hide_completed_subagents));

        let mut hidden_arr = Array::new();
        for a in &self.hidden_agents {
            hidden_arr.push(a.as_str());
        }
        doc["hidden_agents"] = Item::Value(Value::Array(hidden_arr));

        if !self.claude_config_dirs.is_empty() || doc.contains_key("claude_config_dirs") {
            let mut dirs_arr = Array::new();
            for d in &self.claude_config_dirs {
                dirs_arr.push(d.to_string_lossy().as_ref());
            }
            doc["claude_config_dirs"] = Item::Value(Value::Array(dirs_arr));
        }

        if !doc.contains_key("panels") {
            doc["panels"] = Item::Table(toml_edit::Table::new());
        }
        if let Some(panels) = doc["panels"].as_table_mut() {
            panels["context"] = Item::Value(Value::from(self.panels.context));
            panels["quota"] = Item::Value(Value::from(self.panels.quota));
            panels["tokens"] = Item::Value(Value::from(self.panels.tokens));
            panels["projects"] = Item::Value(Value::from(self.panels.projects));
            panels["ports"] = Item::Value(Value::from(self.panels.ports));
            panels["sessions"] = Item::Value(Value::from(self.panels.sessions));
            panels["mcp"] = Item::Value(Value::from(self.panels.mcp));
            panels["peek"] = Item::Value(Value::from(self.panels.peek));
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
    let parent = path
        .parent()
        .ok_or_else(|| AgentTopError::Config("Config path has no parent directory".into()))?;
    fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.toml");
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}", std::process::id()));
    let mut f = fs::File::create(&tmp_path)?;
    f.write_all(contents.as_bytes())?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp_path, path)?;
    Ok(())
}
