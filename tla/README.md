# TLA+ models of lune's concurrency

These are bounded TLA+ models of three places where lune's actors, threads and processes race. They were first
model-checked with [everystate](https://github.com/mattzcarey/everystate) 0.4.3 in #926, and each race they found had
its own issue (#927–#934, #958), all fixed since. They are kept here so the races can be checked again whenever `flows`,
`layouts`, `owns`, `lune-mux` or daemon startup and shutdown change.

| Spec | What races |
|---|---|
| [`FlowLifecycle.tla`](FlowLifecycle.tla) | `flows` ↔ `layouts` ↔ `core` ↔ the flow worker threads |
| [`MuxReconcile.tla`](MuxReconcile.tla) | `layouts` ↔ `owns` ↔ `lune-mux` |
| [`DaemonStartup.tla`](DaemonStartup.tla) | `lune::daemon::reach` ↔ luned's lock, socket and drain |

The repo bans comments in code, and that includes these specs. What they mean, and where each part lives in the Rust,
is written down here instead.

## Running them

```sh
dev verify
```

This runs `lune-tla` (from [`nix/tla.nix`](../nix/tla.nix)) over this folder, using an everystate pinned by hash from
npm, and prints how many distinct states each spec covers. CI runs the same check as part of
`checks.x86_64-linux.lint`, and `checks.x86_64-linux.lint.tla` runs it alone. To read the counterexample trace of one
guard's broken config:

```sh
dev verify FlowLifecycle.GuardInFlightOpen
```

The dev shell puts that everystate on `PATH`, so you can also run a spec's own config by hand from the checkout's root:

```sh
everystate -workers auto -config tla/FlowLifecycle.cfg tla/FlowLifecycle.tla
```

`npx -y everystate@0.4.3 …` also works. everystate exits 0 when every invariant holds, and 12 when one breaks.

## Guards, and what `dev verify` proves

Each fix is a boolean constant in its spec, called a *guard*: what the code does with the guard `TRUE`, and the race
that comes back with it `FALSE`. Every guard is in the code today except `EndMadeNeverListed`, the fix #1655 asks for
(see [MuxReconcile](#muxreconcile)).

- `<Spec>.cfg` turns every guard on and checks every invariant. It must find no error.
- `broken/<Spec>.<Guard>.cfg` holds only an `INVARIANTS` block: the invariant the missing guard should break.
  `lune-tla` builds the config to check from `<Spec>.cfg`, with that one guard `FALSE` and that block in place of its
  invariants, so a broken config can't drift from its spec's bounds or turn off a second guard. everystate must report
  that invariant as violated (exit 12).
- Every guard that `<Spec>.cfg` turns on needs a `broken/` config, and every invariant except `TypeOK` must be broken
  by at least one of them. A property that no mutation can break proves nothing, so `lune-tla` rejects it.
- `lune-tla` reads only `SPECIFICATION Spec`, `CONSTANTS` with one `Name = Value` a line, `INVARIANTS` with one name a
  line, and `CHECK_DEADLOCK FALSE`, each entry indented four spaces. It rejects any other line, even one TLC accepts
  (`INVARIANT X`, `G=TRUE`), rather than miss a guard or an invariant in it.

`TypeOK` lists the shapes a variable can take, each with only the fields that state has, so a transition into a state
the code can't be in breaks it. Keep it that tight when you add a field or a state.

A guard stays in its spec for as long as the code has the fix. When the code moves on, change the action that models it
and the tables here, then update the *Confirmed against* line below once you've re-read the code it touches. When a
model finds a new race, add the fix as a guard and say here that the code doesn't have it yet.

**Confirmed against:** `786df628` (main, 2026-12-26). Every action below was re-read against that commit. Paths are
under `crates/`.

## FlowLifecycle

One worktree, which `layouts` adds once and may drop for good. The daemon reads its folder and then queues up to two
Starts, while `core` queues what it knows of the worktrees on the same channel. One flow at a time, unattended or
interactive, with its opener and take-over threads and the user's Pause, Resume, RetryStep, TakeOver and Abort.

| Guard | Issue | Breaks without it |
|---|---|---|
| `IgnoreStaleWorktrees` | #927: `flows` ignores a `WorktreesKnown` older than the last, and keeps a worktree seen at a later revision than the snapshot | `StartedFlowSurvivesCoreSync` |
| `RefuseGoneWorktree` | #927: a Start whose folder was read before the worktree went is refused | `NoFlowOutlivesItsWorktree` |
| `GuardInFlightOpen` | #928: while an unattended opener is out, Start and every control but Pause and Abort are refused | `AtMostOneActiveAgent` |
| `BindTakeOverToGeneration` | #929: the actor opens the take-over's terminal, and only if the flow's generation hasn't moved | `AtMostOneActiveAgent` |
| `CloseAbandonedInteractive` | #930: an interactive view that opens after the flow moved on is held by the pause or closed, like an unattended one | `NoOrphanedStepView` |

| Action | Rust |
|---|---|
| `LayoutsAddsWorktree`, `LayoutsDropsWorktree`, `LayoutsChangesElsewhere` | any change to the projects → `luned/src/projects/file.rs` `Store::tell` sends `core::Command::Projects { projects, revision }` |
| `CoreHearsProjects`, `CoreTellsFlows` | `luned/src/core.rs` `Command::Projects`; `notify_flows` tries to send the latest revision until `told_revision` has it |
| `DaemonReadsFolder(mode)`, `DaemonSendsStart` | `luned/src/daemon.rs` `start_flow`: `worktree_folder` answers `Rooted { dir, project, revision }`, then `flows::Command::Start` carries it |
| `FlowsHearsWorktrees` | `luned/src/flows/mod.rs` `handle_command` (`WorktreesKnown`) → `luned/src/flows/worktrees.rs` `Worktrees::known_at`; `domain/src/flows.rs` `retain_worktrees` |
| `FlowsHearsStart` | `luned/src/flows/mod.rs` `start_flow_on_terms` → `check_start` → `Worktrees::saw` |
| `WorkerOpensTerminal(w)`, `WorkerFailsToOpen(w)` | `luned/src/flows/mod.rs` `spawn_open_terminal`'s thread → `luned/src/layouts.rs` `OpenShipStep` or `OpenNamedTerminal`; `replace` closes the view it `replaces` |
| `FlowsHearsOpened(w)`, `FlowsHearsUnopened(w)` | `luned/src/flows/mod.rs` `handle_worker_done`, `abandoned`; `domain/src/flows.rs` `on_view_opened`, `late_view_opened`, `pause_opening_step` |
| `StepExits(v)` | the step's process ends, on its own or by its stop file → `luned/src/layouts.rs` `heard_listed`, `step_running`; for a ship, its exit file → `luned/src/flows/ship_steps.rs` `ship_step_running` |
| `ControlPause` | `domain/src/flows.rs` `FlowRun::on_pause` |
| `ControlReopen` | Resume from `StoppedResumes::Restart` (`resume_from_pause` → `enter_stage`) and RetryStep, both behind `luned/src/flows/mod.rs` `busy_wait` |
| `ControlResumeWaiting` | Resume from `StoppedResumes::WaitInteractive` |
| `ControlTakeOverRunning` | `domain/src/flows.rs` `on_take_over` → `StoppingForTakeOver`; `luned/src/flows/mod.rs` starts the `flow-takeover` thread |
| `ControlTakeOverPaused` | TakeOver from Paused: `luned/src/flows/mod.rs` `open_take_over`, or a focus of the view it holds |
| `ControlAbort` | `domain/src/flows.rs` `FlowRegistry::control` |
| `TakeOverWorkerHearsEnd(t)`, `TakeOverWorkerGivesUp(t)` | `luned/src/flows/mod.rs` `wait_for_step_end` reports `StepEnded` or `TakeOverFailed` |
| `FlowsHearsStepEnded(t)`, `FlowsHearsTakeOverFailed(t)` | `handle_worker_done` for the current generation, `abandoned` for an older one |

Invariants:

- `AtMostOneActiveAgent`: at most one unattended step runs in the worktree, and at most one agent that isn't already on
  its way out. No take-over opens after its generation was superseded (`openedStale`). A take-over's agent is the
  user's and isn't counted, so Resume may start a step while one is still open.
- `NoOrphanedStepView`: once every opener has been heard, the only step view still open is the flow's.
- `StartedFlowSurvivesCoreSync`: a started flow on a worktree that `layouts` still holds, and that nobody aborted, is
  not dropped from `flows`' registry.
- `NoFlowOutlivesItsWorktree`: once `flows` has heard everything `layouts` and `core` had to say, a worktree that went
  has no flow.

**A window the code has on purpose.** Only unattended openers are tracked (#937), so Pause then Resume, or Abort then
Start, before an interactive opener reports can leave two interactive agents open. The older one closes as soon as its
report is heard. `Leaves` is that exemption: a view an opener is about to replace, or one whose opener was superseded
and hasn't been heard. Without it `AtMostOneActiveAgent` breaks.

Bounds: `MaxViews = 3` terminals, `MaxRevision = 2` changes to the projects, `MaxStarts = 2`, `MaxGeneration = 4`, at
most 2 messages on the flows channel. With 3 views, 3 revisions and 5 generations it also holds, over 7.8 million states
and half a minute, so CI runs the smaller one. Safety only: no fairness, and `CHECK_DEADLOCK FALSE`.

Where the model differs from the code at `786df628`:

- A worktree's id is drawn at random and never given again, so the model's worktree doesn't come back.
- `StepExits` may happen at any time, or never. In the code a step told to stop reads its stop file, which only makes
  the exit more likely, so the model has no stop file.
- `ControlReopen` stands for every control that opens the step again, from any phase that allows one of them.
- A ship's unattended steps share one terminal, its ship's log, and a step starts there only once `flows` hears its
  opener and writes the order (`luned/src/flows/ship_steps.rs` `ordered_step`). One heard too late never starts. The
  model gives each step a view of its own that runs as soon as it opens, as review flows do, so it allows more than a
  ship does.
- A failed opener always closes the view it replaces. The code leaves it open when the opener panics or can't start
  (`WORKERS_MAX` run already, or no thread), and when a `StepOrder` is too long to be written.
- Not modelled: step success and stage advance, the landing phases and their openers, `network_retry_in_flight`, a
  merged flow still removing its worktree, `handle_mux_replaced`, Antigravity's sign-in, and daemon restarts.

## MuxReconcile

Two `lune-mux` instances, 1 and 2, and two views. Mux 1 starts out holding `v1`, which `layouts` knows as `Heard::Seen`,
and `owns` watches it. Its terminals may end, it may empty or crash, and `layouts` opens `v2` and restores what it lost.

| Guard | Issue | Breaks without it |
|---|---|---|
| `KeepMadeOnEnd` | #931: `Emptied`, `Crashed` and `Unreached` keep the terminals made since `owns` began that watch | `LiveMadeNotWiped` |
| `DropMadeBeforeWatch` | #931: they drop those made before it, and a listing takes them as seen, so it ends those it doesn't hold | `NoDeadTerminalStaysKnown` |
| `AlwaysWakeOwns` | #931: `layouts::made` always wakes `owns`, not only when no terminal is `Heard::Seen` | `NoMissedOwnsWake` |
| `ReapTimedOutSpawn` | #932: `lune-mux` closes or never places a terminal whose `NewTerminal` caller gave up | `NoOrphanedMuxTerminal` |
| `CloseUnheldMade` | #958: when `layouts` hears a terminal made for a view that left the store while it waited, it closes that terminal in `lune-mux` | `NoOrphanedMuxTerminal` |
| `EndMadeNeverListed` | #1655, **not in the code yet**: a listing says up to which terminal `lune-mux` had placed, and ends one placed by then that it doesn't hold | `NoDeadTerminalStaysKnown` |

| Action | Rust |
|---|---|
| `Mux1LosesTerminal(v)` | `mux/src/mux.rs` `Mux::ended` or `Mux::lost` → `Model::close_placed`; the last one leaves `Model::Ended(Ending::Emptied)` |
| `Mux1Crashes` | process death, or `Model::end_unreached` |
| `OwnsHearsListing` | `mux/src/serve.rs` `watch` streams the latest listing → `luned/src/mux/own/server.rs` `followed` → `luned/src/owns.rs` sends `layouts::Command::Listed` |
| `OwnsHearsEnd` | `luned/src/owns.rs` `follow` sends `Emptied { since }` for `Followed::Emptied`, and `Crashed { since }` for `Lost`, `Incompatible` and errors |
| `OwnsWakes` | `woken.recv_timeout` in `follow`, then the next round with a new `since`; with no mux to reach, `Unreached { since }` |
| `LayoutsOpens(v)` | `luned/src/layouts.rs` `Change::Open` into the store, then `Call::Make` to the `layouts mux` thread (`luned/src/layouts/calls.rs`) |
| `LayoutsRestores(v)` | `restore_begin` → `Call::Tags` → `adopt` for one still live, `remade` for one that isn't |
| `MuxMakes` | `luned/src/mux/own/server.rs` `made_in_worktree` (`on_started`), answered as `Answer::Made { at }` |
| `MuxTimesOut` | `Server::make` passes its `MADE` deadline, and `mux/src/mux.rs` `Asker` is dropped |
| `MuxFinishesTimedOutSpawn(v)` | `Reserved::start` → `Model::place`, which refuses a `Slot::Abandoned` |
| `LayoutsHearsMade` | `luned/src/layouts.rs` `heard_made` → `made`, as `Heard::Seen` if the last listing holds its key, or `reap` |
| `LayoutsHearsUnmade` | `unopened` for an open; a restore keeps the view and tries again |
| `LayoutsDropsViewBeingMade` | any change that takes the view out of the store while its make is out, such as the projects file read again |
| `MuxReaps` | the `layouts mux` thread runs `Terminals::closed` for `Call::Reap`; closing the last terminal empties `lune-mux` here too |
| `LayoutsHearsOwns` | `Command::Listed` and `Command::Emptied` (`heard_listed`), `Command::Crashed` and `Command::Unreached` |

Invariants:

- `LiveMadeNotWiped`: a view in the store that is live in the current `lune-mux` is known there, or its `Answer::Made`
  has yet to be heard.
- `NoOrphanedMuxTerminal`: every terminal live in the current `lune-mux` belongs to a view in the store, or its
  `Answer::Made` has yet to be heard, or its close is out.
- `NoMissedOwnsWake`: while `owns` sleeps and a terminal known to `layouts` is live in mux 2, a wake is waiting for it.
- `NoDeadTerminalStaysKnown`: once `owns` has told `layouts` the latest listing of the running `lune-mux`, `layouts`
  knows no terminal that isn't live in it.

**The race still open (#1655).** A shell's terminal is closed by `lune-mux` as soon as the shell exits. If that happens
before `layouts` hears the make's answer, the listings that held it were left to that answer (#992), or were never sent,
as the watch only sends the latest. The answer then takes the terminal in as `Heard::Made`, later than the watch's
`since`, so no listing of that watch ends it: it stays in its layout, dead, until `owns` begins another watch or the
user closes it. `dev verify MuxReconcile.EndMadeNeverListed` prints the shortest way there. A command's terminal isn't
affected, as `lune-mux` goes on listing it once it has ended.

Bounds: `Views = {"v1", "v2"}`; the clock runs 1..7; at most 2 messages from `owns` to `layouts`; one make or reap at a
time. A third view and a clock of 9 also hold.

Where the model differs from the code at `786df628`:

- Mux 2 never ends and never loses a terminal, so a second crash isn't modelled, nor `restore_attempts` giving one up.
- `at` is when `lune-mux` placed the terminal. In the code it is when the `layouts mux` thread heard the answer, a
  little later.
- `owns` wakes only when told. The code also wakes on the socket folder's watcher and every `SWEEP`, so a missed wake
  costs 2 s at most there.
- `OwnsWakes` finds no mux at once. The code first tries 50 times, 20 ms apart, while `mux.sock` exists.
- A restore of a terminal still live is one step, `Call::Tags` and its answer in one.
- An answer already on its way when luned's `MADE` deadline passes is still lost: `lune-mux` counts it as answered, so
  that terminal stays. After an open no view holds it, and it runs until it ends; after a restore the next round adopts
  it by its tag. The model has no such answer.
- Not modelled: `Followed::Ahead`, a listing not read whole, sleeping terminals, `Call::Close` and `Call::Shut`, and a
  store that is no longer kept (`Holding::Unkept`, which reaps like a view that left).

## DaemonStartup

luned 1 serves at t = 0. Once in a run it may end, by finding itself alone or by losing its socket, and once in a run a
SIGTERM (`dev install`, a newer lune's `stop`, a manual kill) may end any luned, whose stopper may start another. A
client runs `reach` with its `START` deadline. Time moves in 1 s ticks, and only when no client or luned must act first.

| Guard | Issue | Breaks without it |
|---|---|---|
| `BoundDrain` | #933: a luned that ends waits `DRAIN` at most for its open streams before it exits and lets `luned.lock` go | `ClientNeverStarvedToTimeout` |
| `ReplaceStoppedLuned` | #934: when the luned that lune started dies of SIGTERM, `reach` goes to `Starting::Replacing` and then starts another | `ClientNeverStarvedToTimeout` |

| Action | Rust |
|---|---|
| `DaemonIsAlone` | `luned/src/daemon.rs` `stand` (`ALONE`) → `serve` unbinds and drains, still holding its claim |
| `DaemonLosesSocket`, `DaemonNoticesSocketGone(d)` | `luned.sock` is removed or taken over; `stand` finds `Found::Lost` at its next `SWEEP` |
| `DaemonFinishesDrain(d)` | `timeout(DRAIN, drained)` ends; `luned/src/bin/luned.rs` `main` returns, and its locks go |
| `DaemonClaims(d)` | `main` → `Claim::take`, which exits `ANOTHER_RUNS` = 3 when refused |
| `DaemonListens(d)` | `projects::take`, then `serve` → `Claim::bind`, within `LISTENS_WITHIN` |
| `ExternalSigterm(d)`, `StopperStartsAnother` | no luned code: luned installs no SIGTERM handler, and its stopper starts its own |
| `ClientStarts`, `ClientReaches`, `ClientGivesUp` | `lune/src/daemon.rs` `reach`: the deadline, `probe`, and the check of the deadline |
| `ClientSpawns` | `Starting::NotYet` with `folder::claimed` not `Held` → `start` |
| `ClientHearsChildEnd`, `ClientReplacesStopped` | `daemon.child.try_wait()`: `ANOTHER_RUNS` → `NotYet`; SIGTERM → `Replacing` → `NotYet` |
| `Tick` | `wait_for_event` in `reach`, `SWEEP` and the timeouts above |

The constants match the code: `START` = 15 s (`lune/src/daemon.rs`), and `DRAIN` = 2 s, `SWEEP` = 2 s and
`LISTENS_WITHIN` = 3 s (`luned/src/daemon.rs`).

Invariant:

- `ClientNeverStarvedToTimeout`: the client never passes its `START` deadline because a luned that ended still held
  `luned.lock`, or because the one it started was stopped and `reach` stopped trying.

Bounds: 4 luneds, a clock of 0..18, one client. The model also holds with a `START` of 11 s and breaks at 10 s, where a
lost socket, a drain and a stopped replacement add up to the whole deadline. So 15 s leaves 4 s to spare.

Where the model differs from the code at `786df628`:

- A luned that has its claim always listens within `LISTENS_WITHIN`. The code makes room for that time (its asserts keep
  `HELD_WAIT_MAX` under it and `DRAIN + LISTENS_WITHIN` within `START`), but nothing stops a slower one.
- `projects.lock` isn't modelled on its own. A luned holds it as long as `luned.lock`, so the next one, which claims
  `luned.lock` first, finds both free.
- `STOPPER_STARTS` (100 ms) is less than a tick, so `Replacing` ends within the same second.
- Not modelled: other exit codes, `Reached::Incompatible`, `REACH_ATTEMPTS_MAX` and `START_SPAWNS_MAX` (32, far above
  what 4 luneds reach).
- #926's model also checked `AtMostOneServingDaemon`. It was dropped because the lock alone gives it: `TypeOK` says that
  a luned that serves holds `luned.lock`, and one luned holds it.
