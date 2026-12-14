# `swarmtop`

Zero-config, provably offline async Rust `btop` for AI coding agents — **Claude Code**, **Codex**, **OpenCode (v1 & v2)**, and **GitHub Copilot CLI**.

## Highlights

- **Provably Offline & Memory Safe:** `#![forbid(unsafe_code)]` at crate root and **zero HTTP client crates** (`reqwest`, `hyper`, `ureq`, `curl`, `surf`, `isahc`) in `Cargo.toml` / `cargo tree`, enforced in CI.
- **4 Tier-1 Providers:**
  - **Claude Code (`CC` / `CCa` / `CCi`):** Live-PID-gated incremental JSONL tailing, streaming `message.id` usage deduplication, recursive workflow subagent rollup, `/rename` + `away_summary` + `ai-title` priority, and atomic `--setup` quota hook installer.
  - **Codex (`CX`):** Standalone CLI + `app-server` (Desktop / Work / VS Code / future hosts), `0.144+` `custom_tool_call`, `0.149+` `item_completed`, deduplicated shared host RAM (`owns_process_tree`), and account-level rate-limit tracking.
  - **OpenCode v1 & v2 (`OC`):** Bundled read-only `rusqlite` (zero `sqlite3` CLI forks), live-PID gate, parent/child subagent hierarchy, real Context %, Current Task, and Memory.
  - **GitHub Copilot CLI (`GH`):** `inuse.<PID>.lock` + incremental `events.jsonl` + read-only `session-store.db` with inclusive `input_tokens` context normalization and per-row `assistant_usage_events` pricing (`$COPILOT_HOME` supported).
- **5 Built-In Differentiators:**
  1. **Inline Tool-Call & Pending-Approval Peek (`p` / `8`):** Surfaces pending approval commands and recent tool calls directly under the sessions table.
  2. **Offline Per-Call USD Cost, `$/hr` Burn Rate & Cache Savings:** Powered by bundled `genai-prices` with per-call tiered pricing and exact counterfactual cache-read savings.
  3. **Waiting-for-Approval Bell & OSC 9 Loop (`--bell` + `b`):** Deduplicated per `(provider, session_id, tool_call_id)` alerts with one-keystroke jump to the ringing terminal.
  4. **Provenance-Strict Orphan Port Cleanup (`X`) & Safe Process Kill (`x`):** Mandatory process start-time verification, UID checks, self/ancestor hard-deny, and multi-session shared-host warnings.
  5. **Schema-Drift Self-Diagnostics (`--doctor`):** Alerts immediately when a live agent PID is running but upstream transcript/SQLite schemas change.
- **12 Themes & Responsive Layouts:** `btop`, `dracula`, `catppuccin`, `tokyo-night`, `gruvbox`, `nord`, `light`, `white`, `high-contrast`, `protanopia`, `deuteranopia`, `tritanopia` with comment-preserving `toml_edit` config persistence, Desktop (`>=100` cols), Narrow (`60..99` cols), and TooSmall guards.
- **4 Terminal Jumpers:** `cmux`, nonce-hardened `tmux`, `WezTerm`, and macOS `iTerm2` (safe `on run argv` AppleScript).

## Usage

```bash
# Interactive TUI
swarmtop

# Rich synthetic multi-agent showcase
swarmtop --demo

# Single-pass formatted table or versioned JSON snapshot (schema_version = 1)
swarmtop --once
swarmtop --json
swarmtop --json --watch

# Offline diagnostics & schema-drift probe
swarmtop --doctor

# Safely install non-destructive Claude Code StatusLine rate-limit hook
swarmtop --setup
```

## Keybindings

| Key | Action |
|---|---|
| `↑` / `↓` / `j` / `k` | Select session |
| `Enter` | Jump to session terminal (`cmux` → `tmux` → `WezTerm` → `iTerm2`) |
| `b` | Jump to last ringing (`WaitingForApproval`) session |
| `/` / `Esc` | Filter sessions / clear filter or close modal |
| `s` | Cycle sort (`status` → `cost` → `mem` → `ctx%` → `tokens`) |
| `T` | Toggle subagent tree expansion |
| `p` / `8`, `l`, `f` | Toggle Peek / Timeline-Chat / File Audit detail pane (`[`/`]` scroll) |
| `1`–`7`, `v` | Toggle individual panels / open View overlay |
| `t` / `c` / `?` | Theme live-preview selector / Config overlay / Help |
| `x` / `X` | Terminate selected session / kill orphan port processes (confirmed) |
| `r` / `q` | Force immediate refresh / quit |

## Existing Installations

The package and command are now named `swarmtop`. Configuration and cache locations,
Claude quota-hook filenames, and `AGENTTOP_LOG_FILE` retain their legacy `agenttop`
names so existing settings and installed hooks continue to work.

## Privacy Notice

`swarmtop` is 100% offline and never transmits data over any network. `--json` prints local session metadata (`summary`, `cwd`, `tool_peek`, and redacted `chat_tail`) to stdout; treat exported snapshots as private local output.

## License

Dual-licensed under either [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE) at your option.
