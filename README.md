# lune

[![Build status](https://garimpo-hooks.lorenzo.sh/badges/lune.svg)](https://github.com/lorenzolfm/lune/commits/main)

The terminals of a worktree beside a sidebar of every project, on this machine
and on the others you watch, and what the agent in each terminal is doing.

[Website](https://lune.lorenzo.sh)

![lune: a sidebar of three projects, with the lune project's main worktree open in a fish shell](docs/media/lune.png)

- A **project** is a folder: the root of a clone that
  [`wt clone`](https://github.com/lorenzolfm/wt) or `git clone` made, which holds
  each of its worktrees, or a plain folder, whose one worktree is the folder itself.
- A **worktree** has a row in the sidebar once you open it. Its **terminals** are
  terminals of `lune-mux`, lune's own multiplexer, each running a shell or an
  agent (Claude Code, pi, Antigravity or Codex); a worktree can also hold diff
  review views.
- **luned**, lune's daemon, keeps the projects, their worktrees and their
  terminals, and watches the agents in them. It outlives `lune`, so the shells
  and agents keep running when you close it.
- luned can watch other machines over ssh, and an iPhone app reaches it over
  Tailscale.

## Capabilities

- **Talk**: `Talk` › `Open` (`Space k o`, or the Talk project at the top of
  the sidebar) is one lasting Claude Code conversation with lune's own agent.
  Ask it to "brief me" (it does on its own after 4 hours away) for what was
  done, what needs you and what's next, then drill in and give orders: it runs
  `lune flow`, `lune start` and `lune ask --to` under the `lune-talk` skill
  (`skills/lune-talk/`). lune resumes its one session across restarts;
  `Talk` › `New` (`Space k n`) starts a fresh one seeded with the last.
  Talk by voice: in Talk, `Alt r` sends what you said when you stop, and with
  `Talk` › `Speak answers` (`Space k s`) on, each answer is read aloud as it
  finishes, without its links and long ids. Talk's agent is told so on every
  turn and answers for listening: short, the most important thing first. A
  long answer is cut off after about 55 seconds at normal speed with "the rest
  is on screen". A key in Talk, or `Alt r`, stops the reading. `Talk` › `Hands-free`
  (`Space k h`) talks back and forth with no keys, whatever view is on screen:
  the lune that reads aloud listens, sends what you said to Talk when you stop,
  closes the mic while Talk works, and listens again once its answer is read.
  The status bar says listening, thinking or speaking. Say "stop" or "quiet" to
  stop a reading, and "stop listening" to turn it off. `Talk` › `Interrupt
  reading` (`Space k i`, on by default on macOS where voice processing echo
  cancellation is available, off elsewhere) lets you speak over a reading to
  stop it and send what you say as the next turn.
- **Sidebar sections**: a tab strip splits the sidebar into Work (the tree),
  Flows (every flow by needs you, running, landing and done today), Reviews
  (what `lune review` reviewed, by what is next for it), Dashboard and
  Orchestrators. Keys `1`–`5` pick a tab, and a count says how many need you.
- **Dashboard**: `Layout` › `Dashboard` (`Space l d`) ranks six sections by
  urgency — Needs you, Flows, Agents, Pull requests, Usage (quota meters with
  pace markers and spend by project) and Machines (CPU/memory meters and 3m
  sparkline) — with each item shown once, `Tab` / `Shift Tab` between sections,
  `j`/`k` and `PgUp`/`PgDn` to move and scroll, and `Enter` to open an item or
  unfold `+ N` rows. On an automation, `Enter` shows its details and recent
  runs, `p` pauses or resumes it and `x` runs it now.
- **Board**: `Layout` › `Board` (`Space l b`) shows every ship flow as a card in
  the column it is in, in a tab of its own at full size: Up next, Building,
  Review, Landing and Done today. Up next numbers the queued flows, with the
  overnight queue after them; Landing numbers each repository's own line and
  says which card holds the landing turn; Done today keeps what landed today
  after its worktree is gone. A card says its title, its project and agent, what
  it is doing and for how long, and what it waits for. One that needs you or is
  paused stays where it stopped, stands out with its reason, and the header
  counts how many need you. `h`/`l` and `j`/`k` or the arrows move between
  columns and cards, the wheel scrolls the column under the pointer, and the
  selected card marks what goes before it (`↑`) and what waits on it (`↓`).
  `J`/`K`, `Shift ↓`/`Shift ↑` or a drag moves a card in Up next and Landing,
  where the order is the priority: a move never takes the landing turn from the
  card that holds it, and each machine orders its own flows. `Enter` or a double
  click goes to the flow's worktree, or opens the pull request of a done card,
  and `Space s` acts on the selected card. The board follows the sidebar's
  project filter, shrinks empty columns first, and scrolls sideways where the
  columns still don't fit. Opening it again goes to the one that is open. Asked
  for in a worktree that ships, it opens in one beside it that doesn't, so it is
  still there once the ship lands.
- **Dependencies**: `Tab` on the Board, or `Layout` › `Dependencies`
  (`Space l g`), charts which ship flows wait on which, with the same flow
  selected. It reads from left to right: a solid line (`━━▶`) leads to a flow
  that starts after another, and a dashed one (`╌╌▶`) to a flow that lands after
  it. Each node says the flow's number, column, title, project and what it is
  doing. A pull request that no flow here owns has a node of its own, which
  every flow that waits on it shares, on any machine. A flow that needs you
  stands out, and everything behind it says which one holds it up. Those chains
  come first, then the longest, and the flows that wait on nothing are listed
  below. The selected node lights the whole path before and after it and dims
  the rest. `h`/`l` go along a chain, `j`/`k` between branches, chains and the
  list, and `Enter`, a double click and `Space s` do what they do on the Board.
  A chain with more steps than fit scrolls sideways, and a pane with no room for
  three steps side by side draws an indented tree with the same two lines.
- **Setting what waits on what**: on the Board and on Dependencies, press `a` on
  a queued flow, move to another one, and press `Enter`: the first starts once
  the second lands. `A` does the same for landing, until the flow is landing.
  A flow that leaves its pull request open is waited on by that pull request.
  The bottom line says in words what `Enter` will do, or why it can't, and `Esc`
  sets nothing. `x` ends a wait, and asks which one when a flow has both. A wait
  that would close a circle is refused, and one that luned refuses goes back
  with a toast. `Space s A` and `Space s L` still take a typed `#N` or a pull
  request link.
- **Status bar**: the bottom line tells you about the view you are on (its
  project, worktree, branch, pull request and agent), the machine's hardware,
  and how much of each AI subscription you have used: the focused agent's
  limits first, then every other harness in use under its icon, each window
  with the time until it resets.
- **Pull request reviews and follow-ups**: `lune review` (or `Review` › `From
  link…`, `Space r l`) runs multi-skill audits and triages them into a
  `Findings` view (`Review` › `Findings`, `Space r f`, or `o` in the sidebar) to
  run fixes on your own PRs or post comments on others' (`lune review --post`),
  plus `ACK`/`utACK` (`Review` › `ACK`, `Space r a`, or `lune review --ack`).
  After you post a review on someone else's PR, luned watches it (`Review` ›
  `Unwatch`, `Space r u`) and runs follow-up cycles after author activity,
  tracking your threads and drafting replies or an ACK.
- **Diff view and live diff panel**: `Review` › `Diff` (`Space r d`) opens a
  split or unified diff view powered by `lune-diff`, with word-level emphasis,
  syntax highlighting and connector ribbons. `Review` › `Diff panel` (`Space r
  p`, or `D` in the sidebar) opens a live side panel that watches the worktree's
  changes.
- **Ship flows**: `Ship` (`Space s`), `lune start --ship` and `lune flow` run
  worktree flows through implement, review, CI-fix, rebase and merge stages,
  unattended or interactive, with pause, takeover, retry and skip controls.
  A ship shows its log from start to landing: what each step prints, and
  between steps its place in line, CI, rebases and pauses. The log stays in one
  view and comes back with what it said after a restart.
  An unattended flow that implements a prompt on a branch without a pull
  request opens it as a draft, so CI waits for the review, and marks it ready
  for review once land starts. A draft the flow did not open still pauses land.
  Pass `--hold ["<why>"]` on `lune start --ship` or `lune flow start` to stop
  before land as `held` (no agent, timers, or landing turn) until `lune flow
  advance` (or `Space s n`), or `--land-after <PR URL | #N | worktree dir>` to
  release automatically once that PR merges or flow lands and pause if it closes
  unmerged or aborts.
  After a merge, luned removes the linked worktree, its local branch and its
  sidebar row, clearing ignored build caches such as `target/` with
  `CACHEDIR.TAG`, `node_modules`, `.direnv` and Nix `result` links. It keeps
  changed or occupied worktrees, including those with other ignored local files
  or a terminal running a command.
  Flows run on `claude`, `pi`, `agy` and `codex`. `[running_flows]`
  in `config.toml` caps how many run at once on the machine (`machine_max`)
  and in one project (`project_max`); flows past a cap wait, `queued`.
  Each machine keeps its flows in one order, and the place is the priority: it
  decides which queued flow starts next and which pull request of a repository
  lands next. New flows go last. In the Flows section, `Up next` numbers the
  queued flows and says what each waits for; `v`, then `J`/`K`, moves one, and
  `Space s f` moves it to the top. `lune flow move --first`, `--last` or
  `--before <worktree dir>` does the same, and `--first` on a start puts the new
  flow on top. On the Board, `J`/`K` or a drag moves queued and landing flows.
  A move never stops a running step.
  Pass `--start-after <PR URL | #N | worktree dir>` on a start, or `lune flow
  hold --start-after` on a queued flow (`Space s A`, or `a` on the Board and
  Dependencies), to keep it queued until
  that pull request merges or that flow lands. It takes no slot while it waits,
  starts on the new base branch, and pauses if the target closes unmerged or
  aborts.
- **Journal**: luned keeps one event per thing that matters, as flows starting,
  pausing and landing, pull requests opening, failing checks and merging,
  agents waiting on you and ending, and reviews and ACKs posted.
  `lune journal [--since 2h] [--kind <kind>…] [--json]` reads it, oldest first,
  from this machine and every other one reached.
- **Orchestrators**: `lune orchestrate <project>` and `lune orchestrate --main`
  start agents that keep projects shipping, paced by luned, and taught by the
  `lune-orchestrator` skill. Each pass wakes on a timer or sooner when a flow
  pauses, lands, finishes, or aborts, checks fail, a collaborator comments or
  reviews an open pull request, or a need is done, and lists what happened
  since the last delivered pass. A pass that comes due wakes one that sleeps.
  When a paced one ends, luned starts it again in the same place with the same
  harness and sends its brief, with a growing delay up to a fixed maximum of
  tries. After the last try, lune says so once and opens a need: press `Enter`
  on its row, or run the same command to start it again. One you stopped or
  closed stays stopped. They note each pass with
  `lune journal note`, and ask you for what only you can do with
  `lune needs "<what>" --do "<action>"`:
  said aloud once per cause, and shown in the Dashboard's Needs you, the tray
  and Talk's brief until `lune needs --done <id>`.
- **Remote SSH port forwarding**: `Forward` (`Space f`) and
  `lune forward <open|ls|ports|close>` list listening TCP ports inside remote
  terminals on demand, forward them to localhost over luned's ssh bridge, and
  open them in a browser or yank the local URL.
- **Local voice**: On-device dictation (`Alt r`) and read-aloud (`Alt u` or
  `lune say`), using local models that lune fetches on demand. Parakeet
  (English) is the default dictation model; [Dictation](#dictation) lets you
  switch to TinyASR (`en`, `es`, `it`, `pt`) in `config.toml`.
- **GitHub and Linear issues**: `lune start` and the `Issue` menu (`Space i`)
  accept `linear.app` issue links (shown as `ENG-123`) alongside GitHub issues
  to open a worktree and start an agent on it.
- **Flow titles**: A flow goes by its pull request's title, else by the title
  of the issue it started from, else by the first line of its prompt, else by
  its worktree's name. luned reads a GitHub issue's title through `gh`. For a
  Linear issue, it needs a Linear API key in `LINEAR_API_KEY`. Without one, the
  flow goes by its worktree's name until it has a pull request.
- **iPhone app**: The SwiftUI app (`ios/`) talks to luned over Tailscale.
  `Inbox` puts waiting agents first. `Work` lists projects and worktrees.
  `Flows` groups flows by state. Tap a flow to open its agent, or swipe left
  to pause, resume or take over when available. The Inbox and Flows badges
  count what waits on you. `Usage` shows subscription windows by harness,
  reset times and session costs. Tap the compose button (`Ask`) on any tab
  to open Chat. Choose Claude, agy, Codex or Pi for a chat or a new worktree
  agent, and optionally set model, reasoning effort, and permission mode when
  launching a worktree agent. Chat uses the selected CLI’s default model and
  has no project tools.
  Switch agents or machines from the title. Use the history menu to return
  to a recent conversation or open the shared Claude Talk brief. The phone
  keeps up to 24 recent chats in memory alongside the current one. Each
  shows up to 100 recent turns, with fewer for long replies. Update luned
  on the phone’s host and any remote host before using Chat.

## Install

Prebuilt binaries for `x86_64-linux`, `aarch64-linux` and `aarch64-darwin` ship
`lune`, `luned` and `lune-mux` together. They need:

- **macOS**: macOS 14 or newer, on Apple silicon.
- **Linux**: glibc 2.39 or newer (Ubuntu 24.04, Debian 13), `libstdc++` and
  ALSA's `libasound.so.2` (`libasound2t64` on Ubuntu and Debian, `alsa-lib` on
  Fedora and Arch).

On NixOS, or a system older than these, install with [Nix](#nix).

### Homebrew (macOS and Linux)

```sh
brew install lorenzolfm/tap/lune
```

### Install script (macOS and Linux)

```sh
curl -fsSL https://raw.githubusercontent.com/lorenzolfm/lune/main/install.sh | sh
```

This verifies the release archive against `SHA256SUMS`, checks that the binaries
run on your system, and installs `lune`, `luned` and `lune-mux` into
`~/.local/bin`. Pass `--prefix <dir>` or `--bin-dir <dir>` to install elsewhere,
or `--version vX.Y.Z` to pin a release:

```sh
curl -fsSL https://raw.githubusercontent.com/lorenzolfm/lune/main/install.sh | sh -s -- --prefix /opt/lune
```

### GitHub Releases

Download `lune-<version>-<target>.tar.gz` and `SHA256SUMS` from
[GitHub Releases](https://github.com/lorenzolfm/lune/releases/latest), verify
the checksum, and place `lune`, `luned` and `lune-mux` on your `PATH`:

```sh
sha256sum -c --ignore-missing SHA256SUMS
tar -xzf lune-<version>-<target>.tar.gz
```

On macOS without `sha256sum`, use `shasum -a 256` in its place.

To verify the build provenance attestation of a downloaded archive or
`SHA256SUMS` with the GitHub CLI:

```sh
gh attestation verify lune-<version>-<target>.tar.gz --repo lorenzolfm/lune
gh attestation verify SHA256SUMS --repo lorenzolfm/lune
```

### Nix

lune also builds with Nix, on `x86_64-linux`, `aarch64-linux` and
`aarch64-darwin`. The flake's default package holds `lune`, `luned` and
`lune-mux`:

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
| `eza` | listing a folder's contents, which without it lists plain names |
| `claude`, `pi`, `agy`, `codex` | the agents a terminal runs; the one picked last in lune's menu or palette also answers its ask box, writes its briefs and the issues it files (the ask box that runs lune's commands takes `claude` or `pi` only, as nothing holds `agy` or `codex` to them: with either picked it says so, and `Tab` switches; `codex` answers and writes without your `config.toml`, on its default model) |
| `ssh` | watching another machine, which needs lune installed there too |

lune makes worktrees with [wt](https://github.com/lorenzolfm/wt)'s code, built
in, and never runs `wt`. You need it yourself for `wt clone`, which lays out a
clone with a folder per worktree. In a clone `git clone` made, lune uses git
itself, and keeps the worktrees it makes in
`$XDG_DATA_HOME/lune/worktrees` (`~/.local/share/lune/worktrees` by default).

When Lune opens or resumes interactive Codex in a managed worktree, it can
supply folder trust for that launch. Lune defers to folder trust decisions in
the local user, selected profile, and system configuration files. When Lune
supplies trust, Codex 0.177.3 uses its embedded server for the session.

## Quickstart

See [`docs/quickstart.md`](docs/quickstart.md) for four short task-oriented
recipes:

- [**Your first multi-agent session**](docs/quickstart.md#your-first-multi-agent-session):
  start `lune`, run parallel agents in separate worktrees with `lune start '#42'`,
  navigate with `Esc`, `s` and `Space k o`, and check `lune journal --since 2h`.
- [**Shipping an issue**](docs/quickstart.md#shipping-an-issue): launch an
  unattended implement-review-land flow with `lune start --ship '#42'`, track it
  on the Board (`Space l b`), and steer it with `Space s`.
- [**Reviewing a pull request**](docs/quickstart.md#reviewing-a-pull-request):
  audit any PR with `lune review`, triage findings (`Space r f`), and post
  comments or `ACK`/`utACK`.
- [**Migrating from tmux, Zellij, or Conductor**](docs/quickstart.md#migrating-from-tmux-zellij-or-conductor):
  how `luned` and `lune-mux` map to tmux/Zellij sessions, tabs and panes, and
  how `lune` manages worktrees in both `git clone` and `wt clone` repositories.

## Local-first and privacy

`lune` runs entirely on your own machines with **zero cloud servers**, no
account and no telemetry.

- **Local processes and sockets**: `lune`, `luned` and `lune-mux` talk over
  local Unix sockets (`luned.sock`, `mux.sock`, `alerts.sock` and `voice.sock`)
  under `$XDG_RUNTIME_DIR/lune` (or `/tmp/lune-<uid>` / your macOS temp folder),
  which also holds `luned.log`.
- **Your own SSH bridges**: remote machines added with `lune ssh <destination>`
  connect directly over your own `ssh` (`ssh -T <destination> lune bridge`),
  including remote port forwarding.
- **Optional Tailscale access for the iPhone app**: when `tailscaled` is
  running and `HOME` is your account's own home directory (so isolated runs
  with an alternate `HOME` stay off the tailnet), `luned` listens on your
  tailnet address on port `7473`, admits only devices that Tailscale identifies
  as the same user and that you explicitly allowlist in your local `devices`
  file, and serves only a narrowed subset of RPCs.
- **Local state, worktrees and models**: projects, hosts, device allowlists,
  `lune.log`, journal entries (`journal.jsonl`), saved reviews and open needs
  stay on disk under `$XDG_STATE_HOME/lune` (`~/.local/state/lune` by default).
  Managed `git clone` worktrees live under `$XDG_DATA_HOME/lune/worktrees`
  (`~/.local/share/lune/worktrees` by default), and fetched voice models live
  under `$XDG_DATA_HOME/lune/models`.
- **On-device voice**: dictation (`Alt r`) and read-aloud (`Alt u`, `lune say`)
  run locally through `lune-voice` using SHA-256-pinned speech and TTS models
  downloaded on demand from Hugging Face; audio is never sent to a cloud speech
  API.
- **What leaves your machine**: code, diffs and agent transcripts leave your
  machine only when the agent CLIs you choose (`claude`, `pi`, `agy`, `codex`)
  talk directly to their configured AI providers, or when `git`, `gh` (and
  optional `LINEAR_API_KEY` lookups for Linear issue titles) talk directly to
  your configured hosts. If you opt in to iPhone push alerts via
  `[notifications.apns]` in `config.toml`, `luned` sends alert title/body and
  machine/terminal metadata directly to Apple Push Notification service
  (`api.push.apple.com`).

See [`docs/architecture.md`](docs/architecture.md) for the full process, socket
and state-file layout.

## Run

```sh
lune                 # the worktree of this folder, or the one you used last
lune <project>       # that project; outside every project, one of that name made of this folder
lune start '#42'     # a worktree issue-42, with an agent told to tackle the issue
lune ask claude --chrome "<brief>"  # from an agent in lune: Claude Code does it beside you, and its answer comes back
lune --help          # every command
```

`lune` starts luned if none runs, and luned starts `lune-mux` when it needs a
terminal.

### Reasoning effort in ship flows

Set `effort` on a stage in `~/.config/lune/config.toml` to choose how much
reasoning the agent uses. For example, this flow spends more effort on review
and leaves the harness default in place for CI fixes and rebases during land.

```toml
[flows.default]
stages = [
  { kind = "implement", effort = "medium" },
  { skills = ["correctness-review", "state-invariants-review"], effort = "high" },
  "land",
]
```

Use `lune start --ship --effort high '#42'` or `lune flow start --effort high`
to override every stage for one run. `lune flow status` shows the current
stage's effort. Resuming or retrying a step keeps its original setting, even
after you edit the configuration.

All four harnesses accept `low`, `medium`, `high`, `xhigh` and `max`. Pi also
accepts `off` and `minimal`, Antigravity accepts `none`, and Codex accepts
`none`, `minimal`, `ultra` and `persistent`. Lune checks the harness before
starting the flow. The chosen model may support fewer levels.

Update luned before using stage effort, including on remote machines. Older
daemons reject starts with `--effort` as missing the flow entry and cannot
read stages saved with an explicit effort.

### Harness order and quota fallback in ship flows

Set `[harnesses]` in `~/.config/lune/config.toml` to choose a ship's harness
by preference and quota, and move on automatically when one runs out:

```toml
[harnesses]
order = ["agy", "codex", "claude"]

[harnesses.leave_at_percent]
claude = 99
codex = 97
```

With no `order`, ship flows behave as before. `leave_at_percent` sets the
percentage of a quota window (1 to 100, default 100) at which lune treats a
harness as out.

- Starting a ship without `--harness` picks the first harness in `order` that
  is installed and has quota. `lune flow list` shows which harness was chosen,
  and why when it is not the first. If every installed harness is out, the flow
  waits for the earliest reset.
- Starting with `--harness <h>` uses that harness and waits on it if it runs
  out, unless `--fallback` is also passed (`lune start --ship --harness claude
  --fallback '#42'` or `lune flow start --harness claude --fallback`).
- When a step pauses for its agent's quota (`AgentQuotaLimited`), an eligible
  flow moves to the next harness in `order` that has quota at the same step,
  keeping its stage, pull request and work, and journals `flow_switched` with
  the reason. A fixed maximum of moves per step stops two harnesses from
  passing a flow back and forth.
- A flow does not move back to an earlier harness in the middle of a step, but
  a later step may use an earlier harness again once it has quota.
- Quota is read from the usage data `luned` already observes, matched to the
  model family the ship will use. Unknown quota counts as available; a quota
  refusal by the agent counts as out until its reset. Other failures, such as a
  refused login or a content filter, are never treated as quota.
- `lune flow list` and `lune info` show each harness's state (`available`,
  `out until ... UTC`, `unknown`, or `not installed`).

### Shared landing turns across machines

By default, each machine lands one pull request of a repository at a time among
its own flows. To share one landing turn per repository and base branch across
every machine shipping that repository, list the repository under `[landing]`
in `~/.config/lune/config.toml`:

```toml
[landing]
shared_turns = ["lorenzolfm/lune", "github.com/owner/other"]
```

Entries take `"owner/repo"` (on `github.com`), `"host/owner/repo"`, or an
`https://` repository URL. Off unless listed: lune never writes a ref to a
repository you have not added here, so forks and other people's repositories
stay untouched.

When a repository is listed, only the ship at the front of a machine's own line
asks for the shared turn (`refs/lune/landing/<base>` in the remote repository).
Waiting ships stay `in line` without pushing or marking a draft ready, and show
which machine and pull request hold the turn (or say so if the remote cannot be
reached). Once a ship holds the turn, it rebases onto the current base, pushes,
marks its draft ready if it opened one, runs CI, merges, and gives the turn
back. It also gives the turn back when it pauses, holds, fixes CI, aborts, or
is taken over, while batches on the holding machine still land together.
Before pushing, marking ready, or merging, the holder confirms it still owns
the ref; a machine that slept past its lease returns to `in line`, and a turn
survives a restart of `luned`.

Turn `shared_turns` on and update `lune` on every machine that ships the
repository: a machine running an older `luned`, or without the repository
listed, lands without waiting for the others.

### Cleaning up merged worktrees

When a ship flow lands, `luned` removes the merged worktree and its local
branch, and `lune prune` uses the same rule so the two never disagree. A merged
worktree stays if it has uncommitted changes, a commit that is not in the pull
request, an active terminal or view (the finished ship's own log view does not
count), or an ignored file that cannot be made again and differs from the main
worktree.

Ignored files do not keep a merged worktree when:

- They match a rebuildable pattern (below), sit inside a directory marked with a
  valid `CACHEDIR.TAG`, or are Nix `result` / `result-*` symlinks.
- They are identical to the file or symlink at the same path in the main
  worktree (such as a copied or symlinked `.env`).

Any other ignored file keeps the worktree, and `luned` logs only the files that
kept it. Kept merged worktrees are tried again automatically after `config.toml`
changes and when `luned` starts.

Configure the patterns under `[prune]` in `~/.config/lune/config.toml`:

```toml
[prune]
extra_rebuildable = [".pre-commit-config.yaml"]

[prune.projects.my-app]
rebuildable = ["test.db", "web/generated/"]
```

- `rebuildable` replaces the built-in default list when set (an empty list `[]`
  disables the default patterns, leaving `CACHEDIR.TAG`, Nix `result` links, and
  main-worktree matches active).
- `extra_rebuildable` adds patterns for every project on top of `rebuildable`.
- `[prune.projects.<project>].rebuildable` adds patterns for one project, keyed
  by the repository's folder name.

Patterns follow `.gitignore` matching: `*` and `?` match within one path
segment, `**` matches zero or more segments, a trailing `/` (or `/**`) matches
directories only, and a leading or internal `/` anchors the pattern to the
worktree root. Negation (`!`) is not supported.

Default `rebuildable` patterns:

`.DS_Store`, `.astro/`, `.build/`, `.cache/`, `.coverage`, `.direnv/`,
`.eslintcache`, `.gradle/`, `.mypy_cache/`, `.next/`, `.nox/`, `.nuxt/`,
`.output/`, `.parcel-cache/`, `.pnpm-store/`, `.pytest_cache/`, `.ruff_cache/`,
`.svelte-kit/`, `.tox/`, `.turbo/`, `.venv/`, `.vite/`, `.wrangler/`,
`.zig-cache/`, `DerivedData/`, `__pycache__/`, `build/`, `coverage/`, `dist/`,
`htmlcov/`, `mutants.out/`, `node_modules/`, `out/`, `storybook-static/`,
`target/`, `venv/`, `zig-out/`, `*.egg-info/`, `*.pb.go`, `*.pyc`, `*.pyo`,
`*.tsbuildinfo`, `*_pb2.py`, `*_pb2.pyi`.

### Launch options for agents

An agent you start yourself takes a model, a reasoning effort and a permission
mode. Set them with `--model`, `--effort` and `--permission-mode` on
`lune start`, with `m`, `e` and `p` in `Agent` › `New` and the menu of an issue,
or under `Launch options` on the iPhone. Lune's menus remember the last options
of each harness.

What you leave unset comes from the machine's `~/.config/lune/config.toml`, and
then from the harness's own settings:

```toml
[agents.defaults.claude]
model = "opus"
effort = "high"
permission_mode = "auto-accept-edits"
```

The tables are `claude`, `pi`, `agy` and `codex`. Lune reads them at each
launch. Asks also use the model and effort, but never the permission mode.

| Mode | Claude Code | Codex | Antigravity |
| --- | --- | --- | --- |
| `supervised` | `--permission-mode default` | read-only sandbox, asks for the rest | its own settings |
| `auto-accept-edits` | `--permission-mode acceptEdits` | workspace sandbox, asks for the rest | `--mode accept-edits` |
| `auto` | `--permission-mode auto` | workspace sandbox, never asks | `--mode auto` |
| `full-access` | skips every permission check | no sandbox, never asks | skips every permission check |

Pi has no permission modes: it runs every tool without asking. Agents no longer
start with full access unless you choose it.

### Modes

Lune has four modes, shown on the status bar:

- **Normal**: lune has the keys, in the sidebar and on views.
- **Insert**: the focused terminal has the keys, except `Esc`, `Alt l`,
  `Ctrl v` (image paste), `Alt r` (dictation), `Alt u` (read aloud) and `Super`
  chords.
- **Locked**: per view; the program gets every key except `Alt l` and `Super`
  chords.
- **Visual**: selecting text in a terminal's scrollback.

`Esc` moves from Insert to Normal in the sidebar (opening it if collapsed, on
the row of the view you left), and `Alt l` switches between Insert and Locked.
`i`, `a` or `Enter` on a view (or `Enter` in the sidebar) returns to Insert (or
Locked) and snaps the scrollback to the bottom. To send the program one `Esc`
(to interrupt Claude or leave vim's insert mode), press `Esc Esc` quickly: the
second `Esc` within 300 ms goes to the view you just left and puts you back in
Insert on it. [Timing and motion](#timing-and-motion) can allow more time. Lock
the view with `Alt l` when the program needs every `Esc`.

### Single-key shortcuts

To change the Normal-mode shortcuts in the sidebar and on views, set `single_key_shortcuts` in
`$XDG_CONFIG_HOME/lune/config.toml` (usually `~/.config/lune/config.toml`)
and restart lune.

```toml
[keys]
single_key_shortcuts = "alt"
```

- `"enabled"` is the default. The keys below work as written.
- `"disabled"` turns off character shortcuts in the sidebar, scrollback, reviews,
  findings, file views, the diff panel, the dashboard and the board, along with flash jump,
  `d d` and `i`/`a` to enter Insert. Use the arrow keys, `Tab`, `Enter`, `Esc`, the `Space`
  menu or the command palette. Click **Keys** in the sidebar or press `Space ?`
  there to see the available bindings.
- `"alt"` requires Alt for these shortcuts. Press `Alt d` then `d` for a close
  chord. Use `Alt f` to filter projects and `Alt m` to toggle unread so that
  `Alt p` and `Alt u` remain available for reading aloud. On views, use `Alt R`
  for what `r` does, `Alt z` for what `u` does and `Alt o` for what `p` does, so
  that `Alt r` still dictates.

Text entry, menu choices, dialogs, the notice log and `Ctrl` keys keep their
usual bindings. An invalid setting shows a warning and leaves single-key
shortcuts enabled.

### Timing and motion

To get more time for `Esc Esc` and notices, or to stop the spinners, add an
`[accessibility]` table to the same `config.toml` and restart lune.

```toml
[accessibility]
esc_again_ms = 3000
toast_timeout_scale = 10
toast_auto_fade = true
reduced_motion = true
```

- `esc_again_ms` is how long the second `Esc` of `Esc Esc` can take, from 1 to
  60000 milliseconds. The default is 300. `"off"` removes the limit: the next
  `Esc` counts until you press another key, click, paste or change focus.
- `toast_timeout_scale` keeps each notice longer, from 1 to 100 times its usual
  time. The default is 1.
- `toast_auto_fade = false` keeps the newest 16 notices until you dismiss them.
  The default is `true`.
- `reduced_motion = true` holds every lune spinner still. The default is
  `false`.

While lune runs, `Layout` › `Reduced motion` (`Space l m`) turns reduced motion
on or off, and `Log` › `Pause toasts` (`Space n p`) pauses or resumes fading.
Both last until lune restarts. Notices already past their time fade as soon as
you resume. An invalid setting shows a warning, and lune then uses the defaults
for the whole table.

### Notifications

lune posts a desktop notification when an agent waits on you, fails or ends its
turn. To choose which ones you get and how they sound, add a `[notifications]`
table to the same `config.toml` and restart lune.

```toml
[notifications]
enabled = true
permission = "silent"
done = "off"
muted_machines = ["local", "me@vps"]
question_sound = "~/sounds/ask.wav"
bell_sound = "Submarine"
volume = 0.5
```

- `enabled = false` turns off every notification lune's window posts, those of
  flows, reviews and filed issues too. The default is `true`.
- `asked`, `plan`, `permission`, `auth`, `wants`, `done` and `error` are each
  `"system"`, `"silent"` or `"off"`. `done` is `"silent"` unless you set it, and
  the others are `"system"`.
- `muted_machines` lists the machines that post nothing: `"local"` for this one
  and the ssh destination lune knows each other one by.
- `question_sound` and `bell_sound` are each a sound's name, an absolute path or
  a path in `~/`. A name is one of the Mac's sounds, such as `Submarine`, or on
  Linux one of the freedesktop sound theme's, such as `message`.
- `volume` goes from 0 to 1. The default is 1.

An invalid setting shows a warning and keeps its default.

`Log` › `Mute worktree` (`Space n m`) mutes or unmutes the worktree, project or
machine that you opened the menu on. A mute lasts across restarts and holds in
every open lune, and the sidebar still marks what waits on you.

### Dictation

By default, dictation (`Alt r`, Talk by voice and hands-free) uses Parakeet
(English, 731 MB download). To try TinyASR instead (34 MB download, English,
Spanish, Italian or Portuguese), add a `[dictation]` table to
`$XDG_CONFIG_HOME/lune/config.toml` (usually `~/.config/lune/config.toml`)
and restart lune:

```toml
[dictation]
model = "tinyasr"
language = "pt"
```

- `model` is `"parakeet"` (the default) or `"tinyasr"`.
- `language` is `"en"` (the default), `"es"`, `"it"` or `"pt"`. TinyASR
  recognizes one language per session. Parakeet only supports `"en"`, so
  combining `"parakeet"` with another language is a config error.

lune fetches only the chosen model's files on demand. To go back to Parakeet,
remove the `[dictation]` table (or set `model = "parakeet"` and
`language = "en"`) and restart lune. An invalid setting shows a warning and
lune uses the defaults for the table.

### Reading aloud

Use `Alt u` to read a selection or the brief. During a reading, `Alt u` pauses
and resumes it. The **Voice** menu (`Space v`) and **Voice** in `Cmd+K` also
control Talk answers and anything queued with `lune say`.

| Command | Menu keys | Normal mode shortcut |
| --- | --- | --- |
| Read aloud | `Space v r` | `Alt u` (also in Insert) |
| Pause or resume reading | `Space v p` | `Alt p` |
| Stop reading | `Space v s` | `Alt Shift u` |
| Read faster | `Space v f` | |
| Read slower | `Space v l` | |
| Normal reading speed | `Space v n` | |

Pause keeps your place and closes the hands-free mic until you resume or
stop. Stop clears the queue. Speed changes in steps of 0.25× from 0.75× to
2× without changing pitch. The new speed applies during the current reading
and lune remembers it after a restart.

### Navigation and selection

In Normal, `Ctrl w h/j/k/l` and `Ctrl h/j/k/l` move between views and the
sidebar, and `Space l c` collapses the sidebar. Pressing `s` opens flash labels:
a plain label on a worktree or view row shows it on the right and keeps focus
in the sidebar in Normal, a plain label on a tile focuses that tile in Normal, a
plain label on a folded project unfolds it and stops on the row, and a Shift
label jumps straight into Insert or Locked. In the sidebar, a click shows the
row on the right and keeps the focus in the sidebar in Normal, `Enter`, `i` or
`a` shows it and enters Insert (or Locked), `za` (or `h`/`l`) folds and unfolds
rows, `y y` yanks the row's link (its pull request's, else its issue's) over
OSC52, and `?` lists every key.

Press `d d` on a sidebar view, worktree or project to close it (closing a
project always asks first, and leaves the repository and worktrees on disk).
You can also press `d d` in a sleeping agent’s pane to close it without waking
the agent. Closing the last view of a Git worktree removes its row from the
sidebar.

A strip of tabs under the sidebar's title splits it into sections: **Work**
(the tree of machines, projects, worktrees and views), **Flows** (every flow on
every machine, grouped into needs you, running, landing and done today, each
with its worktree, step and how long it has been there), **Reviews** (the pull
requests `lune review` reviewed, grouped into findings to act on, ready to
post, posted and ACKed), **Dashboard** (opens the dashboard view) and
**Orchestrators** (main first, then each project's orchestrator with its agent
status, last pass and active flow count, or `ended` once its agent or program
has exited). A count beside a section's name says how many there need you. In Normal in the sidebar, `1`
through `5` pick a section. `Tab` and `Shift Tab` cycle through the lists.
Click a tab or use `Space l w`, `Space l f`, `Space l r`, `Space l d` or
`Space l o`. The sections are also in the command palette (`Cmd+K`).
`Enter` opens the selected orchestrator's view, a flow's worktree or a review's
findings. On an orchestrator that ended after its restart tries or after being
stopped, here or on its row in Work, `Enter` starts it again in the same place. `y y` yanks the flow's or the review's pull
request link. Each list keeps its own cursor and scroll, and the sidebar opens
on the list it showed last.

Press `p` on a project, worktree, view, flow or orchestrator to filter the
sidebar to that project. Press `p` again in any sidebar section to show all
projects. `Space p f` does the same when single-key shortcuts are off. To switch the filter directly, open Projects (`Super o`), highlight
an open project and press `Ctrl f`. While filtered, Reviews shows saved reviews
whose pull requests are linked to the project's worktrees. Opening a review
from this list takes you to its matching worktree on the selected machine.

In Normal on a terminal view, a cursor moves through the screen and scrollback
with `h/j/k/l`, `w/b`, `Ctrl u`/`Ctrl d`, `gg`/`G`, `/` (`n`/`N`), and `S` (text
flash on screen). `v`/`V` enter Visual by character or line, `y` copies the
selection and returns to Normal, and `Esc` leaves Visual. Every copy goes over
OSC52 and, unless lune runs over ssh, to the system clipboard too (`pbcopy`, or
the first of `wl-copy`, `xclip` and `xsel` that works).

`Super p` (`Space w f`) opens Quick Open, which finds a file of the current
worktree by name, previews it, and opens it in a read-only view. There,
`j`/`k`, `Ctrl u`/`Ctrl d` and `g`/`G` move, `/` (`n`/`N`) searches, and `e`
opens the file at that line in `$VISUAL` or `$EDITOR` in a split. A listing
stops at 10,000 files, and a view shows the first 512 KiB of a file. To read a
file again after it changed, pick it in Quick Open once more.

### Commands

`Space` opens the which-key command menu from the sidebar, a view, the review
view, the diff panel or the log window, and `Super k` opens the two-step command
palette. Both share the same domain-first commands: `Terminal`, `Worktree`,
`Project`, `Ship`, `Review`, `Ask`, `Issue`, `Agent`, `Brief`, `Machine`,
`Forward`, `Update`, `Git`, `Voice`, `Layout`, `Log`, and `Quit`. `Super j`, `Super o` and
`Super p` jump directly to worktrees, projects and files, and `Space c s` switches agents.

### Follow-up prompts

While an Ask answers, you can keep typing, pasting and dictating. `Enter` queues
the prompt, up to 16, and lune sends the next one each time an answer ends. A
prompt queued on a project's home keeps the issues and pull requests that were
marked when you queued it. If an answer fails or you stop it, the queue pauses
until you send again.

| Key | What it does |
| --- | --- |
| `Alt Enter` | Send the next queued prompt now, ending the current answer |
| `Alt Up` | Edit the newest queued prompt. A draft takes its place in the queue |
| `Alt Backspace` | Remove the newest queued prompt |
| `Alt x` | Clear the queue |

### Quick commands

Save shell commands and agent prompts you repeat as `[[quick_commands]]`, and run
them from the command palette (`Super k`) or with `lune run <id>`. `lune run
--list` prints them all, with a warning for each entry lune cannot use.

```toml
[[quick_commands]]
label = "Dev server"
shell = "npm run dev"
mode = "split_right"

[[quick_commands]]
id = "test"
argv = ["cargo", "test", "--workspace"]

[[quick_commands]]
label = "Review the diff"
prompt = "Review the current diff for bugs"
harness = "codex"
scope = "ai"
```

- Set `shell` (run by `sh -lc`), `argv`, or `prompt`. `command` takes either a
  shell string or an array of words. A `prompt` starts the agent in `harness`
  (`claude`, `pi`, `agy` or `codex`), or the one you picked last.
- `mode` is `tab` (the default), `split_right`, `split_down`, or `insert`, which
  types the text into the focused terminal without pressing Enter.
- `label` has at most 64 characters and names the terminal. Without an `id`, lune
  makes one from the label. `scope` is a tag to search for.
- A command that opens a terminal has at most 1024 bytes, quoted. A longer
  `prompt` works only with `mode = "insert"`.

Lune reads three files, and an `id` in an earlier one hides the same `id` in a
later one: `.lune.local.toml` and `lune.toml` at the root of the worktree, then
`~/.config/lune/config.toml`. Each holds at most 50 commands. Lune skips a file
that your group or others can write to, so run `chmod go-w lune.toml` if your
`umask` lets them.

A command of either file in the worktree runs only once you trust that file, as
anyone who can push to the repository can write to both. Lune asks again when the
file changes. On a machine reached over SSH, lune uses that machine's files.

In the palette, `Enter` runs the command in its own mode, `Ctrl t` opens it in a
tab, `Ctrl r` and `Ctrl d` split right and down, `Ctrl e` inserts it, and
`Ctrl y` copies it.

### Tabs, panes, and notices

A worktree's views sit in tabs, and each tab holds its own split of panes.
`Terminal` › `Split` (`Space t s`) opens a shell in a pane beside the focused
view, `Split right` (`Space t v`) and `Split down` (`Space t x`) pick the side,
and `Terminal` › `Tab` (`Space t t`) opens one in a new tab after the
current one. A split with no room left says so in a notice; it never opens a
tab instead. `Agent` › `New`, briefs, flow steps and `lune start` open a new
tab, and a brief or a flow step leaves the tab you are on in front.

The tab bar on top of the views shows one entry per tab, named for its focused
view with a pane count when it holds more than one; a click switches to it, and
so do `g t` and `g T` in Normal on a view. `Ctrl w h/j/k/l` moves only between
the panes of the tab shown. Closing a tab's last view closes the tab and shows
the next one (the one before when it was last). `Layout` › `Show as tabs` puts
each view in a tab of its own, and `Show as panes` gathers them all into one
tab.

In Normal, `Ctrl w` also works on the focused pane:

| Keys | What it does |
| --- | --- |
| `Ctrl w z` | Zoom the pane to fill the tab, or go back; a `ZOOM` badge shows on its border |
| `Ctrl w v`, `Ctrl w s` | Open a shell to the right, or below |
| `Ctrl w H/J/K/L` | Swap the pane with the one to the left, below, above or to the right |
| `Ctrl w >`, `Ctrl w <` | Make the pane wider, or narrower |
| `Ctrl w +`, `Ctrl w -` | Make the pane taller, or shorter |
| `Ctrl w Shift` and an arrow | Grow the pane on that side |
| `Ctrl w =` | Take the layout's size from the window that owns it |

`Layout` (`Space l`) also zooms and swaps panes, grows or shrinks the
focused one on the side you pick, and takes the size (`Space l =`).

Each worktree's layout takes its size from one lune at a time — the one you
last typed or pasted into or took the size with (or the first lune that shows a
worktree nobody has sized yet). Opening a worktree from another window or
another computer never resizes its terminals: a lune that does not own the size
shows the layout at the owner's size (cropped around the focused cursor if
smaller, or leaving extra space empty if larger) and notes this in the status
and tab bars until you take it: click either note, press `Ctrl w =` in Normal,
or type or paste into a terminal. When the owner resizes its window, the layout
follows; when it leaves, the size stays until another lune takes it, or until a
lune opens on the computer that last owned it while no owner is showing the
worktree. A phone hold on a single terminal still goes before the layout's size
and gives back the layout's current size when released.

The status bar shows the newest notice and counts other active notices.
Info fades after 3 seconds, warnings after 10 and errors after 15, unless
[Timing and motion](#timing-and-motion) says otherwise. Press `x`
in the sidebar or choose `Log` › `Dismiss notice` to dismiss the newest sooner.
`Log` › `Open` shows the full text of recent notices, including faded ones,
newest first. `Log` › `Yank` copies the one under the cursor, or the whole log
when the window is closed.

### The menu bar and system tray

`lune tray` puts a moon in the macOS menu bar or a Linux StatusNotifierItem
tray (such as Waybar's `tray` module) with a count of waiting agents and
commands, and `⊘` while luned does not answer. Its menu lists worktrees with
those that need you on top, and clicking an entry takes lune to that worktree
or view and raises its window (or opens Ghostty on a new lune). See
[`docs/tray.md`](docs/tray.md) for Linux StatusNotifierItem behavior and full
`launchd` (`nix-darwin`) and `systemd` (NixOS) login service units.

[`skills/lune/SKILL.md`](skills/lune/SKILL.md) teaches an agent the `lune`
commands, and is the best tour of what they do.

## Develop

Garimpo runs lune's checks, as [`ci.toml`](ci.toml) sets them up. Every
ready-for-review pull request runs the `x86_64-linux` ones, and merging to
`main` requires `garimpo / all`. Pushes to `main` repeat the
checks and build the `luned` package for Garimpo's cache on `x86_64-linux` and
`aarch64-darwin`. On Linux, `package-linux-deps` builds and caches the release
dependencies, and `package-linux` then builds the package. Garimpo caches only
what a step's command names and what that refers to at run time, so the commands
also name the dependencies and the build that `luned` is stamped from. On a Mac
that takes one job at a time, `macos` runs the tests, and `package-macos` builds
the package once they pass, so Garimpo only caches a package whose tests passed.
The `ios` step builds the simulator app and runs its unit tests on the same Mac,
for pull requests and pushes to `main` that change its inputs. No CI runs the
`aarch64-linux` tests.

GitHub Actions (`.github/workflows/ci.yml`) builds, checksums and attests the
release packages for all three systems on every push to `main` that changes more
than docs. It runs alongside Garimpo, so a release can be attested before the
Mac has tested its commit.

Garimpo doesn't run pull requests from forks: a maintainer needs to review the
changes, push them to a branch in this repository, and open a pull request from
that branch. It doesn't run drafts either. If `garimpo / all` is missing after
marking a draft ready, push another commit or close and reopen the pull request.

```sh
nix develop          # the pinned toolchain, `dev`, and automatic pre-commit hooks
dev help             # every recipe
dev fmt --check      # check Rust, Nix, and Proto formatting (`dev fmt` fixes it)
dev install          # build this checkout into ~/.cargo/bin, and end luned for lune to start yours
dev test             # the tests, on nextest
dev clippy && dev lint
nix build .#packages.<system>.tests  # every test for your platform, as CI runs them
dev ios              # build the iOS simulator app on macOS
dev ios test         # run the iOS unit tests in a simulator of their own on macOS
dev ci               # check `garimpo / all`, and the release build on main
```

Entering `nix develop` (or `direnv` via `.envrc`) runs `dev hooks install`, setting
local Git `core.hooksPath` to a Nix-built `pre-commit` hook that runs `dev fmt --check`
and `dev lint` on every commit (including in `wt` worktrees and plain shells outside
`nix develop`). Existing custom `core.hooksPath` settings are preserved with a warning
until you run `dev hooks install --force`, and client-side hooks already in `.git/hooks`
still run. Use `dev hooks status`, `dev hooks run`, or
`dev hooks uninstall` to inspect, trigger, or remove the hook.

Dev builds keep line tables, so backtraces name files and lines, but no
local variables. For a debugger, the `debugger` profile builds with full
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
