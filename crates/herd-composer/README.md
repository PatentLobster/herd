# herd-composer

Answers one question from one read of an agent's pane: may herd type here now? The answer is yes
only when the agent is resting, its composer is empty, and nothing else is on screen.

herd-exec's typing gate calls it before every line herd types (rule T2 in
[harness.md](../../docs/reference/harness.md) section 5). It has no I/O: the caller reads the pane
from herdr and passes the text in.

It is strict because an Enter typed at the wrong moment can approve a plan, accept a trust dialog
or approve a tool call. So the answer is `Empty` only when a tested pattern proves it, and every
doubt gives another verdict.

```mermaid
flowchart TD
    R["One read of the pane"] --> T{"A tested set for this harness, version and read?"}
    T -- no --> U["Unsupported: never type"]
    T -- yes --> S{"herdr status, if given, idle or done?"}
    S -- no --> N["NotEmpty: hold, show the reason"]
    S -- yes --> P{"Every empty pattern matches, no busy one?"}
    P -- no --> N
    P -- yes --> E["Empty: herd may type"]
```

## Entry points

- `check_builtin(harness, version, read)` returns a `Verdict`. Only `Empty` allows typing.
  `check_claude`, `check_codex`, `check_pi` and `check_cursor` do the same for one harness.
- `knows(harness, version)` says whether a tested pattern set exists for that exact version.
- `start_dialog(harness, version, read)` says whether a screen is the harness's start-up trust
  dialog, after a start that did not become ready. herd never types into it.
- `check_with` and `CompiledSet` run a `PatternSet` given as data, for example from a harness
  manifest, so a new version can ship patterns without new code. The `serde` feature makes it
  deserialisable.
- The `samples` feature embeds a few real screens per state for other crates' tests, from
  `samples/<harness>-<version>.jsonl` (Claude Code, Codex and Pi; Cursor has none).

```rust,ignore
use herd_composer::{check_codex, Read, ReadKind, Verdict};

let read = Read::new(ReadKind::VisibleAnsi, ansi).with_status(status);
match check_codex("0.154.0", &read) {
    Verdict::Empty { known_gap } => { /* the screen allows typing */ }
    Verdict::NotEmpty(reason) => { /* hold the command; show the reason on the board */ }
    Verdict::Unsupported(why) => { /* never type */ }
}
```

Built-in sets exist for these exact versions:

| Harness | Version | Reads |
| --- | --- | --- |
| Claude Code | 2.1.325, 2.1.330, 2.1.351 | `visible_ansi`, `detection` |
| Codex | 0.154.0 | `visible_ansi` |
| Pi | 1.6.1 | `visible_ansi`, `detection` |
| Cursor | 2026.09.02-c22c1a3 | `visible_ansi` |

Pass the bare version (`2.1.351`, not `2.1.351 (Claude Code)`). Any other version, harness or
read kind is `Unsupported`.

## Verdicts

- `Empty { known_gap }`: every `empty` pattern matched, no `busy` pattern matched, and herdr's
  status, when given, is `idle` or `done`.
- `NotEmpty(reason)`: `UnsentText`, `Dialog`, `Busy`, `Menu` or `UnknownLayout`.
- `Unsupported(why)`: no tested set for this harness, version or read kind, a missing status
  where the set needs one, or a pattern that doesn't compile.

It also refuses empty reads, stray control characters, screens with the composer box cut or the
footer too long, and a set that has no `empty` pattern (it would accept everything).

## Traps

Plain text handed in as the ANSI read gives `Unsupported(NotAnsi)`. On Claude's ANSI read the only
sign of a running turn is the grey colour of `❯`, so plain text would let a working screen pass.
The grey differs between versions (2.1.351 draws a lighter one than 2.1.330), and each set names
its own.
This happens if the caller forgets `--format ansi`, or reads `--source detection --format ansi`,
which carries no colours.

A status you pass is always honoured: anything but `idle` or `done` is `NotEmpty`. The Codex and
Cursor sets require it; for Claude and Pi it is optional.

`Verdict::is_empty()` is true for every `Empty`, including one with a known gap. Use
`is_empty_strict()` to refuse gaps. The one gap is a composer holding only spaces
(`WhitespaceOnlyDraft`): on Claude's reads and Pi's `detection` read it looks the same as an empty
composer, and typing then sends the spaces in front of the line.

What it doesn't see, and herd-exec has to cover:

- The time between the read and the typing. A dialog can open in between.
- A prompt just submitted on Claude or Pi. herdr keeps the previous `done` for about 0.9 s, and Pi
  draws its Working line up to 0.9 s after the prompt. Codex has a guard for this
  (`codex_prompt_just_sent`); Claude and Pi don't.
- The other typing rules in harness.md section 5: a live session herd owns, no open permission
  request, one typed command per resting period.

## Tests

```sh
cargo test -p herd-composer
cargo test -p herd-composer --features samples   # adds tests/samples.rs
```

| File | What it checks |
| --- | --- |
| `tests/fixtures.rs` | every read of every captured screen gets the verdict its state label calls for |
| `tests/parity.rs`, `tests/cursor.rs` | the Rust sets agree with the Python reference checks in `tests/prototypes/` |
| `tests/mutation.rs` | each pattern, broken on purpose, is noticed by a test |
| `tests/claude_2_1_330.rs`, `tests/claude_2_1_351.rs` | the later Claude Code versions |
| `tests/codex_background.rs` | Codex's composer drawn with a background colour |
| `tests/box_edges.rs` | Claude's composer box at its edges, against 20,000 generated screens |
| `tests/hand_made.rs` | hand-made screens for what no capture shows |
| `tests/fail_closed.rs` | every doubt gives a verdict other than `Empty` |
| `tests/known_gaps.rs` | the one known gap, a composer of only spaces |
| `tests/start_dialog.rs` | start-up trust dialogs, and nothing else, are recognised |
| `tests/samples.rs` | the embedded samples, with `--features samples` |

Add `-- --nocapture` to print the result tables.

The fixtures in `tests/fixtures/<harness>-<version>.jsonl` are real screens, one JSON object per
line (`source`, `origin`, `state`, `size`, `herdr_status`, and the reads). They were sanitised one
character for one character, so the layout is unchanged. One label is misleading: in the Codex
fixture, the `verifier` capture labelled `dialog-trust` shows the update dialog, and the trust
dialog itself is labelled `dialog-hooks-review`. A test pins this.

`cargo run --release --example cost` times a check over every capture (a few microseconds each).

## Adding a harness version

Until a set exists for the running version, every verdict is `Unsupported` and herd types nothing,
unless the owner lets herd check a later version with the tested version's set (`[probe].newer`,
[harness.md](../../docs/reference/harness.md) section 2). This crate's lookups stay exact.

1. Capture, through herdr only, in an isolated herdr session (`herdr --session NAME server` with
   an empty environment and its socket set on every call, never your default session) and scratch
   git repositories. For each state, at two or more pane sizes and ideally ten times per state
   and size, read at the same moment `pane read --source visible --format ansi`,
   `--source visible`, `--source detection`, and the agent's herdr status. Cover: idle and empty
   (fresh, after turns, after errors, after Ctrl+C), every hint the empty composer shows, unsent
   text (short, wrapped, spaces only, the placeholder typed literally), every menu, working (with
   and without a draft, and right after a prompt while herdr still says `done`), every dialog
   (permission, trust, plan, update, hooks), and the screen after exit.
2. Sanitise one character for one character: home paths, user and host names, ids (including
   fragments cut by wraps or `…`), your skills, extensions, MCP servers and menu entries. Scan the
   result for leftovers.
3. Add the records to `tests/fixtures/<harness>-<version>.jsonl`. Add the file to `FILES`, the
   state labels to `expect()` and the source to `provenance()` in `tests/common/mod.rs`.
4. Write the set. Start from the previous version's `PatternSet` (in the manifest or
   `src/builtin.rs`), change the version, and run the tests. Add it to `builtin_sets()`, add a
   `DialogSet` to `src/start.rs` if the harness has a start dialog, and a samples file to
   `src/samples.rs`. Change a pattern only where a capture proves a difference. False positives
   must be zero; a gap is allowed only as a named `KnownGap` with a test. Add at least one caught
   mutation per new pattern to `tests/mutation.rs`.
5. If you wrote the check in Python first, put it in `tests/prototypes/`, load it from
   `tests/python/reference.py`, and regenerate the results with
   `python3 -I tests/python/reference.py > tests/fixtures/prototype-results.jsonl`.

Then move the manifest's `tested` version in `crates/herd-profile/manifests/`.

### The `PatternSet` shape

A manifest's single-regex keys (`composer_read`, `composer_empty`, `busy_read`, `composer_busy`,
harness.md section 2) can't express the built-in sets. A `PatternSet` can. As JSON (TOML has the
same shape):

```json
{"harness": "pi", "version": "1.6.1", "resting_status": [],
 "reads": [{"read": "detection", "known_gap": "whitespace_only_draft",
            "empty": [{"name": "pi_detection", "matcher": {"regex": "(?m)^─{10,}\\n..."}}],
            "busy": [{"reason": "busy", "check": {"name": "pi_working", "on": "no_sgr", "matcher": {"regex": "(?m)^── \\S+ Working ─"}}}],
            "reasons": [{"reason": "dialog", "check": {"on": "no_sgr", "matcher": {"regex": "↑↓ navigate"}}}]}]}
```

A box matcher is `{"box": {"top": "...", "line": "...", "bottom": "...", "footer_max": 8,
"footer_forbid": "..."}}`. `on` is `as_read` (the default) or `no_sgr`. A matching `busy` entry's
`reason` becomes the verdict's. An empty `resting_status` makes the status optional; a non-empty
one makes it required.
