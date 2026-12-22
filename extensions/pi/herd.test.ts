// Tests of herd's Pi extension against a fake Pi and a fake herd (run: bun test extensions/pi).

import { afterAll, afterEach, describe, expect, test } from "bun:test";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

import herdExtension, { DEFAULT_POINTER, type Deps, herdJsonBeside, install, NEWS_TYPE, type PiLike, realDeps, type RunResult } from "./herd";

type Handler = (event: any, ctx: any) => any;

/** Every fake Pi of the running test: its news loop is stopped after the test. */
const live: Array<(ev: string, event?: any) => Promise<any>> = [];
afterEach(async () => {
  for (const fire of live.splice(0)) await fire("session_shutdown", { reason: "quit" });
});

/** A fake Pi: records handlers, flags, sent messages and bus events. */
function fakePi(flags: Record<string, unknown> = {}, tools: any[] = []) {
  const handlers: Record<string, Handler[]> = {};
  const registered: Record<string, any> = {};
  const sent: Array<[any, any]> = [];
  const given: Array<[string, any]> = [];
  const bus: Array<[string, any]> = [];
  const commands: Record<string, any> = {};
  const pi: PiLike = {
    on(ev, h) {
      (handlers[ev] ??= []).push(h);
    },
    registerFlag(name, o) {
      registered[name] = o;
    },
    getFlag(name) {
      return name in flags ? flags[name] : registered[name]?.default;
    },
    sendMessage(m, o) {
      sent.push([m, o]);
    },
    sendUserMessage(m, o) {
      given.push([m, o]);
    },
    registerCommand(name, o) {
      commands[name] = o;
    },
    getAllTools: () => tools,
    events: { emit: (n, d) => bus.push([n, d]) },
  };
  const fire = async (ev: string, event: any = {}, ctx: any = {}) => {
    let last: any;
    for (const h of handlers[ev] ?? []) last = await h(event, ctx);
    return last;
  };
  live.push(fire);
  return { pi, handlers, registered, sent, given, bus, commands, fire };
}

/** A fake herd: answers `hook <id> <event>` and `events` from a script, records calls. */
function fakeDeps(env: Record<string, string | undefined>, answer: (args: string[], stdin: string) => RunResult | Promise<RunResult>, files: Record<string, string> = {}) {
  const calls: Array<{ args: string[]; stdin: any }> = [];
  let stopped = 0;
  const deps: Deps = {
    env,
    async run(args, stdin) {
      calls.push({ args, stdin: stdin ? JSON.parse(stdin) : null });
      return answer(args, stdin);
    },
    readText: (p) => files[p] ?? null,
    sleep: () => new Promise((r) => setTimeout(r, 1)),
    stopRuns: () => {
      stopped += 1;
    },
  };
  return { deps, calls, stopped: () => stopped };
}

const ENV = { HERD_SESSION: "s_01TEST", HERD_HOME: "/home/h" };
const TUI = (extra: any = {}) => ({
  mode: "tui",
  hasUI: true,
  sessionManager: { getSessionId: () => "pi-sess-1", getSessionFile: () => "/s/x_pi-sess-1.jsonl" },
  ...extra,
});
const gateAnswer = (decision: string, reason = "") => ({ code: 0, stdout: `${JSON.stringify({ decision, reason })}\n` });
const noNews = { code: 10, stdout: "" };

describe("outside herd", () => {
  test("without HERD_SESSION only the flag is registered", async () => {
    const f = fakePi();
    const d = fakeDeps({}, () => gateAnswer("deny"));
    install(f.pi, d.deps);
    expect(f.registered["herd-gate"].default).toBe("ask");
    expect(Object.keys(f.handlers)).toEqual([]);
    expect(d.calls).toEqual([]);
  });
});

describe("the gate", () => {
  test("asks herd for every tool, built-in, codemode or MCP, with its own mode", async () => {
    const f = fakePi({ "herd-gate": "reviewed" }, [{ name: "read", sourceInfo: { source: "builtin", path: "builtin:read" } }]);
    const d = fakeDeps(ENV, (a) => (a[2] === "gate" ? gateAnswer("allow") : noNews));
    install(f.pi, d.deps);
    for (const [toolName, parent] of [["read", undefined], ["codemode", undefined], ["bash", "call_1"], ["mcp__srv__touch", undefined]]) {
      const r = await f.fire("tool_call", { toolName, parentToolCallId: parent, input: {} }, TUI());
      expect(r).toBeUndefined();
    }
    const gates = d.calls.filter((c) => c.args[2] === "gate");
    expect(gates.map((c) => c.stdin.tool_name)).toEqual(["read", "codemode", "bash", "mcp__srv__touch"]);
    expect(gates.every((c) => c.args[0] === "hook" && c.args[1] === "pi" && c.stdin.gate === "reviewed")).toBe(true);
    expect(gates.map((c) => c.stdin.builtin)).toEqual([true, false, false, false]);
    expect(gates.map((c) => c.stdin.parent)).toEqual([false, false, true, false]);
    expect(gates[0].stdin.session_id).toBe("pi-sess-1");
  });

  test("the default mode is the strictest", async () => {
    const f = fakePi();
    const d = fakeDeps(ENV, () => gateAnswer("allow"));
    install(f.pi, d.deps);
    await f.fire("tool_call", { toolName: "bash", input: { command: "ls" } }, TUI());
    expect(d.calls[0].stdin.gate).toBe("ask");
  });

  test("refuses on any error: a non-zero exit, a kill, garbage, nothing, an unknown decision, a throw", async () => {
    const bad: Array<() => RunResult | Promise<RunResult>> = [
      () => ({ code: 1, stdout: '{"decision":"allow"}' }),
      () => ({ code: null, stdout: "" }),
      () => ({ code: 0, stdout: "not json" }),
      () => ({ code: 0, stdout: "" }),
      () => ({ code: 0, stdout: '{"decision":"maybe"}' }),
      () => {
        throw new Error("spawn failed");
      },
    ];
    for (const b of bad) {
      const f = fakePi();
      const d = fakeDeps(ENV, b);
      install(f.pi, d.deps);
      const r = await f.fire("tool_call", { toolName: "write", input: { path: "a" } }, TUI());
      expect(r?.block).toBe(true);
    }
  });

  test("an unknown --herd-gate value refuses without asking herd", async () => {
    const f = fakePi({ "herd-gate": "loose" });
    const d = fakeDeps(ENV, () => gateAnswer("allow"));
    install(f.pi, d.deps);
    const r = await f.fire("tool_call", { toolName: "bash", input: {} }, TUI());
    expect(r.block).toBe(true);
    expect(d.calls).toEqual([]);
  });

  test("deny passes herd's reason on", async () => {
    const f = fakePi();
    const d = fakeDeps(ENV, () => gateAnswer("deny", "not a herd session"));
    install(f.pi, d.deps);
    const r = await f.fire("tool_call", { toolName: "bash", input: {} }, TUI());
    expect(r).toEqual({ block: true, reason: "herd gate: not a herd session" });
  });

  test("ask opens a dialog whose first option refuses, reports blocked, and allows only on Allow", async () => {
    for (const [choice, blocked] of [["Allow", false], ["Deny", true], [undefined, true]] as const) {
      const f = fakePi();
      const d = fakeDeps(ENV, (a) => (a[2] === "gate" ? gateAnswer("ask", "mode ask") : { code: 0, stdout: "" }));
      install(f.pi, d.deps);
      await f.fire("session_start", { reason: "startup" }, TUI());
      const asked: any[] = [];
      const ctx = TUI({
        ui: {
          select: async (title: string, options: string[], opts: any) => {
            asked.push({ title, options, opts });
            await f.fire("ui_prompt_start", { kind: "select", title });
            await f.fire("ui_prompt_end", {});
            return choice;
          },
        },
      });
      const r = await f.fire("tool_call", { toolName: "bash", input: { command: "touch a.txt" } }, ctx);
      expect(asked[0].options).toEqual(["Deny", "Allow"]);
      expect(asked[0].opts.blockedKind).toBe("permission");
      expect(asked[0].title).toContain("touch a.txt");
      expect(Boolean(r?.block)).toBe(blocked);
      // One blocked report, with the tool; the dialog's own ui_prompt_start adds none.
      await new Promise((r) => setTimeout(r, 5));
      const reports = d.calls.filter((c) => c.args[2] === "blocked");
      expect(reports.length).toBe(1);
      expect(reports[0].stdin.hook_event_name).toBe("tool_call");
      expect(reports[0].stdin.tool_name).toBe("bash");
      // The herdr:blocked bridge around the dialog.
      expect(f.bus).toEqual([
        ["herdr:blocked", { active: true, label: asked[0].title }],
        ["herdr:blocked", { active: false }],
      ]);
    }
  });

  test("ask without a UI refuses", async () => {
    const f = fakePi();
    const d = fakeDeps(ENV, () => gateAnswer("ask"));
    install(f.pi, d.deps);
    const r = await f.fire("tool_call", { toolName: "bash", input: {} }, { mode: "print", hasUI: false });
    expect(r.block).toBe(true);
  });

  test("after a deny the next tool is gated too", async () => {
    const f = fakePi();
    let n = 0;
    const d = fakeDeps(ENV, () => (++n === 1 ? gateAnswer("deny", "x") : gateAnswer("ask")));
    install(f.pi, d.deps);
    const ctx = TUI({ ui: { select: async () => "Deny" } });
    expect((await f.fire("tool_call", { toolName: "write", input: { path: "c.txt" } }, ctx)).block).toBe(true);
    expect((await f.fire("tool_call", { toolName: "bash", input: { command: ": > c.txt" } }, ctx)).block).toBe(true);
    expect(d.calls.filter((c) => c.args[2] === "gate").map((c) => c.stdin.tool_name)).toEqual(["write", "bash"]);
  });
});

describe("other dialogs", () => {
  test("a dialog that is not the gate is reported as a question and bridged", async () => {
    const f = fakePi();
    const d = fakeDeps(ENV, () => noNews);
    install(f.pi, d.deps);
    await f.fire("session_start", { reason: "startup" }, TUI());
    await f.fire("ui_prompt_start", { kind: "confirm", title: "Overwrite?" });
    await new Promise((r) => setTimeout(r, 5));
    const rep = d.calls.find((c) => c.args[2] === "blocked");
    expect(rep?.stdin).toMatchObject({ hook_event_name: "ui_prompt_start", text: "Overwrite?", session_id: "pi-sess-1" });
    expect(f.bus[0]).toEqual(["herdr:blocked", { active: true, label: "Overwrite?" }]);
  });
});

describe("a failed model call", () => {
  test("is reported from stopReason at settle, once; the next run reports turn-start", async () => {
    const f = fakePi();
    const d = fakeDeps(ENV, () => noNews);
    install(f.pi, d.deps);
    await f.fire("session_start", { reason: "startup" }, TUI());
    await f.fire("agent_start");
    await f.fire("message_end", { message: { role: "assistant", stopReason: "error", errorMessage: "OpenAI API error (400): model_not_found" } });
    await f.fire("agent_settled", { aborted: false });
    await f.fire("agent_start");
    await f.fire("message_end", { message: { role: "assistant", stopReason: "stop" } });
    await f.fire("agent_settled", { aborted: false });
    await f.fire("agent_start");
    await new Promise((r) => setTimeout(r, 5));
    const ev = d.calls.filter((c) => c.args[0] === "hook").map((c) => c.args[2]);
    expect(ev).toEqual(["session-start", "turn-failed", "turn-start"]);
    const failed = d.calls.find((c) => c.args[2] === "turn-failed");
    expect(failed?.stdin.text).toContain("model_not_found");
  });

  test("a retry that succeeds is no failure, and an abort is none", async () => {
    const f = fakePi();
    const d = fakeDeps(ENV, () => noNews);
    install(f.pi, d.deps);
    await f.fire("session_start", { reason: "startup" }, TUI());
    await f.fire("message_end", { message: { role: "assistant", stopReason: "error", errorMessage: "overloaded" } });
    await f.fire("message_end", { message: { role: "assistant", stopReason: "stop" } });
    await f.fire("agent_settled", { aborted: false });
    await f.fire("message_end", { message: { role: "assistant", stopReason: "error" } });
    await f.fire("agent_settled", { aborted: true });
    await new Promise((r) => setTimeout(r, 5));
    expect(d.calls.some((c) => c.args[2] === "turn-failed")).toBe(false);
  });

  test("outside the TUI nothing is reported", async () => {
    const f = fakePi();
    const d = fakeDeps(ENV, () => noNews);
    install(f.pi, d.deps);
    await f.fire("session_start", { reason: "startup" }, { mode: "json", hasUI: false });
    await f.fire("message_end", { message: { role: "assistant", stopReason: "error" } });
    await f.fire("agent_settled", { aborted: false });
    await new Promise((r) => setTimeout(r, 5));
    expect(d.calls).toEqual([]);
  });
});

describe("the contract", () => {
  const file = "/home/h/state/contracts/s_01TEST.md";
  const contract = "<!-- herd: session=s_01TEST harness=pi harness_session=pi-sess-1 -->\nYou are a herd worker.";

  test("is left alone when the flag delivered it", async () => {
    const f = fakePi();
    install(f.pi, fakeDeps(ENV, () => noNews, { [file]: contract }).deps);
    const r = await f.fire("before_agent_start", { systemPrompt: `base\n${contract}`, systemPromptOptions: { appendSystemPrompt: contract } });
    expect(r).toBeUndefined();
  });

  test("is added when a session (a resume) runs without it", async () => {
    const f = fakePi();
    install(f.pi, fakeDeps(ENV, () => noNews, { [file]: `${contract}\n` }).deps);
    const r = await f.fire("before_agent_start", { systemPrompt: "base", systemPromptOptions: { appendSystemPrompt: "" } });
    expect(r).toEqual({ systemPrompt: `base\n\n${contract}` });
  });

  test("the session start is reported with Pi's reason and session file", async () => {
    const f = fakePi();
    const d = fakeDeps(ENV, () => noNews);
    install(f.pi, d.deps);
    await f.fire("session_start", { reason: "resume" }, TUI());
    await new Promise((r) => setTimeout(r, 5));
    const s = d.calls.find((c) => c.args[2] === "session-start");
    expect(s?.stdin).toMatchObject({ hook_event_name: "session_start", source: "resume", session_id: "pi-sess-1", transcript_path: "/s/x_pi-sess-1.jsonl" });
  });
});

describe("news", () => {
  /** A herd whose inbox holds `cursors` in turn (each read returns the current head). */
  function inbox() {
    const state = { head: null as string | null, reads: 0, bound: true };
    const answer = (a: string[]): RunResult => {
      if (a[0] !== "--json") return { code: 0, stdout: "" };
      if (a[1] === "whoami") return { code: 0, stdout: JSON.stringify({ actor: { kind: state.bound ? "session" : "local" } }) };
      state.reads += 1;
      return state.head ? { code: 0, stdout: JSON.stringify({ events: [{ cursor: state.head }], next: state.head }) } : noNews;
    };
    return { state, answer };
  }
  const until = async (what: () => boolean) => {
    for (let i = 0; i < 400 && !what(); i++) await new Promise((r) => setTimeout(r, 2));
    expect(what()).toBe(true);
  };

  test("one pointer per unread head, always with deliverAs, counted until the model sees it", async () => {
    const f = fakePi();
    const box = inbox();
    const d = fakeDeps(ENV, (a) => box.answer(a), { "/home/h/state/acked/templates/nudges/pointer.txt": "herd: news. Run: herd events\n" });
    install(f.pi, d.deps);
    await f.fire("session_start", { reason: "startup" }, TUI());
    box.state.head = "e:7";
    await until(() => f.sent.length === 1);
    expect(f.sent[0][0]).toEqual({ customType: NEWS_TYPE, content: "herd: news. Run: herd events", display: true });
    expect(f.sent[0][1]).toEqual({ triggerTurn: true, deliverAs: "steer" });
    expect(d.calls.find((c) => c.args[1] === "events")?.args).toEqual(["--json", "events", "--wait", "--no-ack", "--limit", "1", "--wait-timeout", "240"]);
    // Pending: no second pointer while the first is queued, whatever the inbox says.
    const reads = box.state.reads;
    await new Promise((r) => setTimeout(r, 30));
    expect(box.state.reads).toBe(reads);
    // The model sees it; the same head unread gives no second pointer.
    await f.fire("message_start", { message: { role: "custom", customType: NEWS_TYPE } });
    await new Promise((r) => setTimeout(r, 30));
    expect(f.sent.length).toBe(1);
    // A new head gives one more.
    box.state.head = "e:9";
    await until(() => f.sent.length === 2);
    await f.fire("session_shutdown", { reason: "quit" });
    expect(d.stopped()).toBe(1);
  });

  test("no news is delivered while a dialog is open; the profile-less pointer is the default", async () => {
    const f = fakePi();
    const box = inbox();
    const d = fakeDeps(ENV, (a) => box.answer(a));
    install(f.pi, d.deps);
    await f.fire("ui_prompt_start", { kind: "select", title: "x" });
    await f.fire("session_start", { reason: "startup" }, TUI());
    box.state.head = "e:3";
    await new Promise((r) => setTimeout(r, 30));
    expect(f.sent.length).toBe(0);
    await f.fire("ui_prompt_end", {});
    await until(() => f.sent.length === 1);
    expect(f.sent[0][0].content).toBe(DEFAULT_POINTER);
    await f.fire("session_shutdown", { reason: "quit" });
  });

  test("an aborted run hands the pointer back so the news is delivered again", async () => {
    const f = fakePi();
    const box = inbox();
    const d = fakeDeps(ENV, (a) => box.answer(a));
    install(f.pi, d.deps);
    await f.fire("session_start", { reason: "startup" }, TUI());
    box.state.head = "e:5";
    await until(() => f.sent.length === 1);
    await f.fire("agent_settled", { aborted: true });
    await until(() => f.sent.length === 2);
    await f.fire("session_shutdown", { reason: "quit" });
  });

  test("no wait before herdd knows the pane as this session; then the start is reported again", async () => {
    const f = fakePi();
    const box = inbox();
    box.state.bound = false;
    box.state.head = "e:2";
    const d = fakeDeps(ENV, (a) => box.answer(a));
    install(f.pi, d.deps);
    await f.fire("session_start", { reason: "startup" }, TUI());
    await new Promise((r) => setTimeout(r, 30));
    expect(box.state.reads).toBe(0);
    expect(d.calls.filter((c) => c.args[2] === "session-start").length).toBe(1);
    box.state.bound = true;
    await until(() => f.sent.length === 1);
    const starts = d.calls.filter((c) => c.args[2] === "session-start");
    expect(starts.length).toBe(2);
    expect(starts[1].stdin).toEqual(starts[0].stdin);
  });

  test("outside the TUI there is no news loop", async () => {
    const f = fakePi();
    const box = inbox();
    box.state.head = "e:1";
    const d = fakeDeps(ENV, (a) => box.answer(a));
    install(f.pi, d.deps);
    await f.fire("session_start", { reason: "startup" }, { mode: "print", hasUI: false });
    await new Promise((r) => setTimeout(r, 20));
    expect(box.state.reads).toBe(0);
  });
});

describe("messages through herd's waiter", () => {
  /** A herd whose waiter hands out `queue` one message per run, then waits until stopped. */
  function waiterHerd(queue: string[]) {
    const state = { waits: 0, stdin: [] as any[], hang: [] as Array<() => void> };
    const answer = (a: string[], stdin: string): RunResult | Promise<RunResult> => {
      if (a[0] === "--json" && a[1] === "whoami") return { code: 0, stdout: JSON.stringify({ actor: { kind: "session" } }) };
      if (a[0] === "--json") return new Promise(() => {});
      if (a[2] !== "wait") return { code: 0, stdout: "" };
      state.waits += 1;
      state.stdin.push(JSON.parse(stdin));
      const text = queue.shift();
      if (text !== undefined) return { code: 0, stdout: `${JSON.stringify({ text })}\n` };
      return new Promise((r) => state.hang.push(() => r({ code: null, stdout: "" })));
    };
    return { state, answer };
  }
  const until = async (what: () => boolean) => {
    for (let i = 0; i < 400 && !what(); i++) await new Promise((r) => setTimeout(r, 2));
    expect(what()).toBe(true);
  };

  test("each message the waiter gets is given to Pi once, as a user message, after herdd knows the pane", async () => {
    const f = fakePi();
    const herd = waiterHerd(["Use the staging config.", "Then update the changelog."]);
    const d = fakeDeps(ENV, (a, s) => herd.answer(a, s));
    install(f.pi, d.deps, "pi", "hook");
    await f.fire("session_start", { reason: "startup" }, TUI());
    await until(() => herd.state.waits === 3);
    expect(f.given).toEqual([
      ["Use the staging config.", { deliverAs: "followUp" }],
      ["Then update the changelog.", { deliverAs: "followUp" }],
    ]);
    // No custom message: a message is what you would have typed, not a news pointer.
    expect(f.sent).toEqual([]);
    const waits = d.calls.filter((c) => c.args[2] === "wait");
    expect(waits[0].args).toEqual(["hook", "pi", "wait"]);
    expect(waits[0].stdin).toEqual({ hook_event_name: "wait", session_id: "pi-sess-1" });
    // whoami came first, so the waiter never asks for a pane herdd takes for a local caller.
    const first = (p: (c: { args: string[] }) => boolean) => d.calls.findIndex(p);
    expect(first((c) => c.args[1] === "whoami")).toBeLessThan(first((c) => c.args[2] === "wait"));
    // At shutdown the running waiter is stopped and no new one starts.
    await f.fire("session_shutdown", { reason: "quit" });
    for (const h of herd.state.hang) h();
    await new Promise((r) => setTimeout(r, 20));
    expect(herd.state.waits).toBe(3);
    expect(f.given.length).toBe(2);
  });

  test("a waiter that answers nothing at once is asked again only after a breath", async () => {
    const f = fakePi();
    let waits = 0;
    const slept: number[] = [];
    const d = fakeDeps(ENV, (a) => {
      if (a[1] === "whoami") return { code: 0, stdout: JSON.stringify({ actor: { kind: "session" } }) };
      if (a[0] === "--json") return new Promise(() => {});
      if (a[2] === "wait") waits += 1;
      return { code: 0, stdout: "" };
    });
    d.deps.sleep = (ms) => {
      slept.push(ms);
      return new Promise((r) => setTimeout(r, 1));
    };
    install(f.pi, d.deps, "pi", "hook");
    await f.fire("session_start", { reason: "startup" }, TUI());
    await until(() => waits >= 4);
    expect(slept.slice(0, 3)).toEqual([1_000, 2_000, 4_000]);
    expect(f.given).toEqual([]);
  });

  test("without hook delivery, outside the TUI, or on a Pi without sendUserMessage, no waiter runs", async () => {
    const runs = async (delivery: "hook" | "keys", ctx: any, noUser = false) => {
      const f = fakePi();
      if (noUser) delete (f.pi as any).sendUserMessage;
      const herd = waiterHerd(["hello"]);
      const d = fakeDeps(ENV, (a, s) => herd.answer(a, s));
      install(f.pi, d.deps, "pi", delivery);
      await f.fire("session_start", { reason: "startup" }, ctx);
      await new Promise((r) => setTimeout(r, 30));
      return herd.state.waits;
    };
    expect(await runs("keys", TUI())).toBe(0);
    expect(await runs("hook", { mode: "print", hasUI: false })).toBe(0);
    expect(await runs("hook", TUI(), true)).toBe(0);
    expect(await runs("hook", TUI())).toBeGreaterThan(0);
  });
});

describe("the real runner", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "herd-pi-ext-"));
  afterAll(() => fs.rmSync(dir, { recursive: true, force: true }));
  const script = (name: string, body: string) => {
    const p = path.join(dir, name);
    fs.writeFileSync(p, `#!/bin/sh\n${body}\n`, { mode: 0o755 });
    return p;
  };

  test("passes the arguments and standard input, and reads standard output", async () => {
    const exe = script("echo-herd", 'cat > "$0.stdin"; echo "$@"');
    const r = await realDeps(exe).run(["hook", "pi", "gate"], '{"tool_name":"bash"}', 5000);
    expect(r).toEqual({ code: 0, stdout: "hook pi gate\n" });
    expect(fs.readFileSync(`${exe}.stdin`, "utf8")).toBe('{"tool_name":"bash"}');
  });

  test("a herd that hangs is killed at the timeout and the gate refuses", async () => {
    const exe = script("slow-herd", "sleep 5; echo '{\"decision\":\"allow\"}'");
    const t0 = Date.now();
    const r = await realDeps(exe).run(["hook", "pi", "gate"], "{}", 200);
    expect(r.code).toBeNull();
    expect(Date.now() - t0).toBeLessThan(3000);
    const f = fakePi();
    const deps = realDeps(exe);
    install(f.pi, { ...deps, env: ENV, run: (a, s) => deps.run(a, s, 200) });
    expect((await f.fire("tool_call", { toolName: "bash", input: {} }, TUI())).block).toBe(true);
  });

  test("no herd binary, or one that does not exist, refuses", async () => {
    for (const exe of [null, path.join(dir, "missing")]) {
      const f = fakePi();
      install(f.pi, { ...realDeps(exe), env: ENV });
      expect((await f.fire("tool_call", { toolName: "read", input: {} }, TUI())).block).toBe(true);
    }
  });

  test("the entry point finds herd beside it through herd.json, and the harness id from its folder", async () => {
    const integ = path.join(dir, "integration", "pi");
    fs.mkdirSync(integ, { recursive: true });
    fs.copyFileSync(path.join(import.meta.dir, "herd.ts"), path.join(integ, "herd.ts"));
    const exe = script("answer-herd", 'cat > /dev/null; echo "{\\"decision\\":\\"deny\\",\\"reason\\":\\"$1 $2 $3\\"}"');
    fs.writeFileSync(path.join(integ, "herd.json"), JSON.stringify({ herd: exe }));
    const mod = await import(path.join(integ, "herd.ts"));
    const f = fakePi();
    const saved = process.env.HERD_SESSION;
    process.env.HERD_SESSION = "s_01TEST";
    try {
      mod.default(f.pi);
    } finally {
      if (saved === undefined) delete process.env.HERD_SESSION;
      else process.env.HERD_SESSION = saved;
    }
    const r = await f.fire("tool_call", { toolName: "bash", input: {} }, TUI());
    expect(r).toEqual({ block: true, reason: "herd gate: hook pi gate" });
    expect(typeof herdExtension).toBe("function");
  });

  test("herd.json says whether herd's messages come through the waiter; anything else means typed", async () => {
    const at = path.join(dir, "json");
    fs.mkdirSync(at, { recursive: true });
    const file = path.join(at, "herd.ts");
    const write = (j: unknown) => fs.writeFileSync(path.join(at, "herd.json"), JSON.stringify(j));
    write({ herd: "/bin/herd", deliver: "hook" });
    expect(herdJsonBeside(file)).toEqual({ exe: "/bin/herd", deliver: "hook" });
    write({ herd: "/bin/herd", deliver: "keys" });
    expect(herdJsonBeside(file).deliver).toBe("keys");
    write({ herd: "/bin/herd" });
    expect(herdJsonBeside(file).deliver).toBe("keys");
    write({ herd: "bin/herd", deliver: "HOOK" });
    expect(herdJsonBeside(file)).toEqual({ exe: null, deliver: "keys" });
    fs.rmSync(path.join(at, "herd.json"));
    expect(herdJsonBeside(file)).toEqual({ exe: null, deliver: "keys" });
  });
});
