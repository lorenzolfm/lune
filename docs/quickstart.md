# Quickstart

Four short recipes to get running with `lune`. Every command below works in both
plain `git clone` repositories and `wt clone` repositories (you do not need `wt`
installed). Run `lune doctor` first if you want to check that `git`, `gh` and
your agent CLIs (`claude`, `pi`, `agy` or `codex`) are on your `PATH`.

- [Your first multi-agent session](#your-first-multi-agent-session)
- [Shipping an issue](#shipping-an-issue)
- [Reviewing a pull request](#reviewing-a-pull-request)
- [Migrating from tmux, Zellij, or Conductor](#migrating-from-tmux-zellij-or-conductor)

## Your first multi-agent session

Open `lune` inside any repository:

```sh
cd ~/code/my-repo
lune
```

`lune` starts `luned` (the daemon) in the background if it is not already
running, and `luned` starts `lune-mux` (the multiplexer) to host your
terminals. You start in **Insert** mode inside a terminal of the current
worktree, with the sidebar on the left.

Start parallel agents in separate worktrees so they never edit each other's
files — either from another shell or from inside `lune`:

```sh
lune start '#42'
lune start '#43'
```

Quote `'#42'` so your shell does not treat `#` as a comment. Each command creates
its own worktree (`issue-42`, `issue-43`), adds a row under the project in the
sidebar, and starts an agent told to tackle the issue. Pass `--harness
<claude|pi|agy|codex>` to pick an agent for that run, or open the **Issue** menu
with `Space i` (`Space i l` to tackle a GitHub or Linear issue link).

Move around without touching the mouse:

- `Esc` leaves **Insert** mode and moves focus to the sidebar in **Normal**
  mode.
- `s` opens flash labels across the sidebar and panes; type a label to focus a
  worktree or pane (hold `Shift` on the label to jump straight into **Insert**).
- `1`–`6` switch sidebar tabs (**Work**, **Flows**, **Reviews**, **Dashboard**,
  **Orchestrators** and **Inbox**).
- `Esc Esc` (pressed quickly) sends a single `Esc` to the focused agent or
  editor and keeps you in **Insert** mode.
- `Alt l` locks the current terminal view so every key — including `Esc` — goes
  straight to the program inside it; press `Alt l` again to unlock.
- `Space k o` opens **Talk**, a persistent Claude Code conversation with lune's
  own agent that briefs you on what ran, what needs you and what is next.
- `lune journal --since 2h` prints a chronological log of recent events across
  this machine and any remote machines you watch.

Closing `lune` leaves `luned` and `lune-mux` running, so your shells and agents
keep going until you open `lune` again.

## Shipping an issue

A ship flow takes an issue through implement, review, CI fixes, rebase and
merge in its own worktree:

```sh
lune start --ship '#42'
```

`lune start --ship` works with a GitHub issue number (`'#42'`), a GitHub or
Linear issue link, or a pull request link. It opens a draft pull request while
review runs, marks it ready once land begins, watches CI, fixes failures,
rebases, merges and cleans up the worktree after merge.

Useful flags when queueing several ships at once:

- `--effort <low|medium|high|xhigh|max>` sets the reasoning effort for every
  stage of that run.
- `--hold "wait for design sign-off"` stops the flow before land in a `held`
  state until you release it with `Space s n` (`lune flow advance`).
- `--land-after '#41'` (pull request number, PR URL, or worktree dir) holds
  land until pull request `#41` merges.
- `--start-after '#41'` (pull request number, PR URL, or worktree dir) keeps
  the flow queued with no agent running until pull request `#41` merges, then
  starts on the updated base branch.

Track and steer running ships:

- `Space l b` opens the **Board** (columns for **Up next**, **Building**,
  **Review**, **Landing** and **Done today**). Use `h`/`l` and `j`/`k` to move,
  `J`/`K` to reorder queued or landing priority, and `Enter` to jump into a
  flow's worktree. Press `Tab` on the Board for the **Dependencies** graph.
- `Space s` opens the **Ship** menu on the focused worktree or selected Board
  card to pause (`Space s z`), resume (`Space s r`), take over (`Space s o`),
  retry (`Space s t`), skip (`Space s s`) or advance a held flow (`Space s n`).
- `Space k o` opens **Talk** for a spoken or written brief of what landed and
  what stopped to ask for you, or run `lune journal --since 2h` from any shell.

## Reviewing a pull request

Run an unattended multi-skill audit on any open pull request — yours or someone
else's:

```sh
lune review https://github.com/owner/repo/pull/7
```

You can also start a review inside `lune` with `Space r l` (**Review** › **From
link…**) or by pasting a PR link into the sidebar and pressing `r`.

`lune review` checks out the PR in a worktree synced to its head commit, runs
each configured review skill, and triages the results into a **Findings** view
without editing the worktree or posting anything to GitHub:

- `Space r f` (or `o` in the sidebar) opens **Findings** to check off items,
  edit drafts, jump to diff lines, run fixes on your own PR, or file follow-up
  issues.
- `Space r d` opens the split or unified diff viewer; `Space r p` (or `D` in the
  sidebar) toggles a live diff panel beside your terminal.
- `lune review --post https://github.com/owner/repo/pull/7` (or `Space r c` in
  the TUI) confirms and posts your selected findings as a single GitHub review.
- `lune review --ack https://github.com/owner/repo/pull/7` (or `Space r a`)
  confirms and posts an `ACK` or `utACK` with the reviewed head SHA.

After you post a review on someone else's PR, `luned` watches the PR and runs
follow-up cycles after author updates, drafting replies or an ACK in
**Findings**. Use `Space r u` (**Review** › **Unwatch**) to stop watching it.

## Migrating from tmux, Zellij, or Conductor

### Coming from tmux or Zellij

`lune` replaces the session/window/pane layer with two local processes:

- **`luned`** keeps your projects, worktrees, agent statuses, ship flows and
  remote SSH bridges (`lune ssh <destination>`).
- **`lune-mux`** holds the pseudoterminals (PTYs). Because both outlive the
  `lune` UI, closing `lune` is like detaching from a tmux or Zellij session —
  running `lune` again reattaches with every shell and agent intact.

Common bindings map cleanly:

| Task | `lune` |
| --- | --- |
| Leave terminal input for navigation | `Esc` (Insert → Normal in sidebar) |
| Return to terminal input | `i`, `a` or `Enter` |
| Send `Esc` to vim or an agent | `Esc Esc` (or `Alt l` to lock the view) |
| New tab in current worktree | `Space t t` (`g t` / `g T` to switch tabs) |
| Split pane beside / right / down | `Space t s`, `Space t v` (`Ctrl w v`), `Space t x` (`Ctrl w s`) |
| Move between panes and sidebar | `Ctrl w h/j/k/l` or `Ctrl h/j/k/l` |
| Zoom / unzoom focused pane | `Ctrl w z` (or `Space l z`) |
| Swap or resize panes | `Ctrl w H/J/K/L`, `Ctrl w >/<`, `Ctrl w +/-` |
| Scrollback and copy | `Esc` then `Ctrl l` (or `Ctrl w l`) to focus the terminal in Normal, then `h/j/k/l`, `Ctrl u`/`Ctrl d`, `/`, `v`/`V` + `y` |
| Close view, worktree or project | `d d` in the sidebar |

If you prefer no single-key Normal-mode shortcuts, set `single_key_shortcuts =
"alt"` or `"disabled"` under `[keys]` in `~/.config/lune/config.toml` (see
[Single-key shortcuts](../README.md#single-key-shortcuts)).

### Coming from Conductor (or manual git worktrees)

Like Conductor, `lune` gives every task its own git worktree and coding agent,
but lives in your terminal, works over SSH (`lune ssh <destination>`), and needs
no per-repo config file:

- **Standard `git clone` repositories**: `lune` uses `git` directly and stores
  the worktrees it creates in `$XDG_DATA_HOME/lune/worktrees`
  (`~/.local/share/lune/worktrees` by default). You do not need to re-clone or
  install `wt`.
- **`wt clone` repositories**: `lune` embeds
  [`wt`](https://github.com/lorenzolfm/wt)'s worktree logic and manages sibling
  worktree folders inside the clone root automatically.
- **Starting and cleaning up**: use `lune start '#42'`, `lune start feat/branch`,
  or `Space i` to spin up isolated worktrees, and `lune prune` to review and
  delete worktrees whose pull requests have merged (ship flows clean up their
  own worktrees automatically after merge).

See [`README.md`](../README.md) for the full command and keybinding reference,
and [`docs/architecture.md`](architecture.md) for how `lune`, `luned` and
`lune-mux` fit together.
