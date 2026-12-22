# wt

`wt` keeps your git worktrees in one place and your main checkouts on their default branch. It
also gives coding agents a guard hook that blocks the git commands that would break that layout.

```text
<repos>/<repo>                  a parent checkout; stays on its default branch
<worktrees>/<repo>/<slug>       every linked worktree
```

You use it from a shell, your agents use it through its commands and hook, and herd runs it to
make and remove worktrees for the sessions it starts. It is one binary with its own config file
and state folder. It has no daemon, and it uses the network only for `git fetch` and an optional
`gh pr list`.

## Install

`scripts/install.sh` in the herd repository installs `wt` next to `herd`, linked from
`~/.local/bin`. To build it on its own:

```sh
cargo build --release -p wt     # target/release/wt
```

`wt` needs `git` and `ps`, and on macOS also `lsof`. Without them it refuses every removal;
`wt doctor` tells you what is missing.

## Set up

```sh
wt config init                 # writes the example to ~/.config/wt/config.toml
$EDITOR ~/.config/wt/config.toml
wt config check
wt doctor
```

Only the two roots have no default:

```toml
[roots]
repos     = "~/src"               # parent checkouts live directly under this folder
worktrees = "~/src/worktrees"     # every linked worktree goes to <worktrees>/<repo>/<slug>
```

If you use herd, set these to the same folders as `repos_root` and `worktrees_root` in your herd
profile.

The config file is `$WT_CONFIG`, else `$XDG_CONFIG_HOME/wt/config.toml`, else
`~/.config/wt/config.toml`. [`config.example.toml`](config.example.toml) lists every key with its
default. Environment variables override the file, and `wt config show` prints each value and
where it came from.

<details>
<summary>Environment variables</summary>

| Variable | Overrides | Notes |
| --- | --- | --- |
| `WT_REPOS_DIR` | `roots.repos` | |
| `WT_ROOT` | `roots.worktrees` | |
| `WT_EXTRA_ROOTS` | `roots.extra` | folders separated by `:` |
| `WT_STATE` | `roots.state` | |
| `WT_STRIP_PREFIX` | `branch.strip_prefixes` | prefixes separated by `,` |
| `WT_RECENT_HOURS` | `clean.recent_hours` | |
| `WT_REMOTE` | `default_branch.remote` | |
| `WT_PR_LOOKUP` | `pr.lookup` | `gh` or `off` |
| `WT_OFFLINE` | | `1`: no fetch and no PR lookup, as `--offline` |
| `WT_GUARD` | `guard.enabled` | `off` turns the guard off |
| `WT_GUARD_DEADLINE_MS` | `guard.deadline_ms` | |
| `WT_ACTOR` | | the `actor` each `log.jsonl` line records; `cli` by default |
| `WT_SANDBOX` | | a folder every configured path must be under, or `wt` refuses to start |

</details>

## Everyday use

```sh
wt new example-repo feature/ACME-123     # create the worktree (or reuse it) and print its path
cd "$(wt path example-repo feature/ACME-123)"
wt ls                                    # every worktree: branch, unsaved work, PR, who uses it
wt rm example-repo feature/ACME-123      # remove it after the safety checks; the branch stays
wt clean                                 # show what can be cleaned up
wt clean --apply                         # do it
```

`REPO` is a folder name under the repos root, a path, or `.` for the repo you are in. Every command
except `guard` and `hook` takes `--json` and then prints one JSON document. `--offline` (or
`WT_OFFLINE=1`) skips the fetch and the PR lookup.

| Command | What it does |
| --- | --- |
| `wt new REPO BRANCH [--base REF] [--no-fetch] [--warm]` | Create a worktree, or reuse it; print its path |
| `wt open REPO BRANCH [--no-fetch] [--warm]` | The same, for a branch that must already exist, locally or on the remote |
| `wt path REPO BRANCH\|SLUG` | Print a worktree's path |
| `wt port [WORKTREE \| REPO BRANCH\|SLUG] [--export]` | Print a worktree's port |
| `wt ls [REPO...]` | List worktrees and what `clean` would do |
| `wt rm WORKTREE\|REPO BRANCH [--force --reason TEXT] [--strict] [--dry-run] [--explain]` | Remove one worktree; the branch is kept |
| `wt clean [--apply] [--repo R]...` | Show what can go; with `--apply`, do it |
| `wt promote WORKTREE\|REPO BRANCH [--carry] [--dry-run]` | Check the branch out in the parent folder |
| `wt demote [REPO] [--carry] [--dry-run]` | Put the parent back on its default branch |
| `wt main [REPO...] [--apply] [--pull]` | Put clean parents back on their default branch |
| `wt guard [--cursor]` | The agent hook |
| `wt hook create`, `wt hook remove` | Claude Code worktree hooks, JSON on stdin |
| `wt integration show claude\|codex\|cursor\|instructions` | Print a hook snippet or agent instructions |
| `wt doctor` | Check the setup: config, hooks, guard errors and speed, strays |
| `wt config path\|show\|check\|init` | The config file |
| `wt --version` | Print the version |

## Warm builds

`wt new --warm` (and `wt open --warm`) starts the new worktree with the parent checkout's build
output, so the first build there doesn't start from nothing. It clones:

- `target/` at the top of the parent checkout;
- `node_modules/` beside every `package.json` that git tracks.

It finds these from git's list of tracked files, so it doesn't walk the tree. It clones with APFS
`clonefile(2)`: the copy shares the original's disk blocks until either side changes a file, so it
takes little time and no space. On a file system that can't clone (not APFS, another volume, not
macOS) it says so and clones nothing; the worktree is made either way.

It never follows a symbolic link. A `target` or `node_modules` that is a link, or that sits below a
folder that is one, is left out with a warning, and the link isn't copied either. A folder the
worktree already has is left as it is. It only ever writes inside the new worktree. `--json`
lists what was cloned and what was left out, and why, under `warm`.

## A port per worktree

Each worktree has its own port, so dev servers in different worktrees don't collide. `wt new`
prints it on stderr, and `wt port` prints it alone:

```sh
wt port example-repo feature/ACME-123     # 28039
wt port                                   # the worktree you are in
eval "$(wt port --export)"                # export WT_PORT=28039
```

The port is in 20000 to 29999, below the ports systems hand out on their own. It comes from the
repo's folder name and the worktree's folder name (FNV-1a, 64 bits, modulo 10000), so it is the
same every time and on every machine. `wt` can't set a variable in your shell, so `WT_PORT` is the
name to use: export it yourself (for example in a direnv `.envrc`, `export WT_PORT=$(wt port)`)
and have your dev server read it.

<details>
<summary>When two worktrees hash to the same port</summary>

`wt` records each port it hands out in `ports.json` in its state folder, and `new`, `open`,
`path`, `port` and `ls` compare a worktree's port with the ports of the other worktrees it knows.
When another worktree that still exists has the port first, the new one gets the next free port,
and `wt` says so once on stderr (warning `port_moved`):

```text
wt: port 27659 is taken by /w/example-repo/feature-a; /w/example-repo/feature-b hashes to it too, so it gets 27660, kept in …/ports.json
```

Once recorded, a worktree's port stays fixed, even after the other worktree is removed. Worktrees
first seen together (for example by the first `wt ls`) are taken in `<repo>/<folder>` order, so
the one that sorts first keeps the hashed port. A worktree `wt new` or `wt open` makes comes
after the ones already there, whatever its name: one of them may run a dev server on its hashed
port already. The `--json` output of `new`, `open`, `path`, `port` and `ls` carries `port`, and
`port_hashed` when the port was moved.

</details>

## Removing a worktree

`wt rm` runs every safety check first. Any check that fails refuses the removal, and nothing
changes:

```mermaid
flowchart TD
    A["wt rm"] --> B{"Inside the roots, a linked worktree?"}
    B -- "no: exit 5" --> X["Refuse and change nothing"]
    B -- yes --> C{"Could every check run?"}
    C -- "no: exit 9" --> X
    C -- yes --> D{"Locked?"}
    D -- "yes: exit 4" --> X
    D -- no --> E{"In use, unsaved work or submodules?"}
    E -- "yes: exit 4 or 3" --> X
    E -- "yes, with --force --reason" --> S["Save a rescue ref"]
    E -- no --> R["git worktree remove, the branch stays"]
    S --> R
```

In words, `wt rm` refuses when the worktree:

- is outside the configured roots, is a parent checkout, or isn't a linked worktree (exit 5);
- can't be checked, because git or `ps` failed, or a folder in it can't be read (exit 9);
- is locked (exit 4; run `git worktree unlock` first);
- is in use: a process, a live agent session, a pane or a config file points into it (exit 4);
- has unsaved work: changed or untracked files, or commits on no branch (exit 3);
- contains submodules (exit 3).

Each refusal is one line that names what holds or blocks the worktree (a process by name and
pid) and what to do about it, then the `--force` alternative. `wt rm --explain` lists every
check and its result (`ok`, `warns`, `blocks`), says what `wt rm` would do, changes nothing and
exits with the code the refusal would have; with `--json` the checks are under `checks`.

`--force --reason "why"` overrides "in use", "unsaved work" and "submodules", never the others.
Before a forced removal, `wt` saves what it can to `refs/wt/rescue/<time>-<slug>`; get it back
with `git checkout <ref> -- .`. Ignored files can't be saved; their names are printed.

A lock that a harness left behind for a session that has ended is released instead of refused.
`wt` recognises it by its reason, which must end in `(pid N)` with process `N` gone
(`clean.stale_lock_patterns`).

Unpushed commits don't block a removal, because the branch keeps them, but `wt` warns about them.
A recent change, a mention in a live session's transcript and an idle shell in it only warn
too; `--strict` (or `rm.soft_signals = "block"`) makes them refuse. You can remove the worktree
you are standing in (`wt rm .`).

<details>
<summary>Edge cases: ignored files, unreadable folders, half-removed worktrees</summary>

- An ignored file that the parent checkout has too, with the same content at the same place (an
  `.env` that `.worktreeinclude` copied in, an editor's folder), isn't unsaved work: the parent
  keeps it.
- A folder in the worktree that you have no permission to read refuses the removal (exit 9,
  also with `--force`), and the message names it. `git status` only warns about such a folder
  and reads it as empty, so whatever is in it, an ignored `.env` say, was never checked. `ls`
  names it too (`unreadable` in `--json`). A folder git doesn't look into, inside an ignored
  one, is checked right before git deletes anything. Give yourself access (`chmod -R u+rwX`)
  and run `wt rm` again.
- Folders in the worktree that you can read but not write to (a Go module cache makes its
  folders read-only) are made writable first, so git can delete them; git otherwise drops the
  registration and stops halfway. When the removal doesn't happen after all, they get their
  modes back.
- `git worktree remove` gets an hour, not two minutes, because a removal cut off halfway leaves
  a folder without its files. When it is stopped at the hour, `wt` says it may have deleted
  part of the files and that the registration is still there.
- When a worktree's folder is there but its `.git` file is gone (an interrupted removal), `ls`
  says so, `clean` keeps it and prunes nothing in that repo (git would drop the registration
  and leave the folder), and `wt rm` refuses with exit 9 and the command that puts the file
  back. So do `wt new` and `wt open` of its branch, and the worktree hook, `demote` and `main`,
  which make worktrees the same way. `wt` doesn't write the file itself: a registration can
  point at any folder.
- When a branch's folder is really gone, those commands drop only its registration before they
  make the worktree again, never another one's.
- A folder under the worktrees root that no repository has registered, such as one a removal
  that stopped halfway left, gets its own message: look inside, then delete it by hand.

</details>

## Cleaning up

`wt clean` shows a table and changes nothing. With `--apply` it:

- prunes registrations of worktree folders that are gone;
- removes finished worktrees (merged into the default branch, a merged or closed PR, or no
  commits of their own) that have nothing unsaved, nobody using them and no recent change
  (`clean.recent_hours`, 24 by default; `wt rm` removes such a worktree now);
- moves stray worktrees from elsewhere under the repos root into `<worktrees>/<repo>/<slug>`;
- leaves everything else alone.

It never deletes a branch, a tag, a stash or anything on a remote, never forces a removal, and
never touches a parent checkout. It checks each row again right before it acts on it. The table
it prints names each row it keeps and why; a row it couldn't remove is listed as `FAILED` with
the reason, and `--json` gives each row its `result` and `error`.

## Working in the parent folder

Some tools only work from the parent checkout. For those:

```sh
wt promote example-repo feature/ACME-123     # the parent switches to the branch; the worktree is detached
wt demote example-repo                       # the parent goes back to its default branch
```

`--carry` brings uncommitted work along, and `--dry-run` says what would happen. `promote`
refuses while something is working in the worktree, and while the repo already has a branch
promoted. `wt main --apply` puts every clean parent back on its default branch; `--pull` also
fast-forwards them to the remote.

## Agent hooks

`wt guard` runs before each shell command an agent wants to run. It denies `git worktree add` and
`git worktree move` to a folder outside the worktrees root, and `git checkout`, `git switch` and
`gh pr checkout` that would take a parent off its default branch. It answers in a few
milliseconds, uses no network, and allows the command if it hits an error of its own (logged to
`guard.jsonl`, which `wt doctor` counts).

> [!NOTE]
> Running out of time is not such an error. A command that names `worktree`, `checkout`,
> `switch` or `gh co` and has no answer within `guard.deadline_ms` (50 ms) is denied, with a
> message that says the guard ran out of time, so a busy machine can't let a branch switch
> through; run it again.

A command without those words is answered before any file is read. A hook payload that hasn't
arrived by the deadline is allowed, since there is no command to check. Each deadline leaves a
line in `guard.jsonl`.

It reads a command the way a shell would, through quoting, `cd`, subshells, `bash -c`, `env`,
`xargs` and variables the command sets itself. It is a guardrail, not a security boundary:
aliases, script files and variables from the environment are out of its sight.

`wt` doesn't edit your harness settings. Print the snippet and paste it yourself:

```sh
wt integration show claude          # also codex, cursor
wt integration show instructions    # text for your agents' instruction files
```

`wt hook create` and `wt hook remove` are Claude Code's `WorktreeCreate` and `WorktreeRemove`
hooks. `hook remove` goes through the same checks as `wt rm`; when it keeps the worktree it says
why and exits 1.

## What counts as "in use"

`wt` looks for processes whose working folder or command line is inside the worktree, live agent
sessions (from the `[harness.*]` tables), config files and your crontab that name it, and,
optionally, open files (`in_use.open_files`) and terminal panes (`in_use.pane_snapshot`). Your own
shell and its parents never count.

A shell (`zsh`, `bash`, `fish`, `sh` and the like) whose working folder is inside and that sits
at its prompt, a terminal tab or a pane whose agent has exited, runs nothing there and holds no
unsaved work, so it only warns (`idle_shell`; `clean` keeps the worktree).

<details>
<summary>How <code>wt</code> tells a shell at its prompt from a busy one</summary>

At its prompt means three things, read from `ps`:

1. its command line is the shell and options only (`-zsh`, `bash --login`), with no script and
   no `-c`;
2. it has no child process;
3. it leads its terminal, which an interactive shell does while it waits for you (the terminal's
   foreground process group is its own).

A shell running a script or a `-c` command, also one waiting at `read`, a shell with no terminal
(an agent's), a shell running a program, an editor, a dev server or a language server whose
working folder is inside still holds it.

A harness's session file can outlive its process (a crash, a reboot), and its pid can later
belong to another process. When the file records the process's start (`procStart`, or
`startedAt`) and the process with that pid started at another time, the session isn't live.

</details>

## Safety

- Nothing outside the configured roots is changed, whatever the flags (exit 5).
- A parent checkout is never removed, moved or detached.
- Branches are never deleted. Worktrees are removed only with `git worktree remove`.
- Anything `wt` can't check counts as unsafe, never as clean or unused.
- With `WT_SANDBOX=<dir>` set, `wt` refuses to start unless every configured path is under it.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | OK (for `guard`: allow) |
| 1 | Failed |
| 2 | Usage error (for `guard`: deny) |
| 3 | Unsaved work, or submodules |
| 4 | In use, or locked |
| 5 | Outside the configured roots |
| 6 | Not found |
| 7 | Conflict: the name is ambiguous, the branch is protected or not allowed, something is in the way, or another `wt` is busy with the repo |
| 8 | Config missing or invalid |
| 9 | A safety check couldn't run |

## Files

`wt` keeps its state under `roots.state` (default `~/.local/state/wt`). `log.jsonl` has one line
per change (`new`, `remove`, `move`, `prune`, `promote` and so on), and other programs can follow
it. The folder also holds the guard log, a PR cache, per-repo locks, `promote` markers and
`ports.json`, the ports handed out.

## For contributors

```sh
cargo test -p wt                                                  # everything runs in temporary folders
cargo test -p wt --release --test guard_speed -- --nocapture      # guard latency
```

Every test sets `WT_SANDBOX`, so no test can touch a real repository. Every removal goes through
one function that only accepts the result of the safety checks; keep it that way.
