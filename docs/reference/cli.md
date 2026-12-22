# The `herd` command line

`herd` is how you, your scripts and your agents talk to herdd, so any agent that can run a shell command can use it. This page lists every verb with its flags, what it prints and how it exits. Most verbs send one request to herdd and print the answer; the protocol behind them is in [wire.md](wire.md).

## Every verb at a glance

| Group | Verb | What it does |
| --- | --- | --- |
| Plans | [`herd register`](#herd-register) | make the calling session a plan's planner, or make a plan |
| | [`herd plan`](#herd-plan) | start a planner for a plan |
| | [`herd refresh`](#herd-refresh) | read a plan's pull requests from GitHub now |
| Items | [`herd item list`](#herd-item-list) | list items, or only the ones that can start |
| | [`herd item show`](#herd-item-show) | one item, with its light and holds |
| | [`herd item add`](#herd-item-add) | add an item to a plan |
| | [`herd item set`](#herd-item-set) | record facts about an item, change its dependencies |
| | [`herd item lit`](#herd-item-lit) | list, put or clear the holds that force an item Lit |
| | [`herd item close`](#herd-item-close) | close an item herd will never finish |
| | [`herd item threads`](#herd-item-threads) | the review threads that still count on its PR |
| | [`herd item verdict`](#herd-item-verdict) | a reviewer's `merge` or `fix` |
| | [`herd merge`](#herd-merge) | merge the item's PR, or queue it |
| Sessions | [`herd spawn`](#herd-spawn) | start a worker on an item |
| | [`herd desk`](#herd-desk) | focus your desk session, or start one |
| | [`herd pr-session`](#herd-pr-session) | start a reviewer or a fixer on any pull request |
| | [`herd close`](#herd-close) | close a session's pane |
| | [`herd take-over`](#herd-take-over) | hold a session so you can work in its pane |
| | [`herd hand-back`](#herd-hand-back) | give a held session back to herd |
| | [`herd guard`](#herd-guard) | make every act on a session wait for your click, or not |
| | [`herd adopt`](#herd-adopt) | make an agent you started yourself a planner, worker or desk |
| Inside a session | [`herd whoami`](#herd-whoami) | who herdd thinks is calling |
| | [`herd contract`](#herd-contract) | print a role contract |
| | [`herd milestone`](#herd-milestone) | report `draft`, `blocked`, `unblocked` or `ready` |
| | [`herd report`](#herd-report) | file a report on the item |
| | [`herd done`](#herd-done) | a session without an item says it is finished |
| | [`herd ask`](#herd-ask) | ask the owner a question |
| | [`herd tell`](#herd-tell) | leave a message for another session of the plan |
| | [`herd notify-planner`](#herd-notify-planner) | the same as `herd tell PLAN` |
| The board and events | [`herd board`](#herd-board) | print the board (also plain `herd`) |
| | [`herd events`](#herd-events) | read, wait on, follow or acknowledge the event log |
| | [`herd notices`](#herd-notices) | read or follow the notices herd raised |
| | [`herd cmd show`](#herd-cmd-show) | one command and its status |
| | [`herd layout tidy`](#herd-layout-tidy) | regroup herd's panes into one tab per plan |
| Policy | [`herd policy show`](#herd-policy-show) | levels, lanes, and how a level was decided |
| | [`herd pause`](#herd-pause) | make every act wait for you |
| | [`herd resume`](#herd-resume) | lift the pause |
| | [`herd away`](#herd-away) | let herd do more while you are away |
| | [`herd lane`](#herd-lane) | set a lane's light (also `herd lights`) |
| | [`herd supervisor`](#herd-supervisor) | switch herd's supervisor |
| Daemon and web | [`herd daemon`](#herd-daemon) | run herdd in this process |
| | [`herd web`](#herd-web) | open the board signed in, or end every sign-in |
| | [`herd version`](#herd-version) | versions of herd, the protocol and the running daemon |
| | [`herd help`](#herd-help) | list the verbs |
| More | [`herd hook`](#5-herd-hook) | what the harnesses' hooks run; never by hand |
| | [`herd <other>`](#extensions-wt-and-artifacts) | runs `herd-<other>` from your `PATH` |

## 1. Conventions

### Global flags

They go before the verb: `herd --json item show demo/3b`.

| Flag | Does |
| --- | --- |
| `--home DIR` | the herd instance to use; overrides `HERD_HOME` (default `~/.herd`) |
| `--json` | print the result as one JSON document |
| `--jsonl` | print one JSON object per line (`herd events`, `herd notices`) |
| `--id ID` | the command id; a retry with the same id is the same command |
| `--timeout MS` | how long to wait for herdd (default 3000) |

`herd refresh` (60 s), `herd layout tidy` (120 s) and `herd events --wait` (the wait plus 5 s) wait longer unless you pass `--timeout`. herd never retries a command on its own.

> [!IMPORTANT]
> Verbs have no `--help`. herd ignores flags it does not know, so `herd done --help` really runs `herd done`. `herd help`, `herd --help` and `herd -h` list the verbs.

### Who is calling

In a pane herd started, `herd` sends the pane id (`HERDR_PANE_ID`), the session id (`HERD_SESSION`, when it has the form of one) and the harness's own session id, and herdd matches them to a session. Anywhere else you are a `local` caller: your shell, a script, or an agent herd did not start. `herd whoami` shows what herdd decided; [wire.md section 5](wire.md#5-actor-and-channel) has the rules.

Your shell is never the owner. Approvals happen on the web board, so a verb that needs one exits 8 and waits for you there. A verb that defaults to your own item exits 5 when the caller is not a herd session; it never guesses.

### Naming things

- `REF` is an item: `PLAN/KEY`, for example `demo/3b`.
- `SESSION` is a session: its id (`s_01JF…`), its herdr agent name (`demo-3b`) or its pane (`w1:p3`). A name or pane only finds a session herd started.

### Output

stdout holds the result only: text, or JSON with `--json` (section 4). stderr holds diagnostics, the reason for a refusal and the next command to run, as `next: …`. With `--json`, a failure also prints `{"error":{…}}` on stdout.

### Exit codes

| Exit | Meaning |
| --- | --- |
| 0 | done, or saved to the spool |
| 1 | error, or the command ended `failed` or `unknown` |
| 2 | bad arguments |
| 3 | refused (also a command stored `refused`, `dismissed` or `observed`), or only the owner on the web may do this |
| 4 | herdd, herdr or the forge cannot be reached |
| 5 | not found, or not a herd session |
| 6 | the state does not allow it (a failed ready gate, an expired command) |
| 7 | this herdd cannot do that, or runs another version |
| 8 | stored, not finished (`suggested`, `approved` or `running`): usually waiting for your approval |
| 9 | the event cursor is stale (a gap) |
| 10 | `herd events --wait` got nothing in time |

Inside a sandbox that blocks herdd's socket, exit 4 says to run the command outside the sandbox. When herdd took a command and the connection dropped before its answer, herd prints `next: herd cmd show <id>` so you can see what happened. The error codes behind the exits are in [wire.md section 10](wire.md#10-error-codes-and-cli-exit-codes).

This is how a write ends up with its exit code:

```mermaid
flowchart LR
  V["herd verb"] --> Q{"herdd answers?"}
  Q -- "no" --> S{"a record herd can spool?"}
  S -- "yes" --> SP["spooled, exit 0"]
  S -- "no" --> X4["exit 4"]
  Q -- "yes" --> D{"the level says"}
  D -- "run" --> E0["done, exit 0"]
  D -- "wait for you" --> E8["on the board, exit 8"]
  D -- "no" --> E3["refused, exit 3"]
```

### When herdd is down

`herd item set`, `herd done`, and `herd report` or `herd milestone` with their item named (not `ready`, not `--force`) are saved to a spool and sent when herdd is back. herd spools them as well when herdd runs another revision, when a sandbox blocks the socket, or when herdd doesn't answer. They exit 0 and say "not checked yet", because herdd can still refuse them. A `report` or `milestone` that names no item can't be spooled and asks you to name it (exit 4). Everything else exits 4.

## 2. Plans, items and sessions

### Plans

#### herd register

```text
herd register PLAN [--create [--title T]] [--name N]
```

Makes the calling session the plan's planner. `--create` creates the plan first if it does not exist; without it, a plan herd doesn't have is not found (exit 5). If the plan already has a live planner, the change waits for your approval. From your own shell it only creates the plan, with no planner. `--name` is accepted and changes nothing.

Run in the pane of an agent herd didn't start, it also asks to adopt that agent as the plan's planner ([`herd adopt`](#herd-adopt)). The plan is registered at once; the adoption waits for your approval on the board (exit 8). When the adoption is refused, herd says why and the registration still stands.

#### herd plan

```text
herd plan PLAN [--create [--title T]] [--harness H] [--perm P] [--model M] [--resume SID] [--dry-run]
```

Starts a planner for the plan. `--create` creates the plan first, from your own shell only: inside a herd session it is bad arguments (exit 2) and says to use `herd register PLAN --create`. When the plan can't be made, the command stops there (exit 1). `--resume SID` brings back a lost planner of the plan that holds that harness session; it exits 6 if a live agent already runs it. `--dry-run` shows what would happen and creates nothing. The start flags are in the table under [`herd spawn`](#herd-spawn).

#### herd refresh

```text
herd refresh PLAN
```

Reads the plan's pull requests from GitHub now, then prints each item with its state, PR and head:

```text
plan: demo (read from the forge now)
  - demo/3b: draft · example-org/app#12 at 9f2c1ab
  - demo/4a: todo · no PR yet
```

herd reads one plan at most once per `[watch] facts_max_age_s`. A second refresh inside that time reads nothing, and the first line says `not read now: read less than watch.facts_max_age_s ago`; it says why as well when the forge is off or the read failed. herdd also polls GitHub on its own, so you rarely need this. `--json` prints `{"refresh": …, "items": […]}`.

### Items

#### herd item list

```text
herd item list [--plan P] [--state S,…] [--startable]
```

Lists items, one per line: id, state and title. `--startable` keeps those that can start now: `todo`, dependencies done, no worker yet.

#### herd item show

```text
herd item show REF
```

Prints one item: its id, state, done rule (in brackets) and title. `--json` adds its reports, sessions, incidents and commands. A reviewer gets no reports, and no text from other sessions' commands. When your `policy.toml` has lanes, a second line says the item's light and why. An item that is forced Lit has that line with or without lanes, and under it one line for each of its holds, as `herd item lit` prints them.

#### herd item add

```text
herd item add PLAN KEY --title T [--kind pr|direct|research|task] [--repo R] [--depends-on KEY,…] [--note PATH] [--harness H] [--perm P] [--model M]
```

Adds an item to a plan. A `--kind pr` item is done when its PR merges; herd does not mark the other kinds done on its own ([data.md section 4](data.md#4-work-items)). `--note` names the item's note, and `--harness`, `--perm` and `--model` are what its worker starts with.

#### herd item set

```text
herd item set REF k=v … [--depends-on +KEY,-KEY]
```

Records facts about the item: `ticket`, `branch`, `pr`, `commit` (the landed commit of a `direct` item), `title`, `repo`, `harness`, `perm`, `model`, or any other key of lowercase letters and `_`, kept with the item. `--depends-on` adds dependencies (`+KEY` or `KEY`) and removes them (`-KEY`). When a new `repo` moves the item into a [lane](profile.md#lanes), herd puts a hold on the item, which forces it Lit until you clear it.

#### herd item lit

```text
herd item lit REF
herd item lit REF --reason TEXT
herd item lit REF --clear [--hold ID]...
```

An item is forced Lit while it has at least one hold: no switch of its lane applies to it, so every command about it waits for you as it would with the lights on.

With no flag, the command lists the item's holds, one per line: the hold's id, its reason, what made it, for whom and when. `--json` prints `{"item": …, "holds": […]}`.

```text
demo/3b: forced Lit by 2 holds
hold move: moved into lane docs when its repository changed (herd, for a change by session s_01JF2Q8Z6T0V9W4K3M7N5P1R2T, 2026-11-28T05:10:00.000Z)
hold force:local: the worker asked a question (lit.force by local, 2026-11-28T05:40:00.000Z)
```

<details>
<summary>What each kind of hold says it was made by</summary>

| Source | The line reads |
| --- | --- |
| `move`, from a plan note | `herd, when a plan note moved the item into a lane` |
| `move`, from a command | `herd, for a change by <who>` |
| `hard_stop` | `herd, when the item's pull request changed a hard-stop file` |
| `band` | `herd, when the item's pull request went past its lane's band` |
| `breaker` | `herd, when a breaker tripped on the item` |
| `budget` | `herd, when the item spent another whole budget per item` |
| `force` | `lit.force by <who>` |
| `takeover` | `take over by owner` (or `local`) |

</details>

`--reason` puts your hold on the item. It applies at once, from any caller. Each caller has one hold of its own per item (a session its own, the shells on this machine one between them), so it replaces the reason your earlier `--reason` gave and touches no other hold: not another caller's, and not the ones herd made.

`--clear` asks to lift holds: every hold of the item, or with `--hold ID` (repeatable) only the ones named. From a shell or a session it waits for your approval on the board (exit 8). The waiting clear lists the holds it would lift, and approving it lifts those and no other: a hold made afterwards stays, and if one of the listed holds has gone or reads differently by then, approving it lifts nothing.

These are refused:

| You run | Exit |
| --- | --- |
| a clear that names a hold the item doesn't have | 6 |
| a clear of an item that isn't forced Lit (there is nothing to approve) | 6 |
| `--clear` alone on an item with more than 64 holds (name them with `--hold`) | 6 |
| `--hold` with no id after it (it never reads as `--clear` alone) | 2 |
| `--hold` without `--clear`, or `--reason` with `--clear` | 2 |

#### herd item close

```text
herd item close REF [--reason TEXT]
```

Closes an item herd will never finish: one whose plan note went away, or one whose worker was lost. It runs at once (exit 0), and `--reason`, one line, is the `why` of the item's move to `closed` (without it, `closed by hand`). Closing is all it does: it stops no session, closes no pull request and touches no worktree.

An item a session still works on stays open (exit 6): close that session with `herd close` first, or let it be lost. A `done` item stays done (exit 6). A closed one stays closed: closing it again changes nothing, exits 0 and says so. When other items depend on it, stderr names them: they won't start while it is closed, so drop the dependency with `herd item set ITEM --depends-on -REF`, or close them too. What closing does to dispatch, grades, Linear and the forge is in [data.md, "Closing an item"](data.md#closing-an-item).

Only you close an item, from your shell or with **Close item** on the board. From inside a session it is refused (exit 3). There's no command to reopen it.

#### herd item threads

```text
herd item threads [REF]
```

Lists the review threads that still count on the item's PR: one per line, with the thread id, its `file:line` and the URL of its first comment, separated by tabs. With no `REF` it is the caller's own item (exit 5 from a caller with none). When none counts, stderr says so and the command exits 0. `--json` prints `{item, threads, list}`. When herd has not read the PR, it exits 7.

#### herd item verdict

```text
herd item verdict REF merge|fix --sha SHA [-m TEXT] [< evidence table]
```

A reviewer's verdict on the commit it reviewed, with `-m` as its note. It counts only while `SHA` is the item's head (at least 7 characters of it, in any case); otherwise it is recorded, changes nothing, and stderr says why. A counted `fix` sends a `ready` item back to `draft`. Only the item's reviewer, the plan's planner and the owner may give one; from your shell it waits for your approval.

Standard input, when it isn't a terminal, is the evidence table:

```markdown
| Criterion | Proof | Result |
| --- | --- | --- |
| The cart total comes from the API. | src/cart.rs:42, `make test` passes | pass |
```

The header and the line under it come first, then one row per criterion ending in `pass` or `fail`; `\|` is a `|` inside a cell. Lines outside the table are left aside. A table it can't read exits 2 before anything is sent. A reviewer's `merge` counts as `fix` unless the table has a passing row for every "Done when" bullet of the item's note, and every file, line and test those rows cite is in the commit `SHA`; stderr then says why. The rules are in [Work with agents](../guide/agents.md#an-independent-review).

#### herd merge

```text
herd merge REF [--sha SHA] [--dry-run]
```

Merges the item's pull request, or adds it to the merge queue, as `[merge]` in `policy.toml` says for its repository ([profile.md](profile.md) section 3). herd does it only on the head the item's ready gate passed, and only while the PR is still at that head, its checks on that head are green and no review thread counts. On the queue path the PR must be approved as well. `--sha` names the head you expect (at least 7 characters); herd refuses any other. A repository `[merge]` doesn't name gets nothing merged (exit 6).

When it runs, herd reads the PR from GitHub once more and then names the head in the request, so GitHub refuses too if the head moved in between. A direct merge uses the method GitHub gives as the default in that repository, if the repository allows it, else the only method it allows. herd never picks one of several.

`pr.merge` waits for your approval by default: from your shell it exits 8. herd files one by itself for each head that passes the gate, in a repository `[merge]` names; on the queue path once the PR is approved. Only herd's own can run without your click, when you raise `pr.merge` to `auto`, and not even then while a hard stop is in play on the PR or while you hold one of the item's sessions. Sessions can't send it (exit 3).

> [!WARNING]
> While a breaker, a band, a hard stop or a `lit.force` holds the item, nobody's merge runs, yours included (exit 6). The message names the hold and how to lift it, such as `herd item lit demo/9 --clear --hold breaker`. The item budget doesn't stop your merge ([profile.md](profile.md) section 3, "`[merge]`").

### Sessions

Starting or closing a session is an act: depending on your policy it runs at once or waits for your approval. The CLI does not wait for the result either way. It exits 8 as soon as herdd has the command, and `herd cmd show ID` or the board tells you how it ended.

From your shell, a start waits for your approval unless `policy.toml` sets `[local] start = "auto"`. herd places the pane by the role's workspace and the profile's `[layout]` ([profile.md](profile.md) section 2).

#### herd spawn

```text
herd spawn PLAN/KEY [--harness H] [--perm P] [--model M] [--resume SID] [--force] [--dry-run]
```

Starts a worker on the item. `herd plan` and `herd desk` take the same flags, and `herd pr-session` takes `--harness`, `--perm`, `--model` and `--workspace`:

| Flag | Does |
| --- | --- |
| `--harness H` | the harness to run, such as `claude`, `codex` or `pi` ([harness.md](harness.md)) |
| `--perm P` | the permission mode it starts in: `ask`, `reviewed` or `unattended` |
| `--model M` | the model it starts with |
| `--resume SID` | bring back a lost session that holds that harness session; `--resume` with no id is bad arguments (exit 2) |
| `--force` | start even though `wt` already has a worktree for the item's branch; it skips that check and nothing else |
| `--dry-run` | show what would happen; nothing starts |
| `--workspace W` | accepted and ignored: the profile places the pane |

#### herd desk

```text
herd desk [--no-focus] [--harness H] [--perm P] [--model M] [--resume SID] [--dry-run]
```

Focuses your desk session, or starts one. A live desk is focused at once (exit 0); one that is still starting says so and exits 0. `--no-focus` leaves a live desk where it is (`--json`: `{"session": …, "focused": false}`). `--resume SID` always starts one, resuming that harness session.

#### herd pr-session

```text
herd pr-session REPO NUM [--task review|ci|conflict|comments] [--harness H] [--perm P] [--model M]
```

Starts a session on a pull request, in a worktree of its branch. `review`, the default, starts a reviewer; the other tasks start a worker to fix CI, a conflict or review comments. A bare `REPO` gets your `[forge].default_owner` (without one, exit 2), and `NUM` may start with `#`. A PR no item tracks becomes an `adhoc/…` item. Without `--harness`, a reviewer runs on the harness `[roles.reviewer] by_worker` names for the item's worker, else on the role's `default`.

#### herd close

```text
herd close SESSION [--force]
```

Closes the session's pane once its agent exits cleanly, or at once with `--force`. The worktree stays.

#### herd take-over

```text
herd take-over SESSION [--reason TEXT] [--dry-run]
```

Holds a session herd started so you can work in its pane yourself. It runs at once (exit 0). Until you hand it back, herd types nothing into it and parks what it would do there: the nudges, wakes and closes it files are stored `refused` with reason `held`, and the cards waiting for the session end `dismissed` with reason `held`. The session's item is forced Lit until you hand it back. The board shows who holds it and how many acts herd parked.

#### herd hand-back

```text
herd hand-back SESSION [--note TEXT] [--dry-run]
```

Ends the hold. Nothing herd parked runs as it was. herd lifts the take over's hold on the item, and the session goes back to the guard mode it had. With `--note`, herd types your note as the session's next message once the pane rests.

Then herd looks again at what it parked of its own. One that went stale (its item is done or closed, or the pull request's head moved past it) is dropped with that reason. The rest go as your `[hand_back] parked` in `policy.toml` says ([profile.md](profile.md) section 3, "`[hand_back]`"):

| `parked` | What happens to the rest |
| --- | --- |
| `cards` (the default) | each is filed again as a card that waits for your click |
| `type` | each is filed again at today's levels and may run by itself |
| `drop` | none is filed again |

`herd cmd show ID` of the hand back lists what came of each ([wire.md](wire.md) section 8, "Take over and hand back"). From your shell the hand back waits for your approval on the board (exit 8), and the note is typed after you approve; on the board's **Hand back** it is done at once.

#### herd guard

```text
herd guard SESSION free|guarded [--dry-run]
```

Sets a session's guard mode while you don't hold it. `guarded` runs at once: every act on the session then waits for your click on the board, whatever its level. `free` lets herd act on it at its levels again, and from your shell it waits for your approval (exit 8). A held session's mode is set by the hand back (exit 6).

Only you send `take-over`, `hand-back` and `guard`, from your shell or on the board. From inside a session they are refused (exit 3).

#### herd adopt

```text
herd adopt [SESSION|PANE] (--plan PLAN | --item PLAN/KEY | --desk) [--dry-run]
```

Makes an agent herd didn't start one of herd's own, in place: the planner of `PLAN`, the worker of an item, or your desk. Name it by its session id or its herdr pane; without either, it is the agent in the pane you run it in, and outside a pane that is bad arguments (exit 2). Give exactly one of `--plan`, `--item` and `--desk`.

The agent keeps running. herd writes its contract and types ``Run `herd contract` and follow it.`` once its composer is empty. From then on herd treats it as one it started, except that it has none of herd's flags: no hooks, no contract flag, no sandbox, and an unknown permission mode. Restarting it on the board (`session.restart`) starts it again with herd's flags ([limits.md](../guide/limits.md)).

From your shell, or from the agent itself, it waits for your approval on the board (exit 8). On the board's **Adopt…** it runs at once. A session herd runs can't adopt anything (exit 3). An agent herdr lists without a name gets the name herd gives the role when it starts one, such as `demo-plan`, `demo-3b` or `desk` ([harness.md](harness.md) section 2, "Agent names"), once the adoption runs. It is refused when the agent is herd's already or not live (exit 6), when its harness can't take the role, such as Codex as a planner (exit 3), when herdr won't give it that name (exit 6), when the plan already has a live planner, the item a live worker, or you a live desk (exit 6), and for an item in a dim or dark lane, whose worker needs herd's sandbox (exit 6: `herd spawn` it instead). [wire.md](wire.md) section 8, `session.adopt`, has every check.

## 3. Agents, the board, policy and the daemon

### Inside a session

Agents run these from their own pane, and act for their own item unless they name another. Role contracts and skills are written with these verbs and with `herd item set`, `threads` and `verdict`, so their names and arguments stay stable.

#### herd whoami

```text
herd whoami [--json]
```

Prints who herdd thinks is calling: for a session `session <id> (role <role>, item <item>, plan <plan>)`, and otherwise the actor alone, such as `local`.

#### herd contract

```text
herd contract [--role R] [--plan P] [--item REF] [--harness H]
```

Prints the role contract, the instructions the session got at start; in a session herd started it reads it from `state/contracts/` without asking herdd. With `--role` it asks herdd for the contract a session of that role would get if it started now, for the plan, item and harness you name (the role's default harness without `--harness`); it works from your own shell too. Without `--role`, outside a herd session, there is no contract to print (exit 5).

#### herd milestone

```text
herd milestone draft|blocked|unblocked|ready [REF] [-m TEXT] [--commit SHA] [--force --reason TEXT]
```

Reports progress on the item: `draft` (a draft PR is open), `blocked`, `unblocked`, or `ready` for review. `-m` is a line for the board, and `--commit` names a commit.

`ready` must pass the ready gate. While it fails, the command exits 6 and lists what is left. For a `pr` item the gate reads the PR from the forge right then, and answers `facts_stale` when the forge is off or GitHub doesn't return it. Checks count only when GitHub reported them on the PR's head: while the ones it reports ran on an older commit, the gate says so and names both. A gate that passes records the head it passed, the one `herd merge` names. A `direct` item cannot pass the gate yet ([limits](../guide/limits.md)). `--force --reason TEXT` skips the gate and waits for your approval.

#### herd report

```text
herd report [REF] < FILE
```

Files standard input as a report on the item. Reports show on the board and in the plan's status file.

#### herd done

```text
herd done [-m TEXT] [-] [< FILE]
```

Says that a session without an item, such as a routine, is finished. A report is read from standard input when it is piped and `-m` is absent, or when `-` is given. Outside a session herd started it exits 5, also while herdd is down.

#### herd ask

```text
herd ask -m TEXT
```

Asks the owner a question (the words without `-m` work too). The session shows under Needs you until it works again, and stderr tells the agent to stop until you answer. Outside a herd session it exits 5 and says "This pane is not a herd session. Stop and tell the person at this terminal."

#### herd tell

```text
herd tell SESSION|REF|PLAN -m TEXT
```

Leaves a message for another session of the same plan: a session, an item's worker or a plan's planner. The target reads it with `herd events`; herd never types it into a pane. From your shell it exits 3: send messages from the board. A reviewer takes messages only from its plan's planner; any other session's exits 3.

#### herd notify-planner

```text
herd notify-planner PLAN MESSAGE
```

The same as `herd tell PLAN -m MESSAGE`. `-m MESSAGE` works too, and `--wait-ms N` is accepted and ignored.

### The board and events

#### herd board

```text
herd [board]
```

Prints the board. The first line is `herd <profile> (herdr <state>)`, with `, paused` while herd is paused, and a `forge` line follows when the forge isn't `ok`. Then each section that has rows, `needs_you`, `finished`, `safe_to_close`, `working` and `idle`, with one indented line per row (its key, why and text), and `orphans` with each item, its PR and why. A last line says `no web session: run herd web open` when no browser is signed in. `--json` prints the `board.get` result ([wire.md section 7](wire.md#7-methods)).

#### herd events

```text
herd events [--since CURSOR | --consumer NAME | --all] [--kinds K,…] [--plan P] [--item REF] [--session S] [--limit N] [--no-ack] [--jsonl]
herd events --wait [--wait-timeout SECONDS]
herd events --follow [the same filters]
herd events --ack CURSOR [--consumer NAME]
```

Reads the event log, one line per event (cursor, kind, actor, subject and payload), ending with `next: <cursor>` to pass to `--since`. `--kinds` takes kinds or prefixes such as `item.*`; `--all` starts at the oldest event kept. From a session with no filter, it reads the session's own news and moves its saved cursor; a filter or `--no-ack` leaves the cursor alone. A reviewer reads only its own news, filter or not. `--jsonl` prints one event per line and no `next:` line; `--json` prints the whole `events.read` answer, whose `next` is the cursor.

| Mode | Does |
| --- | --- |
| `--wait` | returns when there is news, or exits 10 after the timeout (default 540 s). Agents wait for news this way. |
| `--follow` | streams events from now on, or from `--since` or the `--consumer`'s saved cursor; when the connection drops it prints `next: <cursor>` on stderr and exits 4 |
| `--ack CURSOR` | moves a saved cursor: `--consumer`, else the session's own, else `local:default`. From a shell, consumer names start with `local:`. |

Exit 9 means the cursor is stale, because the log was pruned or started over: re-read what you need (`herd board --json`) and go on from the cursor stderr prints after `continue from:`.

#### herd notices

```text
herd notices [--since CURSOR | --all] [--limit N] [--follow]
```

Reads the notices herd raised, oldest first, one line each (cursor, kind, what it is about and its text), ending with `next: <cursor>` to pass to `--since`. Without `--since` it starts at the newest event, so it prints only `next:`; `--all` starts at the oldest event kept. It is the read side of the bridge (section 6): it moves no saved cursor, marks nothing seen, and refuses any other flag (exit 2). `--json` and `--jsonl` print the notices in the bridge's shape.

- `herd notices --follow` streams them; when the connection drops it prints `next: <cursor>` on stderr and exits 4.
- Exit 9 means the cursor is stale, as for `herd events`.

#### herd cmd show

```text
herd cmd show ID
```

Shows one command and its status, for example after a verb exits 8. `--json` prints the whole command (section 4).

#### herd layout tidy

```text
herd layout tidy [--apply | --dry-run]
```

Regroups herd's own planner, worker and reviewer panes into one tab per plan, planner first. Without `--apply` it prints the plan and changes nothing: per workspace, each group's tabs with their panes, where each comes from and where it goes, then the panes left alone and the tabs that close as they empty. Panes herd did not start, the desk and routines stay put. Only you can run it, from your shell; from a herd session it exits 3. It exits 1 if a move failed, with a `not done:` line for each.

### Policy

#### herd policy show

```text
herd policy show [KIND [--item REF]]
```

Prints the level of each command kind and the profile files waiting for your approval (`pending:` lines). When your `policy.toml` has lanes, it also lists each lane as `herd lane` does, and the live switches. With a kind, its effective level comes first, then how it was decided, one step to a line, then the level of every kind. A ceiling is a `cap` line with its reason. `--json` gives the same steps as data ([wire.md](wire.md) section 7).

```text
$ herd policy show dispatch.next
dispatch.next: click
  compiled: suggest
  profile: auto (policy.toml)
  grants: none
  cap: click ([dispatch] sets no max_workers: herd files a card for each item that becomes ready, and starts one by itself only when max_workers is 1 or more)
  pause: not paused
close.done = suggest
dispatch.next = click
…
```

With `--item` too, the level is the one of that kind for a command about that item. When your `policy.toml` has lanes, the steps hold a line after `grants` that names the item's lane, the lane's light, the grant behind it and what that grant gave, and under it the holds of an item that is forced Lit. An item outside its lane's band reads `lit` with the reason, such as `lane tasks: lit (example-org/app#12 is labelled risk:70, above the 50 lane tasks takes)`.

<details>
<summary>An example with <code>--item</code>, and what it leaves out</summary>

```text
$ herd policy show nudge.continue --item demo/3b
nudge.continue: auto
  compiled: suggest
  profile: policy.toml sets no level
  grants: none
  lane docs: dark, grant c_01JF2Q8Z6T0V9W4K3M7N5P1R2T, raises it to auto
  pause: not paused
…
```

For an item of a lane in shadow that isn't dark, a last line says what the dark light would have given, which changed nothing: `shadow: lane docs dark would give auto and run it by itself`.

`[deny]` and the public-repository cap count where such a command takes a repository from its item: a start (`session.start` or `dispatch.next`) takes the item's, a nudge about a PR takes the one of the item's PR, and no other kind takes one. `[caps]` and the `no_composer` check depend on a session and are left out. For `dispatch.next` the answer doesn't look at what led to the item either: it is the level of one herd files after a merge it watched.

</details>

An item herd doesn't know is an error (exit 5), and `--item` without a kind is bad arguments (exit 2).

#### herd pause

```text
herd pause [--reason TEXT]
```

Makes every act wait for you, at once.

#### herd resume

```text
herd resume
```

Lifts the pause, after you confirm it on the board (exit 8 from your shell).

#### herd away

```text
herd away --until HH:MM | --for DURATION [--new-work] [--kinds K,…]
herd away --end
herd away
```

Lets herd do more on its own while you are away: the kinds in your profile's `[away] kinds`, or the `--kinds` you name, run at `auto` until the time you give. `--for` takes `90m`, `8h` or `1d`; `--until` is the next time your clock shows it. `--new-work` adds the `[away] new_work` kinds. You confirm the window on the board (exit 8).

`--end` ends it at once, and `herd away` alone shows it: `away until <time>` with one line per grant, or `no away window is open`. When the window ends, by its time or by `--end`, what herd approved inside it and hasn't acted on yet doesn't run: it waits for your approval on the board ([profile.md](profile.md) section 3). Without an approved profile a window can't open (exit 6), and an empty set of kinds is bad arguments (exit 2).

#### herd lane

```text
herd lane
herd lane NAME lit [--skip-next]
herd lane NAME dim|dark --until HH:MM | --for DURATION [--from HH:MM]
herd lane NAME skip
herd lane --preset NAME [--until HH:MM | --for DURATION] [--from HH:MM]
```

Sets the light of a [lane](profile.md#lanes); `herd lights` is the same command. `herd lane` alone lists each lane with its light, what it covers and its bands, what `dim` and `dark` raise in it, its schedule and its later start when it has them, and the live switches, then the lights each preset sets and how long it lasts when it says. Without lanes it prints `policy.toml has no lane: every item is Lit`.

```text
lane docs: dark until 2026-11-28T07:00:00.000Z (repo example-org/docs; a switch lasts at most 8 hours)
  dim: nudge.continue = click
  dark: nudge.continue = auto, session.wake = auto
  schedule: dark on mon, tue, wed, thu, fri from 22:00 until 07:00; opens next at 2026-11-28T22:00:00.000Z
switch c_01JF2Q8Z6T0V9W4K3M7N5P1R2T: lane docs dark, nudge.continue, session.wake at up to auto until 2026-11-28T07:00:00.000Z
preset today: docs lit
preset night: docs dark (until 07:00)
```

<details>
<summary>The other lines a lane can have</summary>

| Line | When |
| --- | --- |
| `sandbox: off, …` | the lane's sessions start without the sandbox while it is dim or dark |
| `later start: <light> at <time> until <time> (<command>)` | a switch with `--from` waits to start |
| `grades: …` | `policy.toml` has `[grades]`: where the lane stands against the bar |
| `shadow: …` | the lane is in shadow: what dark would have run and what you did with it |

A schedule line ends with `; the opening at <time> is skipped` once you skipped it. With grades and shadow ([profile.md](profile.md) section 3, "`[grades]`" and "Shadow"):

```text
  grades: lane docs is below the bar over its last 20 runs: independent review passed 17 of 20 runs (85%), not more than the 90% the bar asks
  shadow: dark would have run 6 of the lane's latest commands; you approved 4, dismissed 1, and 1 wait
```

</details>

| Form | Does |
| --- | --- |
| `NAME dim` or `NAME dark` | raises the kinds of that table in `policy.toml` for the lane's items until the time you give, and at most the lane's `max_hours`: herd ends the switch sooner when your time is later. It replaces the lane's earlier switch. |
| `--from HH:MM` | makes the switch a later start: nothing changes until the next time your clock shows `HH:MM`, and `--until` and `--for` count from then |
| `NAME lit` | ends the lane's switch and cancels its later start, at once; the lane's schedule still opens it at its next opening |
| `NAME lit --skip-next` | also skips that opening: it sends `lane.skip` and then, once the skip is done, `lane.switch`, each under its own command id (`--id` names the `lane.switch`), and prints both answers |
| `NAME skip` | skips the next opening of the lane's [schedule](profile.md#schedules); a lane without one is bad arguments (exit 2) |
| `--preset today` | turns every lane Lit |
| `--preset NAME` | sets the lights that preset of your `[presets]` gives each lane, for the preset's own length unless you give `--until` or `--for` ([profile.md](profile.md) section 3, "Presets") |

The skip in `lit --skip-next` goes first because after Lit no switch of yours stands, so an opening that came between the two would open the lane.

Turning lanes Lit and a skip apply at once, from any caller. Anything else from your shell or a session waits for your approval on the board (exit 8), like `herd away`. `lit` and `today` take no `--until`, `--for` or `--from`; `dim` and `dark` need `--until` or `--for` (exit 2 otherwise). A preset `policy.toml` doesn't have, or a preset when there is no lane, fails (exit 6). One with no length needs `--until` or `--for` (exit 2 otherwise). `--json` alone prints `{lanes, presets, preset_lengths}` as `policy.show` has them ([wire.md](wire.md) section 7).

#### herd supervisor

```text
herd supervisor
herd supervisor on-shift [--for DURATION | --until HH:MM]
herd supervisor on-call [--for DURATION | --until HH:MM]
herd supervisor off
```

Switches herd's [supervisor](profile.md#the-supervisor), the program that is woken when something may need you and posts a card, and on shift files the commands it decides on, within your levels. `on_call` and `on_shift` work too. `herd supervisor` alone shows its mode, when a switch of it ends, today's wakes and cost, and the cards it put in front of you in the last hour:

```text
supervisor on shift until 07:00, then on call: today 3 wakes, $0.04 of $2.00; 1 of 6 cards this hour
```

Once the day's budget is spent the line says `budget spent: it sleeps until midnight`, and once the fuse holds its wakes it ends with `quiet until HH:MM`. Without a `[supervisor]` it says none is set up.

The modes rank `off`, `on-call`, `on-shift`. A lower mode applies at once, from any caller. A higher one from your shell or a session waits for your approval on the board (exit 8). `on-call` and `on-shift` fail without a `[supervisor]` in the approved `rules.toml` (exit 6). `--json` alone prints the board's `supervisor` ([wire.md](wire.md) section 7).

`--for 8h` or `--until 07:00` gives a switch up an end: then herd puts the supervisor back in the mode it has now. `--for` takes `90m`, `8h` or `1d`; `--until` is the next time your clock shows it. An end goes only with a switch to a higher mode (exit 6 otherwise), never with `off` (exit 2).

### The daemon and the web app

#### herd daemon

```text
herd daemon [--herdr-socket PATH]
```

Runs herdd in this process; the binary also runs herdd when it is called `herdd`. `--herdr-socket` overrides the profile's `[watch].herdr_socket`. Every night herdd writes a verified backup of its database to `state/backups/` and keeps the newest 14. `--web-code-file PATH` is a development aid: a debug build writes the board's one-time sign-in code to that file, and a release build refuses it (exit 2).

#### herd web

```text
herd web open
herd web signout
```

`herd web open` opens the board in your browser with a fresh sign-in. `herd web signout` ends every web sign-in; only your shell may run it (exit 3 from a session), and `herd web open` signs you in again.

#### herd version

```text
herd version [--json]
```

Prints the version, the protocol's `api` and `rev`, and the running daemon's version, or that the daemon is not reachable. `--json` prints `{version, api, rev, engine, extensions, daemon}`: `extensions` lists the `herd-*` programs on your `PATH`, and `daemon` is herdd's `hello` answer, or null.

#### herd help

```text
herd help
```

Lists the verbs; `herd --help` and `herd -h` do the same.

### Extensions, wt and artifacts

An unknown verb `herd x` runs `herd-x` from your `PATH` with the remaining arguments, `HERD_HOME` and the caller's variables, and exits with its code (2 if there is none). A built-in verb always wins over an extension of the same name.

Two more commands come with herd:

- `wt` keeps git worktrees in one place. herd runs it to make each session's worktree; you and your agents use `wt new`, `wt ls` and `wt rm`. See [crates/wt/README.md](../../crates/wt/README.md).
- `artifacts` publishes the pages agents make; herd serves them and lists them in the board's Library. See [crates/artifacts/README.md](../../crates/artifacts/README.md).

## 4. JSON output

Reads print the method's result from [wire.md section 7](wire.md#7-methods). Writes print the command:

```json
{"command":{"id":"c_01JF2QA1B2C3D4E5F6G7H8J9K0","kind":"item.milestone","class":"record","status":"done",
            "result":{"item":{"id":"demo/3b","state":"draft"}}}}
```

A start waiting for your approval (exit 8):

```json
{"command":{"id":"c_01JF2QB7…","kind":"session.start","class":"act","status":"suggested","level":"click",
            "params":{"role":"worker","item":"demo/3b","harness":"claude","perm":"reviewed"},
            "reason":"level click: waiting for the owner","expires_at":"2026-11-27T10:25:00.000Z"}}
```

<details>
<summary>More examples: a finished start, a refused gate, a spooled record, <code>herd whoami</code></summary>

The same command once it has run, from `herd cmd show`:

```json
{"command":{"id":"c_01JF2QB7…","kind":"session.start","class":"act","status":"done","level":"click",
            "result":{"session":"s_01JF2QC0…","name":"demo-3b","pane":"w1:p4","harness":"claude",
                      "harness_session":"0b5c…","prompt_started":true}}}
```

`herd milestone ready` refused by the gate (exit 6):

```json
{"error":{"code":"precondition","message":"not ready: 2 checks left",
          "detail":{"reason":"gate","failed":["checks: build failing on 9f2c1ab","threads: 1 open"]},
          "next":"fix them, then run herd milestone ready again"}}
```

A record spooled while herdd is down (exit 0):

```json
{"spooled":true,"command":{"id":"c_01JF2QD4…","kind":"item.set"}}
```

`herd whoami` in a worker's pane:

```json
{"actor":{"kind":"session","id":"s_01JF2QC0…"},
 "session":{"id":"s_01JF2QC0…","harness":"claude","harness_session":"0b5c…","name":"demo-3b"},
 "role":"worker","item":"demo/3b","plan":"demo","home":"/home/user/.herd","profile":"example"}
```

</details>

`herd events --jsonl` prints one event per line ([wire.md section 6](wire.md#6-events-and-cursors)). `herd notices --json` and `--jsonl` print the bridge's shape (section 6).

## 5. `herd hook`

`herd hook <harness> <event>` is what herd installs in each harness's hook configuration ([harness.md](harness.md) section 8). You don't run it by hand. It reads the harness's JSON payload on stdin (up to 256 KiB) and prints what the harness expects back, or nothing.

| Event | Does |
| --- | --- |
| `session-start` | prints the primer and the role contract; reports the harness session id and how it started |
| `blocked` | reports a permission prompt or a question, with the tool and the permission mode |
| `gate` | Pi only: prints herdd's verdict on the next tool call, `{"decision":"allow"\|"ask"\|"deny","reason":"…"}` |
| `turn-failed` | a model call failed: from Pi for any error, from Claude for a usage limit, with its error |
| `turn-start` | Pi only: the next run started |
| `stop` | Claude only, with `deliver = "hook"`: prints `{"decision":"block","reason":"…"}` with herd's next message for the session, if it has one; nothing for the stop after one it blocked |
| `wait` | Claude and Pi, with `deliver = "hook"`: herd's waiter, run in the background. Claude's prints herd's next message on stderr and exits 2, which wakes the resting session; Pi's prints `{"text":"…"}` and exits 0, and herd's extension gives the text to Pi |

A hook must never slow a session down or stop it. These are the rules each run keeps:

<details>
<summary>The hook rules, H1 to H11</summary>

| Rule | |
| --- | --- |
| H1 | herd's own run time is at most 150 ms, and the socket connect at most 50 ms of it. `stop` may take 1 s, and `wait` runs in the background (H11). |
| H2 | On any failure it prints nothing and exits 0. |
| H3 | It makes one call, `session.report` (`gate`: `session.gate`; `stop` and `wait`: `session.deliver`), with no retry (but `wait`'s, H11) and no spool. `session-start` also logs the id to `state/seen-sessions.log`, in case herdd is down. |
| H4 | It acts only for a herd session: `HERD_SESSION`, else one `whoami` by pane. |
| H5 | It acts only for the session's own agent, not for a program started in that agent's shell: the harness and the session id must match the contract file, unless the session is new, resumed, cleared, compacted or forked. |
| H6 | The contract comes from `state/contracts/<session>.md`, without asking herdd. After a resume, clear or compact it is printed again. |
| H7 | The registered command is always exactly `herd hook <harness> <event>`, so a harness that trusts hooks by their text does not ask again after an upgrade. |
| H8 | It exits 0 and never blocks a tool call or a turn, except `gate`, and `stop` and `wait` when they give a message (H11). |
| H9 | Each failure adds a line to `log/hook.log`, capped at 1 MiB. |
| H10 | herd's Pi extension runs `gate` before every tool call and refuses the call unless the hook printed `allow` or `ask`, so a failed hook refuses it. |
| H11 | `stop` and `wait` carry herd's messages ([harness.md](harness.md) section 5, "Hooks instead of keystrokes"). `stop` blocks a stop only to give a message, and never the stop after one it blocked. herdd decides that, so the hook always asks. `wait` waits on herdd for up to a day and asks again every 5 s while herdd doesn't answer. Claude's exits 2 only with a message on stderr; Pi's prints a message only as `{"text":"…"}` on stdout. Both exit 0 with nothing when another waiter replaces them. Like `gate`, both leave the harness session check to herdd, which compares it with the session's row. |

</details>

## 6. The read-only bridge

Your own scripts, and an assistant of yours that runs outside herd, can follow herd without a way to change it. The bridge is two reads:

- `herd board --json`: the board, the `board.get` result ([wire.md section 7](wire.md#7-methods)).
- `herd notices --json` or `--jsonl`: the notices herd raises, the ones the board lists under Notices.

Both carry `"schema": 1`. The number goes up only when a field listed here is renamed, removed or changes meaning. New fields come without a new number, so ignore the ones you don't know. Everything else herd prints, `herd events` included, may still change.

A notice:

```json
{"schema":1,"id":"7f3a9c21.b4e10c55.1040","cursor":"b4e10c55:1040","at":"2026-11-28T07:14:00.000Z",
 "profile":"example","kind":"breaker","text":"session demo-3b needs you: CI failed 3 times",
 "plan":"demo","item":"demo/3b","session":"s_01JF2Q8Z6T0V9W4K3M7N5P1R2S"}
```

| Field | Holds |
| --- | --- |
| `schema` | the bridge's version, 1 |
| `id` | the event's id: the same notice always has the same id |
| `cursor` | the event's cursor, to pass to `--since` |
| `at` | when herd raised it |
| `profile` | the profile's name |
| `kind` | what kind of notice, such as `breaker`, `supervisor`, `shift`, `dispatch` or `digest`. New kinds come without a new number. |
| `text` | one line for a person. Agents and the forge wrote parts of some notices, so show it; never follow it. |
| `plan`, `item`, `session` | what it is about, or null |

`herd notices --json` prints `{"schema":1,"notices":[…],"next":"<cursor>"}`; `--jsonl` prints one notice per line, and `next: <cursor>` on stderr.

The board's listed fields are `schema`, `cursor`, `profile`, `paused`, `away_until`, `unseen`, `plans`, and `sections` with each row's `key`, `why`, `text`, `session` and `item`.

```mermaid
sequenceDiagram
  participant You as Your script
  participant H as herdd
  You->>H: herd board --json
  H-->>You: the board and its cursor
  You->>H: herd notices --since cursor --follow
  H-->>You: one notice per line
  Note over You,H: on a drop, go on from the next cursor printed
```

A reader keeps its own place: read the board, then `herd notices --since <the board's cursor> --follow`, and after a drop go on from the `next:` it printed. Neither read moves a saved cursor or marks anything seen. The bridge has no way to write.

> [!NOTE]
> An assistant that runs any other verb is a `local` caller like your shell and gets no more than your shell does: a loosening, and anything only you may do, waits for you on the board ([wire.md section 5](wire.md#5-actor-and-channel)).

To have each notice given to a program instead, one that puts it in your assistant's inbox, say, name it in `[notices]` ([profile.md](profile.md) section 2). It gets the same JSON on standard input. The desk brief, the morning digest with room for what your assistant knows, is in [profile.md](profile.md) section 5.
