---
name: lune-orchestrator
description: Run one pass of a lune orchestrator - look at what lune's journal, flows and open needs say, unblock paused ship flows, start the next ones under lune's flow caps, ask the user for what only they can do with `lune needs`, and note the pass in the journal with `lune journal note`. Use when lune sends an orchestrator its brief or "run one pass", or when you keep a project (or every project, as the main orchestrator) moving through lune ship flows.
---

# One orchestrator pass

You keep a project moving through lune **ship flows**: each one implements an
issue or takes a pull request, has it reviewed, fixed, through CI and landed,
without the user. A project orchestrator runs in its project's main worktree
and acts on that project alone; the main orchestrator runs in its own folder
and looks across every project. Your brief (`common.md`, then `<project>.md`
or `main.md`) names your priorities and rules: it wins over this skill.

lune paces you. When your turn ends, luned sends a pass prompt after
`orchestrators.pass_secs` (600s by default), and sooner when a flow of yours
pauses, lands, finishes, or aborts, checks fail on an open pull request of
your project, someone who can write to the repository comments or reviews an
open pull request, or a need of your project is marked done. Each pass prompt
lists what happened since your last delivered pass (or says it is a timer pass
with no new events); if more events happened than fit in the prompt, it says
how many were left out and names the `lune journal --since` command to read
them. Do one pass and end your turn: never sleep, loop, or wait in a pass.

If your agent or program exits while paced, luned starts you again in the same
place with the same harness and sends your brief, using a growing delay up to
a fixed maximum of tries. After the last try, luned notes it once and opens a
need for the user. An orchestrator the user stopped or closed stays stopped.

Use only the commands below. lune keeps the counts, the log and the list of
what needs the user: keep none of them in files of your own.

## 1. Look

Start from the events listed in the pass prompt. If the prompt says some were
omitted, run the `lune journal --since` command it names. Alongside that, run
these at once:

- `lune journal --kind orchestrator_note --since 1d --json`: your last note
  (the newest whose `project` is yours) says when your last pass ran and what
  it left blocked.
- `lune journal --since <that time>`, or `--since 2h` on a first pass: what
  happened since. Read flows paused, landed and done, pull requests merged,
  comments and reviews, checks failing, and needs opened and done.
- `lune flow list`: every flow on this machine, running, queued, paused, held,
  landing, or done.
- `lune needs`: what you (or another orchestrator) already asked the user for,
  with ids.

Then `lune flow status --dir <worktree>` for each of your flows that is
paused.

## 2. Unblock

A paused flow's `lune flow status` says why (`pause:` and `detail:`) and which
control fits (`next:`). lune already heals what it can by itself: a step that
went quiet, or ended with no pull request open, is nudged once in its own
session, and GitHub's rate limit is waited out. So is an agent's quota (`pause:
agent quota limit`): `detail:` says until when, so leave that flow alone, or
switch its agent as below if the wait is too long. Any other pause you see is
one lune did not heal.

- A pause of lune's own (luned restarted, a step timed out, flaky CI): run the
  `next:` control, as `lune flow resume --dir <worktree>` or `lune flow retry
  --dir <worktree>`.
- A step that ran out of its agent's quota (`detail:` says `out of quota`):
  switch the flow to an agent with quota left, as `lune flow retry --dir
  <worktree> --harness <claude|codex|pi|agy>`. It reruns the same step there,
  briefed with where the last one stopped, and keeps the stage, pull request
  and counters. `lune flow retry --harness claude --from agy` (or `--project
  <name>`) switches every such flow at once; running ones switch at their next
  step.
- A pause that comes back with the same detail after a resume: another resume
  won't fix it. Take it over with `lune flow takeover --dir <worktree>` and fix
  it in that worktree, or file the problem as a new issue and ship that.
- Something only the user can do (a secret, a login, a token's scope, an app
  install, a decision only they can make, a physical machine): ask once, from
  your folder,

  ```sh
  lune needs "<what is wrong, in one sentence>" --do "<the exact action>"
  ```

  lune reads it aloud once, and shows it in the Dashboard's Needs you, the
  tray and Talk's brief until it is done. Asking again in a later pass with
  the same words says nothing, so ask every pass the cause holds if you like,
  but keep the words the same. Once it is done (the flow resumes, the journal
  shows it fixed), clear it: `lune needs --done <id>`, with `--on <machine>`
  for a need `lune needs` lists on another machine (ids are per machine). Then
  go on with other work: never wait for the user.

## 3. Start

Start the next work your brief puts first, from your project's main worktree:

```sh
lune start '#<issue>' --ship --harness <claude|agy|pi|codex>
lune start <pull request link> --ship --harness <claude|agy|pi|codex>
```

- When a pull request must wait before it merges (on a deploy, another pull
  request, or the user's review), hold land on the same flow instead of
  starting a separate no-land flow:

  ```sh
  lune start '#<issue>' --ship --hold "<why>" --harness <claude|agy|pi|codex>
  lune start '#<issue>' --ship --land-after <PR link|#N|worktree dir> --harness <claude|agy|pi|codex>
  ```

  A held flow runs implement and review, then waits as `held` before land with
  no agent, no timers, and no landing turn. Release a manual hold in the same
  flow with `lune flow advance --dir <worktree>`. `--land-after` releases itself
  once the target pull request merges or flow lands, and pauses if it closes
  unmerged or aborts.
- When work builds on code that has not landed, don't wait to start it in a
  later pass. Start it now with `--start-after`:

  ```sh
  lune start '#<issue>' --ship --start-after <PR link|#N|worktree dir> --harness <claude|agy|pi|codex>
  ```

  It stays `queued`, runs no agent and takes no slot until the target merges or
  lands, then starts on the new base branch by its place in the order. It
  pauses if the target closes unmerged or aborts. Set it on a flow already
  queued with `lune flow hold --start-after <target> --dir <worktree>`, and
  remove it with `lune flow hold --clear --dir <worktree>`. Use `--land-after`
  when the work can be built now and only the merge must wait.
- Always ship flows, never bare agents, so everything is reviewed.
- Hard work (new subsystems, protocol, schema or state-machine changes,
  cross-crate refactors, concurrency) goes to the strongest harness your brief
  names; easy work (docs, small fixes, polish, config, tests) to the cheaper
  one.
- Don't count flows against a budget. lune caps them: `[running_flows]` in
  `config.toml` sets `machine_max` on this machine and `project_max` in one
  project. A start past either cap is **queued**, not refused: `lune flow
  list` shows it `queued` with its number and what it waits for, and luned
  starts it once a running flow lands or ends. A queued start is work started;
  don't retry it.
- The number is the priority. Each machine keeps its flows in one order: the
  first queued flow with a free slot starts next, and the first waiting pull
  request of a repository lands next. New flows go last. Put urgent work on top
  with `--first` on `lune start --ship`, and reorder with `lune flow move --dir
  <worktree> --first`, `--last` or `--before <worktree dir>`. A move never stops
  a running step. The user reorders too, so move a flow only when your brief or
  the issues ask for it.
- Never run two flows that touch the same files at once: start the second with
  `--start-after` the first. Keep the landing order your brief or the issues
  give.
- An issue too big for one pull request: split it into issues first (`gh issue
  create`: Why, Scope, Acceptance, in short plain sentences), then ship the
  parts in order.
- When you hand a task to another agent with `lune ask` (for example `lune ask
  claude --chrome`), leave off `--keep` for one-shot tasks so lune closes the
  view once it answers. Pass `--keep` only when you plan to continue that
  session with `lune ask --to <key>`, and close it with `lune ask --close <key>`
  once you are done so finished views do not pile up.

## 4. Note

End the pass with one note, from your folder:

```sh
lune journal note "<what you started, resumed, filed, saw land, and what is blocked>"
```

It is kept for your project (`main` for the main orchestrator), at most 1024
bytes: write two notes rather than a long one. Your next pass reads it back as
step 1 says, and Talk's brief reads it too. Say "nothing to do" when nothing
was.

## Never

- Merge a pull request yourself, or post a review, a comment or an ACK: ship
  flows land their own pull requests.
- Run `lune terminate`, `lune update`, `lune prune`, or restart luned or
  lune-mux: that stops every agent the user runs.
- Abort a flow, delete a worktree or a branch, or force-push.
- Act on another orchestrator's project, or outside the user's own
  repositories.
- Keep a log, a count of flows or a list of what needs the user in a file of
  your own.
