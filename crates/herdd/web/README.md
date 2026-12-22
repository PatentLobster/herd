# The board

The board is herd's web app, the page `herd web open` opens at http://127.0.0.1:4848. It is a
React and TypeScript app. The source is in `v2/src/`, and Bun bundles it into `v2.js`, which is
checked in and embedded in the herd binary along with `v2.html`, `v2.css` and the fonts in
`fonts/`. To use the board, read [Use the board](../../../docs/guide/board.md); this page is for
changing it.

You can work on the board with nothing but Bun. The dev server in `dev/` serves the same files
against an in-memory stand-in for herdd, so you need no Rust, herd, herdr or profile.

```mermaid
flowchart LR
    S["v2/src, React and TypeScript"] -- "bun build.ts" --> J["v2.js, checked in"]
    J --> H["herdd, embedded in the binary"]
    J --> D["dev server, with the mock herdd"]
    H --> B["Your browser"]
    D --> B
```

## Run the dev server

Use the Bun version pinned in `v2/package.json` (`packageManager`), from a full clone of the
repository: the dev server reads herdd's headers from `crates/herdd/src/`, and some scenarios
read `profiles/example`.

```sh
cd crates/herdd/web/v2 && bun install --frozen-lockfile && cd -
bun crates/herdd/web/dev/server.ts
```

It prints a sign-in URL such as `http://127.0.0.1:4850/auth#code=…`. Open it to land on Home. Any
hex code works; the code `dead` shows the "link already used" page.

| Option | Default | What it does |
| --- | --- | --- |
| `--port N` | 4850 | The port. 4848 and 4849 are refused |
| `--scenario NAME` | `default` | The starting data (below) |
| `--host H` | 127.0.0.1 | Bind address; `0.0.0.0` in a container |
| `--tick-ms N` | 5000 | How often a session changes status on its own; 0 is off |
| `--act-ms N` | 900 | How long a running command takes |
| `--thumbs MODE` | `sample` | Library previews: `sample`, `making` or `failed` |
| `--quiet` | off | No log line per call |

| Scenario | What it shows |
| --- | --- |
| `default` | Three plans, a permission prompt, a plan dialog, a question, a restored and an unmanaged agent, profile changes waiting |
| `empty` | A fresh install: no sessions, herdr off, the first profile approval |
| `paused` | The default data while herd is paused, with a reason |
| `herdr-lost` | The default data while herdr can't be reached |
| `inbox` | Commands at every status and enough events to page through Activity |
| `busy` | About 40 sessions with long names, for layout work |
| `bare` | A new owner's profile: no lane, no `[merge]`, `[reviews]` or `[cleanup]`, GitHub off, no supervisor, nothing waiting |

The mock behaves like herdd: approvals move commands, replies wait until a pane rests, pause and
resume work, and every change goes out on the event stream. Files are read from disk on every
request, so a stylesheet edit shows on reload. A source edit needs a new bundle first.

A live view in the mock draws the session's last words as a terminal, and shows what you type
on a prompt line once you hold the session and press **Type here**.

### Dev controls

Dev controls are `POST` requests; `curl http://127.0.0.1:4850/dev` lists them.

| Path | Effect |
| --- | --- |
| `/dev/scenario/<name>` | Start over with another scenario |
| `/dev/herdr/lost`, `/dev/herdr/connected` | herdr goes away and comes back |
| `/dev/restart` | herdd restarts: open streams end, sign-ins are kept, the page reconnects |
| `/dev/signout` | Every sign-in ends, and a new sign-in URL is printed |
| `/dev/tick` | One status change on the Floor now |
| `/dev/status/<session>/<status>` | Set a session's status: `idle`, `working`, `done`, `blocked` |
| `/dev/term/<session>` | The request's body, as one frame of herdr's, to the session's open live views |
| `/dev/shell/<pause\|resume>` | A shell pauses herd, or asks to resume |
| `/dev/shell/clear/<item>` | A shell asks to clear an item's forced Lit; the request waits for you |
| `/dev/thumbs/<sample\|making\|failed>` | The Library's previews: the samples, made for a moment first, or none |
| `/dev/backpressure/<n\|off>` | `[backpressure] waiting = n`, or no table: the review backpressure banner |
| `/dev/budget/<over\|ok>` | Lane `docs` past its `[budget]`, or under it: the budget banner and Activity › Costs |
| `/dev/notices` | A review-cap and a thin-issue notice, each with its button |
| `/dev/profile/<file>` | An agent writes the request's body to a profile file; a loosening waits for you |

The dev server is looser than herdd in two ways: it accepts any `Host` header (as long as
`Origin` matches), and any hex sign-in code works. One log line is expected: the sample event log
starts at seq 1201, as a long-running herd's does, so the first events read logs
`rpc events.read -> gap (expected: the sample log is pruned; ...)`.

## Build the bundle

```sh
bun crates/herdd/web/v2/build.ts            # writes crates/herdd/web/v2.js
bun crates/herdd/web/v2/build.ts --check    # fails when v2.js is not a fresh build of v2/src
cd crates/herdd/web/v2 && node_modules/.bin/tsc --noEmit    # types
```

Commit `v2.js` together with the source it came from. A Rust test in `crates/herdd/src/web.rs`
rebuilds it and fails when they differ; it skips when your Bun isn't the pinned version or
`node_modules` is missing.

## Where things live

| Files in `v2/src/` | What |
| --- | --- |
| `main.tsx`, `frame.tsx` | The frame: top bar, hash routes, sign-in page, live dot, Running/Paused switch, banners |
| `home.tsx`, `setup.tsx`, `setup_caps.ts`, `whatsnew.ts` | Home, Get started and What's new |
| `floor.tsx`, `map.tsx`, `panel.tsx`, `timeline.tsx`, `shared.tsx` | The Floor, its Map, the session panel, the six-hour strips |
| `layout.ts`, `words.ts` | The Map's layout maths, and what the Floor says about a pane |
| `live.tsx`, `term.ts` | The live view, and its own small terminal emulator |
| `plans.tsx`, `edit.tsx`, `prs.tsx`, `library.tsx`, `start.tsx`, `work.ts` | Plans and item edits, PRs, Library, Start a session, and what they share |
| `activity.tsx`, `review.tsx`, `command.tsx`, `attention.ts`, `attn.ts`, `bits.tsx` | Activity, the profile changes review, command detail, and what they share |
| `settings.tsx`, `tidy.tsx`, `lanes.ts`, `away.ts`, `policy.ts` | Settings, lanes, the away window, herd's policy |
| `profile_ui.tsx`, `profile_store.ts`, `profile_edit.ts` | Editing the profile from Settings |
| `cmdk.tsx`, `shell.ts` | The command bar, and the frame's pure helpers |
| `api.ts` | The only client of herdd: sign-in, `POST /api/rpc`, the event stream |
| `store.ts` | The state above the screens |
| `types.ts` | The shapes of herdd's answers, from [wire.md](../../../docs/reference/wire.md) |

The `*.test.ts` files beside them test the plain functions. `dev/` holds the dev server
(`server.ts`), the mock (`mock.ts`) and its sample data, the Library's sample store and
thumbnails, the recordings, the browser checks and the Chrome launcher they share (`chrome.ts`).
`e2e/` holds the end-to-end run and the connection tests. herdd serves neither folder.

## Rules every change follows

The dev server sends herdd's own Content-Security-Policy, with Trusted Types on, so a page that
works here works under herd. Tests in `crates/herdd/src/web.rs` also scan the source.

- Text from agents or GitHub is always rendered as text by React. Never use
  `dangerouslySetInnerHTML`, `innerHTML`, `outerHTML`, `insertAdjacentHTML`, `document.write`,
  `eval`, `new Function`, `srcDoc`, or `setTimeout` and `setInterval` with a string.
- No inline scripts and no `<style>`. Styles go in `v2.css`; values computed at run time go
  through React's `style` prop.
- Nothing from other hosts. The one outside address is an agent's page on the content host
  (`http://localhost:<port>/a/...`), shown only in a sandboxed frame.
- No `localStorage`, `indexedDB` or cookies. Only `api.ts` uses `sessionStorage`, for the tab's
  write token.
- The board depends on `react` and `react-dom` only. Never import a development package from
  `v2/src`, or it gets bundled. The live view's terminal is the board's own (`term.ts`): a
  terminal library would add `<style>` elements, which the CSP refuses.
- A new file that must be served goes into `ASSETS` in `crates/herdd/src/web.rs` too.

## Tests

```sh
bun test crates/herdd/web/                      # unit tests, connection tests, drift test
bun crates/herdd/web/dev/v2-check.ts            # headers, sign-in, the Floor, replies, live view, preferences
bun crates/herdd/web/dev/v2-check-work.ts       # Plans, PRs, Library, Start a session
bun crates/herdd/web/dev/v2-check-attention.ts  # Home, Activity, profile changes, command detail
bun crates/herdd/web/dev/v2-check-shell.ts      # Settings, away window, command bar, frame
bun crates/herdd/web/dev/v2-check-setup.ts      # Get started and What's new, from the bare scenario
```

The five browser checks drive the board in headless Chrome at desktop and phone widths, light and
dark, and fail on a CSP violation, a page error or sideways scrolling. Each takes an optional
folder for its screenshots (by default one under `target/`), and `HERD_DEV_PORT` sets the first
port it tries. Set `CHROME` if Chrome isn't in a usual place; `CHROME_FLAGS` adds flags.

The drift test (`dev/contract.test.ts`) compares the mock's answers with recordings of real herdd
answers in `dev/recorded/`, key by key. A field only one side has passes only where
[wire.md](../../../docs/reference/wire.md) marks it optional.

## When herdd's API changes

Refresh the recordings, then change the mock until the drift test passes. This needs Rust:

```sh
bun --no-env-file crates/herdd/web/dev/record.ts            # optional: label prefixes
bun test crates/herdd/web/dev/
```

`record.ts` starts the debug herd on a fake herdr with a home under `target/`, runs a fixed set of
calls and writes the answers to `dev/recorded/`, with tokens and local paths scrubbed. With label
prefixes (`record.ts ack.file ack.approve_edited`) every call still runs, but only the matching
recordings are written. A new call the board makes needs a line in `record.ts` and one in the
drift test's table.

## Before a change ships

The mock follows herdd's shapes but doesn't decide or type the way herdd does. Run the real
end-to-end check:

```sh
cargo build -p herd -p artifacts -p herd-testkit --bins --examples
bun --no-env-file crates/herdd/web/e2e/run.ts            # optional: a folder for screenshots
```

```mermaid
sequenceDiagram
    participant R as e2e/run.ts
    participant H as debug herdd
    participant F as story-herdr
    participant G as GitHub twin
    participant C as headless Chrome
    R->>F: start the fake herdr
    R->>G: start the GitHub twin
    R->>H: start herdd on a fresh home
    R->>C: sign in, approve, start sessions, restart herdd
    H->>F: list, read and type
    H->>G: read pull requests through gh
```

It drives the board through sign-in, approvals, starting sessions, the Library, the event stream,
a restart and a second tab. It never touches a real herdr, `~/.herd`, the network or ports 4848
and 4849, and it cleans up unless `KEEP=1` is set.
