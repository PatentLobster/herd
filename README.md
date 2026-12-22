<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/header-dark.svg">
  <img alt="herd: keeps your coding agents moving, and tells you when one needs you" src="docs/images/header-light.svg" width="100%">
</picture>

<p align="center"><a href="docs/guide/getting-started.md">Get started</a> · <a href="docs/guide/concepts.md">How herd thinks</a> · <a href="docs/guide/board.md">The board</a> · <a href="docs/README.md">All the docs</a></p>

herd looks after the coding agents I run in [herdr](https://github.com/herdrdev/herdr). It starts
them, keeps track of what each one is doing, pokes them when CI goes red or a reviewer leaves
comments, and tells me when one of them actually needs me. Anything it wants to do to an agent goes
through a policy I wrote, and anything I haven't let it do on its own waits for me to click a button.

I built it because I'd become the glue between my own agents. When I went back through fifty days
of my sessions, I had pasted a worker's starting prompt 44 times, told planners "it merged, carry
on" by hand more times than I could count, and typed "address the PR comments" about fifty times.
That's herd's job now.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/board-tour-dark.webp">
  <img alt="A walk through the board: Home with what waits for you, the Floor with every herdr pane, a plan with its items, and the Autopilot settings" src="docs/images/board-tour-light.webp" width="100%">
</picture>
<p align="center"><sub>A walk through the board. All the data is made up: it comes from the board's dev server.</sub></p>

## What it does

You write a plan as a folder of Markdown notes, one note per piece of work, or hand herd a GitHub
issue with your label or a Linear issue. herd starts a planner for the plan, the planner asks for a
worker on each item, and each plan gets its own herdr tab with all of its agents in view.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/item-life-dark.svg">
  <img alt="The life of an item: a plan note, its planner, a worker, a pull request, nudges for CI, conflicts and reviews, your approval, the merge, and the session safe to close" src="docs/images/item-life-light.svg" width="100%">
</picture>

From then on herd watches. It knows which agents are working, which are resting, which are stuck on
a permission prompt and which have asked you something. It follows each item's pull request, and
when CI fails, the branch conflicts or a reviewer leaves comments, it nudges the worker, or asks you
first (the next section says when). When the pull request merges, the item is done and its session
is safe to close.

Around that loop, each one off until you switch it on:

- an independent reviewer for each ready head, who must show evidence for every "Done when" line;
- merging, or queueing, a ready pull request in the repositories you list;
- starting the next item when the pull request it waited for merges;
- closing finished sessions and removing their worktrees, keeping a rescue copy first;
- a judge that reads a stuck worker's screen before herd tells it to carry on;
- a cost ledger read from the agents' own transcripts, with budgets per lane, per item and per day;
- a [herdr plugin](docs/guide/board.md#herd-in-herdr) that lists what needs you beside your agents.

## It asks first

Every kind of action herd can take has a level in your profile's `policy.toml`:

| Level | What herd does |
| --- | --- |
| `off` | Nothing. The action is refused. |
| `observe` | Notes that it would have suggested it, and shows nothing. |
| `suggest` | Shows it in your Inbox. You do it, or dismiss it. |
| `click` | Shows it with an **Approve** button, and waits for you. |
| `auto` | Does it. |

Anything that gives herd more room (a higher level, a new lane, a resume after a pause, any looser
edit to your profile, whoever made it) takes effect only once you approve it on the board. Anything
that takes room away applies at once, from anyone.

### Lanes and lights

A lane is a group of items you name in `policy.toml`, by repository, plan, kind or paths. Its light
is Lit, dim or dark. Lit is herd at your levels. Dim and dark raise the kinds you list for that
lane, for as long as you say: you switch a lane yourself, with a preset, or on a schedule you
approved, and it always comes back up by its `max_hours`. Sessions in a dim or dark lane start in a
sandbox, unless you turn that off for the lane.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/lights-dark.svg">
  <img alt="Lanes and lights: Lit, dim and dark, what each lets herd do on its own, and the holds that force an item back to Lit" src="docs/images/lights-light.svg" width="100%">
</picture>

A hold forces an item back to Lit until you clear it. herd makes one when a breaker trips (the
worker fails CI the same way again, makes no progress or hits a usage limit), when a pull request
touches a hard stop such as `AGENTS.md` or `.github/**`, when it grows past what its lane takes, or
when the item's spending passes its budget. You make one yourself with `herd item lit`, or by
taking a session of the item over.

### When you step away

- `herd away --for 3h` opens an away window once you approve it: the kinds listed in `[away]` (CI
  and review nudges, say) run on their own until then, and everything else still waits.
- `herd pause` stops every action at once. Resuming approves nothing that waited.
- Notices (a breaker, a lane opening, a supervisor's card) show on the board, and a program you name
  under `[notices]` can send each one on, to your phone with [the ntfy example](examples/notices/ntfy.sh).
- A supervisor, a model you pick in `rules.toml`, can keep watch. It is `off`, on call (it wakes on
  a few signals and tells you what matters) or on shift (it may also file a few kinds of action,
  within your levels): `herd supervisor on-call`.

## What it won't do

These hold whatever your profile says:

- It acts only on panes it started. It never reads the screen of, types into or closes any other
  pane. Bringing a pane to the front, and moving, swapping or resizing it on the board's Map, work
  on any pane, and only when you ask.
- It types only when the agent rests at an empty prompt, and only into a harness version it was
  tested against (or a later one you allow with `newer`). It never presses a key in a dialog, such
  as a trust or permission prompt.
- It writes to GitHub only what you switch on: merging, or queueing, a ready pull request in a
  repository you list under `[merge]`, and three short status lines (picked up, its pull request,
  done) on an issue you hand it with your label. It never comments on a pull request and never
  mentions anyone.
- Only you loosen. A change that lets herd do more, from an agent, a script or your own shell,
  waits for your approve on the board.
- It makes worktrees only through `wt`, under your worktrees folder, and writes files only under
  `~/.herd` or the write roots you name.

## How it fits together

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/how-it-fits-dark.svg">
  <img alt="How herd fits together: you on the board and in a terminal, your agents, herdd in the middle, herdr with the panes, GitHub, your plan notes, herd's state and your profile" src="docs/images/how-it-fits-light.svg" width="100%">
</picture>

There's one binary, `herd`. It's the command line, and `herd daemon` runs the daemon, herdd, the
only thing that writes herd's state or touches a pane. The board, your shell and your agents just
send it requests. [How herd thinks](docs/guide/concepts.md) explains the model properly.

## Trying it

You'll need macOS, Rust 1.91 or newer, [herdr](https://github.com/herdrdev/herdr) running, and
Claude Code, which runs the planners; Codex, Cursor and Pi can run workers too. Each must be at a
[version herd supports](docs/guide/agents.md#harness-support). For the GitHub side, sign in with
`gh auth login` first.

```sh
git clone https://github.com/PatentLobster/herd.git && cd herd
mkdir -p ~/.herd && cp -R profiles/example ~/.herd/profile
$EDITOR ~/.herd/profile/profile.toml   # your name, your paths and herdr's socket (absolute paths)
scripts/install.sh                     # builds herd, wt and artifacts, and starts herd under launchd
herd web open                          # sign in to the board, then approve your profile there
herd plan demo --create --title "Demo" # ask for a first planner; approve it on Home
```

Until you approve your profile, herd runs on safe built-in defaults and doesn't connect to herdr.
[Getting started](docs/guide/getting-started.md) walks through every step, `wt` and `artifacts` too.

## Two small tools that come with it

[`wt`](crates/wt/README.md) keeps your git worktrees in one place and stops agents from switching
branches in your main checkouts. [`artifacts`](crates/artifacts/README.md) keeps the HTML pages
agents write (plans, reviews, reports), and herd serves them at
`http://localhost:4848/a/<category>/<slug>/`, listed in the board's Library.

## Docs

| Guide | What's in it |
| --- | --- |
| [Getting started](docs/guide/getting-started.md) | Install herd, approve your profile and start your first planner |
| [How herd thinks](docs/guide/concepts.md) | Plans, sessions, levels, lanes and holds, with a glossary |
| [The board](docs/guide/board.md) | The web app, screen by screen, and herd inside herdr |
| [Working with agents](docs/guide/agents.md) | Sessions, nudges, reviews, merges, the supervisor, supported harnesses |
| [Configuring](docs/guide/configuring.md) | Profile, levels, away windows, lanes, rules, plan sources, Linear and GitHub issues |
| [Running it day to day](docs/guide/operating.md) | Restarts, upgrades, cleanup, backups and troubleshooting |
| [What it doesn't do yet](docs/guide/limits.md) | The gaps you might run into |
| [Developing](docs/guide/developing.md) | Building, testing, the board's dev server and a map of the crates |
| [Reference](docs/README.md#reference) | The exact rules: every CLI verb, the profile format, the protocol, the data model |

## Where it's at

This is personal software. It's built for one person running a lot of agents on one Mac, it runs on
macOS, and you install it from source. I use it every day.

Things it doesn't do yet ([the longer list](docs/guide/limits.md)):

- Finish an item that isn't a pull request. `research` and `task` items stop at `ready`, a
  `direct` item gets there only with `--force` and your approval, and `herd item close` closes one.
- Remember which tab belongs to which plan across a restart. `herd layout tidy --apply` puts a
  plan's panes back together.
- Restore a backup with a command. [Back up herd](docs/guide/operating.md#back-up-herd) shows how
  by hand.
- Keep its API stable. The protocol is `api` 0, so names can still change between builds, and a
  script that reads `--json` may need updating after an upgrade.
