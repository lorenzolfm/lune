Output /tmp/lune-vhs-diff-findings.gif

Require lune
Require git
Require lune-media-harness

Set Shell "bash"
Set FontFamily "JetBrainsMono Nerd Font"
Set FontSize 16
Set Width 1400
Set Height 760
Set Padding 20
Set Theme { "name": "Moonlight", "background": "#1c1b29", "foreground": "#e2e0ef", "cursor": "#c6a7ff", "black": "#1c1b29", "red": "#ff8fa3", "green": "#a8e6a3", "yellow": "#f7d88b", "blue": "#8cb4ff", "magenta": "#c6a7ff", "cyan": "#86e1fc", "white": "#e2e0ef", "brightBlack": "#4c486a", "brightRed": "#ff8fa3", "brightGreen": "#a8e6a3", "brightYellow": "#f7d88b", "brightBlue": "#8cb4ff", "brightMagenta": "#c6a7ff", "brightCyan": "#86e1fc", "brightWhite": "#e2e0ef" }

Hide
Type@1ms `set -euo pipefail; repo="$PWD"; eval "$(lune-media-harness init "$repo")"; lune-media-harness seed-diff-findings "$LUNE_MEDIA_DEMO"; trap 'lune-media-harness cleanup "$LUNE_MEDIA_DEMO"' EXIT; printf 'demo-%s\n' ready` Enter
Wait+Screen@25s /demo-ready/
Type@1ms `cd "$HOME/code/lune"; printf '\033[3J\033[H\033[2J'; SSH_TTY=1 lune; lune-media-harness cleanup "$LUNE_MEDIA_DEMO"; trap - EXIT; printf 'demo-%s\n' done` Enter
Wait+Screen@15s /projects/
Sleep 500ms
Escape
Sleep 200ms
Type " rh"
Sleep 400ms
Enter
Wait+Screen@10s /findings/
Sleep 300ms
Type " rp"
Sleep 600ms
Show
Sleep 500ms
Screenshot docs/media/diff-findings.png
Sleep 200ms
Hide
Escape
Wait+Screen@5s / NORMAL /
Space
Wait+Screen@5s / q  Quit/
Type "q"
Wait+Screen@15s /demo-done/
