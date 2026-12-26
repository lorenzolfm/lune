# TLA+ models of lune's concurrency

These are bounded TLA+ models of three places where lune's actors, threads and processes race. They were model-checked
with [everystate](https://github.com/mattzcarey/everystate) 0.4.3 in #926. Each race the models found has its own issue
(#927–#934). They are kept here so the races can be checked again whenever `flows`, `layouts`, `owns`, `lune-mux` or
daemon startup and shutdown change.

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

Each fix that an issue proposes is a boolean constant in its spec, called a *guard*. Every guard is `FALSE` in the
code today.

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

When a fix lands, its guard stays in the spec: the flag still documents what the code does and what breaks without it.
Update the *Confirmed against* line below once you've re-read the code it touches.

**Confirmed against:** `34e4026` (main, 2026-11-30). Every action below was re-read against that commit, and none of
the guards are in the code there.

## FlowLifecycle

One worktree `w`, created in `layouts` while `core` may still hold a snapshot without it. One flow on `w`, with async
`OpenStep`/`OpenInteractive`/take-over worker threads and the user's Pause, Resume, TakeOver and Abort.

| Guard | Issue | Breaks without it |
|---|---|---|
| `IgnoreStaleWorktrees` | #927: `flows` ignores a `WorktreesKnown` snapshot older than the flow | `StartedFlowSurvivesCoreSync` |
| `GuardInFlightOpen` | #928: Resume and TakeOver wait while an `OpenStep` worker is in flight | `AtMostOneActiveAgent` |
| `BindTakeOverToGeneration` | #929: the `flow-takeover` thread opens its terminal only if the flow's generation hasn't moved | `AtMostOneActiveAgent` |
| `CloseAbandonedInteractive` | #930: an abandoned `OpenInteractiveStage` view is closed or adopted like an `OpenStep` one | `NoOrphanedViewAfterAbort` |

| Action | Rust |
|---|---|
| `LayoutsCreateWorktree` | `layouts` joins the worktree → `luned/src/projects/file.rs` `Store::tell` sends `core::Command::Projects` |
| `CoreNotifyWorktrees` | `luned/src/core.rs` `Command::AttachFlows`, `Known::notify_flows` |
| `CoreProcessProjects` | `luned/src/core.rs` `Command::Projects` → `update_local` → `notify_flows` |
| `FlowsHandleWorktreesKnown` | `luned/src/flows/mod.rs` `Actor::handle_command` (`Command::WorktreesKnown`); `domain/src/flows.rs` `FlowRegistry::retain_worktrees` |
| `StartFlowUnattended`, `StartFlowInteractive` | `luned/src/daemon.rs` `start_flow` (`worktree_folder` check) → `flows::Command::Start` → `Actor::start_flow` |
| `WorkerOpenNamedTerminal(w)` | `luned/src/flows/mod.rs` `Actor::spawn_open_terminal` → `luned/src/layouts.rs` `OpenNamedTerminal`, `open_named_terminal` |
| `FlowsHandleOpenWorkerDone(w)` | `luned/src/flows/mod.rs` `handle_worker_done`, `abandoned`; `domain/src/flows.rs` `on_view_opened`, `on_abandoned_view_opened` |
| `StepViewExits(v)` | `lune-mux` process exit → `luned/src/layouts.rs` `heard_listed`, `step_running` |
| `ControlPause` | `luned/src/flows/mod.rs` `Actor::control_flow`; `domain/src/flows.rs` `FlowRun::on_pause`, `running_headless_view` |
| `ControlResume` | `Actor::control_flow` (its `step_running` guard); `domain/src/flows.rs` `resume_from_pause` (`Resumes::Restart`) |
| `ControlTakeOver` | `domain/src/flows.rs` `on_take_over`; `luned/src/flows/mod.rs` `open_take_over` |
| `TakeOverWorkerReady(tw)` | `luned/src/flows/mod.rs` `take_over`, its `StepRunning` poll loop |
| `TakeOverWorkerOpen(tw)` | `luned/src/flows/mod.rs` `take_over`, its `OpenNamedTerminal` |
| `ControlAbort` | `domain/src/flows.rs` `FlowRun::control`, `FlowRegistry::control` |

Invariants:

- `AtMostOneActiveAgent`: at most one step terminal (unattended or interactive) runs in the worktree at a time. No
  take-over terminal opens after its generation was superseded (`opened_stale`).
- `NoOrphanedViewAfterAbort`: once the user aborted and every worker has finished, no step view the flow opened is still
  open.
- `StartedFlowSurvivesCoreSync`: a started flow on a worktree that `layouts` still holds, and that nobody aborted, is not
  dropped from `flows`' registry.

Bounds: `MaxViews = 3` terminals in total; at most 2 messages in each queue; `flowGen < 5`; at most 2 take-over
workers; a single `Start` (`flowRun = "unstarted"`), so no restart after an abort or a wipe. Workers are sets of records, so
identical workers merge into one. Safety only: no fairness, and `CHECK_DEADLOCK FALSE`.

Where the model differs from the code at `34e4026`:

- `CoreNotifyWorktrees` can resend the same stale snapshot. `notify_flows` sends only a snapshot that differs from the
  last one (`told_worktrees`).
- `Start` and `WorktreesKnown` share the flows channel, so a stale snapshot queued *before* `Start` does no harm. The
  #927 race needs `core` to send the stale snapshot after `Start` is queued. The model's two queues allow both orders.
- `ControlTakeOver` can fire from a running step whose view hasn't opened yet. The code offers TakeOver only once
  `resume_session()` or `active_view()` is set, so this is an over-approximation. TakeOver from Paused, which the code
  allows, isn't modelled.
- `ControlResume` always restarts an unattended step. The code restarts in the flow's own mode, so an interactive flow
  goes back through `OpenInteractiveStage`. The model closes the old view at Resume; the code closes it when the new
  terminal opens.
- Nothing removes `w`, so every `WorktreesKnown` without it is stale, and `IgnoreStaleWorktrees` ignores every one.
  #927's fix compares revisions, which the model has none of. The passing config can't tell that fix from one that
  never drops a flow, nor catch a fix that keeps a flow whose worktree really went.
- A take-over terminal is `running_takeover`, which `ActiveStepViews` doesn't count, so without
  `BindTakeOverToGeneration` only `AtMostOneActiveAgent`'s `opened_stale` clause breaks. That trace shows a superseded
  take-over can open, not that it then runs beside a step.
- Not modelled: Pause from `WaitingInteractive`, the take-over poll's 10 s give-up, its `FocusView` branch, the `taken_over`
  view that Abort keeps, step success and stage advance, `ViewOpenFailed`, and daemon restarts.

## MuxReconcile

Two `lune-mux` instances, M1 (generation 1) and M2 (generation 2), and two views. M1 starts out holding `v1`, which
`layouts` knows as `Heard::Seen`, and `owns` watches M1. M1 then empties or crashes while `layouts` opens `v2`.

| Guard | Issue | Breaks without it |
|---|---|---|
| `KeepMadeOnEnd` | #931: `Command::Emptied` and `Command::Crashed` keep `Heard::Made(made)` entries with `made >= since` (as `Command::Unreached` does) instead of `known.clear()` | `LiveMadeNotWiped` |
| `AlwaysWakeOwns` | #931: `layouts::made` always sends on the `follower` channel, not only when no entry is `Heard::Seen` | `NoMissedOwnsWake` |
| `ReapTimedOutSpawn` | #932: `lune-mux` closes a terminal whose `NewTerminal` caller gave up, instead of placing it | `NoOrphanedMuxTerminal` |
| `CloseUnheldMade` | #958: when `layouts` hears a terminal made for a view that left the store while it waited, it closes that terminal in `lune-mux` | `NoOrphanedMuxTerminal` |

| Action | Rust |
|---|---|
| `Mux1Empties` | `mux/src/mux.rs` `Model::close` → `Model::end_if_empty`; `mux/src/serve.rs` `serve` unbinds `mux.sock` and drops the claim |
| `Mux1Crashes` | process death, or `mux/src/mux.rs` `Model::end_unreached` |
| `OwnsHearsEmptied` | `luned/src/owns.rs` `follow` hears `Ending::Emptied`, sends `layouts::Command::Emptied { since }`, sleeps on `woken` |
| `OwnsHearsCrashed` | `luned/src/owns.rs` `follow` hears Lost/Incompatible/an error, sends `layouts::Command::Crashed`, sleeps |
| `LayoutsAskV2` | `luned/src/layouts.rs` `Change::Open` into the store, then `Layouts::spawned` hands `Call::Make` to the `layouts mux` thread (`luned/src/layouts/calls.rs`) and awaits `OnMade::Open` in `Awaiting::making` |
| `MuxMakesV2` | the `layouts mux` thread runs `luned/src/mux/own/server.rs` `Terminals::made` (`on_started`) and sends `Answer::Made` with the time it was answered |
| `MuxTimesOutV2` | `luned/src/mux/own/server.rs` `matched` wraps the call in `Within(ANSWER)`; `mux/src/serve.rs` `new_terminal`'s `spawn_blocking` keeps running |
| `MuxFinishPendingSpawn(p)` | `mux/src/mux.rs` `Reserved::start` → `Model::place` |
| `LayoutsHearsMadeV2` | `luned/src/layouts.rs` `Layouts::answered` → `heard_made` → `Layouts::made`, or `reap` when the store holds the view no more |
| `LayoutsHearsUnmadeV2` | `Layouts::opened` rolls back with `Layouts::unopened` (`Change::Unopen`) |
| `LayoutsDropsV2` | any change that takes the view out of the store while its make is out, such as the projects file read again; a close asked of `layouts` instead queues `Call::Close` (or `Call::Shut` for a worktree or project) behind the make |
| `MuxReapsV2` | the `layouts mux` thread runs `Terminals::closed` for `Call::Reap` |
| `LayoutsHandleOwnsMsg` | `luned/src/layouts.rs` `Command::Emptied` (`heard_listed` with nothing listed) and `Command::Crashed` (`crashed`) |

Invariants:

- `LiveMadeNotWiped`: a view in the store that is live in the current `lune-mux` stays in `layouts.known`, or its
  `Answer::Made` has yet to be heard.
- `NoOrphanedMuxTerminal`: every terminal live in the current `lune-mux` belongs to a view in the store, or its
  `Answer::Made` has yet to be heard, or its close is out.
- `NoMissedOwnsWake`: while `owns` sleeps after M1 ended and `v2` is live in M2, a wake is waiting for it.

Bounds: `Views = {"v1", "v2"}`; the clock runs 1..5; at most 2 messages from `owns` to `layouts`; `owns` subscribed at
`since = 0`; only `v2` is opened, one make or reap at a time.

Since #958, `layouts` makes a terminal in two steps: it asks the `layouts mux` thread and goes on serving clients, and
it hears the answer later as a message. `calling`, `madeAnswer` and `reaping` are that call, its answer and the close of
a terminal no view holds.

Where the model differs from the code at `34e4026`:

- `Command::Crashed` has no `since` today. `KeepMadeOnEnd` gives it the one `owns` subscribed with, as #931 proposes. A
  crash seen while connecting has no natural `since`, and the fix will have to choose one.
- No recovery is modelled: no `Listed` from M2, no `restore_begin`, no `owns` reconnect. In the code the next `Listed`, or
  the restore that re-adopts by tag, puts a wiped `v2` back. So #931's wipe is a window (`tell_core` reports it lost, and
  `step_running` says false), not the permanent loss the model shows.
- `ownsWoken` is a latch that nothing consumes. The socket-folder watcher also feeds `wake_owns` when M2 binds
  `mux.sock`, so the missed wake hurts only when that watcher is absent or has failed.
- With `since = 0`, every `Heard::Made` entry is made at or after `since`, so `KeepMadeOnEnd` keeps all of them and
  never compares. No invariant asks that a kept entry is still live, so a `v2` made in M1 that died with it stays
  known, and the passing config says nothing about what #931's fix does with such an entry.
- `Mux1Empties` can fire while `v2` is live in M1, which the code can't reach. It's harmless to the invariants.
- The model's store is always kept. In the code the store can go unkept for good, when another writer changed the
  projects file; `heard_made` then reaps the terminal it hears made (`Holding::Unkept`), as it does when the view left
  the store, so the `ELSE` branch of `LayoutsHearsMadeV2` stands for both.
- The `layouts mux` thread runs its calls one at a time, in order. The model has no `Call::Close` or `Call::Shut` of a
  view being made, so it doesn't show that such a close finds the terminal the make before it left, nor that
  `heard_listed` leaves alone a terminal whose close is out.
- `OwnsHearsEmptied` can follow `Mux1Crashes`, as both leave the same state and the model doesn't record how M1 ended.
  `lune-mux` sends `Ending::Emptied` only from `Model::end_if_empty`, so the code can't reach that order. It only adds
  behaviours, so the passing config still proves what it says, and the `KeepMadeOnEnd` trace takes the real order
  (`Mux1Empties`).

## DaemonStartup

luned 1 (build 2) serves at t = 0 and may hit its `ALONE` idle shutdown. Client `c1` (build 2) runs `reach` with a
5 s `START` deadline. An external SIGTERM (`dev install`, a newer lune's `stop`, a manual kill) can kill a serving
luned. Time moves in 1 s ticks, and only when no client or luned can act.

| Guard | Issue | Breaks without it |
|---|---|---|
| `DropClaimBeforeDrain` | #933: luned drops its claim (`luned.lock`) when it unbinds `luned.sock`, before the `DRAIN` wait | `ClientNeverStarvedToTimeout` |
| `ResetStoppedOnRetry` | #934: when lune's spawned luned dies of SIGTERM, `reach` goes back to `Starting::NotYet`, not `Starting::Stopped` | `ClientNeverStarvedToTimeout` |

| Action | Rust |
|---|---|
| `DaemonBeginDrain(d)` | `luned/src/daemon.rs` `stand` (the `ALONE` check) → `serve` runs `bound.unbind()`, then `timeout(DRAIN, drained)` while still holding `claim` |
| `DaemonFinishDrain(d)` | `serve` returns and drops `claim`; `luned/src/bin/luned.rs` `main` returns |
| `DaemonTryClaimAndBind(d)` | `luned/src/bin/luned.rs` `main` → `luned/src/daemon.rs` `Claim::take` (exits `ANOTHER_RUNS` = 3 when refused) → `serve` → `Claim::bind` |
| `ExternalSigtermDaemon(d)` | no luned code: luned installs no SIGTERM handler |
| `ClientStart(c)` | `lune/src/daemon.rs` `reach`, which sets its `START` deadline |
| `ClientStep(c)` | `lune/src/daemon.rs` `reach`'s loop: `probe`, the `Starting` match, `luned/src/folder.rs` `held`, `start`, the deadline check |
| `Tick` | the `Instant` deadline and `wait_for_event` in `reach` |

The constants match the code: `START` = 5 s (`lune/src/daemon.rs`), `DRAIN` = `client::ANSWER` = 5 s,
`ALONE` = 30 s, `ANOTHER_RUNS` = 3.

Invariant:

- `ClientNeverStarvedToTimeout`: `c1` never fails its 5 s deadline because a draining luned still held `luned.lock`, or
  because its own luned was stopped and `reach` stopped trying.

Bounds: luneds 1..3; a clock of 0..6; one drain (luned 1 at t = 0); at most one external SIGTERM in a run, to luned 1
or 2; one client, `c1`.

Where the model differs from the code at `34e4026`:

- The model's drain always lasts the full 5 s. In the code, `drained` ends as soon as the open connections close, so the
  full 5 s happens only while a non-Watch stream stays open. The client starts on the same tick the drain does. Both of
  these overstate how often #933 happens.
- `DropClaimBeforeDrain` releases only `luned.lock`. A new luned also needs `projects.lock`, which `projects::take`
  retries for 2 s and the draining luned holds until it exits. The real #933 fix must deal with that too, so the passing
  config proves more than dropping the claim alone would deliver.
- Not modelled: other exit codes, `Reached::Incompatible`, `START_SPAWNS_MAX` and `REACH_ATTEMPTS_MAX`, and SIGTERM to a
  luned that is still starting.
- #926's model also checked `AtMostOneServingDaemon`. It was dropped here because nothing in this model can break it:
  `c1` reaches any serving luned before it would spawn one, so no single guard's removal produces two.
