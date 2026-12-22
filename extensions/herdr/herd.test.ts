// Tests of herd's herdr plugin with a fake herd and a fake herdr (run: bun test extensions/herdr).
// Nothing here starts a process: every command goes to the fake `run`.

import { describe, expect, test } from "bun:test";

import { inboxOf } from "../../crates/herdd/web/v2/src/attention";
import {
  approve,
  attention,
  CALLER_VARS,
  callerFree,
  type Deps,
  emptyPane,
  fit,
  goTo,
  main,
  oneLine,
  PANE_TITLE,
  type PaneState,
  press,
  render,
  type Row,
  type RunResult,
  runPane,
  TAKE_OVER_REASON,
  takeOver,
  type Term,
  toggleSidebar,
  withBoard,
  wrap,
} from "./herd";

const HERDR = "/opt/herdr/bin/herdr";

/** A board as `herd board --json` prints it: every kind of row the Inbox knows. */
function board(over: Record<string, unknown> = {}): any {
  return {
    cursor: "b4e10c55:40", profile: "example", paused: false, away_until: null, herdr: "connected",
    forge: "ok", web_session: true, unseen: 1, orphans: [], plans: [],
    sections: {
      needs_you: [
        {
          key: "session:s_w", why: "blocked", text: "Allow Bash(git push)?",
          session: { id: "s_w", name: "demo-3b", role: "worker", status: "blocked", item: "demo/3b" },
          item: { id: "demo/3b" }, commands: [],
        },
        {
          key: "command:c_nudge", why: "suggestion", text: "CI failed on example-org/app#12",
          session: { id: "s_ci" }, item: { id: "demo/2a" },
          commands: [{ id: "c_nudge", kind: "nudge.ci", level: "suggest" }],
        },
        {
          key: "command:c_start", why: "suggestion", text: "level click: waiting for the owner",
          session: null, item: { id: "demo/4" }, commands: [{ id: "c_start", kind: "session.start", level: "click" }],
          card: {
            key: "command:c_start", kind: "approval", title: "Approve session.start for demo/4?",
            ask: "level click: waiting for the owner", options: ["approve", "deny"], link: "/#cmd/c_start",
            expires_at: null, command: "c_start", session: null, item: "demo/4",
          },
        },
        {
          key: "event:6cbb.b4e10c55.31", why: "unknown", text: "command c_old ended unknown",
          session: null, item: null, commands: [],
        },
        {
          key: "session:s_q", why: "blocked", text: "which database?",
          session: { id: "s_q", name: "demo-5", role: "worker", status: "blocked", item: "demo/5" },
          item: { id: "demo/5" }, commands: [],
          card: {
            key: "ask:i_9", kind: "question", title: "demo-5 asks you a question about demo/5",
            ask: "which \x1b[31mdatabase\x1b[0m?\nPostgres or SQLite", options: ["reply", "later"], link: "/#home",
            expires_at: null, command: null, session: "s_q", item: "demo/5",
          },
        },
      ],
      notices: [{ key: "event:6cbb.b4e10c55.39", why: "notice", text: "herd resumed", session: null, item: null, commands: [] }],
      finished: [
        { key: "session:s_p", why: null, text: null, session: { id: "s_p", name: "demo-planner", role: "planner", status: "done" }, item: null, commands: [] },
      ],
      working: [
        { key: "session:s_ci", why: null, text: null, session: { id: "s_ci", name: "demo-2a", role: "worker", status: "working", item: "demo/2a" }, item: { id: "demo/2a" }, commands: [] },
      ],
      safe_to_close: [], stale: [], idle: [],
    },
    ...over,
  };
}

/** The order herd's attention order must have for `board()`. */
const ORDER = ["command:c_start", "session:s_w", "session:s_q", "event:6cbb.b4e10c55.31", "command:c_nudge", "session:s_p"];

interface Call {
  argv: string[];
  env: Record<string, string | undefined>;
}

/** A fake herd and herdr: `answer` gives each command's result (exit 0 and `{}` by default). */
function fake(env: Record<string, string | undefined> = {}, answer: (argv: string[]) => Partial<RunResult> | undefined = () => undefined) {
  const calls: Call[] = [];
  const out: string[] = [];
  const err: string[] = [];
  const ticks: Array<() => void> = [];
  const d: Deps = {
    env: { HERDR_BIN_PATH: HERDR, ...env },
    run(argv, e) {
      calls.push({ argv, env: e });
      return Promise.resolve({ code: 0, stdout: "{}", stderr: "", ...answer(argv) });
    },
    every(_ms, fn) {
      ticks.push(fn);
      return () => ticks.splice(ticks.indexOf(fn), 1);
    },
    out: (l) => out.push(l),
    err: (l) => err.push(l),
  };
  const herdCalls = () => calls.filter((c) => c.argv[0] === "herd").map((c) => c.argv.slice(1));
  const herdrCalls = () => calls.filter((c) => c.argv[0] === HERDR).map((c) => c.argv.slice(1));
  return { d, calls, out, err, ticks, herdCalls, herdrCalls };
}

/** Answers `herd board --json` with `b`. */
const boardIs = (b: unknown) => (argv: string[]) => (argv[0] === "herd" && argv[1] === "board" ? { stdout: JSON.stringify(b) } : undefined);

const row = (over: Partial<Row> = {}): Row => ({
  key: "session:s_w", kind: "left", tag: "Left for you", who: "demo-3b", session: "s_w", agent: "demo-3b",
  text: "Allow Bash(git push)?", card: null, ...over,
});

describe("herd's attention order", () => {
  test("is the board's Inbox order: approvals, what herd left (blocked first), suggestions, replies", () => {
    const rows = attention(board());
    expect(rows.map((r) => r.key)).toEqual(ORDER);
    // The very order the board's Home shows.
    expect(inboxOf(board(), undefined, undefined, () => true, new Set()).rows.map((r) => r.key)).toEqual(ORDER);
    expect(rows.map((r) => r.tag)).toEqual(["Approval", "Left for you", "Left for you", "Left for you", "Suggestion", "Replied"]);
  });

  test("names each row's agent, also from the row of its session elsewhere on the board", () => {
    const rows = attention(board());
    const by = (k: string) => rows.find((r) => r.key === k)!;
    expect(by("command:c_start")).toMatchObject({ who: "demo/4", session: null, agent: null });
    expect(by("session:s_w")).toMatchObject({ who: "demo-3b", session: "s_w", agent: "demo-3b" });
    // A nudge's row has only the session's id; its name comes from the Working row.
    expect(by("command:c_nudge")).toMatchObject({ who: "demo-2a", session: "s_ci", agent: "demo-2a" });
    expect(by("event:6cbb.b4e10c55.31")).toMatchObject({ who: "herd", session: null, agent: null });
  });

  test("says what waits in one safe line: a card's title, a question itself, a prompt's text", () => {
    const rows = attention(board());
    expect(rows.map((r) => r.text)).toEqual([
      "Approve session.start for demo/4?",
      "Allow Bash(git push)?",
      // The agent's escape sequences never reach the terminal, and only the first line shows.
      "which [31mdatabase [0m?",
      "command c_old ended unknown",
      "CI failed on example-org/app#12",
      "finished its turn",
    ]);
    expect(rows.every((r) => !/[\x00-\x1f]/.test(r.text))).toBe(true);
  });

  test("leaves notices out, and an empty board has no rows", () => {
    expect(attention(board()).some((r) => r.key.startsWith("event:6cbb.b4e10c55.39"))).toBe(false);
    const empty = board({ sections: { needs_you: [], finished: [], working: [], idle: [], safe_to_close: [], stale: [], notices: [] } });
    expect(attention(empty)).toEqual([]);
  });

  test("oneLine drops control characters and direction marks, and keeps the first line", () => {
    expect(oneLine("\n  first\u202e line \x07\nsecond")).toBe("first line");
    expect(oneLine(null)).toBe("");
  });
});

describe("talking to herd", () => {
  test("herd runs without the variables that would make the caller an agent's session or a rule", () => {
    const env = { HERDR_PANE_ID: "w1:p3", HERD_SESSION: "s_01JF", HERD_RULE_RUN: "t", HERD_HOME: "/h", PATH: "/bin" };
    expect(callerFree(env)).toEqual({ HERD_HOME: "/h", PATH: "/bin" });
    expect([...CALLER_VARS]).toEqual(["HERDR_PANE_ID", "HERD_SESSION", "HERD_RULE_RUN"]);
  });

  test("take over runs `herd take-over` as your shell, with the focused pane as its target", async () => {
    const f = fake({ HERDR_PANE_ID: "w1:p3", HERD_SESSION: "s_01JF", HERDR_WORKSPACE_ID: "w1" }, (a) =>
      a[0] === "herd" ? { stdout: JSON.stringify({ command: { status: "done", result: { guard: { mode: "held" }, parked: 2 } } }) } : undefined,
    );
    expect(await main(["take-over"], f.d)).toBe(0);
    expect(f.herdCalls()).toEqual([["--json", "take-over", "w1:p3", "--reason", TAKE_OVER_REASON]]);
    const env = f.calls.find((c) => c.argv[0] === "herd")!.env;
    for (const v of CALLER_VARS) expect(env[v]).toBeUndefined();
    expect(env.HERDR_WORKSPACE_ID).toBe("w1");
    expect(f.out).toEqual(["You hold this session: herd types nothing into it until you hand it back on the board."]);
    expect(f.herdrCalls()).toEqual([["notification", "show", "herd", "--body", f.out[0]!]]);
  });

  test("a refused take over says herd's reason and exits 1", async () => {
    const f = fake({ HERDR_PANE_ID: "w1:p9" }, (a) =>
      a[0] === "herd" ? { code: 5, stdout: JSON.stringify({ error: { code: "not_found", message: "no session in pane w1:p9" } }) } : undefined,
    );
    expect(await main(["take-over"], f.d)).toBe(1);
    expect(f.err).toEqual(["Could not take over this session: no session in pane w1:p9"]);
  });

  test("a session held already says so", async () => {
    const f = fake({}, () => ({ stdout: JSON.stringify({ command: { status: "done", result: { already: true } } }) }));
    expect(await takeOver(f.d, "s_w", "demo-3b")).toEqual({ ok: true, say: "You hold demo-3b already." });
  });

  test("herdr runs only through the binary herdr named", async () => {
    const f = fake();
    delete f.d.env.HERDR_BIN_PATH;
    const o = await goTo(f.d, row());
    expect(o.ok).toBe(false);
    expect(o.say).toContain("HERDR_BIN_PATH is not set");
    expect(f.calls).toEqual([]);
  });

  test("herd's errors read from its JSON, else from stderr", async () => {
    const f = fake({}, () => ({ code: 4, stdout: "", stderr: "herd: herdd is not running\nnext: herd daemon\n" }));
    expect(await main(["list"], f.d)).toBe(1);
    expect(f.err).toEqual(["herd: herdd is not running"]);
  });
});

describe("next, approve and list", () => {
  test("next brings the top row's agent to the front", async () => {
    // Without the approval, the blocked worker is first.
    const b = board();
    b.sections.needs_you = b.sections.needs_you.filter((r: any) => r.key !== "command:c_start");
    const f = fake({ HERDR_PANE_ID: "w1:p1" }, boardIs(b));
    expect(await main(["next"], f.d)).toBe(0);
    expect(f.herdCalls()).toEqual([["board", "--json"]]);
    expect(f.herdrCalls()).toEqual([
      ["agent", "focus", "demo-3b"],
      ["notification", "show", "herd", "--body", "demo-3b: Allow Bash(git push)?"],
    ]);
  });

  test("next with a top row that has no agent only says where it is", async () => {
    const f = fake({}, boardIs(board()));
    expect(await main(["next"], f.d)).toBe(0);
    expect(f.out).toEqual(["Approval: Approve session.start for demo/4?. It has no pane: see it on the board."]);
    expect(f.herdrCalls().map((c) => c[0])).toEqual(["notification"]);
  });

  test("approve opens the board on the top approval and approves nothing itself", async () => {
    const f = fake({}, boardIs(board()));
    expect(await main(["approve"], f.d)).toBe(0);
    // The only herd commands: read the board, open the board. No command is approved.
    expect(f.herdCalls()).toEqual([["board", "--json"], ["web", "open"]]);
    expect(f.out).toEqual(["On the board, at the top of the Inbox: Approve session.start for demo/4?"]);
  });

  test("approve with no approval waiting opens nothing", async () => {
    const b = board();
    b.sections.needs_you = b.sections.needs_you.filter((r: any) => r.key !== "command:c_start");
    const f = fake({}, boardIs(b));
    expect(await main(["approve"], f.d)).toBe(0);
    expect(f.herdCalls()).toEqual([["board", "--json"]]);
    expect(f.out).toEqual(["Nothing waits for your approval."]);
  });

  test("approve on a row that is no approval says where to answer it", async () => {
    const f = fake();
    expect(await approve(f.d, row())).toEqual({ ok: false, say: "demo-3b waits for no approval: answer it in demo-3b's pane." });
    expect(f.calls).toEqual([]);
  });

  test("list prints the order, as lines or JSON", async () => {
    let f = fake({}, boardIs(board()));
    expect(await main(["list"], f.d)).toBe(0);
    expect(f.out[0]).toBe("1. Approval · demo/4 · Approve session.start for demo/4?");
    expect(f.out).toHaveLength(ORDER.length);
    f = fake({}, boardIs(board()));
    expect(await main(["list", "--json"], f.d)).toBe(0);
    expect(JSON.parse(f.out[0]!).map((r: Row) => r.key)).toEqual(ORDER);
  });

  test("an unknown mode exits 2", async () => {
    const f = fake();
    expect(await main(["approve-all"], f.d)).toBe(2);
    expect(f.calls).toEqual([]);
  });
});

describe("the sidebar action", () => {
  test("opens the sidebar beside the focused pane when the workspace has none", async () => {
    const f = fake({ HERDR_WORKSPACE_ID: "w1", HERDR_PANE_ID: "w1:p2", HERDR_PLUGIN_ID: "herd" }, (a) =>
      a[1] === "pane" && a[2] === "list" ? { stdout: JSON.stringify({ result: { panes: [{ pane_id: "w1:p2", label: "herd" }] } }) } : undefined,
    );
    expect(await toggleSidebar(f.d)).toEqual({ ok: true, say: "Opened the sidebar." });
    expect(f.herdrCalls()).toEqual([
      ["pane", "list", "--workspace", "w1"],
      ["plugin", "pane", "open", "--plugin", "herd", "--entrypoint", "sidebar", "--placement", "split", "--target-pane", "w1:p2", "--direction", "right", "--focus"],
    ]);
  });

  test("closes the workspace's sidebar when it has one", async () => {
    const f = fake({ HERDR_WORKSPACE_ID: "w1", HERDR_PANE_ID: "w1:p2" }, (a) =>
      a[1] === "pane" && a[2] === "list" ? { stdout: JSON.stringify({ result: { panes: [{ pane_id: "w1:p7", label: PANE_TITLE }] } }) } : undefined,
    );
    expect(await toggleSidebar(f.d)).toEqual({ ok: true, say: "Closed the sidebar." });
    expect(f.herdrCalls()[1]).toEqual(["plugin", "pane", "close", "w1:p7"]);
    expect(f.herdrCalls()).toHaveLength(2);
  });
});

describe("the sidebar pane", () => {
  const loaded = (): PaneState => withBoard(emptyPane(), { board: board() });

  test("keys move the selection, which stays on its row when the board changes", () => {
    let s = loaded();
    expect(press(s, "j").s.sel).toBe("session:s_w");
    s = press(press(s, "j").s, "\x1b[B").s;
    expect(s.sel).toBe("session:s_q");
    expect(press(s, "k").s.sel).toBe("session:s_w");
    // At the ends it stops.
    expect(press(loaded(), "k").s.sel).toBe("command:c_start");
    // The approval goes away: the selection keeps its row.
    const b = board();
    b.sections.needs_you = b.sections.needs_you.filter((r: any) => r.key !== "command:c_start");
    expect(withBoard(s, { board: b }).sel).toBe("session:s_q");
    // Its own row goes away: the top row is selected.
    b.sections.needs_you = b.sections.needs_you.filter((r: any) => r.key !== "session:s_q");
    expect(withBoard(s, { board: b }).sel).toBe(null);
  });

  test("Enter goes to the row, a opens the board for it, r reads again, q closes", () => {
    const s = loaded();
    expect(press(s, "\r").act).toMatchObject({ do: "go", row: { key: "command:c_start" } });
    expect(press(s, "a").act).toMatchObject({ do: "approve", row: { key: "command:c_start" } });
    expect(press(s, "r").act).toEqual({ do: "read" });
    expect(press(s, "q").act).toEqual({ do: "quit" });
    expect(press(s, "x").act).toBe(null);
  });

  test("t asks first, and only y takes the session over", () => {
    let s = press(loaded(), "j").s;
    const t = press(s, "t");
    expect(t.act).toBe(null);
    expect(t.s.note).toBe("Take over demo-3b? Press y to confirm.");
    const y = press(t.s, "y");
    expect(y.act).toMatchObject({ do: "take-over", row: { session: "s_w" } });
    // The row goes away before the y: nothing is taken over, and the question goes too.
    const b = board();
    b.sections.needs_you = b.sections.needs_you.filter((r: any) => r.key !== "session:s_w");
    const gone = withBoard(t.s, { board: b });
    expect(gone).toMatchObject({ confirm: null, note: null });
    expect(press(gone, "y").act).toBe(null);
    const n = press(t.s, "n");
    expect(n.act).toBe(null);
    expect(n.s.note).toBe("Not taken over.");
    // A row with no session has nothing to take over.
    s = loaded();
    expect(press(s, "t")).toMatchObject({ act: null, s: { note: "demo/4 has no session to take over." } });
  });

  test("draws the order with the next row marked, within the pane", () => {
    const lines = render(loaded(), 44, 30);
    const text = lines.map((l) => l.replace(/\x1b\[[0-9;?]*[a-zA-Z]/g, ""));
    expect(text[0]).toBe("herd · 6 wait for you");
    expect(text[2]!.trimEnd()).toBe("▶ 1 Approval · demo/4");
    expect(text[3]!.trim()).toBe("Approve session.start for demo/4?");
    expect(text[4]).toBe("  2 Left for you · demo-3b");
    for (const l of text) expect(Array.from(l).length).toBeLessThanOrEqual(44);
    // The selected row is drawn as a bar.
    expect(lines[2]!.startsWith("\x1b[7m")).toBe(true);
    expect(lines[4]!.startsWith("\x1b[7m")).toBe(false);
  });

  test("a short pane shows what fits and counts the rest; errors and notes go last", () => {
    let s = loaded();
    let text = render(s, 40, 10).map((l) => l.replace(/\x1b\[[0-9;?]*[a-zA-Z]/g, ""));
    expect(text).toHaveLength(10);
    expect(text).toContain("+4 more");
    s = withBoard(s, { error: "herdd is not running" });
    text = render(s, 40, 12).map((l) => l.replace(/\x1b\[[0-9;?]*[a-zA-Z]/g, ""));
    // The last good rows stay, under the error.
    expect(text.at(-1)).toBe("herd: herdd is not running");
    expect(text[2]!.trimEnd()).toBe("▶ 1 Approval · demo/4");
    s = withBoard(emptyPane(), { board: board({ paused: true, herdr: "unreachable", sections: { needs_you: [], finished: [] } }) });
    text = render(s, 60, 12).map((l) => l.replace(/\x1b\[[0-9;?]*[a-zA-Z]/g, ""));
    expect(text[0]).toBe("herd · nothing waits for you · paused · herdr unreachable");
  });

  test("fit cuts with an ellipsis, and wrap breaks a note between words", () => {
    expect(fit("abcdef", 4)).toBe("abc…");
    expect(fit("abc", 4)).toBe("abc");
    expect(wrap("herdd is not reachable: no such file", 12, 3)).toEqual(["herdd is not", "reachable:", "no such file"]);
    expect(wrap("one two three four five", 9, 2)).toEqual(["one two", "three fo…"]);
    expect(wrap("short", 9, 2)).toEqual(["short"]);
  });

  test("runs: reads herd, draws, takes over on t y, reads again on each tick, and q restores the terminal", async () => {
    const f = fake({ HERDR_PANE_ID: "w1:p9" }, (a) =>
      a[0] === "herd" && a[1] === "board" ? { stdout: JSON.stringify(board()) }
      : a[0] === "herd" ? { stdout: JSON.stringify({ command: { status: "done", result: {} } }) }
      : undefined,
    );
    const screens: string[] = [];
    let key: (k: string) => void = () => {};
    const life: string[] = [];
    const term: Term = {
      size: () => ({ cols: 50, rows: 30 }),
      write: (s) => void screens.push(s),
      onKey: (fn) => void (key = fn),
      onResize: () => {},
      onEnd: () => {},
      start: () => void life.push("start"),
      restore: () => void life.push("restore"),
    };
    const done = runPane(f.d, term);
    const settle = () => new Promise((r) => setTimeout(r, 5));
    await settle();
    expect(screens.at(-1)).toContain("6 wait for you");
    expect(f.ticks).toHaveLength(1);
    f.ticks[0]!();
    await settle();
    expect(f.herdCalls().filter((c) => c[0] === "board")).toHaveLength(2);
    key("j");
    key("t");
    key("y");
    await settle();
    // The take over names herd's session, never the sidebar's pane, and runs as your shell.
    const take = f.calls.find((c) => c.argv.includes("take-over"))!;
    expect(take.argv.slice(1)).toEqual(["--json", "take-over", "s_w", "--reason", TAKE_OVER_REASON]);
    expect(take.env.HERDR_PANE_ID).toBeUndefined();
    expect(screens.at(-1)).toContain("You hold demo-3b");
    key("q");
    expect(await done).toBe(0);
    expect(life).toEqual(["start", "restore"]);
    expect(f.ticks).toHaveLength(0);
  });
});
