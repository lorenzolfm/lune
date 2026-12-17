# Menu bar and system tray

`lune tray` puts a moon in the macOS menu bar or a Linux StatusNotifierItem
tray (such as Waybar's `tray` module), with a count of the agents and commands
that wait on you beside it, and `⊘` while luned does not answer. Its menu holds
the sidebar's worktrees, the ones that need you on top, each with its views in
a submenu, marked and named as the sidebar marks and names them. A click takes
the lune that is open to that worktree or view and raises its window, or opens
a new `lune` window in your configured or auto-detected terminal when none is
open.

On Linux, the tray publishes a StatusNotifierItem over D-Bus, renders the moon
and badge into a 20 px pixmap, and sets `NeedsAttention` while anything waits
or luned is out of reach (which Waybar exposes as `#tray .needs-attention`). It
waits for a tray host to appear and registers again after the bar restarts, so
it does not need to start after Waybar.

## Terminal providers and `[tray]` configuration

When no terminal is explicitly configured, `lune tray` checks `LUNE_TERMINAL`,
then `TERMINAL`, and then auto-detects installed terminals in priority order:

- **Linux**: Ghostty (`ghostty`), Kitty (`kitty`), WezTerm (`wezterm`),
  Alacritty (`alacritty`), Foot (`foot`).
- **macOS**: Ghostty (`com.mitchellh.ghostty`), Kitty (`net.kovidgoyal.kitty`),
  WezTerm (`com.github.wez.wezterm`), Alacritty (`org.alacritty`), iTerm2
  (`com.googlecode.iterm2`), Terminal.app (`com.apple.Terminal`).

You can override terminal launching and window focusing in
`$XDG_CONFIG_HOME/lune/config.toml` (or `~/.config/lune/config.toml`):

```toml
[tray]
terminal = "kitty"                         # built-in profile name or custom executable
macos_bundle_id = "net.kovidgoyal.kitty"   # optional macOS bundle ID for open/notifications
# launch_command = 'kitty --directory "$LUNE_DIR" "$LUNE_BIN"' # optional shell hook ($LUNE_BIN, $LUNE_DIR)
# focus_command = 'swaymsg "[title=\"$LUNE_WINDOW_TITLE\"] focus"' # optional shell hook ($LUNE_WINDOW_TITLE)
```

Built-in terminals are launched directly with `Command::new` without shell
interpolation; `launch_command` and `focus_command` run only when explicitly
configured.

## Window focusing on Linux and macOS

When an open `lune` window is already listening, clicking a tray entry moves it
to the chosen worktree or view and raises its window:

- **Linux**: checks `[tray].focus_command` first, then tries Hyprland
  (`hyprctl`), Sway (`swaymsg`), Niri (`niri msg`), and X11 (`wmctrl` or
  `xdotool`) in that order.
- **macOS**: checks `[tray].focus_command` first, then activates the resolved
  terminal bundle ID (used for both tray clicks and `terminal-notifier`
  notifications).

## Error feedback and daemon recovery

If launching a terminal, focusing a window, or waiting for `lune` to start
(15 s timeout) fails, or if a launched terminal exits non-zero, the tray
surfaces the failure in two ways:

- A transient `Error: …` line with a clickable **Clear error** item at the top
  of the tray menu.
- A desktop notification (`org.freedesktop.Notifications` on Linux,
  `terminal-notifier` on macOS).

While `luned` is unreachable, stale worktrees are shown as disabled read-only
items and the menu provides a clickable **Retry connection** action that wakes
the reconnect loop immediately.

## Start at login with nix-darwin (`launchd`)

```nix
launchd.user.agents.lune-tray = {
  path = [ config.environment.systemPath ];
  serviceConfig = {
    ProgramArguments = [ "${lune.packages.${pkgs.system}.default}/bin/lune" "tray" ];
    RunAtLoad = true;
    KeepAlive.SuccessfulExit = false;
  };
};
```

## Start at login with NixOS (`systemd`)

```ini
[Unit]
Description=lune system tray
Requires=dbus.socket
After=dbus.socket graphical-session.target
StartLimitIntervalSec=0

[Service]
Environment=PATH=/home/you/.nix-profile/bin:/run/current-system/sw/bin
ExecStart=%h/.nix-profile/bin/lune tray
KillMode=process
Restart=on-failure
RestartSec=5

[Install]
WantedBy=graphical-session.target
```

## Notes

`launchd` and `systemd` start the tray again when it fails, but not after "Quit
the tray"; `KillMode=process` keeps quitting or restarting the tray from taking
down luned, its terminals, or Ghostty windows it opened.

The tray starts luned when none runs, and that luned keeps the tray's
environment, so give the unit the `PATH` your shell has: under `launchd` or a
NixOS user unit alone it finds none of `git`, `gh`, `ghostty`, `hyprctl` or the
agents. Starting with `graphical-session.target` gives luned and its terminals
the session's `WAYLAND_DISPLAY` and `HYPRLAND_INSTANCE_SIGNATURE`, and the tray
also finds them in `$XDG_RUNTIME_DIR` when unset.
