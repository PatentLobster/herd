# What herd doesn't do yet

herd is built for one person running many agents on one Mac, and its install script sets it up
as a launchd job, so it runs on macOS only. This page lists the gaps you're most likely to run
into, grouped by where you'll meet them, with what to do instead where there is something.

On this page:

- [Work and its follow-up](#work-and-its-follow-up): [follow-up by hand](#follow-up-you-still-do-by-hand), [commands](#commands), [plans](#plans)
- [Agents and their panes](#agents-and-their-panes): [newer harness versions](#newer-harness-versions), [messages through hooks](#messages-through-hooks), [taking over](#taking-over-a-session), [herdr restarts](#herdr-restarts), [layout](#layout)
- [Safety nets](#safety-nets): [sandbox](#the-sandbox-in-dim-and-dark-lanes), [judge](#the-judge), [breakers](#breakers), [backpressure](#review-backpressure), [independent review](#independent-review), [lane grades](#lane-grades), [supervisor](#the-supervisor), [costs](#costs)
- [Outside services](#outside-services): [Linear](#linear), [GitHub issues](#github-issues), [the bridge to your assistant](#the-bridge-to-your-assistant)
- [The board and the API](#the-board-and-the-api): [herd in herdr](#herd-in-herdr), [board sign-in](#board-sign-in), [the API](#the-api)

## Work and its follow-up

### Follow-up you still do by hand

- Only `pr` items finish on their own, when their pull request merges. There's no command to
  mark an item done, so `research` and `task` items stop at `ready`.
- A `direct` item can't pass the ready gate, because herd reads no git facts for it. It reaches
  `ready` only with `herd milestone ready --force --reason TEXT`, which waits for your approval.
- You can close an item with `herd item close`, but no command reopens one. The one exception:
  when an issue that left herd comes back (its label put on again, or handed to herd's agent in
  Linear again), herd makes the item it closed for it `todo` again.
- herd merges pull requests only in the repositories `[merge]` names, and only for items that
  passed the ready gate ([Merge a ready PR](agents.md#merge-a-ready-pr)). It uses the method
  GitHub gives as your default in that repository, or the only one the repository allows. When
  the default isn't allowed and several others are, herd refuses rather than pick one.
- Once the head moves after the gate, `pr.merge` refuses. Nothing moves the item back by itself:
  run `herd milestone draft`, then `herd milestone ready` on the new head.
- herd never merges a pull request with changes requested or with review threads that count. On
  the merge-queue path it also waits for an approval.
- In a repository whose merge queue posts a check that stays pending until the PR is queued,
  the ready gate never passes, so herd never queues it.

<details>
<summary>Worktrees and rescues</summary>

- herd files `worktree.remove` by itself only for a session its own `close.done` closed. The
  worktree of a session you closed yourself stays; `wt clean` lists the ones you can delete.
- A rescue copies a worktree's ignored files only up to `rescue_max_mb`, smallest first, no
  links, and nothing a build makes again (`node_modules`, `target` and the like, as `wt` names
  them). `left-out.txt` lists what it didn't copy.
- herd keeps no rescue of a worktree you remove with `wt rm` yourself. `wt rm --force` keeps a
  ref on the worktree's head of its own, but no copy of ignored files.
- herd drops old rescues only while `[cleanup]` is in `policy.toml`. Taken out, the rescues stay
  until you drop them.
- A worktree kept for a reason that passes by itself gets one notice per reason, ever. Kept
  again later for the same reason, it gets none.

</details>

`merge` is a reserved name; herd's merge is `pr.merge`.

### Commands

- No `herd` command checks a profile without loading it, and none restores a backup. The board's
  profile editor checks an edit before it saves. To restore by hand, see
  [Back up herd](operating.md#back-up-herd).
- A lane's light goes down only when you set it, with `herd lane`, a preset, or the Lanes card
  under Settings › Autopilot, or when a schedule you approved in `policy.toml` opens it. It
  always comes back up by the lane's `max_hours`.
- A lane has at most one schedule, and a preset has no schedule of its own: start one later with
  `--from`. A light that a shell or a session asks for waits in your Inbox for 10 minutes, then
  runs out.
- herd reads at most 100 of the files a pull request changes. A lane that matches on paths
  doesn't take a bigger one, and a hard stop forces its item Lit, since herd can't see the rest.
  For a renamed file herd sees only the new path.
- `herd tell` works only between sessions in the same plan, and a reviewer takes messages only
  from its plan's planner. The target reads the message with `herd events`; herd never types it
  into a pane. To write to a session yourself, use the reply box on the board.

### Plans

The plan sources are a folder of Markdown notes, Linear, and GitHub issues with a label. herd
checks the folder every two seconds rather than watching it for changes.

## Agents and their panes

### Newer harness versions

- With `newer` set, herd checks a later version's screens with the tested version's patterns. A
  change those patterns can't see, such as a new prompt drawn exactly like an empty input box,
  isn't caught until someone captures the new version.
- Only the notice tells you which version runs on which version's checks. `herd policy show` and
  the board's Settings don't show it.
- Deleting an override file applies at once only when it sets nothing but `newer`. Otherwise
  herd ignores a deleted profile file and keeps the copy you approved, so take the `newer` line
  out instead.

### Messages through hooks

Claude Code and Pi take herd's messages through their hooks. Codex and Cursor still get them
typed into the pane.

- A Claude Code session gets herd's waiter at the end of its first turn, and again at the end of
  each turn after that. Until then, while herd restarts and until the waiter asks again, and
  after a day of rest, herd types messages instead.
- Claude Code's stop hook can also hand a working session a message at the end of a turn, but
  never at two stops in a row, so herd can't keep a session going stop after stop.
- A Pi session gets herd's waiter once its extension has found herd, a moment after the start.
  Pi has no stop hook in herd, so a message for a working Pi session waits for the run to end.
- A session started before you update herd keeps the plugin or extension it started with, until
  it starts again.
- The waiter gives the message to Claude Code as a hook's output, not as something you typed. Pi
  gets it as a user message, as if you had typed it.
- Each resting Claude Code session, and each Pi session, keeps one small `herd hook <id> wait`
  process running.

<details>
<summary>Why Codex and Cursor still get typed messages</summary>

Codex has three ways in, none of them checked on herd's tested 0.154.0, so herd types:

- Its `Stop` hook can block a stop with a message, as Claude Code's does. But Codex runs a hook
  only after you trust it, and keeps that trust in your own `~/.codex/config.toml`, where herd
  writes nothing. Starting Codex with `--dangerously-bypass-hook-trust` would also run every hook
  you haven't reviewed. No Codex hook wakes a resting session.
- `codex queue --thread <id> --message <text>` queues a message for a running session. Whether a
  resting session starts on it at once is unknown.
- `turn/steer` and `turn/start` belong to Codex's app server. The screen in the pane would have
  to join a shared server that herd starts and owns (`codex --remote`), and `turn/steer` only
  adds to a running turn.

Cursor's `stop` hook can hand the agent a follow-up message, but herd can't use it safely:

- Cursor reads hooks from your own `~/.cursor/hooks.json` and the repository's
  `.cursor/hooks.json`, and herd writes into neither.
- herd could add a hook for one session through `--plugin-dir`, but the interactive agent runs
  such a `stop` hook only when one of those two files has a `stop` hook too.
- Cursor ends the turn before the stop hook runs, so herd could type into the pane while it
  runs, and nothing wakes a resting session. herd's tested build, `2026.09.02-c22c1a3`, couldn't
  be checked.

</details>

### Taking over a session

- The board's live view shows the visible screen only. herdr's terminal stream has no
  scrollback.
- The live view reaches herdr through herdr's own client socket, whose protocol changes with
  herdr's releases. herd speaks protocol 22, herdr 0.9.5's; a herdr that speaks another refuses
  the view, and the view says why. Everything else on the board still works.
- The live view covers only sessions herd started and bound in the current herdr lifetime.
- Holding a session doesn't lock herdr's pane, so anything else that types into it still can.
  The board's keyboard is herdr's single controller of the pane: another controller, such as
  `herdr terminal session control --takeover`, takes it from the board.
- A nudge or reply that herd had already started typing when you took the session over may
  still finish.
- After a hand back herd looks again only at what it parked itself. A reply, nudge or start that
  you, a planner or a shell asked for while you held the session stays refused: ask again.
- herd looks again in the background, after your note. If herdd stops before then, nothing it
  parked is filed again, and the next incident or news starts it over.

### Adopted agents

- herd started an adopted agent with none of its flags: no hooks, no contract flag, no
  sandbox, and herd doesn't know its permission mode. herd's messages reach it by typing, under
  the usual typing rules, and Claude Code's hooks don't carry them. Restart it on the board to
  give it herd's flags; that needs the harness's session id, which herd has only when herdr
  reports it.
- The agent keeps the name herdr lists it under. One herdr lists without a name gets the name
  herd gives the role, through herdr. If you rename it in herdr afterwards, or another agent
  takes its pane, herd treats the session as replaced, as for any session it started.

### herdr restarts

A live handoff (`herdr update --handoff`) keeps every agent running but gives each pane a new
terminal, as a restart does. herd can't tell the two apart, so after a handoff it marks its
sessions *restored* too and suggests a restart they don't need.

### Layout

herd remembers which tab belongs to which plan only while herdd and herdr both keep running.
After either restarts, the next start for a plan opens a new tab. `herd layout tidy --apply`
puts the plan's panes back together.

## Safety nets

### The sandbox in dim and dark lanes

- Claude's sandbox covers shell commands. Claude's Read, Edit and Write tools run outside it:
  the example keeps Read out of the credential folders with permission rules, and edits follow
  the role's permission mode. srt confines all of Codex, Pi and Cursor.
- herd can't put srt in front of the command herdr types, only a launcher first on the pane's
  `PATH`. A shell start-up file that puts other folders first runs the harness outside srt.
  herd sees it and closes the pane, but the harness has run by then.
- Claude and srt let a sandboxed command reach herdd's socket by path on macOS only. On Linux,
  allow every socket with `allowAllUnixSockets` or let `herd` queue its requests.
- A session keeps the settings it started with. Turning a lane dark doesn't confine the sessions
  already in it until they start again. Only a narrower network list for srt reaches running
  sessions.
- A session that started in its sandbox starts in it again on a restart, even after its item
  went Lit or its lane's sandbox was turned off. Only a take over, by anyone but herd, frees it.
- srt refuses writes to a repository's `.git/config` unless the sandbox settings allow them
  (`"filesystem": {"allowGitConfig": true}`, see [Sandbox](../reference/profile.md#sandbox)).
  Without that, `git push -u` can't record an upstream.
- When herdr restarts, it brings each agent back without herd's flags or environment, so a
  sandboxed session comes back outside its sandbox. herd holds the session and types nothing
  into it, but the agent runs unconfined until its `session.restart`, which herd files at the
  lane's level. Where the lane doesn't raise `session.restart`, it waits for you on Home.

### The judge

- The judge sees only the last 4 KB of the worker's pane, not the harness's own record of the
  conversation, so a long answer that scrolled away is cut.
- The board shows only the judge's latest answer about a session, on its panel. Read the
  earlier ones with `herd events --all --kinds session.judged`.

### Breakers

- herd reads a worker's commits with git on the branch its item records, where the worker works
  or in the item's clone under `repos_root`, and without a branch only in the worker's own
  worktree. A commit anywhere else counts once it is pushed to the pull request.
- Edits the worker hasn't committed are no progress, so turns it spends on real work it hasn't
  committed yet still count towards `no_progress`.
- `no_progress` counts the turns the worker finished, the start's own turn and yours included,
  and a milestone doesn't start the count again. It trips only when herd typed a nudge or a wake
  into the worker during that stretch.
- The first line of a failing check is what GitHub shows as its title or description. Many
  GitHub Actions jobs give none, so two different failures of one job look the same, and the
  breaker trips at the second failing push of that job whatever broke.
- Codex and Cursor tell herd nothing about usage limits, so a worker that hit one rests as if
  its turn had finished.
- herd builds a Claude Code session's plugin when it starts the session, so one started before
  you update herd reports no usage limit until it starts again.
- The four breakers about the pull request (`pr.foreign_commit`, `pr.out_of_scope`,
  `pr.base_red` and `item.fix_rounds`) act only on items a dim or dark lane reaches. With no
  lane they do nothing.
- herd knows the worker's commits by your `[forge]` account, as your workers commit as you. A
  push you make yourself from that account looks like the worker's, and a bot's commit counts as
  foreign. A commit GitHub ties to no account (an email it doesn't know) can't be told apart, so
  it doesn't trip.
- herd reads the pull request's last 20 commits, and only commits new since its last read count.
- A red base counts every check on the base branch's head, not only the ones GitHub requires.
  It holds items with a pull request only: an item still `todo` in a dark lane starts all the
  same.
- An item that leaves its lane for a file outside the lane's paths is in no lane after that,
  unless a later `[[lane]]` matches it, so its later pushes don't trip again. A lane that matches
  on paths never covers an item whose pull request herd hasn't read in full, such as a `todo`
  item with no PR yet.

### Review backpressure

- Only the pull requests of herd's items count. One you opened by hand, or one no item records,
  doesn't, even when it waits for your review.
- An open pull request counts as waiting when GitHub says it is approved, it isn't a draft, its
  checks neither fail nor run, and it has no conflict. A `ready` item counts, and so does a
  `draft` item whose head already has a counted `merge` verdict.
- A counted `fix` verdict, yours, the planner's or a reviewer's, moves the item from
  `ready` back to `draft`. Until then a `ready` item whose pull request had changes requested
  still counts.
- It holds only starts of `todo` items in dim and dark lanes. With no lane it changes nothing.
  When herd can't read the queue it holds those starts too.
- No notice says when backpressure turns on or off. The board's banner and the held starts in
  the Inbox are how you see it.

### Independent review

- A reviewer can still read files on disk: the plan's status file lists the worker's reports,
  and the worker's branch and the PR description are the worker's words too. Its contract tells
  it to treat the description as a claim and not to look further; herd can't stop it.
- herd matches a row of the evidence table to a "Done when" bullet by its words, not by what
  they mean. It checks that the files, lines and tests a proof cites are in the commit, nothing
  more:
  - a line check means only that the file has that many lines;
  - a test check means only that the test's name appears as a word in the tree;
  - a command is never checked, so a reviewer that writes `pass` for a test it never ran gets
    its `merge`.
- herd finds a cited file only by its path from the repository's root, with a folder and an
  extension that starts with a letter. A bare name such as `Cargo.toml:3` isn't checked.
- A `merge` counts as `fix` when herd can't check it: the commit isn't in the worker's worktree
  or the item's clone, git takes longer than 30 seconds, or the reviewer's note is over 1 MiB.
- The board doesn't show the evidence table. It is on the `item.verdict` event, and the command
  says why a `merge` counted as `fix`.
- Your verdicts and the planner's aren't checked for evidence.
- `--harness` on `herd pr-session` wins over `[roles.reviewer] by_worker`. With no worker on
  the item yet, the reviewer runs the role's `default`.
- Pi can't be a reviewer ([harness.md section 7](../reference/harness.md#7-roles-and-capabilities)),
  so a Claude worker's reviewer can move to Codex or Cursor only.
- A reviewer herd started stays in its pane after its verdict, until `[cleanup]` closes it once
  the item is done. The next round starts a new reviewer beside it; close the old one yourself.
- A reviewer starts only through `review.start` (`herd pr-session` files it), never through
  `session.start`.
- Every new head of the pull request is a new round, also a push that only merges the base
  branch in.
- `[reviews] rounds` counts only the reviewers herd started with `review.start`. A reviewer you
  start with `herd pr-session` doesn't use a round.

### Lane grades

- herd counts a revert only when the commit's message says so the way git or GitHub writes it
  (`This reverts commit <merge sha>`, or `Reverts owner/name#N`). A revert written by hand under
  other words, or one of a single commit of a pull request that was rebased in, isn't counted. A
  revert of the revert doesn't take the count back.
- herd looks for reverts only among the newest 100 commits of each base branch, at most 10 base
  branches a read, and only for `done` items among a lane's newest 30 graded runs.
- A pull request you close after a reviewer passed it, and a change GitHub reviewers asked for,
  don't count as false positives. Only your own `fix` verdict for a head a reviewer passed does,
  and a counted revert.
- An item without a reviewer's counted verdict is no run, so a lane whose items nobody reviews
  never gets graded.
- A run counts in the lane its item is in now. An item that moved to another lane takes its run
  with it.
- herd only lowers a light for grades. A lane that meets the bar gets a notice, never a switch:
  you set it darker, with the notice's button or as usual. While a lane stays below the bar,
  herd ends each switch you give it; loosen `[grades]` to keep one.
- Shadow records what dark would do for each command herd decides. It doesn't record what herd
  would have filed by itself under dark but doesn't file under Lit.

### The supervisor

- On shift it files six kinds only: `dispatch.next`, `session.close`, `lit.force`,
  `session.restart`, `nudge.continue` and `nudge.ci`, each about the wake's own item or session.
  It never merges: a merge is herd's own `pr.merge` or yours. It can't run CI again: herd has no
  command for that.
- Only its signals wake it: no timer, milestone, merge or permission prompt does. A signal that
  comes due while herd is paused, or once the day's budget is spent, is dropped, not kept for
  later.
- A breaker wakes it through the hold it puts on an item, so a breaker that trips for a planner,
  which has no item, doesn't wake it. The card is in your Inbox all the same.
- It leaves held sessions alone, and that includes a session herd holds itself because herdr
  restored it. A signal about one wakes it only after the hold ends, and only if the signal
  still stands then.
- The "decided without you" list holds the last 24 hours, at most 50 entries. A restart or a
  nudge it filed can't be undone from the list. A worker it started can't be undone there
  either; close it from its row. A worker or planner it closed opens again only when herd knows
  its conversation.
- Over a budget it goes back to on call and stays there until you put it on shift again.
- Its cost is what its program reports. A call that reports none shows as unknown cost and is
  limited by its wakes only.
- An end, set with the board's For menu or with `herd supervisor --for` or `--until`, only takes
  it down, to the mode it had before the switch.
- herd knows you are back only from the board. A switch from a shell or a look at herdr doesn't
  post the card that sums up the shift; your next use of the board does. A board left open in
  view counts too when it signs in again, such as after herdd restarts.
- The packet's pull request is what herd read last, not a fresh read, and the screen is the end
  of the pane only.

### Costs

herd counts the tokens of the Claude Code, Codex and Pi sessions it started, read from their own
transcripts and priced with your `[prices]`. The judge's and the supervisor's calls count in
dollars, as their program reports them.

- Cursor sessions aren't counted. The Cursor CLI writes each chat's messages with their role and
  text only, with no model and no token counts, and its chat store holds no usage either. The
  board lists Cursor sessions under **Not counted**.
- herd doesn't count sessions you started yourself, models with no price, the sessions of a
  harness whose `[transcripts]` folder is `""`, or a judge or supervisor call whose program
  reported no cost. None of them adds to a budget; the board and a daily notice say what was
  left out.
- herd reads transcripts every 30 seconds, so a lane, the day's total or an item can pass its
  budget by what its sessions spend in that time. It stops looking for an ended session's
  transcript 24 hours after the session ended.
- A budget per item counts only the item's own sessions, over all days. herd's own calls and
  planners count towards the day's total, not an item's.
- Transcript formats aren't documented and change between versions. herd's tests read
  transcripts captured from the versions its harness manifests are tested on: Claude Code
  2.1.351, Codex 0.154.0 and Pi 1.6.1. A newer version that changes its transcript can read as
  unreadable until someone captures it again; its sessions show under **Not counted**.

## Outside services

### Linear

- herd asks Linear for news every `poll_s` seconds (60 by default) and listens for nothing.
  Linear expects an agent to answer a new session within 10 seconds, so a session can show as
  not answering until herd's next poll.
- What you write in an agent session doesn't reach the worker. Answer its questions on the
  board. The one thing herd reads there is a stop, and it reads only the last 20 prompts of a
  session, so a stop behind 20 newer ones is missed.
- herd writes only to the agent session, never a comment on the issue itself. It shows only the
  newest agent session of its app on each issue, and only questions from `herd ask`. A question
  herd sees on the screen, or a permission prompt, stays on the board.
- A mention of herd's agent on an issue that isn't delegated or assigned to it gets no answer.
- herd reads one team, at most 500 open issues delegated or assigned to its agent, and the 50
  agent sessions Linear changed last. With more than 500 issues it reads none and says so in a
  notice.
- Every item from Linear has the kind and the one repository `[linear]` names. Give an item
  another repository with `herd item set`.
- The client credentials token lasts 30 days and herd doesn't renew it. When Linear refuses it,
  herd says so in a notice and reads nothing until you store a new one.
- A stop closes the item's workers without `force`, so each closes once its turn ends. A stuck
  worker needs **Close** with force on the board.
- Comments on the issue never reach herd or the worker; only the title and description do. herd
  reads acceptance criteria in the description as in a GitHub issue (below).
- An issue completed in Linear while its item has a pull request still raises a notice, unlike a
  GitHub issue closed then.
- A Linear issue has no label event, so herd can't tell an edit made between your delegation
  and its first read: it takes the text it reads first. To hand it new text, herd must see the
  issue leave: take it off herd's agent until herd closes the item, then hand it back. Who
  delegated a Linear issue isn't checked beyond Linear's own rights.

### GitHub issues

- herd asks GitHub for labelled issues every `poll_s` seconds (120 by default) and listens for
  nothing. GitHub's search can take a minute to see a new label, so an issue may wait a read or
  two.
- herd reads at most 200 open labelled issues across your owners. With more, it reads none and
  says so in a notice. It never reads an archived repository, and reads only an issue's first 50
  labels.
- herd reads acceptance criteria only as a "Done when", "Acceptance criteria" or "Acceptance"
  section with bullets, or as a checklist. Criteria written as prose make the issue a card.
- herd keeps at most 20,000 characters of an issue's body, 200 of its title and 500 of each
  criterion.
- Comments on the issue never reach herd or the worker; only the title and body do. Once the
  item has started, herd refreshes neither its title nor its note.
- herd reads the newest 100 label events of an issue. An issue whose label was put on more
  than 100 label events ago reads as labelled by no one, and herd doesn't take it until you put
  the label on again.
- herd knows when an issue was handed over again only from a new label event. An edit by you
  is frozen out like anyone's: take the label off and put it back to hand herd your edit.
- herd takes no issue text that changed at or after the label went on. GitHub gives these
  times to the second, so an edit in the same second as your label counts as after it: put the
  label on again.
- When an issue leaves herd, herd marks its item and closes it if it hasn't started. It reads
  again at most 20 issues that left in one poll (100 for Linear), so with many of them the rest
  wait for the next polls.
- For an item an issue made, `{slug}` in `[git] branch_template` comes from the item's key,
  never from the issue's title, since someone outside herd wrote that title. The branch name
  doesn't describe the work.
- The board, `herd item list` and `herd events` show an issue's title as its author wrote it,
  cleaned to one line of at most 200 characters, also to an agent that runs them, such as a
  planner or the desk.
- The note herd writes for each issue lies in herd's home, under `state/generated/intake/`. The
  example contracts let the worker and the reviewer read it there.

### The bridge to your assistant

- herd gives each notice to the `[notices]` program at most once. It moves its place past a
  batch of up to 50 before the batch goes out, so if herdd stops halfway, the rest of that
  batch is lost.
- A program that fails misses that notice: herd doesn't try again. Notices raised while no
  program is named never go out later, and herd's own notices about the program (kind
  `notices`) never go to it.
- Notices go out one at a time, one run each. A slow program delays the ones after it.
- The approval covers the program's path, not the program. Replacing the file doesn't make it
  wait again.
- herd rewrites the desk brief once a day with the digest, so what your assistant added the day
  before is gone. herd writes only over a file that starts with its own header: if the header
  is removed, herd refuses the write and raises a notice.

## The board and the API

### herd in herdr

- The plugin can't approve, dismiss, reply or hand back: only you on the board can. So its
  approve runs `herd web open`, which signs you in again and opens the board on Home rather
  than on the card itself, in a new tab each time.
- It draws only in its own pane. herdr gives plugins no place in its own sidebar beyond values
  reported for each pane (`herdr pane report-metadata`), and herd reports none yet.
- The sidebar reads herd every 3 seconds rather than following herd's events. It lists the rows
  of every repository, also those the board's Settings hide.
- It needs Bun, and like herd it runs on macOS only.
- Whatever can run a herdr action can take over a session as your shell, as anything that runs
  `herd` from a shell can. Like the rest of herd's rules, that guards against mistakes, not
  against another program on your Mac.

### Board sign-in

A sign-in lasts `session_days` from when you signed in, however often you use the board.
Changing `session_days` doesn't change the sign-ins you already have. `herd web open` signs you
in again.

### The API

The protocol is `api` 0: names can still change between builds, and its `rev` goes up with every
breaking change ([wire.md](../reference/wire.md)). A script that reads `--json` output may need
updating after an upgrade. The database migrates forward when herdd starts, and an older build
refuses a newer database.

The read-only bridge is the exception ([cli.md](../reference/cli.md) section 6). Its fields keep
their names and meaning until its `schema` number goes up:

| Output | Fields |
| --- | --- |
| A notice, from `herd notices --json` or `--jsonl` and as the `[notices]` program gets it | `schema`, `id`, `cursor`, `at`, `profile`, `kind`, `text`, `plan`, `item`, `session` |
| `herd notices --json` | `schema`, `notices` and `next` around the notices |
| `herd board --json` | `schema`, `cursor`, `profile`, `paused`, `away_until`, `unseen`, `plans`, and `sections` with each row's `key`, `why`, `text`, `session` and `item` |

New fields can come without a new number. Every other field these two print may still change.

Next: [Develop herd](developing.md), to build herd and change it yourself.
