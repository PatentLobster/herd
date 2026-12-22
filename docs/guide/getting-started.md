# Get started

This guide takes you from nothing to a planner working in herdr. You'll build herd, write your
profile, approve it on the board, teach your agents the two helper tools, and start the planner.

```mermaid
flowchart LR
  code["Get the code"] --> profile["Write your profile"]
  profile --> tools["Set up wt and artifacts"]
  tools --> install["Install herd"]
  install --> approve["Approve your profile"]
  approve --> teach["Teach your agents"]
  teach --> plan["Start a planner"]
```

## What you need

| You need | Why |
| --- | --- |
| macOS | The install script sets herd up as a launchd job. |
| Rust 1.91 or newer | To build herd. The board comes prebuilt in the repository, so you need no JavaScript tools. |
| [herdr](https://github.com/herdrdev/herdr), running | herd starts its agents in herdr's panes. It speaks herdr 0.9.5. |
| Claude Code, at the tested version | Planners and the desk run on it. herd starts, and types into, only the versions it was tested with. |
| `gh`, signed in with `gh auth login` | Optional. herd reads GitHub through it; without it, GitHub stays off. |

The tested versions, and the roles each harness can take:

| Harness | Version | Check with | Roles |
| --- | --- | --- | --- |
| Claude Code | `2.1.351` | `claude --version` | planner, worker, reviewer, desk, routine |
| Codex | `0.154.0` | `codex --version` | worker, reviewer, routine |
| Cursor | `2026.09.02-c22c1a3` | `cursor-agent --version` | worker, reviewer, routine |
| Pi | `1.6.1` | `pi --version` | worker, routine |

If yours is newer, an override in your profile can let herd run it on the tested version's checks
([Running another version](../reference/harness.md#running-another-version)).
[Harness support](agents.md#harness-support) says what each one can do.

## Get the code

```sh
git clone https://github.com/PatentLobster/herd.git
cd herd
```

Run the rest of the commands from this folder.

## Write your profile

Your profile is the folder `~/.herd/profile/`. It says who you are, where your code lives, which
herdr session to watch, and what herd may do on its own. Start from the example:

```sh
mkdir -p ~/.herd
cp -R profiles/example ~/.herd/profile
```

Then open `~/.herd/profile/profile.toml` and set these keys:

```toml
name = "laptop"                          # herd's database is stamped with it: pick it once

[paths]
repos_root = "/home/user/repos"          # where your repositories are cloned
worktrees_root = "/home/user/worktrees"  # where git worktrees go
worker_cwd = "/home/user/repos"          # where planners, the desk and new workers start
write_roots = ["/home/user/notes/plans"] # where herd may write files, such as each plan's _status.md
artifacts_config = ""                    # filled in below

[[plans]]                                # a folder of plan notes; delete this block if you have none
path = "/home/user/notes/plans"

[forge]
account = "example-user"                 # your gh login
owners = ["example-org"]                 # the GitHub owners herd may read
default_owner = "example-org"            # used for a bare repository name

[tickets]
kind = "pattern"                         # or "none"
pattern = "ACME-[0-9]+"                  # what your ticket ids look like

[git]
user = "example-user"                    # {user} in branch names

[watch]
herdr_session = "default"                # the herdr session this herd watches
herdr_socket = "/path/to/herdr.sock"     # inside herdr, `echo $HERDR_SOCKET_PATH` prints it
```

> [!IMPORTANT]
> Write every path in full. herd doesn't expand `~` or variables, so
> `echo ~/code` in a terminal gives you the path to paste.

To run without GitHub, set `kind = "none"` under `[forge]`. Every other key has a working default,
and `policy.toml` and `rules.toml` work as they are. [Configure herd](configuring.md) explains them
when you want to change them.

<details>
<summary>What the example profile leaves off</summary>

Most of what herd can do stays off until a table in your profile turns it on, so a new install only
watches, nudges when you let it, and asks before it starts anything:

| Off until you add | Where | What it turns on |
| --- | --- | --- |
| a `[[lane]]` | `policy.toml` | lanes and lights |
| `[merge]` | `policy.toml` | herd merging ready pull requests |
| `[reviews]` | `policy.toml` | a reviewer for each ready head |
| `[cleanup]` | `policy.toml` | closing finished sessions and removing their worktrees |
| `[dispatch]` | `policy.toml` | starting the next item when one merges |
| `[intake] label` | `profile.toml` | GitHub issues handed to herd |
| `[linear] team` | `profile.toml` | Linear issues handed to herd |
| `[notices] argv` | `profile.toml` | notices sent to a program of yours |
| `[transcripts]` | `profile.toml` | the cost ledger |
| `[judge]`, `[supervisor]` | `rules.toml` | the judge and the supervisor |

The board's Settings, Get started lists the same, shows which are on, and turns each one on with a
short form ([Get started on the board](board.md#get-started)).

</details>

## Set up wt and artifacts

herd makes git worktrees with `wt` and serves the pages agents write with `artifacts`. Each tool
has its own config. Copy the examples:

```sh
mkdir -p ~/.config/wt ~/.config/artifacts
cp crates/wt/config.example.toml ~/.config/wt/config.toml
cp crates/artifacts/config.example.toml ~/.config/artifacts/config.toml
```

In `~/.config/wt/config.toml`, set `repos` and `worktrees` under `[roots]` to the same folders as
`repos_root` and `worktrees_root` in your profile. Your agents' own `wt` calls read this file, so
the two must agree.

The artifacts config works as it is: pages are stored under `~/.local/share/artifacts` and served
on port 4848, the same port as the board. Keep the two ports equal. Then put the config's full path
in your profile:

```toml
[paths]
artifacts_config = "/home/user/.config/artifacts/config.toml"
```

## Install and start herd

```sh
scripts/install.sh
```

The script:

1. builds `herd`, `wt` and `artifacts` in release mode;
2. installs them in `~/.local/share/herd/bin/`, keeping each binary it replaces as `<name>.previous`;
3. links them from `~/.local/bin/`, and tells you if that folder isn't on your `PATH`;
4. writes the launchd job `local.herd`, unless one is there already, which it leaves alone;
5. starts herd, or restarts it if it was running.

Check that herd is up:

```sh
herd version
tail -n 5 ~/.herd/log/herdd.log    # herdd: serving …/.herd/run/herdd.sock and http://127.0.0.1:4848
```

herd looks for `wt`, `gh` and your harness in `~/.local/bin`, `/opt/homebrew/bin`,
`/usr/local/bin` and the system folders. If one of them lives somewhere else, add its folder to
`PATH` in `~/Library/LaunchAgents/local.herd.plist` and
[restart herd](operating.md#start-stop-and-restart).

> [!TIP]
> To try herd without launchd, run `scripts/install.sh --no-restart`, which builds and installs
> only, then `herd daemon` in a terminal. <kbd>Ctrl</kbd>+<kbd>C</kbd> stops it.

## Sign in and approve your profile

```sh
herd web open
```

Your browser opens on the board at http://127.0.0.1:4848, signed in.

The first time herd sees your profile, it asks you to approve it. Until you do, herd runs on safe
built-in defaults: it doesn't connect to herdr, read GitHub or your plan notes, run rules or serve
pages, and every start waits for you.

1. On Home, the Inbox shows **Profile changes**. Press **Review**.
2. Read each file's diff, if you like. Opening them is optional.
3. Press **Approve all files**, then **Yes, approve all**.

herd connects to herdr, and the Floor fills with your panes.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../images/board-home-dark.webp">
  <img alt="The board's Home: a sentence saying what waits for you, an Inbox of approvals and blocked agents, pull requests ready to merge, and progress per plan" src="../images/board-home-light.webp" width="100%">
</picture>
<sub>Home on a busy day, with made-up data. On a fresh install the Inbox holds only your profile.</sub>

From now on, an edit that gives herd more room (a higher level, a new path, a changed template)
waits for your approval the same way, and herd keeps running on the copy you approved last. An edit
that only tightens, such as a lower level, applies at once. Agents can write to your profile folder
too, which is why loosening always waits for you.

## Check that it works

```sh
herd whoami        # local: you're in your own shell, not in a session herd started
herd board         # the first line reads: herd laptop (herdr connected)
herd policy show   # the levels in effect; a "pending:" line is a file still waiting for you
```

If `herd board` says herdr is `off`, `unreachable` or `readonly`, see
[Troubleshooting](operating.md#troubleshooting).

## Teach your agents wt and artifacts

Your agents should make worktrees with `wt` and publish pages with `artifacts`. Neither tool
edits your harness's settings; each prints what to paste.

wt's guard hook stops an agent from running `git worktree add` outside your worktrees folder, or
from switching branches in your main checkouts:

```sh
wt integration show claude      # also: codex, cursor
```

It prints a JSON snippet and the file it belongs in (for Claude Code, `~/.claude/settings.json`).
Merge it in by hand, next to the hooks already there.

Then print the instructions for your agents and paste both into the files they read, such as
`~/.claude/CLAUDE.md` or `~/.codex/AGENTS.md`:

```sh
wt integration show instructions
artifacts integration show instructions
```

Print them again whenever you change either config. `wt doctor` and `artifacts doctor` check the
setup.

herd itself needs nothing in your harness's settings. What it needs, such as Claude Code's hooks,
it passes to each session it starts.

## Start your first planner

A planner is an agent that runs one plan: it breaks the work into items, asks herd for a worker on
each, and follows them to the end.

1. Open your harness once by hand in `worker_cwd` and answer its trust question. Claude Code asks
   once per folder, and herd never answers that dialog for you.

2. Create a plan and ask for its planner. A plan id is up to 40 lowercase letters, digits and
   `-`, starting with a letter or a digit.

   ```sh
   herd plan demo --create --title "Demo"
   ```

3. The command exits with code 8 and says `waiting for the owner: approve it in the web app`. A
   start from your shell waits for one click, so press **Approve start** on Home. A start you make
   on the board (Plans, then **Start a session**) runs at once.

4. herd opens the planner in herdr: in the `herd` workspace, in a tab named after the plan, in a
   pane called `Demo · planner`. Tell it what the plan is about, as you would any agent.

From here the planner adds items and asks for a worker on each with `herd spawn demo/KEY`. With
the example policy, a planner's request for a worker runs without asking you, and closing a
session waits for your click.

> [!TIP]
> To let your own `herd plan`, `herd spawn` and `herd desk` start sessions without the click, set
> `start = "auto"` under `[local]` in `policy.toml` ([Start sessions from your shell without a click](configuring.md#start-sessions-from-your-shell-without-a-click)).

## Where to go next

| To | Read |
| --- | --- |
| understand plans, sessions, levels and approvals | [How herd thinks](concepts.md) |
| turn on what herd can do, one row at a time | [Get started on the board](board.md#get-started) |
| find your way around the board | [Use the board](board.md) |
| start sessions, and see the commands agents use | [Work with agents](agents.md) |
| give herd more or less room | [Configure herd](configuring.md) |
| restart, upgrade, back up and troubleshoot | [Run herd day to day](operating.md) |

Next in reading order: [How herd thinks](concepts.md).
