# harness.md: harnesses and their manifests

A harness is a coding agent program, and herd runs four of them: Claude Code, Codex, Pi and Cursor's `cursor-agent`. herdr starts each one in a pane and tracks whether it's working, resting or blocked; a TOML manifest per harness tells herd everything else. This page is the reference for those manifests, the roles and permission modes they allow, and the rules herd keeps before it types a single key into a pane.

**On this page**

- [Supported harnesses](#supported-harnesses), and how to run another version
- [1. Where manifests live](#1-where-manifests-live)
- [2. Schema](#2-schema): every key, the template variables and agent names
- [3. Starting, resuming and closing a session](#3-starting-resuming-and-closing-a-session)
- [4. How the role contract reaches the agent](#4-how-the-role-contract-reaches-the-agent)
- [5. News, waking and typing](#5-news-waking-and-typing): hooks instead of keystrokes, and the rules for typing
- [6. Manifests](#6-manifests): the four built-in manifests, word for word
- [7. Roles and capabilities](#7-roles-and-capabilities)
- [8. Observation and hooks](#8-observation-and-hooks)

## Supported harnesses

| Harness | Tested version | Roles | Permission modes | Contract by | herd's messages by |
| --- | --- | --- | --- | --- | --- |
| Claude Code (`claude`) | `2.1.351` | all five | `ask`, `reviewed`, `unattended` | launch flag | its `Stop` hooks |
| Codex (`codex`) | `0.154.0` | worker, reviewer, routine | `unattended` | first prompt | typed lines |
| Pi (`pi`) | `1.6.1` | worker, routine | `ask`, `reviewed`, `unattended` | launch flag | herd's extension |
| Cursor Agent (`cursor`) | `2026.09.02-c22c1a3` | worker, reviewer, routine | `unattended` | first prompt | typed lines |

herd also has screen patterns for Claude Code 2.1.330 and 2.1.325, which you can switch to (below). herd is built against herdr 0.9.5.

Each manifest names one exact version in `[probe].tested`. herd starts a harness, and types into its pane, only at that version, unless you let it run later ones too (`newer`, below). Before it types, herd checks the screen with patterns captured from the tested version (rule T2):

```mermaid
flowchart TD
    V["herd asks the harness for its version"] --> T{"The tested version?"}
    T -->|yes| P["The tested version's patterns"]
    T -->|no| N{"Does newer cover it?"}
    N -->|yes| P
    N -->|no| X["Refused with no_composer"]
    P --> S{"Does the screen pass them?"}
    S -->|yes| Y["herd may type"]
    S -->|no| W["herd waits for the pane"]
```

The version that counts for a running session is the one it started with. When a harness updates itself on disk, the sessions already running carry on, and the next start of it is refused with `no_composer` until herd knows the new version. The board says why.

### Running another version

- To run Claude Code 2.1.330 or 2.1.325, whose patterns stay built in, put `tested = "=2.1.330"` (or `"=2.1.325"`) under `[probe]` in `~/.herd/profile/harness/claude.override.toml` and approve the file on the board.
- To keep working when a harness updates itself, put `newer = "patch"` under `[probe]` in `~/.herd/profile/harness/<id>.override.toml` and approve the file. herd then runs a later patch release on the tested version's patterns, and raises one notice per version that says so. Every screen still has to pass those patterns, so a screen they don't recognise is never typed into. Taking `newer` out applies at once.
- A new version needs new patterns. Capture its screens and add a pattern set to `crates/herd-composer`, following [its README](../../crates/herd-composer/README.md#adding-a-harness-version). Then change `tested` in `crates/herd-profile/manifests/<id>.toml` and copy the manifest into section 6 of this page; `cargo test -p herd-profile --test docs` fails while the two differ.

What `newer` lets in, with `tested = "=2.1.351"`:

| `newer` | Also runs | Never runs |
| --- | --- | --- |
| absent | nothing else | any other version |
| `"patch"` | `2.1.352`, `2.1.353`, … | `2.2.0`, `3.0.0`, `2.1.350`, `2.1.353-beta` |
| `"minor"` | `2.1.353`, `2.2.0`, `2.9.4`, … | `3.0.0`, `2.1.350`, `2.1.353-beta` |

Only the three numbers count. Both versions must have a suffix after a `-`, or neither: a build hash on both sides (Cursor) is ignored, and a suffix on one side only (`2.1.353-beta`) is never covered.

## 1. Where manifests live

| Place | What it does |
| --- | --- |
| built into `herd` | the four manifests in section 6 |
| `~/.herd/profile/harness/<id>.toml` | replaces the built-in manifest with that `id`, or adds a new one; its `id` must be the file's name |
| `~/.herd/profile/harness/<id>.override.toml` | sets only `[probe].tested`, `[probe].newer` and `notes` of a built-in manifest; for any other `id` it's an error |

A manifest decides what herd runs, so a new or changed file waits for your approval like other guarded profile files ([profile.md](profile.md) section 4). The one exception is `[probe].newer`: taking it out, or narrowing it from `"minor"` to `"patch"`, applies at once. Prefer an override to a full copy, which would hide later fixes to the built-in manifest.

A new `id` adds a variant of a kind herdr supports. Composer patterns and hook dialects are compiled into herd, so a new variant gets no typed prompts: it can start only with `prompt = "arg"` or `"file"`, and herd types nothing into it afterwards.

## 2. Schema

Unknown keys are an error. Every key is optional unless marked required.

```toml
manifest = 0                    # required: schema version of this file
id = "example"                  # required: [a-z0-9-]+, used in config, events and `herd hook <id> ...`
display = "Example Agent"
herdr_kind = "example"          # required: a kind herdr knows; herdr picks the executable for it
roles = ["planner", "worker", "reviewer", "desk", "routine"]   # roles this harness can fill (section 7)
notes = []                      # known limits of the harness, for people reading the manifest

[probe]
executable = ""                 # the program herdr runs for herdr_kind, on PATH; "" = herdr_kind
version_args = ["--version"]
tested = "=1.0.0"               # the one version herd starts and types into (T2)
newer = "patch"                 # optional: also later versions, on tested's patterns: "patch" | "minor"; absent = tested only
launcher_args = 0               # arguments the program's launcher may put before herd's argv (0 to 4)

[launch]
args = ["--name", "{name}"]     # extra argv for herdr agent.start; never permission argv
env = { }                       # extra environment for the pane; herd always adds HERD_SESSION and HERD_HOME
model_args = ["--model", "{model}"]      # appended when a model is chosen
sandbox_args = []               # appended for a start in a dim or dark lane; [] = herd starts the harness inside srt there
prompt = "type"                 # first prompt: "type" (agent.prompt after the start checks) | "arg" | "file"
prompt_args = ["--", "{prompt}"]         # with "arg" and "file"; must begin with "--"
cwd = "worker_cwd"              # "worker_cwd" | "worktree" (herd makes the worktree first)
ready_timeout_ms = 20000        # herdr accepts 3001 to 300000

[contract]
route = "flag"                  # primary delivery: "flag" | "hook" | "first_prompt"
flag_args = ["--contract-file", "{contract_file}"]   # used when route = "flag"

[permissions]                   # one complete permission argv per mode; a missing key means "not offered"
ask = []
reviewed = []
unattended = []

[permissions.reviewer]          # optional, per role: replaces [permissions] as a whole for that role
ask = []

[role_args]                     # other argv per role, after the permission argv
reviewer = []

[session]
id = "preassign"                # first source of the id: "preassign" | "env" | "hook" | "herdr"
id_env = ""                     # variable the harness exports into shell commands; the CLI sends it in ctx
preassign_args = ["--session-id", "{harness_session}"]
id_format = "uuid"              # "uuid" | "safe" ([A-Za-z0-9._-]+)
resume_args = ["--resume", "{harness_session}"]
resume_first = false            # true: resume_args go before every other arg (a subcommand)
resume_needs_file = false       # true: no {harness_session_path} file yet = start again with preassign_args
exit = { prompt = "/exit" }     # a verified clean exit; absent = herd closes the pane through herdr
exit_timeout_ms = 10000

[wake]
peer_tool = ""                  # the harness's own agent-to-agent tool; only switches the contract fragment
wait_loop = ""                  # names contracts/fragments/wait/<name>.md (profile.md section 5); "" = none
composer_read = "detection"     # the four composer keys must compile but aren't used (below)
composer_empty = ""
busy_read = "detection"
composer_busy = ""
start_timeout_ms = 5000         # after typing: how long until a turn must have started
deliver = "keys"                # herd's messages: "keys" (typed, section 5) | "hook" (claude_json or pi_extension)

[hooks]
dialect = "none"                # a compiled adapter: "claude_json" | "pi_extension" | "none"

[hooks.fields]                  # names in the native payload
session = "session_id"
transcript = "transcript_path"
source = "source"
perm = "permission_mode"

[hooks.perm_map]                # native mode -> herd mode; any other value stores NULL and raises a notice
default = "ask"

[[hooks.on]]                    # native event -> herd event ("session_start" | "blocked" | "turn_failed")
native = "SessionStart"
event = "session_start"

[[hooks.on]]
native = "PermissionRequest"
match = ""                      # optional native matcher, written by the installer
event = "blocked"
blocked_kind = "permission"     # "permission" | "question"

[install]
skills = ""                     # directory the harness reads skills from
```

- Patterns use the syntax of Rust's `regex` crate: no look-around, and `\z` for the end of the text.
- The `[wake]` composer keys can't hold the tested patterns, which need more than one regex. The typing check uses the set built into `crates/herd-composer` for the harness and its exact tested version.
- `[probe].tested` takes only an exact version, `"=x.y.z"`.
- herd runs `[probe].executable`, found on herdd's `PATH`, with `version_args`, and gives it 2 seconds. It takes the first `x.y.z` of the output, with a build suffix after a `-` when there is one (`2026.09.02-c22c1a3`). It asks again whenever the program's file changes on disk.
- `newer` compares the three numbers only, as the table under [Running another version](#running-another-version) shows.
- `launcher_args` is for a program whose launcher starts another: Cursor's runs `node` and puts two arguments of its own before herd's.
- `[launch].env` can't set `HERD_SESSION`, `HERD_HOME` or `PATH`: herd sets those.
- `deliver = "hook"` needs `dialect = "claude_json"` or `"pi_extension"`: only Claude Code's hooks and herd's Pi extension can carry a message.

### Template variables

Only `{` + `[a-z_]+` + `}` is a variable, and an unknown one makes the manifest invalid. Any other brace is literal.

| Variable | Value |
| --- | --- |
| `{name}` | the herdr agent name (below) |
| `{herd_session}` | herd's session id (`s_…`), also exported as `HERD_SESSION` |
| `{harness_session}` | the harness's own session id, when herd assigns it or resumes |
| `{harness_session_path}` | the harness's session file, for a harness that resumes by path |
| `{contract_file}` | `~/.herd/state/contracts/<herd_session>.md` |
| `{prompt_file}` | `~/.herd/state/prompts/<herd_session>.md` |
| `{prompt}` | the first prompt; with `prompt = "file"`, the line `Read {prompt_file} and do what it says.` |
| `{integration_dir}` | `~/.herd/state/integration/<id>/`, where herd writes the harness's hook files (Claude's plugin, Pi's extension) at every start |
| `{herd_home}`, `{socket}`, `{spool_dir}`, `{git_common_dir}` | herd's directory, its socket, its spool and the worktree's Git directory, for sandbox rules |
| `{sandbox_file}` | `~/.herd/state/sandbox/<herd_session>.json`, the sandbox settings of a start in a dim or dark lane; only in `sandbox_args` |
| `{model}` | the model the request, the item or the role's `models` entry names |
| `{cwd}` | the start directory |

Paths are canonical, with links resolved, and inserted without escaping, so herd refuses a home or `[paths]` root containing `"`, `\` or a control character. A `{model}` must match `[A-Za-z0-9._:/-]{1,64}`, and no value may start with `-`. With `prompt = "arg"` or `"file"` every argument must be a single line, because herdr types the start line into the pane's shell.

### Agent names

herdr accepts only `[a-z][a-z0-9_-]{0,31}` as an agent name, unique among live agents, so herd builds `{name}` like this:

| Role | Name |
| --- | --- |
| worker | `{plan}-{item_key}` |
| reviewer | `{plan}-{item_key}-rev` |
| planner | `{plan}-plan` |
| desk | `desk` |
| routine | `r-{rule}` |

herd lowercases it, replaces every other character with `-`, and puts an `h` in front when it doesn't start with a letter. A name longer than 32 characters is cut to 27 and gets `-` and a 4-character hash. While a live agent holds the name, herd adds `-2`, `-3` and so on.

## 3. Starting, resuming and closing a session

`session.start` runs these steps, each a herdr call, a `wt` call or a file write. herdd is never the agent's parent process.

| Step | What happens |
| --- | --- |
| 0 | With `prompt = "type"` and no tested composer patterns for the running version, the start is refused with `no_composer`. The item checks of [data.md](data.md) section 4 apply too. |
| 1 | herd creates the `sessions` row as `starting`. |
| 2 | With `launch.cwd = "worktree"`, or `git.create = "herd"` in the profile, herd makes the branch and worktree with `wt`. Otherwise the agent starts in `worker_cwd` and makes its own. A reviewer starts in a worktree of the PR head. |
| 2a | In a dim or dark lane, the harness gets its sandbox settings and its token ([profile.md](profile.md) section 5, "Sandbox"). A harness without `sandbox_args` also gets a launcher that runs it inside `srt`. If herd can't make them, or `srt` or the harness isn't on herdd's `PATH`, the start ends `failed` with reason `sandbox` before any pane opens. |
| 3 | herd writes the contract and the first prompt to files (mode `0600`), and the harness's hook files to `{integration_dir}`. |
| 4 | herd creates the pane, with `HERD_SESSION`, `HERD_HOME` and `[launch].env` in its environment. In a dim or dark lane it adds `GH_TOKEN`, and for an `srt` start puts the launcher's folder first on `PATH`. |
| 4a | The pane's foreground process must be a shell, since `agent.start` types into it. |
| 4b | Claude asks for trust in a new git repository, and its default answer exits. herd can't check in advance, so a start that meets the dialog ends `failed` with reason `trust` and leaves the dialog to you. Codex, Pi and Cursor skip theirs with start arguments. |
| 5 | herd calls `agent.start` with `launch.args`, the permission argv for the mode and role, `role_args`, `contract.flag_args`, `session.preassign_args`, `launch.model_args`, `launch.sandbox_args` in a dim or dark lane ([profile.md](profile.md) section 5, "Sandbox"), and `prompt_args` unless `prompt = "type"`. |
| 5a | herdr's success doesn't mean the agent is ready: it reports dialogs it doesn't know as idle, and times out the same way on a usage error and a long first turn. So herd reads the screen and checks the process's argv against what it asked for. With `prompt = "type"` the composer patterns must match too. For an `srt` start the argv must be the launcher's `srt` command; when the shell ran the harness some other way, herd closes the pane and the start ends `failed` with reason `sandbox`. |
| 6 | herd types the first prompt with `agent.prompt`, under the rules of section 5. |
| 7 | Once herdr lists the agent, herd stores its terminal and pane and sets the session `live`. The harness's own session reference can come later or change: Codex's arrives with the first prompt, Pi's path changes until the first message, and Claude's changes on `/clear`. |

### Resuming

`--resume SID` on `herd plan`, `herd spawn` or `herd desk`, and `session.restart`, start a session with `resume`.

- The arguments are the start's, without `preassign_args` or the prompt, and with `resume_args` (first if `resume_first`, else last). The permission argv is always passed again, because Codex doesn't keep it.
- Claude's contract flag doesn't reach a resumed conversation, whose contract stays as it was until `/clear` or a compaction. The session-start hook and `herd contract` do reach it.
- Pi follows the contract after a resume only with the contract flag, which herd passes. The recorded model comes back by itself.
- With `resume_needs_file` and no session file yet, herd starts the session again with `preassign_args`.
- herd reads the item's lane light again, so a resumed session gets sandbox settings if its lane is dim or dark now, and none if it is lit.

### Sessions herdr restores

After a restart herdr types each agent's resume command into the restored shell, without herd's environment or flags. So Pi runs without its gate and contract, Codex with default permissions, Claude with its old contract, and none of them in a sandbox. herd binds the agent again ([data.md](data.md) section 5), marks it `restored` with its permission mode unknown, and suggests `session.restart`. Until then, `herd` in that pane uses the default home.

A session that started in a sandbox, or whose item's lane is dim or dark now, waits instead: herd holds it, types nothing into it, and files `session.restart` itself ([profile.md](profile.md) section 5, "Sandbox"). That restart closes the pane without typing `exit` and starts the session again with herd's flags, in its sandbox and in the permission mode herd last started it in.

### Closing

`session.close` types the manifest's `exit`, under the rules of section 5, and waits for the agent to leave `agent.list`. If it's still there after `exit_timeout_ms`, herd closes the pane through herdr. For a blocked agent, a version herd has no screen patterns for, a manifest without an `exit`, or with `force`, herd closes the pane at once; that fires no hook and leaves the transcript resumable.

herd types the `exit` only to the agent herdr shows in the session's own terminal. While that agent shuts down, herdr may list it without a kind; it is still herd's, also after a herdd restart, so herd waits and then closes the pane it left. Only another agent in the pane stops the close (`stale_binding`), and then herd closes nothing.

## 4. How the role contract reaches the agent

A manifest names one route. The last row applies on top of it.

| Route | How | Needs |
| --- | --- | --- |
| `flag` | a launch flag points at the contract file, which becomes part of the system prompt | a flag that takes a file |
| `hook` | the session-start hook runs `herd hook <id> session-start`, which prints the contract | registered hooks |
| `first_prompt` | the first prompt starts with ``Run `herd contract` and follow it.`` | a shell |
| always | the example profile's first prompts end with ``Run `herd contract` to re-read your rules.``, and Claude Code's session-start hook prints the primer and the contract at every start, a resume, `/clear` or a compaction included | a shell |

Contracts and prompts always travel as file paths, never in argv or as typed text. Claude accepts `--append-system-prompt-file` though its `--help` doesn't list it.

## 5. News, waking and typing

A session has news while an event addressed to it lies past its cursor ([data.md](data.md) section 6, "Who has news"). It learns of news in the first of these ways its harness has:

| Way | Used for |
| --- | --- |
| herd's own channel | Pi sessions herd started |
| `herd events --wait` | Claude, run in the background |
| peer shortcut | two agents on the same harness with a `peer_tool` (untested) |
| a typed pointer line | any harness with composer patterns for its running version |

- Own channel: herd's Pi extension waits on `herd events --wait --no-ack` and queues one fixed pointer line per unread head: it starts a turn when Pi is idle, and steers when Pi works, after the running tool. herdd files no `session.wake` for Pi.
- `herd events --wait`: the session runs it itself, as its `wait_loop` fragment says. Codex can't rely on it, since its model polls every 30 seconds and can end its turn mid-wait, so Codex gets typed wakes.
- Peer shortcut: the sender uses its harness's own agent-to-agent tool. herdd neither sends nor sees it.
- Pointer line: herdd gives one fixed line (`templates/nudges/pointer.txt`) to a resting session, as a `session.wake` command: through its hooks when it has them (below), else typed into its pane.

herdd files a `session.wake` when a session has had news for longer than `wake_grace_s` and rests. A session that doesn't read gets one pointer, not one per turn ([data.md](data.md) section 6, "The wake rule"). Nudges (`nudge.ci` and the others) are separate commands with their own fixed templates, and never contain text from the forge.

This is what typing a line into a pane looks like, when no hook is there to carry it:

```mermaid
sequenceDiagram
    participant D as herdd
    participant R as herdr
    participant P as Agent pane
    D->>R: what is the agent's status?
    R-->>D: idle
    D->>R: read the screen
    R-->>D: the screen, with colours
    alt empty composer, no dialog or menu, a tested version
        D->>R: agent.prompt with one line
        R->>P: types the line and Enter
        D->>R: has a turn started?
        R-->>D: working
    else anything else on screen
        Note over D: the command waits and is tried again when the pane is free
    end
```

### Hooks instead of keystrokes

Typing races you: a line herd types can land in the middle of yours. So for a harness whose manifest says `deliver = "hook"`, herd hands its messages (wakes, nudges and your replies) to the harness's own hooks, and types only when no hook is there to take one. Claude Code and Pi have such a way in today.

| Harness | herd's messages | Why |
| --- | --- | --- |
| Claude Code | its `Stop` hooks; typed when neither hook is there | the hooks below |
| Codex | typed | its `Stop` hook could carry a message at the end of a turn, but Codex runs a hook only after you trust it in your own Codex configuration, and nothing wakes a resting session. `turn/steer` belongs to Codex's app server, which the screen in the pane would have to join (`--remote`), and only adds to a running turn ([limits](../guide/limits.md#messages-through-hooks)) |
| Pi | herd's extension runs the waiter; typed when no waiter is there | the waiter below |
| Cursor | typed | its `stop` hook can send a follow-up message, but not from a hook herd sets up for one session alone, and nothing wakes a resting session ([limits](../guide/limits.md#messages-through-hooks)) |

```mermaid
sequenceDiagram
    participant C as Claude Code
    participant S as stop hook
    participant W as waiter
    participant D as herdd
    C->>S: a turn ends
    S->>D: anything for this session?
    alt herd holds a message
        D-->>S: the message
        S-->>C: block the stop and give the message
        Note over C: takes it as its next instruction
    else nothing yet
        D-->>S: nothing
        C->>W: starts the waiter in the background
        W->>D: wait while the session rests
        D-->>W: a nudge or your reply
        W-->>C: exits 2, which wakes the session with it
    end
```

herd's Claude plugin registers two `Stop` hooks ([Claude Code's hooks reference](https://code.claude.com/docs/en/hooks#stop)):

- `herd hook claude stop` runs at the end of every turn. When herd holds a message for the session, it prints `{"decision":"block","reason":"<the message>"}`: Claude doesn't stop, and takes the message as its next instruction. herd never blocks two stops in a row: it gives nothing when the payload's `stop_hook_active` is true and herd's stop hook blocked the session's last stop, so herd adds at most one turn to each stop. `stop_hook_active` alone can't tell that, since Claude also sets it in a turn the waiter woke: the waiter is a `Stop` hook too.
- `herd hook claude wait` is herd's waiter. Claude starts it in the background at the end of every turn (`asyncRewake`), and it waits on herdd. When herd has a message for the session while it rests, the waiter prints it and exits 2, which wakes the session with the message. Each new waiter replaces the session's last one, and each takes one message, so a resting session gets one message per rest, as with typing (T4). A waiter gives up after a day, the `timeout` the plugin sets.

herd's Pi extension runs the same waiter, `herd hook pi wait`, when its `herd.json` says `"deliver": "hook"`. It starts the first once herdd knows the pane as the session, and the next each time one ends, for as long as the session runs. When herd has a nudge or a reply for the session while it rests, the waiter prints `{"text":"<the message>"}` and exits 0, and the extension gives the text to Pi with `pi.sendUserMessage`, as a user message. That starts a run; if a run started in the meantime, Pi queues the message until it ends (`deliverAs: "followUp"`). Pi has no stop hook in herd: a message that comes while Pi works waits for the run to end, as a typed one would, and then goes to the waiter. herdd files no wakes for Pi, since the extension brings it news itself (above).

So a message for a working Claude session waits for the end of the turn, and one for a resting session goes to its waiter. At the end of a turn the stop hook gets a waiting message, not the waiter the same stop starts: herdr shows Claude as `working` until its `Stop` hooks are done, and the waiter carries messages only to a resting session. The message then goes in without a rest and a wake.

A message goes through a hook only after the same checks as typing, but the screen: the session is herd's, live and bound, not held, not blocked (a reply and a wake may pass a `herd ask` question), and, for the waiter, resting on a fresh read. The screen doesn't matter because nothing is typed: your draft in the input box stays as it is. herd still refuses a reply or wake (`no_composer`) for a version it has no screen patterns for, as it would if it typed. As with typing (T5), a turn must start within `start_timeout_ms` of the waiter's exit, or the command ends `unknown` and isn't tried again.

herd types the message instead, through the whole typing gate, when no waiter is connected (before a Claude session's first turn ends, before the Pi extension has found herd, after herdd restarts until the waiter reconnects, after a Claude waiter gives up), or when herdd couldn't write it to the hook. A reply that starts with `/` is always typed, since only the input box runs commands. A session you hold gets nothing either way.

A command a hook carried ends `done` with `result.hook`, `stop` or `wait`, and `typed: false`. It counts like a typed one for T4, `[caps]` and the breakers.

### Rules for typing

One executor carries out every act on a pane, under these rules. A message a hook carries skips the screen checks of T2 and T3, since nothing is typed.

| Rule | What it says |
| --- | --- |
| T1 | The session is bound and live, herdr's status is resting (`idle` or `done`) when read just before typing, and no permission request herd's hook or extension saw is open. These are necessary, never sufficient: herdr shows dialogs as idle too. |
| T2 | Nothing is typed unless the running version is the manifest's `[probe].tested`, or a later one its `[probe].newer` covers, and `herd-composer` has a pattern set for the tested version. Then a fresh read of the pane must show an empty composer and no busy screen, dialog or menu, by the tested version's patterns. |
| T3 | If the pane is in use (another status, text in the composer, a dialog, or `composer_dirty`), the command waits as `approved` and is tried again when the pane is free, until it expires. Nothing is typed over you or over a running turn. |
| T4 | One typed command per resting period. A second of the same kind ends `done` with `result.merged_into`; different kinds queue. |
| T5 | After typing, herdd waits `start_timeout_ms` for a turn to start. If none does, the command ends `unknown`, the session is marked `composer_dirty`, and herd types nothing more into it until a turn has run. It doesn't retry. Codex, for one, ignores text ending in a `$word` or `@word` token, so herd's typed lines never end in one. |
| T6 | herdr refuses a prompt for a blocked agent and for empty text, but lets one through while the agent is working (queued) or over an unsent draft (joined). |
| T7 | Before typing a wake, the executor checks the session still has news. If not, the command ends `done` with `result.already_read`. |
| T8 | Text goes only through `agent.prompt`, never `send_text` or `send_keys`: Claude drops part of an unbracketed burst. |
| T9 | herdd never answers a dialog. A bare Enter exits Claude at its trust dialog, approves Claude's plan, and accepts trust in Codex and Pi. Start dialogs and blocked prompts are yours to answer. |

A dialog can still open between the checks and the typing. T5 is what catches that.

## 6. Manifests

herd has three permission modes. Your profile says which harness may run in which mode for each role, and the manifest turns each mode into an argv.

| Mode | Meaning | Claude Code | Codex | Pi | Cursor |
| --- | --- | --- | --- | --- | --- |
| `ask` | the harness asks before risky actions | `--permission-mode manual` | not offered | `--herd-gate ask` | not offered |
| `reviewed` | the harness's reviewer decides most prompts | `--permission-mode auto` | not offered | `--herd-gate reviewed` | not offered |
| `unattended` | nothing asks; never a default | `--permission-mode bypassPermissions` (untested) | `--sandbox danger-full-access --ask-for-approval never` | `--herd-gate off` | `--force --sandbox disabled` |

- Claude's `ask` also allows `herd` without asking. Its mode can change during a session; herd follows it through `[hooks.perm_map]`. herd never uses `plan` mode, because a typed line approves its dialog.
- Codex offers only `unattended`, because its sandbox reaches herdd's socket only through an experimental proxy herd doesn't use. In a dim or dark lane `srt` confines it instead ([profile.md](profile.md) section 5, "Sandbox").
- Cursor offers only `unattended`, because no start argument turns its approvals on.
- Pi's modes are enforced by herd's gate extension, which asks herdd before every tool call. In `reviewed` herd allows Pi's built-in `read`, `grep`, `find` and `ls` and asks for the rest. It's a gate, not a sandbox: an allowed call can do anything your account can.

Each manifest below is the file built into herd, word for word; open it to read every line.

### Claude Code

Claude Code fills every role, takes the contract through a launch flag, and gets herd's messages through its own `Stop` hooks.

<details>
<summary>The built-in manifest, <code>claude.toml</code></summary>

```toml
manifest = 0
id = "claude"
display = "Claude Code"
herdr_kind = "claude"
roles = ["planner", "worker", "reviewer", "desk", "routine"]
notes = [
  "Claude Code's own shell sandbox blocks herdd's socket unless its settings allow it; herd's settings for a dim or dark lane do.",
  "A new git repository shows a trust dialog whose default answer exits Claude.",
  "The contract flag's text is frozen per conversation.",
  "The owner's own hooks run in every herd-started session.",
]

[probe]
version_args = ["--version"]
tested = "=2.1.351"                  # one exact version; the 2.1.325 and 2.1.330 sets stay built in

[launch]
args = ["--name", "{name}", "--plugin-dir", "{integration_dir}"]
model_args = ["--model", "{model}"]
sandbox_args = ["--settings", "{sandbox_file}"]   # a start in a dim or dark lane (profile.md section 5)
prompt = "type"                      # typed only after the composer check for the tested version (T2)
cwd = "worker_cwd"
ready_timeout_ms = 20000

[contract]
route = "flag"
flag_args = ["--append-system-prompt-file", "{contract_file}"]

[permissions]
ask = ["--permission-mode", "manual", "--allowedTools", "Bash(herd:*)"]   # the allow rule lets the agent run `herd` without asking
reviewed = ["--permission-mode", "auto"]
unattended = ["--permission-mode", "bypassPermissions"]

[session]
id = "preassign"
id_env = "CLAUDE_CODE_SESSION_ID"
preassign_args = ["--session-id", "{harness_session}"]
id_format = "uuid"
resume_args = ["--resume", "{harness_session}"]
exit = { prompt = "/exit" }

[wake]
peer_tool = "SendMessage"
wait_loop = "claude"
composer_read = "visible_ansi"
composer_empty = ""                  # not used: herd-composer holds the patterns (section 5, T2)
composer_busy = ""
deliver = "hook"                     # herd's Stop hooks carry nudges, wakes and replies; typed when no hook takes one

[hooks]
dialect = "claude_json"

[hooks.fields]
session = "session_id"
transcript = "transcript_path"
source = "source"
perm = "permission_mode"

[hooks.perm_map]                     # acceptEdits, plan, dontAsk: NULL and a notice
default = "ask"
auto = "reviewed"
bypassPermissions = "unattended"

[[hooks.on]]
native = "SessionStart"
event = "session_start"

[[hooks.on]]
native = "PermissionRequest"
event = "blocked"
blocked_kind = "permission"

[[hooks.on]]
native = "StopFailure"
match = "rate_limit|billing_error"   # the errors that are a usage limit
event = "turn_failed"

[install]
skills = "~/.claude/skills"
```

</details>

- herd's hooks reach Claude as a per-session plugin, which Claude loads only in a trusted repository. `PermissionRequest` reports `blocked`. `StopFailure` reports `turn_failed` only for a usage limit (`rate_limit` or `billing_error`): herd reads it as `session.usage_limited` and trips the item's breaker ([profile.md](profile.md) section 3, "`[breakers]`"). Any other failed turn still reads as a finished one.
- With `deliver = "hook"` the plugin also registers the two `Stop` hooks of section 5, `stop` and `wait`, which carry herd's messages. The waiter needs `asyncRewake`, which every tested version has.
- The composer patterns know the default theme only, not vim mode.
- In a dim or dark lane herd starts Claude with `--settings` and the file it renders from the profile's `templates/sandbox/claude.json`, which switches on Claude Code's own sandbox ([profile.md](profile.md) section 5, "Sandbox"). A lit start has no `--settings`.

### Codex

Codex works as a worker, reviewer or routine, always `unattended`. It takes the contract through its first prompt, and herd types its messages.

<details>
<summary>The built-in manifest, <code>codex.toml</code></summary>

```toml
manifest = 0
id = "codex"
display = "Codex"
herdr_kind = "codex"
roles = ["worker", "reviewer", "routine"]     # planner and desk stay off (section 7)
notes = [
  "Only mode `unattended` is offered: herd does not use Codex's experimental network_proxy.",
  "Text ending in a $word or @word token is not submitted.",
  "Permission arguments are not kept across a resume.",
  "The owner's own Codex hooks run in every herd-started session.",
]

[probe]
version_args = ["--version"]
tested = "=0.154.0"                            # needs an explicit model on this version

[launch]
args = ["-c", "check_for_update_on_startup=false",
        "-c", "projects={\"{cwd}\"={trust_level=\"trusted\"}}",
        "-c", "developer_instructions=\"Run `herd contract` and follow it.\""]
model_args = ["--model", "{model}"]
prompt = "type"
cwd = "worker_cwd"                             # a worker gets a worktree when git.create = "herd"
ready_timeout_ms = 30000

[contract]
route = "first_prompt"

[permissions]                                  # every role; no `ask` or `reviewed` key: not offered
unattended = ["--sandbox", "danger-full-access", "--ask-for-approval", "never"]

[session]
id = "env"                                     # herdr's report is the second source
id_env = "CODEX_THREAD_ID"
resume_args = ["resume", "{harness_session}"]
resume_first = false                           # run form: options first, then `resume <uuid>`
exit = { prompt = "/quit" }

[wake]
wait_loop = "codex"
composer_read = "visible_ansi"
composer_empty = '\x1b\[1m(?:\x1b\[48;(?:2;\d{1,3};\d{1,3};\d{1,3}|5;\d{1,3})m)?›\x1b\[0m(?:\x1b\[48;(?:2;\d{1,3};\d{1,3};\d{1,3}|5;\d{1,3})m)? \x1b\[0m\x1b\[2m(?:\x1b\[48;(?:2;\d{1,3};\d{1,3};\d{1,3}|5;\d{1,3})m)?Ask Codex to do anything\x1b\[0m[^\n]*\r?\n[^\n]*\r?\n[^\n]*\S[^\n]*\s*\z'
busy_read = "visible"                          # the read the busy pattern was tested on
composer_busy = '(?m)^[•◦] [^\n]*\((?:\d+[hm] )*\d+s • esc to interrupt\)'
deliver = "keys"                               # typed: its Stop hook needs trust kept in your Codex config, and nothing wakes a resting session (limits.md)

[hooks]
dialect = "none"                               # no Codex hook yet

[install]
skills = "~/.agents/skills"                    # Codex also reads <cwd>/.agents/skills
```

</details>

- A start in `ask` or `reviewed` is refused with `not_allowed`, naming the modes offered.
- In a dim or dark lane herd starts Codex inside `srt`, with the arguments of a lit start and the settings it renders from `templates/sandbox/codex.json` ([profile.md](profile.md) section 5, "Sandbox"). `--sandbox danger-full-access` keeps Codex from starting a sandbox of its own inside srt's.
- `developer_instructions` reaches the model, and survives a resume.
- The composer check needs herdr's status as well as the patterns, because the busy pattern can miss the last seconds of a turn.
- Codex 0.154.0 needs a model named in the profile (`[roles.<role>] models`).

### Pi

Pi works as a worker or routine, in all three modes through herd's gate extension, and gets herd's messages from that extension.

<details>
<summary>The built-in manifest, <code>pi.toml</code></summary>

```toml
manifest = 0
id = "pi"
display = "Pi"
herdr_kind = "pi"
roles = ["worker", "routine"]                  # planner, reviewer and desk stay off (section 7)
notes = [
  "Every tool call goes through herd's gate extension: a gate inside Pi, not a sandbox.",
  "Without --approve or --no-approve a project-trust dialog opens that herdr reports as idle.",
  "The account's default model can be refused: the profile names the model.",
  "A session herdr restores runs without the gate and without the contract.",
  "The owner's own global Pi extensions load in every herd-started session.",
  "With a login present, every Pi invocation, --version included, touches its agent directory.",
]

[probe]
version_args = ["--version"]
tested = "=1.6.1"

[launch]
args = ["--name", "{name}", "--no-approve", "-e", "{integration_dir}/herd.ts"]
model_args = ["--model", "{model}"]            # the role's models entry; never a compiled name
prompt = "type"
cwd = "worker_cwd"                             # a worker gets a worktree when git.create = "herd"
ready_timeout_ms = 20000

[contract]
route = "flag"
flag_args = ["--append-system-prompt", "{contract_file}"]   # on every resume too; the extension adds it when missing

[permissions]                                  # enforced by herd's extension, which asks herdd before every tool call
ask = ["--herd-gate", "ask"]                   # a flag only the extension registers: Pi refuses to start without it
reviewed = ["--herd-gate", "reviewed"]         # herd allows Pi's built-in read, grep, find and ls; every other tool asks
unattended = ["--herd-gate", "off"]            # the extension's own default is the strictest mode, ask

[session]
id = "preassign"
id_env = "PI_SESSION_ID"
preassign_args = ["--session-id", "{harness_session}"]
id_format = "safe"
resume_args = ["--session", "{harness_session_path}"]   # after -e, --no-approve, the gate flag, the contract flag (section 3)
resume_needs_file = true
exit = { prompt = "/quit" }

[wake]
composer_read = "visible_ansi"
composer_empty = '(?m)^(?:\x1b\[[0-9;]*m)*─{10,}(?:\x1b\[[0-9;]*m)*\n\x1b\[0m\x1b\[7m \x1b\[0m *\n(?:\x1b\[[0-9;]*m)*─{10,}(?:\x1b\[[0-9;]*m)*\n(?:(?:\x1b\[[0-9;]*m)*[^─\n]*\n?){1,4}\s*\z'   # misses text of only spaces with the cursor at its start
deliver = "hook"                               # herd's extension runs the waiter and gives Pi nudges and replies; typed when no waiter takes one

[hooks]
dialect = "pi_extension"

[[hooks.on]]
native = "session_start"
event = "session_start"

[[hooks.on]]
native = "tool_call"
event = "blocked"
blocked_kind = "permission"

[[hooks.on]]
native = "ui_prompt_start"
event = "blocked"
blocked_kind = "question"

[install]
skills = "~/.agents/skills"
```

</details>

- herd copies its extension (`extensions/pi/herd.ts`) to `{integration_dir}` at every start. Every tool call asks herdd, and any error or timeout refuses the call. In `ask` the dialog's first option is Deny. Calls from `codemode` scripts and MCP tools pass through the gate too.
- With `deliver = "hook"` the extension runs herd's waiter and gives Pi herd's nudges and your replies as user messages (section 5). It needs Pi's `pi.sendUserMessage`; on a Pi without it the extension runs no waiter, and herd types.
- The extension reports its dialogs through herdr's `herdr:blocked` bridge, so herdr shows them as `blocked` and refuses typed lines.
- It adds the contract when a run's system prompt lacks it, and reports failed model calls, which herdr shows as finished turns, so herd opens `session.turn_failed`.
- Pi can refuse the account's default model, so the profile names one.
- Your global Pi extensions load beside herdr's and herd's.
- In a dim or dark lane herd starts Pi inside `srt` with `templates/sandbox/pi.json`, so its tool calls pass both herd's gate and srt.

### Cursor

Cursor's `cursor-agent` works as a worker, reviewer or routine, always `unattended`. It takes the contract through its first prompt, and herd types its messages.

herdr's kind `cursor` runs `cursor-agent` from the pane's `PATH`, which can be another build than Cursor's `agent` command. Check `cursor-agent --version` to see which build herdr starts.

<details>
<summary>The built-in manifest, <code>cursor.toml</code></summary>

```toml
manifest = 0
id = "cursor"
display = "Cursor Agent"
herdr_kind = "cursor"
roles = ["worker", "reviewer", "routine"]     # planner and desk stay off: waits and restore untested
notes = [
  "Only mode `unattended` is offered: without --force the owner's own Cursor setting decides whether anything asks, and no start argument turns approvals on.",
  "herdr runs `cursor-agent` from the pane's PATH, which may be another build than `agent`.",
  "No contract flag: the contract arrives through the first prompt.",
  "The owner's own Cursor hooks run in every herd-started session.",
  "Every start rewrites Cursor's own configuration file.",
]

[probe]
executable = "cursor-agent"                    # herdr's program for kind `cursor`
version_args = ["--version"]
tested = "=2026.09.02-c22c1a3"                 # the whole version, build hash included
launcher_args = 2                              # `--use-system-ca` and the launcher's script

[launch]
args = ["--trust"]
model_args = ["--model", "{model}"]            # optional: the account's default model works
prompt = "type"
cwd = "worker_cwd"
ready_timeout_ms = 20000

[contract]
route = "first_prompt"

[permissions]                                  # every role; no `ask` or `reviewed` key: not offered
unattended = ["--force", "--sandbox", "disabled"]

[session]
id = "env"                                     # herdr's report is the second source
id_env = "CURSOR_CONVERSATION_ID"
id_format = "uuid"
resume_args = ["--resume", "{harness_session}"]
exit = { prompt = "/quit" }

[wake]
composer_read = "visible_ansi"
composer_empty = ""                            # the crate's built-in set: one regex cannot hold it
busy_read = "visible_ansi"
composer_busy = ""
deliver = "keys"                               # typed: a stop hook herd adds for one session runs only beside one of yours (limits.md)

[hooks]
dialect = "none"                               # no Cursor hook yet
```

</details>

- The launcher runs `node` with `--use-system-ca` and its script before herd's arguments, hence `executable` and `launcher_args = 2`.
- No trust dialog opens in a new repository. `--resume <chat id>` brings a conversation back, and `CURSOR_CONVERSATION_ID` holds that id.
- With `--force --sandbox disabled`, shell commands run without asking and `herd` reaches herdd's socket.
- A plugin rule doesn't reach the model, so the contract comes through the first prompt.
- In a dim or dark lane herd starts Cursor inside `srt` with `templates/sandbox/cursor.json`. The launcher's `node` runs inside it too.

## 7. Roles and capabilities

| Role | Claude Code | Codex | Pi | Cursor |
| --- | --- | --- | --- | --- |
| planner | yes | no | no | no |
| worker | yes | `unattended` | yes | `unattended` |
| reviewer | yes | `unattended` | no | `unattended` |
| desk | yes | no | no | no |
| routine | yes | `unattended` | yes | `unattended` |

A planner and a desk live long, wait on `herd`, and resume. That rules out:

- Codex, whose waits are polled every 30 seconds, one model request each, and can be dropped;
- Pi, because herdr's restore runs it without its gate and contract;
- Cursor, which is untested at waiting and restoring.

Pi isn't a reviewer for the same restore reason. A Codex or Cursor reviewer runs with full access, not read-only. `unattended` is never a default: your profile must allow it for the role.

Every role says it needs you the same way: the contract tells the agent to run `herd ask` before it stops, since a question in plain text just ends the turn.

`session.start` for a role the manifest doesn't list, a harness your profile doesn't allow for the role, or a mode above the allowed one is refused with `not_allowed`. To allow more, copy the manifest into your profile, edit `roles`, and approve it. A start you make on the board is the exception to the profile: there you may pick any harness whose manifest lists the role, in any mode the manifest offers.

## 8. Observation and hooks

| What herd needs to know | Where it comes from |
| --- | --- |
| working, resting or blocked | herdr's `agent.list`, polled every `herdr_poll_ms`, and herdr's lifecycle events |
| a turn finished | herdr's `completion_seq`, or resting after `working` when the number is missing ([data.md](data.md) section 5, "Finished turns") |
| needs you | herdr's `blocked` status or herd's own `blocked` report, whichever comes first, and `herd ask` |
| permission mode | the launch arguments, then hook payloads |
| harness session id | assigned at start, then the `id_env` variable, then the session-start hook, then herdr ([data.md](data.md) section 5) |
| harness version | `[probe].version_args` |
| a usage limit | Claude Code's `StopFailure` hook with `rate_limit` or `billing_error`, and herd's Pi extension's failed model call whose error reads as a rate or usage limit, a quota or HTTP 429 |

`herd hook <harness> <event>` is in [cli.md](cli.md) section 5. The `dialect` names the compiled adapter that reads the harness's hook payloads:

| Dialect | How herd registers it |
| --- | --- |
| `claude_json` | a plugin directory under `{integration_dir}`, passed at launch; with `deliver = "hook"` it also holds the `Stop` hooks that carry herd's messages (section 5) |
| `pi_extension` | herd's extension and a `herd.json` under `{integration_dir}`, passed with `-e`; with `deliver = "hook"` the `herd.json` tells the extension to run herd's waiter (section 5) |

Both are passed at launch to each session herd starts, so herd writes nothing into your harness configuration, and sessions it didn't start aren't hooked. Codex and Cursor have no dialect; your own hooks for them still run in herd's sessions. herd installs no pre-tool hook: guarding worktrees is `wt`'s job.
