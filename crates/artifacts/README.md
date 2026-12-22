# artifacts

A local home for the pages and files your coding agents make: reports, reviews, mock-ups. An agent
writes a folder, and you open it in a browser on the same machine.

```sh
artifacts new reviews widget-review --title "Widget review"   # make the folder; prints where to write
artifacts touch reviews/widget-review                         # after writing: record the update
artifacts serve                                               # serve the pages on http://localhost:4848
```

It is one small binary with no daemon. It listens only on loopback and makes no network
requests.

```mermaid
flowchart LR
    A["artifacts new"] --> B["Write index.html and files"]
    B --> C["artifacts touch"]
    C --> D["artifacts check"]
    D --> E["Open the URL"]
```

## With herd

When herd runs, you don't need `artifacts serve`. herd serves the pages itself, on the same port as
the board: the board at `http://127.0.0.1:4848`, the pages at
`http://localhost:4848/a/<category>/<slug>/`. The board's Library lists them and opens each in a
sandboxed frame. `artifacts serve` is the fallback when herd isn't running; started while herd
holds the port, it exits 4.

The defaults already match herd (`localhost`, port 4848). If your config sets another port, set it
back to herd's web port:

```toml
[serve]
port = 4848
```

To make sure herd and the agents it starts use the same store, point `[paths].artifacts_config` in
herd's `profile.toml` at your artifacts config file.

In the Library you can comment on a page. herd keeps the comments in the state folder, never in
the page's folder, and sends them to the session that made the page. The comments belong to the
page, not its name: `new` gives each page an `id` in its `meta.json`, and its comments are in
`comments/<id>.jsonl`. A page made again under the name of one in the trash gets another id, so it
starts with no comments; the old ones come back if you restore the old page. A page whose
`meta.json` has no `id` keeps its comments by name, in `comments/<category>__<slug>.jsonl`.

## Install

`scripts/install.sh` in the herd repository installs `artifacts` next to `herd`, linked from
`~/.local/bin`. To build it on its own, use `crates/artifacts/build-release.sh`
(see [For contributors](#for-contributors)).

Every setting has a default, so it works on a fresh machine without a config file. To write the
example config and check your setup:

```sh
artifacts config init
artifacts doctor
```

## Publish a page

```sh
artifacts new reviews widget-review --title "Widget review" --description "Findings on the widget change"
# {"dir": "…/reviews/widget-review", "index": "…/index.html", "url": "http://localhost:4848/a/reviews/widget-review/", "version": 1}
# write index.html and any other files into "dir", then:
artifacts touch reviews/widget-review
```

For files that already exist elsewhere, `add` copies them in and records the update in one step:

```sh
artifacts add reviews widget-review ./report.html --title "Widget review"
```

Pages live in `<root>/<category>/<slug>/`, with a `meta.json` beside them. The categories are
`plans`, `incidents`, `reviews`, `designs`, `boards` and `misc` unless your config changes them.

| Command | What it does |
| --- | --- |
| `artifacts new CATEGORY SLUG --title T [--description D] [--force]` | Make the folder; print its paths and URL |
| `artifacts touch DIR [--title T] [--description D] [--link LABEL=URL] [--claude-url URL] [--if-match V]` | Record an update after writing files |
| `artifacts add CATEGORY SLUG SRC... --title T [--description D] [--force] [--if-match V]` | Copy files or folders in and record the update |
| `artifacts url DIR` | Print a page's URL |
| `artifacts ls [QUERY] [--category C] [--session ID]` | List artifacts, newest first |
| `artifacts check DIR [--view V] [--scheme S]` | Screenshot the page and report layout problems |
| `artifacts rm DIR [--reason TEXT]` | Move an artifact to the trash |
| `artifacts restore CATEGORY/SLUG` | Bring back the newest trashed copy |
| `artifacts serve [--port N]` | Serve the store on loopback |
| `artifacts doctor` | Check config, store, port and browser |
| `artifacts config path\|show\|check\|init` | The config file |
| `artifacts integration show instructions` | Print instructions for your agents |

`rm` moves the folder to `<root>/.trash`; nothing is deleted. `--force` on `new` and `add` takes
a category that isn't in the list (or set `store.other_categories`). `--claude-url URL` is the
same as `--link claude.ai=URL`.

Each page records which agent session made it. `artifacts` finds the session from
`ARTIFACTS_SESSION`, the harness's own session variable, or herd's `HERD_SESSION`, and you can
pass `--session ID` and `--harness NAME` yourself. If it can't find one, it publishes anyway.

To teach your agents to publish, paste the output of `artifacts integration show instructions`
into their instruction files.

## Versions

Every `new`, `touch` and `add` records a new version of the artifact and prints its number. The
number starts at 1 and goes up by one each time. `meta.json` holds it in `version`, and keeps who
made each of the last 50 versions in `versions`: the time, the command, and the harness and
session ids when they are known. An artifact whose `meta.json` has no `version` reads as
version 0 until its next change. `artifacts ls` shows the latest version and who made it.

Two sessions working on one artifact can use the number to keep from overwriting each other.
Pass the version you last saw back with `--if-match`:

```sh
artifacts touch reviews/widget-review --if-match 3
```

If another command recorded a version since, `touch` and `add` refuse with exit 7 (`stale`) and
say who made the newer one. The check and the write happen under the artifact's lock (in
`locks/` of the state folder), so of two commands that pass the same version, one records and the
other refuses. A refused `add` copies nothing. A refused `touch` records nothing, but
the files you wrote are already in the folder, so look at it again before you write more.
`--if-match` refuses an artifact that doesn't exist (exit 6). An artifact made again under a name
that was moved to the trash starts at version 1.

## Check a page

`artifacts check DIR` opens the page in a headless Chrome at desktop (1440 px) and phone (390 px)
widths, in light and dark, and saves screenshots. It reports sideways scrolling, elements that
stick out, fonts that didn't load and requests the page's sandbox blocked. It goes through the
running server (herd's or `artifacts serve`) and says so when none is running. Set the browser
with `[check].chrome` or `ARTIFACTS_CHROME` if it isn't in a usual place. `--view` takes one of
the `[check].views` (`desktop`, `phone`) and `--scheme` takes `light` or `dark`, to check just
that one.

## What a page can do

Pages are untrusted: an agent wrote them, maybe from text a stranger put in a pull request. So
every page runs sandboxed in its own opaque origin. It can run its own scripts and load files from
its own folder, but it can't read the board, another artifact, cookies or storage.

In practice a page can't:

- `fetch` its own files, or load ES modules or workers from files;
- use `localStorage`, `indexedDB` or cookies;
- load anything from other hosts except those in the `[pages]` lists. By default these are a few
  script CDNs (cdnjs, jsDelivr, unpkg, Tailwind, jQuery) and Google Fonts.

Put data inline in the page instead. `artifacts check` shows what was blocked.

## Configuration

The config file is `$ARTIFACTS_CONFIG`, else `$XDG_CONFIG_HOME/artifacts/config.toml`, else
`~/.config/artifacts/config.toml`. A value comes from a flag, then an `ARTIFACTS_*` variable
(`ROOT`, `STATE`, `PORT`, `CHROME`, `HARNESS`, `SESSION`), then the file, then the default. An
unknown key is an error. [`config.example.toml`](config.example.toml) lists every key with its
default.

The store's root defaults to `$XDG_DATA_HOME/artifacts`, else `~/.local/share/artifacts`. The state folder holds the log, locks,
thumbnails, check results and herd's comments. If `<root>/.git` exists, publishing commits the
artifact's folder, and the server commits other changes once they've been still for a while
(`[history]`). git is only run locally; nothing is pushed.

To react when something is published, follow `<state>/log.jsonl`: one line per `new`, `touch`,
`add`, `rm` and `restore`.

Every command takes `--json` and then prints one document:
`{"schema": 1, "ok": …, "command": …, "result": …, "warnings": […]}`, or an `"error"` with
`code`, `exit`, `message` and `hint`. Exit codes: 0 ok, 1 failed, 2 usage, 3 refused content,
4 port in use, 5 outside the root, 6 not found, 7 conflict, 8 config, 9 unverified.

## For contributors

```sh
crates/artifacts/build-release.sh    # target/release/artifacts, without your home folder in it
cargo test -p artifacts              # temporary folders and port 0 only
ARTIFACTS_TEST_CHROME=/path/to/chrome cargo test -p artifacts --test browser -- --ignored   # optional
```

Build releases with `build-release.sh`. A plain `cargo build --release` leaves paths under your
home folder in the binary (from panic locations in dependencies, which `strip` doesn't remove), and
`tests/safety.rs` fails while such a binary is in `target/release`.

Every test builds its own world in a temporary folder, sets `ARTIFACTS_SANDBOX` to it and binds
port 0. None reads a real store or binds 4848 or 4849. Tests also hold these rules, so keep them:

- Store files are opened by walking from the root with `openat` and `O_NOFOLLOW`; a symbolic link
  is refused wherever it points.
- No code deletes a folder tree. `rm` is one rename into the trash.
- There is one `bind`, to loopback, and `Host` must be `localhost:<port>` or `127.0.0.1:<port>`.
- There is no HTTP client, TLS or DNS resolver in the code.

herdd links this crate as a library to serve the same store and to ask which pages a session
made:

```rust
let cfg = artifacts::Config::load(&Default::default())?;
let store = artifacts::Store::open(&cfg)?;
let made: Vec<artifacts::Made> = store.made_by(&["s_01JF…"])?;   // { path, title, updated_at }
let all = store.list()?;                                         // newest first
```

### Dependencies

Five direct ones, and `tests/safety.rs` holds the list: `libc` (handle-relative file calls with
`O_NOFOLLOW`, which `std` doesn't offer), `serde`, `serde_json` (with `preserve_order`, so
`meta.json` keeps unknown keys and their order), `toml` and `png` (for cropping and tiling
screenshots). The HTTP parser, SHA-256, base64 and the argument parser are written here, each with
known-answer tests. There is no async runtime, HTTP crate, TLS or libgit2.
