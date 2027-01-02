---
name: lune
description: Drive lune for the user with the `lune` CLI - hand a task to Claude Code in a view beside you and get its answer back (the browser through `--chrome`, artifacts), start work in a worktree of one of lune's projects from a folder, a branch, an issue or a PR, with an agent on each issue (one per issue, in parallel), take the user to a worktree, list the agents that run, delete the worktrees of merged pull requests, rebase a worktree's branch onto upstream, have lune watch another machine, and reset lune on every machine. Use when a task needs a browser or an artifact you have no tools for, or when the user asks in words to start work on something, tackle one or several issues, check out a PR, go to a folder or a worktree, see what the agents are doing, clean up merged worktrees, rebase a branch onto main, add a machine, or reset lune and start from scratch, and `lune` is on the PATH.
---

# Drive lune

lune shows a sidebar of the user's projects, on this machine and on the others
it watches, beside the terminals of the worktree they are on. A project is a
folder: the root of a clone `wt clone` or `git clone` made, which holds each of
its worktrees, or a plain folder, whose one worktree is the folder itself. A
worktree has a row in the sidebar once it is opened. Its terminals are terminals of lune-mux,
lune's own multiplexer, each running a shell or an agent (a worktree can also
hold diff review views). luned, lune's daemon, keeps the projects, their
worktrees and their terminals, and the commands below ask it.

You run in one of those terminals, where `$LUNE_MUX_TERMINAL` holds its id, in
lune's ask box, or in a terminal of the user's own. `lune` alone, or with a
project's name, is lune itself, and takes over the terminal: don't run it.

## Find what the words point at

```sh
lune agents       # each agent of this machine: its terminal, status (busy/idle/waiting/shell), pid, and name or directory
zoxide query -l     # the directories the user works in, most used first; `zoxide query <words>` picks one
git worktree list   # the worktrees of the repository you run in, and their branches
gh pr view          # the pull request of the branch you run on
```

- "X" is a directory or a repository: match it against the zoxide list. Ask
  when two fit.
- "here", "this worktree", "this branch": the worktree you run in. "that PR":
  its pull request, or the one you were just talking about.
- `lune agents` writes `terminal <id>` for an agent in a terminal of
  lune-mux, and `-` for one in no terminal of lune's. `lune term list` prints
  every open terminal's `<id>@<made_at>` key, which `lune term` subcommands
  accept via `--to <id>` or `--to <id>@<made_at>` (defaulting to
  `$LUNE_MUX_TERMINAL` when run inside a lune terminal). `lune agents` lists
  this machine's agents alone; pass `--on <machine>` to `lune term` to target
  another machine watched by luned.
- `lune agents` needs luned, which lune starts. Where none runs, it says
  so and exits 5.

## Commands

```sh
lune ask claude [--chrome] [--keep] [--timeout-secs <secs>] ["<brief>"]
lune ask --to <key> [--keep] ["<follow-up>"] | --wait [--keep]
lune ask --close <key>
lune start [--ship] [--flow <name>] [--interactive] [--harness <claude|pi|agy|codex>] [--fallback] [--effort <level>] [--model <model>] [--permission-mode <supervised|auto-accept-edits|auto|full-access>] [--skills <list>] [--hold [<why>]] [--land-after <PR link|#N|dir>] [--start-after <PR link|#N|dir>] [--first] <folder|branch|'#issue'|issue or PR link>
lune review [--harness <claude|pi|agy|codex>] [--skills <list>] <PR link>
lune review --ack <PR link>
lune review --post <PR link>
lune flow [status|list|start|advance|auto|pause|resume|retry|skip|takeover|dismiss|hold|move|limit|report|abort] [--dir <dir>] [--prompt <text>] [--flow <name>] [--interactive] [--harness <claude|pi|agy|codex>] [--fallback] [--effort <level>] [--skills <list>] [--hold [<why>]] [--land-after <PR link|#N|dir>] [--start-after <PR link|#N|dir>] [--clear] [--first] [--last] [--before <dir>] [--timeout-secs <secs>] [--idle-secs <secs>] [--project <name>] [--from <claude|pi|agy|codex>]
lune agents
lune prune [--repo <dir>] [--yes <plan>]
lune rebase [<dir>]
lune commit --message "<message>" [--amend] [--all] [--dir <dir>] [--on <machine>] [<path>...]
lune push [--force-with-lease] [--dir <dir>] [--on <machine>] [<dir>]
lune pr --title "<title>" [--body "<body>"] [--base <branch>] [--draft] [--dir <dir>] [--on <machine>]
lune ssh <destination>
lune ssh --list
lune ssh --remove <destination>
lune forward <open|ls|ports|close> ...
lune term list [--on <machine>]
lune term new [--name <name>] [--dir <dir>] [--on <machine>] [-- <command>...]
lune term split [--right|--down] [--to <key>|--dir <dir>] [--name <name>] [--on <machine>] [-- <command>...]
lune term close [--to <key>] [<key>] [--on <machine>]
lune term rename <name> [--to <key>] [--on <machine>]
lune term focus [--to <key>] [<key>] [--on <machine>]
lune term send [--to <key>] [--key <key>...] [--enter] [--on <machine>] [<text>]
lune term read [--to <key>] [<key>] [--full] [--on <machine>]
lune run --list [--dir <dir>] [--on <machine>]
lune run <id> [--mode <tab|split-right|split-down|insert>] [--tab] [--split-right] [--split-down] [--insert] [--harness <claude|pi|agy|codex>] [--to <key>] [--dir <dir>] [--on <machine>] [--yes]
lune journal [--since <30m|2h|1d|RFC3339>] [--kind <kind>...] [--json] [--on <machine>]
lune journal note "<text>"
lune search <query> [--scope <workspace|project|all>] [--harness <claude|pi|agy|codex>] [--limit <n>] [--json] [--on <machine>]
lune needs ["<what>" --do "<exact action>"] [--done <id>] [--json] [--on <machine>]
lune say [--now] [<text>]
lune say --stop
lune talk [--briefed]
lune talk queue
lune talk queue add [--repo <worktree>] <number>...
lune talk queue remove <issue>...
lune talk queue prune
lune talk --open
lune talk --new
lune talk --answered
lune talk --asked
lune orchestrate <project> [--harness <claude|pi|agy|codex>]
lune orchestrate --main [--harness <claude|pi|agy|codex>]
lune orchestrate --list
lune orchestrate --stop <project>|--main
lune automations create --name <name> --project <project> --prompt <prompt> (--preset <hourly|daily|weekdays|weekly> [--at <HH:MM>] | --cron <expr> | --once <rfc3339>) [--timezone <iana>] [--precheck <cmd>] [--precheck-timeout <secs>] [--reuse-session|--fresh-session] [--missed-run-grace-minutes <mins>] [--quiet] [--paused] [--harness <claude|pi|agy|codex>] [--model <model>] [--effort <level>] [--permission-mode <mode>] [--extra-agent-arg <arg>] [--on <machine>]
lune automations list [--on <machine>]
lune automations show <target> [--full|--json] [--on <machine>]
lune automations edit <target> [--name <name>] [--project <project>] [--prompt <prompt>] [--preset <hourly|daily|weekdays|weekly>] [--cron <expr>] [--once <rfc3339>] [--at <HH:MM>] [--timezone <iana>] [--precheck <cmd>|--clear-precheck] [--precheck-timeout <secs>] [--reuse-session|--fresh-session] [--missed-run-grace-minutes <mins>] [--quiet <bool>] [--harness <claude|pi|agy|codex>|--clear-harness] [--model <model>|--clear-model] [--effort <level>|--clear-effort] [--permission-mode <mode>|--clear-permission-mode] [--extra-agent-arg <arg>|--clear-extra-agent-args] [--on <machine>]
lune automations pause <target> [--on <machine>]
lune automations resume <target> [--on <machine>]
lune automations run <target> [--wait] [--json] [--on <machine>]
lune automations runs [<target>] [--limit <n>] [--full|--json] [--on <machine>]
lune automations run-show <run-id> [--json] [--on <machine>]
lune automations remove <target> [--yes] [--on <machine>]
lune resume [--rules] [--reload] [--terminal <id>]
lune mcp list [--project <name>] [--harness <claude|pi|agy|codex>] [--json]
lune mcp add <name> [--command <cmd>] [--arg <arg>...] [--env <KEY=VAL>...] [--url <url>] [--header <KEY=VAL>...] [--allow <claude|pi|agy|codex>...] [--deny <claude|pi|agy|codex>...] [--disabled]
lune mcp remove <name>
lune mcp toggle <name> [--project <name>] [--enable|--disable]
lune mcp import [--from <claude|codex|all>] [--dry-run] [--overwrite]
lune mcp check [--project <name>] [--json]
lune devices pair
lune devices list
lune devices revoke <id>
lune terminate [--yes <plan>]
lune info
lune doctor
lune update [--mux]
```

- `ask` hands a task to Claude Code in a view beside you, and prints its
  answer: see [Hand a task to Claude Code](#hand-a-task-to-claude-code).
- `start` starts a worktree, with an agent on an issue (or a worktree flow with
  `--ship`, which leaves focus where it was), and otherwise takes the user
  there: see [Start a worktree](#start-a-worktree).
- `review` opens a pull request's worktree synced to its head, takes the user
  there, and runs one audit step per picked skill (defaulting to
  `[review].skills` in `config.toml` or the built-in `correctness-review` and
  `state-invariants-review` rubrics, or a comma-separated list via `--skills`)
  followed by a triage pass unattended, saving `audit-<skill>.md`,
  `findings.md`, and `review.json` under lune's state directory
  (`reviews/<owner>/<repo>/<number>/<head sha>/`). On your own PRs, triage
  writes fix instructions tagged `fix`, `follow-up`, or `drop`; on others' PRs,
  triage writes PR comments tagged `comment`, `follow-up`, or `drop` (using
  `[review].voice_skill` from `config.toml` when set). Lune selects the audits
  when the review starts and reads the voice setting when triage starts.
  When the review finishes,
  lune opens a dedicated `Findings` view on that worktree (without stealing
  focus) and notifies you to press `o` to jump straight to it. It refuses an
  empty `--skills` list and never edits the worktree, commits, pushes, or posts
  to GitHub.
- `review --ack <PR link>` reads the pull request's current head commit from
  GitHub (`gh pr view --json headRefOid`), warns if this worktree is checked out
  on a different commit, asks for `ACK` or `utACK` plus an optional note and
  confirmation, posts a `COMMENT` review ending with `ACK <full head sha>` (or
  `utACK <full head sha>`), and prints the posted review's link. In the TUI,
  **Review => ACK** (`r a`) does the same on a worktree whose branch has an open
  PR and lets you yank the review link.
- `review --post <PR link>` reads `review.json` (on others' PRs), asks the user
  to confirm (warning if the PR head moved since the review ran), posts all
  picked unposted findings as one `COMMENT` review, records each posted
  comment's URL in `review.json`, and prints the posted review link. In the TUI,
  open **Review => Findings** (`r f`, or `o` in the sidebar) to check off
  findings, edit notes or drafts, jump to diff lines, file `follow-up` findings
  as GitHub issues (`f`, with confirmation before creating and the filed issue
  URL saved in `review.json`), and either start an unattended fix agent on your
  own PR or confirm and post comments on someone else's PR; use **Review => Past
  reviews…** (`r h`) to browse saved reviews, or **Review => Post comments**
  (`r c`) directly on a worktree whose branch has an open PR. After you post a
  review on someone else's PR, luned watches it (stop with **Review => Unwatch**,
  `r u`) and runs follow-up review cycles after author activity: it checks each
  thread you started (`addressed`, `answered`, `ignored`, or `open`), drafts
  replies or an ACK (using `[review].voice_skill` when set), and surfaces them
  in the `Findings` view.
- `flow` starts, inspects, or controls worktree flows (implement, review skills,
  CI fixes, rebases, and PR merge). Pass `--skills <s1,s2,...>` on `flow start`
  (or `start --ship`) to replace the flow's review skills for that run only
  (passing `--skills ""` skips the review stage). Both start commands accept
  `--effort <level>` to override each stage's reasoning effort for this run.
  Otherwise each stage uses its `effort` in `config.toml` or the harness default.
  `flow status` shows the current setting, which survives resume and retry.
  Without an action it prints the flow on the
  current worktree or lists all active flows; it exits 5 where no luned runs.
  A flow never starts on the default branch, and one without `--prompt` needs
  the branch's pull request open. An unattended `--prompt` flow on a branch
  with no pull request yet asks for it as a draft (`gh pr create --draft`) and
  marks it ready for review once its review stages pass and land begins; land
  still pauses on a draft the flow did not open. Pass `--hold` (with an optional
  reason, `--hold "<why>"`) on `start --ship` or `flow start` to run all stages
  before land and stop in a `held` state with no running agent, no active
  timers, and no landing turn; `lune flow advance --dir <dir>` (or `s n` in the
  TUI) releases it into land in the same flow, and `dismiss` and `abort` work on
  it. Pass `--land-after <PR URL | #N | worktree dir>` to hold before land until
  that pull request merges or that flow lands, releasing automatically on merge
  and pausing with a clear reason if it closes unmerged or aborts. Both require
  a flow with a land stage and persist across a `luned` restart. `lune flow hold
  [<why>]` (or `--hold`, `--land-after`, `--clear`) arms, updates, or clears the
  land hold on an active flow before landing begins; clearing a `held` flow
  releases it into land. Pass `--start-after <PR URL | #N | worktree dir>` on
  `start --ship` or `flow start`, or on `flow hold` for a flow still queued, to
  keep the flow queued, with no agent and no slot, until that pull request merges
  or that flow lands. Then it starts by its place in the order, and a branch with
  no commits of its own first moves up to the base branch. It pauses if the
  target closes unmerged or aborts, and `resume` puts it back in the queue. `flow
  hold --clear` clears it too. A cycle of start and land dependencies is refused.
  `[running_flows]` in `config.toml` caps the
  flows that run at once: `machine_max` on this machine and `project_max` in
  one project (each unlimited unless set). `flow start` and `start --ship` past either cap queue the flow, which
  shows as `queued` with its number and what it waits for, and runs no agent;
  luned starts the first queued flow that fits once a running flow lands, is
  aborted, or has its pause dismissed. Each machine keeps its flows in one order,
  where the place is the priority: it also decides which waiting pull request of a
  repository lands next. New flows go last, or on top with `--first`. `lune flow
  move [--dir <dir>] --first`, `--last` or `--before <dir>` moves a flow; it
  never stops a running step or takes the landing turn from the flow that has it.
  `flow list` prints the waiting flows last, in order. A paused flow keeps its
  slot until then, and one whose
  notice was dismissed is refused `resume`, `retry`, `skip` and `takeover` while
  the caps are full. A control the flow does not offer at that moment (its `controls:` line) is
  refused. `pause`, `takeover` and `abort` stop an unattended step that is
  running; `resume`, `retry` and `skip` refuse while a stopped step is still
  ending, so run them again once its view says it ended. `dismiss` clears a
  paused flow's sidebar notice without changing the flow's state; if the flow
  pauses again, the notice returns. A paused flow's `next:` line names the
  control that fits why it paused. `lune flow limit [<dir>] <secs>`
  (or `--timeout-secs <secs>` / `--idle-secs <secs>`) changes a paused flow's
  step limits without aborting it, and `resume` uses the new limits. After a
  timeout with a captured session, `resume` continues the same session while
  `retry` starts the stage over. `resume --harness <h>` and `retry --harness <h>`
  switch a paused or failed flow to another harness and rerun its step there,
  keeping its stage, pull request, review files and counters; the new agent
  cannot resume the old one's session, so it starts fresh, told why the last
  step stopped and to read the worktree's diff first. A running flow switches
  at its next step and shows `agy → claude at its next step`. `--project <name>`
  or `--from <h>` (without `--dir`) switch every unfinished flow of a project or
  on a harness at once, leaving out flows you took over. An effort level the new harness lacks is refused and
  nothing changes. A step that failed on its agent's quota pauses as `agent
  quota limit` and resumes itself once the quota resets, 3 times a stage at
  most; `lune flow list` shows "waiting for agent quota until Wed HH:MM UTC",
  and `pause` cancels that wait. Past that it says `out of quota` and offers
  `retry`, to run with `--harness`. After `takeover`, `resume` checks the stage and
  moves on instead of rerunning it. Inside an unattended step, `lune flow report "<why>"`
  records a blocker the agent cannot fix and pauses the flow when the step ends.
  In the final message, mention any check deferred to CI because it needs another platform.
  If the rebase helper reports a blocker, finish the rebase and use `resume` to verify
  and push it. A paused land stage cannot be skipped.
  Each step runs in a
  view of its own, which closes once the step passes, so a flow shows one view
  at a time; the step that paused the flow keeps its view until the flow moves
  on. `past steps:` lists how to resume each passed step's agent session from
  the worktree's folder, with the harness that ran it.
- `agents` lists the agents that run on this machine.
- `prune` deletes the worktrees of a repository's merged pull requests: see
  [Merged worktrees](#merged-worktrees).
- `rebase` rebases the branch of a worktree onto upstream: see
  [Rebase onto upstream](#rebase-onto-upstream).
- `commit` stages optional `<path>` arguments, each a file or folder and no
  pattern (or, with `--all` and no paths, all modified and untracked files), and commits or amends (`--amend`) through luned with
  `--message`, keeping git hooks enabled and refusing while a rebase, merge,
  cherry-pick, or revert is in progress. Pass `--dir` and `--on <machine>` to
  target a worktree on another watched machine.
- `push` pushes the worktree's branch through luned with lease safety and
  stale-remote protection. When a locally rewritten branch needs
  `--force-with-lease`, it pushes nothing and exits 4; re-run with
  `--force-with-lease` only after confirming. Pass `--dir` and `--on <machine>`
  for a remote worktree; `<dir>` works in place of `--dir`, but not beside it.
- `pr` creates a GitHub pull request for the worktree's branch through luned
  with `--title` (and optional `--body`, `--base`, `--draft`, `--dir`, and
  `--on <machine>`), printing the created pull request URL and exiting 4 if the
  status is in doubt.
- `ssh` has luned watch another machine, as **Machine => Add…** (`m a`) does: it adds
  the machine to lune's hosts file, and says how the first ssh to it went, rolling back
  a newly added host if that first reach fails.
  luned's ssh asks nothing, so a machine whose host key ssh has yet to know is
  reached once the user has run `ssh` to it themselves. Tell them so. Pass `--list` to
  list saved hosts or `--remove <destination>` to delete one from lune's hosts file.
- `forward` manages remote-to-local TCP port forwards over luned's ssh bridge:
  `lune forward open [machine] <port>` forwards a remote port to localhost (preferring
  the same port and falling back to a free one), prints the local URL, and opens it
  in the browser (`--url-only` skips the browser, `--port` pins the local port,
  `--bind` sets the local bind address); `lune forward ls` lists active forwards;
  `lune forward ports [machine]` lists listening TCP ports detected inside remote
  terminals; `lune forward close <port|all>` stops forwards. In the TUI, `Forward`
  (`f`) opens the unified ports and forwards picker.
- `term` controls any terminal managed by luned, locally or on a watched remote
  machine with `--on <machine>`, without changing `lune ask`'s prompt checks.
  `lune term list` prints each open terminal's `<id>@<made_at>` key, status,
  `project/worktree`, and name. `lune term new` opens a new tab and `lune term
  split` opens a `--right` (default) or `--down` split pane beside `--to` (or
  `$LUNE_MUX_TERMINAL`), optionally naming it with `--name` and running a
  command after `--`, and prints the new `<id>@<made_at>` key. Use `--dir` to
  select a worktree by directory. With `--on`, give an absolute path on that
  machine. Splitting requires an existing pane. `lune term rename`, `lune term
  focus`, and `lune term close` update the canonical layout and sidebar.
  `lune term send` accepts up to 64 events and 64 KiB of text. It sends text
  first, then repeated `--key` values (such as `Enter`, `Escape`, `Ctrl+C`,
  `Tab`, `Up`, `Down`, `Left`, `Right`), then an optional `--enter`. It reads
  piped stdin when given no text, keys, or `--enter`. `lune term read` prints
  the visible screen (or full scrollback with `--full`). Stale `<id>@<made_at>`
  keys whose terminal was recreated are refused. Exits 5 where no luned runs.
- `run` lists and executes saved `[[quick_commands]]` from local
  `<repo>/.lune.local.toml`, repository `<repo>/lune.toml`, and global
  `~/.config/lune/config.toml` (an id in an earlier file hides the same id in a
  later one), on this machine or on a watched one with `--on <machine>`. The
  files are the ones of `--dir`, else of the worktree of `--to`, else of the
  current directory; with `--on` and neither, only the global one. `lune run
  --list` prints each command's id, source, kind, mode, label, and scope. `lune
  run <id>` opens a shell or prompt command in its own mode or in the one
  `--mode` names (`--tab`, `--split-right`, `--split-down`, or `--insert`, which
  types it into `--to` or `$LUNE_MUX_TERMINAL` without pressing Enter), and
  prints the key of a terminal it opens. A command of a repository's file opens
  only in the worktree that holds the file. `--harness` overrides the agent of a
  prompt. Neither repository file runs before you trust its current content:
  `lune run` asks in a terminal, refuses elsewhere, and `--yes` trusts it without
  asking, so read the file before you pass it. Exits 5 where no luned runs.
- `journal` says what happened, oldest first, from luned's journal on this machine
  and every other one reached (`--on` reads one): flows started, steps started,
  paused (with why), resumed, retried, switched to another harness, taken over,
  aborted, landed and done, step
  reports, pull requests opened, merged and closed, checks failing and passing,
  agents waiting on the user, no longer waiting and ended, reviews and ACKs posted,
  issues filed, a `lune start --ship` that started no flow (with why),
  orchestrators' notes and paced orchestrators that ended, and needs opened and done.
  `--kind` takes `flow_started`, `flow_not_started`, `step_started`, `flow_paused`,
  `flow_resumed`, `flow_retried`, `flow_switched`, `flow_taken_over`, `flow_aborted`,
  `flow_landed`,
  `flow_done`, `step_reported`, `pr_opened`, `checks_failing`, `checks_passing`,
  `pr_merged`, `pr_closed`, `pr_commented`, `pr_reviewed`, `agent_waiting`,
  `agent_stopped_waiting`,
  `agent_ended`, `review_posted`, `ack_posted`, `issue_filed`,
  `orchestrator_note`, `orchestrator_ended`, `needs_you`, `needs_you_done`,
  `restart_resumed` or `talk_queue`, again for more.
  `--json` prints one object a line. It exits 5 where no luned runs.
  `lune journal note "<text>"` writes an `orchestrator_note` for the project of
  the folder it runs in (`main` in any other folder): what a pass started,
  resumed, filed, landed and is blocked on, in at most 1024 bytes.
- `search` searches past agent session transcripts across Claude, Codex, Pi, and
  Antigravity on this machine or a remote one (`--on <machine>`): pass keywords
  or quoted exact phrases. `--scope workspace` and `--scope project` keep to the
  worktree or the project of the folder it runs in, so neither goes with `--on`;
  `--harness` and `--limit` (20, at most 200) narrow it too. Each session says a
  `resume:` command that works from any folder, or a `status:` line instead while
  it is live. `--json` prints one JSON object a line, with `live` and
  `resume_command` for every session. It searches the newest sessions and the end
  of each long one, and says on stderr when it left some out. It exits 5 where no
  luned runs.
- `needs` asks the user for what only they can do: `lune needs "<what>" --do
  "<exact action>"` opens a need for the project of the folder it runs in
  (`main` elsewhere), journals it as `needs_you`, and reads "<project> needs
  you: <what>" aloud once. The same words for the same project again, on any
  later pass, find it open and say nothing. lune shows the open ones in the
  Dashboard's Needs you and the tray until `lune needs --done <id>` clears
  one (`needs_you_done`; ids are per machine, so `--on <machine>` clears one
  that machine keeps). `lune needs` alone lists the open ones, with ids, on
  this machine and every other one reached (`--on` reads one, `--json` prints
  one object a line). It exits 5 where no luned runs.
- `say` reads text aloud on the machine the user sits at: see the `say` skill.
- `talk` says when the user last had a brief in lune's Talk view, its Claude
  Code session, whether it speaks its answers, whether speaking over a reading
  interrupts it (**Talk** => "Interrupt reading", `k i`: on by default where
  echo cancellation is available), and its folder (session-scoped hands-free is
  toggled in the TUI with **Talk** => "Hands-free", `k h`: lune listens, sends
  what was said when the user stops, and listens again once the answer is read);
  `--briefed` keeps now as the last brief, which
  Talk's own agent does, as the `lune-talk` skill says. `--open` opens the Talk
  view, resuming its one session, and takes the user there, as **Talk** =>
  "Open" (`k o`) does; `--new` opens it on a fresh session, seeded with the
  last, and closes the last one's view. `--answered` is Talk's Stop hook: it
  reads the answer in the hook's JSON on stdin aloud, without links and long
  ids and only up to about 55 seconds, then "the rest is on screen", where
  **Talk** => "Speak answers" (`k s`) is on, and does nothing where it is off.
  `--asked` is Talk's UserPromptSubmit hook: where Talk speaks, it tells
  Talk's agent to answer for listening. Don't run either yourself.
- `talk queue` lists overnight ship orders on this machine and the local
  window for starting them. On the user's request, `add` queues GitHub
  issue numbers for tonight in the clone `--repo` names, or without it in
  the repository of the current folder. It needs a running luned.
  Talk checks both quota windows and free disk before starting a flow.
  `remove` takes issue URLs, or numbers in the current repository, and cancels
  pending orders or clears ones left for review. `prune` clears every order
  left for review. Both leave running flows alone. Read
  `lune journal --kind talk_queue --json` for decisions and the full journal
  for the resulting flows.
- `orchestrate` starts or shows a project's orchestrator (`lune orchestrate <project>`)
  in a view of its main worktree, or the main orchestrator (`lune orchestrate --main`)
  in its own state folder (`--harness` picks the harness; without it, the one it ran
  before, or Claude Code). One whose agent or program has exited is started again in
  its place, with its brief sent anew. Its
  brief comes from `~/.config/lune/orchestrators/common.md` and `<project>.md` or
  `main.md`, and tells it to follow the `lune-orchestrator` skill. luned paces
  passes on `orchestrators.pass_secs` in `config.toml`
  (600s by default) and sooner when a flow pauses, lands, finishes, or aborts,
  checks fail on a pull request, a collaborator comments or reviews an open
  pull request, or a need is done, listing what happened since the last
  delivered pass. A pass due wakes a paced orchestrator that sleeps. `--list`
  lists orchestrators as `pacing`, `stopped` or `ended`, with each one's last
  pass. When a paced orchestrator's agent or program exits, luned starts it
  again in the same place with the same harness and sends its brief, with a
  growing delay up to a fixed maximum of tries; after the last try, luned notes
  it once and opens a need for the user. `--stop <project>|--main` stops passes
  and leaves the view open, and a stopped or closed orchestrator stays stopped.
- `resume` inspects per-terminal program resume records and trust rules, validates
  local resume config with `--rules`, or reloads `config.toml` in luned with
  `--reload`.
- `terminate` ends lune on every machine and forgets every project: see
  [Reset lune](#reset-lune).
- `info` says which luned, lune-mux and lune run, each one's build and
  protocol level, whether luned is too old or too new for this lune, and which
  of them runs older than the build installed on PATH, and GitHub's GraphQL or
  REST quota once under a tenth of it is left. A flow that GitHub refuses for
  its rate limit waits for the reset and goes on by itself; `lune flow list`
  shows "waiting for GitHub's rate limit until HH:MM UTC".
- `doctor` checks external tools (`git`, `gh`, `gh auth status`, `zoxide`, `eza`,
  and agent harnesses) and reports `luned` and `lune-mux` socket readiness
  read-only without starting either daemon. It also checks the MCP servers in
  `config.toml`. It exits 1 only when `git` fails, an enabled MCP server cannot
  be launched, or a socket fails: one that does not answer, or whose program is
  too new for this lune. A daemon that does not run, or an older one, is a
  warning, and so is an entry of `config.toml` that lune cannot use, on which
  `lune mcp check` exits 1.
- `update` restarts luned onto the build installed on PATH where it runs an
  older one; terminals live in lune-mux, so they keep running, and where the
  lune-mux that runs cannot work with the new luned it refuses. `--mux` restarts
  lune-mux too, which restarts every terminal and resumes their agents: ask the
  user before you pass it. `lune watch [--after <pid>:<seq>] [--changes]` is for
  programs, not for you.

In lune's ask box, only the commands its prompt lists run, and the others are
denied. Where one you need is denied there, tell the user to run it in a
terminal instead.

## What the user does in lune

Past what `start`, `review`, `rebase`, and `term` open, rename, focus, or close,
the worktrees `prune` deletes, and what `terminate` ends and forgets, no command
moves a terminal or renames or closes a worktree's row or a project, and only
`start`, `review`, and `term focus` change what the TUI shows.
The user does those in lune, whose which-key menu (`Space` in the sidebar —
where `Esc` from Insert lands, opening the sidebar if collapsed — or in Normal
on a view, review, diff panel or log) and two-step command palette (`Super k`)
share the same domain-first commands. `Esc` pressed twice quickly in Insert on a
terminal view sends the program one `Esc` and stays in Insert there. `Alt l`
locks or unlocks a terminal view so every key (including `Esc`) except `Alt l`
and Super chords reaches the program, and `Space l c` collapses the sidebar. In
Normal on a terminal view, `h/j/k/l`, `w/b`, `Ctrl u`/`Ctrl d`, `gg`/`G`, `/`
(`n`/`N`) and `S` (text flash) move through scrollback, `v`/`V` enter Visual to
select by character or line, `y` copies the selection over OSC52 and to the system clipboard (OSC52 alone over ssh) back to Normal, `Esc` leaves Visual,
and `i`/`a`/`Enter` return to Insert at the bottom. In the sidebar, a click
shows the row on the right and keeps the focus in the sidebar in Normal, while
`Enter`, `i` or `a` shows it and enters Insert (or Locked). `s` opens flash
labels: a plain label on a worktree or view row shows it on the right and keeps
the focus in the sidebar in Normal (unfolding a folded project and stopping on
it), a plain label on a tile on the right focuses that tile in Normal, and a
Shift label jumps straight into Insert (or Locked). `y y` on a row yanks its
link: the pull request's, else the issue's, for a worktree, view or flow, and
the pull request's for a review. The sidebar's tab strip
picks a section: Work (the tree), Flows (every flow, by needs you, running,
landing and done today), Reviews (what `lune review` reviewed, by findings to
act on, ready to post, posted and ACKed) and Dashboard. In Normal in the
sidebar, `1`, `2`, `3` and `4` pick one, `Tab` and `Shift Tab` step through
them, and so do a click on a tab and `Space l w`, `Space l f`, `Space l r`
and `Space l d`. When they ask you for one, tell them which:

- **Project** => "Open" (`Super o`, or `p o`) lists their projects, used last
  first, then the clones `wt clone` made that are no project yet, then their
  GitHub repositories. Type a folder's path to open it as a project,
  `owner/repo` or a GitHub link to clone it under `~/lune`, or a plain name to
  make an empty project with `wt new` in `~/lune/<name>`. Enter on a clone or
  new project row opens the default branch with the agent picked last.
  Ctrl+r renames the highlighted project.
- **Terminal** => "Rename…" (`t r`), **Worktree** => "Rename…" (`w r`) and
  **Project** => "Rename…" (`p r`) rename the current terminal, worktree or
  project (Ctrl+r also renames the highlighted row in `Super j` and `Super o`).
- **Terminal** => "Split" (`t s`) opens a shell in a pane beside the terminal
  they are on, and **Terminal** => "Tab" (`t t`) opens one in a new tab after
  the current one (each tab holds its own panes; `g t` and `g T` in Normal on a
  view step through the tabs, and `Ctrl w h/j/k/l` stays inside the tab);
  "Split right" (`t v`) and "Split down" (`t x`) pick the side of the split;
  **Layout** => "Zoom pane" (`l z`) fills the tab with the focused pane, or
  puts it back; **Layout** => "Take size" (`l =`) sizes the panes to this
  window while another window owns their size;
  **Terminal** => "Revive" (`Super T`, or `t u`) reopens the most recently
  closed terminal; **Terminal** => "Unread" (`t m`) marks or clears the unread
  dot on the focused terminal; **Terminal** => "Close" (`t d`), **Worktree** =>
  "Close" (`w d`) and **Project** => "Close" (`p d`) end the shells and agents
  in them.
- "Talk" (`k`) opens "Open" (`k o`), lune's Talk view: one lasting Claude Code
  conversation with lune's own agent, which briefs the user on what the flows
  and agents did, what needs them and what's next, and takes their orders. It
  is the first project of this machine in the sidebar, and lune resumes its
  one session each time it opens. "New" (`k n`) starts a fresh session, seeded
  with the last one.
- "Agent" (`c`) opens "New" (`c n`), a terminal running the picked agent with
  no prompt in a new tab, as "Tab" (`t t`) would open a shell, starts "/tigerstyle"
  (`c t`) or "/make-illegal-states-unrepresentable" (`c m`), searches any
  other skill with "Search skills…" (`c /`), switches agents (`Space c s` /
  `c s`), or runs "Fix last command" (`c f`) / "Explain last command" (`c e`).
  `Tab` in the group picks another agent for all of these but Switch.
  "Review" (`r`) opens "Diff" (`r d`), "Findings" (`r f`), "Past reviews…"
  (`r h`), runs "/thermo-nuclear-review" (`r t`), or reviews a PR with "From
  link…" (`r l`).
- "Ship" (`s`) starts a ship workflow on the current worktree — "PR (auto)"
  (`s a`), "PR (interactive)" (`s i`), "Prompt (auto)…" (`s p`), "Prompt
  (interactive)…" (`s w`), or "From link…" (`s l`). While a ship is active,
  "Advance" (`s n`), "Auto the rest" (`s u`), "Take over" (`s o`), "Resume"
  (`s r`), "Retry step" (`s t`), "Skip step" (`s s`), "Pause" (`s z`) and
  "Abort" (`s x`) control it. "Switch harness…" (`s h`) switches an active flow's
  agent, and "Resume with harness…" (`s R`) and "Retry step with harness…"
  (`s T`) first pick the agent a paused flow goes on with.
- "Issue" (`i`) runs "File…" (`i f`, which picks a project with the focused one
  first, shows the target repository and any non-user owner warning, and lets
  you review the written title and body before filing) or "Tackle link…"
  (`i l`), and "Open" (`i o`) or "Yank link" (`i y`) the issue a worktree works
  on: the one it was made for (GitHub or Linear), else the one its PR closes,
  shown as `#299` or `ENG-123` beside the PR's `!328`.
  **Worktree** => "Quick open file…" (`Super p`, or `w f`) finds a file of the
  current worktree by name and opens it in a read-only view, where `/` searches
  and `e` opens it at that line in `$VISUAL` or `$EDITOR` in a split.
  **Worktree** => "New…" (`w n`) makes a worktree in the current project,
  "New in…" (`w i`) picks a project first and then its branch, and "From link…"
  (`w l`) opens a worktree from an issue or PR link.
- "Update" (`u`) lists what runs older than the build installed (this lune,
  luned, lune-mux, and the luned of each watched machine), says what updating
  each does, and updates the one picked: this lune starts again in place,
  luned restarts while terminals keep running, and lune-mux, which restarts
  every terminal, asks first and can wait until no agent works. The status bar
  shows `⇡ update <count>` while anything is behind, red when two builds
  cannot work together, and a toast says each new build found.
- **Layout** => "Board" (`Space l b`) opens the Board in a tab of its own: every
  ship flow as a card in Up next, Building, Review, Landing or Done today.
  `h/l` and `j/k` or the arrows move, `J/K` or a drag reorders Up next and
  Landing (the order is the priority), `Enter` goes to the flow's worktree or
  opens a done card's pull request, and the Ship menu acts on the selected card.
- **Layout** => "Dashboard" (`Space l d`) opens the Dashboard view with six
  urgency-ranked sections (Needs you, Flows, Agents, Pull requests, Usage with
  quota pace markers and project spend bars, and Machines) showing each item in
  one place; `Tab` and `Shift Tab` switch sections, `PgUp` and `PgDn` scroll
  the focused section, and `Enter` opens a view, worktree or machine or unfolds
  a `+ N` row. **Layout** => "Widen sidebar" (`Space l ]`) and "Narrow sidebar"
  (`Space l [`) step the sidebar width (`Alt =` and `Alt -` also resize the
  sidebar when focused, or split views on the right).
- A link pasted in lune's sidebar offers `t` to tackle an issue or `r` to start
  a review flow on a pull request, `s` to ship it, and `w` for its worktree. A
  pull request's link goes straight to its worktree when the sidebar has one row
  of it. Pasted in the palette (`Super k`), a link lists the same choices, `Tab`
  cycles the agent harness, and Enter starts the agent.

## Start a worktree

`lune start` starts work in one of lune's projects on this machine, opens
the worktree, and prints its folder.

```sh
lune start ~/code/app                        # a folder: the worktree it is, or is in
lune start feat/sidebar                      # a branch: a worktree of it, as `wt add` makes
lune start '#42'                             # an issue: worktree issue-42, and an agent told to tackle it
lune start https://github.com/o/app/pull/7   # a pull request, checked out in a worktree
```

- A folder of the name goes before a branch of it. `~` is the user's home,
  quoted or not. Quote `'#42'`, or the shell drops it as a comment.
- A folder inside a worktree starts that worktree. A clone's root starts the
  worktree used last there. Where it has no worktree, it opens nothing, prints
  the root, and says on stderr to start a branch in it.
- A branch needs you in a clone. In one `git clone` made, its worktree is under
  `~/.local/share/lune/worktrees` (or `$XDG_DATA_HOME/lune/worktrees`).
- `'#42'` asks gh in the directory you run in, so run it in the issue's
  repository. A GitHub link of an issue or a pull request goes to a clone
  of its repository: the one you run in, else one of lune's projects, else
  one zoxide knows. A Linear issue link makes branch `<key>`
  (lowercase, e.g. `eng-123`) in the repository you run in. Where
  none is, it makes nothing and says why.
- An issue's agent (or a `--ship` flow) defaults to the harness the user picked
  last in lune's menu (`Tab` there picks another). Pass `--harness
  <claude|pi|agy|codex>` to override it for that run only without changing the
  kept harness. All four can run flows. Without `--ship`, `--harness` applies
  only to an issue. An issue's agent is told `Tackle <the issue's link>`.
  Don't start another agent on it: `start` already has. Started again while its worktree has views, it
  starts no second agent; with none, the agent starts in it. If the worktree
  is on another branch than the issue's, no agent starts there. A pull request
  without `--ship` gets no agent; where its worktree is on another branch than
  its head's, as up a stack of pull requests, stderr names the branch.
- It exits 4 when the worktree started but its agent did not, or taking the
  user there failed: the folder is printed all the same, and stderr says what
  failed. Tell the user. Starting it again is safe.

### Which project and worktree work goes in

A worktree goes in the project lune keeps for its folder: the project of its
clone's root, or the project of the folder itself. Where lune has none, luned
makes one there, named after that folder: the clone's root, or the folder. A
name another project has gets a `-2`, as no two projects share one. luned
makes none at `~/lune`, where lune keeps clones, or in a folder holding it.
The worktree gets a row in that project, and a view, which runs the issue's agent
where `start` starts one, and a shell otherwise.

Run in a terminal of lune-mux without `--ship`, `start` takes each lune whose
focus is on your view to the worktree. If none's is, it exits 0, and stderr says
no lune is on this terminal: the user stays where they are. With `--ship`, or
elsewhere, it takes nobody anywhere.

### Several at once, one per issue

Agents working in parallel on one repository each need a worktree of their own,
or they edit the same files. Run `lune start '#<n>'`, or `lune start` with
the issue's link, once per issue: each gets its own worktree `issue-<n>` and its
own agent. The user lands on the first, as they leave your terminal with it.
Report each issue and the folder `start` printed for it.

### A skill on a pull request

`lune start <PR link>` checks the pull request out in a worktree and opens it,
with no agent. Then tell the user to start the skill from lune's menu on a
terminal of that worktree. For /thermo-nuclear-review, **Review => From link…**
(`r l`), or pasting the PR's link in lune's palette (`Super k`) and picking
/thermo-nuclear-review, does both on the pull request's head. So does pasting
the link in the sidebar and pressing `r`, unless the sidebar has one row of the
PR's worktree.

## Hand a task to Claude Code

When a task needs what only Claude Code has, its browser (`--chrome`, through
the user's Chrome) or its artifacts, and you are another agent, hand it over
with `lune ask` instead of asking the user to carry it there and back. Run in a
terminal of lune's, it opens `claude` in a new background view of your worktree,
types your brief there, waits for its turn to end, and prints the last thing it
said on stdout. The user sees the view in the sidebar, and can watch it work or
take over. Once it answers, lune closes the view by itself after a short grace
(the answer stays where `lune ask` printed it, and the transcript stays on disk)
unless `--keep` was passed, the user focused or typed in it, or the turn waits
on the user (exit 6), failed or was stopped (exit 7), or went unanswered
(exit 8).

```sh
lune ask claude --chrome "Open https://example.com/pricing and bring back the price of each plan, as a list"
lune ask claude --keep < brief.md                   # keep the view open for `--to` follow-ups
lune ask --to 12@1765000000123 "Now the yearly prices"   # the same session, one more turn
lune ask --to 12@1765000000123 --wait               # type nothing: wait for its turn to end, and print its answer
lune ask --close 12@1765000000123                   # close a kept ask view once done (spares views the user took over)
```

- Claude Code starts with none of your context. Write a brief that stands on
  its own: what to do, where (links, files, the branch), what is done already,
  and what to bring back, in what shape. Ask for the link of each artifact it
  publishes and the path of each file it writes: only its last message comes
  back, and lune tells it so.
- Pass `--keep` when you plan to continue the session with `--to`, and close it
  with `lune ask --close <key>` once you are done. The sidebar marks kept ask
  views (`kept`) separately from ones waiting on the user (`waiting`).
- stderr names the terminal the view runs in, and the key to ask it by
  (`--to 12@1765000000123`): pass that key whole, so lune refuses a terminal
  made again since under the same number. `--to 12` names it by its number
  alone, as `lune agents` does.
- Exit 0: it answered, and stdout holds the answer. Exit 6: it waits on the
  user, to answer a question or allow a tool, or at a first-run dialog of its
  view, or the brief may sit typed and unsent in its input box; stderr says
  what. Tell the user, and once they say it is past that, run
  `lune ask --to <key> --wait`. Exit 7: its turn failed, or it was stopped;
  with `--wait` on an agent at rest, its last turn was; or lune finds no
  transcript of its session to read the answer from. Exit 8: no answer yet,
  within `--timeout-secs` (3 hours by default) or before lune lost sight of
  the turn, and it may still work: run `lune ask --to <key> --wait` to wait
  on. Exit 1: nothing was asked, and stderr says why.
- Where your shell tool cuts commands off sooner than the task takes, pass a
  shorter `--timeout-secs` and wait on with `--wait`, as often as it takes.
- It runs with Claude Code's own settings, in the mode the user set up for
  it, so it may stop to ask them before it browses a site.

## Merged worktrees

When the user asks to clean up merged worktrees, run `lune prune`, with `--repo
<dir>` for a repository other than the one you run in. It deletes nothing, prints
each worktree that would go and each that stays with why, and exits 3. Its last
line, on stderr, names the plan:

```text
delete issue-282  !297  4.5 GB  branch issue-282, and issue-282 on origin
keep issue-308 !310: it has a view
lune: deleted nothing; run it again with --yes 9c41d07e3b2a5f18 to delete what it says
```

Show that to the user and ask. Run it again with that `--yes <plan>` only after a
clear yes, in a later turn, with the same arguments. If the plan changed, it
deletes nothing, prints the new one and exits 3: show that and ask again.

Exit 0 without `--yes` means there is nothing to delete. Exit 1 means something
failed: after `--yes`, it says which worktree stayed and why, and the others went.
Tell the user. If it says it cannot tell where the views are, it deleted nothing.
Don't delete worktrees or branches yourself instead: it has checked what git
can't, keeping ignored files that differ from the main worktree unless `[prune]`
in `config.toml` (or its built-in rebuildable defaults) covers them.

Never run it unless the user asked.

## Rebase onto upstream

When the user asks to rebase a branch onto main, or to bring it up to date,
run `lune rebase`, with the worktree's directory for one other than the one
you run in. A pushed branch with an open pull request goes onto that pull
request's base, fetched from the remote of the pull request's repository, so a
stacked branch stays on the branch beneath it. Any other branch goes onto the default
branch of the repository's `upstream`, `github` or `origin` remote (else its own
`main` or `master`), fetched first. It pushes nothing: push only when the user
asks.

- It exits 0 once the branch is on top of it, and prints a line of where it
  is now.
- It exits 1 and rebases nothing when the worktree has changes not committed,
  is on no branch, or is already in the middle of a rebase, a merge or a
  cherry-pick. It does too when gh can't say whether the branch has a pull
  request open, or no remote fetches the pull request's repository. Tell the
  user why: don't commit or stash for them.
- It exits 4 when the rebase stopped on conflicts. The rebase is left stopped,
  and an agent is started on it in a new view of the worktree, in the harness
  the user picked last. Don't resolve the conflicts yourself, and don't run
  `git rebase --abort`: that agent has them. stderr says if no agent started;
  then tell the user the rebase waits for them.
- It also exits 4, with `no telling how the rebase ended` on stderr, when git
  took too long and was stopped, or what it left could not be read. The
  rebase may be part of the way through: don't resolve or abort anything, and
  tell the user to look at `git status` in the worktree.

## Reset lune

When the user asks to reset lune, or start it from scratch, run `lune
terminate`. It ends nothing, prints what would end on each machine, and exits 3.
Its last line, on stderr, names the plan:

```text
mac (this machine): ends 1 lune, luned and lune-mux, and 3 agents with them, 1 busy; forgets 4 projects and 9 worktrees
pi: skipped, as ssh does not reach it, and so lune runs on there and keeps its projects: ssh: connect to host pi port 22: Operation timed out
lune: ended nothing; run it again with --yes 5f0c2a9e81d4b37a to end what it says
```

Show that to the user and ask. Say that every agent on those machines ends, busy
ones too, and, if you run in a terminal of lune-mux, that you end with them.
Run it again with that `--yes <plan>` only after a clear yes, in a later turn. If
the plan changed, it ends nothing, prints the new one and exits 3: show that and
ask again. Once it runs, whatever it says shows nowhere if you end with it, so
tell the user before you run it that they can run `lune terminate` from a
terminal of their own to see what is left.

In lune's ask box, you cannot run it, as it would end the luned you run in:
tell the user to run `lune terminate` in a terminal instead.

Never run it unless the user asked for exactly that. Closing a view or a
worktree is theirs to do in lune.
