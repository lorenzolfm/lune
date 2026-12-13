# lune

The terminals of a worktree beside a sidebar of every project, on this machine
and on the others you watch, and what the agent in each terminal is doing.

[Website](https://lorenzolfm.github.io/lune/)

![lune: a sidebar of three projects, with the lune project's main worktree open in a fish shell](docs/media/lune.png)

- A **project** is a folder: the root of a clone that
  [`wt clone`](https://github.com/lorenzolfm/wt) made, which holds each of its
  worktrees, or a plain folder, whose one worktree is the folder itself.
- A **worktree** has a row in the sidebar once you open it. Its **terminals** are
  terminals of `lune-mux`, lune's own multiplexer, each running a shell or an
  agent (Claude Code, pi, Antigravity or Codex); a worktree can also hold diff
  review views.
- **luned**, lune's daemon, keeps the projects, their worktrees and their
  terminals, and watches the agents in them. It outlives `lune`, so the shells
  and agents keep running when you close it.
- luned can watch other machines over ssh, and an iPhone app reaches it over
  Tailscale.

## Install

lune builds with Nix, on `x86_64-linux`, `aarch64-linux` and `aarch64-darwin`.
The flake's default package holds `lune`, `luned` and `lune-mux`:

```sh
nix profile add github:lorenzolfm/lune
```

An older Nix, which knows no `nix profile add`, calls it `nix profile install`.

Or add `lune.packages.${system}.default` to your NixOS, nix-darwin or
home-manager configuration, with `github:lorenzolfm/lune` as the `lune` input.

lune calls these programs when it finds them on the `PATH`:

| Program | For |
| --- | --- |
| `git` | worktrees, branches and their status |
| `gh`, logged in | pull requests, issues and their checks |
| `zoxide` | the folders you work in, to open as projects |
| `eza` | listing a folder's contents |
| `claude`, `pi`, `agy`, `codex` | the agents a terminal runs; the one picked last in lune's menu or palette also answers its ask box, writes its briefs and the issues it files (with `agy` or `codex` picked, the ask box that runs lune's commands is `claude`'s, as nothing holds either to them; `codex` answers and writes without your `config.toml`, on its default model; no ship runs on `codex` yet) |
| `ssh` | watching another machine, which needs lune installed there too |

lune makes worktrees with [wt](https://github.com/lorenzolfm/wt)'s code, built
in, and never runs `wt`. You need it yourself for `wt clone`, which lays out a
clone with a folder per worktree, as lune expects of a project with several
worktrees.

## Run

```sh
lune                 # the worktree of this folder, or the one you used last
lune <project>       # that project; outside every project, one of that name made of this folder
lune start '#42'     # a worktree issue-42, with an agent told to tackle the issue
lune ask claude --chrome "<brief>"  # from an agent in lune: Claude Code does it beside you, and its answer comes back
lune --help          # every command
```

`lune` starts luned if none runs, and luned starts `lune-mux` when it needs a
terminal. Lune has four modes, shown on the status bar: **Normal** (lune has
the keys, in the sidebar and on views), **Insert** (the focused terminal has the
keys), **Locked** (per view: the program gets every key except `Ctrl g` and
`Super` chords) and **Visual** (selecting text in a terminal's scrollback).
`Esc` moves from Insert to Normal in the sidebar (opening it if collapsed, on
the row of the view you left), `Ctrl g` switches between Insert and Locked, and
`i`, `a` or `Enter` on a view (or `Enter` in the sidebar) returns to Insert (or
Locked) and snaps the scrollback to the bottom. In Insert, lune takes only
`Esc`, `Ctrl g`, `Ctrl v` (image paste), `Alt r` (dictation), `Alt u` (read
aloud) and `Super` chords. To send the program one `Esc` (to interrupt Claude
or leave vim's insert mode), press `Esc Esc` quickly: the second `Esc` within
300 ms goes to the view you just left and puts you back in Insert on it. Lock
the view with `Ctrl g` when the program needs every `Esc`. In Normal, `Ctrl w
h/j/k/l` and `Ctrl h/j/k/l` move between views and the sidebar, `s` opens flash labels (a plain label on a worktree or view row shows
it on the right and keeps the focus in the sidebar in Normal, a plain label on
a tile on the right focuses that tile in Normal, a plain label on a folded
project unfolds it and stops on the row, and a Shift label jumps straight into
Insert or Locked), and `Space` opens the which-key command menu from the
sidebar, a view, the review view, the diff panel or the log window. In Normal on
a terminal view, a cursor moves through the screen and scrollback with
`h/j/k/l`, `w/b`, `Ctrl u`/`Ctrl d`, `gg`/`G`, `/` (`n`/`N`), and `S` (text
flash on screen); `v`/`V` enter Visual by character or line, `y` copies the
selection over OSC52 and returns to Normal, and `Esc` leaves Visual. In the
sidebar, a click shows the row on the right and keeps the focus in the sidebar
in Normal, `Enter`, `i` or `a` shows the row and enters Insert (or Locked),
`za` (or `h`/`l`) folds and unfolds rows, and `?` lists every key.
`Super k` opens the two-step command palette — both share the same domain-first
commands (`Terminal`, `Worktree`, `Project`, `Ship`, `Review`, `Ask`, `Issue`,
`Agent`, `Brief`, `Machine`, `Forward`, `Git`, `Voice`, `Layout`, `Log`,
`Quit`). `Super j` and `Super o` jump directly to worktrees and projects,
`Space c s` switches agents and `Space l c` collapses the sidebar.

A worktree's views sit in tabs, and each tab holds its own split of panes.
`Terminal` › `Split` (`Space t s`) opens a shell in a pane beside the focused
view, and `Terminal` › `Tab` (`Space t t`) opens one in a new tab after the
current one. A split with no room left says so in a notice; it never opens a
tab instead. `Agent` › `New`, briefs, flow steps and `lune start` open a new
tab, and a brief or a flow step leaves the tab you are on in front. The tab
bar on top of the views shows one entry per tab, named for its focused view
with a pane count when it holds more than one; a click switches to it, and so
do `g t` and `g T` in Normal on a view. `Ctrl w h/j/k/l` moves only between the
panes of the tab shown. Closing a tab's last view closes the tab and shows the
next one (the one before when it was last). `Layout` › `Show as tabs` puts each
view in a tab of its own, and `Show as panes` gathers them all into one tab.

Notices pop up as toasts in the top-right corner of the views. Info fades after
3 seconds, warnings after 10 and errors after 15; `x` in the sidebar (or
`Log` › `Dismiss notice`) dismisses the newest sooner. `Log` › `Open` shows
every notice of this lune, faded ones too, newest first, and `Log` › `Yank`
copies the one under the cursor, or the whole log when the window is closed.

### The menu bar and system tray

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

To have it start at login with nix-darwin:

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

To have it start at login with a systemd user unit on NixOS:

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

launchd and systemd start the tray again when it fails, but not after "Quit the
tray"; `KillMode=process` keeps quitting or restarting the tray from taking down
luned, its terminals, or Ghostty windows it opened. The tray starts luned when
none runs, and that luned keeps the tray's environment, so give the unit the
`PATH` your shell has: under launchd or a NixOS user unit alone it finds none of
`git`, `gh`, `ghostty`, `hyprctl` or the agents. Starting with
`graphical-session.target` gives luned and its terminals the session's
`WAYLAND_DISPLAY` and `HYPRLAND_INSTANCE_SIGNATURE`, and the tray also finds
them in `$XDG_RUNTIME_DIR` when unset.

[`skills/lune/SKILL.md`](skills/lune/SKILL.md) teaches an agent the `lune`
commands, and is the best tour of what they do.

## Develop

```sh
nix develop          # the pinned toolchain, and `dev`
dev help             # every recipe
dev install          # build this checkout into ~/.cargo/bin, and end luned for lune to start yours
dev test             # the tests, on nextest
dev clippy && dev lint
```

Dev builds keep line tables, so panics and backtraces name the file and line,
but no local variables. For a debugger, the `debugger` profile builds with full
debuginfo into `target/debugger/`:
`cargo build --profile debugger -p lune -p luned -p lune-mux` in `nix develop`
for the binaries, and `dev test --cargo-profile debugger` for the tests.

Plain `cargo` outside `nix develop` fails: the build needs libghostty-vt and
the speech libraries the shell provides. The iPhone app builds on a Mac with
`dev ios`.

[`docs/architecture.md`](docs/architecture.md) says which process and crate
does what. `vhs docs/media/lune.tape` records the screenshot above again (with
`fish` as your login shell).

## License

[MIT](LICENSE)
