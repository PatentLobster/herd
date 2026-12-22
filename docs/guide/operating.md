# Run herd day to day

herd runs as a launchd job on your Mac and keeps everything it knows in `~/.herd`. This page is
for living with it: starting and stopping it, upgrading, backing it up, and fixing it when
something goes wrong. It assumes you installed herd with `scripts/install.sh`, as in
[Get started](getting-started.md).

**On this page:** [Where things live](#where-things-live) ·
[Start, stop and restart](#start-stop-and-restart) · [Upgrade](#upgrade) ·
[Stop herd from acting](#stop-herd-from-acting) ·
[Close finished sessions](#close-finished-sessions-and-remove-their-worktrees) ·
[Back up herd](#back-up-herd) · [Troubleshooting](#troubleshooting)

## Where things live

herd's home is `~/.herd`. To use another folder, set `HERD_HOME` (or pass `--home DIR` to every
`herd` command) and add `HERD_HOME` to the launchd job's environment too. The home can't be
under `/tmp` or `$TMPDIR`, can't hold `"`, `\` or a control character, and must be short enough
that `run/herdd.sock` stays under 104 bytes.

| Path | Holds |
| --- | --- |
| `~/.herd/profile/` | Your profile. You edit it; herd never writes here. |
| `~/.herd/state/herd.db` | The database: plans, items, sessions, commands and events. |
| `~/.herd/state/acked/` | The profile files you last approved. This is what herd runs on. |
| `~/.herd/state/backups/` | The nightly copies of the database, and one from before each upgrade that changed its schema. |
| `~/.herd/state/generated/` | The daily digest, the desk brief, the notes herd writes for issues, and plan status files unless your profile puts them elsewhere. |
| `~/.herd/state/rescue/` | What herd kept of each worktree it removed ([below](#close-finished-sessions-and-remove-their-worktrees)). |
| `~/.herd/state/spool/` | Reports agents filed while herd was down. |
| `~/.herd/state/` (the rest) | Rendered contracts and prompts, sandbox settings, your board sign-ins (`web-sessions.json`) and board settings (`board-settings.json`). |
| `~/.herd/run/` | The socket the `herd` command talks to, the lock, the web port, and `herdd.refused` when herd refused a database. |
| `~/.herd/log/` | `herdd.log`, `hook.log`, `judge.log`, `supervisor.log`, `notices.log`, and one log per command rule under `rules/`. |
| `~/.local/share/herd/bin/` | The installed `herd`, `wt` and `artifacts`, each with a `.previous` copy. |
| `~/Library/LaunchAgents/local.herd.plist` | The launchd job. |
| `~/.config/wt/`, `~/.config/artifacts/` | The `wt` and `artifacts` configs. |
| `~/.local/share/artifacts/` | The pages agents published. |

herd keeps its own logs small: `hook.log` starts over past 1 MB, and the judge, supervisor,
notices and rule logs move to `<name>.log.1` past 256 KB. `herdd.log` is launchd's; herd writes
a line there only when it starts, stops or can't start.

## Start, stop and restart

herd runs as the launchd job `local.herd`. It starts at login, and launchd starts it again 10
seconds after it exits with an error. A clean stop stays stopped.

| To | Run |
| --- | --- |
| Check it's running | `launchctl print gui/$(id -u)/local.herd` |
| Restart it | `launchctl kickstart -k gui/$(id -u)/local.herd` |
| Stop it (until you start it or log in again) | `launchctl bootout gui/$(id -u)/local.herd` |
| Start it | `launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/local.herd.plist` |
| Follow its log | `tail -f ~/.herd/log/herdd.log` |

A healthy start ends with one line in the log:

```text
herdd: serving /home/user/.herd/run/herdd.sock and http://127.0.0.1:4848
```

`herd version` prints the build and, after `daemon:`, either the running daemon's version or
`not reachable`.

To watch herd's output in a terminal instead, stop the job and run `herd daemon`.
<kbd>Ctrl</kbd>+<kbd>C</kbd> stops it. Only one herd runs per home.

### While herd is down

Stopping herd doesn't stop your agents. They run in herdr and keep working, and the few things
they must tell herd wait in the spool:

```mermaid
sequenceDiagram
    participant A as Agent
    participant S as state/spool
    participant H as herdd
    A->>S: herd report, herd done, herd item set
    Note over H: herd is down
    H->>S: reads the spool when it starts
    H->>H: records each one in order
```

- An agent's `herd report`, `herd item set`, `herd done` and `herd milestone` (except `ready`)
  are saved and recorded when herd is back. A report or milestone has to name its item to be
  saved. Other commands fail with `herdd is not reachable`.
- Board tabs say "reconnecting", then catch up on their own.
- A start or close that was in progress ends as `unknown`, with a notice. Commands you had
  already approved run once herd is back.
- herd forgets which tab belongs to which plan, so the next start for a plan opens a new tab.
  `herd layout tidy --apply` puts the plan's panes back together.

When herd is back it finds each agent in the terminal it left it in, and reads, opens, types into
and closes it as before. Only a herdr restart gives the panes new terminals ([Sessions herdr
restores](../reference/harness.md#sessions-herdr-restores)).

## Upgrade

In your clone of the herd repository:

```sh
git switch main
git pull
scripts/install.sh
```

```mermaid
flowchart LR
    A["git pull"] --> B["install.sh builds herd, wt and artifacts"]
    B --> C["old binaries kept as .previous"]
    C --> D["herd restarts"]
    D --> E{"schema changed?"}
    E -- yes --> F["database copied to backups/"]
    E -- no --> G["board: herd changed version"]
    F --> G
```

The script builds release binaries, keeps the ones it replaces as `<name>.previous`, and
restarts herd. It writes the launchd job only when it's missing, and never touches your profile
or your state. Afterwards `herd version` names the new build, and an open board shows **herd
changed version**: press **Reload**. You stay signed in.

If the new build changes the database schema, herd first copies the database to
`~/.herd/state/backups/herd.db.v<from>-to-v<to>.backup`.

`scripts/install.sh --no-restart` installs without restarting; the new build runs from the next
restart.

### Roll back

```sh
cp -p ~/.local/share/herd/bin/herd.previous ~/.local/share/herd/bin/herd
launchctl kickstart -k gui/$(id -u)/local.herd
```

Do the same for `wt` and `artifacts` if you need to. `.previous` goes back one install only.

> [!WARNING]
> An older herd won't open a database that a newer herd migrated. The log says
> `herdd: store: the database has schema version N, this build knows up to M`, and herd writes
> the same line to `~/.herd/run/herdd.refused`. Install the newer build again.

## Stop herd from acting

There are six brakes. Each one applies the moment you use it, from a shell or the board:

| Brake | What it stops | Undo |
| --- | --- | --- |
| `herd away --end` | The away window. What herd approved inside it and hasn't done yet waits for your click. | `herd away --for 8h` |
| A lower level in `policy.toml` (`click` or `off`) | That kind running on its own, as soon as you save | Raise it again and approve |
| `herd lane --preset today` | Every lane's dim or dark switch: all lanes go Lit | `herd lane NAME dark --for 8h` |
| `herd supervisor off` | The supervisor's wakes and the commands it files | `herd supervisor on-call` |
| `herd pause --reason "release freeze"` | Every action, while herd keeps watching ([Pause](concepts.md#pause)) | **Resume** on the board |
| `launchctl bootout gui/$(id -u)/local.herd` | herd itself | `launchctl bootstrap` ([above](#start-stop-and-restart)) |

Tightening never waits; anything that gives herd more room waits for your approval on the board.
Your agents keep running in herdr through all of these. To stop one, close its pane there or
press **Close** on the board.

## Close finished sessions and remove their worktrees

herd can close a worker or reviewer once its item is done or closed, and then remove the
worktree it worked in. This is off until you add an empty `[cleanup]` table to `policy.toml` and
approve the change on the board. Then the levels of `close.done` and `worktree.remove` decide:
at `suggest` (the default) each is a card in your Inbox with **Do it now**, at `click` it has an
**Approve** button, and at `auto` herd does it.

```mermaid
flowchart LR
    A["item done or closed"] --> B["close.done closes the session"]
    B --> C{"wt says the worktree can go?"}
    C -- yes --> D["herd keeps a rescue"]
    D --> E["wt rm, the branch stays"]
    C -- no --> F["kept, with a notice saying why"]
```

herd closes each session once, and removes a worktree only after its own close and only when
`wt` says it can go: merged, clean, nothing unpushed, and nothing running in it. The branch
stays. A worktree herd keeps gets one notice per reason, saying why. Some reasons wait for you,
such as unsaved work or a commit made after the merge: remove the worktree with `wt rm` when
you're done with it, and `wt rm --explain PATH` lists every check `wt` makes and which one keeps
it. Others pass by themselves, such as a process still in it, and herd asks again on its next
look.

herd is stricter than `wt rm` by hand. It also keeps a worktree for what `wt rm` only warns
about, such as a shell at its prompt in it, or a live session of another agent that mentioned
its path. Nobody is there to look, so herd waits until nothing holds it.

### Rescues

Before herd removes a worktree it keeps a rescue for 30 days (`rescue_days`):

- a ref on its head in the repository, `refs/herd/rescue/<item>/<head>`, so its commits stay
  after the branch goes;
- a copy of its ignored files in `~/.herd/state/rescue/<time>-<session>/files/`, up to 64 MB
  (`rescue_max_mb`).

herd doesn't copy what a build makes again, such as `node_modules` and `target`. Whatever else
it didn't copy (an ignored file it can't read, or one past the 64 MB) is named in the rescue's
`left-out.txt`, and a notice tells you. A copy that fails for another reason, such as a full
disk, keeps the worktree.

| To | Do |
| --- | --- |
| See every rescue | The board's Settings, **Rescues**, or `git for-each-ref refs/herd/rescue/` in the repository |
| Get the commits back | `git branch <name> refs/herd/rescue/...` |
| Get the files back | Copy them out of the rescue's `files/` folder |
| Drop one now | `git update-ref -d <ref>`, then delete its folder |

Taking the `[cleanup]` table out stops both kinds at once. The rules are in
[profile.md](../reference/profile.md#cleanup).

## Back up herd

herd copies its database once a day to `~/.herd/state/backups/herd.db.nightly-<date>.backup` and
keeps the newest 14. It checks each copy before giving it that name, so every file there is a
sound copy. If a day's copy fails, a notice on the board says why, and herd tries again within
the hour.

Those copies stay on this Mac and hold only the database. For a full backup you can take
elsewhere, stop herd, copy, and start it again:

```sh
launchctl bootout gui/$(id -u)/local.herd
tar -czf ~/herd-backup-$(date +%Y-%m-%d).tgz -C ~ .herd/profile .herd/state
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/local.herd.plist
```

That covers your profile and herd's state. Also keep the pages agents published
(`~/.local/share/artifacts/`) and the `wt` and `artifacts` configs if you care about them.

> [!TIP]
> Keep your profile in a private repository of its own, never in the herd repository. It holds
> your paths, your GitHub account and the words your agents read.

To restore a full backup, stop herd, put `profile/` and `state/` back under `~/.herd`, and start
herd.

To restore a nightly copy, stop herd, delete `herd.db-wal` and `herd.db-shm` next to
`~/.herd/state/herd.db`, copy the backup over `herd.db`, and start herd. There's no restore
command. The restored database keeps its old event numbers, so a session that read events after
the copy was made may miss some news.

## Troubleshooting

| What you see | Go to |
| --- | --- |
| `herdd is not reachable`, or the board doesn't load | [herd doesn't start](#herd-doesnt-start) |
| herdr shows `off`, `unreachable` or `readonly` | [The board says herdr is off](#the-board-says-herdr-is-off) |
| A profile edit changes nothing | [A profile edit doesn't show up](#a-profile-edit-doesnt-show-up) |
| An agent's page answers 404 | [Artifact pages answer 404](#artifact-pages-answer-404) |
| herd won't start or type into an agent | [`no_composer`](#herd-wont-start-or-type-into-an-agent-no_composer) |
| A start fails with `trust` | [A start fails with `trust`](#a-start-fails-with-trust) |
| `herd milestone ready` says `not ready` | [The facts are stale](#herd-milestone-ready-says-the-facts-are-stale) |
| A command exits with 8 | [A command exits with code 8](#a-command-exits-with-code-8) |
| The board stays on "Loading" | [The board stays on "Loading"](#the-board-stays-on-loading) |

### herd doesn't start

Look at the end of `~/.herd/log/herdd.log`. launchd tries again every 10 seconds, so the same
line repeats.

| The log says | What to do |
| --- | --- |
| `herdd: profile: profile.toml has no name` | There's no profile yet. [Write one](getting-started.md#write-your-profile). |
| `herdd: another herdd (pid N) runs on this HERD_HOME` | Two herds share a home, for example `herd daemon` in a terminal while the job runs. Stop one. |
| `herdd: bind: ...` | Another program holds port 4848, often `artifacts serve`. Stop it; herd serves the pages itself. |
| `herdd: HERD_HOME cannot be used: ...` | Use a short home outside `/tmp` and `$TMPDIR`, without quotes or backslashes in its path. |
| `herdd: store: the database belongs to profile "a", not "b"` | `name` in `profile.toml` changed. Set it back. |
| `herdd: store: the database has schema version N, this build knows up to M` | An older build runs on a newer database. Install the newer build again. |

If a `herd` command says `herdd is not reachable`, herd isn't running. Check the job as above.

### The board says herdr is off

Until you approve your profile, herd doesn't connect to herdr. Approve **Profile changes** on
Home. If herdr still shows `off` after that, `[watch] herdr_socket` in `profile.toml` is empty:
set it to your herdr session's socket and approve the change.

- **unreachable** (a **herdr lost** banner): herdr isn't running, or the socket path is wrong.
  herd keeps trying, and types nothing meanwhile. It also files no start of a next item
  (`dispatch.next`) until herdr is back; what became ready in the meantime is filed then.
- **readonly** ("Another herd instance acts on this herdr"): a second herd home watches the
  same herdr session, and only one may act on it. Stop the other herd.

### A profile edit doesn't show up

A file with an error is never used. herd keeps running on the last copy you approved, and a
notice on the board names the file and the problem. Fix the file and save it again
([If a change doesn't show up](configuring.md#if-a-change-doesnt-show-up)).

### Artifact pages answer 404

The page says `not found: no artifacts store is configured ([paths].artifacts_config)`, and the
Library says no artifacts store is in use. herd serves pages only when
`[paths] artifacts_config` in the approved `profile.toml` names a config file that exists and
loads.

1. Check that the key holds the file's full path, and run `artifacts config check`.
2. Approve the profile change if one waits. herd opens the store when you approve.
3. If it still answers 404, restart herd: it tries again at start.

herd keeps the store it opened until it stops, so restart herd whenever you point
`artifacts_config` at another file.

### herd won't start or type into an agent (`no_composer`)

The board or a command says "herd has no tested composer check for this harness version". herd
types into a pane only after checking that the agent's input box is empty, and those checks are
written for one exact version of each harness.

1. Compare `claude --version` (or `codex`, `cursor-agent`, `pi`) with the
   [tested version](agents.md#harness-support). If yours is a later patch release (2.1.353 with
   2.1.351 tested), let herd run it on the tested version's checks: put `newer = "patch"` under
   `[probe]` in `~/.herd/profile/harness/claude.override.toml` (`codex.override.toml` and so on
   for the others) and approve the change on the board. herd tells you once for each version it
   runs that way ([Only tested versions](agents.md#only-tested-versions)).
2. If herd can't find the harness at all, its folder is missing from `PATH` in
   `~/Library/LaunchAgents/local.herd.plist`. Add it and restart herd.
3. Otherwise install the tested version, or upgrade herd to a build that knows yours. Claude
   Code updates itself, so this can happen without you changing anything.

### A start fails with `trust`

Claude Code asks whether you trust a folder the first time it starts there, and herd never
answers that dialog. The notice says "the trust dialog is the owner's: answer it in the pane or
close the session". Do one of the two. To avoid it, open Claude Code once by hand in
`worker_cwd` and in each repository.

### `herd <verb> --help` ran the verb

Verbs have no help flag, and herd ignores flags it doesn't know. So `herd done --help` really
ends the session, and `herd close X --help` really asks to close X. Use `herd help` (or
`herd --help`) for the list of verbs and the [CLI reference](../reference/cli.md) for each one.
Tell your agents the same.

### `herd milestone ready` says the facts are stale

A `pr` item can be `ready` only when herd can read its pull request from GitHub at that moment.
The command answers `not ready: the forge facts are stale (<why>)`:

| `<why>` | What to do |
| --- | --- |
| `no gh program on herdd's PATH` | Add `gh`'s folder to `PATH` in the plist and restart herd. |
| `forge.account is empty`, `forge.owners is empty`, `forge.kind is "none"` | Fill in `[forge]` in `profile.toml` and approve the change. |
| `no acknowledged profile` | Approve your profile on the board. |
| `GitHub did not return ...`, or an error from `gh` | Run `gh auth status`: the `[forge] account` must be signed in and able to see the repository. |

An item with no pull request recorded fails earlier, with
`pr: none recorded (herd item set REF pr=OWNER/REPO#N)`. Record it
(`herd item set demo/3b pr=acme/shop-api#12`), then `herd refresh demo` reads the plan's pull
requests now. If you know the PR is ready anyway, `herd milestone ready demo/3b --force --reason
"..."` asks you to confirm on the board.

### A command exits with code 8

Code 8 means the command is stored but not finished: it waits for you, or it's still running.
When it waits for you, the command prints
``waiting for the owner: approve it in the web app (`herd web open`)``: approve it on Home.
`herd cmd show ID` shows how a command ended. Every exit code is in
[cli.md](../reference/cli.md).

### The board stays on "Loading"

A browser opens at most six connections to one host and port, shared by all its tabs, and every
board tab you can see keeps one open (a hidden tab lets go of its own after 10 seconds). With six
or more board windows on screen, other requests queue in the browser and never reach herd.
Close the board tabs you don't need.

---

Next: [What herd doesn't do yet](limits.md), the gaps you might run into.
