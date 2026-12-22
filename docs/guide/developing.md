# Develop herd

How to build herd, run the gate every change must pass, try it by hand without touching your
real setup, and find your way around the code. If you are new to herd, read
[How herd thinks](concepts.md) first.

**On this page:** [What you need](#what-you-need) · [Build](#build) ·
[Run the checks](#run-the-checks) · [Tests](#tests) ·
[Try herd by hand](#try-herd-by-hand-against-a-fake-herdr) ·
[Twins of the outside services](#twins-of-the-outside-services) ·
[Find your way around](#find-your-way-around) · [Work on the board](#work-on-the-board) ·
[Support a new harness version](#support-a-new-harness-version) ·
[Rules for changes](#rules-for-changes)

## What you need

| Tool | Version | For |
| --- | --- | --- |
| Rust | 1.91 or newer; `rust-toolchain.toml` pins 1.91.1 | everything |
| [Bun](https://bun.sh) | 1.3.14, pinned as `packageManager` in `crates/herdd/web/v2/package.json` | the board, the Pi extension, the herdr plugin, the example programs |
| Chrome or Chromium | any recent one | the board's browser checks and the end-to-end run |

rustup follows `rust-toolchain.toml`. A Rust installed without rustup, such as Homebrew's,
ignores the file; `scripts/check.sh` then warns that fmt and clippy may disagree with the
pinned version, and goes on.

You don't need herdr, a profile, or an account with GitHub or Linear. Every test runs against a
fake herdr in a temporary herd home, and against
[twins of the services herd calls](#twins-of-the-outside-services).

## Build

```sh
cargo build --workspace
```

To install your build on your Mac, run `scripts/install.sh` ([Run herd day to day](operating.md)).
It builds `herd`, `wt` and `artifacts` in release mode with your home folder's path remapped out
of the binaries, and refuses to install one that still holds it.
`crates/artifacts/tests/safety.rs` checks the same for `artifacts`.

## Run the checks

One script runs everything a pull request must pass, from any folder of the repository:

```sh
scripts/check.sh           # everything: needs Rust, Bun and Chrome
scripts/check.sh --quick   # Rust, and the board's unit tests, bundle and types: no Chrome
```

```mermaid
flowchart LR
    A["Rust: fmt, clippy, tests"] --> B["Bun: unit tests"]
    B --> C["Board: bundle and types"]
    C --> D{"--quick?"}
    D -- yes --> E["done"]
    D -- no --> F["Board: browser checks"]
    F --> G["End-to-end run"]
```

Step by step, it:

| Step | What runs | With `--quick` |
| --- | --- | --- |
| Clean environment | unsets `HERDR_SOCKET_PATH`, `HERDR_PANE_ID`, `HERDR_SESSION`, `HERDR_ENV`, `HERD_SESSION` and `HERD_HOME`, and sets `CARGO_TARGET_DIR` to the checkout's `target/` | yes |
| Private words | when `HERD_PRIVATE_WORDS` is set, fails if a tracked file holds one of them (`git grep`, case ignored) | yes |
| Toolchain | warns when `rustc --version` isn't the pinned one | yes |
| Format | `cargo fmt --all --check` | yes |
| Lint | `cargo clippy --workspace --all-targets -- -D warnings` | yes |
| Rust tests | `cargo test --workspace` | yes |
| Board packages | `bun install --frozen-lockfile` in `crates/herdd/web/v2` | yes |
| Bun tests | `bun test crates/herdd/web/ extensions/pi extensions/herdr examples/` | yes |
| Bundle and types | `bun build.ts --check` and `node_modules/.bin/tsc --noEmit` in `crates/herdd/web/v2` | yes |
| Browser checks | `v2-check`, `v2-check-work`, `v2-check-attention`, `v2-check-shell` and `v2-check-setup` from `crates/herdd/web/dev/`, screenshots in `target/shots/<name>` | no |
| End-to-end run | `cargo build -p herd -p artifacts -p herd-testkit --bins --examples`, then `crates/herdd/web/e2e/run.ts` with screenshots in `target/shots/e2e` | no |

It stops at the first step that fails, and ends with `All checks passed.` (or
`Quick checks passed`).

### Run one part by hand

Unset the same variables when you run a part yourself, so no test reaches your live herdr:

```sh
env -u HERDR_SOCKET_PATH -u HERDR_PANE_ID -u HERDR_SESSION -u HERDR_ENV -u HERD_SESSION -u HERD_HOME \
  cargo test -p herd --test a4_spawn       # one story: herdd, the real CLI and a fake herdr
env -u HERDR_SOCKET_PATH -u HERDR_PANE_ID -u HERDR_SESSION -u HERDR_ENV -u HERD_SESSION -u HERD_HOME \
  cargo test -p herdd                      # one crate
bun test crates/herdd/web/                 # the board's unit, connection and drift tests
bun test extensions/pi                     # the Pi extension
bun test extensions/herdr                  # the herdr plugin
bun test examples/                         # the example programs, such as the ntfy notifier
```

Keep the build folder inside the checkout (the default `target/`) and keep the checkout's path
short. Tests create Unix sockets under `target/`, socket paths have a length limit, and herdd
refuses a home under the system's temporary folder.

> [!WARNING]
> Never point a test or a hand-run daemon at your real herdr socket, at `~/.herd`, or at ports
> 4848 and 4849, which an installed herd or `artifacts serve` holds.

## Tests

| Kind | Where | What it proves |
| --- | --- | --- |
| Unit tests | next to the code, in each crate's `src/` | one module's rules |
| Crate tests | `crates/<crate>/tests/` | a crate through its public API, such as herd-store's crash tests or `wt`'s removals in temporary repositories |
| Story tests | `crates/herd/tests/a*.rs`, one file per feature | a whole feature end to end: herdd in process with the real engines, the real `herd` binary, a fake herdr and the owner on the web API |
| Docs tests | herd-profile, herd-store, the board's drift test | the reference pages and the code agree ([Rules for changes](#rules-for-changes)) |
| Board tests | `crates/herdd/web/**/*.test.ts` | the board's pure functions, its connection, and the mock against real herdd answers |
| Browser checks and end-to-end | `crates/herdd/web/dev/v2-check*.ts`, `crates/herdd/web/e2e/run.ts` | the board in headless Chrome, under herdd's real headers |

A story test builds its world with the rig in `crates/herd/tests/common/mod.rs`: a temporary
home, a scratch folder, the in-process fake herdr, herdd with `RealEngines`, the real `herd`
binary through `CleanCommand`, and the owner through `WebOwner`. `crates/herd/tests/a4_spawn.rs`,
from a planner asking for a worker to the worker's first prompt, is the best one to copy from.

A test's comment says which mistake it catches. When you add one, break the code on purpose once,
watch the test fail, then restore it.

## Try herd by hand against a fake herdr

You can run the real daemon without a real herdr. Build the fake and start it:

```sh
cargo build -p herd --bins --examples
target/debug/examples/story-herdr     # prints its socket path; Ctrl-D stops it
```

The fake starts each agent ready at once, showing Claude Code 2.1.351's empty input box, and
answers a prompt with a short turn. Then, in a second terminal:

1. Make a home under `target/` (not under `/tmp`, which herdd refuses) and copy
   `profiles/example` into it as `profile/`.
2. In that copy's `profile.toml`, point `repos_root`, `worktrees_root`, `worker_cwd` and the plan
   folders under the same `target/` folder, set `[web] port = 0`, and set `[watch] herdr_socket`
   to the path the fake printed. The file doesn't expand variables, so write the paths out.
3. Put a stub `claude` that prints the tested version (`echo "2.1.351 (Claude Code)"`) first on
   your `PATH`. herdd checks the harness version before it starts a session; the fake runs no
   real agent.
4. Start `herd --home <home> daemon`, run `herd --home <home> web open`, and approve the profile
   on the board.

`herd daemon` prints the board's address (`herdd: serving ... and http://127.0.0.1:<port>`).

## Twins of the outside services

herd calls two services outside your computer: Linear's GraphQL API for the Linear intake
(through `curl`), and GitHub's GraphQL API for the forge, the merge act and the issue intake
(through `gh`). It calls no other. A `[notices]` program of yours may call whatever it likes,
but that is your program, not herd. No test reaches any of them.

herd-testkit has a twin of each instead: a small server on `127.0.0.1` and a free port that
answers what herd sends the way the service does, refusals included, and keeps what herd sent.
herd's own clients run unchanged against them.

| Twin | Stands in for | Seed it with | Read back |
| --- | --- | --- | --- |
| `LinearTwin::start(token)` | Linear, with one team (`EX`) and herd's agent user (`herd`), which the token belongs to | `delegate`, `describe`, `set`, `session`, `stop` | `calls`, `all_calls`, `activities`, `plans`, `plan_steps` |
| `GitHubTwin::start(account)` | GitHub, and a `gh` that has a token for that account only | `open_pr`, `edit`, `push`, `report`, `approve`, `repo`, `commit`; for issues `open_issue`, `edit_issue`, `label_issue` | `pr`, `issue`, `comments`, `calls`, `writes` |

Give herdd the Linear twin with `herdd::LinearSetup { endpoint: linear.url(), .. }`, and the
GitHub twin with `herdd::ForgeSetup { client: Some(Arc::new(GhCli::new(hub.gh()))), .. }`.

What they refuse, as the real services do:

- The Linear twin answers `401` without the token, and refuses an activity type or a plan step
  status Linear doesn't have.
- The GitHub twin refuses a merge that names another head than the PR's, with GitHub's "Head
  branch was modified", and a merge method the repository doesn't allow. It refuses a blank
  comment, or one on an issue it doesn't have.
- `label_issue(repo, n, label, by)` puts a label on as `by`, later than every other label event.
  A label set any other way reads as put on by the twin's own account, so herd takes it.

A story test starts the twins it needs before the rig and keeps them to the end:

```rust
let hub = GitHubTwin::start("example-user");        // the example profile's [forge] account
hub.open_pr("example-org/app", 12, HEAD);
hub.report("example-org/app", 12, vec![CheckRun::passed("build")]);
let mut r = Rig::prepared().await;
r.forge = herdd::ForgeSetup {
    client: Some(Arc::new(GhCli::new(hub.gh())) as Arc<dyn GitHub>),
    poll_override: Some(Duration::from_millis(200)),
};
r.start().await;
```

`push` moves a PR's head and leaves the checks on the commit they ran on, which is how the stale
head the ready gate guards against looks until you `report` on the new head. When a step changes
several things of a PR, make them in one `edit` (`p.push(..)`, `p.files = ..`, `p.report(..)`)
so no poll sees half of it.

`crates/herd/tests/a37_intake_to_merge.rs` runs both twins in one story, from an issue delegated
in Linear to a merged pull request, with the reviewer herd starts on the ready head and its
verdict on the way. Start there. `a47_issue_intake.rs` does the same for a GitHub issue with a
label, and `a61_issue_intake_safety.rs` shows who may label one.

Outside Rust, `cargo run -p herd-testkit --example twins [ACCOUNT]` starts the GitHub twin, prints
where it is as one line of JSON (`{"github": URL, "gh": PATH}`), and runs until its input closes.
`POST <github>/_twin/pr` seeds a PR from JSON. The board's end-to-end run uses it, and so can you
when you try herd by hand: put the folder of the `gh` it prints first on herdd's `PATH`.

When herd starts calling another service, give it a twin here before the first story test that
needs it, and say in the twin's doc comment what it refuses.

## Find your way around

A command takes one path through the code. The `herd` CLI sends a request over a Unix socket.
herdd's `submit.rs` works out who sent it and asks `decide()` in herd-profile for its level,
then runs it, holds it for your approval, or refuses it. herd-exec carries out anything that
touches a pane, talking to herdr through herdr-client. herd-store records every step. Meanwhile
herd-observe watches herdr and keeps the session rows true to it.

```mermaid
sequenceDiagram
    participant C as herd CLI
    participant D as herdd
    participant P as herd-profile
    participant E as herd-exec
    participant R as herdr
    C->>D: cmd.submit over the socket
    D->>P: decide: which level?
    P-->>D: run, hold for the owner, or refuse
    D->>E: run the act
    E->>R: start, type or close, through herdr-client
    D-->>C: the command and its status
```

### How the crates depend on each other

Each arrow is a direct dependency in a crate's `Cargo.toml`. Two crates stay out of the picture
to keep it readable: `herd`, the binary, sits on top and depends on `herdd`, `herd-exec` and
`herd-observe`, so on every crate below them; and `herd-protocol`, the shared types, sits at the
bottom under `herd-forge`, `herd-profile` and `herd-store`.

```mermaid
flowchart TD
    herdd["herdd"] --> artifacts["artifacts"]
    herdd --> forge["herd-forge"]
    herdd --> profile["herd-profile"]
    herdd --> store["herd-store"]
    exec["herd-exec"] --> composer["herd-composer"]
    exec --> forge
    exec --> profile
    exec --> store
    exec --> client["herdr-client"]
    observe["herd-observe"] --> store
    observe --> client
```

herdd doesn't depend on herd-exec or herd-observe: it defines the engines it needs, and
`herd daemon` (`crates/herd/src/engines.rs`) plugs the real ones in. `artifacts`,
`herd-composer` and `herdr-client` depend on no herd crate. `wt` depends on none either: herd
runs it as a program. `herd-testkit` depends on `herd-protocol` and is a dev-dependency only.

| Crate | What it is | Start at |
| --- | --- | --- |
| `herd` | The `herd` binary: CLI, hooks, spool, `herd daemon` | `src/cli.rs` |
| `herdd` | The daemon: every write, the web server, GitHub, rules, the intake | `src/submit.rs` |
| `herdd/web` | The board | [its README](../../crates/herdd/web/README.md) |
| `herd-store` | The only code that opens the database | [its README](../../crates/herd-store/README.md) |
| `herd-profile` | Loads the profile; `decide()`, the rights table and the harness manifests | `src/policy.rs` |
| `herd-exec` | Starts, closes and types into panes; merges, reviews and cleans up | `src/gate.rs` |
| `herd-observe` | Turns herdr's agents into session rows | `src/lib.rs` |
| `herd-composer` | Says whether herd may type into a pane | [its README](../../crates/herd-composer/README.md) |
| `herdr-client` | Typed client for herdr's socket, and a fake herdr | [its README](../../crates/herdr-client/README.md) |
| `herd-forge` | Reads GitHub through `gh`, and its two writes | `src/read.rs`, `src/issues.rs` |
| `herd-protocol` | Wire types, command kinds, the `HERD_HOME` layout, the spool format | `src/envelope.rs` |
| `herd-testkit` | Test helpers and the twins | `src/lib.rs` |
| `wt`, `artifacts` | The two tools that ship with herd | [wt](../../crates/wt/README.md), [artifacts](../../crates/artifacts/README.md) |

Outside `crates/`: `profiles/example` is the example profile, and tests use it too.
`extensions/pi` is herd's extension for the Pi harness. `extensions/herdr` is herd's plugin for
herdr ([herd in herdr](board.md#herd-in-herdr)); it uses the board's Inbox order from
`crates/herdd/web/v2/src/attention.ts`, and `crates/herd/tests/a40_herdr_plugin.rs` runs it with
Bun. `examples/notices` holds an example `[notices]` program.

### herd

Every verb is a thin client: it works out who is calling, sends one request to herdd, and prints
the answer as text or `--json`. A verb herd doesn't know runs `herd-<verb>` from your `PATH`.

| File | What |
| --- | --- |
| `src/cli.rs` | Every verb, its flags and its output |
| `src/ctx.rs` | Who is calling: the only place that reads herdr's pane variables |
| `src/client.rs`, `src/spool.rs` | The socket client, and the spool that keeps reports and milestones while herdd is down |
| `src/hook.rs` | `herd hook <harness> <event>`, which a harness's hooks call |
| `src/engines.rs` | `herd daemon`: wires the real observer and executor into herdd |
| `src/ext.rs` | `herd-<verb>` from `PATH` |
| `examples/story-herdr.rs` | The fake herdr for trying herd by hand |

### herdd

herdd is the only process that writes herd's state or acts on a pane.

<details>
<summary>Every file of <code>crates/herdd/src</code>, by area</summary>

| Area | Files |
| --- | --- |
| Start-up and wiring | `lib.rs` (start-up, shutdown, how the parts connect), `state.rs`, `sys.rs` |
| The command pipeline | `submit.rs` (actor, rights, level, approval, run), `dispatch.rs` (who is calling, the read methods), `resolve.rs` (session names), `wire.rs`, `cards.rs` (what an Inbox card asks) |
| Socket, web and sign-in | `socket.rs`, `http.rs`, `web.rs` (the embedded board), `web_session.rs`, `term.rs` (the live view), `settings.rs` (board settings) |
| What the board reads | `board_api.rs`, `projection.rs`, `prs.rs`, `rescues.rs`, `lanes.rs` |
| The profile | `profile_watch.rs` (scans and approvals), `ack_edit.rs` (approve with your edits), `profile_edit.rs` (editing from Settings) |
| GitHub | `forge.rs` (the watcher), `reverts.rs` |
| herd's own commands | `rules.rs` (wakes, nudges, starts), `fire.rs` (your rules and routines), `openings.rs` (lane schedules), `cleanup.rs`, `reviewers.rs`, `restored.rs`, `revisit.rs` (after a hand back) |
| Guardrails | `breakers.rs`, `grades.rs`, `review.rs` (when a `merge` verdict holds), `supervisor.rs` |
| Costs | `ledger.rs`, `transcript.rs` |
| Plans in, files out | `plan_source.rs`, `notes.rs`, `import.rs`, `status.rs`, `digest.rs` (with the desk brief), `spool.rs` (replay) |
| The intake | `intake.rs` (the port), `intake/text.rs` (cleaning an issue's text), `intake/github.rs`, `intake/linear.rs`, `intake/linear/api.rs` |
| Artifacts, notices, backups | `library.rs` (the Library and the content host), `comments.rs` (your comments, sent to the session that made the page), `notices.rs` (the `[notices]` program), `backup.rs` |

`tests/board_api.rs` drives the web server over real HTTP, and `tests/forge.rs` the forge watcher.

</details>

### The libraries

**herd-profile** is a pure library: no herdr, no network, no processes, and it reads only the
paths it is given. `src/files.rs` holds the three TOML files, `src/policy.rs` the one
`decide()`, `src/rights.rs` who may file which command, `src/ack.rs` what applies at once and
what waits, `src/template.rs` the contracts and prompts, `src/harness/` the manifests and the
hook adapters, and `manifests/*.toml` the built-in harness manifests.

**herd-exec** is the only code that starts, closes or types into an agent's pane. Before typing,
the gate in `src/gate.rs` checks that the session is herd's own, resting, on a tested harness
version, with an empty composer. `src/check.rs` builds the input to `decide()` (`decide_for`),
and `src/layout.rs` decides where a new pane goes. There is a file per act: `start.rs`,
`close.rs`, `acts.rs`, `dispatch.rs`, `review.rs`, `merge.rs`, `retire.rs` and `rescue.rs` (the
cleanup), `rule_exec.rs`, `judge.rs`, `supervisor.rs`, `notices.rs`, `sandbox.rs` and `tidy.rs`.

**herd-observe** never acts on a pane. Where it and herd-exec touch the same session row, the
rules at the top of `src/lib.rs` say who owns it, so a session that is starting or closing is
never misread as gone.

**herd-forge** runs one GraphQL query per poll through `gh`, as the account the profile names,
and turns the answer into PR facts and signals (`src/signals.rs`). It writes twice: the merge act
(`src/merge.rs`), a merge or an add to the merge queue that names the head the ready gate passed,
and the issue intake's status line (`src/issues.rs`), a comment on an issue.

**herd-protocol** holds one definition of every request, answer and command kind, so the CLI,
herdd and the store can't drift apart. It also fixes the layout of herd's home (`src/home.rs`)
and the spool format (`src/spool.rs`).

**herd-testkit** is for tests only. `temp_home()` makes a home under `target/`,
`ProfileBuilder` edits a copy of `profiles/example`, `CleanCommand` runs a child with an empty
environment, `WebOwner` and `SseReader` act as the owner on the board's API, and `LinearTwin`
and `GitHubTwin` stand in for [the services herd calls](#twins-of-the-outside-services).

> [!IMPORTANT]
> `CleanCommand`, `WebOwner` and `SseReader` block the thread. A test that runs a daemon or a
> fake herdr in the same process needs a multi-thread Tokio runtime
> (`#[tokio::test(flavor = "multi_thread", worker_threads = 4)]`) and must call them inside
> `tokio::task::spawn_blocking`, or it hangs. The twins serve on threads of their own, so a test
> calls them from anywhere.

## Work on the board

The board is a React and TypeScript app in `crates/herdd/web/v2/src`, bundled into the
checked-in `crates/herdd/web/v2.js`. You can work on it with only Bun, against a dev server that
stands in for herdd:

```sh
cd crates/herdd/web/v2 && bun install --frozen-lockfile && cd -
bun crates/herdd/web/dev/server.ts           # prints a sign-in URL on port 4850
bun crates/herdd/web/v2/build.ts             # rebuild v2.js after a source change
```

The [board's README](../../crates/herdd/web/README.md) covers the dev server and its scenarios,
the security rules, the tests, and what to do when herdd's API changes.

## Support a new harness version

herd types into a pane only on a harness version it has tested. The composer patterns in
`crates/herd-composer` are keyed by exact version, and each built-in manifest in
`crates/herd-profile/manifests/` names the one version it was tested against (`[probe] tested`).
When a harness updates itself, herd refuses to type into it (`no_composer`) until that version is
added.

The steps are in
[herd-composer, "Adding a harness version"](../../crates/herd-composer/README.md#adding-a-harness-version).
Until then, you can go back to the tested version with a manifest override in your profile
(`harness/<name>.override.toml`), or let herd run a later patch release on the tested version's
patterns with `newer = "patch"` under `[probe]` in that file. herd's own lookups in
`crates/herd-composer` stay exact; `Manifest::checks_for` in `crates/herd-profile` picks the
version whose patterns herd uses.

## Rules for changes

- When you change behaviour, update the guide page that describes it and the reference page that
  defines it in the same change.
- Some tests read the docs, so a change to one side fails until the other side matches:

  | Test | Keeps in step |
  | --- | --- |
  | `crates/herd-profile/tests/docs.rs` | the built-in manifests and [harness.md](../reference/harness.md) section 6, verbatim; every TOML example of the [profile.md](../reference/profile.md) sections it names parses |
  | `crates/herd-profile/tests/lanes.rs` | the lane examples of profile.md and [configuring.md](configuring.md), and configuring.md's hard stops with `profiles/example/policy.toml` |
  | `crates/herd-store/src/contract_check.rs` | the schema and statements with [data.md](../reference/data.md) |
  | `crates/herdd/web/dev/contract.test.ts` | the mock's optional fields with [wire.md](../reference/wire.md) |

  `crates/herd-protocol/tests/wire_examples.rs` and `kinds.rs` hold copies of the JSON examples of
  wire.md and [cli.md](../reference/cli.md): change both together.
- Nothing in the repository or in a release binary may name a real home folder, account or
  machine. Tests use temporary homes; examples use `~` and made-up names. Keep your own private
  words in your environment: with `HERD_PRIVATE_WORDS="word,another word"` set,
  `scripts/check.sh` fails if a tracked file holds one of them (case is ignored).
- herd never reads, types into or closes a pane it didn't start. The tests in
  `crates/herd/tests/a8_foreign_panes.rs` audit every request to the fake herdr against that
  rule. Keep them passing.
- Rebase branches on `main` rather than merging `main` in, and push with `--force-with-lease`.
  Commit messages say what changed and why, in plain sentences.

---

This is the last guide. The [reference pages](../README.md#reference) hold the exact rules:
every flag, field and exit code.
