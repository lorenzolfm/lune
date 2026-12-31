# Architecture

lune is four programs. Two Rust crates hold the wire protocol and the model
they share. This note says which program does what, which crate holds it, who
owns which state inside the daemon, and how a request flows through them. A
crate's paths are relative to `crates/`; `proto/`, `ios/` and `skills/` sit at
the root of the repository.

## The processes

```text
  lune (TUI)     lune <verb>               phone                luned of another machine
      │  │            │                      │                          ▲
      │  │            │ luned.sock           │ tailnet :7473            │ ssh: lune bridge
      │  │            ▼                      ▼                          │
      │  └─────────▶ luned ◀─────────────────┴──────────────────────────┘
      │               │
      │ mux.sock      │ mux.sock
      ▼               ▼
  lune-mux: the pseudoterminals, and what each one's program shows
```

- **`lune`** (`lune/`) is the terminal UI: the sidebar of hosts, projects,
  worktrees and views, and the views of the worktree you are on, drawn with
  ratatui. With a subcommand (`lune start`, `lune prune`, `lune agents`, ...)
  it asks luned one thing and exits instead. It links `luned` as a library, for
  the client, the folders and some of the work it does in its own process.
  `lune tray` stays up in the macOS menu bar or as a Linux StatusNotifierItem:
  it watches luned as the sidebar does, through a `Sidebar` it never draws
  (`lune/src/tray.rs`).
- **`luned`** (`luned/`) is the daemon, one per user on each machine. It keeps
  the projects and their views, follows the terminals of lune-mux and the
  agents in them, polls git and GitHub, watches other machines, and serves all
  of that to lune and the phone.
- **`lune-mux`** (`mux/`) is lune's multiplexer. It holds the pseudoterminals
  and reads each one's program with libghostty-vt, as Ghostty does. It knows
  terminals, not projects: which view a terminal belongs to is luned's to know.
- **The phone** is an iPhone app (`ios/`) on a Rust core (`phone/`). It is a
  client of luned over the tailnet, as lune is over the socket, with fewer
  verbs. It watches the luned of each machine named in it, and shows them as
  one inbox, work tree, flow list and usage dashboard. It resolves each
  flow’s active view on the displayed machine and combines subscription
  windows by harness across machines. Session costs stay with each agent.

### Builds that differ

lune, luned, lune-mux and the luned of another machine may each run another
build. Each says its build and two protocol levels in `Info`: `PROTOCOL`, its
own, and `PROTOCOL_MIN`, the oldest it talks to
(`protocol/src/level.rs`). Two peers talk when each one's level is at least
the other's `PROTOCOL_MIN`; a build from before levels says none and is too
old for any. An incompatible peer is refused with both builds, both levels and
what to update. lune replaces luned, and luned replaces lune-mux, only when it
is too old to talk with, never because its build differs.

Adding fields or RPCs raises nothing: protobuf and `buf breaking` keep them
compatible. A change `buf breaking` rejects, or one that changes what a field
means, raises `PROTOCOL`, and `PROTOCOL_MIN` too when older builds can't
follow it; `dev lint --breaking` fails on a break that leaves `PROTOCOL_MIN`
where it was. A call an older peer lacks answers `Unimplemented`, which the
client turns into "luned on this machine is older and can't do X yet: update
it" (`luned/src/client.rs`, `Older`).

### Who starts whom

- `lune` finds luned's socket, asks its `Info`, and starts `luned --detached`
  when none holds the lock, or ends one too old to talk with for its own
  (`lune/src/daemon.rs`). `start`, `watch` and `bridge` start luned when needed;
  the other subcommands only reach a running one, with `info`, `agents` and
  `say` exiting 5 when none runs.
- `luned` starts `lune-mux` the first time it needs a terminal
  (`luned/src/mux/own/server.rs`). `lune` never starts lune-mux.
- `luned` ends when its socket is gone or replaced, or after 30s with no
  lune-mux terminal, no watcher and no open stream (`luned/src/daemon.rs`). It
  then waits at most 2s for its clients and exits, letting go of both its locks
  at once, so that a `lune` that comes meanwhile still starts the next one
  within its 15s. Work still running then, such as a rebase's fetch, is left
  behind, as luned's own threads are. A call that is not streamed does not keep
  luned from being alone, so luned may cut one as it ends.
  lune-mux ends when its last terminal closes (`mux/src/mux.rs`), when its
  socket is no longer the one it bound, or after 30s if it never made a
  terminal (`mux/src/serve.rs`).
  Closing `lune` ends neither, so the shells and agents in its views run on.
- A lock beside each socket keeps it to one luned and one lune-mux per runtime
  folder. `projects.lock` in the state folder refuses a second luned that runs
  from another runtime folder.

### Where they talk

Each socket speaks gRPC (tonic, over HTTP/2), with the messages in `proto/`:

| Socket | Server | Service | Clients |
| --- | --- | --- | --- |
| `luned.sock` | luned | `lune.v1.Daemon` (`proto/lune/v1/daemon.proto`) | lune, `lune <verb>`, the luned of another machine through `lune bridge` |
| `<tailnet address>:7473` | luned | `lune.v1.Daemon`, narrowed (`luned/src/daemon/over_tailnet.rs`) | the phone |
| `mux.sock` | lune-mux | `lune.mux.v1.Mux` (`proto/lune/mux/v1/mux.proto`) | luned; lune, for the frames of a terminal on this machine |
| `alerts.sock` | the lune holding `alerts.lock` | none: lines of text | the other lunes open on this machine, and `lune tray`, to say where to go (`lune/src/peers.rs`) |
| `voice.sock` | the voiced lune holding `voice.lock` | none: lines of text | the other voiced lunes open on this machine, to request readings, control playback and hold it while dictating (`lune/src/peers.rs`) |

## The crates

| Crate | Path | What it holds |
| --- | --- | --- |
| `lune` | `lune/` | The TUI and the CLI. `host.rs` runs the UI, `sidebar.rs` and `viewed.rs` draw it, `commands.rs` holds the subcommands. |
| `luned` | `luned/` | The daemon, and the library lune links for its client, its folders and its helpers. |
| `lune-mux` | `mux/` | The multiplexer: ptys (`pty.rs`), each terminal's screen through libghostty-vt (`screen.rs`), its foreground program (`front.rs`), and the server (`serve.rs`). |
| `lune-diff` | `diff/` | Diff parsing (`patch.rs`), word-level spans (`words.rs`), syntax highlighting (`highlight.rs`), split and unified layouts with connector ribbons (`layout.rs`, `ribbon.rs`), the file tree (`tree.rs`), and the diff viewer's state (`viewer.rs`). |
| `lune-domain` | `domain/` | What projects, worktrees, views and layouts are, apart from any IO: how a change to them is checked, how they are kept as text, and the rows a client reads them into. |
| `lune-protocol` | `protocol/` | The code generated from `proto/`, and what every side reads the same way: agent and program statuses, git's status, the ask box's turns, the limits on the wire. |
| `lune-phone` | `phone/` | The phone's core: a luned client that keeps a model of the hosts it watches, called from Swift through UniFFI. |
| `lune-phone-bindgen` | `phone-bindgen/` | UniFFI's Swift generator, pinned to the version lune-phone builds with. |
| `lune-voice` | `voice/` | Dictation and reading aloud: the microphone and the speakers through cpal (and macOS VoiceProcessingIO for echo-cancelled duplex barge-in), words made out by a speech model through transcribe-cpp, and words read by a voice model through ptts, from the model files lune fetches. lune links it under its `voice` feature, on by default; a lune built without it says so on the keys that dictate or read aloud. |
| `lune-waits` | `waits/` | The one way the tests wait: on an event, never on the clock. Also where they find the programs built for them. |

`skills/lune/SKILL.md` is built into luned, as what an agent in lune's ask box
reads about the `lune` commands.
`skills/lune-talk/SKILL.md` is built into lune, which writes it, with the lune
skill, into the Talk folder under its state directory (`talk.rs`), for the
Claude Code session of the Talk view to load. The folder's settings give that
session a Stop hook, `lune talk --answered`, which hands the first part of
each finished answer (about 55 seconds at 1×, then "the rest is on screen") to
luned as a saying (as `lune say` does) while the folder holds `speaks`; the
lune that holds the voice reads it. A UserPromptSubmit hook, `lune talk
--asked`, adds a line to every turn while the folder holds `speaks`, telling
the agent its answer will be heard, so it answers as the skill's "When heard"
says. When hands-free is toggled on for the current session (`Space k h`), the
lune that holds the voice also runs the listen loop (`hands_free.rs`): it
listens until the words pause, types what it heard into Talk's terminal through
luned's Answer, keeps the mic closed while Talk's agent works, listens for
trailing "stop", "quiet", "stop listening", or "hands-free off" controls (or,
when `interrupt` is on, by default on macOS with echo cancellation, your voice
cutting over the reading to stop it and take the next turn), and listens again
once the reading ends. Hands-free stays in memory for that lune session and
turns off if Talk closes or voice leadership is lost.
A manual pause drops the hands-free listener immediately, so events from
that listener cannot interrupt a resumed reading. Playback keeps the queued
samples until both the pause and any dictation have ended. On macOS the
speaker releases its share of VoiceProcessingIO during the hold so the
shared audio unit can shut down when the listener closes.

The window holding `voice.lock` keeps the reading speed as a percentage in
`reading-speed` under the state directory. It replaces the file atomically
and tells the requesting window if the change could only be applied for
this session. The file and socket readers accept the same six percentages,
75 through 200 in steps of 25. The voice worker checks the speed every
20 ms of synthesized audio. Sonic adjusts the duration before the speaker
converts to the device sample rate, so the interruption detector measures
the sound that actually plays.

## Inside luned

luned is a few actors, each owning some state. Two of them, core and layouts,
are threads that take commands on a bounded channel, and the state a client
sees lives in them. The others are threads or tokio tasks that watch something,
a file, a stream or a socket, and report what they see to those two. The gRPC
handlers own nothing. They ask core or layouts and wait for the answer, on the
one shared tokio runtime (`luned/src/tasks.rs`).

| Actor | Where | Owns | Hears from |
| --- | --- | --- | --- |
| **core** | `luned/src/core.rs` | Everything a client watches: the agents found and their statuses, lune-mux's terminals and which view each is in, git statuses, pull requests, the other machines, a copy of the projects, and the `Host` it builds of them, with its version and the watches parked on it | the other actors, and the handlers |
| **layouts** | `luned/src/layouts.rs` | The projects file and its writes, the clients showing a worktree, and which terminal of lune-mux each view has. The only actor that makes or closes a terminal. | the handlers, `owns`, `folders` |
| **owns** | `luned/src/owns.rs` | lune-mux's `Watch` stream: the terminals and their program statuses | lune-mux |
| **folders** | `luned/src/projects.rs` | Which project folders are missing, and each clone's worktrees | the file system |
| **git**, **gh**, **fetches**, **topics** | `git.rs`, `github.rs`, `fetches.rs`, `topics.rs` | Their own polling: git status, pull requests and checks, fetches, what each agent's session is about | core, which they ask what to poll; fetches also from gh, when a pull request's head moved past the branch's remote-tracking ref |
| agent watchers | `watch.rs`, `claude.rs`, `pi.rs`, `agy.rs`, `codex.rs` | The agents' session files on disk, and the thread each Codex holds a writer lock on | the file system; `codex.rs` asks core which agents are Codex's |
| **remote** | `luned/src/remote.rs` | The `hosts` file, and one ssh bridge per machine in it | the other machines' luned |
| **tailnet** | `luned/src/tailnet.rs` | The tailnet listener, and which devices it admits | tailscaled |

core is where the state a client sees comes together, and layouts is where the
projects change. Every other actor reports to one of the two.

gh also listens for what GitHub tells of an open pull request on github.com:
`gh event listen --follow` (`luned/src/github/streams.rs`), for at most 8 pull
requests at once, each in a process group of its own that luned ends when the
pull request merges or closes, when no worktree is on its branch, and when
luned ends. An event, or the stream attaching again, has gh ask about the pull
request within a second. While its stream listens, a settled pull request is
asked about every 10 minutes instead of 2, and so is one with a failed check,
even while its other checks run. One whose checks run with none failed yet, one
with no checks yet, or one whose mergeability GitHub has yet to work out, is
polled as before: a check suite sends its event only once all its checks end,
none as it starts after a push, and a commit status and mergeability send none.
So is every pull request whose gh is reconnecting, until it listens again. A gh with no `event` command, or an account GitHub
refuses, leaves every pull request polled as before.

### Overnight shipping

Ask Talk to “ship #1154 and #1155 tonight” and name the repository. Talk
runs `lune talk queue add --repo /absolute/path/to/main 1154 1155` against a
GitHub clone managed by wt. The queue belongs to the local machine. Inspect
it with `lune talk queue` or cancel a pending order with
`lune talk queue remove https://github.com/owner/repo/issues/1154`. Clear every
order that needs you with `lune talk queue prune`. Flows in lune and on the
phone list the queue too, and there `Delete` removes the order the cursor is on
and `P` clears the ones that need you. The phone lists, removes and clears
orders over the tailnet, but can't add one. `lune talk queue add` writes the
queue file itself: the `AddOvernightQueue` RPC is retired, and luned answers it
as unimplemented.

To change when Talk starts work or how much capacity it reserves, override
these defaults in `config.toml`.

```toml
[talk]
queue_from = "20:00"
queue_until = "08:00"
queue_free_gib = 20
queue_min_percent = 10
```

Times are local and the interval crosses midnight. An order before the
morning cutoff belongs to the night in progress. Later orders wait for
the evening. At the cutoff Talk leaves unstarted orders for review and
lets started flows finish. Set `brief_at = "08:00"` under `[talk]` for a
scheduled morning brief, or ask for one when you return.

While orders are pending or overnight flows can still make progress, luned
stays up. The private `Talk/ship-queue.json` file under its state directory
holds up to 128 distinct issues. The CLI and worker lock updates and
replace the file atomically. The worker claims an order before creating a
worktree and saves the flow before launching the agent. An interrupted
claim needs inspection, so a crash cannot silently replay an order.

Talk reserves 20 GiB per running overnight build plus the proposed build,
above the free-space floor. It compares the smaller of the five-hour and
weekly balances for each idle harness. Gemini comes from `agy usage --json`
and Claude Code from local agent telemetry. Both windows must be current
and meet the minimum. The higher balance wins, with agy winning ties.
These estimates govern admission. Token costs and disk usage can change
while a flow runs. Talk never stops a flow to enforce a limit.

The worker checks flow capacity before preparing a fresh issue branch and
worktree. An existing local branch, pushed branch or pull request needs
review. If preparation succeeds but the start is held, Talk saves the
worktree ID and starting commit. A missing or changed commit needs review,
even if the working tree is clean. Talk rechecks the issue, origin, branch,
disk, quota expiry, time window and flow limits before starting the normal
unattended ship flow.

For an unreadable checks result or unknown GitHub state, Talk can retry
the GitHub read once against the saved checkout head. The retry survives
restarts and never pushes local changes. A missing head or a stacked batch
requires normal flow recovery. Standard recovery also handles idle steps,
missing pull requests and GitHub waits.
`lune journal --kind talk_queue --json` lists queue decisions.
The full journal also includes each flow's pauses and recoveries.

### Shared landing turns

Within one daemon, `FlowRegistry` (`domain/src/flows.rs`) keeps one ship at a
time past `in line` per repository. When a repository is listed in
`[landing].shared_turns` in `config.toml` (`luned/src/flows/config.rs`), only
the ship at the front of that machine's line asks for a cross-machine turn
(`domain/src/flows/shared_turn.rs`, `luned/src/flows/shared_turn.rs`), using
one ref per repository and base branch: `refs/lune/landing/<base>`.

The ref points to a root commit on an empty tree whose message records the
machine's display name, its persistent `MachineId` (from the `machine` file in
the state folder), the pull request number, the start timestamp, and a
monotonic renewal counter. All state changes go through `git ls-remote`,
`git fetch` and `git push --force-with-lease` (`luned/src/git.rs`), which avoids
GitHub's shared GraphQL and REST rate limits and needs no direct connectivity
between machines:

- **Take**: pushes with `--force-with-lease=<ref>:` so it succeeds only when
  the ref does not exist; Git decides the winner when two machines race.
- **Renew**: the holder pushes a fresh commit (incrementing `renewal`) every
  45s (`SHARED_TURN_RENEW`) with `--force-with-lease=<ref>:<held_oid>`.
- **Expire and take over**: a waiting machine polls on a randomized 8–16s
  interval (`SHARED_TURN_POLL_MIN`..=`SHARED_TURN_POLL_MAX`) and may take over
  with `--force-with-lease=<ref>:<seen_oid>` only after it has itself observed
  that exact OID unchanged for the full 180s lease (`SHARED_TURN_LEASE`) on its
  own monotonic clock, so clock skew between machines does not matter.
- **Check before acting**: before pushing, marking a draft ready, or merging
  (including batch stacks and batch merges), `TurnGuard::confirm` verifies via
  `ls-remote` that the ref still points to the held OID. If the turn was taken
  over or the remote cannot be reached, the action is refused and the flow
  returns to `in line` via `FlowEvent::LandingTurnLost`.
- **Give back**: merging, failing CI (entering `FetchingChecks`/`FixingChecks`),
  pausing, holding, aborting, taking over, or changing base branch deletes the
  ref with `--force-with-lease=<ref>:<held_oid>` using the repository's git
  common directory (so cleanup of the linked worktree never prevents release).
- **Restart survival**: `luned` does not release its ref on shutdown. After a
  restart, when the resumed flow asks for the turn again and sees a remote
  commit bearing its own `MachineId`, it atomically renews that commit via
  `--force-with-lease` and continues without waiting for the lease to expire.

Sharing is strictly opt-in per repository in `config.toml`; an unlisted
repository never receives a `refs/lune/landing/` ref and lands unchanged. Every
machine shipping a shared repository must run a build with this feature and
list the repository in `[landing].shared_turns`, as an older `luned` or an
unconfigured machine does not coordinate on the ref.

### How a request flows

`lune start feat/sidebar`, in a clone `wt clone` made:

1. lune reaches luned on `luned.sock`, starting it if need be, and asks its
   `WatchChanges` which worktrees the projects already hold
   (`worktrees::holders` in `lune/src/worktrees.rs`).
2. `lune/src/start.rs` makes the worktree with wt's code, in lune's own process,
   unless one of the branch is there already. It builds a `Change::Join` for it
   and calls `ChangeProjects`.
3. luned's handler (`Host::change_projects` in `luned/src/daemon.rs`) forwards
   the change over the bridge if it names another machine. Here, it hands the
   change to layouts.
4. layouts checks the change against the projects (`lune-domain`), writes the
   projects file, tells core the new projects, and asks lune-mux for a
   `NewTerminal` for the view.
5. layouts answers with what it made and opened, and the handler returns that
   to lune.
6. lune-mux lists the new terminal on its `Watch` stream. `owns` hands the
   listing to core and layouts, and core rebuilds its `Host`.
7. Run in a terminal of lune-mux, lune then sends a `Change::Bring`, which
   takes each lune whose focus is on that terminal to the new worktree.
8. The sidebar of every lune open, and the phone, get the new `Host` on their
   next `WatchChanges`, and show the new worktree.

### How state reaches clients

`WatchChanges` sends the whole `Host` when it has changed, never a delta. Each
`Host` carries a version, luned's pid and a sequence number that core bumps when
the `Host` changes. A client sends the version it has. core answers at once if
it differs, which covers a luned that restarted, and otherwise parks the call
until the `Host` changes. The handler waits on core for 4s at most, and then
answers that the version is unchanged. `lune watch --changes --after
<pid>:<seq>` is the same call from the shell. Without `--changes`, it writes out
the `Host` even when nothing changed. `Watch`, the call before `WatchChanges`,
is retired: luned answers it as unimplemented. lune-mux answers its own retired
`TagTerminal` the same way: a terminal's tag is set once, in `NewTerminal`.

The frames of a terminal come another way. For one on this machine, lune asks
luned which terminals the worktree's views are (`Show`) and then reads their
frames from lune-mux itself. For one on another machine, and for the phone,
luned relays them (`Frames`).

The hardware in use on the status bar comes another way too. Every 3s, lune
asks luned for the share of CPU, memory and disk in use on the machine it shows
(`Hardware`). For another machine, luned asks that machine's luned over the
bridge. A luned reads its machine only when asked, so the reading costs nothing
while no lune shows it.

Builds come the same way. Every 20s, lune asks luned which builds run and which
are installed (`Builds`) on this machine and on each one it reaches. luned
names its own build, the build of the lune-mux it last reached, and the build
each of `lune`, `luned` and `lune-mux` on its `PATH` says with `--version`,
read again only once the file changes. What runs older than installed shows as
the status bar's update mark and in `Space u`. Updating lune-mux goes through
luned (`UpdateMux`): luned starts the next lune-mux from the one installed, and
the terminals it restores resume their agents. luned itself is restarted by the
lune that asks, from the installed `luned`.

When a restart of luned or lune-mux interrupts running work, luned brings it
back on its own:

- **Flows** (`luned/src/flows/mod.rs`, `domain/src/flows.rs`): on startup or
  when lune-mux drops active step views, luned marks interrupted steps with
  `PauseReason::DaemonRestarted` while keeping each captured agent session so
  resuming continues that session where the harness supports it. Flows paused
  by the user or for any other reason stay paused. Once worktrees are known and
  lune-mux answers, luned closes any orphaned step view still running on a
  surviving lune-mux and resumes interrupted flows a few at a time (at most 2
  every 2s) through the same `Resume` path as `lune flow resume` (journaling
  `flow_resumed`), so a concurrent manual Resume can never start the same step
  twice. If restarts interrupt the same step more than 3 times in a row, luned
  stops auto-resuming it and pauses with `PauseReason::DaemonRestartAttemptsExhausted`.
- **Interactive agents** (`luned/src/layouts.rs`, `luned/src/answers.rs`,
  `luned/src/resume/store.rs`): `layouts` records in `resume/records.json`
  whether each resumable foreground agent is working (refreshed on sweeps and
  synchronously right before `UpdateMux` stops lune-mux). Agents that were idle
  or waiting on the user's answer or permission are not marked. After a
  replacement lune-mux restores a terminal that was working, once the resumed
  agent is running in the foreground and ready at its prompt, luned sends one
  short message noting that lune restarted, background commands may have
  stopped, and the agent should continue. It never sends into a plain shell, a
  choice/permission prompt, or a terminal where the user has already started
  typing (`last_input_at`).
- **Summary** (`luned/src/restart.rs`, `luned/src/core.rs`, `lune/src/host.rs`):
  once both flow and agent recovery settle, `core` formats one line with how
  many flows and agents resumed and names each one that did not with its reason,
  journals it as `restart_resumed`, and carries it on `Host.restart_notice` for
  `lune` to show as a notice.

A terminal that opens or resumes Claude Code or Codex gets the `[mcp]` servers of
`config.toml` in its arguments (`luned/src/mcp.rs`). A server that cannot be
prepared, for example because an environment variable is missing, is skipped, and
the agent opens with the others. `layouts` logs which servers were skipped and
why, and `core` carries the warning on `Host.launch_warnings` for a few minutes
(`luned/src/launch_warnings.rs`), for `lune` to show as a notice.

### Other machines

`lune ssh <destination>` adds a line to the `hosts` file. luned runs
`ssh -T <destination> lune bridge` for each line, and `lune bridge` pipes that
ssh to the luned on the other side. luned watches the other luned's `Host`
through the bridge, and core folds it into its own, so the sidebar shows every
machine. A verb on another machine's project goes over the same bridge.
Port forwarding (`OpenForward`, `CloseForward`, `ListForwards`,
`ListListeningPorts`, `Tunnel`) runs over the same bridge: local luned owns the
bound TCP listeners (and stays alive while any forward is open), multiplexing
accepted connections over a single bidirectional `Tunnel` stream per remote
machine. Listening ports inside remote terminals are scanned on demand when the
picker or `lune forward ports` asks.

### The phone

luned listens on its tailnet address, port 7473, when it runs from your own
home. It admits a device only when Tailscale says it is another machine of the
same user, and its ID is in the `devices` file. Over the tailnet, luned serves
only what `luned/src/daemon/over_tailnet.rs` lets through, and refuses the rest
as not served:

- `WatchChanges`, `Waiting` and `Answer`: what the hosts hold, and the agents
  waiting on you.
- `Frames`: a terminal's frames, with keys, pastes and scrolls typed into it,
  but no mouse or focus.
- `HoldSize`: take over one terminal's size while the phone shows it.
- `Ask`, in a registered project or with no folder. Its agent runs fewer
  commands than at the ask box: no `lune start`, `lune prune`, `luned worktree`
  or `git worktree add`, and Talk gets no `lune start`, `lune ask` or
  `lune prune`. A session started at the ask box can't be resumed from the
  phone, nor the other way round; Talk is one session for both. Only Chat, which
  runs no tools, reaches a bridged machine. A Chat turn runs on in luned when the
  phone stops or loses it, so that the same message sent again hears that turn
  and runs no second one. A newer message in its session stops it first, and
  one that failed runs again. luned keeps the last 256 turns in memory only.
- `ListWork`, `IssueRepositories`, `Prunes`, `Prune` and `Rebase`.
- `MakeWorktree`, only when it opens an agent.
- `ChangeProjects`, only to close a view or a worktree, rename a project, a
  worktree or a terminal, reorder projects or worktrees, or reorder a
  worktree's terminals.

The retired `FileIssue` RPC returns `Unimplemented` on both the local socket
and the tailnet. Local clients use `DraftIssue` and `CreateIssue`. Neither
replacement is served over the tailnet.

The retired `AddOvernightQueue` RPC also returns `Unimplemented` on both the
local socket and the tailnet. Queue additions run locally on disk via
`lune talk queue add`.

The phone watches one luned per machine in its Machines list, each with its own
connection, so every machine has to list the phone in its own `devices` file.
The list holds `MACHINES_MAX` machines at the most, and a machine once: a name
that is one already listed, by the name rule below, is refused, and so is a name
the core could not reach.

A luned has an id of its own: 16 hex digits in the `machine` file of its state
folder, made the first time it starts with that folder's projects lock held. It
tells the id in `Host`, and a bridge carries the far luned's id in
`Remote.Host`. A luned older than this tells none.

What one luned told reaches the app as a `Telling`, which only the core makes
and reads. `gathered` (`phone/src/gather.rs`) folds the tellings into one
model:

- Each machine is shown once. Two machines are one when both told an id and the
  ids are equal, whatever each is called: `lorenzo@100.64.0.7` in a `hosts` file
  is the machine the phone watches as `nixos`. When one of the two told no id,
  the names decide: they are one machine when the host of the bridge's
  destination is the name the phone has, or one is a short name and the other's
  first label (`lorenzo@nixos` and `nixos.tailnet.ts.net`). The app keeps the
  last id each watched machine told, so the names decide only for a machine the
  phone has never reached, a bridge that is not reached, and an older luned.
  There the rule can be wrong both ways: an ssh alias or an address is not seen
  as the machine it is, and another machine with the same first label is taken
  for it.
- The phone's own connection is the one shown and the one verbs go over. When it
  is not reached and a bridge reaches the machine, the machine shows through
  that bridge. A bridge shows one machine: when two watched names could both be
  its machine, the first in the list takes it. A machine listed under two names
  that told one id is shown under the first, through whichever reaches it.
- A machine is known by its name, and the way to it is looked up when a verb
  runs. A watched machine's name is the one in the Machines list. A machine
  only bridged to takes the destination of the first luned that lists it, or
  `<destination> through <luned>` when another machine shown already has that
  name. A terminal's key, an agent, a flow and a project page name the machine,
  so they stay the same thing when the machine goes from its own connection to
  a bridge and back.
- A machine out of reach stays listed, with what its luned last told and when it
  was last reached. Leaving the app and coming back does not make it reached.
- The inbox holds every machine's agents, the one whose status changed last on
  top, and each row names its machine. A flow that needs you sorts by the
  latest status change among the agents of its worktree, since luned sends no
  time with a flow.

## Files

| Folder | Holds |
| --- | --- |
| `$XDG_RUNTIME_DIR/lune`, else `/tmp/lune-<uid>` (the user's temp folder on macOS) | `luned.sock`, `luned.lock`, `luned.log`, `mux.sock`, `mux.lock`, `alerts.lock`, `alerts.sock`, `voice.lock`, `voice.sock`, ssh's control sockets |
| `$XDG_STATE_HOME/lune`, else `~/.local/state/lune` | `projects`, `hosts`, `devices`, `machine`, `lune.log`, `journal.jsonl` (luned's events, read by `lune journal`; each kept to 1 MiB with the one before it as `.1`), `needs.json` (the needs `lune needs` opened and has yet to see done), and what the TUI remembers: the sidebar's width, what is folded, the harness picked last |
| `~/lune` | clones lune made and projects `wt new` made from the Projects list, always listed beside what zoxide knows |

The `projects` file (`domain/src/projects/kept.rs`) retains only the active
layout schema family (`V15` to `V17`) and prunes prior schemas after a release
cut.
