# Reproducible demo recording for swarmtop (https://github.com/charmbracelet/vhs)
# Run from the repository root after `cargo build --release --locked`:
#   vhs docs/demo.tape

Output docs/demo.gif
Output docs/demo.mp4

Set Shell "bash"
Set FontFamily "Menlo"
Set FontSize 14
Set LineHeight 1.0
Set Width 1580
Set Height 670
Set Padding 10
Set Margin 16
Set MarginFill "#0b0d12"
Set BorderRadius 12
Set WindowBar Colorful
Set WindowBarSize 36
Set Framerate 24
Set TypingSpeed 45ms
Set Theme { "name": "swarmtop-btop", "black": "#12141a", "red": "#eb6f92", "green": "#70d684", "yellow": "#f6c177", "blue": "#64b4ff", "magenta": "#c678dd", "cyan": "#74c7ec", "white": "#e0e4ee", "brightBlack": "#485268", "brightRed": "#eb5757", "brightGreen": "#70d684", "brightYellow": "#ffb84d", "brightBlue": "#74c7ec", "brightMagenta": "#c678dd", "brightCyan": "#56b6c2", "brightWhite": "#ffffff", "background": "#12141a", "foreground": "#e0e4ee", "selection": "#2e3e5c", "cursor": "#64b4ff" }

Hide
Type 'export PATH="$PWD/target/release:$PATH"'
Enter
Type 'export XDG_CONFIG_HOME="$(mktemp -d)"'
Enter
Type `trap 'rm -rf "$XDG_CONFIG_HOME"' EXIT`
Enter
Type "swarmtop --demo"
Enter
Sleep 600ms
Show

# 1. Hero overview: all 4 agents, nested subagents, quotas, tokens/USD, orphan ports, MCP, pending approval
Sleep 2.6s

# 2. Navigate to Claude Code session and inspect active subagent
Down
Sleep 350ms
Down
Sleep 1.2s
Down
Sleep 1.3s
Up
Sleep 350ms

# 3. Switch inline detail tabs: Timeline -> Chat -> Files -> Peek
Type "l"
Sleep 1.2s
Type "l"
Sleep 1.2s
Type "f"
Sleep 1.2s
Type "p"
Sleep 500ms

# 4. Toggle completed subagents, cycle sorts (mem & ctx%), and live filter
Type "d"
Sleep 1.1s
Type "d"
Sleep 500ms

Type "s"
Sleep 350ms
Type "s"
Sleep 1.1s
Type "s"
Sleep 1.1s
Type "s"
Sleep 350ms
Type "s"
Sleep 500ms

Type "/"
Sleep 250ms
Type@70ms "ironmill"
Sleep 300ms
Enter
Sleep 1.3s
Escape
Sleep 700ms

# 5. Panel toggles modal & live theme preview across dark and light palettes
Type "v"
Sleep 1.1s
Escape
Sleep 350ms

Type "t"
Sleep 550ms
Down
Sleep 700ms
Down
Sleep 700ms
Down
Sleep 750ms
Down
Sleep 700ms
Down
Sleep 700ms
Down
Sleep 850ms
Escape

# 6. Return cleanly to the default btop overview for a seamless loop
Sleep 1.2s

Hide
Type "q"
Sleep 300ms
