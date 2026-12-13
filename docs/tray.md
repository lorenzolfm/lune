# Menu bar and system tray

`lune tray` puts a moon in the macOS menu bar or a Linux StatusNotifierItem
tray (such as Waybar's `tray` module), with a count of the agents and commands
that wait on you beside it, and `⊘` while luned does not answer. Its menu holds
the sidebar's worktrees, the ones that need you on top, each with its views in
a submenu, marked and named as the sidebar marks and names them. A click takes
the lune that is open to that worktree or view and raises its window (Ghostty
on macOS, `hyprctl` on Hyprland), or opens Ghostty on a new lune when none is
open.

On Linux, the tray publishes a StatusNotifierItem over D-Bus, renders the moon
and badge into a 20 px pixmap, and sets `NeedsAttention` while anything waits
or luned is out of reach (which Waybar exposes as `#tray .needs-attention`). It
waits for a tray host to appear and registers again after the bar restarts, so
it does not need to start after Waybar.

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
