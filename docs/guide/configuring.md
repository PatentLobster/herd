# Configure herd

Your settings live in one folder, the profile. This guide sets it up, shows how a change gets approved, then takes one task at a time: each says what to write and what herd does with it. Every key and its default is in the [profile reference](../reference/profile.md).

**On this page**

- Start: [set up your profile](#set-up-your-profile), [approve a change](#approve-a-change)
- Give herd room: [fix CI on its own](#let-herd-fix-ci-on-its-own), [start sessions from your shell](#start-sessions-from-your-shell-without-a-click), [step away for an afternoon](#step-away-for-an-afternoon), [run a lane dark overnight](#run-a-lane-dark-overnight), [start the next item](#let-herd-start-the-next-item), [review every ready pull request](#start-a-reviewer-on-every-ready-pull-request), [merge](#let-herd-merge), [clean up](#clean-up-finished-sessions-and-worktrees), [set a daily budget](#set-a-daily-budget), [after you hand a session back](#choose-what-happens-after-you-hand-a-session-back)
- Rules and helpers: [add rules](#add-rules), [turn on the judge](#turn-on-the-judge), [turn on the supervisor](#turn-on-the-supervisor)
- Where work comes from: [plan notes](#plan-sources-and-plan-notes), [Linear](#take-work-from-linear), [GitHub issues](#hand-an-issue-to-herd)
- Stay in touch: [a daily digest](#get-a-daily-digest), [notices on your phone](#get-notices-on-your-phone), [your assistant](#connect-your-assistant)
- [Change what agents are told](#change-what-agents-are-told)

## Set up your profile

Copy the example profile into herd's home (`~/.herd`, or `$HERD_HOME` if you set it):

```bash
mkdir -p ~/.herd
cp -R profiles/example ~/.herd/profile
```

You get three files and a folder:

| File | What it holds |
| --- | --- |
| `profile.toml` | paths, GitHub, tickets, branches, roles, herdr, the board, notices, Linear and issues |
| `policy.toml` | what herd may do without asking you |
| `rules.toml` | schedules, event rules, the judge and the supervisor |
| `templates/` | the text herd gives agents |

Open `profile.toml` and replace the placeholders (`example-org`, `example-user`, `/home/user`, `ACME-[0-9]+`). At least set:

- `name`
- `[paths]`: `repos_root`, `worktrees_root`, and `write_roots` if herd should write into your notes
- `[[plans]]`: your plans folder, or delete the entry
- `[forge]`: `account` (your `gh` login), `default_owner` and `owners`
- `[tickets]` and `git.user`
- `[review]`: `never_mention`, the handles agents must never mention, such as a review bot
- `[watch]`: `herdr_session`, and `herdr_socket` (in a herdr pane, `echo $HERDR_SOCKET_PATH` prints it)

In `policy.toml`, set `[deny] repos` to the repositories herd should never touch, or empty it.

Paths must be absolute; `~` isn't expanded. Don't put secrets in the profile: herd reads GitHub through the `gh` account you name, and anything else that needs a token names a program or a variable that holds it.

Now start herd and approve the profile on the board, as the next section shows. Until you do, herd doesn't connect to herdr or GitHub, fires no rules, and every start waits for your click.

## Approve a change

herd doesn't run on the files you edit. It runs on the copy you last approved, and checks the folder every second.

Layout, board and timing settings apply at once, and so does any change that only makes herd more careful, such as a lower level. Everything else waits for you to approve it on the board, and so does every change before your first approval. [profile.md section 4](../reference/profile.md#4-what-applies-at-once-and-what-waits) has the full list, key by key.

When a change waits:

1. Within a second, **Profile changes** appears in the board's Inbox.
2. Press **Review**. Each file shows its diff against the approved copy; a command rule shows the full program line it runs.
3. Press **Approve all files**. One approval covers every file listed.

To change a file before you approve it, open it in the review, press **Edit**, then **Approve with my changes**. herd checks your version and shows any error with its line. The agent's version is kept in `~/.herd/state/agent-versions/`.

**Dismiss** drops the request; herd asks again at its next start. From a shell, `herd policy show` lists the files that wait.

> [!WARNING]
> Agents run as you and can edit your profile too. That's why loosening waits for you: read the diff before you approve. Don't copy files into `state/acked/` by hand. herd checks that every approved file traces back to your approval on the board; if it can't, nothing runs at `auto` and no rule fires.

### If a change doesn't show up

herd never offers a file with errors for approval; it keeps running on the last approved copy. Instead, a notice on the board names the file, the line and what's wrong. Fix the file and save it again. `herd events --all --kinds config.loaded` lists the errors herd found when it last started.

<a id="give-herd-more-or-less-room"></a>

## Let herd fix CI on its own

Each kind of command has a level: `off`, `observe`, `suggest`, `click` or `auto`. [How herd thinks](concepts.md#commands-and-levels) explains them and lists the defaults. When a worker's pull request fails CI, herd files `nudge.ci`, which types a short note into the worker's pane once it rests. By default that waits for you as a suggestion. To have herd send it by itself, raise it in `policy.toml`:

```toml
[levels]
"nudge.ci" = "auto"            # tell a worker its CI failed without asking you
"nudge.conflict" = "auto"      # and that its branch conflicts with the base
```

Raising a level waits for your approval; lowering one applies at once. A kind you leave out keeps its default. To see what's in force, run `herd policy show`, or `herd policy show nudge.ci` for one kind and the reasons.

You don't need to watch for loops. When the same checks fail the same way at 2 heads, a breaker hands the item back to you and herd stops nudging it (`[breakers]` in [profile.md section 3](../reference/profile.md#breakers)). `[caps]` bounds how many times one session gets a kind of nudge.

`nudge.comments` works the same way for review comments, but on a public repository it stays at `click` unless you set `public_auto = true` under `[review]` in `profile.toml`: anyone can comment there.

## Start sessions from your shell without a click

A few ceilings hold whatever you set. The one you'll meet first: a start from anyone but a planner waits for **Approve start**. To let `herd plan`, `herd spawn` and `herd desk` from your shell start sessions without asking, with `session.start` at `auto` as the example has it, add:

```toml
[local]
start = "auto"
```

This also covers scripts and command rules that call `herd`, since herd can't tell them apart from your shell. The other ceilings, the deny list and the caps are in [profile.md section 3](../reference/profile.md#3-policytoml).

<a id="step-away"></a>

## Step away for an afternoon

An away window lets herd handle routine work alone while you're out. Until the time you pick, at most `[away] max_hours` ahead (16 in the example), it raises the kinds in `[away] kinds` to `auto`: by default the CI, conflict, comment and carry-on nudges, closes of finished sessions, and wakes. A window asked for longer than `max_hours` is refused.

On the board, open Settings, Autopilot and press **Start away window**. From a shell:

```bash
herd away --until 18:00         # until the next 18:00, local time
herd away --for 8h
herd away --for 8h --new-work   # also start the next item when one merges
herd away                       # show the open window
herd away --end                 # end it now
```

Opening a window from a shell waits for your **Approve** on the board (within 10 minutes); ending one applies at once. While a window is open, the board shows a banner with **End now**. What a window can't raise is in [profile.md section 3](../reference/profile.md#grants-and-away-windows).

`--new-work` also raises the kinds in `[away] new_work`, by default `dispatch.next`, herd's start of the next item. It starts nothing unless `policy.toml` has a `[dispatch]` table with `max_workers` ([Let herd start the next item](#let-herd-start-the-next-item)).

A window covers only what herd does while it is open. A command herd approved inside the window and hasn't acted on when the window ends (a nudge that waited for the pane to rest, a start that was next) doesn't run: it waits in the Inbox for your click and says that the window has ended.

<a id="turn-the-lights-down"></a>

## Run a lane dark overnight

An away window raises the same kinds for all your work. A lane does it for part of your work, for as long as you say: the docs repository, one plan, every research item. Each lane has a light. **Lit** changes nothing, **dim** raises a few kinds, **dark** raises more, and a hold forces one item back to Lit.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../images/lights-dark.svg">
  <img alt="A lane's three lights, Lit, dim and dark, what each lets herd do on its own, and the holds that force an item back to Lit" src="../images/lights-light.svg" width="100%">
</picture>

With one repository you need one lane. This walks through writing it, turning it down for the night, reading what herd did, and turning it back up.

1. **Write the lane.** Add this to the end of `policy.toml` in your profile:

   ```toml
   [[lane]]
   name = "work"
   dim = { "nudge.continue" = "click" }
   dark = { "nudge.continue" = "auto", "nudge.ci" = "auto", "session.wake" = "auto" }
   max_hours = 10
   ```

   With no `match`, the lane takes every item. A new lane lets herd do more, so it waits for you: approve the change on the board. The lane is Lit until you switch it, so nothing changes yet.

2. **Switch it for the night.** On the board, open Settings, Autopilot, Lanes, set **Until** to `07:00` and click **Dark** on the lane. Or from a shell:

   ```bash
   herd lights work dark --until 07:00
   ```

   A click on the board applies at once. From a shell it waits in your Inbox, and approving takes a second click. Either way, a banner on every page now says the lane is dark until 07:00. To start later, add **From** on the card or `--from 22:00`: herd turns the lane dark at 22:00 and raises a notice when it does.

3. **Read what herd did and why.** `herd lights` lists the lane with its light, its end, what dim and dark raise, and the live switch. `herd policy show nudge.continue --item demo/3b` prints the decision for one item, naming the lane, the light and the switch behind it; the item's panel on the board says the same. Each command herd ran keeps the trace of its decision, and the board's Activity lists them.

4. **Switch it back.** Click **All lit now** on the banner, **Lit** on the lane, or run:

   ```bash
   herd lights work lit
   ```

   Lit applies at once, from anywhere, and cancels a later start that hasn't opened yet.

To do this every weeknight without a click, give the lane a schedule:

```toml
schedule = { days = ["mon", "tue", "wed", "thu", "fri"], from = "22:00", until = "07:00", light = "dark" }
```

Approving the schedule is your decision to open the lane at those times. Each opening appends an event and raises a notice. **Skip next** on the lane, or `herd lights work skip`, skips the next opening, and nothing opens while herd is paused. Lit ends tonight's switch but not tomorrow's opening; **Lit, skip next**, or `herd lights work lit --skip-next`, does both. A switch you set yourself wins: when the lane already has one of yours at `from`, the opening leaves it alone and a notice says so.

### Lanes

You write the lanes in `policy.toml`; herd has none until you do. This one covers the docs repository:

```toml
[[lane]]
name = "docs"
match = { repo = "example-org/docs" }      # any of repo, plan, kind and paths; leave match out to cover everything
dim = { "nudge.continue" = "click" }       # what a dim light raises for this lane's items
dark = { "nudge.continue" = "auto", "nudge.ci" = "auto", "session.wake" = "auto" }
max_hours = 8                              # the longest the light may stay down
```

An item is in the first lane in the file that matches it, and an item in no lane is always Lit. While a lane is dim or dark, commands about its items are raised to the levels of that table, and only those. `off`, the caps, the deny list, pause and the built-in ceilings still hold.

Adding a lane or widening one waits for your approval, like any loosening. Taking a kind out of a table, lowering a level or lowering `max_hours` applies at once, and herd trims a light that is already down to fit.

To set a light, open Settings, Autopilot, Lanes, pick the time it should last until, and click **Dim** or **Dark** on the lane. **Lit** turns it back up at once. The card lists each lane's open items and what each light raises there. From a terminal, `herd lane` and `herd lights` are the same command:

```
herd lane                                        # every lane with its light, schedule and later start, and the presets
herd lane docs dark --until 07:00                # until the next 07:00, local time
herd lane docs dim --for 3h
herd lane docs dark --from 22:00 --until 07:00   # a later start: dark from the next 22:00
herd lane docs lit                               # back to Lit now, and no later start
herd lane docs skip                              # skip the next opening of its schedule
```

A light never lasts longer than the lane's `max_hours`; a later time is cut to it. When a shell or a session sets a light, it waits in your Inbox for your approval, as an away window does. Turning a lane Lit applies at once, whoever asks, and so does a skip. While any lane isn't Lit, the board shows a banner with **All lit now**.

A lane's `schedule` opens it by itself: on the days it names, at `from`, herd sets the lane to its `light` until `until`, in your machine's time zone or the `timezone` it names. On the nights daylight saving time changes the clock, a `from` the clock skips opens at the first minute after the jump, and one it shows twice opens once, at the first. If the machine was asleep through openings, herd opens only the newest one, and only while its time lasts.

A preset sets several lanes in one click. **Today** is herd's own and turns every lane Lit. Write your own under `[presets]`, each with the lights it sets and, if you like, how long it lasts:

```toml
[presets.night]
lights = { docs = "dark" }
until = "07:00"          # or for = "8h"; leave both out to give the end each time
```

The example profile ships this Night preset, commented out. A lane a preset doesn't name is Lit under it. Apply one with its button on the Lanes card, or `herd lane --preset night`; `herd lane --preset today` turns everything back up. To end a switch before its time you can also press **Revoke** on it under Settings, Autopilot, **Live grants**. `herd away --end` ends only an away window and leaves a switch on.

#### Pick the work a lane takes

A lane can match on the files a pull request changes. `match = { repo = "example-org/app", paths = ["docs/**", "*.md"] }` takes an item only while every file its pull request changes matches one of the globs. herd reads the files at each new head, so a push that touches anything else takes the item out of the lane, to the next lane that fits or to none. A glob without a `/` matches a file name in any folder; with one, it matches the whole path, and `**` stands for any number of folders.

A lane can take only small or safe work too. With `max_risk = 40`, an item whose pull request has a `risk:N` label above 40 stays Lit in the lane, and so does one with no pull request yet. A pull request with no `risk:N` label at all changes nothing: the lane's switch reaches it, so bound the size with `max_files` or `max_lines` as well if some work goes unlabelled. `max_complexity` reads `complexity:N` labels the same way. herd doesn't set the labels; your reviewer or CI does. If they use other names, say so in `policy.toml`:

```toml
[band_labels]
risk = "size/"      # max_risk reads size/1, size/2, ...
```

`max_files` and `max_lines` bound the size of the change: with `max_lines = 400`, a pull request that adds and deletes more than 400 lines at its head keeps its item Lit. Once herd reads a pull request past a band, it holds the item Lit until you clear it, even if the label comes down or the next push is small.

#### Keep some files under your eyes

Some files should never change without your eyes, whatever the light. List them as hard stops:

```toml
[hard_stops]
paths = ["AGENTS.md", "CLAUDE.md", ".claude/**", ".github/**"]
```

These are the agents' own instructions and your CI, which an agent could change to change its own rules. Add your infrastructure code too, such as `"*.tf"` and `"helm/**"`, if a lane could reach it.

When a pull request herd reads for an item changes one of them, herd puts its own hold on the item, which forces it Lit, and raises a notice that names the file. It checks again at each new head, so a push that adds such a file later is caught too, and a push after you cleared the hold makes it again while the file is still in the change. A hard stop also stops every merge of the item, yours included, until you clear it. Hard stops apply only while you have a lane. Adding one applies at once; removing one waits for your approval.

#### Holds

If something about one item needs your eyes whatever the light, force it Lit: `herd item lit demo/3b --reason "the worker asked a question"`. That puts a hold on the item, and no lane's light applies to it while it has one. An agent can hold an item the same way, and each caller's hold is its own. `herd item lit demo/3b` lists the holds, and the item's panel on the board lists them with a **Clear** on each and one for all of them. Only you lift a hold.

Some holds come by themselves. herd holds an item for a hard stop, a band, a tripped breaker or a spent item budget, and taking over one of its sessions holds it too. So does a change that moves the item into a lane. A lane that matches on `repo` follows each item's repository, and an agent can change that with `herd item set`, as a plan note or an import can. When such a change moves an item into a lane, herd's hold says why, so an agent can't put its own work under a light you turned down.

Ending a switch, or forcing an item Lit, also stops what herd had queued under the switch: a command herd approved by itself and hasn't acted on doesn't run any more. It waits in the Inbox for your click and says why. The rules are in [profile.md section 3](../reference/profile.md#lanes).

### Review backpressure

Agents in dark lanes can open pull requests faster than you read them. Backpressure makes them wait for you instead:

```toml
[backpressure]
waiting = 5
```

Once 5 things wait for your review, a dim or dark lane stops starting new work by itself. A start herd or a planner would make there waits in your Inbox as a suggestion, with **Do it now**. Lit lanes, your own requests, and work already under way aren't held. What waits for you: items that are `ready`, drafts with a `merge` verdict, and pull requests of herd's items that are approved with green checks. Each pull request counts once.

When fewer wait, backpressure lifts by itself and herd starts what it had held back. The board shows a banner while it is on, with what waits. Lowering the number applies at once; raising it, or taking the table out, waits for your approval.

### Earn a darker light

Before you trust a lane in the dark, let it show it can be trusted. Put the lane in shadow, and let herd grade it:

```toml
[grades]
runs = 20
pass = 90
false_positives = 5
overrides = 10
audit = 50

[[lane]]
name = "docs"
match = { repo = "example-org/docs" }
dark = { "nudge.continue" = "auto" }
max_hours = 8
shadow = true
```

In shadow the lane stays as lit as you set it, and each command about its items records what dark would have done. The Lanes card and `herd lane` count those, and what you did with them. Turning `shadow` on or off applies at once.

herd grades each lane over its last 30 runs: items a reviewer gave a counted verdict that are now done or closed. Only a reviewer session's verdict counts, not yours or a planner's, so a lane gets grades only while reviewers run on its items: turn on [`[reviews]`](#start-a-reviewer-on-every-ready-pull-request) so herd starts them, or start them yourself with `herd pr-session`. A lane meets this bar when independent review passed more than 90% of at least 20 runs, fewer than 5% were false positives (your `fix` after a reviewer's `merge`, or a revert of the merged pull request), and fewer than 10% had an override of yours (a dismissed card, a forced Lit, a take-over, an item you closed). herd's own merges in a lane wait for your click until 50 of its items are done.

When a lane meets the bar, herd tells you once and changes nothing: you set the light, with the button on its notice or as usual. When a switched lane falls below it, herd sets the lane Lit and tells you why. A stricter bar applies at once; a looser one waits for your approval. The rules are in [profile.md section 3](../reference/profile.md#grades).

### A sandbox for dim and dark lanes

While a lane is dim or dark, herd starts Claude Code for its items inside Claude Code's own sandbox, and Codex, Pi and Cursor inside Anthropic's sandbox runtime, `srt`. Either way the session reaches GitHub, the package registries and its own model's API and nothing else, can't read `~/.aws`, `~/.kube`, `~/.ssh` or `~/.config/gh`, and gets a GitHub token of its own in `GH_TOKEN`. Lit items start unconfined.

The settings are `templates/sandbox/<harness>.json` in your profile; copy the example's and tune them. `profile.toml` names where the token comes from, never the token:

```toml
[sandbox]
gh_token = { argv = ["/usr/bin/security", "find-generic-password", "-s", "herd-gh-token", "-w"] }
```

Make a fine-grained token for only the repositories your lanes work on, and keep it in the login keychain with `security add-generic-password -s herd-gh-token -a "$USER" -w`, which asks for it.

For Codex, Pi and Cursor, install srt with `npm install -g @anthropic-ai/sandbox-runtime`, where herdd's `PATH` finds it, and make this the last line of your shell's start-up file, so the pane runs herd's launcher and not the harness itself:

```sh
[ -n "$HERD_SANDBOX_BIN" ] && PATH="$HERD_SANDBOX_BIN:$PATH"
```

Without the template, the token or srt, a start in a dim or dark lane fails and says why. A session that started in its sandbox stays in it across restarts, until it exits or you take it over. To let one lane's sessions start without the sandbox, put `sandbox = false` in that lane; that waits for your approval, and taking the line out again applies at once. The details are in [profile.md section 5](../reference/profile.md#sandbox).

## Let herd start the next item

When the pull request of one item merges, the item that waited for it can start. herd files `dispatch.next` for an item once everything it depends on is done, but only while `policy.toml` has a `[dispatch]` table:

```toml
[dispatch]
max_workers = 2          # herd may start items by itself, with at most 2 workers at once
max_workers_per_plan = 0 # no limit per plan of its own
```

Then set `"dispatch.next" = "auto"` under `[levels]`, open an away window with `--new-work`, or give a lane's table `dispatch.next`. Adding the table waits for your approval; taking it out applies at once.

herd starts an item by itself only when a merge it watched led to it: it saw the pull request of the item's last dependency open, and then merged. Every other ready item, such as one that depends on nothing, waits as a card with an approve button, and so does every item while the table has no `max_workers`. This keeps a planner or a plan note from starting a worker by making an item. Past `max_workers` the item waits for a worker to end; nothing fails. The rules are in [profile.md section 3](../reference/profile.md#dispatch).

## Start a reviewer on every ready pull request

With a `[reviews]` table, herd files `review.start` each time an item's ready gate passes a head nobody gave a verdict for. Running it starts a reviewer on `[roles.reviewer]`'s harness, in a pane of its own:

```toml
[reviews]
rounds = 2               # at most 2 reviewers per item, one per head

[levels]
"review.start" = "auto"
```

At `suggest`, the default, or `click`, a card waits 10 minutes for you, and herd files no other for that head. Set the level to `auto` to have every ready head reviewed, or start a reviewer yourself with `herd pr-session example-org/app 12 --task review`. After `rounds` reviewers, herd tells you and stops. Adding the table or more rounds waits for your approval; taking it out or fewer rounds applies at once. The rules are in [profile.md section 3](../reference/profile.md#reviews).

## Let herd merge

`pr.merge` merges a ready item's pull request, or adds it to the merge queue. `[merge]` names the repositories it may touch; one it doesn't name gets nothing merged, at any level:

```toml
[merge]
queue = ["example-org/app"]    # add to the merge queue once the pull request is approved
direct = ["example-org/docs"]  # merge it
```

herd files a `pr.merge` for each head that passes the ready gate in those repositories. At `click`, the default, it is a card for you, and it waits 10 minutes. At `auto` herd merges by itself, except while a hard stop is in play on the pull request, while you hold one of the item's sessions, or while `[grades] audit` still wants your eyes on the lane. A hold from a breaker, a band, a hard stop or a forced Lit stops every merge of the item, yours too, until you clear it. Adding a repository, or moving one to `direct`, waits for your approval. The rules are in [profile.md section 3](../reference/profile.md#merge).

> [!CAUTION]
> A merge can't be undone. Keep `pr.merge` at `click` until a lane's grades say its work holds up.

## Clean up finished sessions and worktrees

With a `[cleanup]` table, herd closes each worker or reviewer that rests on an item that is done or closed (`close.done`), then removes the worktree of each session it closed (`worktree.remove`):

```toml
[cleanup]
rescue_days = 30         # how long herd keeps what it saved of a removed worktree
rescue_max_mb = 64       # the most of a worktree's ignored files it saves
```

Their levels say whether each waits for you; at `suggest`, the default, a card waits `[watch] suggestion_ttl_h` hours. herd removes a worktree only with `wt rm`, never one with unsaved work, an open pull request or unpushed commits, and keeps a rescue first: a ref on its head and a copy of its ignored files under `state/rescue/`. Adding the table waits for your approval; taking it out applies at once. The rules are in [profile.md section 3](../reference/profile.md#cleanup).

## Set a daily budget

herd counts what its sessions spend from their own transcripts, priced with your prices. Name the folders and the prices in `profile.toml`:

```toml
[transcripts]
claude = "/home/user/.claude/projects"
codex = "/home/user/.codex/sessions"

[prices]
"claude-opus-5-5" = { input = 5.0, output = 25.0, cache_read = 0.5, cache_write = 6.25 }
```

Then set budgets in `policy.toml`, in US dollars:

```toml
[budget]
warn_percent = 80        # a notice at 80% of a budget
lanes = { docs = 5.0 }   # what lane docs may spend in a day; the lane must be in this file
total = 20.0             # what everything herd counts may spend in a day
item = 10.0              # hold an item each time it spends another $10
```

At a lane's budget, or the total, herd starts no new work there until local midnight: a start waits in your Inbox. Nothing that runs is stopped. An item that spends its `item` budget is held Lit until you clear it. A new or lower budget applies at once; a higher one waits. The board shows each lane's spend. The rules are in [profile.md section 3](../reference/profile.md#budget).

## Choose what happens after you hand a session back

While you hold a session ([Take over](board.md#take-over-a-session-and-hand-it-back)), herd parks the nudges, wakes and closes it would send. When you hand it back, your note goes first, and then `[hand_back]` in `policy.toml` says what becomes of the rest:

```toml
[hand_back]
parked = "cards"    # the default: each comes back as a card for your click
# parked = "type"   # each comes back at its level and may be typed after your note by itself
# parked = "drop"   # nothing comes back: your note is all the session gets
```

`type` waits for your approval; `cards` and `drop` apply at once. Settings, Autopilot shows the one in force. The details are in [profile.md section 3](../reference/profile.md#hand_back).

## Add rules

A rule fires on a schedule or an event, and either files a command or runs a program. Rules live in `rules.toml`, and every new or changed rule waits for your approval.

A routine starts an agent on a schedule. This one checks dependencies every Monday at 09:00:

```toml
[[rule]]
id = "dependency-check"
at = "09:00"
days = ["mon"]
do = { kind = "session.start", role = "routine", prompt = "prompts/dependency-check.md", cwd = "/home/user/repos/shop-api" }
```

Write the prompt yourself, in `templates/prompts/dependency-check.md`, and pick a `cwd` under `repos_root`, `worktrees_root` or `worker_cwd`. You approve each start on the board.

A command rule runs a program. This one shows a macOS notification for every notice:

```toml
[[rule]]
id = "notify"
on = "notice.raised"
argv = ["/usr/bin/osascript", "-e", 'display notification "herd needs you" with title "herd"']
rate = "6/h"
```

Name the program by its absolute path, outside your repositories and herd's home, in a file only you or root can change. It gets the event as JSON on standard input, and its output goes to `~/.herd/log/rules/notify.log`. Every key, and what herd checks before a rule runs, is in [profile.md section 6](../reference/profile.md#6-rulestoml).

## Turn on the judge

When a worker has rested for `[watch] idle_stuck_min` minutes (20 by default) since its last milestone or finished turn, herd files `nudge.continue` to tell it to carry on. A judge reads the end of its pane first and says whether that's right: `continue`, `needs_user`, `done` or `blocked`. Only `continue` lets the nudge go, and `needs_user` puts the session under Needs you.

The example's `rules.toml` has a judge that asks Claude Haiku through the `claude` CLI, commented out. Uncomment the `[judge]` table, set `argv[0]` to the path `which claude` prints, and approve the change on the board. A judge that fails or times out never holds a nudge back: herd nudges as it would without one and tells you. The details are in [profile.md section 6](../reference/profile.md#the-judge).

## Turn on the supervisor

The supervisor is a program herd wakes when something may need you: a session asks you something, a breaker trips, a ready item sits idle, a pull request waits too long. It answers with silence, a line for the digest, a card for you, or one command. It is off until you switch it on.

1. In `rules.toml`, uncomment the example's `[supervisor]` table, set `argv[0]` to the path `which claude` prints, and approve the change on the board.
2. Switch it on, on the board under Settings or from a shell:

   ```bash
   herd supervisor on-call              # it may post cards, never act
   herd supervisor on-shift --for 8h    # it may also file a few commands, at your levels
   herd supervisor off
   ```

On call it only posts cards. On shift it may also start a ready item, close, restart or nudge a session, or force an item Lit, each at the level you gave that kind, never higher, and never a merge. `budget_usd` and `max_wakes` bound what it costs in a day, and `max_tells_per_hour` how often it interrupts you. Switching it up from a shell waits for your approval on the board; switching it down applies at once. The details are in [profile.md section 6](../reference/profile.md#the-supervisor).

## Plan sources and plan notes

A `[[plans]]` entry points herd at a folder of Markdown notes, such as a notes vault. herdd reads it every 2 seconds and turns the notes into plans and items. It never changes your notes; it only writes one status file per plan.

```toml
[[plans]]
path = "/home/user/notes/plans"
skip = ["*conflict*"]    # ignore a sync tool's conflict copies
```

Add the same folder to `[paths] write_roots`, so herd may write the status files.

A plans folder looks like this:

```
plans/
  Checkout revamp/         one plan
    Checkout revamp.md     the hub note
    cart-api.md            an item note
    _status.md             written by herd
```

A folder becomes a plan once one of its notes names an item, or its hub names a planner. The plan id is the hub's `slug:` frontmatter if it has one, else a short id made from the folder name.

### One item per note

Give the note frontmatter with an `id`:

```markdown
---
id: cart-api
title: Move cart totals to the API
repo: example-org/shop-api
kind: pr
ticket: ACME-123
depends_on: [schema, auth]
---

What the work is, for the worker to read.
```

- `id` is the item key: letters, digits, `.`, `_` and `-`, up to 32 characters.
- `repo` may be a bare name when `[forge].default_owner` is set.
- `kind` is `pr`, `direct`, `research` or `task` (`pr` when absent). herd reads it only when it creates the item.
- `depends_on` takes `[a, b]`, `a, b`, or one `- a` line per key. Anything else is kept as text.

### Several items in one note

A note can also list several PR items in a `prs:` block:

```markdown
---
title: Cart totals
prs:
  - id: 3a
    repo: shop-api
    ticket: ACME-124
    pr: shop-api#12
    status: running
  - id: 3b
    repo: shop-api
    status: todo
---

## Worker report: PR 3a (2026-01-15)

What the worker found.
```

Each entry becomes a `pr` item titled after the note. `status` is `todo`, `running`, `draft`, `ready`, `blocked`, `merged` or `closed`. herd reads an entry's `status`, `pr`, `branch`, `worker` and `session` only when it first sees its key. A `## Worker report: PR <id> (<date>)` section becomes a report on that item. The hub note may name the plan's planner with `planner:` and `planner_session:`.

### What herd keeps in step

herd keeps each item's title, repository and dependencies in step with its note, and its ticket too for a one-item note. State, verdicts, sessions and reports are herd's, never the note's. A note that goes away never deletes its item: herd marks the item and raises a notice. A key that two notes name is read from neither.

The status file is herd's view of the plan, for reading in your notes app: each item with its state, worker, verdict and dependencies, what herd couldn't map ("Needs a look"), and every report. herd writes it only under a `write_roots` folder, only over its own file, and only when something changed. The exact rules are in [data.md section 10a](../reference/data.md#10a-plan-sources).

## Take work from Linear

herd can take issues you delegate to it in Linear. Each one becomes an item, and the issue's agent session in Linear shows herd's plan for it, any question its worker asks with `herd ask`, and a stop button you can press from your phone. herd asks Linear for news every minute; nothing of Linear's reaches this computer any other way.

1. In Linear, open Settings, then API, then Applications, and create an application. Its name is the name herd's agent has in Linear, such as `herd`. Turn on client credentials tokens. Under webhooks, turn on **Agent session events**: Linear shows an app's agent sessions only then. herd reads nothing from the webhook, so the URL can be any address of yours.
2. Get the app's token, as the app (its actor is `app`), with the scopes herd needs:

   ```sh
   curl -s https://api.linear.app/oauth/token \
     -u "CLIENT_ID:CLIENT_SECRET" \
     -d grant_type=client_credentials \
     -d scope=read,write,app:assignable,app:mentionable
   ```

   Keep `access_token` from the answer in the login keychain with `security add-generic-password -s herd-linear-token -a "$USER" -w`, which asks for it.
3. Turn on the intake in `profile.toml`:

   ```toml
   [linear]
   team = "EX"
   agent = "herd"
   token = { argv = ["/usr/bin/security", "find-generic-password", "-s", "herd-linear-token", "-w"] }
   owner = "your-display-name"
   kind = "pr"
   repo = "example-org/app"
   ```

   `team` is the team's key, `agent` the application's name, and `owner` your own Linear display name or user id. Approve the change on the board.

Now delegate an issue of that team to herd, or assign it. Within a minute it is an item of plan `linear` with the issue's identifier as its key and ticket, such as `linear/EX-123`. You start its worker as you start any other, such as with `herd spawn linear/EX-123`, or herd starts it as `[dispatch]` allows.

The issue's description is someone else's words, as a GitHub issue's are. herd cleans it and puts it in the item's note, below herd's own words and marked as coming from outside; the worker and the reviewer read it there. The description needs acceptance criteria for the issue to be work: a "Done when" section with bullets, or a checklist. Without them the issue is a card: herd makes the item, tells you once, and doesn't start it by itself, unless you start it with `herd spawn`.

herd keeps what it took, as for a GitHub issue: an edit of the issue after herd took it changes neither the item's title nor its note, and herd tells you once. To hand herd the new text, such as the criteria a card lacked, take the issue off herd's agent before the item starts, wait for herd's notice that it closed the item, then delegate or assign it again. [Hand an issue to herd](#hand-an-issue-to-herd) says exactly how herd cleans the text and finds the criteria.

What you see in Linear:

- A short note that herd took the issue, then herd's plan: start a worker, open a pull request, pass the ready gate, merge. The steps move on as the item does.
- Each question the worker asks with `herd ask`. Answer it on the board: herd passes nothing you write in Linear to the agent.
- A last line when the item is done or closed.

Press stop in the agent session to stop the item's workers. herd treats it as your click on the board: it closes each worker once its turn ends, and while herd is paused the close waits in your Inbox. A stop from anyone else is refused, and you get a notice. herd answers every stop in the session and then posts nothing more there.

If you take the issue back, cancel it or complete it, herd leaves the item and tells you. An item that had not started is closed; work under way goes on until you stop or close it. Delegate the issue again and the item comes back.

The token lasts 30 days. When Linear refuses it, herd raises a notice; get a new one as in step 2 and store it with `security add-generic-password -U -s herd-linear-token -a "$USER" -w`. Every key is in [profile.md section 2](../reference/profile.md#linear), and what herd does in [data.md section 10b](../reference/data.md#10b-linear-intake).

## Hand an issue to herd

herd can take GitHub issues you hand to it with a label. Each one becomes an item, and herd posts a short line back on the issue as the work moves. herd reads the issues through `gh` with the account of `[forge]`, every two minutes; nothing of GitHub's reaches this computer any other way.

1. Pick a label, such as `herd`, and create it in the repositories you want to hand work from. herd reads issues only in repositories under `[forge] owners`.
2. Turn on the intake in `profile.toml`:

   ```toml
   [intake]
   label = "herd"
   ```

   Approve the change on the board.

Now put the label on an open issue yourself. At the next read it is an item of plan `issues`, keyed by the repository's name and the issue's number, such as `issues/app-12`, in the issue's own repository. The item's ticket is that key too. You start its worker as you start any other, or herd starts it as `[dispatch]` allows.

Only a label you put on hands herd an issue. Anyone with triage rights on the repository can label an issue, so herd reads who put the label on last. When it was someone else, herd makes no item and tells you once, naming who it was. To take the issue, take the label off and put it back yourself. To let someone else hand herd issues, add their login to the list and approve the change on the board:

```toml
[intake]
label = "herd"
labellers = ["example-helper"]
```

The issue's text is someone else's words. herd cleans it before anyone reads it: it drops characters you can't see (zero-width, direction marks, tag characters and the like), then HTML comments, then turns at-mentions into plain names. The text goes only into the item's note, below herd's own words and marked as coming from outside; the worker and the reviewer read it there. Nothing in the issue picks the repository, the kind, a lane, a level or anything else herd decides. The issue's title is the item's title on the board, but no contract or prompt holds it: the worker reads it in the note, quoted like the rest.

herd keeps what it took. An edit of the issue after herd took it changes neither the item's title nor its note, and herd tells you once that the issue changed. To hand herd the new text, take the label off and put it back yourself before the item starts. Once its worker has started, herd takes nothing new from the issue: stop the item and start over if the change matters.

herd takes only what you could have read when you put the label on. If someone edits the issue's body or title after that, before herd reads it, herd doesn't take the issue and tells you once. Read the issue as it is now, then take the label off and put it back.

An issue needs acceptance criteria to be work. herd looks for a heading called "Done when", "Acceptance criteria" or "Acceptance" with bullets under it, or else for a checklist (`- [ ]`) anywhere in the issue. These become the note's "Done when", which the reviewer checks the change against. An issue with neither is a card, not work: herd makes the item, tells you once, and doesn't start it by itself. Add a "Done when" section or a checklist to the issue, then take the label off and put it back, and herd treats it as work at the next read. Or start the item yourself with `herd spawn`: that is your approval.

What herd posts on the issue, each once:

- ``herd picked this up as item `issues/app-12`.`` when the item is work.
- `Pull request:` and its link, when the item has one.
- ``Done: item `issues/app-12` is done.`` when the item is done.

The lines never mention anyone. herd posts as the `[forge]` account.

If the issue is closed, loses the label, or is gone, herd leaves the item and tells you. An item that had not started is closed; work under way goes on until you stop or close it. An issue closed while its item has a pull request says nothing: the pull request likely closed it. Put the label back, or reopen the issue, and the item comes back.

Every key is in [profile.md section 2](../reference/profile.md#intake), and what herd does in [data.md section 10c](../reference/data.md#10c-issue-intake).

## Get a daily digest

Every day at `[digest].at` (`"08:00"` local time by default) herd writes a short summary of the last 24 hours: what started, what finished, what merged, what waits for you and what failed, and, when herd's supervisor is set up, every decision it made and what it ran without you. It goes to `~/.herd/state/generated/digest.md` unless you set `[digest].file` to a path under one of your `write_roots`. If herdd was down at that time, it writes the day's digest when it starts. Set `at = ""` to turn it off.

With `templates/brief.md` in your profile, herd also writes the desk brief beside the digest, as `brief.md`: the digest inside a template of yours, with room below for what your assistant knows from your calendar, mail, chat and tickets. The example profile ships one; take the file out for no brief. The variables are in [profile.md section 5](../reference/profile.md#the-desk-brief).

## Get notices on your phone

herd has no notifier of its own. Name a program in `profile.toml`, and herd gives it every notice, once, oldest first. `examples/notices/ntfy.sh` in herd's repository is one: it posts each notice to an [ntfy](https://ntfy.sh) topic with curl and jq.

1. Make a long random topic. Anyone who knows a topic on a public server can read it, and agents wrote parts of some notices:

   ```sh
   openssl rand -hex 16
   ```

2. Copy the script out of the repository, since herd runs only a program outside `repos_root`, owned by you and not writable by others:

   ```sh
   install -m 0755 examples/notices/ntfy.sh ~/bin/herd-ntfy
   ```

3. Name it in `profile.toml`, with the server and your topic in place of `a-long-random-topic`:

   ```
   [notices]
   argv = ["/home/user/bin/herd-ntfy", "https://ntfy.sh", "a-long-random-topic"]
   ```

4. Approve the change on the board, and subscribe to the topic in the ntfy app on your phone.

The script refuses the placeholder and any topic shorter than 20 characters, so a copy left as it is posts nothing, and herd tells you its run failed. A run that fails or takes longer than `timeout_s` (10 seconds) never holds herd up. `argv = []` turns it off at once. Every rule is in [profile.md section 2](../reference/profile.md#notices).

> [!TIP]
> Run an ntfy server of your own if you'd rather nothing leaves your network.

## Connect your assistant

An assistant of yours that runs outside herd can follow it without a way to change it:

- `herd board --json` gives the board, and `herd notices --since <cursor> --follow --jsonl` each notice as herd raises it. Both carry `"schema": 1`, and [cli.md section 6](../reference/cli.md#6-the-read-only-bridge) lists the fields that stay stable. Neither marks anything seen.
- Anything else the assistant runs is a `local` caller, like your shell: what needs you still waits for your click on the board.
- The desk brief above is the file for its morning routine. Have it read the brief, add what it knows, and keep anything that would send or change something as a draft for you.

To have herd hand each notice to the assistant instead, name a program in `[notices]` as in the section above, one that puts the notice in your assistant's inbox, say. `[notices]` names one program.

## Change what agents are told

Everything herd prints or types to an agent comes from `templates/`: each role's contract, first prompts, nudges and the wake line. Edit them like any profile file; each edit waits for your approval. Your own routine prompts go in `templates/prompts/`.

Keep every file the example ships, and keep the contract lines that send agents to `herd whoami`, `herd ask`, `herd tell` and `herd events`. [profile.md section 5](../reference/profile.md#5-templates) lists the variables each file may use and the rules herd checks; a template that breaks them is never offered for approval.

Next: [Run herd day to day](operating.md).
