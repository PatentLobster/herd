# Use the board

The board is herd's web app. It shows every agent pane, gathers what waits for you in one Inbox,
and lets you reply, approve and steer your agents from the browser.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../images/board-tour-dark.webp">
  <img alt="A short tour of the board: Home with its Inbox, the Floor of agent tiles, a plan's line and its item, and Autopilot in Settings." src="../images/board-tour-light.webp" width="100%">
</picture>

**On this page**

- [Sign in](#sign-in) and [find your way around](#find-your-way-around)
- [Home](#home-what-needs-you): the Inbox, answering agents, approvals
- [The Floor](#the-floor-every-pane): tiles, the Map, the session panel, the live view, taking over
- [Plans](#plans), [PRs](#prs), [Library](#library) and [Activity](#activity)
- [Settings](#settings): Get started, Autopilot, lanes, the supervisor, profile files
- [Approve a profile change](#approve-a-profile-change), [a command's detail](#a-commands-detail)
  and [the start form](#start-a-session)
- [The command bar](#the-command-bar) and [every keyboard shortcut](#keyboard-shortcuts)
- [On a narrow screen](#on-a-narrow-screen) and [herd in herdr](#herd-in-herdr)

## Sign in

The board runs on your Mac at http://127.0.0.1:4848 (`[web] port` sets the port). To open it
signed in, run:

```sh
herd web open
```

Your browser opens on a one-time link that works once, within a minute, and lands you on Home.
You then stay signed in for `[web] session_days` (7 days by default), counted from when you signed
in. Reloads, new tabs and herd restarts all keep the sign-in. While herd restarts, the live dot
says "reconnecting" and the page catches up by itself.

A tab that isn't signed in says why and waits:

| The tab says | Because |
| --- | --- |
| Sign in first | This browser has no sign-in yet. |
| This sign-in ended | It ran past `session_days`, or `herd web signout` ended it. |
| That sign-in link was already used or has expired | The link was opened a second time, or more than a minute after `herd web open`. |

Run `herd web open` again. The waiting tab checks every few seconds and signs in as soon as the new
one has. To end every sign-in at once, run `herd web signout`.

> [!NOTE]
> Only your shell ends sign-ins. The board has no sign-out button, so a page that was signed in
> can't end the sign-ins of your other tabs, or be made to.

The board listens only on this computer's loopback address, so no other machine can reach it.
Open it as `127.0.0.1`: the same port under `localhost` serves only the [Library](#library)'s pages,
which never see the board's sign-in, and any other host name is refused. The board follows your
system's light or dark appearance.

## Find your way around

The top bar holds the seven screens, the **Do anything** button and the live dot. Each screen has
its own address, so a bookmark or a link opens it directly. A bare address opens the Floor, and so
does the "herd" name on the left.

| Screen | Address | What it's for | The count beside it |
| --- | --- | --- | --- |
| [Home](#home-what-needs-you) | `#home` | What waits for you | Rows in your Inbox |
| [Floor](#the-floor-every-pane) | `#floor` | Every pane in herdr | Live sessions |
| [Plans](#plans) | `#plans` | Your plans and their items | Plans |
| [PRs](#prs) | `#prs` | Open pull requests | Open PRs, while GitHub is connected |
| [Library](#library) | `#library` | Pages agents published | |
| [Activity](#activity) | `#activity` | What happened, and what it cost | |
| [Settings](#settings) | `#settings` | Your profile, from the browser | Repositories hidden on this computer |

**Do anything** (<kbd>⌘</kbd> <kbd>K</kbd>, or <kbd>Ctrl</kbd> <kbd>K</kbd>) opens
[the command bar](#the-command-bar).

The live dot shows your profile's name, or "reconnecting", and a "paused" tag while herd is
paused. Click it for herd's link to herdr and GitHub, your profile, unseen notices, and the
**Running** / **Paused** switch. Pausing asks for an optional reason, then **Pause now**. Resuming
asks you to confirm ("Resume herd? It approves nothing that waits."), then **Resume** or
**Stay paused**.

Every button sends a herd command. When herd would refuse one, the button is greyed out and its
tooltip says why.

### Banners

When something affects every screen, a banner says so under the top bar:

| Banner | What it means | Buttons |
| --- | --- | --- |
| herd changed version. | This tab runs an older board than herd serves. | **Reload** |
| herdr lost. | Statuses are unknown. herd types nothing into any pane until herdr is back. | |
| Away until 18:30. | An [away window](#away-window) is open; the banner names what runs on its own. | **Details**, **End now** |
| Lane docs is dark until 07:00. | A lane isn't Lit, so herd does more on its own there. With several it reads "2 lanes aren't Lit". | **Lanes**, **All lit now** |
| 6 wait for your review. | [Review backpressure](configuring.md#review-backpressure) holds new work in dim and dark lanes until fewer wait. **What waits** lists the items and why. Shown only while you have lanes. | |
| Lane docs is over its budget. | The lane spent its [`[budget]`](../reference/profile.md#budget) today. New work there waits for you until midnight; running sessions go on. | **Costs** |
| herd spent its whole total budget today. | Everything herd counted today reached `[budget] total`. New work anywhere waits until midnight. | **Costs** |
| herd is paused. | Nothing acts and approvals wait. The banner shows your reason. | **Resume** |

**All lit now** turns every lane Lit at once and cancels their later starts.

## Home: what needs you

Home is where you start: one sentence on where things stand, the Inbox of everything that waits
for you, and what herd did and noticed while you were busy.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../images/board-home-dark.webp">
  <img alt="Home: a one-line summary, the Inbox with an approval, a reply and a suggestion, and the merge runway on the right." src="../images/board-home-light.webp" width="100%">
</picture>

The line at the top gives the date and time, how many sessions and plans you have, whether herd
is paused, and the supervisor's state. A sentence under it sums things up, such as "Nothing is
blocked. 2 approvals and 1 reply wait for you, and 1 PR can merge." A second line names failing
tiles, or says why GitHub can't be read.

### Get started and What's new

Until you put it away, a card under the sentence shows two short lists. **Get started** lists the
core capabilities your profile hasn't turned on (Connect GitHub, Add a first lane, Let herd merge,
Review each ready head, Clean up finished work, A supervisor), each with its state and a link to
its row in [Settings](#get-started). **What's new** shows the five latest changes to the board,
each linking to where it is.

**Hide** and **Mark read** put them away, and **Everything herd can do** and **All of it** open the
full lists in Settings. herd keeps your choice in its own board settings, not in the browser. A
newer What's new shows again.

### The Inbox

The Inbox lists everything that waits for you. The chips above it filter by kind:

| Chip | Row tag | What waits |
| --- | --- | --- |
| Approvals | Approval | A command waiting for your yes, or a profile change. |
| Left for you | Left for you | An agent blocked on a question or a permission prompt, or something herd stopped on. |
| Suggestions | Suggestion | Something herd thinks you should do. At the `suggest` level it won't do it itself. |
| Replies | Replied | An agent finished its turn and waits for you. |

**All** shows every kind. Each row names its item and where the pane is, and **Floor** selects
that session on the Floor, taking your draft reply with it. Rows of repositories you hid in
[Settings](#repositories) stay out of the Inbox, and a link says how many.

On the Inbox, <kbd>j</kbd> and <kbd>k</kbd> move between rows, <kbd>a</kbd> approves,
<kbd>r</kbd> opens the reply box, <kbd>e</kbd> dismisses or marks seen, and <kbd>Enter</kbd>
presses the row's first button. The keys rest while you type in a box. When the Inbox is empty it
says "Nothing waits for you. herd keeps watching and puts anything new here." The link **what herd
did on its own** beside the heading opens [Activity](#activity).

### Answer an agent

- **It finished its turn.** The row says how long ago, its role and harness, and quotes its last
  two lines. Press **Reply**, write, then **Send reply** (or <kbd>⌘</kbd> <kbd>Enter</kbd>). herd
  types your text into the pane once the agent rests with an empty input box. A session that takes
  messages through its harness's hooks gets it there instead, without typing
  ([Messages through hooks](agents.md#messages-through-hooks)); its panel says which.
- **It asked you with `herd ask`.** The row reads "X asks" and the reply box is already open.
  **Send reply** types your answer into the pane. **Send as message** stores it for the agent to
  read with `herd events`, and types nothing.
- **It waits on a permission prompt.** Answer in the pane yourself: **Open pane** brings it to the
  front in herdr. **Message** leaves it something to read later.

A reply that starts with `/` is always typed, never sent through hooks, since it is a command for
the agent's harness.

> [!IMPORTANT]
> herd never types into a permission prompt, whatever your levels say. Only you answer one, in
> the pane.

### Approve or dismiss a request

An approval row says who asks and why, what happens if you approve, and when the request expires.
**See the text herd types** shows the exact words first. The button names the act:

| Button | Kinds |
| --- | --- |
| **Approve start** | `session.start`, `dispatch.next`, `review.start` |
| **Approve close** | `session.close`, `close.done` |
| **Approve force close** | `session.close` with force |
| **Approve merge** | `pr.merge` |
| **Approve resume** | `policy.resume`, resuming herd |
| **Approve remove** | `worktree.remove` |
| **Approve** | every other kind |

- When a shell or a session asks to loosen your policy, approving takes a second step:
  **Yes, approve**, or **Back**.
- A suggestion has **Do it now**, which files the same command as your own request.
- If the kind's level dropped since the request was filed, the row says so and has no
  **Approve**. **Do it now** files your own request instead.
- While herdr is lost, **Approve** on anything that acts on a pane is greyed out ("Waits for
  herdr to come back").
- **Dismiss** drops the request, and **Details** opens [its own page](#a-commands-detail).
- A **Profile changes** row has **Review** ([Approve a profile change](#approve-a-profile-change)).
- A request to clear an item's forced Lit lists every hold it would lift
  ([Forced Lit and its holds](#forced-lit-and-its-holds)).

While herd is paused, an approved command still waits. Resume first.

<details>
<summary>What a "Left for you" row can say</summary>

| Title | What happened | What to do |
| --- | --- | --- |
| X asks | The agent asked you with `herd ask`. | Reply in the open box, or send a message. |
| X waits on a permission prompt | Its harness asks to allow something. | Answer in the pane. |
| Unknown outcome | herd can't tell whether a command took effect. It never retries one. | Check the pane, then **Mark seen**. |
| X needs a look | herdr restored the pane after a restart, and herd hasn't confirmed it. | Check the pane. herd restarts it with its own flags only after you close the restored pane. |
| X: permission mode unknown | herd doesn't know what the agent may do without asking. | Check the pane and its harness settings. |
| X: a turn failed | Its model call failed where herdr showed a finished turn. | Check the pane. |
| ITEM is yours again | A [breaker](agents.md#breakers) tripped, so herd stopped working the item by itself. | Look at the pane, take over or answer it, then clear the breaker on the item's panel. |
| X: blocked, X: ready | The agent reported a milestone on its item. | Read what it reported. |
| X has unread news | It hasn't read its news for a while and no wake is pending. | |

These rows have **Mark seen**, **Open pane**, **Floor**, and **Details** when the row names a
command.

</details>

### Under the Inbox

**For your information** folds the newest notices that need nothing from you; older ones are in
Activity. **Mark seen** on one marks it and every older one, and **Mark all seen**
clears the list. A notice that came after an Inbox row needing a look stays until you mark that
row seen.

A few notices carry a button:

| Notice | Button |
| --- | --- |
| herd's supervisor suggests a command | **Copy** puts it on your clipboard; herd never runs it. A `herd spawn PLAN/KEY` line also has **Start it**, the start form filled for that item. |
| An item had the review rounds `[reviews]` allows | **Start a reviewer** starts one on the head the notice names, as `review.start`. herd refuses it once that head moved or got a verdict. |
| An issue handed to herd lists no acceptance criteria | **Open the issue ↗** and **Start it anyway**. |
| A lane meets its [grade](../reference/profile.md#grades) bar | A button such as **Set docs Dark until 18:00**, as `herd lane docs dark --until 18:00`. |

Cards from the supervisor start "herd's supervisor:". After it was on shift, one card starting
"While you were away, herd's supervisor woke…" sums the shift up. It shows the first time you come
back: you open the board, return to its tab, or click, type or scroll in it.

Below the notices are three lists:

- **Decided without you** shows what the supervisor ran on shift without your click in the last
  24 hours, newest first. Each row has **Undo**, says it is undone, or says why it can't be undone.
  It shows while the supervisor is on shift, or while the list has rows.
- **Safe to close** lists sessions whose item is done or closed, and finished routines. **Close**,
  then **Confirm close**.
- **Orphans** lists plan items with an open PR and no session. **Start a session** opens a
  worktree on the PR's branch with an agent to review it.

### The merge runway and your plans

On the right, **Merge runway** shows the four open PRs closest to merging, each with four lights
(CI, review, base branch, threads) and the reason in words. When a live herd session holds the PR,
its button nudges the agent (**Fix CI**, **Rebase** or **Address comments**); otherwise **Open ↗**
goes to GitHub. herd merges only in the repositories your `[merge]` names
([Merge a ready PR](agents.md#merge-a-ready-pr)); anywhere else you merge on GitHub. Below the
runway, **Plans** shows each plan's progress.

## The Floor: every pane

The Floor is the live picture of herdr: every pane in every workspace, as a tile coloured by what
it needs. Use it to see at a glance who works, who is stuck and what can close.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../images/board-floor-dark.webp">
  <img alt="The Floor: agent tiles grouped by workspace and tab, coloured by state, with a session's panel open on the right." src="../images/board-floor-light.webp" width="100%">
</picture>

Click a tile to open its [panel](#the-session-panel) on the right. Double-click it to bring the
pane to the front in herdr.

### Tiles

A tile's colour is its state, and **Needs me first** sorts by it:

| State | The tile says | When |
| --- | --- | --- |
| Failing | Lost, CI failing | herd lost the pane, or the PR's CI fails. |
| Waiting on you | Asked you, Blocked, Check it, Needs you | It has a row in the Inbox, or is blocked. |
| Working | Starting, Working | Mid-turn, or started and waiting for its contract. |
| Resting | Ready, In review, Turn done | Its PR is open (Ready once CI is green and it's approved), or its turn is done. |
| Safe to close | Safe to close | Its work is done or its PR merged. |
| Quiet | Stale, Unknown, Idle, Resting, Not herd's | Stale, no status from herdr, idle, or an agent herd didn't start. |

A tile shows the session's name (★ when pinned), its state and what it's doing, its role and
harness, its PR's four lights, and how long it has been that way. A strip shows the last six hours
in five-minute steps: marks above the line for your replies and messages, bars below it for the
agent's turns, and diamonds for herd's nudges.

Agents herd didn't start get tiles marked "not herd's". herd may bring them forward and move them,
but never reads, types into or closes them, unless you [adopt one](#adopt-an-agent). Plain shells
show only on the Map. If another herd
acts on this herdr, or your profile watches no herdr, the Floor says so.

### Filter, group and save a view

The chips pick what to show: **Everything**, **Needs me** (waiting on you or failing), one per
plan, **Mine, not herd's**, **Safe to close**, and your saved views (**×** removes one). The filter
box matches sessions, PRs and tickets; <kbd>/</kbd> jumps to it.

| Control | Choices |
| --- | --- |
| Group | Workspace › tab, Plan, State, None |
| Sort | Needs me first, Quiet longest, Name, Pane order, My order |
| Layout | Tiles, Rows, Map |

Each group folds. Drag a tile onto another in its group to set your own order: Sort switches to
**My order**, which herd keeps for this computer. Grouped by tab, a tile dropped on another tab's
group moves the pane there in herdr, below that tab's last pane.

**+ Save this view** keeps the chip, filter, grouping, sort and layout under a name, up to 30 views.
herd keeps your views, pins and order in its board settings for this computer, not in the browser.

### Arrange panes on the Map

The Map draws each tab the way herdr has it, with the real splits and sizes, shells included. It
always groups by tab, and Sort rests while it's open. On it you change herdr's layout:

| Drag | Does |
| --- | --- |
| A divider | Resizes the split, between 10 and 90 percent. Some splits can't be resized. |
| A pane onto a pane in the same tab | Swaps them. |
| A pane onto a pane in another tab | Splits beside it, right or down depending on where you drop. |
| A pane onto a tab's box | Moves it below that tab's last pane. |

Panes move only within their workspace, and never into a zoomed tab. If herdr refuses a change,
the Map puts the pane back and says why.

### The session panel

The panel is everything about one session. Its top line gives where the pane is, the harness,
role and permission mode, and whether messages reach it by hook or are typed. Then come a small map
of its tab, its state in a sentence, its PR, and the six-hour strip.

A few lines show when they apply:

- **Guarded** (herd asks before it acts on it), **Held by you** (with how many acts herd parked),
  or **Held by herd** (herdr restored it outside its sandbox).
- The latest answer of the [judge](agents.md#a-judge-before-continue) about a worker: done,
  continue, needs you or blocked, when, and why, or that it gave no answer.
- **Kept in its sandbox**, with the lane and light, when its last start ran in a sandbox
  ([Sandbox](../reference/profile.md#sandbox)). Its restarts keep it there until it exits or you
  take it over.

**Its last words** shows the end of its terminal. **Watch live** opens
[the live view](#the-live-view) over the page.

| Button | Does |
| --- | --- |
| **Send reply** | Gives your text to the agent once the pane rests, typed or through its hooks. <kbd>⌘</kbd> <kbd>Enter</kbd> sends too. |
| **Open pane** | Brings the pane to the front in herdr. |
| **Adopt…** | Only for an agent herd didn't start: makes it herd's planner, worker or desk where it runs ([below](#adopt-an-agent)). |
| **Take over** | Holds the session for you ([below](#take-over-a-session-and-hand-it-back)). |
| **Ask first** | Guards the session: everything herd would do to it waits for your click. Press it again to let herd act at its levels. |
| **Nudge ▾** | **Continue**, **Ask for the report**, and with a PR **Fix CI**, **Fix the conflict**, **Answer review comments**. |
| **Move to tab ▾** | Moves the pane to another tab of its workspace. |
| **Pin** | Puts the tile first under **Needs me first**. |
| **Close** | **Confirm close** closes the agent. **Force close** closes the pane at once, even mid-turn, as `herd close --force` does: unsaved work in the pane is lost. The worktree stays. |

Below the buttons are the pages the session published (**Artifacts**) and its recent
**Commands**. With nothing selected the panel says "Nothing selected".

### The live view

The live view shows the agent's terminal as herdr draws it, as it changes: colours, the cursor and
every redraw. herd shows only the panes of agents it started. It shows what fits on the pane's
screen, with no scrollback.

The view is read-only until you hold the session:

| Button | Does |
| --- | --- |
| **Take over** | Takes the session over and gives the view the keyboard. |
| **Type here** | While you hold the session, every key and paste goes to the pane through herdr. A paste is at most 64 KB. |
| **Let go** | Your keys stop going to the pane. You still hold the session. |
| **Hand back** | Hands the session back, with the note in the panel's box if you wrote one. |
| **Open again** | Reopens the view after it closed. |
| **Close** | Closes the view. <kbd>Esc</kbd> does too, while you aren't typing. |

While the view has the keyboard, <kbd>Ctrl</kbd> <kbd>K</kbd>, <kbd>/</kbd> and <kbd>Esc</kbd> go
to the agent, not the board. Only one keyboard reaches a pane at a time: if another takes the pane
in herdr, the view stops typing and says so. A hand back from anywhere, your shell or the herdr
plugin too, ends the view's keyboard within a second.

Closing the view or picking another tile lets go too, and herd never keeps what you type. While
the view types, the pane keeps the view's size, which can be a cell or two bigger than herdr's;
herdr gives it back when you let go. Only the board you signed in to opens a live view.

### Take over a session and hand it back

When you want to work in an agent's pane yourself, press **Take over** in its panel. herd holds
the session for you and opens the live view. **Ask first** is the lighter step: herd still acts,
but only at your click.

```mermaid
stateDiagram-v2
    Free --> Guarded: Ask first
    Guarded --> Free: Ask first again
    Free --> Held: Take over
    Guarded --> Held: Take over
    Held --> Free: Hand back
    Held --> Guarded: Hand back if it was guarded
```

While you hold it:

- herd types nothing into the session. The nudges, wakes and closes it would send are parked as
  refused with the reason `held`, and the panel counts them ("Held by you for 5 min. herd parked 2
  acts"). Cards that waited for the session are parked too.
- herd asks no judge about it, and the supervisor leaves the session and its item alone.
- Its item is forced Lit, so a dim or dark lane runs nothing on it by itself. The item's panel
  lists the hold ("made by you, by taking over its session").
- **Send reply**, **Nudge** and **Close** are off. Press **Type here** in the live view to type
  from the board, or type in the pane itself.

When you are done, write a note in the panel's box if you want one, and press **Hand back**. herd
gives your note as the session's next message once the pane rests, through its hooks or typed.
Then it weighs each act it parked anew, as if filed now; nothing runs as it was parked. One that
went stale is dropped with a reason, such as its item being done or its PR's head having moved.

What happens to the rest is your `[hand_back] parked` setting in `policy.toml`
([profile.md](../reference/profile.md#hand_back)):

| `parked` | The parked acts |
| --- | --- |
| `cards`, the default | Each comes back as a card in your Inbox that waits for your click, even at `auto`. Nothing is typed after your note until you approve. |
| `type` | Each comes back at today's levels, so one at `auto` is typed after your note by itself. Setting this waits for your approval. |
| `drop` | Nothing comes back. Your note is all the session gets. |

The session goes back to the mode it had, and the hold your take over put on its item comes off.
Any other hold stays.

herd holds a session itself when herdr restored it outside its sandbox ("Held by herd"). That hold
doesn't force the item Lit, and the session's restart starts it in its sandbox again. **Hand back**
ends herd's hold instead and leaves the agent running as herdr restored it.

From a terminal, `herd take-over`, `herd hand-back` and `herd guard` do the same
([cli.md](../reference/cli.md)); a hand back from a terminal waits for your approval on the board.
In herdr, herd's plugin takes over the focused pane's session ([herd in herdr](#herd-in-herdr)).

### Adopt an agent

An agent you started yourself, outside herd, can become herd's planner, worker or desk where it
runs. Nothing restarts. Select its tile, press **Adopt…** in the panel and pick a role:

| Role | Then pick |
| --- | --- |
| **Planner** | A plan with no live planner. |
| **Worker** | An item that isn't done or closed and has no live worker. An item in a dim or dark lane isn't offered: its worker starts in the lane's sandbox, so start a new one with `herd spawn`. |
| **The desk** | Nothing more. It's offered while no desk herd started is live. |

The menu offers only the roles the agent's harness lists. A Claude agent can take any of the
three. Codex, Cursor and Pi agents can only be workers.

herd types only into agents herdr lists by name. An agent herdr lists without a name gets the
name herd gives that role when it starts one, such as `docs-refresh-plan` or `desk`, before
anything else happens. If herdr won't rename it, the adoption fails and nothing changes.

Once adopted, the agent keeps its name and its tile is herd's. herd acts on it as on any session
it started: it can type into it, nudge it and close it. A todo item moves to running. Once the pane rests,
herd types one line into it: "Run `herd contract` and follow it."

A shell can ask for an adoption too, and so can a planner you started yourself when it registers
its plan. The request waits on Home as an approval that names the agent, its pane and the role.
Approving it takes a second step, **Yes, approve**, and herd checks everything again first. The
request expires after 10 minutes, and once you approve it, a notice says the agent was adopted.

## Plans

Plans shows each plan as a line, so you can follow a piece of work from its first item to its
last. Each item is a station coloured by its state, with a dot riding on it while a session works
on it. Done items fold into one run that you can unfold.

The stamp counts your plans, their items, how many are done and how many can start now. Each line
names the plan, how many of its items are done, and its planner with its state, or "no planner".
**Items** under a line lists them.

| On a plan's line | Does |
| --- | --- |
| **Start a session** | Opens [the start form](#start-a-session) for the plan. |
| **Start a planner** | Shows while the plan has no live planner. |
| **Add an item** | A form for the key, title, kind, repository, dependencies and a note, plus the harness, permission mode and model its worker starts with when herd starts it itself (`herd item add`). |
| **Refresh from the forge** | Reads the plan's PRs from GitHub now, as `herd refresh` does. |
| **All items** | Opens the [table of items](#all-items). |

An item's kind decides when it's done: a `pr` when its PR merges, a `direct` item when its commit
lands on main, `research` when you accept its report, and a `task` when you mark it done.

**New plan** registers a plan, as `herd register PLAN --create` does: give it an id and, if you
like, a title. With **then start its planner** ticked, the start form opens next for the plan's
planner. **Checks, review and threads: PRs** links to [PRs](#prs).

### An item's panel

Click a station to open the item's panel. It holds the item's facts, its PR, the reports agents
filed, its commands and its events.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../images/board-item-dark.webp">
  <img alt="A plan's line of stations with one item open in its panel: its facts, PR lights, tools and events." src="../images/board-item-light.webp" width="100%">
</picture>

The facts are the plan, when it's done, its repository, ticket, branch, PR, head, what landed,
its verdict, dependencies, whether it can start, its session and incidents, its note, and its lane
and light. Its PR line shows the four lights and links to the PR on the PRs screen.

**Start a session** opens the start form for the item, and **Open its session** selects its live
session on the Floor. **Hide** closes the panel and leaves the item as it is. Under the buttons
are its tools:

| Tool | Does |
| --- | --- |
| **Edit** | Changes the title, repository, ticket, branch, PR number, the harness, permission mode and model its worker starts with, and its dependencies (untick one to drop it, type keys to add some). Only the fields you change are sent. If one changed meanwhile, the form says so and **Save** becomes **Save anyway**. `herd item set` does the same. |
| **Contract** | Shows, read only, the contract its live worker got, or what a worker or a reviewer would get if one started now (`herd contract`). |
| **Merge…** | On a ready item with a PR. **Check merge** runs every check herd runs before a merge and merges nothing (`herd merge --dry-run`). It says how herd would merge, through the queue or directly, or why it would refuse. When it passes, **Merge** sends the merge on that head. |
| **Force Lit…** | Asks why, then forces the item Lit at once (`herd item lit --reason`). |
| **Verdict…** | Gives your verdict, merge or fix, on the item's head, with an optional note (`herd item verdict`). A counted fix sends a ready item back to draft. |
| **Refresh from the forge** | Reads the item's PR from GitHub now. |

A merge check reads the approved `policy.toml`, the one herd runs on, so a repository you just
added to `[merge]` shows once you approve the change. If the head moved since the check, herd
refuses the merge. **Start a session** and `herd spawn` don't read the harness, permission mode or
model set on the item: they start with what you pick.

**Close item** closes an item herd will never finish, such as one whose plan note went away. It
asks why (you may leave it empty), and **Close the item** closes it at once, with no undo. It's
greyed out while a session works on the item, and if other items depend on it, the message names
them. `herd item close` does the same ([data.md](../reference/data.md#closing-an-item)).

### Forced Lit and its holds

If your `policy.toml` has [lanes](configuring.md#lanes), the panel says which lane the item is in,
the lane's light and why. An item can be forced Lit by one or more holds, whatever its lane's
light. The panel lists them under **Forced Lit**, each with its reason, who made it and when:

| Hold | Made when |
| --- | --- |
| Move | A change that isn't yours on the board moved the item into a lane. |
| Hard stop | Its PR changed a file of `[hard_stops]`. |
| Band | Its PR went past its lane's band: a label above it, or more files or lines than it takes. |
| Breaker | A [breaker](agents.md#breakers) tripped on the item. |
| Budget | Its sessions spent another whole `[budget] item`. |
| Force | A `lit.force`: yours from **Force Lit…**, or a shell's or a session's, one hold each. |
| Take over | You took over one of its sessions. Handing it back lifts this hold. |

**Clear** on a hold lifts that one; the button at the top (**Clear forced Lit**, or **Clear all 2
holds**) lifts them all. The lane's light applies again once the last hold is gone. While a
breaker, a band, a hard stop or a `lit.force` holds the item, herd refuses every merge of it,
yours too.

A clear lifts the holds as you see them. If one changed meanwhile, herd clears nothing and shows the
panel anew, and a hold made since stays. When a shell or a session asks to clear an item, the
request waits in the Inbox and lists every hold it would lift; approving lifts those and no other.

### All items

**All items** turns the lines into one table you can search (<kbd>/</kbd>, and <kbd>Esc</kbd> to
clear) and group **By plan**, **By need** or **By repo**. The columns are the key, title, when it's
done, its state, repository, PR or branch, session and last update, with **Start a session** on
each row. Grouped by need, the items fall under Needs you, Waiting on checks or review, In
progress, and Finished. An item in a lane shows the lane and its light beside its title.

## PRs

PRs shows your open pull requests as herd last read them from GitHub, so you can see what each one
needs and act on it. The stamp counts open PRs, those that need action, are ready, wait on review,
are drafts and merged this week, and when herd last read GitHub.

Group them by **What they need** (Needs action, Ready to merge, Waiting on review, Drafts),
**Repository** or **Plan**, and search titles, tickets and branches (<kbd>/</kbd>). Each row
shows the title, repository and number, ticket, branch and size, the four lights with the reason
in words, its item, its session, and how long ago it changed.

- If a live session holds the PR, one button per need nudges its agent: **Fix CI**, **Rebase** or
  **Address comments**. **Start waits** or **Nudge waits** means a card for it already waits on
  Home.
- If no session holds it, pick a task (**Fix CI**, **Rebase**, **Comments**, **Review**) and press
  **Start a session**. herd makes a worktree on the PR's branch and starts an agent there.
- A PR of a ready item has **Merge…**, which opens the item's panel with its merge check.
- **Refresh from the forge** reads the PR now, and **GitHub ↗** opens it. Reviewing and
  commenting happen on GitHub.

**Merged this week** folds the PRs that merged lately. If GitHub is off, the screen says to set
`[forge]` in `profile.toml` and approve the change.

## Library

The Library collects the HTML pages agents published with `artifacts`: plans, reports, reviews and
the like. Use it to read them and to leave comments the session that made them will get.

The stamp counts the pages, how many come from open sessions, and how many changed in the last day.
Filter by category or **Open sessions**, search titles, descriptions and sessions (<kbd>/</kbd>),
sort (Newest, Oldest, Recently created, Title, Category, Open sessions first), and show them as
**Cards** with a preview or as a **List**. Each page shows its version and who made it, such as
`v3 by Claude 0b5c1a2f`, and links to its session, or offers **Copy resume** once that session has
closed.

Click a title to read the page right there, or **Open in new tab**. Beside the page, **Made by**
gives the harness and session, with **Open session panel**, and the page's comments and links.

Under a page you can leave a comment for the session that made it. herd shows the thread as plain
text and never puts it in the page. Once you stop commenting for 30 seconds, herd sends your new
comments to the session as one message, with the page's folder; if you keep going, it sends what it
has 5 minutes after the first. Each comment says whether it waits to send, was sent, or wasn't
sent, such as when the session has closed.

Comments belong to the page, not its name: a page made again under the name of one you threw away
starts with no comments. If the `artifacts` command prints links on another port than herd serves
pages on, the Library warns that those links won't open here: set `serve.port` in the artifacts
config to the port it names.

## Activity

Activity is herd's record: what happened, who did it, and what it cost. It has four tabs:

| Tab | Shows |
| --- | --- |
| **Stories** | One entry per outcome, with what led to it. A tally counts what herd did on its own today, what waits for you, what was held back or refused today, and PRs merged this week. Each story has **Details**, and **In the Inbox** while it waits for you. |
| **Events** | Every event as a sentence, newest first, filtered by session and kind. **Load older** reads 200 more. |
| **Commands** | The newest 200 commands, filtered by status, with each one's kind, target, status, level, who asked, when, expiry and result. |
| **Costs** | What herd's sessions spent ([below](#costs)). |

**Plan** filters Stories and Events. **Who** (Everyone, herd on its own, You, Agents) filters
Stories, Events and Commands.

### Costs

Costs shows what herd's sessions spent, read from their own transcripts and priced with your
[`[prices]`](../reference/profile.md#transcripts-and-prices). A tally gives today's spend, against
your total budget when you have one, the spend in all, lanes over budget and sessions not counted.
Tables break it down by lane, role, plan and item, and give each model's tokens and cost.

- A lane with a budget shows where it stands: near it from `warn_percent`, over it once new work
  there waits until midnight.
- With a budget per item, each item shows where herd holds it next, or that it is held until you
  lift the hold on its panel.
- herd's own calls are the roles **judge (herd's own)** and **supervisor (herd's own)**, with what
  their program reported.
- A model with no price says **no price** and counts nothing. So does a session under
  **Not counted**, with why: no transcript yet, a file herd can't read, or a harness it doesn't read.

With no `[transcripts]` folder herd counts only its own calls, and with nothing counted the tab
says how to start.

## Settings

Settings is your profile, from the browser: what herd may do, where, and when. Every change shows
you what it does before it's written, and anything that gives herd more room waits for your
approval.

| Section | What's in it |
| --- | --- |
| [Get started](#get-started) | Every capability herd has, and turning it on |
| [Autopilot](#autopilot) | Pause, levels, lanes, merging, the supervisor, the away window, hand back |
| [Profile files](#profile-files) | `profile.toml`, `policy.toml`, `rules.toml` and the harness manifests, in an editor |
| [Repositories](#repositories) | Which repositories this computer shows |
| [Floor and panes](#floor-and-panes) | The Floor's settings, saved views, tidying herd's panes |
| [Rescues](#rescues) | What cleanup kept of removed worktrees |

On a wide screen, the list on the left also shows the parts of the section you're in; click one to
jump there. Each part has its own address, such as `#settings&s=auto&at=merging`, and the command
bar has an entry for each.

### Get started

Most of what herd does stays off until your profile turns it on. **Get started** lists every
capability with its state, and how many are on:

| State | Means |
| --- | --- |
| off | Your profile doesn't have it. |
| not approved | It's on only in a change that waits for your approval, so herd runs without it. The change may be an agent's: the row says so, and **Review the change** takes you to it. |
| on | herd runs with it. |

The capabilities come in three groups:

| Group | Capabilities |
| --- | --- |
| Connect: what herd reads, and where it tells you | Connect GitHub (`[forge]`), Hand issues to herd (`[intake]`), Get notices elsewhere (`[notices]`) |
| Let herd do more | Add a first lane, Let herd merge (`[merge]`), Review each ready head (`[reviews]`), Clean up finished work (`[cleanup]`), Start ready work (`[dispatch]`), A supervisor, A judge for stuck workers, An away window (`[away]`), Presets |
| Guard rails: limits that hold whatever the levels say | Budgets, Backpressure, Breakers, Hard stops, Deny list, Caps, Grades, Band labels |

A small table has a form. **Turn on** (or **Change**) opens it filled from the copy you approved,
and **Check** sends it as one change. One that needs more, such as the supervisor, the judge,
budgets, caps, grades or presets, has **Insert example**: it opens the file under
[Profile files](#profile-files) with an example at the end, unsaved, for you to edit. Once a
capability is on, **Where it lives** jumps to the part of Settings that manages it, when it has
one.

**Add a lane** asks for a name, what the lane covers (a repository, a plan, a kind of item, or
every item), its lights, the most hours a switch may last (8 to start), shadow, and whether it
merges by itself while dark. Its lights are one of two styles:

| Style | Dim | Dark |
| --- | --- | --- |
| Careful | Continue a stopped worker at your click. | Continue it, fix CI and wake it by itself. |
| Hands off | The nudges at your click. | Every nudge, wakes and closing finished sessions by themselves. |

A new lane waits for your approval and starts Lit: nothing changes until you switch it Dim or Dark
under [Lanes](#lanes). Dim and dark need a `[sandbox] gh_token`
([A sandbox for dim and dark lanes](configuring.md#a-sandbox-for-dim-and-dark-lanes)). **What's
new** heads the section, with **Mark as read**.

### Save a change to your profile

Nothing changes when you pick a value or press **Check**. herd checks the change first and shows a
card: what it does, each change marked **applies at once** or **waits for approval**, and
**Diff against the approved copy**.

```mermaid
flowchart LR
    pick["Pick or type a change"] --> check[Check]
    check --> loosen{"Does it loosen?"}
    loosen -- no --> now["Save, applies at once"]
    loosen -- yes --> wait["Save, waits for you"]
    wait --> ok[Approve]
    ok --> runs["herd runs on it"]
    now --> runs
```

**Save** writes the file in your profile directory, keeping its comments. A change that only
tightens, or touches nothing herd decides with, applies at once. One that loosens waits, and the
button reads **Save, then approve**: herd keeps running on the copy you approved until you press
**Approve** on the card (it asks first), next to **Review the diff** and **Dismiss**.

A file can already hold a change that waits, such as an agent's. Yours is weighed apart: when it
only tightens, it applies at once and the other keeps waiting. The card lists that change apart
("Already waiting in `policy.toml`, not from this change"), never as yours, so read its diff
before you approve it. When your change touches a key the waiting one also changes, or loosens, it
waits with it, marked **waits with the rest of the file**, and one approval covers both.

### Autopilot

Autopilot is where you decide how much herd does by itself: its levels, its lanes and when they
open, who merges, the supervisor and the away window.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../images/board-autopilot-dark.webp">
  <img alt="Autopilot in Settings: each kind of command with its level, and the lanes switchboard with Lit, Dim and Dark." src="../images/board-autopilot-light.webp" width="100%">
</picture>

Its parts, each with its own address (`#settings&s=auto&at=PART`):

| Part | `at=` | Sets |
| --- | --- | --- |
| [Pause](#pause) | `pause` | herd running or paused |
| [What herd may do alone](#what-herd-may-do-alone) | `levels` | The level of each kind of command |
| [Lanes](#lanes) | `lanes` | Each lane's light now, presets, schedules |
| [Lane tables](#lane-tables) | `lane-tables` | What Dim and Dark raise in each lane |
| [Merging](#merging-and-who-merges-by-itself) | `merging` | Where herd may merge |
| [Who merges by itself](#merging-and-who-merges-by-itself) | `who-merges` | Where a merge needs no click, read only |
| [Reviews and cleanup](#reviews-cleanup-and-hand-back) | `reviews` | `[reviews]` and `[cleanup]` on or off |
| [Notices](#notices) | `notices` | The program notices go to |
| [Supervisor](#supervisor) | `supervisor` | Off, On call or On shift |
| [Away window](#away-window) | `away` | What runs on its own until you're back |
| [Hand back](#reviews-cleanup-and-hand-back) | `hand-back` | What happens to acts parked while you held a session |
| Profile changes waiting | `pending` | Every change that waits for your approval |

#### Pause

Pausing stops every action at once ([what pause does](concepts.md#pause)). Press **Pause herd**
here, use the switch in the live dot's menu, or the command bar. **Resume** asks you to confirm,
because resuming approves nothing that waits.

#### What herd may do alone

Each kind of command has a level, shown on a scale:

| Level | In `policy.toml` | Means |
| --- | --- | --- |
| off | `off` | Never made. |
| watch | `observe` | Recorded as what herd would have done, not shown. |
| hint | `suggest` | Shown; you act yourself. |
| click | `click` | Shown with **Approve**. |
| auto | `auto` | Runs on its own. |

Each row says where its level comes from now, such as a grant or a cap. Click a kind's name to see
how herd decides it, layer by layer. Its select sets the level in `policy.toml`, up to the kind's
ceiling: a lower level applies at once, a higher one waits for your approval. **see what it did**
opens Activity.

#### Lanes

If your `policy.toml` has [lanes](configuring.md#lanes), Lanes shows them as a switchboard. Each
row has the lane's light now, what it covers, how long a switch may last, what Dim and Dark raise
there, its open items, and "sandbox off" when the lane says `sandbox = false`.

Set **Until**, then click **Dim** or **Dark** on a lane: herd raises what that light's table says
for the lane's items until then, never past the lane's own hours. Set **From** as well and the
switch starts then instead of now. **Lit** turns the lane back up at once and cancels its later
start. A light with no table in `policy.toml` is greyed out.

A lane with a schedule shows its next opening, and herd tells you each time one opens. **Skip next**
skips the next opening, and **Lit, skip next** ends the lane's switch and skips the next opening
in one click. An opening never replaces a switch of yours, and nothing opens while herd is paused.

The presets row sets several lanes in one click: **Today** turns every lane Lit, and each preset of
your `[presets]` sets the lights it names, for its own length or until **Until**. Hover a preset to
see what it sets. Caps, the deny list, pause, hard stops and items forced Lit still hold.

From a terminal, `herd lights` (or `herd lane`) does the same:

```sh
herd lights docs dark --until 07:00     # a switch until 07:00
herd lights docs lit --skip-next        # Lit, skip next
herd lights docs skip                   # skip the next opening
herd lights --preset night              # a preset; --preset today turns every lane Lit
```

From a terminal or a session, a light turned down waits for your approval in the Inbox; turning
lanes Lit and a skip apply at once.

<details>
<summary>Backpressure, budgets, grades and shadow on the lanes</summary>

- With [`[backpressure]`](configuring.md#review-backpressure), a dim or dark lane stops starting
  new work by itself while too much waits for your review. Those starts wait in the Inbox, and the
  banner says so.
- With a [`[budget]`](../reference/profile.md#budget), a lane stops starting new work by itself,
  in any light, once its sessions spent the day's budget. herd tells you once when the lane nears
  it and once when it's spent, and those starts wait until midnight. A `total` budget does the same
  for all lanes at once, and a budget per `item` holds an item Lit each time it spends that much
  more.
- With [`[grades]`](../reference/profile.md#grades), each lane shows its grade over its last runs:
  how many passed independent review, the false positives and reverts, your overrides, and whether
  that meets the bar. A switched lane that falls below the bar is set Lit by herd, with a notice. A
  lane that meets it gets a notice with a button that sets the light it earned; only you set a
  light darker ([Earn a darker light](configuring.md#earn-a-darker-light)).
- A lane in [shadow](../reference/profile.md#shadow) records, until it's dark, what dark would
  have run. Its row shows how many of its latest commands that was, and what you did with them.

</details>

With no lanes yet, the part says "No lane is switched on yet." with **Add a lane** and
**Lane tables**.

#### Lane tables

Lane tables shows each lane's Dim and Dark tables: a level (click or auto) per kind, **×** to take
one out, and **add a kind…**. Each lane also has **Auto-merge in this lane**, which sets
`pr.merge` to `auto` in its Dark table, its **Shadow** and **Sandbox** switches, its most hours a
switch, and its schedule (**Add a schedule**, **Change schedule** or **Remove**: the days, from and
until, the light and the time zone).

**Delete lane** takes a lane out, and **Add another lane** opens the same form as Get started.
herd shows each change first. Deleting the last lanes of the file applies at once; taking out one
in the middle waits for your approval.

#### Merging and who merges by itself

**Merging** edits the two lists of `[merge]`: repositories herd merges through their merge queue,
and those it merges directly. Type `owner/name` and **Add**; **×** takes one out. Adding waits for
your approval, and taking out applies at once.

**Who merges by itself** reads the approved `policy.toml` and says where herd merges a ready PR
without your click. It gives `pr.merge` in `[levels]` first, then for each lane whether its Dim or
Dark table raises `pr.merge` to auto, which repositories of `[merge]` it covers, whether the
`[grades]` audit still holds its merges for your click, and whether it merges by itself right now.
No merge runs by itself while a hard stop is in play, you hold the session, or a hold keeps the
item Lit.

#### Reviews, cleanup and hand back

Two switches turn `[reviews]` and `[cleanup]` on and off. With reviews, herd starts a reviewer
each time a head passes the ready gate with no verdict yet. With cleanup, herd closes a finished
worker's session, then removes its worktree once it is merged, clean and pushed, keeping a
[rescue](#rescues) first. Turning one on waits for your approval; off applies at once.

The **Hand back** select there sets `[hand_back] parked` to `cards`, `type` or `drop`
([what each does](#take-over-a-session-and-hand-it-back)), and the Hand back part below explains
the one herd runs with. `type` waits for your approval; `cards` and `drop` apply at once.

#### Notices

Notices sets the program `[notices]` in `profile.toml` gives each notice to: an absolute path and
its arguments, run without a shell. Type it and press **Check**. A new program waits for your
approval; removing it applies at once. To get notices on your phone, see
[`[notices]`](../reference/profile.md#notices).

#### Supervisor

Supervisor switches the program in `rules.toml` that herd wakes when something may need you
([A supervisor on call](agents.md#a-supervisor-on-call)):

| Mode | What it does |
| --- | --- |
| **Off** | herd wakes no supervisor. Applies at once. |
| **On call** | Woken by a question, a breaker, idle ready work or a long-waiting PR. It posts cards only. |
| **On shift** | It also starts ready work, stops or restarts a session, nudges a worker or holds an item Lit, within your levels ([On shift](agents.md#on-shift)). Never a merge, an approval or anything that loosens. |

**On call** and **On shift** need a `[supervisor]` you approved; without one they are greyed out
and **Set up the supervisor** opens its row in Get started. Pick **For** (no end, 1 to 12 hours,
or 1 day) before you switch up, and herd puts it back in its current mode after. The line beside it
shows today's wakes and cost against its budget, and when a switch with an end goes back.

From a terminal: `herd supervisor on-shift`, `herd supervisor on-call`, `herd supervisor off`, and
`herd supervisor on-shift --for 8h` (or `--until 07:00`). From a terminal or a session, a higher
mode waits for your approval in the Inbox; a lower one applies at once.

#### Away window

An away window lets the kinds under `[away]` in `policy.toml` run on their own until you're back.
The form lists those kinds. Set **Until**, tick **also start new work** if you want it, and press
**Start away window**. It lasts at most `max_hours`, and caps, the deny list and pause still
apply.

**End now** ends the window. **Live grants** lists each grant with **Revoke**; a lane's switch is
listed with them, where **End now** leaves it on and **Revoke** ends it.

When a window ends, what herd hadn't done yet waits for you. A command herd approved by itself
inside the window and hasn't acted on comes back to the Inbox with an approve button, saying why:
"herd asks, because its level fell from auto to click before herd acted: the away window that
raised it has ended". The same goes for a lane's switch that ends or that you revoke, and for an
item you force Lit.

From a terminal: `herd away --until 18:30`, `herd away --for 90m`, and `herd away --end`
([Step away for an afternoon](configuring.md#step-away-for-an-afternoon)).

### Profile files

Profile files edits `profile.toml`, `policy.toml`, `rules.toml` and the harness manifests as text.
Pick a file, change it and press **Check**: herd lists what it wouldn't load, by line (click one to
jump there), and what each change does. **Save** writes it the same way as any
[change](#save-a-change-to-your-profile), and **Revert** drops your edits.

If the file changed since you opened it, nothing is written. **Load the new version** drops your
changes, and **Keep my text** checks yours against the new version. Templates are edited in the
profile directory ([Configure herd](configuring.md)).

### Repositories

Repositories lists every repository herd knows, by owner, each with a switch, plus **Show all** and
**Hide all**. A hidden repository's items, Inbox rows and PRs leave the board on this computer;
its sessions stay on the Floor.

### Floor and panes

Floor and panes holds the Floor's grouping, sort and layout, your pinned tiles, and **Close a
worker's pane when its PR merges** (the level of `close.done`). **Saved views** lists your views
(up to 30) with **Delete**.

**Tidy herd's panes** regroups herd's own planner, worker and reviewer panes in herdr: one tab per
plan, the planner first. **Preview** shows the moves and changes nothing; **Apply** makes them, as
`herd layout tidy` does. Panes herd didn't start, your desk and routines stay where they are.

### Rescues

Before cleanup removes a worktree, herd keeps a rescue: a ref on its head, so its commits stay, and
a copy of its ignored files. Rescues lists them, newest first, with the item, head, how many files
it kept, when it was made and when herd drops it (after `[cleanup] rescue_days`). Each has two
commands to **Copy** into a shell: one makes a branch on the kept head, the other copies the files
back into a worktree.

## Approve a profile change

When a profile file changes in a way that gives herd more room, herd keeps running on the copy you
last approved and puts **Profile changes** in your Inbox. Press **Review** to see each changed file
with its diff from that copy.

You approve all files or none:

1. Open the files you want to read. A bar counts how many you opened; opening them is optional.
2. To change a file first, press **Edit**. herd checks your version and points at any error by
   line, then **Approve with my changes** and **Yes, approve with my changes**. herd runs on your
   version and keeps the other for the record.
3. Otherwise press **Approve all files**, then **Yes, approve all**.

**Dismiss** drops the request; herd files a new one at its next start. Each file is tagged with
what it does and whether you edited it. If a file changes again while you look, herd files a new
request with the new version. A rule's program shows with its arguments, so you see exactly what
herd will run.

## A command's detail

Every **Details** link opens a command's own page. It says what the command does, its target, who
asked and through what, who approved it ("you, on the board" or herd by itself at `auto`), why,
when it was made and expires, and its result in full.

**Why this level** shows how herd decided the command's level, layer by layer, as it stored the
decision: with the lane of the command's item and the switch that raised it, when there was one.
**Approve**, **Do it now** and **Dismiss** are there while it waits for you, and the page lists
other commands waiting or running.

## Start a session

**Start a session** (on Plans, on an item, or at `#start`) opens a form with every setting in view:
role (worker, planner, desk or routine), plan, item, harness, permission mode, model, repository
and workspace, and for a routine its prompt template and folder. Tick **focus the new pane** or
**force (start even if one is live)** if you need them, then **Start**. **Clear** resets the form.

A link that opens the form (an item's **Start a session**, **Start a planner**, **Start it**) fills
its plan, item and role and resets every other field, so nothing of an earlier start carries over.
The harness, permission mode and model set on an item are not read here: pick them on the form.
The start runs at once, because you asked, unless herd is paused. For a session on a pull request,
start from [PRs](#prs) ([Work with agents](agents.md)).

## The command bar

The command bar reaches everything from the keyboard: sessions, actions, items, PRs, pages and
every screen. Press <kbd>⌘</kbd> <kbd>K</kbd> (<kbd>Ctrl</kbd> <kbd>K</kbd>) or **Do anything**,
then type part of a name.

It lists, in order:

- **Sessions**, those that need you first.
- **Actions** for the best match or the selected session: open its pane, **Reply to X…**, the five
  nudges, **Close X…** (it asks first), and **Pause herd…** or **Resume herd…**.
- **Plan items**, **Pull requests** and **Library** pages, while you type.
- **Screens**: every screen, every part of Settings, and "Set up:" for each capability.

| Key | Does |
| --- | --- |
| <kbd>↑</kbd> <kbd>↓</kbd> | Move |
| <kbd>Enter</kbd> | Open it: a session's panel, an item on Plans, a PR on GitHub, a page, a screen |
| <kbd>⌘</kbd> <kbd>Enter</kbd> | A session's pane in herdr; for an item or a PR, its session |
| <kbd>Esc</kbd> | Close, or go back a step |

Every action is a herd command, and herd says no where it would refuse.

> [!TIP]
> Type a part of Settings, such as "merging", to jump straight to it, or "set up" and a
> capability, such as "set up budgets", to open its row in Get started.

## Keyboard shortcuts

| Where | Key | Does |
| --- | --- | --- |
| Anywhere | <kbd>⌘</kbd> <kbd>K</kbd> or <kbd>Ctrl</kbd> <kbd>K</kbd> | Open or close the command bar |
| Anywhere | <kbd>/</kbd> | Jump to the screen's search box |
| Home | <kbd>j</kbd> / <kbd>k</kbd> | Next or previous row |
| Home | <kbd>a</kbd> | Approve the row |
| Home | <kbd>r</kbd> | Open the reply or message box |
| Home | <kbd>e</kbd> | Dismiss, or mark seen |
| Home | <kbd>Enter</kbd> | Press the row's first button |
| A reply box | <kbd>⌘</kbd> <kbd>Enter</kbd> or <kbd>Ctrl</kbd> <kbd>Enter</kbd> | Send, or hand back while you hold the session |
| Search on Plans, PRs or Library | <kbd>Esc</kbd> | Clear it |
| The live view | <kbd>Esc</kbd> | Close it, while you aren't typing |
| The command bar | <kbd>↑</kbd> <kbd>↓</kbd>, <kbd>Enter</kbd>, <kbd>⌘</kbd> <kbd>Enter</kbd>, <kbd>Esc</kbd> | Move, open, open its pane or session, go back |

The board's keys rest while you type in a box, and while the live view types into a pane.

## On a narrow screen

The board fits a narrow window or a phone-sized screen. The top bar scrolls sideways and keeps the
screen you're on in view, and the Inbox drops its key hint. On the Floor the panel sits below the
tiles and scrolls into view when you tap one. In Settings a **Go to** select replaces the list on
the left, and on Plans an item's panel moves above the lines.

The board answers only on this computer, though, so another device can't open it. To hear from
herd on your phone, give its notices to a program such as the ntfy example in
[`[notices]`](../reference/profile.md#notices).

## herd in herdr

herd comes with a plugin for herdr, so the next thing that needs you is one key away without
opening the board. It adds a sidebar pane that lists what waits for you, and actions you can bind
to keys. It talks to herd only through the `herd` command, as your shell does: it reads the board
with `herd board --json`, the board half of the
[read-only bridge](../reference/cli.md#6-the-read-only-bridge).

### What you need

- herdr 0.9.5 or newer on macOS, and your herd checkout on this Mac.
- [Bun](https://bun.sh). The plugin looks for Bun and `herd` on herdr's `PATH`, then in
  `~/.local/bin`, `~/.bun/bin`, `/opt/homebrew/bin` and `/usr/local/bin`.

### Set it up

1. From your herd checkout, link the plugin, then check that herdr lists its four actions:

   ```sh
   herdr plugin link "$PWD/extensions/herdr"
   herdr plugin action list --plugin herd
   ```

   Linking builds and starts nothing. herdr runs the plugin from your checkout, so pulling a newer
   herd updates it.

2. Bind the actions to keys in herdr's `config.toml`, picking keys your config leaves free.
3. Reload herdr's config (<kbd>prefix</kbd> <kbd>shift</kbd> <kbd>r</kbd>).

<details>
<summary>Example key bindings for herdr's <code>config.toml</code></summary>

```toml
[[keys.command]]
key = "prefix+i"
type = "plugin_action"
command = "herd.sidebar"
description = "herd: sidebar"

[[keys.command]]
key = "prefix+a"
type = "plugin_action"
command = "herd.next"
description = "herd: next that needs me"

[[keys.command]]
key = "prefix+shift+a"
type = "plugin_action"
command = "herd.approve"
description = "herd: approve the top card on the board"

[[keys.command]]
key = "prefix+t"
type = "plugin_action"
command = "herd.take-over"
description = "herd: take over this session"
```

</details>

`herdr plugin unlink herd` takes it out again.

### The sidebar

**herd: sidebar** opens a pane to the right of the focused one, or closes the one the workspace
has. It lists what waits for you in the Inbox's order: approvals, what herd left for you (blocked
agents first), suggestions, then agents that finished their turn. The top row, marked ▶, is the
next thing that needs you, and the list reads herd again every 3 seconds.

| Key | Does |
| --- | --- |
| <kbd>j</kbd> / <kbd>k</kbd> or the arrows | Move between rows |
| <kbd>Enter</kbd> | Bring the row's agent to the front |
| <kbd>a</kbd> | Open the board for an approval |
| <kbd>t</kbd>, then <kbd>y</kbd> | Take over the row's session |
| <kbd>r</kbd> | Read herd again |
| <kbd>q</kbd> | Close the sidebar |

### The actions

| Action | Does |
| --- | --- |
| **herd: next that needs me** | Brings the agent of the top row to the front and shows what it waits for. A row with no agent, such as a request to start a session, says so and stays on the board. |
| **herd: approve the top card on the board** | Opens the board with a fresh sign-in, on Home, whose Inbox starts with the same approval: press **Approve** there. |
| **herd: take over this session** | Takes over the session in the focused pane, as `herd take-over` does ([Take over a session and hand it back](#take-over-a-session-and-hand-it-back)). Hand it back on the board. |

The plugin approves nothing itself, because only you on the board can approve
([wire.md section 5](../reference/wire.md#5-actor-and-channel)), and no `herd` command can. Each
action reports how it went in a herdr notification, and `herdr plugin log list --plugin herd` keeps
the details.

herdr gives an action the id of the focused pane, and that id is how herd tells an agent's own
commands from yours. The plugin leaves it out when it runs `herd`, so herd hears your shell, not
the agent in that pane. [What herd doesn't do yet](limits.md#herd-in-herdr) lists what the plugin
can't do.

Next: [Work with agents](agents.md), for starting sessions, what agents are told, and how herd
nudges, reviews and merges their work.
