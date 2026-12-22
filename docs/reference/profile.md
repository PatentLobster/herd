# profile.md: the profile

A profile is the folder that holds everything personal to one herd: your paths, GitHub account, ticket pattern and branch names, what herd may do on its own, your rules, and the text herd gives agents. The herd binary holds none of it. One `HERD_HOME` holds one profile, and herdd runs on the copy you last approved (section 4).

This page is the exact reference: every key, its default and what herd checks. To set a profile up step by step, read [Configure herd](../guide/configuring.md) first.

**On this page**

1. [Layout of `HERD_HOME`](#1-layout-of-herd_home)
2. [`profile.toml`](#2-profiletoml): paths, GitHub, tickets and git, review, roles, layout, herdr, the board, the digest, the sandbox token, notices, costs, Linear, issues
3. [`policy.toml`](#3-policytoml): levels, the effective level, grants and away windows, [lanes](#lanes), [`[merge]`](#merge), [`[local]`](#local), [`[caps]`](#caps), [`[breakers]`](#breakers), [`[backpressure]`](#backpressure), [`[budget]`](#budget), [`[grades]`](#grades), [`[dispatch]`](#dispatch), [`[cleanup]`](#cleanup), [`[reviews]`](#reviews), [`[hand_back]`](#hand_back)
4. [What applies at once and what waits](#4-what-applies-at-once-and-what-waits)
5. [Templates](#5-templates): the sandbox settings and the desk brief
6. [`rules.toml`](#6-rulestoml): rules, [the judge](#the-judge) and [the supervisor](#the-supervisor)
7. [Harness manifests](#7-harness-manifests)
8. [The example profile](#8-the-example-profile)
9. [Compiled invariants](#9-compiled-invariants)

The page ends with the [known limits](#known-limits).

## 1. Layout of `HERD_HOME`

`HERD_HOME` is the folder `herd` and `herdd` work in: `--home` when you give it, else the `HERD_HOME` variable, else `~/.herd`.

```
$HERD_HOME/
  profile/                 your files
    profile.toml           paths, GitHub, tickets, git, review, roles, layout, herdr, web, digest, sandbox, notices, linear, intake
    policy.toml            levels, away windows, lanes, caps, breakers, budgets, merges and the rest of section 3
    rules.toml             schedules, event rules, command rules, the judge, the supervisor
    harness/               optional harness manifests (section 7)
    templates/             contracts, first prompts, nudges, sandbox settings, the desk brief (section 5)
  state/                   written by herdd
    herd.db                the database (data.md)
    acked/                 the approved copy of every profile file: what herdd runs on
    agent-versions/        an agent's version of a file you edited before approving it
    spool/                 requests written while herdd was down; rejected/ holds the ones it refused
    contracts/, prompts/   each session's rendered contract and first prompt
    sandbox/               the sandbox settings of each start in a dim or dark lane, srt's launchers and control pipes
    integration/           the files herd writes for a harness at each start
    rescue/                what herd kept of each worktree it removed (section 3, "Rescues")
    backups/               a verified nightly backup (14 kept) and pre-migration backups
    generated/             status files, the digest and the desk brief, unless you name another place
    web-sessions.json      the board's sign-ins, by hash, so a restart keeps them
    board-settings.json    the board's view settings for this machine: repositories shown, the Floor's layout and views
    machine-id, seen-sessions.log
  run/                     herdd.sock, herdd.lock, web.port, herdd.refused
  log/                     hook.log, rules/<id>.log, notices.log, judge.log, supervisor.log
```

- P1a: `HERD_HOME` is an absolute path on a local disk, not under `/tmp` or `$TMPDIR` (a sandboxed Codex can write there), and short enough that `run/herdd.sock` stays under 104 bytes. It may not contain `"`, `\` or a control character. Otherwise herdd refuses to start and says why.
- P2: `profile.toml`, `policy.toml` and `rules.toml` each hold `schema = 0`. An unknown key is an error that suggests the key you probably meant.
- P5: Until you approve a profile, herdd runs on built-in defaults: no herdr connection, no GitHub, no rules, no grants; `session.start`, `session.close`, `pr_session.start`, `session.wake` and `pr.merge` at `click`, `merge` at `off`, every other kind at `suggest`.
- P6: No secrets in the profile. herd reads GitHub through the `gh` account `profile.toml` names. `[sandbox]` names where a session's token comes from, never the token, and `[linear]` where Linear's token comes from.
- P7: herd makes worktrees only through `wt`, under the `[paths]` roots. It writes generated files (status files, the digest, the desk brief) only under `state/generated/` or a `write_roots` folder, never over a file without its header for this machine and profile, and always through a temporary file and a rename.

## 2. `profile.toml`

The keys most people set. Every other key has a default. Every path is absolute (`~` isn't expanded), and none may hold `"`, `\` or a control character.

```toml
schema = 0
name = "example"

[paths]
repos_root = "/home/user/repos"
worktrees_root = "/home/user/worktrees"
write_roots = ["/home/user/notes/plans"]

[[plans]]
path = "/home/user/notes/plans"
skip = ["*conflict*"]

[forge]
account = "example-user"
default_owner = "example-org"
owners = ["example-org"]

[tickets]
kind = "pattern"
pattern = "ACME-[0-9]+"

[git]
user = "example-user"

[review]
never_mention = ["@example-review-bot"]

[watch]
herdr_session = "default"
herdr_socket = ""                        # your herdr socket; "" = no herdr connection
```

### Top level and `[paths]`

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `schema` | integer | required | `0` |
| `name` | string | required | the profile's name, stamped on events; 1 to 64 characters, no control character |
| `paths.repos_root` | path | required | where your repositories are cloned |
| `paths.worktrees_root` | path | required | the only place herd makes or removes worktrees |
| `paths.worker_cwd` | path | `""` = `repos_root` | where a session without its own worktree starts |
| `paths.write_roots` | paths | `[]` | folders herd may write generated files into |
| `paths.artifacts_config` | path | `""` | the artifacts config, exported to panes as `ARTIFACTS_CONFIG`; `""` = herd serves no pages |

Start each harness once by hand in `worker_cwd`: Claude asks you to trust a new folder, and a start that meets that dialog fails.

### `[[plans]]`

Folders of plan notes that herdd reads into plans and items, and writes status files into. The note format is in [Configure herd](../guide/configuring.md#plan-sources-and-plan-notes), the reading rules in [data.md section 10a](data.md#10a-plan-sources).

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `kind` | string | `"markdown_dir"` | the only kind |
| `path` | path | required | a folder with one folder per plan |
| `hub` | string | `"{plan}.md"` | the plan's main note; `{plan}` is the folder's name |
| `status_file` | string | `"_status.md"` | herd's file in each plan folder; `""` = `state/generated/plans/<plan id>.md` |
| `skip` | patterns | `[]` | note file names never read, case ignored |

### `[forge]`

GitHub, read only, through `gh`. The forge is off when `kind = "none"`, when `account` or `owners` is empty, or when `gh` isn't on herdd's `PATH`.

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `kind` | string | `"github"` | `"github"` or `"none"` |
| `host` | string | `"github.com"` | the GitHub host; required with `kind = "github"` |
| `account` | string | `""` | the `gh` account herd uses, always passed explicitly |
| `default_owner` | string | `""` | the owner of a bare repository name |
| `owners` | strings | `[]` | herd reads only these owners' repositories; each must be a valid owner name |
| `poll_active_s` | integer | `60` | seconds between reads while a session runs or the board is open (10 to 3600) |
| `poll_quiet_s` | integer | `600` | seconds between reads otherwise (10 to 86400) |

### `[tickets]` and `[git]`

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `tickets.kind` | string | `"none"` | `"pattern"` or `"none"` |
| `tickets.pattern` | regex | `""` | your ticket ids, such as `"ACME-[0-9]+"`; required, and a valid regex, with `kind = "pattern"` |
| `git.user` | string | `""` | `{user}` in the branch template |
| `git.branch_template` | string | `"{user}/{ticket_lower}-{slug}"` | branch names, from `{user}`, `{ticket}`, `{ticket_lower}`, `{slug}`, `{key}`, `{plan}` |
| `git.update` | string | `"rebase"` | how workers keep a branch current: `"rebase"` or `"merge"` |
| `git.create` | string | `"worker"` | who makes branch and worktree: `"worker"` or `"herd"` |
| `git.land` | string | `"owner"` | who lands a `direct` item: `"owner"` or `"worker"` |

A harness whose manifest starts in the worktree always gets it from herd, whatever `git.create` says.

### `[review]`

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `never_mention` | strings | `[]` | handles no agent and no herd text may mention |
| `thread_authors` | string | `"collaborators"` | whose review threads count: `"collaborators"` (owners, members, collaborators) or `"anyone"` |
| `allow_bots` | strings | `[]` | bot accounts whose threads count too |
| `comments_quiet_min` | integer | `5` | minutes of quiet before new comments count |
| `public_auto` | bool | `false` | lets comment nudges go above `click` on public repositories |

### `[roles.<role>]`

One table per role: `planner`, `worker`, `reviewer`, `desk`, `routine`. A session runs in the mode its role allows for its harness, unless the request names a stricter one.

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `default` | string | `"claude"` | the harness used when a request names none; must be in `allow` |
| `allow` | table | `{ claude = "ask" }`; worker and routine `"reviewed"` | each harness the role may use, with its highest mode: `"ask"`, `"reviewed"` or `"unattended"` |
| `models` | table | `{}` | a model per harness, used when the request and item name none |
| `by_worker` | table | `{}` | `[roles.reviewer]` only: the harness of the item's worker → the harness its reviewer runs on when the request names none; each must be in `allow` ([agents.md](../guide/agents.md#run-the-reviewer-on-another-harness)) |
| `workspace` | string | `"herd"`; desk `"Desk"`, routine `"Routines"` | the herdr workspace for the role's panes |
| `max_minutes` | integer | routine `30` | after this, herd files a close for the session |

Codex and Cursor offer only `"unattended"`, which is never a default, so allow them per role yourself. Codex and Pi need a `models` entry, for example `models = { pi = "openai/gpt-5.6-luna" }`. A model name is 1 to 64 letters, digits and `._:/-`, not starting with `-`. Each harness in `allow` needs a manifest (built in or under `harness/`) that lists the role.

### `[layout]`

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `min_cols` | integer | `90` | herd splits a pane only while both halves keep this many columns |
| `min_rows` | integer | `20` | and this many rows |
| `max_panes_per_tab` | integer | `0` | panes per tab before herd opens another tab; `0` = no limit |

How herd places panes is in [Work with agents](../guide/agents.md#where-the-panes-go).

### `[watch]`

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `herdr_session` | string | required | the herdr session this herd watches |
| `herdr_socket` | path | `""` | that session's socket; `""` = no herdr connection. Changing it waits for your approval |
| `herdr_poll_ms` | integer | `1000` | how often herd asks herdr for its agents (250 to 60000) |
| `idle_stuck_min` | integer | `20` | minutes a worker may rest since its last milestone or finished turn before herd files `nudge.continue` (or asks the judge, section 6); at most one per worker in that time |
| `wake_grace_s` | integer | `20` | seconds news may sit unread in a resting session before herd files a wake |
| `suggestion_ttl_h` | integer | `8` | hours a card waits for you before it expires: a rule's command, herd's own `dispatch.next`, `close.done` and `worktree.remove`, and a supervisor's command |
| `facts_max_age_s` | integer | `120` | how old GitHub facts may be when a check needs them |
| `spool_max_age_d` | integer | `7` | days herd keeps requests written while herdd was down |
| `stale_days` | integer | `3` | not used yet |
| `unread_min` | integer | `15` | not used yet |

In a herdr pane, `echo $HERDR_SOCKET_PATH` prints the socket path; `herd daemon --herdr-socket PATH` overrides the key. Other commands that wait for you expire after 10 minutes, unless the request names an expiry: a nudge, a wake, and the `review.start` and `pr.merge` herd files itself, among them. A profile change waiting for approval doesn't expire.

### `[web]` and `[digest]`

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `web.port` | integer | `4848` | the board on `127.0.0.1` and agents' pages on `localhost`; `0` = any free port. herdd reads it when it starts, from the approved profile, or the live one before your first approval. The port it got is in `run/web.port` |
| `web.session_days` | integer | `7` | how long a board sign-in lasts, 1 or more |
| `digest.at` | `"HH:MM"` | `"08:00"` | when herd writes the daily digest, local time; `""` = no digest |
| `digest.file` | path | `""` | the digest's path, under a write root; `""` = `state/generated/digest.md`. Changing it waits for your approval |

With `templates/brief.md` in the profile, herd also writes the desk brief beside the digest, as `brief.md` in the same folder (section 5, "The desk brief").

### `[sandbox]`

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `sandbox.gh_token` | table | none | where the `GH_TOKEN` of a sandboxed session comes from: `{ env = "NAME" }` or `{ argv = ["/path/to/program", …] }` |

- `{ env = "NAME" }` reads a variable of herdd's environment; `NAME` is letters, digits and `_`, not starting with a digit. `{ argv = [...] }` runs a program and takes its output, which must be one word. The program follows the rule programs' C1 rules (section 6): an absolute path outside `repos_root`, `worktrees_root` and `HERD_HOME`, a regular file owned by you or root and not writable by group or others. It runs without a shell, in `HERD_HOME`, with only `PATH`, `HOME`, `USER` and `LOGNAME`, and has 10 seconds.
- herd reads the token at each sandboxed start and puts it only in the pane's environment. It never writes it to a file, an event, a log or the board.
- With no `gh_token`, a start in a dim or dark lane fails (section 5, "Sandbox"). Lit starts never read it.

### `[notices]`

Each notice herd raises, given to a program of yours: one that puts it in your assistant's inbox, say, or posts it to a webhook or your phone. This is the one way herd sends notices out, and it is optional: with `argv = []`, the default, no notice leaves herd, and the board's Notices list still has them all. herd ships no notifier of its own.

```
[notices]
argv = ["/home/user/bin/to-inbox"]
timeout_s = 10
```

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `argv` | strings | `[]` | the program and its arguments; `[]` = none |
| `timeout_s` | integer | `10` | seconds before a run is killed (1 to 60) |

- The program follows the rule programs' C1 rules (section 6): an absolute path outside `repos_root`, `worktrees_root` and `HERD_HOME`, owned by you or root and not writable by group or others, checked again before every run. It runs without a shell, in `HERD_HOME`, with only `PATH`, `HOME`, `USER`, `LOGNAME` and `HERD_HOME`, in a process group of its own that the timeout kills.
- It gets one notice per run as JSON on standard input, in the shape of [cli.md](cli.md) section 6, and herd reads nothing back. Its standard error goes to `log/notices.log`.
- Each notice goes once, oldest first. herd keeps its place as the consumer `herdd:notices` and moves it before a notice goes out, so a crash can lose one but never sends one twice. The first time you name a program it starts at the newest notice, so old ones never go out, and nothing raised while it was off goes out later.
- A failed run, or one past `timeout_s`, never holds herd up: herd raises one `notices` notice that says why, the first time each kind of failure happens while herdd runs, and goes on with the next notice. Its own `notices` notices never go to the program. Notices go out while herd is paused too.
- Naming a program, another one, other arguments or a higher `timeout_s` waits for your approval (section 4). Setting `argv = []` again, or a lower `timeout_s` for the same program, applies at once.

To get notices on your phone, `examples/notices/ntfy.sh` in herd's repository is a program for this table that posts each notice to an [ntfy](https://ntfy.sh) topic with curl. It needs curl and jq. Copy it out of the repository, since herd runs only a program outside `repos_root`, and give it the server and the topic as arguments, since herd passes it no other environment:

```
[notices]
argv = ["/home/user/bin/herd-ntfy", "https://ntfy.sh", "a-long-random-topic"]
```

Anyone who knows a topic on a public server can read what is posted to it, and agents wrote parts of some notices, so put a long random topic in place of `a-long-random-topic` (`openssl rand -hex 16` makes one), or use an ntfy server of your own. The script refuses the placeholder and any topic shorter than 20 characters.

`[notices]` or a command rule on `notice.raised` (section 6)? Use `[notices]` to have every notice sent somewhere: it gets the stable shape of [cli.md](cli.md) section 6, each notice once, in order, while herd is paused too. Use a command rule to react to a few events of your choice: it gets the raw event, which may change between versions, matches any event kind with `on` and `where`, and is limited by its `rate` and held while herd is paused.

herd has no `[phone]` table. A `profile.toml` that has one loads, and you can approve it as it is, but herd ignores the table: the change's summary on the board warns about it, and herdd raises a `profile` notice each time it starts until you delete the table. Deleting it applies at once.

### `[transcripts]` and `[prices]`

herd counts what its sessions spend from their own transcripts: the files Claude Code, Codex and Pi write as they work. It never asks a pricing service. The prices are yours, and herd ships none.

```
[transcripts]
claude = "/home/user/.claude/projects"
codex = "/home/user/.codex/sessions"
pi = "/home/user/.pi/agent/sessions"

[prices]
"claude-opus-5-5" = { input = 5.0, output = 25.0, cache_read = 0.5, cache_write = 6.25 }
"gpt-5.5-codex"   = { input = 1.25, output = 10.0, cache_read = 0.125, cache_write = 0 }
```

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `transcripts.claude` | path | `""` | Claude Code's projects folder: a folder per working directory, a `<session id>.jsonl` per session, and a subagent's lines under `<session id>/subagents/` |
| `transcripts.codex` | path | `""` | Codex's sessions folder: `YYYY/MM/DD/rollout-<time>-<session id>.jsonl` |
| `transcripts.pi` | path | `""` | Pi's sessions folder: a folder per working directory, `<time>_<session id>.jsonl` |
| `prices.<model>` | table | none | US dollars per million tokens: `input`, `output`, `cache_read` and `cache_write`, all four required, each 0 to 1000000. The model name is 1 to 128 characters |

- `""` means herd reads no transcript of that harness; it never guesses a folder. With no folder set herd reads no transcript and counts only the judge's and supervisor's calls (section 6). Cursor writes no transcript herd can read tokens from, so its sessions are never counted ([Limits](../guide/limits.md#costs)).
- herd finds a session's files by the harness's own session id. For Pi it reads the file the session's hook reported, but only when it lies under `transcripts.pi`. It reads only the sessions herd started, never yours.
- A model name is matched exactly as the transcript writes it, such as `claude-opus-5-5`. A model with no line is counted in tokens and shown as unpriced on the board: never as free, and never in a budget. `input` is input read without the cache; `output` includes reasoning. Cost is tokens times price, per kind.
- Both tables are guarded: a change waits for your approval (section 4). `[budget]` in `policy.toml` (section 3) holds starts on what this counts.

### `[linear]`

Issues delegated to herd's agent user in Linear become items, each with the issue's description in its note, and the issue's agent session in Linear shows herd's plan, its workers' questions and a stop you can press. It is off until you set `team`. Setting it up is in [Take work from Linear](../guide/configuring.md#take-work-from-linear); what herd does is in [data.md](data.md) section 10b.

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `team` | string | `""` | the team's key, such as `"EX"`, 1 to 16 letters and digits; `""` = herd reads nothing from Linear |
| `agent` | string | `""` | the name or display name of herd's agent user (the app's user) in Linear, at most 200 characters; required with a team. A token of any other user reads nothing |
| `token` | table | none | where the app's token comes from, as `sandbox.gh_token`: `{ env = "NAME" }` or `{ argv = ["/path/to/program", …] }`; required with a team |
| `owner` | string | `""` | your Linear user id or display name, at most 200 characters. A stop from that account is yours; `""` = herd refuses every stop |
| `plan` | plan id | `"linear"` | the plan the issues become items of: a lowercase letter or digit, then up to 39 more of those and `-`; not `adhoc` |
| `kind` | `pr`, `direct`, `research` or `task` | `"pr"` | what each item is, as `herd item add --kind` |
| `repo` | `"owner/name"` | `""` | the repository every item works in; `""` = none, so give one with `herd item set` |
| `poll_s` | integer | `60` | seconds between two reads of Linear (10 to 3600) |

- herd reads the token at each poll and puts it only in the request to Linear. It never writes it to a file, an event, a log or the board.
- A source that fails, a token of another user than `agent`, or a plan of another source makes one `linear` notice that says why, and herd takes nothing from Linear until it is fixed.
- The description is cleaned as under `[intake]`, and nothing in it sets the kind, the repository, a lane or a level. An issue with no acceptance criteria is a card: herd tells you once, in an `intake` notice, and doesn't start the item by itself.
- What herd took stays, as under `[intake]`: the item's title and note are the issue as it was when herd took it. To hand herd new text before the item starts, take the issue off herd's agent until herd closes the item, then delegate or assign it again.
- A stop from `owner` is your act on the web (section 9). Anyone who can sign in to Linear as you can stop herd's workers, as anyone who can sign in to the board can.

### `[intake]`

Open GitHub issues that carry a label of yours, in a repository under `[forge] owners`, become items, and herd posts a short status line back on each. herd takes an issue only when the label was put on by an account you trust: the `[forge]` account, or a login in `labellers`. It is off until you set `label`. herd reads the issues through `gh` with the `[forge]` account. Setting it up is in [Hand an issue to herd](../guide/configuring.md#hand-an-issue-to-herd); what herd does is in [data.md](data.md) section 10c.

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `label` | string | `""` | the label that hands an issue to herd, such as `"herd"`: at most 50 characters, no quote or control character, no space at either end; `""` = herd reads no issue. Needs `[forge]` with `kind = "github"`, an `account` and `owners` |
| `plan` | plan id | `"issues"` | the plan the issues become items of, as `linear.plan`; not `adhoc`, and not `[linear] plan` while Linear is on |
| `kind` | `pr`, `direct`, `research` or `task` | `"pr"` | what each item is, as `herd item add --kind` |
| `poll_s` | integer | `120` | seconds between two reads of GitHub (30 to 3600) |
| `labellers` | list of GitHub logins | `[]` | who else may hand herd an issue with the label, besides the `[forge]` account; at most 50, case ignored. Adding one waits for your approval, taking one out applies at once |

- Each item works in its issue's repository. Nothing in an issue sets the kind, the repository, a lane or a level.
- Anyone with triage rights on a repository can put a label on an issue. herd reads who put the label on last. When it was someone else, or herd can't tell, herd makes no item and tells you once in an `intake` notice that names that login. Take the label off and put it back yourself, or add the login to `labellers`.
- What herd took stays. The item's title and note are the issue as it was when herd took it; an edit after that changes neither, and herd tells you once per new text. To hand herd the new text, take the label off and put it back yourself before the item starts. Once the item has started, herd takes no new text of the issue at all.
- herd takes only text you could have read when you put the label on. An issue whose body or title changed at or after the label went on is not taken: herd makes no item, changes nothing of one it has, and tells you once. Read the issue as it is now, then take the label off and put it back.
- An issue with no acceptance criteria (a "Done when" or "Acceptance criteria" section, or a checklist) is a card: herd tells you once and doesn't start the item by itself. Fill the issue in, then take the label off and put it back.
- A source that fails, or a plan of another source, makes one `intake` notice that says why, and herd takes no issue until it is fixed.

## 3. `policy.toml`

`policy.toml` says what herd may do without asking you. Without the file herd runs on its defaults: the levels of step 1 below, and each table's defaults. The example profile's copy shows every table, many of them commented out.

<details>
<summary>The example's policy</summary>

```toml
schema = 0

[levels]
"session.start"    = "auto"
"dispatch.next"    = "suggest"
"review.start"     = "suggest"
"pr_session.start" = "click"
"session.restart"  = "suggest"
"session.close"    = "click"
"close.done"       = "suggest"
"nudge.ci"         = "suggest"
"nudge.conflict"   = "suggest"
"nudge.comments"   = "suggest"
"nudge.continue"   = "suggest"
"nudge.report"     = "suggest"
"session.wake"     = "click"
"worktree.remove"  = "suggest"
"pr.merge"         = "click"

[local]
start = "click"

[away]
kinds = ["nudge.ci", "nudge.conflict", "nudge.comments", "nudge.continue", "close.done", "session.wake"]
new_work = ["dispatch.next"]
max_hours = 16

[caps]
"nudge.continue" = { per_session = 2 }
"nudge.comments" = { per_session = 3 }
"session.wake"   = { per_session = 2 }

# [dispatch]
# max_workers = 2
# max_workers_per_plan = 0

# [cleanup]
# rescue_days = 30
# rescue_max_mb = 64

# [reviews]
# rounds = 2

[deny]
repos = ["example-org/infra"]

[hard_stops]
paths = ["AGENTS.md", "CLAUDE.md", ".claude/**", ".github/**"]

[breakers]
ci_rounds = 2
no_progress = 4
fix_rounds = 2
foreign_commits = true
red_base = true
out_of_scope = true

[backpressure]
waiting = 5

# [merge]
# queue = ["example-org/app"]
# direct = ["example-org/docs"]
```

</details>

With `session.start` at `auto`, a planner's `herd spawn` runs without asking; a start from anyone else still waits at `click` (step 4 below). `dispatch.next` is herd's own start of the next item. herd files it only when you add the `[dispatch]` table, and runs it by itself only when that table sets `max_workers` ([below](#dispatch)). `pr.merge` merges a ready item's pull request, or adds it to the merge queue, in the repositories `[merge]` names ([below](#merge)). `close.done` closes a finished worker or reviewer, and `worktree.remove` removes the worktree of a session `close.done` closed; herd files them only when you add the `[cleanup]` table ([below](#cleanup)). `review.start` starts a reviewer for a ready item's pull request; herd files it only when you add the `[reviews]` table ([below](#reviews)). `merge` is a reserved name that isn't built ([What herd doesn't do yet](../guide/limits.md)).

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `levels."<kind>"` | level | step 1 below | the level of one kind |
| `local.start` | `"click"` or `"auto"` | `"click"` | whether a `local` caller's start waits for a click |
| `away.kinds` | kinds | the six shown | what an away window may raise |
| `away.new_work` | kinds | `["dispatch.next"]` | added only to a window opened with `--new-work` |
| `away.max_hours` | integer | `16` | the longest an away grant may last |
| `caps."<kind>"` | `{ per_session = n }` | the three shown | how many commands of a kind may run per session |
| `[dispatch]` | table | absent | with the table, herdd files `dispatch.next` when an item becomes ready; without it, herdd files none |
| `dispatch.max_workers` | integer | `0` | `1` or more: herd may start items by itself, and this many workers may run at once before `dispatch.next` waits. `0` or no key: herd starts none by itself and files cards |
| `dispatch.max_workers_per_plan` | integer | `0` | how many workers may run at once in one plan before `dispatch.next` waits; `0` = no limit of its own. It doesn't let herd start anything by itself |
| `[cleanup]` | table | absent | with the table, herdd files `close.done` for each session that is safe to close, then `worktree.remove` for its worktree; without it, herdd files neither ([below](#cleanup)) |
| `[reviews]` | table | absent | with the table, herdd files `review.start` when an item's ready gate passes a head with no verdict; without it, herdd files none |
| `reviews.rounds` | integer, 1 or more | `2` | how many reviewers herd starts for one item, one per head, before it stops and tells you ([below](#reviews)) |
| `deny.repos` | `owner/name` list | `[]` | repositories no git or GitHub act touches, unless a live grant names them |
| `hard_stops.paths` | path globs | `[]` | files that force an item Lit whatever its lane says ("Lanes" below) |
| `band_labels.risk` | text | `"risk:"` | the label prefix a lane's `max_risk` reads: the prefix, then a number ("Bands" below). Not blank, at most 50 characters |
| `band_labels.complexity` | text | `"complexity:"` | the label prefix a lane's `max_complexity` reads |
| `breakers.ci_rounds` | integer | `2` | how many heads of an item's pull request may fail CI the same way before herd hands the item back to you ([below](#breakers)); `0` = never |
| `breakers.no_progress` | integer | `4` | how many turns a worker may finish with no new commit on its branch, in a stretch herd typed into, before herd hands the item back; `0` = never |
| `breakers.fix_rounds` | integer | `2` | how many heads of an item's pull request reviewers may ask to fix before herd hands a dim or dark item back; `0` = never |
| `breakers.foreign_commits` | boolean | `true` | hand a dim or dark item back when its pull request gets a commit your `[forge]` account didn't make |
| `breakers.red_base` | boolean | `true` | hand a dim or dark item back when the branch its pull request merges into fails its checks |
| `breakers.out_of_scope` | boolean | `true` | hand a dim or dark item back when its pull request changes a file outside its lane's `match.paths` |
| `backpressure.waiting` | integer, 1 or more | none | how many pull requests and items may wait for you before a start of new work in a dim or dark lane waits too ([below](#backpressure)) |
| `[[lane]]` | tables | none | lanes: groups of items whose levels you can raise together ("Lanes" below) |
| `[presets]` | tables | none | named sets of lights you apply with one click, and how long they last ("Presets" below) |
| `[budget]` | table | none | what a lane, everything together or one item may spend before herd starts no new work there ([below](#budget)) |
| `[grades]` | table | none | the bar each lane's grades are held to: herd sets a switched lane below it Lit and tells you when a lane meets it ([below](#grades)) |
| `merge.queue` | `owner/name` list | `[]` | repositories where `pr.merge` adds the pull request to the merge queue, once it is approved ([below](#merge)) |
| `merge.direct` | `owner/name` list | `[]` | repositories where `pr.merge` merges the pull request itself ([below](#merge)) |
| `hand_back.parked` | `"cards"`, `"type"` or `"drop"` | `"cards"` | what herd does with the acts it parked while you held a session, once you hand it back ([below](#hand_back)) |

Every kind in `[levels]`, `away.kinds`, `away.new_work` and a lane's tables must be one that takes a level, and every key of `[caps]` one that acts. The kinds, their parameters and their maximum levels are in [wire.md section 8](wire.md#8-commands). `rule.exec` has no level (approving the rule is the consent), and neither do your own pane acts on the board.

herd has no `[hints]` table. A live `policy.toml` that has one is an error until you delete the table, so herd offers it for no approval; a copy you approved earlier that has one keeps loading. Deleting it applies at once. A lane earns a darker light from [`[grades]`](#grades).

### Levels

| Level | A command of that kind is |
| --- | --- |
| `off` | not made, or refused |
| `observe` | recorded as "herd would have suggested this"; nothing shown or done |
| `suggest` | shown in the Inbox for you to do by hand |
| `click` | shown with an approve button, and run when you click |
| `auto` | run |

A request you make on the board is itself the click: it runs unless the kind is `off` or herd is paused. A session whose command lands at `suggest` or `click` gets exit code 8.

### How the effective level is decided

`decide()` gives a command its level when it is made, again when you approve it, and again right before herd acts. `herd policy show KIND` prints its answer step by step, for a command of that kind with no subject: no repository and no session, a planner's `session.start`, a `pr.merge` herd files itself, and a `dispatch.next` that herd files after a watched merge, for an item herd has no answer about. With `--item ITEM` the subject is that item, so the answer has its lane ("Lanes" below); a `dispatch.next` is still taken as one a watched merge led to. A ceiling of step 4 that depends on the caller, or on what led to the item, shows in the trace of each command.

```mermaid
flowchart LR
  A["1 default"] --> B["2 policy.toml"]
  B --> C["3 grants, lanes"]
  C --> D["4 ceilings"]
  D --> E["5 deny, caps"]
  E --> F["6 your request"]
  F --> G["7 pause"]
```

1. Start from the built-in default: `click` for `session.start`, `session.close`, `pr_session.start`, `session.wake` and `pr.merge`; `off` for `merge`; `suggest` for the rest.
2. Use the level in the approved `policy.toml`, if it sets one.
3. Raise to the level of a live grant that names the kind and matches the subject, but only from `suggest` or higher: `off` and `observe` beat any grant. A lane grant matches when the command's item is in that lane and nothing holds the item Lit ("Lanes" below). Where several grants apply, the highest wins. Grants apply only while an approved profile is loaded. A switch raises here, before the ceilings of step 4, so a `dispatch.next` that a lane's table raises to `auto` is still held by both `dispatch.next` ceilings there. In the trace the `lane` line follows `grants`, and each ceiling that holds is a `cap` line after it.
4. Clamp to the built-in ceilings:
   - `merge` never goes above `click`.
   - `pr.merge` stays at `click` unless herd filed it itself, after the item's ready gate passed. It also stays at `click` while a hard stop is in play on the pull request: it changes a file `[hard_stops]` names at that head, or herd hasn't read all its files. While `[grades]` sets an `audit`, it also stays at `click` for an item of a lane until that many of the lane's items are done ([below](#grades)), and while you hold one of the item's sessions (**Take over**). Each of these has its own line in the trace; the hard stop line names the file. None holds your own request on the board.
   - `nudge.comments`, and a PR session for comments, stay at `click` on a public repository unless `review.public_auto` is set. A repository herd hasn't read as private counts as public.
   - `session.start` stays at `click` for every caller except a planner session, and a `local` caller when `[local] start = "auto"`.
   - `dispatch.next` stays at `click` unless the approved `policy.toml` has a `[dispatch]` table that sets `max_workers` to 1 or more. This ceiling has its own line in the trace, and `herd policy show dispatch.next` prints it.
   - `dispatch.next` stays at `click` unless a merge herd watched led to it: herd saw the pull request of an item the item depends on open and then merged, that was the last of the item's dependencies to become `done`, and the item and its dependencies haven't changed since. It also stays at `click` for an item herd already has an answer about: an earlier `dispatch.next` of it that you dismissed, that ran, or that was refused for good ([below](#dispatch)).
   - `session.start` and `dispatch.next` of a `todo` item in a dim or dark lane stay at `suggest` while as many pull requests and items wait for you as `[backpressure]` sets ([below](#backpressure)). Your own request on the board isn't held.
   - `session.start` and `dispatch.next` of a `todo` item stay at `suggest` once its lane spent its `[budget]` for the day, or everything herd counts spent the `total` ([below](#budget)). Your own request on the board isn't held.
   - A kind that types into a pane is refused (`no_composer`) when herd has no screen patterns for that harness version.
   - A session you guard (**Ask first** on the board, `herd guard SESSION guarded`) holds every act on it at `click`, unless the request is your own on the board.
   - A session you took over is held: a kind that types into its pane is refused (`held`) whoever asks, you included, and so is every other act on it that isn't your own request on the board. This holds for a kind without a level too, such as `pane.reply`. [wire.md](wire.md) section 8, "Take over and hand back", says what herd does with what it parks.
   - A session herd holds itself, because herdr restored it outside its sandbox, is held the same way, but its `session.restart` goes on at its level: it closes the pane without typing ([section 5](#sandbox), "Every harness").
5. Refuse it when the repository is in `[deny]` and no grant names it, or the session has used up its `[caps]` for the kind.
6. Your own request on the board runs, unless step 2 gave `off` or step 5 refused it.
7. If herd is paused, a command that would run waits as a suggestion instead (reason `paused`).

Each of the three times decides something else:

| When | What the level decides |
| --- | --- |
| the command is made | how it is stored: at `auto` it is approved with no click, at `click` or `suggest` it waits, at `observe` it is only logged, at `off` it is refused |
| you approve it | whether your click counts: the level must still be `click` or `auto` |
| right before herd acts | whether it still runs. Who approved it is stored with the command, and it counts here |

Right before herd acts:

- A command **you approved** runs at `click` or `auto`. The click was your decision, and a level that fell from `auto` to `click` in the meantime doesn't take it back.
- A command **herd approved by itself**, because its level was `auto` when it was made, runs only while its level is still `auto`. If the level has fallen, it doesn't run. At `click` it goes back to waiting for you as a card with an approve button, and the card says why: "its level fell from auto to click before herd acted: the away window that raised it has ended". Approve it and it runs.
- At `suggest` a command goes back to waiting as a suggestion, and at `observe` or `off` it is refused, whoever approved it.

So work that herd queued for itself stops when what let it run is gone: an away window or a lane's switch ended or was revoked, its item was forced Lit, you lowered the kind or took `max_workers` out of `policy.toml`, a `dispatch.next` ceiling of step 4 holds now, backpressure holds the start, or herd can no longer match the approved `policy.toml` to an approval of yours (section 9). Pause holds everything. This is one rule for every act kind, typed or started. herd tells the two cases apart by what is stored with the command, never by its level: a card you approved while its level happened to be `auto` is yours.

A command that went back this way stays where it is. herd approves no stored command a second time, so nothing runs it but your click, and it expires like any other card. Going back gives it no new time: it keeps the expiry it was made with, which for a nudge herd filed is ten minutes after it was made. Its stored trace is the decision that sent it back, with a last line `sent_back` ([wire.md](wire.md) section 7).

### Grants and away windows

A grant raises some kinds to `auto` (or `click`) for a while; an away window is a set of grants. `[away]` bounds every away grant, yours included: it names only kinds from `kinds` and `new_work`, and ends at most `max_hours` after it was made. A window asked for longer is refused (`bad_param`, "a grant lasts at most N hours"), not shortened. A grant never lifts `off`, `observe`, a cap, a `[dispatch]` limit, the deny list, pause, or the `click` ceiling on `session.start`. When you tighten `[away]`, herd trims the live grants at once, ends any left with no kind (`grant.ended`, `why: "clamped"`), and raises one notice.

A window lets herd run a command only while the window is open. A command herd approved inside the window and hasn't acted on when the window ends doesn't run: a nudge that was waiting for the pane to rest, say, or a start that was next in line. It waits for you instead, at the level it has without the window: at `click` as a card with an approve button, at `suggest` as a suggestion ("How the effective level is decided" above). The same holds for a grant that ends early, and for one that a tightening trimmed. What herd had already begun isn't undone.

### Lanes

A lane is a group of items whose levels you raise together, for a while, without touching the rest. herd has no lane until you write one, and a lane changes nothing until it is switched. Lanes go at the end of `policy.toml`:

```
[[lane]]
name = "docs"
match = { repo = "example-org/docs" }
dim = { "nudge.continue" = "click" }
dark = { "nudge.continue" = "auto", "nudge.ci" = "auto", "session.wake" = "auto" }
max_hours = 8

[[lane]]
name = "research"
match = { kind = "research" }
dark = { "nudge.continue" = "auto" }
max_hours = 12
```

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `name` | lowercase letters, digits and `-`, at most 32, starting with a letter or a digit | required | the lane's name, unique in the file |
| `match.repo` | `owner/name` | any | only items of this repository |
| `match.plan` | plan id | any | only items of this plan |
| `match.kind` | `pr`, `direct`, `research` or `task` | any | only items of this kind |
| `match.paths` | path globs, at least one | any | only items whose pull request changes files, and only files these globs match ("Paths" below) |
| `dim."<kind>"` | `"click"` or `"auto"` | none | what the dim light raises in this lane |
| `dark."<kind>"` | `"click"` or `"auto"` | none | what the dark light raises in this lane |
| `max_hours` | integer, 1 or more | required | the longest a switch of this lane may last |
| `max_risk` | integer | none | the highest `risk:N` label a switch of this lane still takes ("Bands" below) |
| `max_complexity` | integer | none | the highest `complexity:N` label it still takes |
| `max_files` | integer | none | the most files a pull request may change for a switch of this lane to take its item |
| `max_lines` | integer | none | the most lines it may change, added and deleted together |
| `shadow` | `true` or `false` | `false` | record what the dark light would do, without doing it ("Shadow" below); the lane needs a `dark` table |
| `sandbox` | `true` or `false` | `true` | start the lane's sessions in their sandbox while it is dim or dark (section 5, "Sandbox"); `false` starts them as a Lit lane does |
| `schedule` | table | none | when the lane opens by itself ("Schedules" below) |

An item is in the first lane, in file order, whose match fits it; a lane with no `match` takes every item that reaches it, which is all an owner with one repository needs. An item in no lane is always Lit. A table names only kinds that take a level, never above the kind's ceiling (`merge` at most `click`).

A lane has a light. It is **Lit** until it is switched, and a Lit lane changes nothing: every kind runs at its level from `[levels]`. A switch is a grant that names the lane and a light, `dim` or `dark`. You set a lane's light with `herd lane` or on the board under Settings, Autopilot, Lanes (`lane.switch`, [wire.md](wire.md) section 8): dim or dark makes a switch of the whole table for that light and ends the lane's earlier switch, and Lit ends it. A `grant.create` with `origin = "lane"` also makes one switch. While it is live, a command about an item of that lane is raised to the level the lane's table for that light gives its kind (step 3 above). Everything else about grants holds: a switch never lifts `off`, `observe`, a cap, a `[dispatch]` limit, the deny list, pause or a ceiling of step 4. An away window works beside a switch: where both apply, the higher level wins.

The lane bounds its switches, yours included: a switch names only kinds from the lane's table for its light and ends at most `max_hours` after it was made. A switch follows the approved file. It raises each of its kinds to the level the table gives that kind now, so a lower level in a table reaches a live switch at once, and a higher one as soon as you approve it; the switch itself doesn't change, and it keeps the kinds it was made with. When you take a kind out of a table, lower `max_hours` or remove the lane, herd trims the live switches at once, ends any left with no kind (`grant.ended`, `why: "clamped"`), and raises one notice.

Setting a light is yours. From the board you set it at once. From a session or a shell, dim and dark wait in the Inbox for you, as a `grant.create` from them does, and approving takes a second click; nothing they ask for goes past the lane's table or its `max_hours`. Lit only takes away, so it runs at once for anyone. A light set to dim or dark lasts until the time you give, and at most `max_hours`: herd ends it sooner when the time you give is later. A `grant.create` with `origin = "lane"` that asks for longer is refused instead (`bad_param`), and so is a light for a table the lane doesn't have.

You can end a switch before its end time: Lit on the lane (`herd lane NAME lit`, or **Lit** under Settings, Autopilot, Lanes), **Revoke** on its line under Settings, Autopilot, or a `grant.revoke` command that names the grant, or one with `origin = "lane"` for every live switch. Ending an away window (`herd away --end`, or **End now** on the board) ends no switch.

In a dim or dark lane herd starts Claude Code inside its own sandbox and Codex, Pi and Cursor inside `srt`, each with a token of its own (section 5, "Sandbox"). Lit starts are unchanged, and so are the starts of a lane that says `sandbox = false`. Turning a lane's sandbox off waits for your approval; turning it back on applies at once.

When a switch ends, at its time or because you revoked it, the commands herd had approved under it and not yet acted on don't run. Each waits for you at the level its kind has without the switch, with an approve button at `click`, and says that the switch of its lane has ended.

An item can be **forced Lit**: no switch applies to it, whatever its lane's light. It is forced Lit while it has at least one **hold**. A hold records what made it, the reason, who made it and when. Holds are told apart by what made them and for whom, never by their text. Seven things make a hold:

- A `lit.force` with a reason. Anyone may force an item Lit, since that only tightens. Each caller has a hold of its own on an item: you, each session, and the shells on this machine (which share one). A caller's later `lit.force` replaces that caller's own hold and no other.
- herd, when a change moves the item into a lane (next paragraph). An item has at most one hold of this kind, and no command lets anyone write or change it.
- herd, when the item's pull request changes a file of `[hard_stops]` ("Hard stops" below).
- herd, when the item's pull request goes past its lane's band ("Bands" below).
- herd, when a breaker trips on the item ([`[breakers]`](#breakers) below).
- herd, when the item's sessions spent another whole `[budget] item` ([`[budget]`](#budget) below).
- You, when you take over a session of the item ([wire.md](wire.md) section 8, "Take over and hand back"). Each session you take over has a hold of its own, with a reason such as "w-3b is taken over (fixing the config by hand)", and handing that session back lifts it and no other hold. A session with no item, such as a planner, holds nothing. If the session ends while you hold it, the hold stays until you hand the session back by its id or clear the hold. herd's own hold of a session herdr restored makes no hold: its restart runs at the level the item's lane gives it.

Only you lift a hold: with `lit.clear` or **Clear** on the item's panel, or, for a take over, by handing the session back. You can lift one, several or all of an item's holds. A clear that someone else asks for waits in the Inbox and lists every hold it would lift, as herd read them when the clear was filed. Approving it lifts those holds and no other: a hold made after the clear was filed stays, and if one of the listed holds has gone or reads differently by then, the approval lifts nothing and says so. The switch of its lane reaches the item again once its last hold is lifted.

A hold also stops what herd had queued for the item. A command about the item that herd approved by itself under the lane's switch, and hasn't acted on when the hold is made, doesn't run: it waits for you and says that its item was forced Lit. Lifting the hold afterwards doesn't run it either; your approval does. One kind differs in what follows: for a `dispatch.next` that herd filed, herd withdraws that waiting card (`superseded`) and files a new one once it may run the item by itself again ([`[dispatch]`](#dispatch) below), so after you lift the hold under a live switch the worker starts without another click.

An item's lane follows its repository, plan and kind as they are now, and for a lane that matches on paths, the files of its pull request ("Paths" below). Its plan and kind never change, but its repository can: a worker or a planner can set it with `herd item set`, a plan note can name another one, and a `plan.import` with `overwrite` can replace it. Only you turn a light down, so a change like that never puts an item under a switch, not even an import you approve: its card names the lane each item lands in. When it lands the item in a lane it wasn't in, herd puts a hold on the item with a reason such as "moved into lane docs when its repository changed", whether or not that lane is switched. The hold names the caller whose change moved the item: the session or shell that ran `herd item set` or filed the import (not you, who approved it), or herd for a plan note. A later move into another lane replaces it with the hold of that move. A `lit.force` never touches it, whatever its reason says and in either order: an item that was forced Lit and then moved has both holds, and so has one that was moved and then forced. A clear someone asked for before the move doesn't list the move's hold, so approving it leaves the item Lit; a clear asked for after the move lists it, and you read it on the card before you approve. Clear the item once you have looked. An item made in a lane's repository is in the lane from the start, and a change that moves an item out of every lane forces nothing, since an item in no lane is Lit anyway. This hold looks only at repository, plan and kind, so it leaves out lanes that match on paths.

`herd policy show` lists the lanes with their light and the live switches, and `herd policy show KIND --item ITEM` prints the decision for a command of that kind about that item: its lane, the light, and the grant behind it. It names no session, so it leaves out what depends on one: the `no_composer` check of step 4 and `[caps]`. Each command stores the trace of its own decision. The board shows every item's lane and light, and why. `herd lane` (or `herd lights`) lists the lanes with their light, their schedule, later start, grades and shadow record when they have them, and the presets.

#### Schedules

A lane can open by itself, at the same time on the days you name. Give it a `schedule`:

```
[[lane]]
name = "docs"
match = { repo = "example-org/docs" }
dim = { "nudge.continue" = "click" }
dark = { "nudge.continue" = "auto", "nudge.ci" = "auto", "session.wake" = "auto" }
max_hours = 8
schedule = { days = ["mon", "tue", "wed", "thu", "fri"], from = "23:00", until = "07:00", light = "dark" }
```

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `schedule.days` | `mon` to `sun`, at least one | required | the days it opens on, by the day its opening starts |
| `schedule.from` | `HH:MM` | required | when it opens |
| `schedule.until` | `HH:MM` | required | when it closes; at or before `from` means the next morning |
| `schedule.light` | `"dim"` or `"dark"` | required | the light it opens at; the lane needs a table for it |
| `schedule.timezone` | IANA name, such as `"Europe/Paris"` | the machine's | the clock `from` and `until` are read on |

When daylight saving time changes the clock (`schedule.timezone`'s, or the machine's), herd reads `from` and `until` on the clock as it is that night:

- A time the clock skips, such as `02:30` on the night it jumps from `02:00` to `03:00`, is the first minute after the jump: the lane opens (or its opening ends) at `03:00`.
- When the clock skips both `from` and `until`, such as `from = "02:00"` and `until = "03:00"` on that night, the opening has no length and the lane doesn't open that night. herd appends `lane.skipped` with `why: "clock"` and raises a notice that says so. The next opening opens as usual.
- A time the clock shows twice, such as `02:30` on the night it goes back from `03:00` to `02:00`, is the first of the two. The lane opens once that night, and an opening that ends then ends at the first one.

An opening may last at most the lane's `max_hours`. At `from` herd sets the lane's light as you would with `herd lane docs dark --until 07:00`: the lane's live switch ends, and a switch of its light's whole table runs until `until`. Each opening appends `lane.opened` and raises one notice that says what opened and until when ([wire.md](wire.md) section 6). You end it as any switch, with Lit.

Your hand wins over the schedule. When the lane has a live switch at `from` that no opening of its schedule made (one you set, one you approved, or a later start's), the opening doesn't replace it: herd appends `lane.skipped` with `why: "owner"` and raises a notice that your switch stands, with its light and end. The next opening after your switch ends opens as usual. A switch an earlier opening made is replaced.

The schedule is part of the `policy.toml` you approve, and approving it is the loosening: a new schedule, or one that opens more, waits for your approval like a new lane (section 4). It opens first at its first opening after you approved it, and only while the approved profile checks out (section 9). After that herd decides each opening once:

- **Skip it.** **Skip next** on the lane's row of the board, or `herd lane NAME skip`, skips the next opening, or the one under way that hasn't opened yet. It applies at once, from anyone, since it only takes away (`lane.skip`). The opening after it opens as usual. Lit alone doesn't skip anything: it ends the lane's switch now, and the next opening still opens. To do both, use **Lit, skip next** on the lane's row, or `herd lane NAME lit --skip-next`. It skips first and then turns the lane Lit, so the opening can't come between the two.
- **Paused.** Nothing opens while herd is paused. An opening due then is skipped with a notice, and resuming opens nothing: the next one opens as usual.
- **Asleep.** When the machine slept or herdd wasn't running through openings, only the newest opens, late, if its time hasn't ended; the notice says how many passed. One whose time ended is skipped with a notice.

Each opening that doesn't happen appends `lane.skipped` with the reason. `herd lane` and the board show each schedule, its next opening, and the one you skipped.

#### A later start

`herd lane docs dark --from 23:00 --until 07:00` asks for a switch that starts later: nothing changes until the next time your clock shows `23:00`, and then the lane opens as a schedule's would, with `lane.opened` and a notice. On the board it is **From** next to the lane's buttons. It is set and approved like any light: from the board at once, from a shell or a session it waits for your approval. A lane has at most one later start, and a new one replaces it. Lit on the lane cancels it, and so does Today. While herd is paused at its time it doesn't open, with a notice, and it doesn't wait for you to resume.

#### Presets

A preset sets every lane's light in one go, and you approve it once. **Today** sets every lane Lit, which ends every lane's switch; it is always there. Any other preset is yours to write, by a name of your own, under `[presets]` in `policy.toml`:

```
[presets.night]
lights = { docs = "dark", research = "dark" }
until = "07:00"

[presets.evening]
lights = { docs = "dim" }
for = "4h"
```

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `presets.<name>` | lowercase letters, digits and `-`, at most 32 | none | a preset; `today` is herd's own |
| `presets.<name>.lights."<lane>"` | `"lit"`, `"dim"` or `"dark"` | `"lit"` | the light it gives that lane |
| `presets.<name>.until` | `HH:MM` | none | its switches end the next time your clock shows this |
| `presets.<name>.for` | `90m`, `8h`, `1d` | none | its switches last this long |

A preset may also be just its lights, `night = { docs = "dark" }`, with no length. A lane a preset doesn't name is Lit under it. Each lane named must be in the file, and a `dim` or `dark` must name a light whose table raises something. Give `until` or `for`, not both, and neither to a preset that only turns lanes Lit. Applying a preset is one `lane.switch` with every lane in it, so it is set, approved and ended like a light you set by hand, each lane held to its own table and `max_hours`. `herd lane --preset night` applies one for its own length; `--until` or `--for` overrides it, and a preset with no length needs one. `--from` starts it later. The board has a button for each preset you wrote.

#### Paths

A glob names files from the repository's root, with `/` between folders. `*` matches any run of characters within one name, `?` one character, and `**`, only as a whole name, any number of folders. A glob with no `/` matches a file's name in any folder: `*.tf` matches `infra/main.tf`, and `CLAUDE.md` matches `crates/app/CLAUDE.md`. A glob with a `/` matches the whole path: `.github/**` matches `.github/workflows/ci.yml` and not `docs/.github/x`. A glob may not start or end with `/`.

herd reads the files of an item's pull request from GitHub with the rest of the pull request, for the pull requests of open items: up to 100 files, and the number it changes in all. The files are everything the pull request changes against its base, at its head. `match.paths` fits an item only when herd has read every file its pull request changes and each one matches a glob. An item with no pull request, one whose files herd hasn't read, one that changes nothing and one with more than 100 files are in no lane that matches on paths; the next lane that fits takes them. So an item's lane can change with a push: a push that leaves the docs folder moves the item out of a docs lane. herd puts no hold on an item for that, since the files are what the lane is for, whoever recorded the pull request on the item. The hard stops are what keep an item Lit.

#### Bands

A band bounds what a lane's switch takes. `max_risk` and `max_complexity` read the pull request's labels: a lane with one keeps an item Lit while its pull request carries a `risk:N` (or `complexity:N`) label with `N` above the bound. A pull request with no label of that kind changes nothing: the lane's switch reaches the item, unless another band of the lane, such as `max_files` or `max_lines`, keeps it Lit. `max_files` and `max_lines` read the size of the change at its head: how many files it changes, and how many lines it adds and deletes together. Of several labels of one kind, the highest counts; case and spaces don't matter, so `Risk: 45` reads as `risk:45`.

The label names are yours. `[band_labels]` names the prefix each band reads, the prefix then the number:

```
[band_labels]
risk = "size/"           # max_risk reads size/1, size/2, ...
complexity = "effort-"   # max_complexity reads effort-3, ...
```

Without the table they are `risk:` and `complexity:`. Another prefix waits for your approval, since it can read a lower number off the same pull request.

Past a band, the item stays in the lane and Lit: the switch doesn't reach it, the item's panel says why ("example-org/app#12 is labelled risk:70, above the 50 lane docs takes", or "example-org/app#12 changes 640 lines at bbb2222, more than the 400 lane docs takes"), and the lane layer of a trace has `band` with that sentence. herd also puts its own hold on the item (source `band`) and raises a notice, once for each head of the pull request, as it does for a hard stop. The drop is for good: when the label comes back inside the band, or the next push is small again, the item stays Lit until you clear the hold. A later head that is still past the band holds the item again, also after you cleared it. While the hold stands, no merge of the item runs, yours included ([`[merge]`](#merge)).

An item with no pull request, and labels or a size herd hasn't read, count as outside the band too, never as a low one: the item stays Lit with the reason on its panel. That isn't a hold, since herd didn't read anything past the band. Once herd reads a label or a size inside the band, the switch reaches the item again.

Whoever may label the pull request can change the band an item reads. Taking a label off doesn't bring the light back once herd read it above the band, but a pull request labelled low from the start, or not labelled at all, goes dark. If your lanes count on labels, have them set before the switch reaches the work, or bound the size with `max_files` and `max_lines` too. A band picks the items a switch is for; the hard stops guard files.

#### Hard stops

`[hard_stops]` lists files no lane's light may reach. While the approved `policy.toml` has a lane, herd checks the pull request of each open item at every read: when it changes a file one of the globs matches, herd puts its own hold on the item (source `hard_stop`) and raises a notice. The hold names the pull request, the file, the head and the glob, such as "example-org/app#12 changes .github/workflows/ci.yml at bbb2222, a hard stop (.github/**)". When herd has read only some of a pull request's files, or GitHub answered the pull request without its files, it can't rule a hard stop out and holds the item too. An item has at most one hold of this kind, and no command lets anyone write or change it.

The ready gate reads the pull request from GitHub again before it passes, and this check runs on that read, in the same transaction. So the gate never passes a head herd hasn't checked: a read that fails stops the gate (`facts_stale`), and a read without all the files holds the item Lit before anything herd files after the gate, such as `review.start` or `pr.merge`, is decided.

herd makes the hold once for each head of the pull request, so a push is checked at the first read after it, within one poll (`forge.poll_active_s`). When you clear it, it stays cleared until the next push. A pull request's files are everything it changes against its base, so the next push holds the item again while the pull request still changes that file: herd can't tell from the list whether the push touched it again. A hard stop holds an item in any lane, a lane whose `match.paths` names the file included. With no lane in `policy.toml`, herd makes no such hold, since nothing could raise the item. The hold stops what herd had queued for the item, as every hold does (above), and every merge of it, yours too, until you clear it ([`[merge]`](#merge)).

#### Shadow

A lane with `shadow = true` runs as if it were dark, on paper. While the lane isn't dark, each command about one of its items is decided as always, and its trace ends with a `shadow` line when the dark light would have decided it differently: the level dark gives, and whether herd would have run it by itself. Nothing else changes. The command waits, runs or is refused as its own level says, and herd starts nothing because of the shadow. Your own request on the board has no shadow line.

`herd lane` and the Lanes card under Settings, Autopilot show, for a lane in shadow, how many of its latest commands (up to 30) dark would have run, and what you did with them: approved, dismissed, or still waiting. That is the record to read before you switch the lane dark for real. Turning `shadow` on or off applies at once (section 4).

### `[merge]`

`[merge]` says what `pr.merge` does in each repository. A repository it doesn't name gets nothing merged, at any level.

```
[merge]
queue = ["example-org/app"]    # add the pull request to the merge queue once it is approved
direct = ["example-org/docs"]  # merge it
```

- `queue`: for a repository with an auto-approver and a merge queue. herd adds the pull request to the merge queue (`enqueuePullRequest`) once GitHub says it is approved, and never merges it itself. If the base has no merge queue, the act fails (`no_queue`).
- `direct`: herd merges the pull request (`mergePullRequest`), with the method GitHub gives as the default for herd's account in that repository, when the repository allows it, else the only method the repository allows. With several allowed and no default among them the act fails (`method`): herd never picks one.

A repository may be in one list only. Both acts name the head the item's ready gate passed (`expectedHeadOid`), and herd checks before it asks: the item is `ready`, the pull request is open, not a draft and still at that head, GitHub reported the head's own checks and they are green, no review thread counts, and no change was requested. Right before it acts herd reads the pull request from GitHub once more and checks the same again, and GitHub itself refuses the request when the head moved in between. A request herd couldn't finish knowing whether GitHub did it ends `unknown` and is never retried; the next read of the pull request tells.

herd files a `pr.merge` by itself, as herd, once for each head that passes the ready gate in a repository `[merge]` names: under `queue` once the pull request is approved. At `click` its card waits 10 minutes; one that expired, like one you dismissed, doesn't come back for that head, so merge it yourself then. It files none while `pr.merge` is `off`, for an item a breaker, a band, a `lit.force`, a hard stop or its budget holds, or while the forge's last read says the act would be refused, and a card whose item isn't ready at that head any more is withdrawn. Adding a repository, or moving one from `queue` to `direct`, waits for your approval; taking one out, or moving it to `queue`, applies at once.

What a hold of the item does to a merge depends on what made it ([Lanes](#lanes)):

- A breaker, a band, a `lit.force` or a hard stop stops every merge of the item, yours too. A breaker and a `lit.force` each say hands off, a band hold says the pull request read past what its lane takes, and a hard stop's hold says it changed a file no light may reach. That one stands after a later push takes the change out again, until you clear it: herd doesn't merge a pull request that touched such a file on your behalf without you looking. herd withdraws its waiting card (reason `held`), and a merge you ask for, from your shell or the board, is refused (`held`). The refusal names the hold and how to lift it: **Clear** on the item's panel, or `herd item lit ITEM --clear --hold ID`. Once you lift it, herd files the same head again. A hold herd doesn't know stops a merge too.
- The item budget holds herd's own merge (it files none), but not yours: a merge spends nothing.
- While you hold one of the item's sessions (**Take over**), herd's own `pr.merge` waits for your click even at `auto`, and its trace says why. Yours runs: you are at the keyboard, and the merge names the head the gate passed, so a push of yours makes it refuse anyway.
- While a hard stop is in play on the pull request's head, herd's own merge also waits for your click, hold or no hold: herd makes the hold only while `policy.toml` has a lane. A move into a lane changes nothing for a merge.

### `[local]`

A `local` caller is any process on herd's socket without a herd pane: your shell, a script, a command rule's own `herd` call, or an agent that dropped its pane variables. herd can't tell these apart. With `start = "auto"`, their `session.start` runs at the level of steps 2 and 3, as a planner's does. Sessions, rules and herdd keep the `click` ceiling. `pr_session.start` has no such ceiling for any caller.

### `[caps]`

A cap counts the commands of a kind that ran in one session (`done`, `running` or `unknown`); for `session.wake`, only a wake that gave its line, typed or through a hook. Past the cap, the command is refused. herd counts the nudges, `session.wake` and `session.restart`; a cap on another kind counts nothing. Without a `[caps]` table, herd uses the three shown. herdd files at most one wake per batch of unread news, so the wake cap bounds how often a session that never reads is pointed at it.

### `[breakers]`

A breaker hands an item back to you when its worker goes round in circles, or the item goes somewhere you didn't approve while a lane's switch reaches it, and herd stops working the item by itself. Three signals about the worker trip it for any item:

- `session.looping`: the item's pull request failed CI the same way at `ci_rounds` heads. The same way means the same failing checks and the same first line one of them says (a check run's title, a status's description), such as "test: assertion failed: widget.len() == 3". Or a push brought the pull request back to the files of an earlier head (the same tree), so the work went back to where it was. A new commit of the same files as the head before it, such as an amended message, is no loop.
- `session.no_progress`: the worker finished `no_progress` turns since its last progress, and herd typed into it in that stretch (a nudge or a wake that ran). A turn ends each time the worker comes to rest after working, whoever set it going, so the start's own turn counts and so do yours. Progress is a new commit on the item's branch, the first read of a new head of its pull request, the session's start or restart, your hand back after a take over, and for a research item a report of the worker's. herd reads the branch with git where the worker works, or in the clone of the item's repository under `paths.repos_root`, so a commit counts before it is pushed. An item that records no branch counts the commits of the worker's own worktree. Edits that aren't committed are no progress, and neither is a milestone. Turns you drive alone never trip it, nor does a session you hold.
- `session.usage_limited`: the harness said the account hit a usage limit. Claude Code says it with its `StopFailure` hook (`rate_limit` or `billing_error`), and herd's Pi extension with a failed model call whose error reads as a rate or usage limit, a quota or HTTP 429 ([harness.md](harness.md) section 8). Codex and Cursor tell herd nothing of the kind.

Four more trip only an item whose lane is dim or dark when herd sees it, so with no lane, or with every lane Lit, they do nothing:

- `pr.foreign_commit`: a new head of the item's pull request brings a commit that your `[forge]` account didn't make, so another person or a tool pushed to the branch. herd reads who made each of the pull request's last 20 commits. A commit is made by its committer, or by its author when GitHub committed it for them on the web (an edit, an applied suggestion, **Update branch**). Your workers commit as you, so a merge of the base branch or a rebase by the worker is theirs. A commit GitHub ties to no account and that no bot signs is one herd can't tell about: it doesn't trip, and the pull request's facts show `by: null` for it. Your own push, from the same account, looks like the worker's.
- `pr.out_of_scope`: a new head changes a file outside the `match.paths` of the lane the item was in at the head before. The item leaves that lane as it would anyway, and the hold keeps it Lit until you clear it. An item in a lane without paths never trips it.
- `pr.base_red`: the head of the branch the pull request merges into fails its checks: every check on it, not only the required ones. herd reads it with the pull request, on every read, so switching a lane dark while the base is red trips at the next read. It trips once per head of that branch: after you clear it, the next red head trips it again.
- `item.fix_rounds`: the item's reviewer sessions gave it a counted `fix` verdict at `fix_rounds` heads. A `merge` without the evidence it needs counts as `fix`, as it does everywhere; a verdict for an old head doesn't count, and neither does a planner's or yours. Two verdicts for one head count once. The count starts with the item, whatever its light then.

When one trips, herd puts its own hold on the item (source `breaker`), so the item is forced Lit and no switch reaches it. herd withdraws what it filed for the item and its worker that still waits (reason `breaker`), and raises one card that names the signal and what herd saw, such as "demo/3b is handed back to you: breaker on session.looping: example-org/app#12 failed CI the same way at 2 heads, the last bbb2222 (test: assertion failed: widget.len() == 3)". While the hold stands, herd files nothing of its own for the item: no nudge, no wake, no judge, no `dispatch.next`. Your commands and the worker's still run. Look at the pane, take over or answer the worker, then clear the hold on the item's panel (`lit.clear`), and herd works the item again.

A breaker counts per item and trips once for each head that loops, once for each stretch without progress and once for each usage limit the harness reports. A clear lasts until the next one: one more head that fails CI the same way trips it again, while a different failure starts its own count. A stretch without progress that you cleared doesn't trip again until the worker makes progress; `[caps]` still bounds herd's nudges in it. The first three work with or without a lane, since they also stop herd's own nudges at any level. Without the table, herd uses the values shown. `0` or `false` turns one off.

### `[backpressure]`

Dark lanes can open pull requests faster than you can review them. Backpressure stops herd starting new work there while too much waits for you, so the work in hand gets finished first.

```
[backpressure]
waiting = 5
```

While at least `waiting` pull requests and items wait for you, a start of new work in a dim or dark lane drops to `suggest`: a `session.start` or `dispatch.next` of an item that is still `todo`. It waits in the Inbox as a suggestion with **Do it now**, its trace has a `cap` line that says why, and a planner's `herd spawn` gets exit code 8. A start in a Lit lane, or of an item in no lane or forced Lit, isn't held, and neither is your own request on the board. Finishing work isn't held either: nudges, wakes, PR sessions, and a worker resumed on an item that has moved past `todo`.

What waits for you is the review queue. herd counts an item that isn't `done` or `closed` when:

- it is `ready`: its worker reported `ready` and the ready gate passed;
- it is `draft` and its latest counted verdict is `merge`, given for the head it has now;
- herd reads its pull request as open, not a draft, approved, with no failing or pending check and no conflict: what the PRs screen shows under Ready to merge.

Each pull request counts once, however many items record it and however many of these hold; an item with no pull request counts by itself. Until its item is `ready`, a pull request that is a draft, waits for checks or a review, has threads to answer or had changes requested doesn't count: herd can't tell it from work in progress, and most of it is the worker's to move. Nor does a `fix` verdict. Only pull requests that an item records count, so one you opened by hand isn't in the queue, even when the PRs screen shows it.

herd counts the queue each time it decides a start, so backpressure lifts by itself as soon as fewer wait: a pull request merges, a `fix` sends an item back to `draft`, an item is closed. Nothing is stored for it and no notice is raised. A start herd had approved by itself and not run yet goes back to waiting when backpressure comes on, like any command whose level fell ("How the effective level is decided" above). A `dispatch.next` that herd filed while backpressure held it is filed again when it lifts, and runs if herd may start the item by itself ([`[dispatch]`](#dispatch) below). A planner's start stays in the Inbox until you run it with **Do it now** or the planner asks again.

The board shows a banner with the queue while backpressure is on ([Use the board](../guide/board.md)), and `herd policy show session.start --item ITEM` prints the `cap` line. Without the table there is no backpressure, and with no lane it holds nothing, since only dim and dark lanes are held. A new table or a lower `waiting` applies at once; a higher one, or taking the table out, waits for your approval (section 4).

### `[budget]`

A budget caps what a lane's sessions spend in a day. Once they spent it, herd starts no new work in the lane until local midnight. A total budget does the same for everything herd counts in a day, and a budget per item holds one item that spent too much. Nothing that runs is stopped or paused.

```
[budget]
warn_percent = 80
lanes = { docs = 5.0, app = 20 }
total = 40
item = 10
```

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `warn_percent` | integer | `80` | the share of a daily budget, 1 to 100, at which herd warns you |
| `lanes.<lane>` | number | none | US dollars the lane's sessions may spend in a local day, more than 0 and at most 10000; the lane must be in this file |
| `total` | number | none | US dollars everything herd counts may spend in a local day: every lane, items in no lane, planners, and herd's own calls (the judge and the supervisor); more than 0 and at most 10000 |
| `item` | number | none | US dollars an item's sessions may spend in all, more than 0 and at most 10000: each time they spend this much more, herd holds the item |

herd counts a lane's spend from the cost ledger: the tokens of each session's transcript, priced with your `[prices]` (section 2). A session counts against the lane its item is in now, and the day is your local day, by the time each response was written. herdd reads the transcripts every 30 seconds, so a lane can pass its budget by what its sessions spend in that time.

- At `warn_percent` of the budget herd raises one notice for the day: "Lane docs spent $4.10 of its $5.00 budget today (82%)".
- At the budget, a start of new work in the lane drops to `suggest`: a `session.start` or `dispatch.next` of an item that is still `todo`, whatever the lane's light. It waits in the Inbox as a suggestion, its trace has a `cap` line ("budget: lane docs spent $5.10 today, at least its $5.00 [budget], so a start there waits for you until midnight") and a planner's `herd spawn` gets exit code 8. herd raises one notice for the day.
- Your own request on the board isn't held, and nothing already running is touched: the worker that spent the budget goes on, with its nudges and wakes.
- At local midnight the day's spend starts again from nothing, and so does every start. A start herd had approved by itself and not run yet goes back to waiting when the budget is reached, like any command whose level fell; a `dispatch.next` held by it is filed again the next day.
- Until herdd has counted a lane's spend after it starts, or if it can't read it, starts in the lane wait as well (fail closed).
- A session herd could not read (no transcript yet, a file it can't parse, a harness it doesn't read) and a model with no price don't count. The board lists them, and once a day per lane a notice says the budget sees less than was spent. A session that just started has no transcript yet, so the notice waits 10 minutes for its first write.

`total` works like a lane's budget for everything at once. It counts what the lanes count, plus sessions of items in no lane, planners, and the calls of the judge and the supervisor (section 6). Past it, a start of new work anywhere drops to `suggest` ("budget: herd counted $40.20 today, at least the $40.00 total [budget], so a start waits for you until midnight"), with one notice at `warn_percent` and one at the total. Its notice of what it could not count also names the judge's and supervisor's calls whose program reported no cost. The supervisor on shift goes back on call too. With `[transcripts]` naming no folder, `total` counts only herd's own calls, and a notice says so.

`item` counts what an item's sessions spent in all days, not per day. When they pass a whole `item` budget ($10, $20, $30 with `item = 10`), herd holds the item Lit, like a tripped breaker: the item's panel shows a hold made by herd, and herd starts, restarts, nudges, wakes and merges nothing for it, withdraws its own commands for it that wait (reason `budget`), and runs no judge on it. One notice says so. You can still start, nudge or close its sessions yourself, or merge it, and a planner can still ask, at its usual level. Lifting the hold gives the item another budget's worth; herd holds it again at the next whole budget. A done or closed item is not held, and herd's own calls don't count against an item.

The board shows each lane's spend and budget, the total and where each item is held next, and a banner while a lane or the total is over ([Use the board](../guide/board.md)). The supervisor also has its own budget (section 6). A new table, a new or lower budget, or a lower `warn_percent` applies at once; a higher one, or one taken out, waits for your approval (section 4).

### `[grades]`

Grades say how a lane's work went, so you can tell when a lane has earned a darker light. herd grades each lane over its latest runs and holds the grades to a bar. Below the bar, herd ends the lane's switch. At the bar, herd tells you once and changes nothing: only you set a light darker.

```
[grades]
runs = 20
pass = 90
false_positives = 5
overrides = 10
audit = 50
```

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `runs` | integer, 1 to 30 | `20` | how many runs a lane needs before herd grades it |
| `pass` | integer, 0 to 99 | `90` | independent review must pass more than this percent of the runs |
| `false_positives` | integer, 1 to 100 | `5` | fewer than this percent of the runs may be false positives |
| `overrides` | integer, 1 to 100 | `10` | fewer than this percent of the runs may have an override of yours |
| `audit` | integer | `50` | herd's own merges in a lane wait for your click until this many of the lane's items are done; `0` = no audit |

A key you leave out takes the default, and the defaults are Pulumi's bar: 20 runs, more than 90% passed, under 5% false positives, under 10% overrides, and you see the first 50. Without the table herd grades nothing and holds no merge for the audit.

What herd counts, all from its own event log:

- **A run** is an item that is `done` or `closed` and got at least one counted verdict from a reviewer session ([An independent review](../guide/agents.md)). It belongs to the lane the item is in now, and it is as new as the event that finished it. A lane's grades cover its newest 30 runs.
- **Passed**: the reviewer's first counted verdict on the item was `merge`. Under the evidence rule that means every "Done when" bullet had a passing row; a `merge` herd counted as `fix` didn't pass.
- **A false positive**: you gave a counted `fix` for a head that a reviewer had passed, or a commit reverted the item's merged pull request (below).
- **An override**: you dismissed a command about the item that herd, a rule or a session filed, you forced the item Lit (`lit.force`), you took over one of its sessions, or you closed the item yourself (`herd item close`, on the board or from a shell).

Each share is a count of runs, compared without rounding: with 20 runs, more than 90% is 19 passed, and under 5% is no false positive. A lane with fewer runs than `runs` isn't graded.

What herd does with the grades, every 10 seconds while the log moves:

- A lane below the bar loses its switches, dim or dark (`grant.ended`, `why: "demoted"`), and herd raises one notice that says what fell short. While the lane stays below the bar, herd ends any new switch of it the same way, with one notice each time. A Lit lane below the bar is left alone.
- A lane that meets the bar and is lighter than its darkest table gets one notice that it has earned a darker light. Nothing changes until you set its light. The notice on the board has a button, such as "Set docs Dark until 18:00", that files the same `lane.switch` as `herd lane docs dark --until 18:00`; your click on it is the switch. The button is there while the lane still meets the bar and is lighter than that light. herd says it again only after the lane fell below the bar in between; if a lane it praised falls below the bar while Lit, one notice says so.

**Reverts.** While the table is there, each poll of the forge also reads the newest 100 commits of the branches that the graded runs' pull requests merged into, at most 10 branches a poll. A commit newer than a run's merge commit reverts it when its message has one of these lines, the words git and GitHub write:

- `This reverts commit <sha>`, where `<sha>` is the merge commit, or at least its first 7 hex digits. `git revert` writes this.
- `Reverts owner/name#N`, the whole line, naming the pull request. GitHub's Revert button writes this in the new pull request's description, and a squash merge of it keeps it.

herd counts a revert once per run, as a false positive, and raises one notice about the item, such as "Commit bad0000 on main reverts example-org/docs#2, the pull request of demo/d2. herd counts it against lane docs: the run is a false positive in its grades". herd counts nothing looser: a title that only looks like the pull request's, a revert written by hand under other words, a revert of one commit of a pull request that was rebased in, or a revert more than 100 commits back from the branch's head when herd reads it. A revert of the revert doesn't take the count back.

`policy.show`, `herd lane` and the Lanes card under Settings, Autopilot show each lane's grade and why, with how many of its false positives were reverts. A pull request you close after a reviewer passed it isn't counted.

A new table, fewer `runs`, a higher `pass` or `audit`, or fewer `false_positives` or `overrides` applies at once, and so does a lane set Lit by it. The opposite, or taking the table out, waits for your approval (section 4).

### `[dispatch]`

The table is the switch for filing. herdd files `dispatch.next` only while the approved `policy.toml` has a `[dispatch]` table, and the table may be empty. Without it herdd files none, whatever the level of `dispatch.next`, inside any away window and under any lane's switch, so a profile that never asked for dispatch gets no cards and no starts from it. The example profile shows the table commented out.

`max_workers` is the switch for starting. herd runs a `dispatch.next` by itself only while the table sets `max_workers` to 1 or more. With the table and no `max_workers`, or `max_workers = 0`, step 4 keeps every `dispatch.next` at `click`, at any level in `[levels]`, inside any away window and under any lane's switch: herdd files a card for each item that becomes ready, and you approve the start. There is no setting for "start as many as are ready". `max_workers_per_plan` alone changes none of this.

Adding the table loosens, so it waits for your approval (section 4). Taking it out applies at once: herdd stops filing, and withdraws every `dispatch.next` it filed that still waits (`dismissed`, reason `dispatch_off`). Your own `dispatch.next` on the board needs no table and no `max_workers`.

With the table, when an item is `todo`, every item it depends on is `done`, it has no worker and no start waiting, and its plan is active, herdd files `dispatch.next` for it: one for each time the item becomes ready. A dependency that herd can't see done keeps the item waiting: a key in its note's `depends_on` that no item has yet, one herd made no edge for because it would close a cycle, or a `depends_on` given in words ([data.md](data.md) section 4). Running it starts the item's worker on the path `herd spawn` takes ([wire.md section 8](wire.md#dispatchnext)).

Its level decides what you see, as for any kind:

| `dispatch.next` at | When an item becomes ready |
| --- | --- |
| `off`, `observe` | nothing is shown or started |
| `suggest` (the default) | a card in the Inbox says why ("3a merged; 3b can start"); **Do it now** starts the worker |
| `click` | the card has an approve button |
| `auto` | herd starts the worker, if `max_workers` is set and herd may start the item by itself ([below](#what-herd-starts-by-itself)); otherwise the card has an approve button |

An away window raises it to `auto` only when you open it with `--new-work`. A lane's switch raises it for that lane's items when the lane's table for the light names `dispatch.next`, and for nothing else ("Lanes" above). A card you dismiss doesn't come back while the item stays ready, unless the item is given a dependency that became `done` after the card was made: then herd files a new card. Either way a window for new work doesn't start the item. A card that only waited, for an item herd may start by itself (below), is filed again and runs when the level rises to `auto`; for any other item it stays a card. A card waits `[watch].suggestion_ttl_h` hours and then expires; herd doesn't file it again at the same level, and does when the level has risen.

#### What herd starts by itself

Above `click`, herd starts an item by itself only when `[dispatch]` sets `max_workers`, a merge it watched led to the item, and herd has no answer about the item yet. All of this must hold:

- the approved `policy.toml` has a `[dispatch]` table with `max_workers` at 1 or more;
- the item depends on at least one item;
- the last of those to become `done` did so because herd read its pull request as open and, on a later read, as merged;
- the item and its dependencies haven't changed since (the branch herd itself recorded on the item in a start that then met a herdr outage is no change);
- no earlier `dispatch.next` of the item, from herd or from you, was an answer: one you dismissed, one that ran (whatever came of the start), or one that was refused for good. Refused for good is every refusal except one for the level alone (`off`, or `observe` right before herd acts), the item not being ready, and something the item lacked (`repo`, `worktree_exists`). A command that expired, was stored `observed`, or that herd withdrew itself, is no answer, and neither is one that met a herdr outage (`refused` with reason `herdr_down`, or `failed` with reason `herdr_unavailable`).

That is the case the kind is for: the pull request of 3a merges, and 3b starts.

Every other ready item stops at `click` (step 4 above) and waits as a card with an approve button:

- an item that depends on nothing, which is ready as soon as it's made;
- an item made after what it depends on was already done;
- an item whose dependency was added or removed, or that was changed with `herd item set` or through its note, after its last dependency was done;
- an item whose last dependency became `done` in any other way: it arrived `done` from a plan note or a `plan.import`, its pull request had already merged when herd first read it, it was recorded on a pull request herd already knew as merged, or its merge was recorded with `why: "pr merged"`, which doesn't say whether herd watched it ([data.md](data.md) section 4);
- an item that is ready again after an answer. Inside one readiness herd files nothing more after an answer. When the item is then given a dependency that became `done` after the answered command was made, it is ready anew and gets one more command, and that one stops at `click` however the dependency became `done`. So nobody can turn your dismissal, a failed start or a refusal by the deny list into a start by adding a dependency.

herd reads all of this from its own event log: when it made the item, when the item last changed, and how each dependency became `done`. It doesn't use the dates on an item, because a note or an import writes those: a dependency dated in the future, or an item dated in the past, changes nothing. With the forge off (`[forge] kind = "none"`) herd watches no merge, so `dispatch.next` never runs by itself: at `auto` every ready item is a card with an approve button.

The reason is who can make an item ready. A planner, a shell with `herd item add` or `herd item set`, and any process that writes a note in a plan folder can all make an item, change its dependencies, bring in a dependency that is already `done`, or record an item on an old pull request, and the item records the harness, permission mode and model its maker named. None of them can start a worker without your click by asking for one (`session.start` stops at `click` for them, unless you raised it), so none of those acts starts one either.

What this doesn't cover: the same callers can make an item that depends on unfinished work, or record an item on a pull request that is still open (or that herd last read as open), before you open a window or while it is open. When herd then watches that pull request merge, the item that waited starts by itself at `auto`. A merge counts the same whoever made it, herd's own `pr.merge` included, and herd can't tell why it was made. So if you run plans at `auto`, look at what the plan holds before you open the window, and remember that an item added later counts as well. To have every start wait for you, keep `dispatch.next` at `click` or lower, open no window for new work, and switch no lane whose table raises `dispatch.next`.

#### The limits

`max_workers` and `max_workers_per_plan` limit how many workers run at once, across every plan and in one plan. A worker counts while its session is `starting` or `live` and its item is neither `done` nor `closed`, whoever started it. Past a limit herd runs no `dispatch.next`: the item waits, and herd files it when a worker ends or its item is done, the item that has been ready longest first. Nothing fails. A limit that is set holds your own `dispatch.next` too (`precondition`, reason `cap`), but not `session.start`: `herd spawn` and a planner's starts are never held by them. Without `max_workers`, only `max_workers_per_plan` (if you set it) holds the cards you approve.

What a change to them does:

| Change | Class | Effect |
| --- | --- | --- |
| set `max_workers` (from none or `0`), or raise it | loosens | waits for your approval; then herd may start items by itself, up to that many workers |
| lower `max_workers`, to `1` or more | tightens | applies at once |
| take `max_workers` out, or set it to `0` | tightens | applies at once; herd starts no item by itself and files cards |
| set or lower `max_workers_per_plan` | tightens | applies at once |
| raise `max_workers_per_plan`, take it out, or set it to `0` | loosens | waits for your approval |

When `max_workers` goes, herd is back to cards at once. A `dispatch.next` that waited to run by itself, because a limit had sent it back to wait for room or pause held it, is withdrawn (`dismissed`, reason `superseded`) and filed again at the level it has now, as the table at the top of this section says: at `click`, where a missing `max_workers` leaves it, a card with an approve button; at `suggest` a card with **Do it now** and no approve button; at `observe` or `off` nothing you see. The same happens when its level falls another way, at the end of a window for new work, say: with `dispatch.next` at `suggest` in `policy.toml`, that is the `suggest` card. A `dispatch.next` that herd had approved by itself and was about to run is checked once more right before the start: if its level is below `auto` by then, it doesn't start. At `click` or `suggest` it waits as the card of that level, which says why; at `observe` or `off` it ends `refused` ("How the effective level is decided" above). herd leaves that card alone, as it leaves any card, and files the item again only if the level rises to `auto` once more. A command you approved yourself isn't taken back, and neither is a start herd had already begun.

A card that waits for you is not a worker. It takes room only among the cards: herd files no new card while the workers and the waiting cards together fill a limit that is set, so it shows no more cards than that limit leaves room for. It never holds back a start herd may make itself. If more cards wait than a limit allows (you lowered the limit after they were filed, say) and the level rises to `auto`, herd starts as many as there is room for and the rest go on waiting.

#### While herdr isn't connected

herdd files no `dispatch.next` while herdr isn't connected, at any level: a start could only fail, and a card would run out its hours while you can't act on it. Nothing is stored for the item, no notice is raised, and when herdr is back herdd files what became ready in the meantime as if nothing had happened. A waiting `dispatch.next` whose item is no longer ready is still withdrawn.

The check of `dispatch.next` refuses while herdr isn't connected (`precondition`, reason `herdr_down`), for herdd's command and for yours. At approval the card stays as it is. Right before herd acts, the command ends `refused`, reason `herdr_down`. If herdr goes away after that, before herd has asked it to start the agent (`agent.start`), the start ends `failed`, reason `herdr_unavailable`, however far it had got: asking for its pane, waiting for the pane's shell, or checking the pane one last time. Whenever one of those comes to nothing, herd asks whether herdr went away before it ends the start, and herdd's connection to herdr answers, the same one that says whether herdd files a `dispatch.next` at all: herdr went away when herdd has lost that connection, or has connected anew (a restart). herdd may learn that a moment after the start's request failed, so herd has herdd read herdr again and waits for the answer. A request that could not connect to herdr at all ends the start the same way without that question, since nothing reached herdr. No agent was started. A start that makes a worktree asks herdr first (a `ping`), so a herdr that is gone by then costs no worktree; a `ping` with no answer counts as herdr being away, whatever herdd's connection says. Neither ending is an answer about the item, neither raises a notice, and herdd files the item again when herdr is back; they count only toward the 8 commands an hour herdd files for one item. If herdr goes away after the `ping` was answered, the worktree stays, and so does the branch herd recorded on the item for it. Neither is in the way of the start herdd files next: it runs in that worktree instead of being refused `worktree_exists`, and herd's own write of the branch isn't a change of the item, so herd may still run the new command by itself. That holds when herdr goes away more than once: a start that met an outage before it came to its worktree doesn't put the worktree in the way either. A pane the start had made before herdr went away stays as it is: herd sends nothing more to it, and the next start makes its own. The same goes for a pane herdr may have made for a request it never answered.

Three endings are not the outage. An `agent.start` that herdr took and never answered ends the start `unknown`. So does a request for the pane that herdr took and never answered while it is still there: herdd has read herdr twice more since, over the connection it had. And a start that fails while herdr is there keeps its own reason and is final, with one notice ([below](#when-herd-doesnt-start-an-item)).

One limit: herd knows that herdr went away only from herdd's connection to it. herd waits up to 7 seconds for herdd to lose herdr or to read it twice more; normally that takes a moment. If neither has happened by then, herdr counts as there, and the start ends with its own reason. And because a start that met an outage raises no notice, a herdr that keeps dropping in the middle of starts, or that answers herdd but not a start's `ping`, can use up the 8 commands an hour for an item without a word: the item stays `todo`, and herd files it again in the next hour.

#### When herd doesn't start an item

A `dispatch.next` that herd filed and that was refused or failed raises a notice that names the item and the reason, so an item herd won't start is never silent. One refused only for its level (`level_off`, or `level_observe` when the level fell to `observe` right before herd acted) raises none and says nothing about the item: herd files the item again when the level is higher. Refused because the item lacks something (`repo`: a `pr` item with no repository; `worktree_exists`), herd files it again once the item has changed since the refusal. That change is later than any merge that led to the item, so herd doesn't run the new one by itself: at `auto` it is a card with an approve button. Removing a worktree that was in the way doesn't change the item, so herd doesn't file again after that: start the item with `herd spawn`, or with `herd spawn --force` to use the worktree that is there, as the notice says. After any other refusal, and after a start that failed, herd files no second one while the item stays ready: start it with `herd spawn`. The one exception is a start that met a herdr outage ([above](#while-herdr-isnt-connected)). If the item is later ready anew, herd files one more, and that one stops at `click` when the earlier one was an answer ([above](#what-herd-starts-by-itself)).

If the last start of an item ended `unknown` (herdd stopped while it ran, or herdr never answered), herd dispatches nothing for that item, yours included, until a later start of it has run to an end. An agent may be sitting in the pane: look at it, then use `herd spawn`.

Only herd itself and you on the board can send `dispatch.next`.

### `[cleanup]`

The table is the switch. herdd closes finished sessions and removes their worktrees only while the approved `policy.toml` has a `[cleanup]` table. The levels of `close.done` and `worktree.remove` say what happens, as for any kind, and a kind at `off` is never filed. Its two keys say how long and how much herd keeps of a worktree it removes ("Rescues" below):

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `rescue_days` | integer | `30` | days herd keeps a rescue (1 to 3650); then it drops the ref and the folder |
| `rescue_max_mb` | integer | `64` | the most of a worktree's ignored files herd copies, in megabytes (0 to 4096) |

More days or megabytes apply at once. Fewer of either waits for your approval, since the next cleanup pass drops the rescues that are then too old. The example profile shows the table commented out. Adding it waits for your approval (section 4); taking it out applies at once.

With the table, herdd looks every 30 seconds and files, as herd:

- `close.done` for each session that is safe to close by the board's own rule: a live worker or reviewer that rests, whose item is `done` or `closed`. One per session: after a `close.done` you dismissed, that expired or that was refused, herd files none again. It files none while herdr isn't connected, for a session you took over, for one it didn't start, or for an item a breaker or its budget holds.
- `worktree.remove` for the worktree of each session a `close.done` closed, once. A session you closed yourself keeps its worktree.

A card waits `[watch].suggestion_ttl_h` hours and then expires. Before herd removes a worktree it asks `wt` about it, when it files the command, when you approve it and right before it acts, and keeps the worktree for the first reason that holds:

| Reason | The worktree |
| --- | --- |
| `live_agent` | another session of herd's runs in it |
| `unknown` | `wt` gave no answer, or couldn't read one of its facts, such as a folder in it that it has no permission to read (the notice names the folder); when it was last touched doesn't count, since herd doesn't use it |
| `gone` | `wt` lists no worktree there |
| `in_use` | a process, a live session, a shell, a pane, a config file or a lock holds it: anything `wt` names, also what `wt rm` only warns about, such as a shell at its prompt in it or a live session that mentioned its path. Nobody is there to look, so herd waits until nothing holds it; the notice names each holder |
| `dirty` | has changed or untracked files, ignored files worth keeping, commits on no branch, or submodules |
| `open_pr` | its item's pull request is open |
| `after_merge` | its item's pull request merged, and that pull request's head is an ancestor of the worktree's head: a commit was made after it (a worktree behind the merged head, such as when a commit was pushed from GitHub's page, gets `unpushed` or `not_merged` instead) |
| `unpushed` | its branch has commits that are on no remote and in no merged pull request |
| `not_merged` | its branch isn't merged |

A branch is merged when it is in the default branch, has no commits of its own, or its head is the head of the item's merged pull request as herd last read it from GitHub. The last one covers a squash merge after GitHub deleted the branch. herd removes only worktrees under `[paths].worktrees_root`, with `wt rm`, which checks once more for unsaved work and never deletes the branch.

`dirty`, `after_merge`, `unpushed`, `not_merged` and `gone` wait for you: herd doesn't ask again, and for all but `gone` a `cleanup` notice names the worktree and the reason. Remove it yourself with `wt rm` when you're done with it. The other reasons pass by themselves, and herd asks again on its next look; the first time a worktree is kept for one of them, a `cleanup` notice says why, once per worktree and reason, so you know why it stays.

#### Rescues

`wt rm` deletes the worktree's folder with everything in it, the ignored files `wt` reads as made again by a build included. So right before it, herd keeps a rescue of the worktree. Without one it removes nothing: the command ends `failed` (`rescue`) and a `cleanup` notice says why.

- A ref on the worktree's head in the repository, `refs/herd/rescue/<item>/<first 12 characters of the head>`, such as `refs/herd/rescue/issues/app-12/abc1234def56` (the session's id in place of the item when it has none). The commits stay reachable after the branch goes.
- A folder `state/rescue/<time>-<session>/` with `rescue.json` (the ref, the head, the worktree, the repository and when), `files/` (the worktree's ignored files, smallest first, at most `rescue_max_mb` in all) and `left-out.txt` (every ignored path herd didn't copy, one path and size or reason a line: the files past `rescue_max_mb`, links, files and folders it couldn't read or that went away while it copied, names that aren't UTF-8, sockets and other special files, and, one line each, the folders a build makes again; at most 256 KB, then a last line says how many more there were). herd doesn't copy what `wt` reads as made again by a build (its `clean.regenerable_names` and `clean.regenerable_suffixes`, such as `node_modules` and `target`), so those don't use up `rescue_max_mb`. When anything else was left out, a `cleanup` notice says so after the removal and names `left-out.txt`.
- A copy that fails for any reason but the file being gone or unreadable (a full disk, an I/O error) fails the rescue, so herd removes nothing. When herd can't keep a rescue, it takes back the folder and the ref it made.

To list the refs, `git for-each-ref refs/herd/rescue/` in the repository's clone. To get a commit back, `git branch <name> refs/herd/rescue/...`. To get the files back, copy them out of `files/`. To drop one rescue now, `git update-ref -d <ref>` and delete its folder. On every look herd drops the rescues older than `rescue_days`, ref and folder both; a ref that a newer rescue of the same item at the same head still names stays until that one goes. `rescues.list` gives the board every rescue with its folder, ref and repository ([wire.md](wire.md) section 7, "Reads for the board").

### `[reviews]`

The table is the switch. herdd files `review.start` only while the approved `policy.toml` has a `[reviews]` table, and the table may be empty. Without it herdd files none, whatever the level of `review.start`, inside any away window and under any lane's switch. The example profile shows the table commented out.

With the table, herdd files a `review.start` for a `pr` item each time its ready gate passes a head that has no verdict yet: the item is `ready`, the gate passed that head since the item last changed state, herd reads the pull request at that head, and nobody gave a verdict for it. herdd files one per head, whatever became of it: a card you dismissed, one that was refused or ran, and one that expired don't come back for that head. Such a card waits 10 minutes, so at `suggest` or `click` a head you didn't get to in time has no reviewer from herd (start one with `herd pr-session`). Running it starts a reviewer on the path of `pr_session.start` with task `review`, with the same checks, worktree, harness (`[roles.reviewer]`) and first prompt ([wire.md section 8](wire.md#reviewstart)).

| `review.start` at | When the gate passes a head with no verdict |
| --- | --- |
| `suggest` (the default) | a card with **Do it now** |
| `click` | a card with **Approve start** |
| `auto` | herd starts the reviewer |
| `observe`, `off` | nothing you see; at `off` herdd files nothing |

`rounds` bounds how many reviewers herd starts for one item. Each head herd started a reviewer for is one round: a `review.start` that was approved, ran, or ended `done` or `unknown`. A card you dismissed, one that was refused, failed or expired, and one stored `observed` use none. Once an item has had `rounds` of them, herdd files none for its next head and raises one notice for that head (`notice.raised`, kind `review`, counted in `review-cap:<item>:<sha>`): review the pull request yourself, or start a reviewer with `herd pr-session`. A reviewer started with `pr_session.start` uses no round.

herdd waits while a reviewer of the item is at work: `starting`, or `live` and not resting. A reviewer that rests holds nothing back, such as the one of the round before once it gave its verdict. It stays in its pane, and the new reviewer starts beside it.

herdd files none while herd is paused or herdr isn't connected, and none for an item a breaker or its budget holds; what became due meanwhile is filed afterwards. A card that waits is withdrawn once its head isn't due any more (`dismissed`, reason `not_due`): the item left `ready`, its pull request moved to another head, or a verdict for that head came. A `review.start` that herd filed and that was refused for another reason than its level raises a notice that names the item and the reason.

Adding the table, or raising `rounds`, loosens and waits for your approval (section 4). Taking the table out, or lowering `rounds`, applies at once. Without the table, or while `review.start` is `off`, herdd withdraws every `review.start` it filed that still waits (`dismissed`, reason `reviews_off`).

Only herd itself and you on the board can send `review.start`. A planner, a shell or a rule starts a reviewer with `pr_session.start` (`herd pr-session`).

### `[hand_back]`

What herd does with its own acts that it parked while you held a session ([wire.md section 8](wire.md#take-over-and-hand-back)), once you hand the session back. Your note, if you wrote one, is always typed first.

```
[hand_back]
parked = "cards"
```

| `parked` | After the hand back |
| --- | --- |
| `cards` (the default, also with no table) | herd files each parked act that still holds again, but one it would run by itself waits for your click instead, as a card with **Approve** on the board. Nothing is typed after your note until you approve it. An act at `suggest` stays a card without **Approve** |
| `type` | herd files each parked act that still holds again at its level, so one at `auto` is typed after your note by itself |
| `drop` | herd files nothing again: your note is all the session gets. Each parked act is listed as `dropped` in the hand back's result |

With `cards` and `type`, what no longer holds is withdrawn first: an act whose item is done or closed, or whose incident closed. Only herd's own acts are looked at again, and only after a hold of yours, never after herd held a session herdr restored. The hand back's `result.parked_acts` names the setting it ran under.

Setting `parked = "type"` loosens and waits for your approval (section 4). `cards` and `drop` apply at once.

## 4. What applies at once and what waits

Any process running as you can write the profile, agents included. So a change that loosens anything waits for your approval on the board, and herdd keeps running on the approved copy until then. herdd checks `profile/` every second.

```mermaid
flowchart TD
  A["A profile file is saved"] --> B{"Does it check out?"}
  B -->|no| C["Notice with file and line, herd keeps the approved copy"]
  B -->|yes| D{"Approved a profile before?"}
  D -->|no| G["One ack waits in the Inbox"]
  D -->|yes| E{"Free, or only tightens?"}
  E -->|yes| F["Installed at once"]
  E -->|no| G
  G --> H["You approve on the board"]
  H --> I["Copied to state/acked, herd runs on it"]
```

| Class | Keys and files | A valid change |
| --- | --- | --- |
| unchanged | a change of comments, spacing or order only | changes nothing |
| free | `[layout]`, `[web]`, `digest.at`, deleting `[hints]`, the `[phone]` table, a lane's `shadow`, the poll and timing numbers of `[forge]` and `[watch]`, `linear.poll_s`, `intake.poll_s` | applies at once |
| direction | `[levels]`, `[caps]`, `[dispatch]`, `[cleanup]`, `[reviews]`, `[deny]`, `[away]`, `[local]`, `[hard_stops]`, `[breakers]`, `[backpressure]`, `[budget]`, `[grades]`, `[merge]`, `[[lane]]`, `[presets]`, `[hand_back]`, `review.never_mention`, `intake.labellers`, `[notices]`, `[probe].newer` in `harness/` | applies at once if it only tightens; otherwise waits |
| guarded | everything else (`[band_labels]`, `herdr_socket`, `digest.file`, `[sandbox]`, `[linear]` and the rest of `[intake]` among them), `rules.toml`, every template and manifest | waits |

Until you approve a profile the first time, every change waits, a free one or one that only tightens included: there is no approved copy to weigh it against.

What only tightens, key by key. A change the right-hand column names, and any change not in the middle column, waits.

| Key | Applies at once | Waits |
| --- | --- | --- |
| `[levels]` | a lower level | a higher level |
| `[caps]` | a new cap, or a lower one | a higher cap, or one taken out |
| `[deny]` | a repository added | a repository taken out |
| `[away]` | fewer kinds, fewer `max_hours` | more kinds, more `max_hours` |
| `[local]` | `start` back to `"click"` | `start = "auto"` |
| `[dispatch]` | the table taken out; a lower `max_workers`, `0` or none; a new or lower `max_workers_per_plan` | the table added; `max_workers` set or raised; `max_workers_per_plan` raised, set to `0` or taken out |
| `[cleanup]` | the table taken out; more `rescue_days` or `rescue_max_mb` | the table added; fewer of either |
| `[reviews]` | the table taken out; fewer `rounds` | the table added; more `rounds` |
| `[breakers]` | a breaker that trips sooner (a lower `ci_rounds`, `no_progress` or `fix_rounds`, or one that was `0`), or a flag set to `true` | the opposite |
| `[backpressure]` | a new table, a lower `waiting` | a higher `waiting`, the table taken out |
| `[budget]` | a new or lower budget (a lane's, `total` or `item`), a lower `warn_percent` | a higher one, or one taken out |
| `[grades]` | a new table; a stricter bar (fewer `runs`, a higher `pass` or `audit`, fewer `false_positives` or `overrides`) | the table taken out; a looser bar |
| `[merge]` | a repository taken out, or moved from `direct` to `queue` | a repository added, or moved from `queue` to `direct` |
| `[hard_stops]` | a path added | a path taken out |
| `[hand_back]` | `parked = "cards"` or `"drop"` | `parked = "type"`, since herd then types parked acts by itself |
| `review.never_mention` | a handle added | a handle taken out |
| `intake.labellers` | a login taken out | a login added: it lets one more account hand herd work |
| `[notices]` | `argv = []`, or a lower `timeout_s` with the same `argv` | a new program, other arguments, a higher `timeout_s` |
| `[probe].newer` in `harness/` | taken out, or narrowed from `"minor"` to `"patch"`, with nothing else in the file changed; deleting an override that sets nothing but `newer` | set, or widened |
| `[band_labels]` | never | any change, since another prefix can read a lower number off the same pull request |

For lanes, a change applies at once when it is a kind taken out of a `dim` or `dark` table, a lower level in one, fewer `max_hours`, a new or lower `max_risk`, `max_complexity`, `max_files` or `max_lines`, a lane's sandbox turned back on, a schedule taken out, or one that opens on fewer days or at a lighter light with its times and time zone unchanged, or lanes removed from the end of the file. Anything else about a lane waits: a new lane, a new name or order, another `match` (`paths` included), a higher band or none, or a lane removed from before another one, since each of these can move items under a switch that did not cover them. So does a new schedule, or any other change to one, since it opens the lane by itself, and `sandbox = false`, since the lane's sessions then start without their sandbox. A lane's `shadow` is free: it only records.

For presets, a change applies at once when it is a preset taken out, a lane taken out of one, a lighter light in one (`dark` to `dim` or `lit`, `dim` to `lit`), a length taken out or a shorter `for`; a new preset, a darker light or any other length waits. A preset only names lights, so this is about what one click of yours applies next time, never about a switch that is live.

A new file, the first profile included, is guarded. A file with errors changes nothing: herdd keeps the approved copy, raises a `profile` notice once per copy that names the file, the line and the error ("herd keeps using the last copy that loaded"), and lists the errors in a `config.loaded` event when it starts.

How approval works:

1. herdd files one `ack` command, waiting with no expiry, that lists every guarded file that waits with its content hash. The Inbox shows each file's diff and the full `argv` of any command rule.
2. You approve it on the board; one approve covers every listed file. In one transaction herdd copies each file that still has its listed hash to `state/acked/`, stores the hash as `ack:<file>` and appends `policy.loosened`.
3. When another file starts to wait, or a listed file changes again, herdd withdraws the open `ack` and files a new one with every waiting file and its current hash, so you never install a copy you didn't see. At each start herdd files an `ack` for waiting files if none is open.
4. You may edit any listed file in the review and approve your version instead (`ack.approve_edited`). herdd checks it with the rest of the profile and refuses it, with file, line and message, on any error. Otherwise it keeps the agent's version in `state/agent-versions/` and writes yours over the live file. If the file changed since you opened it, the approve is refused, so a later write by an agent is never lost. This is the only write herdd makes under `profile/`.

### Editing from the board

The owner can write `profile.toml`, `policy.toml`, `rules.toml` and the profile's harness manifests (`harness/<name>.toml`) from the board's Settings (wire.md section 7, `profile.read`, `profile.write` and `profile.set`). Only the owner on the web may; a session, a shell or a rule is refused (`not_allowed`). Templates are not edited there.

The board writes the live file, the same file an agent or an editor would write, so approval works exactly as above:

- herdd checks the new copy as it checks the profile when it loads it: TOML syntax (with line and column), the file's own checks, then the whole profile with this copy in it. On any error nothing is written.
- A check (`check: true`) writes nothing. It answers the errors, the diff from the approved copy and each change marked "applies at once" or "waits for your approval". One approval installs a whole file, so when a file waits every change in it waits, and the board says which of them loosen and which only wait with them.
- A write names the hash of the copy it started from, `profile.write` and `profile.set` alike. If the file changed since, nothing is written (`precondition`, `changed`) and the board offers to read it again.
- The write is atomic (a temporary file, then a rename) and keeps the file's mode.
- Then herdd scans the profile as it does every second: a change that only tightens, or a free one, applies at once; anything else files the `ack` and waits for your approval with the rest. Writing from the board never skips the approval.
- `profile.set` changes one value, a whole `[[lane]]` by its name, or a few keys as one change (`sets`), and keeps the rest of the file as it is, comments included. The board's Get started and its lane form use it: a new lane waits for your approval like any other.
- A change already waiting in the file, an agent's or one made by hand, doesn't take a `profile.set` with it. When the keys you set are the same in the live and the approved copy, herdd weighs your change on the approved copy alone. If it only tightens, or changes nothing herd decides with, it applies at once: herdd installs the approved copy with your change in it as its own install, and the change that was waiting keeps waiting for your approval. The board names what was waiting apart, as "already waiting, not from this change", never as yours. When your change sets a key the waiting change also changes, or loosens, it waits with the rest of the file and one approval covers both; the board still names the two apart. `profile.write` and the Profile files editor write the whole file, so their change is weighed as one.

## 5. Templates

Everything herd prints or types to an agent comes from `templates/`, filled with herd's own ids.

| File | Used for | Variables |
| --- | --- | --- |
| `primer.md` | printed before a herd session's contract | none |
| `contracts/<role>.md`, `contracts/fragments/<name>.md` | each role's contract and its parts | the contract variables below |
| `prompts/worker.md`, `planner.md`, `desk.md` | a session's first prompt | `{item}`, `{plan}`, `{note_path}`, `{contract_file}` |
| `prompts/reviewer.md` | a reviewer's first prompt | those four, `{pr}`, `{head_sha}`, `{worktree}` |
| `prompts/pr-<task>.md`, routine prompts | PR sessions and routines | `{repo}`, `{pr}`, `{branch}`, `{worktree}`, `{item}` |
| `nudges/<name>.txt` | the `ci`, `conflict`, `comments`, `continue` and `report` nudges | `{item}`, `{pr}` |
| `nudges/pointer.txt` | the wake line | none; one line of at most 120 characters |
| `nudges/adopted.txt` | the line herd types into an agent it adopted ([wire.md](wire.md) section 8, `session.adopt`); without it herd types the same line built in | none |
| `sandbox/<harness>.json` | the harness's sandbox settings in a dim or dark lane ("Sandbox" below) | `{cwd}`, `{herd_home}`, `{socket}`, `{spool_dir}`, `{git_common_dir}` |
| `brief.md` | the desk brief beside the digest ("The desk brief" below) | `{day}`, `{digest}`, `{digest_file}` |

Contract variables: `{name}`, `{role}`, `{plan}`, `{plan_title}`, `{item}`, `{item_key}`, `{item_title}`, `{done_rule}`, `{repo}`, `{note_path}`, `{planner_name}`, `{ticket_pattern}`, `{branch_template}`, `{update}`, `{never_mention}`, `{peer_tool}`, and `{fragment:<name>}`.

- Rendering is strict. An unknown variable or fragment makes the file invalid. An empty required value or a missing file fails the render, and nothing is started or typed. herd checks each template's variables and fragments when it reads the file, and a file under `templates/` that isn't one herd knows is an error. A required file that is missing isn't an error of the profile: it fails the render when herd needs it.
- herdd renders the approved copy, never the live file.
- No variable holds text from GitHub or Linear. A nudge tells the agent where to read; a first prompt points at the note by path. For an item an issue made, `{item_title}` is herd's own words, `the issue example-org/app#12; its title was written outside herd and is quoted in the item's note`: the title the issue's author wrote is only in the note, quoted and marked as coming from outside. For the item a pull request session makes (`adhoc/app-7`), `{item_title}` is `the pull request example-org/app#7; its title was written outside herd and is on the pull request`, since whoever opened the PR wrote its title. The board shows both titles as written.
- A typed text (a prompt, a nudge, the wake line) may not end in a `$word` or `@word` token: Codex doesn't submit such a line.
- `{repo}` must be `owner/name` with the owner in `[forge].owners`, and `{branch}` must match `[A-Za-z0-9._/-]{1,100}` with no `..` and no leading `-` or `/`, since both can come from someone else's PR. A value that fails is refused (`invalid`).

A contract includes `{fragment:<name>}` when its condition holds, and nothing otherwise:

| Fragment | Included when |
| --- | --- |
| `pr_flow` | the item's done rule is `pr_merged` |
| `direct_flow` | the item's done rule is `commit_on_default` |
| `research_flow` | the item's done rule is `report_accepted` |
| `peer_shortcut` | worker and planner use the same harness and its manifest names a `peer_tool` |
| `wait` | the manifest names a `[wake].wait_loop`; includes `fragments/wait/<that name>.md` |

The `wait` files hold the wording a harness needs to keep waiting for news. Harness tool names appear only in `peer_shortcut` and the `wait` files.

Keep the lines the example contracts carry when you edit them. Every contract starts with "Run `herd whoami`. If it does not show your session, stop and run `herd ask`." and tells the agent to ask you with `herd ask`, to message other sessions with `herd tell` (never `herdr`), and never to read or write in herd's home. The planner waits for news with `herd events --wait` and `{fragment:wait}`; the worker reads review comments only through `herd item threads`.

The example first prompts start with "Run `herd contract` and follow it.", so no prompt points into herd's home: `herd contract` prints the session's own contract in every harness, and inside a sandbox too. `{contract_file}` still works in a prompt of your own, but then the contract must let the agent read that one file.

### Sandbox

When herd starts a session for an item whose lane is dim or dark (section 3, "Lanes"), the harness starts confined. A harness whose manifest has `sandbox_args` starts inside its own sandbox; only Claude Code's has them. Codex, Pi and Cursor start inside Anthropic's sandbox runtime, [`srt`](https://github.com/anthropics/sandbox-runtime), which you install yourself (`npm install -g @anthropic-ai/sandbox-runtime`). A lit start, a start with no item (a planner, the desk, a routine), an item forced Lit or outside its lane's band, and a lane that says `sandbox = false` start unconfined, unless the session last started confined (below).

For such a start herd:

1. renders `templates/sandbox/<harness>.json` into `state/sandbox/<session>.json` (mode `0600`). Claude gets it with `sandbox_args`: `--settings <file>`, which ranks above your user and project settings and below managed ones ([settings](https://code.claude.com/docs/en/settings)). For the others it is srt's settings file.
2. reads the token `[sandbox].gh_token` names (section 2) and puts it in the pane's environment as `GH_TOKEN`. No template variable holds the token, so it never reaches the file.
3. for an srt start, writes the launcher and the control pipe ("srt" below).

The start fails before any pane opens, with reason `sandbox` and a notice that says why, when the template is missing, `srt` or the harness isn't on herdd's `PATH`, `profile.toml` names no `gh_token`, the token source fails or gives more than one word, or the rendered file doesn't confine. For Claude that means JSON that switches the sandbox on (`"sandbox": {"enabled": true}`). For srt it means JSON with the lists `network.allowedDomains`, `network.deniedDomains`, `filesystem.denyRead`, `filesystem.allowWrite` and `filesystem.denyWrite`, and no `"default": "allow"` or `"filesystem": {"disabled": true}`. herd checks these rules when it reads a template, too, by the harness the template is for.

Values are inserted JSON-escaped, and paths are canonical. herd reads the light at each start and resume: a running session keeps the settings it started with, so changing a lane's light doesn't reach the sessions already in it. The one change that does reach them is a narrower network list for srt (below).

A session that started confined stays confined until it exits. Its restart, or a resume while it is `lost`, starts it in its sandbox again, with the lane and light of the start before, even when its item has gone Lit or its lane's sandbox was turned off since; that start's `sandbox` step then says `kept` ([wire.md](wire.md) section 8). Only a take over frees it: once you took the session over after that start, its next start follows the lane. herd's own hold of a restored agent is no take over. A new session for the item, a resume of one that exited included, follows the lane.

#### Claude Code

The example's `templates/sandbox/claude.json` uses these keys of Claude Code's [sandbox settings](https://code.claude.com/docs/en/settings-reference#sandbox-settings) ([how the sandbox works](https://code.claude.com/docs/en/sandboxing)):

| Key | What it does |
| --- | --- |
| `sandbox.enabled`, `sandbox.failIfUnavailable` | the sandbox is on, and Claude won't start without it |
| `sandbox.allowUnsandboxedCommands: false` | no command may run outside it |
| `sandbox.filesystem.allowWrite` | the repository's shared Git directory, so commits work in a worktree, and herd's spool, so `herd` can queue a request while herdd is down. Claude already allows writes in the start directory. |
| `sandbox.network.strictAllowlist`, `allowedDomains` | GitHub, the npm, PyPI, crates.io and Go registries, and Anthropic's API, nothing else |
| `sandbox.network.allowUnixSockets` | herdd's socket, so `herd` works |
| `sandbox.credentials.files`, `envVars` (`deny`) | hides `~/.aws`, `~/.kube`, `~/.ssh`, `~/.config/gh` and the other credential files and variables from commands |
| `env.GH_CONFIG_DIR` | a folder that isn't there, because `gh` refuses to run when it can't read `~/.config/gh`. With `GH_TOKEN` set it needs no config. |
| `permissions.deny` with `Read(...)` | keeps Claude's Read tool out of the same folders, since the sandbox confines shell commands only |

- The sandbox confines shell commands only. Claude itself, its Read, Edit and Write tools, hooks and MCP servers run outside it, under the permission mode of the role.
- Claude honours `allowUnixSockets` on macOS only. On Linux it ignores it; use `allowAllUnixSockets` there.

#### Codex, Pi and Cursor: srt

herdr starts a harness by typing its name into the pane's shell, so herd can't put `srt` in front of it. Instead herd writes a launcher with the harness's name into `state/sandbox/<session>.bin/` (mode `0700`) and puts that folder first on the pane's `PATH`, and in `HERD_SANDBOX_BIN`. The launcher runs

```sh
srt --settings state/sandbox/<session>.json --control-fd 3 -- <harness> <herd's arguments>
```

with `srt` and the harness as herd found them on herdd's `PATH`, and the control pipe `state/sandbox/ctl/<session>` open on fd 3. The harness gets the arguments of a lit start: srt confines all of it, its own API calls included. herd then checks the pane. When its foreground process isn't srt running that command (with `node` in front or not), herd closes the pane and the start fails with reason `sandbox`.

herdr's shells on macOS are login shells, and a login shell can put its own folders in front of herd's again (`path_helper`, `brew shellenv`). Make this the last line of your shell's start-up file (`~/.zshrc`, `~/.bashrc`) so the launcher stays first:

```sh
[ -n "$HERD_SANDBOX_BIN" ] && PATH="$HERD_SANDBOX_BIN:$PATH"
```

In fish: `set -q HERD_SANDBOX_BIN; and set -gx PATH $HERD_SANDBOX_BIN $PATH`.

The pane also gets `GH_CONFIG_DIR`, a folder that isn't there (as for Claude), and `NODE_USE_ENV_PROXY=1`, so Pi and Cursor, which run on Node, send their requests through srt's proxy.

The example's `templates/sandbox/codex.json`, `pi.json` and `cursor.json` use these keys of [srt's settings](https://github.com/anthropics/sandbox-runtime#configuration):

| Key | What it does |
| --- | --- |
| `network.allowedDomains`, `deniedDomains` | GitHub, the npm, PyPI, crates.io and Go registries, and the harness's own API, nothing else |
| `network.allowUnixSockets` | herdd's socket, so `herd` works. srt honours it on macOS only; on Linux its sandbox blocks every Unix socket unless `allowAllUnixSockets` is set. |
| `filesystem.allowWrite` | the start directory, the repository's shared Git directory, herd's spool and the harness's own folder (`~/.codex`, `~/.pi`, `~/.cursor`). Nothing else is writable. |
| `filesystem.denyRead`, `denyWrite` | empty in the example. herd adds `state/sandbox/ctl/` to both at every start, so no harness sees a control pipe. |
| `credentials.files`, `envVars` (`deny`) | hides the same credential files and variables as for Claude |

- srt always refuses writes to shell start-up files, `.gitconfig`, and a repository's `.git/hooks` and `.git/config`. So `git push -u` can't record an upstream; `"filesystem": {"allowGitConfig": true}` opens `.git/config` again.
- A program that ignores the proxy variables gets no network at all.

#### Narrower network lists while a session runs

srt reads whole settings from fd 3 while the harness runs and applies new network lists to the next connection; its file rules stay as they were ([srt: updating the config while the command runs](https://github.com/anthropics/sandbox-runtime#updating-the-config-while-the-command-runs---control-fd)). When you approve a change to the template of an srt harness whose `allowedDomains` only drops hosts and whose `deniedDomains` only adds them, herd sends each of its running sessions the settings it started with and the two new lists, rewrites its `state/sandbox/<session>.json` to match, and raises one notice (`sandbox`). Any other change reaches new starts only; when the lists widen, a notice names the sessions that keep theirs. srt gives the harness `/dev/null` in fd 3, so nothing inside can write to the pipe.

#### Every harness

- With `git.create = "worker"` a worker makes its own worktree under `worktrees_root`, which the example doesn't let it write. Set `git.create = "herd"` so herd makes it first, or add your `worktrees_root` to `allowWrite`.
- herdr brings an agent back after its own restart without herd's flags or environment ([harness.md](harness.md) section 3), so a restored session runs outside its sandbox until `session.restart`. herd holds such a session when its last start ran in a sandbox and you haven't taken it over since, or its item's lane is dim or dark now and confines, as a take over does but by herd: it types nothing into the session, gives its hooks nothing and parks every act on it, so no lane's switch reaches it. Once the session rests, or is lost, and herdr has settled, herd files `session.restart` for it at the level `decide()` gives: the lane's switch may raise it, `[caps]` and pause apply, and nothing is filed while a breaker or its budget holds the item. That restart closes the pane without typing, starts the session in its sandbox again in the permission mode herd last started it in, and ends the hold. A hand back ends the hold instead and leaves the agent running as herdr restored it; herd holds each restored agent once. A Lit session that started without a sandbox gets the notice only. To let the restart run by itself, give `session.restart` a level in the lane's `dim` or `dark` table.
- `~/.ssh` is hidden, so a repository whose remote is an SSH URL can't push. git uses `GH_TOKEN` for an HTTPS remote once `gh auth setup-git` has made `gh` its credential helper for GitHub.

### The desk brief

The morning brief for your desk: what herd did, with room for what your assistant knows from its own connectors (your calendar, mail, chat, tickets). herd writes only its part. With `templates/brief.md` in the profile, each time herd writes the digest it also renders the brief and writes it beside the digest as `brief.md`, by the rules of P7 and with a header line of its own. Without the template there is no brief.

| Variable | Holds |
| --- | --- |
| `{day}` | the digest's local day, `YYYY-MM-DD` |
| `{digest}` | the digest's text, without its header line and title |
| `{digest_file}` | the digest's path |

Values go in as they are: the brief is a file for you and your assistant, never typed into a pane. The example's template ends with what the assistant adds below herd's part, and asks it to keep anything that would send, reply or change something as a draft for you. herd doesn't run the assistant, and nothing it writes in its own copy reaches herd. When the brief can't be written, herd raises a `digest` notice that says why; a digest that wasn't written has no brief.

## 6. `rules.toml`

Rules come only from the approved copy of this file. No command, socket call or agent can create or change one, and a new or changed rule waits for you (section 4). The file also holds the judge ([below](#the-judge)) and the supervisor ([below that](#the-supervisor)).

```toml
schema = 0

[[rule]]                                 # a routine: an agent session on a schedule
id = "dependency-check"
every = "168h"
do = { kind = "session.start", role = "routine", prompt = "prompts/dependency-check.md", cwd = "/home/user/repos/app" }

[[rule]]                                 # a one-shot: fires once, then is spent
id = "rebase-followup"
on = "signal.pr.merged"
where = { item = "demo/3a" }
once = true
expires = "2026-12-15T00:00:00Z"
do = { kind = "pr_session.start", repo = "example-org/app", pr = 14, task = "conflict" }

[[rule]]                                 # a command rule: a notifier
id = "notify"
on = "notice.raised"
argv = ["/usr/local/bin/notify-tool", "--title", "herd"]
timeout_s = 10
rate = "6/h"
```

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `id` | string | required | unique; 1 to 64 lower-case letters, digits and `-` |
| `on` | event kind | | fire on an event; a trailing `.*` matches a prefix |
| `every` | `<n>s`, `<n>m`, `<n>h` or `<n>d` | | fire every interval, such as `30m`, `8h`, `7d`; `n` above 0 |
| `at`, `days` | `"HH:MM"`, days | | fire at a local time on these days (`mon` to `sun`); `at` needs `days`, and `days` goes only with `at` |
| `where` | table | | with `on` only: match the event's `plan`, `item`, `session` or `repo` |
| `do` | table | | file a command: `kind` (one that takes a level) and its parameters |
| `argv` | strings | | run a program |
| `once` | bool | `false` | fire once, then never again |
| `expires` | RFC 3339 time | | when a one-shot lapses; required with `once` |
| `rate` | `"<n>/<unit>"` | `"60/h"` | with `on` only: the most it fires per second, minute, hour or day (`s`, `m`, `h`, `d`), such as `"6/h"` |
| `timeout_s` | integer | `30` | with `argv` only: seconds before the program is killed, 1 or more |

A rule has exactly one of `on`, `every` or `at`, and exactly one of `do` or `argv`. There is no cron syntax.

- C1: `argv` is an array, never a shell string. `argv[0]` is an absolute path outside `repos_root`, `worktrees_root` and `HERD_HOME`, owned by you or root and not writable by group or others. herdd checks this before every run.
- C2: The program runs without a shell, in `HERD_HOME`, and gets the event that fired it as JSON on stdin. Agents wrote parts of that event, so treat it as untrusted. Its environment is only `PATH`, `HOME`, `HERD_HOME`, `HERD_RULE_ID`, `HERD_EVENT_KIND` and `HERD_RULE_RUN` (a token for this run); its output goes to `log/rules/<id>.log`.
- C3: A `do` rule files its command as actor `rule`, at that kind's level. A rule may file only `session.start` with role `routine` and `pr_session.start`. A routine needs a `prompt` under `templates/prompts/` (written `prompts/<name>.md`, no `..`) and an absolute `cwd` under `repos_root`, `worktrees_root` or `worker_cwd`; its harness and mode come from `[roles.routine]`.
- C4: An `argv` rule files a `rule.exec` command. It has no level, but pause, `rate` and `timeout_s` apply. The program runs in its own process group, killed whole at the timeout or when herdd stops. A run cut off by a crash ends `unknown` and isn't repeated.
- C5: herd records each fire (once per period, or once ever for `once`), so a restart never fires twice. An `on` rule never fires on an event a rule caused, including whatever a command rule's program does with its token. With the rate limit, rules can't loop.
- C6: herd has no notifier of its own. To have notices sent out, name a program in `[notices]` (section 2): it gets every notice, once, in a shape that stays stable. A command rule on `notice.raised` is for reacting to a few events of your choice; section 2, "`[notices]`", says which to use.

When rules fire:

- Schedules use your local time. An `at` time the clock skips when daylight saving time starts fires at the first minute after the jump, and one it shows twice when it ends fires once, at the first (as for a lane's schedule, section 3). An `every` rule fires when herdd first sees it, then once per interval. A period missed while herdd was down fires once if herdd is back within 12 hours, and is skipped with a notice after that.
- Event rules start at the newest event, so history never fires a rule. Past its `rate`, a rule is skipped, with one notice per window.
- A rule's `session.start` always waits at `click`, in an away window too, and expires after `[watch].suggestion_ttl_h` hours. A routine doesn't fire again while its last start waits or its session is live. Past `[roles.routine] max_minutes`, herd files `session.close` at that kind's level.
- No rule fires while the approval of `rules.toml` fails the check in section 9.

### The judge

herd can ask a program what a stuck worker's last turn says before it nudges the worker to continue. Name the program in a `[judge]` table in this file. Without one, herd nudges without asking.

```toml
[judge]
argv = ["/home/user/.local/bin/claude", "-p", "--safe-mode", "--model", "claude-haiku-5-5",
        "--tools", "", "--no-session-persistence", "--output-format", "json",
        "--system-prompt", "You check on a coding agent…"]
timeout_s = 60
```

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `argv` | strings | required | the program and its arguments |
| `timeout_s` | integer | `30` | seconds before the program is killed, 1 to 600 |

When a worker has rested for `[watch] idle_stuck_min` without a milestone or a finished turn (`session.idle_stuck`, [data.md section 6](data.md#incidents)), herd reads the end of its pane and runs the program once for that stretch. The next stretch starts only after a milestone or a finished turn, so herd asks at most once per finished turn.

- Standard input is one JSON object: `session`, `name`, `role`, `harness`, `item`, `title` and `state` (the item's), `since_milestone` and `last_turn`, the last 4 KB of the pane's text. `since_milestone` says in words how long the worker has gone without a milestone: "47 minutes since its last milestone", or "2 hours 5 minutes since it started, with no milestone yet". A milestone is what the worker reports with `herd milestone`; a commit, a push or a finished turn is not one. Agents and GitHub wrote parts of `last_turn`, so treat it as untrusted.
- Standard output is the answer, one JSON object such as `{"verdict": "continue", "reason": "the tests are still to write"}`. Text around the object, such as a Markdown code fence, is ignored. `reason` is one short line.
- The answer may say what the call cost in US dollars: `cost_usd` beside `verdict`, or `claude -p --output-format json`'s envelope, whose `result` holds the answer and `total_cost_usd` the cost.

| `verdict` | What herd does |
| --- | --- |
| `continue` | files `nudge.continue`, at its level |
| `needs_user` | shows the session under Needs you, as `herd ask` does, with the reason as its question |
| `done` | records the answer and stays quiet |
| `blocked` | records the answer and stays quiet |

The judge can only hold a nudge back or ask for you: it never raises a level. herd doesn't ask it about a session you took over: the nudge is parked instead. If herd can't read the pane, or the program times out, exits non-zero or answers anything else, herd nudges as it does without a judge and raises one notice for each kind of failure while herdd runs. While herd is paused, or herdr isn't connected, herd waits to ask. With `nudge.continue` at `off` in `policy.toml`, herd never asks: no nudge could be sent.

Every answer is a `session.judged` event ([wire.md section 6](wire.md#event-kinds)): `herd events --all --kinds session.judged` lists them. The counter `judge:<session>` counts the stretches herd asked about.

The cost ledger counts each call that ran as herd's own spend: under the role `judge` and in the day's total (section 3, "`[budget]`"), never in a lane, plan or item. A call whose program reported no cost is counted as a call of unknown cost, and the board says so. herd can't read the judge's tokens: `claude -p --no-session-persistence` writes no transcript.

The program runs as a command rule's does (C1, C2 and C4), and only from a `rules.toml` you approved on the board. Two things differ: its environment is only `PATH`, `HOME`, `USER`, `LOGNAME` and `HERD_HOME`, so a CLI such as `claude` finds your sign-in, and its standard error and each answer go to `log/judge.log`.

The example profile's `rules.toml` has a judge that asks Claude Haiku through the `claude` CLI, commented out. To use it, uncomment it, set `argv[0]` to the path `which claude` prints, and approve the change on the board.

### The supervisor

The supervisor is a program herd wakes when something may need you, so you don't have to watch the board. Name it in a `[supervisor]` table in this file, then switch it on: `herd supervisor on-call` or `herd supervisor on-shift`, or Settings on the board. It is `off` until you do. On call it never acts: the most it does is post a card. On shift it may also act, inside your levels (["On shift"](#on-shift) below).

```toml
[supervisor]
argv = ["/home/user/.local/bin/claude", "-p", "--safe-mode", "--model", "claude-haiku-5-5",
        "--tools", "", "--no-session-persistence", "--output-format", "json",
        "--system-prompt", "You look after coding agents for their owner…"]
timeout_s = 60
budget_usd = 2.0
max_wakes = 40
max_tells_per_hour = 6
wake_on = ["turn_done"]
```

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `argv` | strings | required | the program and its arguments |
| `timeout_s` | integer | `60` | seconds before the program is killed, 1 to 600 |
| `budget_usd` | number | `2.0` | the most it may cost in a day, in US dollars, more than 0 and at most 100 |
| `max_wakes` | integer | `40` | the most wakes in a day, 1 to 1000 |
| `max_tells_per_hour` | integer | `6` | the most cards it puts in front of you in any hour, 1 to 60 |
| `wake_on` | strings | `[]` | more signals that wake it: `turn_done`, `judge_blocked`, each at most once |

No timer wakes it. While it is on call or on shift, herd's own code looks for these signals each time the rules run, and nothing else gets through:

| Signal | When |
| --- | --- |
| `needs_user` | a session herd started asks you something: `herd ask`, or the judge's `needs_user` |
| `breaker` | a breaker trips and holds an item ([section 3](#breakers)); each new hold wakes it once |
| `ready_idle` | an item has been ready to start for 30 minutes, no worker is working, and nothing about it waits for you |
| `pr_waiting` | an item has been `ready` for 8 hours with a pull request GitHub still shows open |
| `turn_done` | with `wake_on`: a worker finished a turn and still rests a minute later, and nothing herd filed about it waits or runs |
| `judge_blocked` | with `wake_on`: the judge answers `blocked` about a worker that rests without progress ([above](#the-judge)) |

Without `wake_on`, a finished turn never wakes it, and the judge's `blocked` stays quiet. A milestone, a merge or a permission prompt never wakes it. Each signal wakes it once, and only if it came after you last switched its mode. Wakes run one at a time, oldest first. A signal that comes while herd is paused, or after the day's budget is spent, is dropped, not saved for later.

A fuse keeps it from talking too much: once it has put `max_tells_per_hour` cards in front of you in the last hour, herd wakes it no more until the oldest of them is an hour old. A card is one of its own, or a command it filed that waits for your click. Signals wait meanwhile; none is dropped. The board and `herd supervisor` show the hour's cards and when the fuse lets go.

It never touches a session that is held: one you took over, or one herd holds because herdr restored it outside its sandbox. A signal about a held session or its item wakes nothing while the hold lasts; once you hand the session back, a signal that still stands, such as an unanswered question, wakes it then. If you take a session over while the program is answering about it, herd records the decision, files nothing and posts no card.

- Standard input is one JSON object: `wake` (`signal`, `why`, `at`), `session` and `item` (what the signal is about, or null; the item's `title`, and the one in `why`, is herd's own words for an item an issue or a pull request made, as `{item_title}` in section 5), `pr` (the item's pull request, or null), `board` (whether herd is paused, sessions working, resting, blocked and held, items by state, and how many commands wait for you), `digest` (its own `digest` lines from today, at most 20), `today` (`wakes`, `usd`, `budget_usd`), `mode` (`on_call` or `on_shift`) and `may_file` (on shift, the kinds it may file; empty on call). Agents and GitHub wrote parts of it, so treat it as untrusted.
- `session.screen` is the end of the session's terminal: control characters taken out, at most the last 2 KB, starting at a line. It is null when herd can't read the pane, or the session isn't a live one herd started.
- `pr` is what GitHub showed at herd's last read, never a fresh read: `repo`, `number`, `state`, `draft`, `head` (the head commit), `base`, `ci` and `diff`, and `read_at`. `ci` is `state`, at most 10 `failed` and 10 `pending` check names with `failed_total` and `pending_total`, `on` (the commit they ran on) and `error` (at most 200 characters), or null before herd read any checks. `diff` is `files` (how many the PR changes), `additions`, `deletions` and at most 20 `paths`. Names and paths are cut to 120 characters. `files` is null when GitHub answered without them.
- Standard output is the answer, one JSON object such as `{"decision": "tell", "text": "w-3b asks which database to use"}`. Text around the object is ignored. `text` is one short line. The envelope `claude -p --output-format json` prints is read too: the answer is its `result`.

| `decision` | What herd does |
| --- | --- |
| `silent` | records it and posts nothing |
| `digest` | adds `text` to today's running digest: the next wakes see it, and so does the daily digest |
| `tell` | posts a card with `text` under For your information |
| `act` | on call: posts a card with `text` and `command`, one herd command for you to run; herd never runs it. On shift: files `kind` with `params` for it ([below](#on-shift)) |

`command` is a single line that starts with `herd` and has no `;`, `|`, `&`, `$`, backtick, `<`, `>` or `\`. `kind` is a command kind and `params` one JSON object. An `act` with neither, or anything herd can't read, posts nothing and raises one notice for each kind of failure while herdd runs. So does a program that times out or exits non-zero. An `act` with only `command` is a card on shift too.

Every wake is one `supervisor.decided` event by actor `supervisor` ([wire.md section 6](wire.md#event-kinds)), and every card a `notice.raised` of kind `supervisor`, so a `[notices]` program (section 2) sends it on. On call the supervisor has no rights: it reads what herd gives it and posts cards. It can't file a command, raise a level or answer a session.

The cost is what the program reports: `total_cost_usd` in the `claude` envelope, or `cost_usd` beside the answer. herd counts each wake and its cost per local day. Once either reaches `budget_usd` or `max_wakes`, herd stops waking it until midnight and raises one notice. On shift it also goes back on call ([below](#on-shift)). The board shows the day's count and cost, on Settings and under the roles of the cost ledger. The ledger can't read the supervisor's tokens: the example runs `claude -p --no-session-persistence`, which writes no transcript. So its spend is what the program reports. The ledger counts it as herd's own spend, as it does the judge's: in the day's total (section 3, "`[budget]`"), never in a lane's budget. A wake whose program reports no cost is counted as a call of unknown cost.

Switching it to a lower mode (`off` below `on_call` below `on_shift`) applies at once, whoever asks. A higher mode is yours: from a shell or a session it waits for your approve on the board, like any loosening. `on_call` and `on_shift` need a `[supervisor]` in the approved file.

A switch up may have an end: `herd supervisor on-shift --for 8h`, or `--until 07:00`. At the end herd puts it back in the mode it had before, by itself, and says so in a `policy.tightened`. An end only ever takes it down. A switch to the mode it has, or a lower one, takes no end (exit 6), and `off` has none. A later switch to another mode drops the end, and so does a fall back to on call when a budget is spent, unless the end would take it lower still. A switch to the mode it has changes nothing, its end included. A switch with an end waits for your approve no longer than its end. The board and `herd supervisor` show when it ends.

The program runs as the judge's does: only from a `rules.toml` you approved on the board, with the same environment, and its standard error and each answer go to `log/supervisor.log`. The example profile has one that asks Claude Haiku, commented out. To use it, uncomment it, set `argv[0]` to the path `which claude` prints, approve the change on the board, and switch it on.

#### On shift

On shift, an `act` may name a command for herd to file, such as `{"decision": "act", "text": "w-3b waits on a question it can answer itself", "kind": "session.close"}`. herd files it as actor `supervisor` through the same checks as anyone's command: your level for the kind, the deny list, the caps, pause, guards and holds. At `click` or `suggest` it waits for you as any card does, at `observe` it is only recorded, and at `off` it is refused. Its level is yours for the kind and never higher; the example has `suggest` for a restart and the nudges, and `click` for a close. It may file six kinds, and only about the item or session its wake is about:

| Kind | What it does | Undo on the board |
| --- | --- | --- |
| `dispatch.next` | starts the wake's ready item, with every ceiling herd's own start has | none: close the worker from its row |
| `session.close` | stops the wake's session (never with `force`) | opens a worker or planner again on its conversation |
| `lit.force` | holds the wake's item Lit, its reason starting `supervisor:` | lifts that hold |
| `session.restart` | closes the wake's session and starts it again on its conversation | none |
| `nudge.continue` | tells the wake's worker to carry on | none: it was typed |
| `nudge.ci` | tells the wake's worker its CI failed, only while herd reads the CI as failed | none: it was typed |

herd takes only the item or session and the reason from `params`, and fills in the rest. A nudge answers what herd sees: `nudge.ci` names the item's open `pr.ci_failed` and is refused without one (reason `no_ci_failure`), and `nudge.continue` names the worker's open `session.idle_stuck` when there is one, so it doesn't run once the worker moved on. It files nothing else: never `pr.merge`, an approval, a level, a grant, a lane, a light switched on, an ack, a record or a pane. It has no command to run CI again: `nudge.ci` tells the worker instead. Nothing about an item herd holds for you, or a session of it: one a breaker or its `[budget] item` handed to you (reason `breaker`), its band holds (`band`) or a hard stop holds (`hard_stop`). Nothing about a held session or its item. A kind off the list, another subject, or an item herd holds posts a card that says why, and nothing is filed; a held session posts no card. It can't approve anything, its own commands included: only you approve, on the board. `pr.merge` stays your click because a merge can't be undone.

What it filed that ran without your click is the "Decided without you" list on Home, for a day, each with its undo or why there is none. A command that failed, or a worker it started, can't be undone. The daily digest lists every decision under "Supervisor" and what ran under "Decided without you".

Once its own budget is spent, or a lane's or the total `[budget]` is spent today, herd puts it back on call by itself, says so once in a notice, and the switch is a `policy.tightened`. It stays on call until you put it on shift again. The wake that spent the budget files nothing.

When you come back after a shift, one card sums it up: how many times it woke and when, the cards it posted, what herd filed for it and how each stands now (ran, waits for you, refused, failed), what herd filed nothing for and why, and what waits for you now: its commands, the questions of your sessions and the items herd holds for you. herd knows you are back by your board: the first time it tells herd you use it after the shift ended (you open it, come back to its tab, or click, type or scroll in it; wire.md section 7, `presence.here`), or your own switch of the supervisor on the board, which posts the card at once. A switch from a shell doesn't count. The card is a `notice.raised` of kind `shift`. It covers every wake on shift since the last such card, at most a day back. A shift with no wake gets no card, and a shift still running gets none until it ends.

## 7. Harness manifests

A profile may carry its own manifests in `harness/`. `harness/<id>.toml` replaces the built-in manifest with that `id` as a whole, or adds a new one. `harness/<id>.override.toml` sets only `[probe].tested`, `[probe].newer` and `notes` of a built-in manifest, so you can accept a new harness version without copying the whole manifest. Both are guarded.

Harnesses update themselves, and herd refuses to type into a version it hasn't tested (`no_composer`). To let herd run later patch releases of Claude Code on the tested version's screen checks:

```toml
# harness/claude.override.toml
[probe]
newer = "patch"
```

herd then types into, say, 2.1.353 with the checks of the tested 2.1.351, and raises one notice for each such version. Every screen still has to pass those checks. `"minor"` also covers a later minor version; nothing covers a later major version or an older one ([harness.md](harness.md) section 2). The setting waits for your approval. Taking it out applies at once: delete the line, or the file if it holds nothing else.

Which harness may fill which role, and in which mode, is `[roles.<role>].allow` together with the manifest's `roles`. The manifest format is in [harness.md](harness.md).

## 8. The example profile

`profiles/example/` is the only profile in the repository:

```
profiles/example/
  profile.toml             every key, with placeholder values
  policy.toml              section 3
  rules.toml               section 6, every rule, the judge and the supervisor commented out
  templates/primer.md
  templates/contracts/{planner,worker,reviewer,desk,routine}.md
  templates/contracts/fragments/{pr_flow,direct_flow,research_flow,peer_shortcut}.md
  templates/contracts/fragments/wait/{claude,codex}.md
  templates/nudges/{pointer,ci,conflict,comments,continue,report,adopted}.txt
  templates/prompts/{worker,planner,reviewer,desk,pr-ci,pr-conflict,pr-comments}.md
  templates/sandbox/{claude,codex,pi,cursor}.json
  templates/brief.md
```

Every template listed is required, except `peer_shortcut`, the `wait` files and the `pr-*` prompts, which herd needs only when a manifest or a PR session uses them, and the `sandbox/` files, which it needs only for that harness in a dim or dark lane. `brief.md` is optional: without it herd writes no desk brief. So is `nudges/adopted.txt`: without it herd types its built-in line, which is the example's. The placeholders are `example-org`, `example-user`, `ACME-123` and `/home/user`.

## 9. Compiled invariants

These hold whatever the profile, a grant or a caller says.

| Id | Rule |
| --- | --- |
| I1 | The tables are the truth; every state change appends its event in the same transaction. |
| I2 | Every act is a command stored before it runs. One in flight when herdd stops becomes `unknown` and is never retried on its own. An expired command never runs. |
| I3 | herdd works out who is calling and on which channel; a caller can't claim them. |
| I4 | Only you loosen, on the board, and every loosening appends an event. |
| I5 | Pause survives restarts. While paused nothing acts, and resuming approves nothing. |
| I6 | A command rule, the judge or the supervisor runs only from the approved `rules.toml`, and only as an argv array. |
| I7 | herd types only an approved template filled with its own ids, and only into a resting pane whose prompt box it saw empty. Your replies from the board are the exception. |
| I8 | `merge` never runs above `click`. `pr.merge` runs without your click only when herd filed it itself after the item's ready gate passed, in a repository `[merge]` names, with no hard stop in play, and only on the head the gate passed. |
| I10 | Worktrees and generated files stay where P7 puts them. |
| I11 | herdd never starts or stops a herdr server and is never the parent of an agent. One herdd per `HERD_HOME`. |
| I12 | herd's web server listens on loopback only, and pages agents made are never served from the board's origin. |
| I13 | Without an approved profile, herd runs on the defaults of P5. |
| I14 | One acting herd per herdr session: without the lock on the herdr socket, herdd only reads. herd acts only on sessions it started or you adopted, and touches other panes only to focus, move, swap or resize them when you ask. |
| I15 | A command nobody clicked acts only while its level is `auto`. One herd approved by itself whose level has fallen before herd acts waits for your click. |

A stop you press in Linear is your own action on the web: a `session.close` of the item's workers as the owner on the web, and nothing else. A stop from any other Linear account is refused.

Loosening (I4) means a grant, resuming from pause, lifting a hold that forces an item Lit (`lit.clear`), handing back a session you took over, setting a guarded session back to free, putting the supervisor on call or on shift, or any guarded profile change. One that isn't your own action on the board also raises a notice; an `ack` herdd files for your review counts as your own. A lane's schedule and a later start open the lane only from what you approved: the schedule is part of the `policy.toml` you approved, and a later start is a `lane.switch` you set or approved. Each opening appends `lane.opened` and its grant's events, and raises a notice.

These rules guard against mistakes; they aren't a sandbox. Any process running as you can write `herd.db`, `state/acked/` or the spool directly, and an agent misled by a hostile comment is such a process. One check narrows the gap: before any rule fires and before any act at `auto`, herdd checks that the approval it relies on points at an event by you on the board with the same hash. If not, it ignores that approval and raises a notice. A copy you edited and approved passes, since its event carries your hash.

## Known limits

1. The approval of a command rule, the judge or the supervisor covers `rules.toml`, not the program at `argv[0]`. Replacing that program doesn't make it wait again; C1's ownership check is the guard.
2. Some defaults are starting values, not tuned yet: the comment nudge cap (3 per session), `wake_grace_s`, the forge polls and `facts_max_age_s`.
3. herd reads at most 100 files of a pull request. One that changes more is in no lane that matches on paths, and a hard stop holds its item, since herd can't see the rest.
4. herd reads a renamed file under its new path only. A pull request that moves a file out of `.github/` reads as one that adds a file somewhere else, so a hard stop on `.github/**` doesn't see it.
5. A lane that matches on paths reads the pull request recorded on the item, and a worker, a planner or a shell may record another one with `herd item set`.
6. The judge's and the supervisor's cost is what their program says it cost. A call whose program reports none is counted as a call of unknown cost, and adds nothing to a budget. The budget is checked before a wake, so the wake that crosses it runs to the end; on shift it files nothing. A lane's spend is the one herd last read, so a lane can pass its budget a little before herd puts the supervisor back on call.
7. A breaker that trips for a session with no item, such as a planner, doesn't wake the supervisor: there is no hold to see. Its card is in your Inbox all the same.
8. herd starts Codex, Pi and Cursor in srt through a launcher first on the pane's `PATH`. A shell start-up file that puts other folders first runs the harness outside srt; herd sees that and closes the pane, but only after the harness has started.
9. Claude's sandbox confines a session's shell commands, not its Read, Edit and Write tools: the example denies reads of the credential folders with permission rules, and edits follow the role's permission mode.
10. The cost ledger counts what herd reads from transcripts every 30 seconds, so a lane, the total or an item can pass its budget by what its sessions spend in that time. Cursor sessions are never counted.
11. A Claude Code session that `/clear`s gets a new id. herd keeps reading the files it found under the old id, but a file it never found, because the session cleared within 30 seconds of writing it, isn't counted.
12. herd knows your Linear account only by the id or display name in `[linear] owner`. A display name can change; the id can't.
13. The approval of `[notices]` covers the program's path, not the program, as for a command rule (limit 1). herd gives each notice at most once: one in flight when herdd stops is lost, and a program that is down misses what it was given.
14. A `review.start` or `pr.merge` that herd files for a head waits 10 minutes for your click, as other commands with no expiry of their own do, and herd files no other for that head. Start a reviewer with `herd pr-session`, or merge from the board or with `herd merge ITEM`.
15. `[watch] stale_days` and `unread_min` are read and checked, but nothing uses them yet.
