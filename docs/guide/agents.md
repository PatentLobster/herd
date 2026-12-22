# Work with agents

Every agent herd runs is a session: one harness (Claude Code, Codex, Pi or Cursor) in one herdr
pane, with a role. This page is about working alongside them: how you start and stop them, what
they can ask herd, how herd keeps them moving on CI, conflicts and review comments, and which
harness versions herd will drive. Roles, levels and the typing gate are explained in
[How herd thinks](concepts.md).

**On this page**

- [Start a session](#start-a-session), and [let herd start the next item](#herd-starts-the-next-item)
- [Close a session](#close-a-session) and [take one over](#take-over-a-session)
- [What each role may do](#what-each-role-may-do) and [what a session is told](#what-a-session-is-told)
- [The commands agents use](#the-commands-agents-use)
- [Messages, wakes and nudges](#messages-wakes-and-nudges), [the judge](#a-judge-before-continue) and [breakers](#breakers)
- [A supervisor on call](#a-supervisor-on-call)
- [An independent review](#an-independent-review), with [evidence for a verdict](#evidence-for-a-verdict)
- [What herd reads from GitHub](#what-herd-reads-from-github) and [merging a ready PR](#merge-a-ready-pr)
- [Work that comes from Linear or GitHub issues](#work-that-comes-from-linear-or-github-issues)
- [Harness support](#harness-support): the tested versions and how messages reach each harness
- [wt and artifacts inside a session](#wt-and-artifacts-inside-a-session)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../images/item-life-dark.svg">
  <img alt="The life of an item: a plan note, a planner, a worker and its pull request, herd's nudges on CI, conflicts and reviews, your approval, the merge, and a session that is safe to close" src="../images/item-life-light.svg" width="100%">
</picture>

## Start a session

| Command | Starts |
| --- | --- |
| `herd plan PLAN` | the plan's planner (`--create [--title T]` makes the plan first) |
| `herd spawn PLAN/KEY` | a worker on one item |
| `herd desk` | your desk, or brings the live one to the front (`--no-focus` leaves it) |
| `herd pr-session REPO NUM` | a reviewer on an open PR, or a worker with `--task ci`, `conflict` or `comments` |

They take these options:

| Option | Effect |
| --- | --- |
| `--harness H` | `claude`, `codex`, `pi` or `cursor`. Default: the role's `default` in `profile.toml`. |
| `--perm P` | `ask`, `reviewed` or `unattended`, up to what your profile allows. Default: the highest mode the role's `allow` gives that harness. |
| `--model M` | Default: the role's `models` entry, not the model set on the item. |
| `--workspace W` | The herdr workspace to open the pane in. |
| `--resume SID` | Resume a conversation (see below). Not for `pr-session`. |
| `--dry-run` | Print what would happen and change nothing. Not for `pr-session`. |
| `--force` | `spawn` only: start even though `wt` already has a worktree for the item's branch. |

```sh
herd plan demo --create --title "Demo"
herd spawn demo/3b --harness codex --perm unattended
herd pr-session acme/shop-api 42 --task ci
herd pr-session shop-api 42        # a bare name gets [forge] default_owner
```

From your shell, a start waits for you to approve it on the board, and the command exits with
code 8. Set `[local] start = "auto"` in `policy.toml` to let your shell's starts run at once. A
planner's `herd spawn` follows the level of `session.start`, which is `auto` in the example
policy. A start you make on the board runs at once.

Reviewers start from `herd pr-session`, the board's PRs screen, or herd itself when a PR is
ready, if you switch that on ([herd starts a reviewer](#herd-starts-a-reviewer)). Routines start
from a rule in `rules.toml` or the board's Start form.

### What happens at a start

```mermaid
flowchart LR
    A["herd spawn demo/3b"] --> B{"Checks pass?"}
    B -->|no| X["Refused, with the reason"]
    B -->|yes| C["Worktree, or worker_cwd"]
    C --> D["A pane in herdr"]
    D --> E["The harness starts"]
    E --> F["Screen check, first prompt"]
    F --> G["Session live, item running"]
```

1. herd checks that the harness may fill the role in that permission mode, and that it's a
   [tested version](#harness-support). A worker start also stops if the item isn't `todo`,
   already has a worker, needs a repository it doesn't have, or `wt` already has a worktree for
   its branch.
2. herd picks the folder. A PR session gets a worktree of the PR's branch. A worker gets a new
   worktree when `[git] create = "herd"`; with the example's `create = "worker"`, it starts in
   `[paths] worker_cwd` and makes its own worktree with `wt`.
3. herd opens a pane in herdr, starts the harness and types the first prompt once the screen
   check passes. The session is live, and a worker's item moves to `running`.

> [!NOTE]
> If Claude Code stops at its "trust this folder" dialog, the start fails with reason `trust`.
> herd never answers that dialog: answer it in the pane, or open Claude Code once by hand in
> that folder beforehand.

### herd starts the next item

herd can ask for an item's worker itself when the item is ready, with a command called
`dispatch.next`. It does this only if you switch it on: add a `[dispatch]` table to
`policy.toml` and approve the change on the board.

```toml
[dispatch]
max_workers = 2            # herd may start items by itself, at most this many workers at once
```

The table and `max_workers` are two separate switches:

| In `policy.toml` | When an item becomes ready |
| --- | --- |
| no `[dispatch]` table | herd does nothing, at any level and inside any away window |
| the table, no `max_workers` (or `0`) | herd files a card for you and never starts the worker by itself |
| the table and `max_workers` | herd files a card or starts the worker, as the level of `dispatch.next` says |

There is no setting for "start as many as are ready". Take the table out again and herd stops at
once and withdraws the cards that still wait.

An item is ready when it's `todo` and every item it depends on is done; one that depends on
nothing is ready as soon as it's made. These never become ready this way, so start them with
`herd spawn`:

- an item whose note gives `depends_on` in words (anything but a list of keys, or `none`),
  because herd can't tell when that's done. One that names a key no item has yet waits for that
  item;
- an issue handed to herd without acceptance criteria
  ([Work that comes from Linear or GitHub issues](#work-that-comes-from-linear-or-github-issues));
- an item in a plan that isn't active, or in the Ad hoc plan;
- an item a breaker or its budget holds, or whose start already waits.

What you see depends on the level of `dispatch.next` in `policy.toml`:

| Level | When an item becomes ready |
| --- | --- |
| `suggest` (the default) | a card in the Inbox: "herd suggests it, because 3a merged; 3b can start". **Do it now** starts the worker. |
| `click` | the same card with **Approve start** |
| `auto` | herd starts the worker, if `max_workers` is set and herd may start the item by itself (below); otherwise the card with **Approve start** |
| `observe`, `off` | nothing |

```mermaid
flowchart TD
    A["An item becomes ready"] --> B{"A dispatch table?"}
    B -->|no| N["Nothing happens"]
    B -->|yes| C{"Level of dispatch.next"}
    C -->|"suggest or click"| K["A card in your Inbox"]
    C -->|auto| D{"max_workers set, and herd saw the last dependency merge?"}
    D -->|no| K
    D -->|yes| S["herd starts the worker"]
```

An away window raises the level to `auto` when you open it for new work: `herd away --for 8h
--new-work`, **also start new work** on the board, or `--kinds dispatch.next`. A window you
open from a terminal waits for your approval on the board. Then, if `max_workers` is set, a
merge herd sees happen starts what waited for it, with the exceptions below. A
[lane](configuring.md#lanes) whose table for its light names `dispatch.next` raises it for its
own items while its light is down, up to the level the table gives, and not for an item forced
Lit or outside the lane's band. With [review backpressure](configuring.md#review-backpressure),
a lane's start waits as a card while too much waits for your review, and herd starts it by
itself once fewer do.

#### When herd starts it without asking

At `auto` herd starts by itself only the next item: one that waited for other items, when herd
sees the pull request of the last of them merge. herd must have read that pull request while it
was open and then again as merged. These all get the card with **Approve start** instead:

- an item that depends on nothing;
- an item made after its dependencies were already done;
- an item that was changed, or had a dependency added or removed, after they were done;
- an item whose last dependency was done some other way: it came in already done from a note
  or an import, it was recorded on a pull request that had merged before herd read it, or an
  older version of herd recorded the merge (it didn't note whether it had watched it).

The dates in a note don't matter here; herd goes by its own log. Anyone can make an item ready
in one of those ways: a planner, a shell with `herd item add` or `herd item set`, any process
that writes a note in the plan folder. None of them can start a worker without your click by
asking for one, so none of those ways starts one either.

> [!IMPORTANT]
> One case is left. An item someone adds that depends on unfinished work, or on an item
> recorded on a pull request that is still open (or that herd last read as open), does start by
> itself when herd sees that pull request merge, even if it was added after you opened the
> window. So look at what a plan holds before you open a window for new work. If you want every
> start to wait for you, open none, keep `dispatch.next` at `click` or lower and leave it out of
> your lanes' tables. With the forge off herd sees no merge, so at `auto` every ready item is a
> card.

herd also never starts by itself an item it already has an answer about: you dismissed a card
for it, a start of it that herd made ran (and failed, say), or herd was refused in a way it
doesn't try again after (the deny list, say). When such an item becomes ready again, it gets a
card, and at `auto` that card has **Approve start**.

The worker starts on the same path as `herd spawn PLAN/KEY`, with the same checks. One thing
differs: herd uses the harness, permission mode and model the item records (`herd item add
--harness`, `--perm`, `--model`), else the role's defaults, while `herd spawn` uses its own
flags, else the role's defaults, and doesn't read what the item records. The card shows what the
worker will start with. A planner may still spawn workers itself, and a supervisor on shift may
file `dispatch.next` too. Whoever asks first wins: the second start for the same item is refused.

#### Cards that wait, and levels that change

A card you dismiss doesn't come back while the item stays ready. To start that item later, use
`herd spawn`. The one exception: if someone gives the item a new dependency that was done after
the card was made, herd files a new card. herd doesn't start the item by itself then either,
not even inside a window for new work.

A card that waited for your answer and expired without one (after `[watch] suggestion_ttl_h`
hours, 8 by default) doesn't come back at the same level. When the level rises, herd files the
item again: at `click` as the card with **Approve start**, and at `auto` as a start, if herd
may start the item by itself. For an item herd may not start by itself, and for every item while
`max_workers` isn't set, `auto` means the card with **Approve start**, as `click` does. The level
rises when you set a higher one in `policy.toml`, open a window for new work, or switch a lane
whose table raises `dispatch.next` for the item.

The level can fall as well: the window ends, you revoke the lane's switch, you force the item
Lit, or you take `max_workers` out. herd checks once more right before it starts a worker. A
start that herd approved by itself and hasn't begun comes back as a card at the level it has
now, and the card says why, for example "its level fell from auto to suggest before herd acted:
the away window that raised it has ended". At `observe` or `off` it is refused instead. A start
you approved yourself goes ahead while the level is still `click` or higher. So when you step
back in, nothing new starts behind you.

herd files nothing while it is paused, while another herd acts on the same herdr, or while herdr
isn't connected. An approved start that meets a pause goes back with the reason `paused`.

<details>
<summary>When herdr goes away, and when a start fails</summary>

herd files nothing while herdr isn't connected: a start could only fail, and a card would use
up its hours while you can't act on it. When herdr is back, herd files what became ready in the
meantime, as if nothing had happened. While herdr is away, **Approve start** is refused with
"herdr is not connected", and the card stays as it is.

If herdr goes away while herd is starting an item, before herd has asked it to start the agent,
that try ends `refused` or `failed` without a notice, doesn't count as an answer about the
item, and herd files the item again when herdr is back. It doesn't matter how far the try had
got: making the worktree, asking for the pane, waiting for the pane's shell, or checking the
pane one last time. herdr counts as gone when herdd has lost its connection to it, or has
connected to it anew, as it does after a restart. The same goes for the next try if herdr goes
away again. If a try had already made the item's worktree, a later one uses it. A pane it had
opened is left alone, and the next try opens its own.

A start ends `unknown` when herd can't tell what happened: herd asked herdr to start the agent
and got no answer, herdr took the request for the pane and never answered it, herdd stopped in
the middle of the start, or herd typed the first prompt and saw no turn start. herd then leaves
the item alone until you have looked at the pane and started it yourself. A try that fails
while herdr is there and answering is a failed start like any other.

When herd can't start an item it filed a `dispatch.next` for, a notice says which item and why.
If the item lacked something (a `pr` item with no repository, say), herd tries again once you
change the item; because the item changed, that try is a card and not a start. If a worktree
was in the way, removing it doesn't change the item: use `herd spawn`, or `herd spawn --force`
to start the worker in the worktree that is there. After any other refusal or a failed start
herd doesn't try again while the item stays ready: use `herd spawn`. If the item becomes ready
again later, because someone gave it a new dependency that was done after that try, herd files
a card for it and doesn't start it by itself.

</details>

#### Limits

`max_workers` counts workers across every plan; `max_workers_per_plan` narrows that in one
plan, and by itself doesn't let herd start anything. Past a limit herd waits, and starts the
next item when a worker ends or its item is done, oldest first. The limits hold your clicks on a
`dispatch.next` card too: past one, **Approve start** and **Do it now** are refused and the card
stays. Only `herd spawn` isn't held by them. herd also shows no more cards than a limit you set
leaves room for, and files at most 8 `dispatch.next` for one item in an hour.

Setting `max_workers`, or raising it, waits for your approval on the board; lowering it or taking
it out applies at once. When you take it out, herd is back to cards: a start that waited for room
becomes a card with **Approve start**. `max_workers_per_plan` runs the other way, since `0`
means no limit of its own: raising it or taking it out waits for your approval, and setting or
lowering it applies at once. The details are in
[profile.md section 3](../reference/profile.md#dispatch).

### Where the panes go

Planners, workers and reviewers open in the `herd` workspace, in one tab per plan named after the
plan. Sessions without a plan share an "Ad hoc" tab. The planner sits top left, and each new
worker or reviewer splits the largest pane whose two halves still hold `[layout] min_cols` by
`min_rows`. When nothing fits, an overflow tab such as "Demo · 2" opens. Your desk and routines
get workspaces of their own.

| Session | Agent name | Pane title |
| --- | --- | --- |
| planner | `demo-plan` | `Demo · planner` |
| worker | `demo-3b` | `PR 3b · ACME-123 · #42` |
| reviewer | `demo-3b-rev` | `PR 3b · ACME-123 · #42 · review` |
| desk, routine | `desk`, `r-<rule id>` | the agent name |

Use the agent name with `herd close` and `herd tell`. If panes drift out of this shape,
`herd layout tidy` shows how herd would regroup them and `herd layout tidy --apply` does it.

### Resume a session

`--resume SID` restarts a conversation with herd's flags and no first prompt. `SID` is the
harness's own session id, shown as `harness_session` in `herd whoami --json`. A lost session that
held that id starts again with its plan, item and role. herd refuses (exit 6) while a live agent
still runs that conversation. A routine can't be resumed.

When herdr restarts, it reopens agents without herd's flags. herd marks them *restored* and
suggests a restart on the board. A session that ran in a sandbox, or whose lane is dim or dark,
waits instead: herd holds it, types nothing into it, and restarts it in its sandbox. The restart
runs by itself where the lane's light allows it, and waits on Home otherwise.

### Adopting an agent you started yourself

An agent you started in herdr yourself is not herd's: herd shows it on the board and never
types into it. To hand it to herd, adopt it as a planner, a worker or your desk. It keeps
running in its pane, with its conversation; nothing restarts.

Say you started Claude Code in a pane to think about a plan, and now want it as that plan's
planner. In its pane, have it run:

```sh
herd register demo            # or: herd adopt --plan demo
```

The plan is registered at once. The adoption waits for your approval on Home (exit 8). From your
own terminal, name the agent by its pane or session id: `herd adopt w2:p3 --item demo/3b`. On
the board, **Adopt…** in the agent's panel runs at once.

Once you approve, herd writes the planner's contract and types ``Run `herd contract` and follow
it.`` into the pane when its composer is empty. From then on it is herd's planner: `herd whoami`
in that pane says so, and its news, wakes, nudges, take over and close work as for a planner
herd started.

herd finds the agents it types into by their herdr name. An agent you started without one gets
the name herd would give that role, such as `demo-plan`, through herdr, when the adoption runs.
If another agent holds that name, it gets `demo-plan-2`.

Some agents can't be adopted. The harness has to take the role: Codex, Pi and Cursor can't be
planners or desks. A plan with a live planner, an item with a live worker, and a second desk are
refused. So is a worker for an item in a dim or dark lane: such a worker runs in herd's sandbox,
so `herd spawn` the item instead. What an adopted agent lacks until you restart it is in
[Limits](limits.md#adopted-agents).

## Close a session

```sh
herd close demo-3b           # session id, agent name or pane id
herd close demo-3b --force   # close the pane at once
```

You or the plan's planner can ask; with the example policy it waits for your approval. herd types
the harness's exit command and waits for the pane to end. If that doesn't happen within 10
seconds, or with `--force`, a blocked agent or an untested harness version, herd closes the pane
directly.

The conversation stays resumable and the worktree stays where it is. Remove the worktree with
`wt rm` when you're done with it. With `[cleanup]` in `policy.toml`, herd closes a finished worker
or reviewer and removes its worktree itself
([Run herd day to day](operating.md#close-finished-sessions-and-remove-their-worktrees)). A
routine that runs past its `max_minutes` gets a close suggested.

### Take over a session

When you want to work in an agent's pane yourself, take the session over: **Take over** in its
panel on the board, or `herd take-over demo-3b` from a terminal. While you hold it, herd types
nothing into the session, parks the nudges, wakes and closes it would send, asks no judge about
it, and forces its item Lit. Hand it back with **Hand back** or `herd hand-back demo-3b --note
"…"`; your note becomes the session's next message. A hand back from a terminal waits for your
approval on the board.

`herd guard demo-3b guarded` (**Ask first** on the board) is the lighter touch: the agent keeps
working, and everything herd would do to the session waits for your click, whatever its level.
`herd guard demo-3b free` lets herd act at its levels again; from a terminal it waits for your
approval. What happens to
what herd parked is in [Use the board](board.md#take-over-a-session-and-hand-it-back).

## What each role may do

| A session may | planner | worker | reviewer | desk | routine |
| --- | --- | --- | --- | --- | --- |
| start and close sessions, start PR sessions | its plan | | | | |
| add and reopen items | its plan | | | | |
| record facts (`herd item set`) | its plan | its item | | | |
| report milestones | | its item | | | |
| file a report | | its item | its item | | |
| give a verdict | its plan | | its item | | |
| message another session (`herd tell`) | its plan | its plan | its plan | | |
| ask you (`herd ask`), pause herd, finish (`herd done`) | yes | yes | yes | yes | yes |

No session may close an item or merge; those are yours. Only the planner may message a reviewer.
Any session may pause herd with `herd pause`, but `herd resume` from a session waits for your
approval. A routine does its task and ends with `herd done`.

## What a session is told

Each session gets a contract rendered from `templates/contracts/<role>.md` in your profile. The
example profile ships one per role in `profiles/example/templates/contracts/`. Parts of it depend
on the item's kind and the harness. Every contract tells the agent to:

- run `herd whoami` first, and stop with `herd ask` if it doesn't show its session;
- run `herd ask -m …` before stopping when it needs you;
- message other sessions with `herd tell`, never by typing into their panes;
- leave herd's home folder alone.

The example's first prompts for a worker, planner, reviewer and the desk start "Run `herd contract`
and follow it", so no prompt points into herd's home. Claude Code and Pi also get the contract
through a launch flag. Claude Code's session-start hook prints `templates/primer.md` and the
contract at every start, so they come back after a resume, `/clear` or compaction.

## The commands agents use

| Command | Does |
| --- | --- |
| `herd whoami` | shows the session, role, item and plan herd sees here |
| `herd contract` | prints the contract again |
| `herd` | shows the board as text |
| `herd events` | prints news since the last read |
| `herd events --wait` | waits for news (540 s, or `--wait-timeout S`); exits 10 if none came |
| `herd ask -m TEXT` | asks you something, then the agent stops |
| `herd tell TO -m TEXT` | messages a session, an item's worker or a plan's planner |
| `herd milestone M [REF] [-m TEXT]` | reports `draft`, `blocked`, `unblocked` or `ready` |
| `herd item set REF k=v` | records `ticket`, `branch`, `pr`, `commit` or another fact |
| `herd item threads` | lists the review threads that still need an answer |
| `herd report [REF]` | files a report from standard input |
| `herd item verdict REF V --sha SHA` | gives `merge` or `fix` for the commit reviewed, with an evidence table on standard input |
| `herd done [-m TEXT]` | ends a routine; a report may follow on standard input |
| `herd register PLAN` | makes this session the plan's planner |
| `herd item add PLAN KEY --title T` | adds an item (`--kind`, `--repo`, `--depends-on`, `--note`, `--harness`, `--perm`, `--model`) |
| `herd refresh PLAN` | reads the plan's PRs from GitHub now |

Planners also use `herd spawn`, `herd close` and `herd item list --plan P --startable`.

```sh
herd milestone draft -m "PR open"
herd item set demo/3b pr=acme/shop-api#42
herd report demo/3b < report.md
herd tell demo -m "3b waits on 3a"
herd item verdict demo/3b fix --sha 9f2c1ab -m "No test for the empty cart"
```

While herdd is down, `item set`, `done`, and a `report` or milestone that names its item
(`herd report demo/3b`, `herd milestone draft demo/3b`) are saved and sent when it's back. A
`ready` milestone never is: the gate needs an answer.

Exit codes worth knowing:

| Code | Meaning |
| --- | --- |
| 2 | the command line is wrong, or a verdict's table can't be read |
| 3 | refused |
| 4 | herdd isn't reachable (inside Claude Code's own sandbox, run the command outside it) |
| 5 | not found, or not a herd session |
| 6 | the current state doesn't allow it; a failed ready gate lists what's left |
| 8 | stored and waiting, usually for your approval |
| 10 | `herd events --wait` timed out with no news |

The full list of commands, flags and codes is in the [CLI reference](../reference/cli.md).

## Messages, wakes and nudges

### Messages

`herd tell` stores a message; it never types it. The other session reads it with `herd events`.
Sessions can message only within their own plan, and only the planner can message a reviewer.
Your shell can't send messages: write to a session from the board's reply box instead
([Answer an agent](board.md#answer-an-agent)).

### Wakes

A session **has news** when something addressed to it is unread. A planner hears about its items'
milestones, reports, verdicts and endings, and about its lost sessions. A worker hears about a
`fix` verdict. Every session hears its messages, and the outcome of its own commands.

When a session rests with news older than `[watch] wake_grace_s` (20 s), herd files a wake. It
gives it one line from `templates/nudges/pointer.txt`: "herd: there is news for you. Run: herd
events". A wake that waits is withdrawn once the session reads its news. Pi hears news through
herd's extension instead, and a Claude Code planner usually has `herd events --wait` running.
herd wakes only sessions it started itself, never ones herdr restored.

### Nudges

| Nudge | Fires when |
| --- | --- |
| `nudge.ci` | checks fail on the PR's head commit |
| `nudge.conflict` | the PR conflicts with its base, or fell behind after another item's PR merged |
| `nudge.comments` | review threads stay unanswered past `[review] comments_quiet_min` (5 min), or changes were requested |
| `nudge.continue` | a worker rests, and `[watch] idle_stuck_min` (20 min) has passed since its last milestone or finished turn |
| `nudge.report` | the item is done and has no report |

Each one gives its file from `templates/nudges/` to the item's worker. Its level in
`policy.toml` decides whether herd only suggests it, waits for your approval, or sends it alone;
the example policy has every nudge at `suggest`, and an away window raises them to `auto`. The
example's `[caps]` also bound them per session: 2 `nudge.continue`, 3 `nudge.comments` and 2
wakes. How a nudge gets there depends on the harness: see
[Messages through hooks](#messages-through-hooks).

This is a CI nudge from start to end:

```mermaid
flowchart TD
    A["Checks fail on the PR's head"] --> B["herd files nudge.ci"]
    B --> C{"Level of nudge.ci"}
    C -->|"suggest or click"| D["A card in your Inbox"]
    C -->|auto| E["herd sends it"]
    D -->|"you press Do it now or Approve"| E
    E --> F["The worker gets it by hook or typed"]
    F --> G["The worker fixes it and pushes"]
    G -->|"fails the same way at 2 heads"| H["A breaker hands the item back to you"]
```

A stuck worker gets one `nudge.continue` for each stretch without progress. Progress is a
milestone or a finished turn. A reconnect to herdr, a status herdr is unsure of for a moment, and
an agent that loads its conversation after a restart or a restore are not, so they start no new
nudge. herd can't tell a moment of `working` from a short turn: either one ends the stretch. After
a turn that reaches no milestone, the next nudge waits the whole `idle_stuck_min` again.

### A judge before continue

A worker that rests may have finished, may be waiting for you, or may be stuck on something it
can't fix. A nudge helps only when it just stopped partway. To tell these apart, give herd a
judge: a program in `rules.toml` that reads the end of the worker's pane, and how long the worker
has gone since its last milestone, and answers `continue`, `needs_user`, `done` or `blocked`,
with a one-line reason. The example profile has one, commented out, that asks Claude Haiku
through `claude -p`.

With a judge, herd asks it once for each stretch, in place of the nudge:

| The judge says | herd |
| --- | --- |
| `continue` | files `nudge.continue`, as it would without a judge |
| `needs_user` | shows the worker in the Inbox under Left for you, with the judge's reason as its question, as if it had run `herd ask`. Answer it in the reply box or in its pane. |
| `done`, `blocked` | records the answer and leaves the worker alone |

When the judge times out or gives an answer herd can't read, herd nudges as it does without a
judge, and a notice says what went wrong. With `nudge.continue` set to `off`, herd doesn't ask
the judge at all, and it asks nothing about a session you took over. The worker's panel on the
board shows the judge's latest answer: the outcome, when, and its reason. Every answer is a
`session.judged` event; `herd events --all --kinds session.judged` lists them. What each call
cost, as the program reports it, shows under the role judge in Activity's Costs tab. The
setting and what the program gets are in [profile.md section 6](../reference/profile.md#the-judge).

### Breakers

Nudges help a worker that stopped partway. They don't help one that goes round in circles, and
herd would keep paying for its turns. A breaker stops that: it hands the item back to you and
herd stops working it by itself. Three things trip it:

| Signal | Trips when |
| --- | --- |
| `session.looping` | the PR fails CI the same way at 2 heads (the same failing checks and the same first line they say), or a push brings the PR back to the files of an earlier head |
| `session.no_progress` | the worker finished 4 turns in a row without progress, and herd nudged or woke it in that stretch. Progress starts the count again: a new commit on the item's branch (pushed or not, herd reads it with git), a new head of its PR, the session's start or restart, your hand back after a take over, and for a research item a report |
| `session.usage_limited` | the harness says the account hit a usage limit: Claude Code's `StopFailure` hook, or a Pi error that reads as a rate limit, a quota or HTTP 429 |

Four more watch work you left to a dim or dark lane, and trip only while a lane's switch reaches
the item. With no lane, or with every lane Lit, they do nothing:

| Signal | Trips when |
| --- | --- |
| `pr.foreign_commit` | a push brings a commit your `[forge]` account didn't make: another person, a bot, or a change made on GitHub. A commit GitHub ties to no account doesn't trip it |
| `pr.out_of_scope` | a push changes a file outside the `match.paths` of the item's lane |
| `pr.base_red` | the branch the PR merges into fails its checks, once for each red head of that branch |
| `item.fix_rounds` | reviewers asked to fix 2 heads of the PR |

When one trips, the item is forced Lit with herd's own hold, so no lane's switch reaches it. The
nudges and wakes herd filed for it that still wait are withdrawn, and herd files no new nudge,
wake, judge call, reviewer, merge or start for the item. One card in the Inbox says what tripped
and what herd saw, such as "demo/3b is handed back to you: breaker on session.looping:
example-org/app#12 failed CI the same way at 2 heads, the last bbb2222 (test: assertion
failed)". Look at the pane, take over or answer the worker, then press **Clear** on the item's
panel to let herd work it again. Your own commands and the worker's run all along. A breaker on a
session with no item, such as a planner, only posts a card that the session needs you.

The settings are `ci_rounds`, `no_progress` and `fix_rounds`, and `foreign_commits`, `red_base`
and `out_of_scope`, under `[breakers]` in `policy.toml`; `0` or `false` turns one off
([profile.md section 3](../reference/profile.md#breakers)). A breaker only ever takes away:
lowering a number or turning one on applies at once, raising a number or turning one off waits
for your approval. An item's `[budget]`, once spent, holds the item the same way.

## A supervisor on call

The board tells you everything, but you have to look at it. A supervisor looks for you: a
program in `rules.toml` that herd wakes when something may need you, and that answers with one
decision. The example profile has one, commented out, that asks Claude Haiku through `claude -p`.

Uncomment it, set `argv[0]` to the path `which claude` prints, and approve the change on the
board. It starts `off`. Switch it on with **Supervisor** under Settings, which applies at once,
or with `herd supervisor on-call` from a terminal, which waits for your approval on the board.
`herd supervisor off` switches it off at once from anywhere.

No timer wakes it. herd's own code, which costs nothing, looks for four signals and lets nothing
else through:

- a session asks you something (`herd ask`, or the judge's `needs_user`);
- a breaker hands an item back to you;
- an item has been ready to start for half an hour and no worker is working;
- a pull request has been ready for 8 hours and is still open.

Two more wake it only if you name them in `wake_on`: a worker that finished a turn and still
rests a minute later (`turn_done`), and the judge saying something outside a stuck worker stops
it (`judge_blocked`).

Each signal wakes it once. A signal about a session you took over, or its item, waits until you
hand the session back. Signals from before you last set its mode never wake it, and signals that
come due while herd is paused, or after the day's budget is spent, are dropped. It gets the
signal, the session and item it is about, the end of the session's screen, the item's pull
request as GitHub last showed it (its checks and diff stat), a short summary of the board and
what it noted earlier today, and answers with one of:

| Decision | What you see |
| --- | --- |
| `silent` | nothing |
| `digest` | a line for today's running digest. The next wakes see it, and so does the daily digest. |
| `tell` | a card under For your information. A `[notices]` program sends it on too, such as to your phone. |
| `act` | a card with the one herd command it would run, for you to copy. On call herd never runs it. |

On call the supervisor can't do anything else: it files no command, raises no level and types
into no pane. An answer herd can't read, or a program that times out, posts nothing, and a notice
says what went wrong.

It costs a little each wake. herd adds up the cost the program reports and counts the wakes for
the day, and shows both on Home and under Settings. When either reaches the limit in
`rules.toml` (by default $2 or 40 wakes), herd stops waking it until midnight and tells you once.
It also puts at most `max_tells_per_hour` cards in front of you in any hour (6 by default); past
that its signals wait until the hour has passed. The setting and what the program gets are in
[profile.md section 6](../reference/profile.md#the-supervisor).

To have it on for a while only, give the switch an end: `herd supervisor on-call --for 2h`, or
`herd supervisor on-shift --until 07:00` for the night. At the end herd puts it back in the
mode it had before.

### On shift

On shift the supervisor's `act` may name a command for herd to file, and herd files it as the
supervisor through the same checks as yours. It may file six kinds, each about the item or
session it was woken for:

| Kind | Does |
| --- | --- |
| `dispatch.next` | starts the item's worker |
| `session.close` | closes the session |
| `lit.force` | holds the item Lit, so no lane grant applies to it |
| `session.restart` | closes the session and starts it again on its conversation |
| `nudge.continue` | tells the worker to carry on |
| `nudge.ci` | tells the worker its CI failed, only while herd sees a failed CI. herd has no command to run CI again. |

Each runs only at your own level for it. At `auto` it runs; at `click` or `suggest` it waits in
your Inbox like any other command; at `observe` herd only records it; at `off` herd refuses it.
The supervisor never files anything else: no merge, no grant, no level, no lane or light, no
change to its own mode. It approves nothing, not even its own commands, and files nothing about a
session you hold or its item. Nor does it file anything about an item herd holds for you, or the
item's sessions: one a breaker or the item's budget handed back, one its size band holds, or one
a hard stop holds. When you take a session over while it is deciding about it, herd drops what
it decided.

What ran without your click is under **Decided without you** on Home, for a day, each with an
**Undo** or the reason there is none: its hold comes off with `lit.clear`, and a worker or
planner it closed opens again on the same conversation. A worker it started, and a command that
failed, can't be undone. The daily digest lists every decision it made and everything it ran.

When you come back, one card sums up the shift: how often it woke, what herd filed for it and
how each stands, what it refused to file and why, and what waits for you. herd knows you are back
when you first open the board, come back to its tab, or click, type or scroll in it after the
shift ended, or when you switch the supervisor yourself on the board. A shift on which it never
woke gets no card.

Going on shift loosens, so `herd supervisor on-shift` from a terminal or a session waits for
your approval; on the board **On shift** applies at once. Going down to on call or off applies
at once from anywhere. When its own budget, the `[budget]` of any lane or the total `[budget]` is
spent, herd puts it back on call by itself and tells you once; you put it on shift again.

## An independent review

A reviewer judges a change from the item's note, the diff and the PR. It never gets the worker's
report or messages:

- Its contract names the note. Its first prompt names the PR and the commit to review.
- `herd item show` gives it the item without its reports, and without the text of other
  sessions' commands: milestone notes, messages, and replies you typed.
- `herd events` gives it only its own news, whatever filters it passes. `herd` leaves out the
  text of other sessions' rows.
- Only its plan's planner can message it. A worker's `herd tell` to it is refused (exit 3). You
  can still write to it from the board.

The PR description is the worker's too. The reviewer's contract tells it to check what it says,
never to take it as proof.

### herd starts a reviewer

herd can start a reviewer itself when a PR is ready, with a command called `review.start`. It
does this only if you switch it on: add a `[reviews]` table to `policy.toml` and approve the
change on the board.

```toml
[reviews]
rounds = 2      # reviewers herd starts for one item, one per head
```

With the table, herd files a `review.start` each time the ready gate passes a head that has no
verdict yet: the worker ran `herd milestone ready` and the checks on that head passed. It files
one per head, whatever becomes of it, so a card you dismiss doesn't come back for that head. The
reviewer starts the same way as with `herd pr-session REPO NUM`, with the same checks, and on
the harness `[roles.reviewer]` names. What you see depends on the level of `review.start`:

| Level | When the gate passes a head with no verdict |
| --- | --- |
| `suggest` (the default) | a card in the Inbox. **Do it now** starts the reviewer. |
| `click` | the same card with **Approve start** |
| `auto` | herd starts the reviewer |
| `observe`, `off` | nothing |

A `fix` verdict sends the item back to `draft`, and the worker gets the reviewer's note in its
news, as with any reviewer. When the worker pushes and the gate passes the new head, herd starts
the next round. The reviewer of the round before rests in its pane: herd doesn't wait for it
and doesn't close it. While a reviewer of the item is still working, herd waits. Each counted
`fix` also counts toward the [`item.fix_rounds` breaker](#breakers) when a lane's switch reaches
the item.

Each head herd started a reviewer for is one round. Once an item has had `rounds` of them, herd
starts no more for it, and a notice says so. Review the PR yourself then, or start a reviewer
with **Start a reviewer** on the board or `herd pr-session`.

A card that waits is withdrawn when its head isn't due any more: the item left `ready`, the PR
moved to another head, or a verdict for that head came. herd files nothing while it is paused,
while herdr isn't connected, or while a breaker or its budget holds the item. When herd's own
`review.start` is refused, a notice says which item and why.

Adding the table, or raising `rounds`, waits for your approval on the board. Taking the table
out, or lowering `rounds`, applies at once. Taking the table out (or setting `review.start` to
`off`) also withdraws the cards that still wait; lowering `rounds` leaves them, and one you
approve still starts its reviewer. The details are in
[profile.md section 3](../reference/profile.md#reviews).

### Run the reviewer on another harness

In `profile.toml`, `[roles.reviewer] by_worker` names the harness a reviewer runs on for each
harness a worker runs on. Each one must be in `allow`:

```toml
[roles.reviewer]
default = "claude"
allow = { claude = "ask", codex = "unattended" }
models = { codex = "gpt-5.6-luna" }
by_worker = { claude = "codex" }
```

herd looks at the harness of the item's last worker. Here a worker on Claude gets a reviewer on
Codex, and any other worker a reviewer on the `default`. `herd pr-session --harness` still wins.

### Evidence for a verdict

The reviewer gives its verdict with an evidence table on standard input. Each row is one bullet
under the note's "Done when" heading, copied as it is, with its proof (a test, a command and its
output, or a file and line) and `pass` or `fail`:

```sh
herd item verdict demo/3b merge --sha 9f2c1ab -m "Ready" <<'EOF'
| Criterion | Proof | Result |
| --- | --- | --- |
| The cart total comes from the API. | tests/cart.rs:40 `total_from_api` | pass |
| `make test` passes. | `make test`: 112 passed | pass |
EOF
```

herd reads the note when the verdict comes, and matches rows to bullets by their words; case,
backticks, asterisks, spacing and a final full stop, colon or semicolon don't matter.

herd also checks what a passing row cites, at the commit the verdict names. It reads git at that
commit, in the item's worktree or its repository's clone, never the working tree:

- a file: a path from the repository's root with a folder and an extension, such as
  `tests/cart.rs`, must be a file in that commit. With a line (`tests/cart.rs:40`, `:40-52` or
  `#L40`), the file must have that many lines. A file at the root, such as `README.md`, has no
  folder, so herd doesn't check it;
- a test: a name in backticks with an `_` in it, a path of names joined by `::`, or a Go-style
  `TestName`, such as `total_from_api`, must be in the tree, in a file or as a file's name.

A command and its output, like the second row above, can't be checked, so herd leaves it as
written. A reviewer's `merge` counts as `fix` when:

- there's no table;
- a bullet has no row;
- a row says `fail`;
- a passing row cites a file, a line or a test that isn't in the commit;
- herd can't read the note (or it's larger than 1 MiB), can't find the commit, or git fails or
  takes longer than 30 seconds.

An item without a note, or a note without "Done when", needs a table of one row at least. herd
records the `fix`, says why on the command's output, and keeps the reviewer's `merge`, the
reason and the table on the `item.verdict` event. The worker hears about it as about any `fix`.
A table herd can't read is refused before it's sent (exit 2). A table holds at most 64 rows.

Your verdicts and the planner's need no table; one you give from a terminal waits for you to
confirm it on the board. Write each item's acceptance criteria as bullets under a
`## Done when` heading in its note; the example planner contract asks for that.

The reviewer's verdicts feed a lane's grades
([`[grades]`](../reference/profile.md#grades)): an item it passed on its first counted verdict
counts as passed, and a `fix` of yours for a head it passed counts as a false positive.

## What herd reads from GitHub

herd reads GitHub through `gh`, as `[forge] account`, for the owners in `[forge] owners` only.
Agents push, open PRs and answer reviews themselves. herd writes two things, each only when you
switch it on: a merge, in the repositories you name for it ([Merge a ready PR](#merge-a-ready-pr)),
and a short status line on each issue you hand it with a label
([Hand an issue to herd](configuring.md#hand-an-issue-to-herd)).

herd polls every `[forge] poll_active_s` (60 s) while a session is live or the board is open, and
every `poll_quiet_s` (600 s) otherwise. `herd refresh PLAN` reads at once. A worker's PR is found
by repository and branch, or recorded with `herd item set REF pr=…`.

A review thread still needs an answer while it's unresolved and was started by someone who
counts: an owner, member or collaborator of the repository (or anyone, with
`[review] thread_authors = "anyone"`). A bot counts only when `[review] allow_bots` names it. A
reply by the PR's author after the last comment of someone who counts answers the thread, until
that person writes again. A thread the PR's author started counts until it's resolved.

A verdict counts only for the PR's current head commit. A `fix` moves a `ready` item back to
`draft` and tells the worker. When the PR merges, the item is `done`. When it closes without
merging, the item is `closed` and you get a notice.

`herd milestone ready` passes the gate for a `pr` item when:

| The gate checks | Passes when |
| --- | --- |
| the pull request | one is recorded and open |
| its checks | GitHub reported them on the PR's head and none fails or is still running, or there are none |
| review threads | none that counts is open |
| a report | the worker filed one |

The gate reads the PR from GitHub right then, whatever the last poll saw. Just after a push,
while the checks GitHub reports still ran on an older commit, the gate says so and names both
commits. When the gate passes, herd records the head it passed.

### Merge a ready PR

herd can merge a ready item's PR, or add it to the merge queue, as `pr.merge`. It does so only in
the repositories `[merge]` in `policy.toml` names, and each one gets one act:

```toml
[merge]
queue = ["example-org/app"]    # add the PR to the merge queue once it is approved
direct = ["example-org/docs"]  # merge it, with the repository's default method
```

A repository with an auto-approver and a merge queue belongs under `queue`: herd never merges
there itself. herd files a `pr.merge` for each head that passes the ready gate (under `queue`,
once the PR is approved). It names that head, and herd refuses it when the PR isn't open, is a
draft, has changes requested or (under `queue`) isn't approved, its head has moved, its checks on
that head aren't green, or a review thread counts. Right before it acts herd reads the PR from
GitHub once more, and the request names the head, so GitHub refuses it too if a push lands in
between. A direct merge uses the method GitHub gives as the default in that repository when the
repository allows it, else the only one it allows; herd never picks one of several. Under
`queue`, a base branch with no merge queue fails with `no_queue`. If GitHub doesn't answer, the
merge ends `unknown` and herd doesn't try again; the next poll shows what happened.

`pr.merge` waits for your click by default. At `auto` herd's own `pr.merge` runs without it,
except while a hard stop is in play (the PR changes a file `[hard_stops]` names, or herd couldn't
read all its files), while you hold one of the item's sessions, and, for an item in a lane with
`[grades] audit`, until that many of the lane's items are done. Anyone else's `pr.merge`,
`herd merge` from your shell included, always waits for the click. Sessions can't ask for one.

> [!WARNING]
> A breaker, a band, a `lit.force` or a hard stop's hold on the item stops every merge of it,
> yours too: herd withdraws its card and refuses a merge you ask for, naming the hold and how to
> lift it. A hard stop's hold stays after a push takes the file out again, until you clear it.
> Once you lift it, herd files the head again. The item budget stops only herd's own merge,
> since a merge spends nothing.

When the head moves after the gate passed, the merge waits for the gate again: the worker runs
`herd milestone draft`, then `herd milestone ready` on the new head.

## Work that comes from Linear or GitHub issues

herd can turn issues into items: issues delegated to its agent user in Linear (`[linear]` in
`profile.toml`), and GitHub issues you label for it (`[intake]`). Setting both up is in
[Configure herd](configuring.md#take-work-from-linear). For the agents, an issue's item is like
any other, with a few rules:

- The issue's text is someone else's words. herd cleans it and puts it only in the item's note,
  below herd's own words and marked as coming from outside. The worker and the reviewer read it
  there; no prompt, contract or nudge holds it, and nothing in it picks a repository, a kind, a
  lane or a level.
- The issue's acceptance criteria become the note's "Done when", which the reviewer's
  [evidence](#evidence-for-a-verdict) is checked against. An issue without them is a card, not
  work: herd doesn't start it by itself, but `herd spawn` does.
- On a Linear issue, each question the item's worker asks with `herd ask` shows on the issue's
  agent session. Answer it on the board: nothing written in Linear reaches the agent.
- A stop you press on the Linear agent session closes the item's workers, as your own close on
  the board would. A stop from anyone else is refused.
- herd keeps the text it took. An edit of the issue after that reaches neither the item nor its
  agents.

## Harness support

These are the versions in herd's built-in manifests. herd starts a harness, and types into it,
only at its tested version, unless you let it run later ones (below).

| Harness | Tested version | Roles | Permission modes | Contract by | Gets herd's messages by |
| --- | --- | --- | --- | --- | --- |
| Claude Code (`claude`) | 2.1.351; 2.1.330 and 2.1.325 by override | all five | `ask`, `reviewed`, `unattended` | launch flag | its `Stop` hooks; it runs `herd events --wait` for news |
| Codex (`codex`) | 0.154.0 | worker, reviewer, routine | `unattended` | first prompt | typed lines |
| Pi (`pi`) | 1.6.1 | worker, routine | `ask`, `reviewed`, `unattended` | launch flag | herd's extension |
| Cursor Agent (`cursor`) | 2026.09.02-c22c1a3 | worker, reviewer, routine | `unattended` | first prompt | typed lines |

In `profile.toml`, `[roles.<role>] allow` sets which harness may fill each role and up to which
permission mode. `unattended` is never a default. Codex and Pi need a model named in the profile.
A start you make on the board may pick any harness and mode the manifest offers for the role.
Every key of the manifests is in [harness.md](../reference/harness.md).

### Only tested versions

herd checks each harness's `--version`. For any version other than the tested one, herd won't
type: starts, nudges, wakes and replies are refused with `no_composer`, and a close shuts the pane
directly. A session that is already running keeps the version it started with, so a harness that
updates itself on disk stops only the next start. Install the tested version, or let herd run
later versions.

Claude Code updates itself every day or two. To keep working through its patch releases, put this
in `harness/claude.override.toml` in your profile and approve it on the board:

```toml
[probe]
newer = "patch"
```

herd then runs 2.1.353, say, on the screen checks of the tested 2.1.351, and tells you once per
version. Every screen still has to pass those checks: one they don't recognise, such as a new
dialog, is never typed into. A new minor version (2.2.0) still stops unless you write
`newer = "minor"`, and a new major version or an older one always does. Taking the line out
applies at once. The same works for every harness: use its `id` in the file name.

| `newer` | With 2.1.351 tested, herd also runs |
| --- | --- |
| absent | nothing else |
| `"patch"` | 2.1.352, 2.1.353 and later patches, not 2.2.0 |
| `"minor"` | 2.2.0, 2.9.4 and other 2.x releases after 2.1.351, not 3.0.0 |

The override can also switch to another version herd has screen patterns for: write
`tested = "=2.1.330"` (or `"=2.1.325"`) under `[probe]`. Any other version needs new patterns;
see [herd-composer](../../crates/herd-composer/README.md#adding-a-harness-version).

### Hooks and the Pi extension

For Claude Code, herd writes a small plugin and passes it to each session it starts with
`--plugin-dir`. Its hooks run `herd hook claude …` to print the primer and contract at start, to
tell herd when the agent is blocked on a permission prompt or a turn ends on a usage limit, and
to hand the agent herd's messages (below). Hooks never hold the agent up; failures go to
`~/.herd/log/hook.log`. herd adds nothing to your harness's own settings. Codex and Cursor have
no hooks from herd.

Pi loads herd's extension (`extensions/pi/herd.ts`). It asks herd about every tool call and
refuses the call when herd doesn't answer. It also reports dialogs, delivers news and herd's
messages, and restores the contract on a resume.

### Messages through hooks

herd's wakes, nudges and your replies reach Claude Code and Pi sessions through their hooks, not
by typing into their panes, so they never land in the middle of something you're typing there.

In a Claude Code session:

- When a turn ends and herd has a message for the session, the stop hook hands it over and the
  agent goes on with it as its next instruction. It does that once per stop: a stop that
  follows one the hook blocked always goes through.
- When the session rests, a small waiter herd's plugin starts at the end of each turn waits for
  herd's next message and wakes the session with it.

In a Pi session, herd's extension runs the waiter for as long as the session runs. When the
session rests and herd has a nudge or a reply for it, the extension gives it to Pi as a user
message, as if you had typed it. A message that comes while Pi works waits for the run to end.
Pi gets news through the extension already, so herd sends it no wakes.

The board says how each session gets messages, under its name: "messages by hook" or "messages
typed". herd still types, after the usual screen check, when no waiter is there: before a Claude
Code session's first turn ends, before a Pi session's extension has found herd, for a while after
herd restarts, and once a Claude Code session has rested for a day. A reply that starts with `/`
is always typed, since only the input box runs commands. Codex and Cursor sessions get their
messages typed. A session you've taken over gets nothing either way. The sequence, step by step,
is in [harness.md section 5](../reference/harness.md#hooks-instead-of-keystrokes).

## wt and artifacts inside a session

An agent makes its worktree with `wt new REPO BRANCH`, which prints the path, rather than
`git worktree add`. With `--warm` it starts from a clone of the parent checkout's `target/` and
`node_modules/`. Each worktree has its own port for a dev server: `wt port` prints it, and
`WT_PORT` is the name to export it under. See the [wt README](../../crates/wt/README.md).

An agent publishes a page with `artifacts new <category> <slug> --title "…"`, which prints a
folder and a URL. It writes `index.html` there, then runs `artifacts touch <category>/<slug>`.
herd serves the page at `http://localhost:4848/a/<category>/<slug>/` and lists it in the board's
Library and on the session's panel. Every pane gets `ARTIFACTS_CONFIG`, so agents and herd share
one store. See the [artifacts README](../../crates/artifacts/README.md).

`new`, `touch` and `add` print the artifact's version. When two sessions work on one artifact,
each passes the version it last saw to `touch` or `add` as `--if-match`; the second writer gets
exit 7 (`stale`) and looks again before it writes. When you comment on a page in the Library,
the session that made it gets your comments as one message, 30 seconds after your last one (or
5 minutes after the first, if you keep commenting), naming the page's folder.

---

Next: [Configure herd](configuring.md), for the profile, the policy, rules, away windows and plan
folders.
