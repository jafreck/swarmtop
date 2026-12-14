# swarmtop

## Overview

A terminal dashboard for **Claude Code**, **Codex**, **OpenCode**, and **GitHub Copilot**.
Monitor active sessions, subagents, token usage, estimated costs, memory, and pending
approvals in one place.

Swarmtop runs offline and forbids unsafe code in its Rust source.
Copilot subagent tokens, tool calls, elapsed time, and estimated spend update while
they run; their usage is already included in the parent session total. A dash in a
subagent cost field means pricing is unavailable, not zero spend.

## Installation

Registry packages and installers become available with the first published release.

### Homebrew (Linux)

```sh
brew install jafreck/tap/swarmtop
```

For macOS, use Cargo or a release download when available.

### Cargo

Requires a Rust toolchain compatible with the locked dependencies.

```sh
cargo install swarmtop --locked
```

### Python

Install the native executable with [pipx](https://pipx.pypa.io/):

```sh
pipx install swarmtop
```

Or use `pip install swarmtop` inside a virtual environment. Required release wheels
cover Linux (x86-64/ARM64) and Windows (x86-64). macOS wheels are best effort; when
absent, installation builds from source and requires Rust and Xcode Command Line Tools.

### npm

```sh
npm install -g swarmtop
```

The npm installer currently supports Linux and Windows. Use Cargo on macOS.

### Release downloads

Download a prebuilt archive and its checksum from
[GitHub Releases](https://github.com/jafreck/swarmtop/releases), verify the checksum,
and place the executable on your `PATH`.
macOS archives are added separately when a native build is available; their
availability does not block Linux or Windows releases.

### From source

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

Termination requires an explicit `y`; `Enter`, `n`, `Esc`, or `q` cancels.
Subagents without independent PIDs cannot be terminated individually; select
their parent session to terminate the host.

## Privacy

Session data stays on your machine; there is no telemetry. JSON exports contain
local metadata, including project paths, summaries, tool calls, and redacted chat
excerpts. Treat exports as private and review them before sharing.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
