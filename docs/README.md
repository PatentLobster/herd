# herd docs

Everything about running herd, from a first install to the exact wire format. Read the guides in
order the first time through, then come back to [I want to...](#i-want-to) when you have a job to do.

## Guides

```mermaid
flowchart LR
  start["Get started"] --> think["How herd thinks"]
  think --> board["Use the board"]
  board --> agents["Work with agents"]
  agents --> config["Configure herd"]
  config --> run["Run herd day to day"]
  run -.-> limits["What herd doesn't do yet"]
  run -.-> dev["Develop herd"]
```

| | Guide | What you get from it |
| --- | --- | --- |
| 1 | [Get started](guide/getting-started.md) | herd running, your profile approved and a first planner at work |
| 2 | [How herd thinks](guide/concepts.md) | The model: plans, sessions, levels, approvals, lanes and holds, with a glossary |
| 3 | [Use the board](guide/board.md) | The web app, screen by screen, and herd inside herdr |
| 4 | [Work with agents](guide/agents.md) | Starting sessions, nudges, reviews, merges, the supervisor and supported harnesses |
| 5 | [Configure herd](guide/configuring.md) | Levels, away windows, lanes, rules, plan sources, Linear and GitHub issues |
| 6 | [Run herd day to day](guide/operating.md) | Restarts, upgrades, cleanup, backups and troubleshooting |
| 7 | [What herd doesn't do yet](guide/limits.md) | The gaps you might run into |
| 8 | [Develop herd](guide/developing.md) | Building, testing, the board's dev server and a map of the crates |

The two tools that ship with herd have their own pages: [wt](../crates/wt/README.md) for
worktrees and [artifacts](../crates/artifacts/README.md) for the pages agents publish.

## I want to...

| I want to... | Go to |
| --- | --- |
| install herd and start a first planner | [Get started](guide/getting-started.md) |
| approve a change to my profile | [Approve a change](guide/configuring.md#approve-a-change) |
| let herd do more, or less, on its own | [Let herd fix CI on its own](guide/configuring.md#let-herd-fix-ci-on-its-own) |
| know why something waits for me | [How herd picks a level](guide/concepts.md#how-herd-picks-a-level) |
| step away for a few hours | [Step away for an afternoon](guide/configuring.md#step-away-for-an-afternoon) |
| let one repository run on its own overnight | [Run a lane dark overnight](guide/configuring.md#run-a-lane-dark-overnight) |
| start a worker, a desk or a PR session myself | [Start a session](guide/agents.md#start-a-session) |
| have herd start the next item when one merges | [herd starts the next item](guide/agents.md#herd-starts-the-next-item) |
| get a reviewer on each ready pull request | [herd starts a reviewer](guide/agents.md#herd-starts-a-reviewer) |
| let herd merge ready pull requests | [Merge a ready PR](guide/agents.md#merge-a-ready-pr) |
| have a supervisor keep watch | [A supervisor on call](guide/agents.md#a-supervisor-on-call) |
| take a session over and type into it | [Take over a session](guide/board.md#take-over-a-session-and-hand-it-back) |
| hand herd a GitHub issue | [Hand an issue to herd](guide/configuring.md#hand-an-issue-to-herd) |
| take work from Linear | [Take work from Linear](guide/configuring.md#take-work-from-linear) |
| get herd's notices on my phone | [Connect your assistant](guide/configuring.md#connect-your-assistant) |
| change what agents are told | [Change what agents are told](guide/configuring.md#change-what-agents-are-told) |
| stop everything right now | [Stop herd from acting](guide/operating.md#stop-herd-from-acting) |
| clean up finished sessions and worktrees | [Close finished sessions](guide/operating.md#close-finished-sessions-and-remove-their-worktrees) |
| upgrade, or roll back | [Upgrade](guide/operating.md#upgrade) |
| back herd up | [Back up herd](guide/operating.md#back-up-herd) |
| fix something that broke | [Troubleshooting](guide/operating.md#troubleshooting) |
| keep working when a harness updates itself | [Running another version](reference/harness.md#running-another-version) |
| work on the board | [Work on the board](guide/developing.md#work-on-the-board) |

## Reference

The reference pages hold the exact rules: every flag, field, kind and exit code.

| Page | What it holds |
| --- | --- |
| [cli.md](reference/cli.md) | Every `herd` command, its flags, output and exit codes, and the read-only bridge |
| [profile.md](reference/profile.md) | The herd home, `profile.toml`, `policy.toml`, `rules.toml` and templates |
| [harness.md](reference/harness.md) | Harness manifests, roles, permission modes and how herd types into a pane |
| [wire.md](reference/wire.md) | The protocol between the CLI, the board and herdd, and every command kind |
| [data.md](reference/data.md) | The database tables, item states, sessions and events |

> [!NOTE]
> The protocol and the database are version 0, so names can still change. Some blocks in the
> reference are checked by the tests; [Develop herd](guide/developing.md#rules-for-changes) says which.
