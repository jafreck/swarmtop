# swarmtop

## Overview

A terminal dashboard for **Claude Code**, **Codex**, **OpenCode**, and **GitHub Copilot**.
Monitor active sessions, subagents, token usage, estimated costs, memory, and pending
approvals in one place.

![swarmtop demo showing multi-agent monitoring, subagent trees, detail tabs, filtering, and live theme preview](docs/demo.gif)

Swarmtop runs offline and forbids unsafe code in its Rust source.
Copilot subagent tokens, tool calls, elapsed time, and estimated spend update while
they run; their usage is already included in the parent session total. A dash in a
subagent cost field means pricing is unavailable, not zero spend.

## Installation

Registry packages and installers become available with the first published release.

```sh
# Cargo (macOS, Linux, Windows)
cargo install swarmtop --locked

# Homebrew (Apple Silicon macOS, Linux x86-64/ARM64)
brew install jafreck/tap/swarmtop

# Python / pipx (macOS, Linux, Windows)
pipx install swarmtop

# npm (Linux, Windows)
npm install -g swarmtop
```

Prebuilt archives and checksums are available on
[GitHub Releases](https://github.com/jafreck/swarmtop/releases) (Linux and Windows;
macOS binaries and wheels are best effort). To build from source:

```sh
git clone https://github.com/jafreck/swarmtop.git
cd swarmtop
cargo install --path . --locked
```

## Usage

```sh
swarmtop                 # Live dashboard; discovers local agent sessions
swarmtop --demo          # Explore with sample sessions
swarmtop --once          # Print a snapshot and exit
swarmtop --json          # Export a JSON snapshot
swarmtop --json --watch  # Stream JSON snapshots
swarmtop --doctor        # Diagnose session detection
swarmtop --setup         # Install the optional Claude quota hook
swarmtop --help          # All command-line options
```

## Keybindings

| Key | Action |
|---|---|
| `↑` / `↓`, `k` / `j` | Select a session, subagent, or menu item; scrolls to keep selection visible |
| `Home` / `End`, `g` / `G` | First / last agent row or menu item |
| `Enter` | Jump to the selected session's terminal (parent terminal for subagents) |
| `/` | Filter sessions; `Enter` applies, `Esc` clears |
| `Esc` | Clear filter or close/cancel a dialog |
| `q` | Quit; close/cancel a dialog when one is open |
| `Ctrl+C` / `F10` | Quit from any screen |
| `?` / `F1` | Open help; press again to close |
| `r` / `F5` | Refresh |
| `s` | Cycle sort: status, cost, memory, context, tokens |
| `T` | Expand/collapse subagent trees |
| `d` | Hide/show completed subagents; saved in configuration, shown by default |
| `b` | Jump to the last session awaiting approval |
| `p` / `8` | Toggle tool-call detail |
| `l` / `f` | Switch timeline/chat or file-audit detail |
| `PageUp` / `PageDown`, `[` / `]` | Scroll the detail pane |
| `1`–`7` / `v` | Toggle panels / open panel settings |
| `t` / `c` | Theme preview / configuration |
| `Space` / `Enter` in configuration | Toggle the selected setting and save |
| `Enter` / `Esc` in theme preview | Save / cancel |
| `M` | Show/hide Codex MCP server sessions |
| `W` / `U` / `S` | Work / usage / system tab in narrow terminals |
| `+` / `-` | Adjust narrow-layout panel sizes |
| `x` / `X` | Confirm termination of a session / orphan port processes |

WezTerm jumps prefer an exact process ID. Without one, the working directory
must match exactly one pane.

Termination requires an explicit `y`; `Enter`, `n`, `Esc`, or `q` cancels.
`X` counts each orphan process once, even if it listens on multiple ports.
If the set of orphan processes changes before confirmation, press `X` to review
the new set; the old confirmation does not apply.
Subagents without independent PIDs cannot be terminated individually; select
their parent session to terminate the host.

## Privacy

Session data stays on your machine; there is no telemetry. JSON exports contain
local metadata, including project paths, summaries, tool calls, and redacted chat
excerpts. Treat exports as private and review them before sharing.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
