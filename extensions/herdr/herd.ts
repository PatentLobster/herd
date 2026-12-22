// herd's herdr plugin (docs/guide/board.md, "herd in herdr").
//
// herdr runs it through herd.sh, which herdr-plugin.toml names. It reads herd with the `herd`
// command only, never herd's files, and drives herdr with the binary herdr names in
// HERDR_BIN_PATH. The mode is the first argument:
//
// - `pane`: the sidebar, a terminal pane. It lists what waits for you in herd's attention
//   order, the order of the board's Inbox (inboxOf in the board's attention.ts, used as it
//   is), read with `herd board --json` every few seconds. The top row is the next thing that
//   needs you. Its keys go to a row, open the board on it, or take its session over.
// - `sidebar`: opens the sidebar beside the focused pane, or closes it if the workspace has
//   one.
// - `next`: brings the agent of the top row to the front, and says what it waits for.
// - `approve`: opens the board, whose Inbox starts with the top approval. Only the owner on
//   the web may approve (wire.md section 5) and no `herd` command can, so the plugin never
//   approves anything itself.
// - `take-over`: takes over the session in the focused pane, as `herd take-over` from your
//   shell does.
// - `list`: prints the rows, one a line, or as JSON with `--json`.
//
// Every `herd` command runs without HERDR_PANE_ID, HERD_SESSION and HERD_RULE_RUN, the
// variables herdd reads to take a caller for a session or a rule (wire.md section 5). herdr
// gives an action the focused pane's id, and a command that carried it would come from the
// agent in that pane rather than from you: herdd refuses a take over from an agent.

import { spawn } from "node:child_process";

import { type InboxKind, type InboxRow, inboxOf, KIND_TAG } from "../../crates/herdd/web/v2/src/attention";
import type { Board, Card } from "../../crates/herdd/web/v2/src/types";

/** How often the sidebar reads the board. */
export const REFRESH_MS = 3_000;
const HERD_TIMEOUT_MS = 10_000;
const HERDR_TIMEOUT_MS = 5_000;
/** The sidebar's title in herdr-plugin.toml, which herdr gives the pane as its label. */
export const PANE_TITLE = "herd sidebar";
/** The reason herd records for a take over from here. */
export const TAKE_OVER_REASON = "taken over in herdr";
/** The variables herdd reads to take a caller for a herd session or a rule. */
export const CALLER_VARS = ["HERDR_PANE_ID", "HERD_SESSION", "HERD_RULE_RUN"] as const;

/** What one command gave: its exit code (null when it could not run or was killed) and output. */
export interface RunResult {
  code: number | null;
  stdout: string;
  stderr: string;
}

/** Everything the plugin takes from its surroundings, so tests can replace it. */
export interface Deps {
  env: Record<string, string | undefined>;
  /** Runs `argv[0]` with the rest of `argv` in `env`; kills it after `timeoutMs`. */
  run(argv: string[], env: Record<string, string | undefined>, timeoutMs: number): Promise<RunResult>;
  /** Calls `fn` every `ms` until the returned function is called. */
  every(ms: number, fn: () => void): () => void;
  out(line: string): void;
  err(line: string): void;
}

// ------------------------------------------------------------------ talking to herd and herdr

/** `env` without the variables that would make herdd take the caller for a session or a rule. */
export function callerFree(env: Record<string, string | undefined>): Record<string, string | undefined> {
  const out = { ...env };
  for (const v of CALLER_VARS) delete out[v];
  return out;
}

/** Runs `herd` with `args`, as your shell would. */
export function herd(d: Deps, args: string[]): Promise<RunResult> {
  return d.run(["herd", ...args], callerFree(d.env), HERD_TIMEOUT_MS);
}

/** Runs the herdr binary herdr named. Outside herdr there is none, and nothing runs. */
export function herdr(d: Deps, args: string[]): Promise<RunResult> {
  const bin = d.env.HERDR_BIN_PATH;
  if (!bin) return Promise.resolve({ code: null, stdout: "", stderr: "HERDR_BIN_PATH is not set: run it from herdr" });
  return d.run([bin, ...args], d.env, HERDR_TIMEOUT_MS);
}

/** One line of text from herd or an agent, safe to print in a terminal: its first line with
 * control characters (escape sequences included) and direction marks made spaces. */
export function oneLine(s: string | null | undefined): string {
  const first = (s || "").split(/\r?\n/).find((l) => l.trim()) || "";
  return first
    .replace(/[\u0000-\u001f\u007f-\u009f\u200b-\u200f\u202a-\u202e\u2066-\u2069]/g, " ")
    .replace(/\s+/g, " ")
    .trim();
}

/** Why a command failed: herd's `{"error"}` message, else its first line on stderr. */
export function failure(r: RunResult): string {
  try {
    const e = JSON.parse(r.stdout)?.error;
    if (e && typeof e.message === "string") return oneLine(e.message);
  } catch {}
  const line = oneLine(r.stderr.replace(/^herd: /, ""));
  if (line) return line;
  return r.code === null ? "it did not answer in time" : `it exited ${r.code}`;
}

// ------------------------------------------------------------------ herd's attention order

/** One thing that waits for you. */
export interface Row {
  key: string;
  kind: InboxKind;
  /** Approval, Left for you, Suggestion or Replied, as the board's Inbox says. */
  tag: string;
  /** Who it is about: the agent's name, else the item, else herd. */
  who: string;
  /** herd's session id, or null. */
  session: string | null;
  /** The session's herdr agent name (herd names the agents it starts), or null. */
  agent: string | null;
  /** What waits, on one line. */
  text: string;
  card: Card | null;
}

/** What a row waits for, in one line: a card's title, or for a question the question itself. */
function say(x: InboxRow): string {
  const card = x.row.card || null;
  if (x.kind === "reply") return "finished its turn";
  if (card && card.kind === "question") return oneLine(card.ask) || oneLine(card.title);
  if (card) return oneLine(card.title);
  const text = oneLine(x.row.text);
  if (text) return text;
  if (x.why === "blocked") return "waits on a prompt in its pane";
  const kind = x.row.commands[0]?.kind;
  return kind ? `${kind} waits for you` : x.why;
}

/** herd's attention order: the rows of the board's Inbox, in its order (approvals, what herd
 * left for you with the blocked first, suggestions, replies). The board's own Inbox may hide
 * rows of repositories its Settings hide; this list hides none. */
export function attention(board: Board): Row[] {
  const names = new Map<string, string>();
  for (const rows of Object.values(board.sections || {})) {
    for (const r of rows || []) if (r.session && r.session.id && r.session.name) names.set(r.session.id, r.session.name);
  }
  return inboxOf(board, undefined, undefined, () => true, new Set()).rows.map((x) => {
    const agent = (x.sid && (x.row.session?.name || names.get(x.sid))) || null;
    return {
      key: x.key,
      kind: x.kind,
      tag: KIND_TAG[x.kind],
      who: agent || x.item || "herd",
      session: x.sid,
      agent,
      text: say(x),
      card: x.row.card || null,
    };
  });
}

/** The board as `herd board --json` gives it, or why it could not be read. */
export async function readBoard(d: Deps): Promise<{ board: Board } | { error: string }> {
  const r = await herd(d, ["board", "--json"]);
  if (r.code !== 0) return { error: failure(r) };
  try {
    return { board: JSON.parse(r.stdout) as Board };
  } catch {
    return { error: "herd board --json printed something that is not JSON" };
  }
}

// ------------------------------------------------------------------ what the plugin does

/** How an action ended: whether it did what was asked, and what to tell you. */
export interface Outcome {
  ok: boolean;
  say: string;
}

/** Brings the row's agent to the front in herdr. A row with no agent is on the board only. */
export async function goTo(d: Deps, row: Row | undefined): Promise<Outcome> {
  if (!row) return { ok: true, say: "Nothing waits for you." };
  if (!row.agent) return { ok: true, say: `${row.tag}: ${row.text}. It has no pane: see it on the board.` };
  const r = await herdr(d, ["agent", "focus", row.agent]);
  if (r.code !== 0) return { ok: false, say: `Could not bring ${row.agent} to the front: ${failure(r)}` };
  return { ok: true, say: `${row.agent}: ${row.text}` };
}

/** Opens the board for the row, if it is an approval. Only the board approves: `herd web open`
 * signs you in and lands on Home, whose Inbox lists the same rows in the same order. */
export async function approve(d: Deps, row: Row | undefined): Promise<Outcome> {
  if (!row) return { ok: true, say: "Nothing waits for your approval." };
  if (row.kind !== "approve") {
    const where = row.agent ? `answer it in ${row.agent}'s pane` : "see it on the board";
    return { ok: false, say: `${row.who} waits for no approval: ${where}.` };
  }
  const r = await herd(d, ["web", "open"]);
  if (r.code !== 0) return { ok: false, say: `Could not open the board: ${failure(r)}` };
  return { ok: true, say: `On the board, at the top of the Inbox: ${row.text}` };
}

/** Takes over `target` (a session id, agent name or pane), as `herd take-over` does. */
export async function takeOver(d: Deps, target: string, who: string): Promise<Outcome> {
  const r = await herd(d, ["--json", "take-over", target, "--reason", TAKE_OVER_REASON]);
  if (r.code !== 0) return { ok: false, say: `Could not take over ${who}: ${failure(r)}` };
  let already = false;
  try {
    already = JSON.parse(r.stdout)?.command?.result?.already === true;
  } catch {}
  if (already) return { ok: true, say: `You hold ${who} already.` };
  return { ok: true, say: `You hold ${who}: herd types nothing into it until you hand it back on the board.` };
}

/** The ids of the panes labelled `title` in a `herdr pane list` answer. */
export function panesTitled(stdout: string, title: string): string[] {
  try {
    const v = JSON.parse(stdout);
    const panes: Array<{ pane_id?: string; label?: string }> = v?.result?.panes || v?.panes || [];
    return panes.filter((p) => p.label === title && typeof p.pane_id === "string").map((p) => p.pane_id!);
  } catch {
    return [];
  }
}

/** Opens the sidebar beside the focused pane, or closes the workspace's sidebar. */
export async function toggleSidebar(d: Deps): Promise<Outcome> {
  const ws = d.env.HERDR_WORKSPACE_ID;
  if (!ws) return { ok: false, say: "No workspace: run it from herdr." };
  const list = await herdr(d, ["pane", "list", "--workspace", ws]);
  if (list.code !== 0) return { ok: false, say: `Could not list the panes: ${failure(list)}` };
  const open = panesTitled(list.stdout, PANE_TITLE);
  if (open.length) {
    for (const p of open) {
      // Only a pane this plugin opened can be closed this way.
      const r = await herdr(d, ["plugin", "pane", "close", p]);
      if (r.code !== 0) return { ok: false, say: `Could not close the sidebar ${p}: ${failure(r)}` };
    }
    return { ok: true, say: "Closed the sidebar." };
  }
  const pane = d.env.HERDR_PANE_ID;
  if (!pane) return { ok: false, say: "No focused pane to open the sidebar beside." };
  const r = await herdr(d, [
    "plugin", "pane", "open", "--plugin", d.env.HERDR_PLUGIN_ID || "herd", "--entrypoint", "sidebar",
    "--placement", "split", "--target-pane", pane, "--direction", "right", "--focus",
  ]);
  if (r.code !== 0) return { ok: false, say: `Could not open the sidebar: ${failure(r)}` };
  return { ok: true, say: "Opened the sidebar." };
}

/** Shows `text` as a herdr notification. Best effort: an action has no other way to tell you. */
async function notify(d: Deps, text: string): Promise<void> {
  await herdr(d, ["notification", "show", "herd", "--body", text]);
}

/** Runs one action mode, tells you how it went, and answers its exit code. */
async function action(d: Deps, mode: string): Promise<number> {
  let o: Outcome;
  if (mode === "sidebar") o = await toggleSidebar(d);
  else if (mode === "take-over") {
    const pane = d.env.HERDR_PANE_ID;
    o = pane ? await takeOver(d, pane, "this session") : { ok: false, say: "No focused pane: run it from herdr." };
  } else {
    const b = await readBoard(d);
    if ("error" in b) o = { ok: false, say: `herd: ${b.error}` };
    else {
      const rows = attention(b.board);
      o = mode === "next" ? await goTo(d, rows[0]) : await approve(d, rows.find((r) => r.kind === "approve"));
    }
  }
  if (o.ok) d.out(o.say);
  else d.err(o.say);
  await notify(d, o.say);
  return o.ok ? 0 : 1;
}

// ------------------------------------------------------------------ the sidebar

export interface PaneState {
  rows: Row[];
  /** The selected row's key; null selects the top row. */
  sel: string | null;
  /** The key of the row whose take over waits for `y`. */
  confirm: string | null;
  /** What came of the last key, or null. */
  note: string | null;
  /** Why the last read of the board failed, or null. */
  error: string | null;
  loaded: boolean;
  paused: boolean;
  herdr: string;
}

export const emptyPane = (): PaneState => ({
  rows: [], sel: null, confirm: null, note: null, error: null, loaded: false, paused: false, herdr: "connected",
});

/** The state after a read of the board. The selection stays on its row while the row is there;
 * after a failed read the last rows stay, under the error. */
export function withBoard(s: PaneState, read: { board: Board } | { error: string }): PaneState {
  if ("error" in read) return { ...s, error: read.error };
  const rows = attention(read.board);
  const keep = (k: string | null) => (k && rows.some((r) => r.key === k) ? k : null);
  // A take over that waits for `y` ends with its row, and its question with it.
  const note = s.confirm && !keep(s.confirm) ? null : s.note;
  return {
    ...s, rows, sel: keep(s.sel), confirm: keep(s.confirm), note, error: null, loaded: true,
    paused: !!read.board.paused, herdr: read.board.herdr || "connected",
  };
}

/** The selected row: the one `sel` names, else the top one. */
export function selected(s: PaneState): Row | undefined {
  return s.rows.find((r) => r.key === s.sel) || s.rows[0];
}

/** What a key asks for, done outside the state. */
export type Act = { do: "go" | "approve" | "take-over"; row: Row } | { do: "read" | "quit" };

const UP = ["k", "\x1b[A", "\x1bOA"];
const DOWN = ["j", "\x1b[B", "\x1bOB"];
const QUIT = ["q", "\x03", "\x04"];

/** The state after a key, and what it asks for. */
export function press(s: PaneState, key: string): { s: PaneState; act: Act | null } {
  const row = selected(s);
  if (s.confirm) {
    const r = s.rows.find((x) => x.key === s.confirm);
    if ((key === "y" || key === "Y") && r) return { s: { ...s, confirm: null, note: `Taking over ${r.who}…` }, act: { do: "take-over", row: r } };
    return { s: { ...s, confirm: null, note: "Not taken over." }, act: null };
  }
  if (QUIT.includes(key)) return { s, act: { do: "quit" } };
  if (UP.includes(key) || DOWN.includes(key)) {
    if (!s.rows.length) return { s, act: null };
    const i = Math.max(0, s.rows.findIndex((r) => r.key === row?.key));
    const j = Math.min(s.rows.length - 1, Math.max(0, i + (DOWN.includes(key) ? 1 : -1)));
    return { s: { ...s, sel: s.rows[j]!.key, note: null }, act: null };
  }
  if (key === "r") return { s: { ...s, note: null }, act: { do: "read" } };
  if (!row) return { s, act: null };
  if (key === "\r" || key === "\n") return { s, act: { do: "go", row } };
  if (key === "a") return { s, act: { do: "approve", row } };
  if (key === "t") {
    if (!row.session) return { s: { ...s, note: `${row.who} has no session to take over.` }, act: null };
    return { s: { ...s, confirm: row.key, note: `Take over ${row.who}? Press y to confirm.` }, act: null };
  }
  return { s, act: null };
}

/** Cuts `s` to `n` characters, with an ellipsis when it is longer. */
export function fit(s: string, n: number): string {
  const c = Array.from(s);
  if (n <= 0) return "";
  return c.length > n ? c.slice(0, n - 1).join("") + "…" : s;
}

/** `s` in lines of at most `n` characters, broken between words, at most `max` lines. */
export function wrap(s: string, n: number, max: number): string[] {
  const lines: string[] = [];
  let line = "";
  for (const word of s.split(" ")) {
    const next = line ? `${line} ${word}` : word;
    if (Array.from(next).length <= n || !line) line = next;
    else {
      lines.push(line);
      line = word;
    }
  }
  if (line) lines.push(line);
  const out = lines.slice(0, max).map((l) => fit(l, n));
  if (lines.length > max) out[max - 1] = fit(`${lines[max - 1]} ${lines[max]}`, n);
  return out;
}

const BOLD = "\x1b[1m";
const DIM = "\x1b[2m";
const INVERSE = "\x1b[7m";
const RESET = "\x1b[0m";

/** The sidebar's screen as lines, at most `rows` of them, none wider than `cols`. */
export function render(s: PaneState, cols: number, rows: number): string[] {
  const w = Math.max(10, cols);
  const plain = (t: string) => fit(t, w);
  const bar = (t: string) => INVERSE + fit(t, w).padEnd(w) + RESET;
  const n = s.rows.length;
  let head = !s.loaded ? "herd" : n ? `herd · ${n} wait${n === 1 ? "s" : ""} for you` : "herd · nothing waits for you";
  if (s.paused) head += " · paused";
  if (s.loaded && s.herdr !== "connected") head += ` · herdr ${s.herdr}`;
  const top = [BOLD + plain(head) + RESET, DIM + "─".repeat(w) + RESET];
  const foot = [
    DIM + "─".repeat(w) + RESET,
    DIM + plain("↵ go  a approve  t take over") + RESET,
    DIM + plain("j k move  r read  q close") + RESET,
  ];
  const note = s.error ? `herd: ${s.error}` : s.note;
  if (note) foot.push(...wrap(note, w, 3));
  const room = Math.max(0, rows - top.length - foot.length);
  const body: string[] = [];
  if (!s.loaded && !s.error) body.push(DIM + plain("Reading herd…") + RESET);
  const sel = selected(s);
  for (let i = 0; i < n; i++) {
    const r = s.rows[i]!;
    const left = n - i;
    if (body.length + 2 > room) {
      if (body.length < room) body.push(DIM + plain(`+${left} more`) + RESET);
      break;
    }
    const a = `${i === 0 ? "▶" : " "} ${i + 1} ${r.tag} · ${r.who}`;
    const b = `    ${r.text}`;
    if (r === sel) body.push(bar(a), bar(b));
    else body.push(plain(a), DIM + plain(b) + RESET);
  }
  return [...top, ...body.slice(0, room), ...foot].slice(0, Math.max(1, rows));
}

/** Runs what a key asked for, and answers what to tell you. */
export async function perform(d: Deps, act: Act): Promise<string> {
  if (act.do === "go") return (await goTo(d, act.row)).say;
  if (act.do === "approve") return (await approve(d, act.row)).say;
  if (act.do === "take-over") return (await takeOver(d, act.row.session || act.row.who, act.row.who)).say;
  return "";
}

/** The terminal the sidebar draws on and reads keys from. */
export interface Term {
  size(): { cols: number; rows: number };
  write(s: string): void;
  /** Calls `fn` with each key, as the bytes the terminal sent. */
  onKey(fn: (key: string) => void): void;
  onResize(fn: () => void): void;
  /** Calls `fn` when the pane is going away (its input ended, or a signal). */
  onEnd(fn: () => void): void;
  /** Raw keys, the alternate screen, the cursor hidden. */
  start(): void;
  /** Undoes `start`. */
  restore(): void;
}

/** Runs the sidebar until `q` or the pane goes away. */
export function runPane(d: Deps, t: Term, everyMs = REFRESH_MS): Promise<number> {
  let s = emptyPane();
  const draw = () => {
    const { cols, rows } = t.size();
    t.write("\x1b[H\x1b[2J" + render(s, cols, rows).join("\r\n"));
  };
  let reading = false;
  let again = false;
  const read = async (): Promise<void> => {
    if (reading) {
      again = true;
      return;
    }
    reading = true;
    s = withBoard(s, await readBoard(d));
    reading = false;
    draw();
    if (again) {
      again = false;
      await read();
    }
  };
  return new Promise((resolve) => {
    let over = false;
    let stop = () => {};
    const finish = () => {
      if (over) return;
      over = true;
      stop();
      t.restore();
      resolve(0);
    };
    t.start();
    t.onResize(draw);
    t.onEnd(finish);
    t.onKey((key) => {
      if (over) return;
      const next = press(s, key);
      s = next.s;
      draw();
      const act = next.act;
      if (!act) return;
      if (act.do === "quit") return finish();
      if (act.do === "read") return void read();
      void perform(d, act).then((note) => {
        s = { ...s, note };
        return read();
      });
    });
    stop = d.every(everyMs, () => void read());
    void read();
  });
}

// ------------------------------------------------------------------ the real surroundings

export function realDeps(): Deps {
  return {
    env: process.env,
    run(argv, env, timeoutMs) {
      return new Promise((resolve) => {
        let out = "";
        let err = "";
        let done = false;
        let child: ReturnType<typeof spawn>;
        const finish = (code: number | null) => {
          if (done) return;
          done = true;
          clearTimeout(timer);
          resolve({ code, stdout: out, stderr: err });
        };
        const timer = setTimeout(() => {
          try {
            child.kill("SIGKILL");
          } catch {}
          finish(null);
        }, timeoutMs);
        try {
          child = spawn(argv[0]!, argv.slice(1), { stdio: ["ignore", "pipe", "pipe"], env: env as Record<string, string> });
        } catch (e) {
          err = String(e);
          return finish(null);
        }
        child.stdout?.on("data", (b: Buffer) => {
          if (out.length < 1 << 22) out += b.toString("utf8");
        });
        child.stderr?.on("data", (b: Buffer) => {
          if (err.length < 1 << 16) err += b.toString("utf8");
        });
        child.on("error", (e) => {
          err += String(e);
          finish(null);
        });
        child.on("close", (code: number | null) => finish(code));
      });
    },
    every(ms, fn) {
      const t = setInterval(fn, ms);
      return () => clearInterval(t);
    },
    out: (line) => process.stdout.write(line + "\n"),
    err: (line) => process.stderr.write(line + "\n"),
  };
}

function realTerm(): Term {
  const ends: Array<() => void> = [];
  const end = () => ends.forEach((f) => f());
  return {
    size: () => ({ cols: process.stdout.columns || 40, rows: process.stdout.rows || 24 }),
    write: (s) => void process.stdout.write(s),
    onKey: (fn) => void process.stdin.on("data", (b: Buffer) => fn(b.toString("utf8"))),
    onResize: (fn) => void process.stdout.on("resize", fn),
    onEnd: (fn) => void ends.push(fn),
    start() {
      if (process.stdin.isTTY) process.stdin.setRawMode(true);
      process.stdin.resume();
      process.stdin.on("end", end);
      for (const sig of ["SIGTERM", "SIGHUP", "SIGINT"] as const) process.on(sig, end);
      process.stdout.write("\x1b[?1049h\x1b[?25l");
    },
    restore() {
      process.stdout.write("\x1b[?25h\x1b[?1049l");
      if (process.stdin.isTTY) process.stdin.setRawMode(false);
      process.stdin.pause();
    },
  };
}

/** Runs one mode; answers the exit code. */
export async function main(args: string[], d: Deps, term: () => Term = realTerm): Promise<number> {
  const mode = args[0] || "";
  if (mode === "pane") return runPane(d, term());
  if (mode === "list") {
    const b = await readBoard(d);
    if ("error" in b) {
      d.err(`herd: ${b.error}`);
      return 1;
    }
    const rows = attention(b.board);
    if (args.includes("--json")) d.out(JSON.stringify(rows));
    else rows.forEach((r, i) => d.out(`${i + 1}. ${r.tag} · ${r.who} · ${r.text}`));
    return 0;
  }
  if (["sidebar", "next", "approve", "take-over"].includes(mode)) return action(d, mode);
  d.err(`herd: unknown mode '${mode}' (pane, sidebar, next, approve, take-over, list)`);
  return 2;
}

if (import.meta.main) process.exit(await main(process.argv.slice(2), realDeps()));
