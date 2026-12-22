# How herd thinks

herd runs coding agents for one person: you. A handful of ideas explain almost everything it does,
and this page walks through them in order. The [glossary](#glossary) at the end defines every term.

**On this page:** [The parts](#the-parts) · [Plans and items](#plans-and-items) ·
[Sessions and roles](#sessions-and-roles) · [Who is asking](#who-is-asking) ·
[Commands and levels](#commands-and-levels) · [Approvals](#approvals) ·
[Lanes and lights](#lanes-and-lights) · [Holds and breakers](#holds-and-breakers) ·
[When you step away](#when-you-step-away) · [Pause](#pause) · [The supervisor](#the-supervisor) ·
[Notices and the event log](#notices-and-the-event-log) · [The typing gate](#the-typing-gate) ·
[The rules herd always keeps](#the-rules-herd-always-keeps) · [Glossary](#glossary)

## The parts

herd doesn't run agents itself. [herdr](https://github.com/herdrdev/herdr), a terminal multiplexer
for coding agents, runs each one in a pane and reports whether it's working, resting or blocked.
herd sits on top: it decides which agents to start, keeps track of the work, and asks you before it
does anything you haven't allowed.

```mermaid
flowchart LR
  board["The board, in your browser"] -- HTTP --> herdd
  cli["herd, from your shell and agents"] -- "Unix socket" --> herdd
  profile["Your profile"] --> herdd
  herdd --> db[("SQLite: state and events")]
  herdd --> herdr["herdr: the panes"]
  herdd --> wt["wt: worktrees"]
  herdd -- gh --> github["GitHub"]
```

| Part | What it does |
| --- | --- |
| `herd` | The command line. You, your scripts and your agents use it to talk to herdd. |
| herdd | The daemon (`herd daemon`). The only thing that writes herd's state or touches a pane. |
| The board | herd's web app at http://127.0.0.1:4848, and the one place where you approve things. |
| herdr | A separate program that owns the panes. herd never starts or stops it. |
| `wt` | Makes and removes git worktrees, all under one folder. |
| `artifacts` | Stores the HTML pages agents write. The board lists them in its Library. |

Everything herd keeps lives in `~/.herd` (set `HERD_HOME` to move it): your settings in
`profile/`, the database and generated files in `state/`, the socket in `run/` and the log in
`log/`. Agents' pages are served on `localhost` rather than `127.0.0.1`, so your board sign-in
never reaches a page an agent wrote.

## Plans and items

A plan is one body of work, such as "Checkout revamp". It holds items, each one piece of work
with an id like `checkout/cart-api`. Items come from a plan source (a folder of plan notes, Linear
issues handed to herd's agent, or GitHub issues with your label), from `herd item add`, or from
the plan's planner. A PR session you start on a pull request no item knows gets an item in the
`adhoc` plan.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../images/item-life-dark.svg">
  <img alt="The life of an item: a plan note, its planner, a worker, a pull request, nudges on CI, conflicts and reviews, your approval, the merge, and the session safe to close" src="../images/item-life-light.svg" width="100%">
</picture>

An item's kind says what the work produces, and what its ready gate asks before the item may be
`ready`:

| Kind | Produces | The ready gate asks for | Done when |
| --- | --- | --- | --- |
| `pr` (the default) | a pull request | a report, and the PR open with green checks on its head and no review thread that still needs an answer | its PR merges |
| `direct` | a commit on the default branch | `--force`, with your approval: herd can't check the commit yet | never by itself |
| `research` | a report | a report | never by itself |
| `task` | anything else | nothing | never by itself |

There's no command yet to mark an item done, so only `pr` items finish on their own. If a gate
fails, the worker is told what's left.

An item moves through these states:

```mermaid
stateDiagram-v2
  [*] --> todo
  todo --> running: a worker starts
  running --> draft: the work exists
  running --> blocked: stuck
  draft --> blocked: stuck
  blocked --> running: unblocked
  blocked --> draft: unblocked
  running --> ready: the gate passes
  draft --> ready: the gate passes
  ready --> draft: a fix verdict
  ready --> done: the PR merges
  done --> [*]
  closed --> [*]
  note right of closed: from any open state
```

| State | Meaning |
| --- | --- |
| `todo` | Not started. |
| `running` | Its worker is live. |
| `draft` | The work exists: a PR is open, a branch is pushed, or a first report is filed. |
| `blocked` | The worker is stuck. `unblocked` takes it back to where it was. |
| `ready` | It passed the ready gate. A reviewer's `fix` verdict sends it back to `draft`. |
| `done` | Finished. For a `pr` item, its PR merged, whatever state it was in. |
| `closed` | Dropped: its PR closed without merging, or you closed it. |

herd moves an item to `running`, `done` and `closed` itself. The worker reports the rest with
`herd milestone draft|blocked|unblocked|ready`. You close an item herd will never finish, such as
one whose plan note went away or whose worker was lost, with `herd item close` or **Close item** on
the board ([data.md](../reference/data.md#closing-an-item)).

## Sessions and roles

A session is one agent herd knows about, in one herdr pane. Each session herd starts has a role:

| Role | What it does |
| --- | --- |
| planner | Runs one plan: adds items, asks for workers, follows the news. |
| worker | Works one item, usually in its own worktree, and reports milestones. |
| reviewer | Reviews one item's pull request and gives a verdict, `merge` or `fix`, with evidence. |
| desk | Your own assistant, outside any plan (`herd desk`). |
| routine | Does one scheduled task for a rule, then says `herd done`. |

A PR session is a worker or reviewer started on an open pull request, in a worktree of its branch
(`herd pr-session`). The program behind a session is its harness: Claude Code, Codex, Cursor or
Pi. Each session herd starts gets a contract, its role's rules rendered from your profile's
templates. [Work with agents](agents.md) covers starting sessions and what each harness supports.

While a session is `live`, herdr reports what its agent is doing: `working`, resting (`idle` or
`done`), or `blocked` on a question or a permission prompt. A session whose agent went away is
`lost`, and its conversation can be resumed. One that herdr brought back after its own restart is
marked restored.

You can take a session over from the board. While you hold it, herd types nothing into it and
parks what it would have done there; when you hand it back, your note goes in first. A session you
guard instead stays free to run, but every act on it waits for your click.

## Who is asking

Every request reaches herdd with an actor. herdd works out the actor itself; a caller can't claim
to be someone else.

| Actor | Who |
| --- | --- |
| owner | You, on the board. Only the board carries your authority. |
| session | An agent herd started, recognised by its pane. |
| `local` | Anything else on herd's socket, including your own shell and scripts. |
| rule | A rule from your `rules.toml`. |
| herdd | herd itself: its watchers, nudges, wakes, merges and cleanup. |
| supervisor | herd's supervisor, when it files something on shift. |

Your shell is `local`, not owner, which is why a start you ask for in a terminal waits for a click
on the board. This guards against mistakes; it isn't a security boundary, since everything runs as
your user.

## Commands and levels

Every change anyone asks for is a command, stored before anything happens. Its class says how it is
decided:

| Class | For example | What happens |
| --- | --- | --- |
| record | `item.milestone`, `item.report`, `message.post` | Changes only herd's records. Runs at once if the caller may make it. |
| act | `session.start`, `nudge.ci`, `pr.merge` | Acts on the world. Goes through its level. |
| tighten | `policy.pause`, `lit.force`, `session.take_over`, ending an away window | Takes room away. Applies at once, from anyone. |
| loosen | `policy.resume`, `grant.create`, `lane.switch`, `lit.clear`, `ack` | Gives herd room. Applies only with your approval on the board. |

An act's level says how far herd may go with it on its own:

| Level | What happens |
| --- | --- |
| `off` | Nothing. The command is refused. |
| `observe` | herd records that it would have suggested it. Nothing is shown. |
| `suggest` | It shows in the board's Inbox. You can **Do it now** yourself, or dismiss it. |
| `click` | It shows with **Approve**, and runs when you click. |
| `auto` | It runs on its own. |

The kinds with a level, and their defaults before your `policy.toml` changes them:

| Kind | What it does | Default |
| --- | --- | --- |
| `session.start` | start an agent in a new pane | `click` |
| `pr_session.start` | start an agent in a worktree of a PR's branch | `click` |
| `dispatch.next` | start the worker of an item whose dependencies are done; herd files it only with `[dispatch]` | `suggest` |
| `review.start` | start a reviewer on a head the ready gate passed; herd files it only with `[reviews]` | `suggest` |
| `session.restart` | close a session and start it again, resuming its conversation | `suggest` |
| `session.close` | close a session's pane | `click` |
| `close.done` | close a finished worker or reviewer; herd files it only with `[cleanup]` | `suggest` |
| `worktree.remove` | remove that session's worktree, after keeping a rescue; herd files it only with `[cleanup]` | `suggest` |
| `session.wake` | type one line telling a resting agent it has news | `click` |
| `nudge.ci`, `nudge.conflict`, `nudge.comments` | tell a worker its CI failed, its branch conflicts, or it has review comments | `suggest` |
| `nudge.continue`, `nudge.report` | tell a worker to carry on, or to file its report | `suggest` |
| `pr.merge` | merge a ready PR, or add it to the merge queue; herd files it only where `[merge]` names the repository | `click` |

The example `policy.toml` raises `session.start` to `auto`, so a planner's `herd spawn` runs at
once, and leaves the rest at their defaults.

Levels apply to what you didn't ask for yourself: commands from herd, rules, agents and your shell.
A button you press on the board is already the click, so it runs unless the kind is `off`, a hard
rule refuses it, or herd is paused.

A command that waits for you expires after 10 minutes. One that a rule, the supervisor, or herd's
own dispatch and cleanup filed waits `[watch] suggestion_ttl_h` hours (8 by default). An expired
command never runs.

### How herd picks a level

herd works out the level when a command is made, again when you approve it, and once more right
before it runs:

1. Start from the kind's default.
2. Use the level in your approved `policy.toml`, if it sets one.
3. Let a live grant raise it: an away window, or the switch of the item's lane. A grant never
   lifts a kind from `off` or `observe`.
4. Apply the ceilings herd always keeps (below).
5. Refuse it if the repository is on your deny list, or the session used up its cap.
6. If you asked on the board, that is the click: it runs.
7. If herd is paused, hold anything that would run.

<details>
<summary>The ceilings of step 4</summary>

- Only a planner's `session.start` runs on its own, and your shell's with `[local] start = "auto"`.
- `dispatch.next` runs on its own only when `[dispatch]` sets `max_workers` and a merge herd
  watched led to the item ([herd starts the next item](agents.md#herd-starts-the-next-item)).
- `pr.merge` runs on its own only when herd filed it after the item's ready gate passed. It waits
  for your click while a hard stop may be in play, while you hold a session of the item, and until
  enough of the lane's items are done for `[grades] audit`.
- Comment nudges stay at `click` on public repositories, unless `[review] public_auto` is set.
- While too much waits for your review, a start of new work in a dim or dark lane waits for you as
  a suggestion ([review backpressure](configuring.md#review-backpressure)). So does any start in a
  lane, or on a day, that has spent its `[budget]`.
- A session you guard waits for your click on everything. A session you took over gets nothing
  typed into it at all ([take over a session](board.md#take-over-a-session-and-hand-it-back)).
- Nothing is typed into a harness version herd has no tested checks for (`no_composer`).

</details>

Right before it runs, who approved the command counts. A command you approved runs at `click` or
`auto`. A command herd approved by itself, because its level was `auto`, runs only while the level
is still `auto`: if the away window or the lane's switch that raised it has ended, the item was
forced Lit, or you lowered the level, it goes back to waiting for your click, and its card says why.

`herd policy show session.start` prints the level and every step herd took to get there; the board
shows the same under Settings, Autopilot.

## Approvals

The rule behind every approval is one sentence: a change that gives herd more room waits for you,
and a change that takes room away applies at once.

```mermaid
flowchart TD
  ask["A change is asked for"] --> who{"You, on the board?"}
  who -- yes --> now["Applies at once"]
  who -- no --> way{"Looser or tighter?"}
  way -- tighter --> now
  way -- looser --> inbox["Waits in your Inbox"]
  inbox -- "you approve" --> now
  inbox -- "dismissed or expired" --> gone["Nothing changes"]
```

So `herd pause`, `herd away --end`, `herd item lit ITEM --reason …`, a lane switched back to Lit
and the supervisor put back on call apply at once, from anyone. `herd resume`, `herd away --for
3h`, a darker light, lifting a hold and a hand back from your shell wait for your **Approve**.

Your profile works the same way, with one difference: even your own edit waits, because herd can't
tell your editor from an agent's. herd runs on the copy you approved last. An edit that only
tightens (a lower level, a new deny entry, a breaker that trips sooner), or touches only layout and
timing, applies at once; anything else files a **Profile changes** card, and one approve installs
every waiting file.
[Approve a change](configuring.md#approve-a-change) walks through it.

## Lanes and lights

A lane is a group of items you name in `policy.toml`, matched by repository, plan, kind or the
paths a pull request changes. An item is in the first lane that matches it, and an item in no lane
is always Lit. Each lane has a light:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../images/lights-dark.svg">
  <img alt="Lanes and lights: Lit, dim and dark, what each lets herd do on its own, and the holds that force an item back to Lit" src="../images/lights-light.svg" width="100%">
</picture>

| Light | What herd does with the lane's items |
| --- | --- |
| Lit | Works at your levels, as if the lane weren't there. |
| dim | Raises the kinds in the lane's `dim` table, for as long as the switch lasts. |
| dark | Raises the kinds in the lane's `dark` table, for as long as the switch lasts. |

A switch always ends: you give dim or dark an end, and none lasts past the lane's `max_hours`.
You switch a lane on the board, with `herd lane NAME dark --for 8h`, with a preset, or by approving
a schedule that opens it at set times. Lit applies at once, from anyone.

A lane can also run in shadow, recording what dark would have done without doing it, and herd's
grades can set a lane back to Lit when its reviews fall below your bar. Sessions herd starts in a
dim or dark lane run in a sandbox, unless you turn that off for the lane.
[Lanes](configuring.md#lanes) covers all of it.

## Holds and breakers

A hold forces one item Lit, so no switch reaches it, until it goes. herd makes some itself; you
make the others.

| Hold | Made when |
| --- | --- |
| `breaker` | a breaker trips on the item (below) |
| `hard_stop` | its pull request changes a file in `[hard_stops]`, such as `AGENTS.md` or `.github/**` |
| `band` | its pull request goes past what its lane takes: a risk or complexity label, or too many files or lines |
| `budget` | its sessions spend another whole `[budget] item` |
| `move` | a change that wasn't yours, on the board, moves it into a lane |
| `force` | someone runs `herd item lit ITEM --reason …` |
| `takeover` | you take one of its sessions over; handing it back lifts it |

Lifting a hold is a loosening, so only you do it: on the item's panel, or with `herd item lit ITEM
--clear`, which from a shell waits for your approve. A breaker, band, hard stop or `force` hold also
stops every `pr.merge` of the item, yours included, until you lift it.

A breaker is herd noticing that work went wrong and handing the item back to you. When one trips,
herd withdraws what it filed for the item, files nothing more for it, and puts a card on Home.

| Breaker | Trips when | Where |
| --- | --- | --- |
| `ci_rounds` | that many heads of its pull request fail CI the same way | any item |
| `no_progress` | its worker finishes that many turns without a new commit, after herd nudged or woke it | any item |
| usage limit | the harness reports a usage limit | any item |
| `fix_rounds` | reviewers asked for fixes on that many heads | dim and dark lanes |
| `foreign_commits` | a commit your `[forge]` account didn't make lands on its pull request | dim and dark lanes |
| `red_base` | the branch it merges into fails its checks | dim and dark lanes |
| `out_of_scope` | its pull request changes a file outside the lane's paths | dim and dark lanes |

[Breakers](agents.md#breakers) has the details.

## When you step away

An away window is a grant with an end: until then, the kinds in `[away] kinds` (by default the CI,
conflict, comment and carry-on nudges, closing finished sessions, and wakes) run at `auto`.

```sh
herd away --for 3h               # from a shell, waits for your approve
herd away --for 8h --new-work    # also starts the next item when one merges, with [dispatch]
herd away --end                  # ends it at once
```

A window never lasts past `[away] max_hours`, and when it ends, whatever herd approved inside it
and hasn't done yet goes back to waiting for your click. [Step away for an afternoon](configuring.md#step-away-for-an-afternoon)
covers the rest.

## Pause

Pausing stops every action at once. A command that would run waits instead, with the reason
`paused`, and commands you already approved go back to waiting. herd keeps watching herdr, GitHub
and your plans while paused, and stays paused across restarts.

```sh
herd pause --reason "reviewing what the workers did"
```

Resume from the board: the switch in the live dot's menu in the top bar, the paused banner, or the
command bar. `herd resume` from a shell only asks, so it waits for your **Approve resume**.
Resuming approves nothing: whatever waited still waits for you.

## The supervisor

The supervisor is a program you name in `rules.toml`, usually a small model, that keeps watch when
you'd rather not. It has three modes:

| Mode | What it does |
| --- | --- |
| `off` | Nothing. This is where it starts. |
| on call | Wakes on a few signals (an agent asked you something, a breaker tripped, ready work sits idle, a ready pull request waits) and decides: stay silent, add a line to the day's digest, or put a card in front of you, perhaps with the exact `herd` command it would run. |
| on shift | The same, and it may also file one of six kinds about the item or session that woke it (`dispatch.next`, `session.close`, `lit.force`, `session.restart`, `nudge.continue`, `nudge.ci`), through your levels like anyone else. |

`herd supervisor on-call` or `on-shift`, with `--for` or `--until` for an end, moves it up, and
that waits for your approve from a shell; moving it down applies at once. It never merges, never
touches a session you hold, and goes back on call by itself when its daily budget is spent.
[A supervisor on call](agents.md#a-supervisor-on-call) has the setup.

## Notices and the event log

Anything that needs your eye raises a notice: a breaker, a lane opening on schedule, a supervisor's
card, a profile file with errors, an action whose outcome herd couldn't establish. Notices show on
Home; `herd notices --follow` prints them as they come; and a program you name under `[notices]`
gets each one, to forward to your phone or your assistant
([Connect your assistant](configuring.md#connect-your-assistant)).

Underneath, every change herd makes adds a numbered event: a session started, an item changed
state, a command was approved. Agents read their news with `herd events` and wait for it with
`herd events --wait`. You can read all of it:

```sh
herd events --all --limit 50       # from the start
herd events --follow               # new events as they happen
herd events --item checkout/cart-api
```

The board's Activity screen shows the same log.

## The typing gate

herd types into an agent's pane for a session's first prompt, a nudge, the wake line, a reply you
send from the board (your hand-back note is one), and the exit line when it closes a session. Claude
Code and Pi take nudges, wakes and replies through their hooks instead, when herd's waiter is
connected. Everything typed goes through the same gate. Right before typing, herd checks that:

- it started this session, the session is live, and the pane still holds the agent herd started;
- herdr says the agent is resting, read fresh rather than from the last poll;
- no permission prompt or dialog is open;
- the screen shows an empty input box, by patterns tested against this exact harness version.

If a check fails, herd types nothing: the text waits and herd tries again until the command
expires, so it never types over you or over a running turn. It never presses a key in a dialog,
where a stray <kbd>Enter</kbd> could accept a trust prompt: dialogs are yours to answer. What herd
types comes from your profile's templates or from you, never from GitHub.

## The rules herd always keeps

These hold whatever your profile says:

- herd acts only on panes it started. It never reads the screen of, types into or closes any other
  pane. Three things work on any pane, and only when you ask on the board: bringing it to the
  front, and moving, swapping or resizing it on the Map.
- A restored pane isn't herd's. When herdr brings a pane back after a restart, herd shows it and
  suggests a restart, but you close the restored pane yourself. One exception: a session that ran
  in a sandbox, or sits in a dim or dark lane, is held by herd until its restart, which closes the
  pane without typing into it and starts the session in its sandbox again.
- Only you loosen. A higher level, a grant, a darker light, resuming from pause and any profile
  change that gives herd more room take effect only when you approve them on the board.
- One herd per herdr session. A second herd on the same session only watches.
- herd reads GitHub through `gh` and writes there only what you switch on: a merge, or a place in
  the merge queue, in the repositories `[merge]` names, and three short status lines on an issue
  you hand it. It never comments on a pull request and never mentions anyone.
- Files stay in their place. Worktrees are made and removed only through `wt` under your
  configured folders, and generated files go only under `~/.herd/state/` or your write roots.

## Glossary

| Term | Meaning |
| --- | --- |
| ack | The command that installs waiting profile files once you approve them (**Profile changes** on Home). |
| actor | Who made a request: owner (you, on the board), session, `local` (your shell), rule, herdd or supervisor. |
| artifact | An HTML page an agent wrote, served at `http://localhost:4848/a/…`. |
| away window | A grant with an end that lets the `[away]` kinds run on their own while you're away. |
| backpressure | `[backpressure]` in `policy.toml`: once that many items and pull requests wait for your review, dim and dark lanes start no new work by themselves until fewer do. |
| band | A lane's limit on a pull request's risk or complexity label, files or lines. Past it, the item is held Lit. |
| breaker | A check that hands an item back to you when its work goes wrong: CI failing the same way, no progress, a usage limit, and in dim or dark lanes fix rounds, foreign commits, a red base or out-of-scope files. |
| budget | `[budget]` in `policy.toml`: what a lane, the whole day or one item may spend, by the cost ledger. |
| cap | A per-session limit on how often a kind may run (`[caps]`). |
| class | How a command is decided: record, act, tighten or loosen. |
| command | A stored request with an id, a kind and its parameters. |
| contract | A session's rules, rendered from `templates/contracts/<role>.md`. |
| deny list | Repositories herd never acts on (`[deny] repos` in `policy.toml`). |
| desk | Your own assistant session (`herd desk`). |
| digest | The daily summary herd writes, at `[digest] at`. |
| dispatch | herd starting the next item's worker (`dispatch.next`) once what it waited for is done. |
| Floor | The board screen that shows every herdr pane. |
| forge | Where pull requests live. herd reads GitHub through `gh`. |
| grades | `[grades]` in `policy.toml`: each lane's review record over its last runs, held to your bar. |
| grant | A live, time-limited raise of some kinds' levels: an away window or a lane's switch. |
| guard | How far herd may act on one session: free, guarded (every act waits for your click) or held (you took it over). |
| hard stop | A file no lane's light may reach (`[hard_stops] paths`). A pull request that changes one holds its item Lit. |
| harness | The agent program in a pane: Claude Code, Codex, Cursor or Pi. |
| hold | What forces one item Lit, made by a breaker, a hard stop, a band, a budget, a move, a `lit.force` or a take over. |
| Inbox | The list on the board's Home of everything that waits for you. |
| intake | GitHub issues handed to herd with your label (`[intake]`). |
| item | One piece of work in a plan, with an id `plan/key`. |
| judge | A program you name in `rules.toml`, usually a small model, that herd asks before it tells a stuck worker to carry on. |
| lane | A group of items you name in `policy.toml` whose levels can be raised together. |
| ledger | What herd's sessions spent, read from their own transcripts and priced with your `[prices]`. |
| level | How far herd may go with a kind on its own: `off`, `observe`, `suggest`, `click`, `auto`. |
| light | A lane's state: Lit, dim or dark. |
| manifest | A TOML file that describes a harness: how to start it, its roles and how to read its screen. |
| milestone | What a worker reports about its item: `draft`, `blocked`, `unblocked`, `ready`. |
| notice | A message herd raises for you on Home, and hands to your `[notices]` program. |
| nudge | A short fixed note herd types into a worker about CI, a conflict, comments, carrying on or its report. |
| orphan | An item with an open pull request and no live worker or reviewer. |
| permission mode | How much a harness may do without asking: `ask`, `reviewed` or `unattended`. |
| plan | A body of work with items and, usually, a planner. |
| plan source | Where herd reads a plan from: a folder of plan notes (`[[plans]]`), Linear (`[linear]`), or labelled GitHub issues (`[intake]`). |
| policy | `policy.toml`: levels, caps, the deny list, away kinds, lanes, hard stops, breakers, backpressure, budgets, grades, merge, reviews, cleanup and dispatch. |
| PR session | A worker or reviewer started on an open pull request, in a worktree of its branch. |
| preset | A named set of lights you switch with one click (`[presets]`); `today` turns every lane Lit. |
| profile | Your settings folder, `~/.herd/profile/`. |
| ready gate | What must hold before an item may be `ready`. |
| rescue | What herd keeps before it removes a worktree: a ref to its head and a copy of its ignored files. |
| role | What a session is for: planner, worker, reviewer, desk or routine. |
| routine | A session a rule starts on a schedule for one task. |
| rule | An entry in `rules.toml`: a schedule, an event trigger, a one-shot or a program to run. |
| safe to close | A live worker or reviewer that rests and whose item is `done` or `closed`. |
| sandbox | The confinement sessions in a dim or dark lane start in. |
| schedule | Times at which a lane opens by itself, at the light you approved. |
| session | One agent herd knows about, in one herdr pane. |
| shadow | A lane option that records what dark would have done, and does nothing more. |
| status file | The Markdown file herd writes into a plan folder, `_status.md` by default. |
| supervisor | A program you name in `rules.toml`, usually a small model, that keeps watch: `off`, on call or on shift. |
| switch | A live grant that sets one lane's light until its end. |
| take over | Holding a session yourself: herd types nothing into it until you hand it back. |
| typing gate | The checks herd makes before it types into a pane. |
| verdict | A reviewer's `merge` or `fix`, counted only for the PR's current head. A `merge` needs evidence for each "Done when" bullet of the item's note. |
| wake | The one line herd types into a resting agent that has unread news. |

Next in reading order: [Use the board](board.md).
