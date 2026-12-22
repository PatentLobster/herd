// herd's Pi extension (docs/reference/harness.md section 6, "Pi").
//
// herd copies this file to $HERD_HOME/state/integration/<id>/herd.ts at every start, with a
// herd.json next to it naming herd's own binary, and passes it to Pi with `-e`. Nothing is
// written into Pi's own configuration. A Pi that herd did not start (no HERD_SESSION) gets
// the `--herd-gate` flag and nothing else: this extension then changes nothing.
//
// In a session herd started it:
// - gates every tool call (built-in, codemode, MCP, any extension's tool): it asks herdd
//   (`herd hook <id> gate`), which answers allow, ask or deny from the session's permission
//   mode and this extension's own `--herd-gate` mode (strictest, `ask`, by default). Any
//   error, a timeout or an answer it cannot read refuses the call (fail closed). An `ask`
//   opens a dialog in the pane whose first option refuses, so a stray Enter denies;
// - turns every dialog into herdr's `blocked` (the `herdr:blocked` bus event herdr's own
//   extension listens to) and reports it to herd;
// - reports a failed model call (stopReason "error") to herd, which herdr shows as a
//   finished turn;
// - keeps its own count of herd news it has queued for the model (Pi's
//   ctx.hasPendingMessages() does not see queued custom messages) and delivers one fixed
//   pointer line per unread head, idle or working, never while a dialog is open;
// - with `"deliver": "hook"` in herd.json, runs herd's waiter (`herd hook <id> wait`) and
//   gives the session each message herd hands it (a nudge, your reply) as a user message,
//   instead of herd typing it into the pane;
// - adds the contract to the system prompt when a session (a resume) runs without it.

import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

/** The values of `--herd-gate`, strictest first. */
export const GATE_MODES = ["ask", "reviewed", "off"] as const;
/** The custom message type of a news pointer. */
export const NEWS_TYPE = "herd-news";
/** The pointer line when the profile has none (the example profile's nudges/pointer.txt). */
export const DEFAULT_POINTER = "herd: there is news for you. Run: herd events";

const GATE_TIMEOUT_MS = 5_000;
const REPORT_TIMEOUT_MS = 3_000;
const NEWS_WAIT_S = 240;
const NEWS_RECHECK_MS = 15_000;
const NEWS_HOLD_MS = 1_000;
const NEWS_BACKOFF_MAX_MS = 60_000;
/** How long one run of herd's waiter may last: it gives up on its own a minute earlier. */
const WAIT_TIMEOUT_MS = 86_400_000;
/** A waiter that answers nothing sooner than this is not run again at once. */
const WAIT_QUICK_MS = 1_000;
const TEXT_MAX = 500;
const SUMMARY_MAX = 160;

/** What one run of `herd` gave: its exit code (null when killed) and its standard output. */
export interface RunResult {
  code: number | null;
  stdout: string;
}

/** Everything the extension takes from its surroundings, so tests can replace it. */
export interface Deps {
  env: Record<string, string | undefined>;
  /** Runs herd's binary with `args`, writing `stdin`; kills it after `timeoutMs`. */
  run(args: string[], stdin: string, timeoutMs: number): Promise<RunResult>;
  /** A file's text, or null. */
  readText(p: string): string | null;
  sleep(ms: number): Promise<void>;
  /** Stops a running `run` (the news wait) at shutdown. */
  stopRuns(): void;
}

type Handler = (event: any, ctx: any) => any;

/** The part of Pi's ExtensionAPI this extension uses. */
export interface PiLike {
  on(event: string, handler: Handler): void;
  registerFlag(name: string, options: Record<string, unknown>): void;
  getFlag(name: string): unknown;
  sendMessage(message: Record<string, unknown>, options?: Record<string, unknown>): void;
  sendUserMessage?(content: string, options?: Record<string, unknown>): void;
  registerCommand?(name: string, options: Record<string, unknown>): void;
  getAllTools?(): Array<{ name: string; sourceInfo?: { source?: string; path?: string } }>;
  events?: { emit(name: string, data: unknown): void };
}

function cut(s: string, n: number): string {
  const one = s.replace(/\s+/g, " ").trim();
  return one.length > n ? `${one.slice(0, n - 1)}…` : one;
}

/** How herd's messages reach the session: through this extension (`hook`) or typed (`keys`). */
export type DeliverMode = "hook" | "keys";

/** herd.json next to this file: the herd binary it names, and how herd's messages arrive. */
export function herdJsonBeside(file: string): { exe: string | null; deliver: DeliverMode } {
  try {
    const j = JSON.parse(fs.readFileSync(path.join(path.dirname(file), "herd.json"), "utf8"));
    return {
      exe: typeof j?.herd === "string" && path.isAbsolute(j.herd) ? j.herd : null,
      deliver: j?.deliver === "hook" ? "hook" : "keys",
    };
  } catch {
    return { exe: null, deliver: "keys" };
  }
}

/** The real surroundings: herd's binary from herd.json, child processes, files, timers. */
export function realDeps(herdExe: string | null): Deps {
  const running = new Set<ReturnType<typeof spawn>>();
  return {
    env: process.env,
    run(args, stdin, timeoutMs) {
      return new Promise((resolve) => {
        if (!herdExe) return resolve({ code: null, stdout: "" });
        let out = "";
        let done = false;
        const finish = (code: number | null) => {
          if (done) return;
          done = true;
          clearTimeout(timer);
          running.delete(child);
          resolve({ code, stdout: out });
        };
        let child: ReturnType<typeof spawn>;
        try {
          child = spawn(herdExe, args, { stdio: ["pipe", "pipe", "ignore"], env: process.env });
        } catch {
          return resolve({ code: null, stdout: "" });
        }
        running.add(child);
        const timer = setTimeout(() => {
          try {
            child.kill("SIGKILL");
          } catch {}
          finish(null);
        }, timeoutMs);
        child.stdout?.on("data", (b: Buffer) => {
          if (out.length < 1 << 20) out += b.toString("utf8");
        });
        child.on("error", () => finish(null));
        child.on("close", (code: number | null) => finish(code));
        child.stdin?.on("error", () => {});
        child.stdin?.end(stdin);
      });
    },
    readText(p) {
      try {
        return fs.readFileSync(p, "utf8");
      } catch {
        return null;
      }
    },
    sleep: (ms) => new Promise((r) => setTimeout(r, ms)),
    stopRuns() {
      for (const c of running) {
        try {
          c.kill("SIGKILL");
        } catch {}
      }
      running.clear();
    },
  };
}

/** The harness id: the integration directory's name ($HERD_HOME/state/integration/<id>/). */
function harnessIdOf(file: string | null): string {
  const base = file ? path.basename(path.dirname(file)) : "";
  return /^[a-z0-9-]+$/.test(base) ? base : "pi";
}

/** A short text of what a tool call will do, for the dialog's title. */
export function summary(tool: string, input: any): string {
  let s = "";
  if (input && typeof input === "object") {
    s = String(input.command ?? input.path ?? input.code ?? input.pattern ?? "");
    if (!s) {
      try {
        s = JSON.stringify(input);
      } catch {}
    }
  }
  return cut(s, SUMMARY_MAX);
}

/**
 * Installs the extension on `pi`. `harness` is the manifest id herd calls it with; with
 * `delivery` "hook" the extension runs herd's waiter and gives the session herd's messages.
 */
export function install(pi: PiLike, deps: Deps, harness = "pi", delivery: DeliverMode = "keys"): void {
  pi.registerFlag("herd-gate", {
    description: "herd's gate: ask (default), reviewed or off",
    type: "string",
    default: "ask",
  });
  const herdSession = deps.env.HERD_SESSION;
  // Not started by herd: change nothing.
  if (!herdSession) return;
  const herdHome = deps.env.HERD_HOME ?? "";

  let dialogs = 0;
  let gateDialog = false;
  let pendingNews = 0;
  let pendingSince = 0;
  let lastPointed: string | null = null;
  let lastStop: string | null = null;
  let lastError: string | null = null;
  let failedOpen = false;
  let active = false;
  let waiting = false;
  let waitGen = 0;
  let ui = false;
  let sessionId: string | null = null;
  let ctxRef: any = null;
  let startReport: Record<string, unknown> | null = null;

  // Reports go out one after another, in the order they were made.
  let chain: Promise<unknown> = Promise.resolve();
  const report = (event: string, payload: Record<string, unknown>): Promise<RunResult> => {
    const body = JSON.stringify({ session_id: sessionId ?? undefined, ...payload });
    const p = chain.then(() => deps.run(["hook", harness, event], body, REPORT_TIMEOUT_MS));
    chain = p.catch(() => undefined);
    return p.catch(() => ({ code: null, stdout: "" }));
  };

  const block = (reason: string) => ({ block: true, reason });

  const gateMode = (): string | null => {
    const v = pi.getFlag("herd-gate");
    const s = v === undefined || v === null || v === "" ? "ask" : String(v);
    return (GATE_MODES as readonly string[]).includes(s) ? s : null;
  };

  const isBuiltin = (tool: string): boolean => {
    try {
      const t = pi.getAllTools?.().find((x) => x.name === tool);
      return t?.sourceInfo?.source === "builtin" && t?.sourceInfo?.path === `builtin:${tool}`;
    } catch {
      return false;
    }
  };

  const sid = (ctx: any): string | null => {
    try {
      return ctx?.sessionManager?.getSessionId?.() ?? null;
    } catch {
      return null;
    }
  };

  pi.on("tool_call", async (event, ctx) => {
    try {
      const tool = String(event?.toolName ?? "");
      const mode = gateMode();
      if (mode === null) {
        return block(`herd gate: --herd-gate ${String(pi.getFlag("herd-gate"))} is not ask, reviewed or off; refused`);
      }
      const id = sid(ctx) ?? sessionId;
      const r = await deps.run(
        ["hook", harness, "gate"],
        JSON.stringify({
          session_id: id ?? undefined,
          tool_name: tool,
          gate: mode,
          builtin: isBuiltin(tool),
          parent: Boolean(event?.parentToolCallId),
        }),
        GATE_TIMEOUT_MS,
      );
      let answer: any = null;
      if (r.code === 0) {
        try {
          answer = JSON.parse(r.stdout.trim().split("\n")[0] ?? "");
        } catch {}
      }
      const decision = answer?.decision;
      const reason = typeof answer?.reason === "string" ? answer.reason : "";
      if (decision === "allow") return undefined;
      if (decision === "deny") return block(`herd gate: ${reason || "refused"}`);
      if (decision !== "ask") return block("herd gate: herd did not answer; refused");
      if (!ctx?.hasUI || !ctx?.ui?.select) return block("herd gate: no one can be asked here; refused");
      const title = `herd gate: allow ${tool}? ${summary(tool, event?.input)}`.trim();
      gateDialog = true;
      void report("blocked", { hook_event_name: "tool_call", tool_name: tool, text: cut(title, TEXT_MAX) });
      let choice: unknown;
      try {
        choice = await ctx.ui.select(title, ["Deny", "Allow"], { blockedKind: "permission" });
      } finally {
        gateDialog = false;
      }
      return choice === "Allow" ? undefined : block("Blocked by the owner at the herd gate");
    } catch (e: any) {
      return block(`herd gate: ${cut(String(e?.message ?? e), 200)}; refused`);
    }
  });

  pi.on("ui_prompt_start", async (event) => {
    dialogs += 1;
    try {
      pi.events?.emit("herdr:blocked", { active: true, label: event?.title ?? event?.kind ?? "dialog" });
    } catch {}
    // herd's own gate dialog reported itself, with its tool.
    if (ui && !gateDialog) {
      void report("blocked", {
        hook_event_name: "ui_prompt_start",
        text: cut(String(event?.title ?? event?.kind ?? "dialog"), TEXT_MAX),
      });
    }
  });

  pi.on("ui_prompt_end", async () => {
    dialogs = Math.max(0, dialogs - 1);
    if (dialogs === 0) {
      try {
        pi.events?.emit("herdr:blocked", { active: false });
      } catch {}
    }
  });

  pi.on("message_start", async (event) => {
    if (event?.message?.customType === NEWS_TYPE && pendingNews > 0) {
      pendingNews -= 1;
    }
  });

  pi.on("message_end", async (event) => {
    const m = event?.message;
    if (m?.role === "assistant") {
      lastStop = m.stopReason ?? null;
      lastError = m.errorMessage ?? null;
    }
  });

  pi.on("agent_start", async () => {
    if (ui && failedOpen) {
      failedOpen = false;
      void report("turn-start", { hook_event_name: "agent_start" });
    }
  });

  pi.on("agent_settled", async (event) => {
    const failed = lastStop === "error" && !event?.aborted;
    const text = lastError;
    lastStop = null;
    lastError = null;
    if (event?.aborted) {
      // Queued messages may be dropped by an abort: deliver the news again.
      pendingNews = 0;
      lastPointed = null;
    }
    if (ui && failed) {
      failedOpen = true;
      void report("turn-failed", {
        hook_event_name: "agent_settled",
        text: cut(text ?? "the model call failed", TEXT_MAX),
      });
    }
  });

  const contractText = (): string | null => {
    if (!herdHome) return null;
    const t = deps.readText(path.join(herdHome, "state", "contracts", `${herdSession}.md`));
    return t && t.trim() ? t.trim() : null;
  };

  pi.on("before_agent_start", async (event) => {
    const contract = contractText();
    if (!contract) return undefined;
    const appended = String(event?.systemPromptOptions?.appendSystemPrompt ?? "");
    const prompt = String(event?.systemPrompt ?? "");
    if (appended.includes(contract) || prompt.includes(contract)) return undefined;
    return { systemPrompt: `${prompt}\n\n${contract}` };
  });

  const pointer = (): string => {
    const t = herdHome ? deps.readText(path.join(herdHome, "state", "acked", "templates", "nudges", "pointer.txt")) : null;
    const line = t?.trim().split("\n")[0]?.trim();
    return line || DEFAULT_POINTER;
  };

  /** Queues one pointer: a turn when idle, steering when working. Always with deliverAs. */
  const deliver = (cursor: string) => {
    pendingNews += 1;
    pendingSince = Date.now();
    lastPointed = cursor;
    try {
      pi.sendMessage(
        { customType: NEWS_TYPE, content: pointer(), display: true },
        { triggerTurn: true, deliverAs: "steer" },
      );
    } catch {
      pendingNews = Math.max(0, pendingNews - 1);
      lastPointed = null;
    }
  };

  // herd's waiter: one `herd hook <id> wait` at a time, which herdd answers with the next
  // message for this session while it rests, or with nothing when there is none to wait for.
  // herd counts a message as given once the waiter has it, and checks that a run starts.
  // `followUp` matters only when a run started meanwhile: the message then waits for it.
  const byHook = delivery === "hook" && typeof pi.sendUserMessage === "function";
  const give = (text: string) => {
    try {
      pi.sendUserMessage?.(text, { deliverAs: "followUp" });
    } catch {}
  };
  const waitLoop = async (gen: number) => {
    let backoff = 1_000;
    while (active && gen === waitGen) {
      const t0 = Date.now();
      const r = await deps.run(
        ["hook", harness, "wait"],
        JSON.stringify({ hook_event_name: "wait", session_id: sessionId ?? undefined }),
        WAIT_TIMEOUT_MS,
      );
      if (!active || gen !== waitGen) return;
      let text: string | null = null;
      if (r.code === 0) {
        try {
          const t = JSON.parse(r.stdout.trim().split("\n")[0] ?? "")?.text;
          text = typeof t === "string" && t.trim() ? t : null;
        } catch {}
      }
      if (text !== null) {
        backoff = 1_000;
        give(text);
        continue;
      }
      // Nothing: another waiter took over, the wait ran out, or herd hands this session
      // nothing now. One that answers at once is not asked again at once.
      if (Date.now() - t0 < WAIT_QUICK_MS) {
        await deps.sleep(backoff);
        backoff = Math.min(NEWS_BACKOFF_MAX_MS, backoff * 2);
      } else {
        backoff = 1_000;
      }
    }
  };

  const newsLoop = async () => {
    let backoff = 1_000;
    // Pi starts before herd binds the session: until then herdd takes this pane for a local
    // caller, whose inbox wait sleeps its whole time and whose reports are dropped (live
    // check, 29 Nov). So the loop first asks `herd whoami` until it names this session,
    // then sends the session-start report again.
    let confirmed = false;
    while (active) {
      if (!confirmed) {
        const w = await deps.run(["--json", "whoami"], "", REPORT_TIMEOUT_MS);
        if (!active) return;
        let kind: unknown = null;
        try {
          kind = JSON.parse(w.stdout)?.actor?.kind;
        } catch {}
        if (w.code !== 0 || kind !== "session") {
          await deps.sleep(Math.min(backoff, 5_000));
          backoff = Math.min(NEWS_BACKOFF_MAX_MS, backoff * 2);
          continue;
        }
        confirmed = true;
        backoff = 1_000;
        if (startReport) void report("session-start", startReport);
        if (byHook && !waiting) {
          waiting = true;
          void waitLoop(++waitGen);
        }
      }
      // A queued pointer the model has not seen yet, or an open dialog: wait. A pointer that
      // never arrived (Pi dropped it) is given up after the recheck time.
      if (pendingNews > 0 && Date.now() - pendingSince > NEWS_RECHECK_MS * 4) {
        pendingNews = 0;
        lastPointed = null;
      }
      if (dialogs > 0 || pendingNews > 0) {
        await deps.sleep(NEWS_HOLD_MS);
        continue;
      }
      const r = await deps.run(
        ["--json", "events", "--wait", "--no-ack", "--limit", "1", "--wait-timeout", String(NEWS_WAIT_S)],
        "",
        (NEWS_WAIT_S + 15) * 1000,
      );
      if (!active) return;
      if (r.code === 10) {
        // The wait ran out with nothing new: wait again (after a breath, so a herd that
        // answers at once never makes a busy loop).
        backoff = 1_000;
        await deps.sleep(NEWS_HOLD_MS);
        continue;
      }
      let cursor: string | null = null;
      if (r.code === 0) {
        try {
          const page = JSON.parse(r.stdout);
          const first = Array.isArray(page?.events) ? page.events[0] : null;
          cursor = typeof first?.cursor === "string" ? first.cursor : null;
          if (!first) {
            backoff = 1_000;
            await deps.sleep(NEWS_HOLD_MS);
            continue;
          }
        } catch {}
      }
      if (!cursor) {
        confirmed = false;
        await deps.sleep(backoff);
        backoff = Math.min(NEWS_BACKOFF_MAX_MS, backoff * 2);
        continue;
      }
      backoff = 1_000;
      if (cursor === lastPointed) {
        // The model has not read the news it was pointed to: one pointer per unread head.
        await deps.sleep(NEWS_RECHECK_MS);
        continue;
      }
      if (dialogs > 0) continue;
      deliver(cursor);
    }
  };

  pi.on("session_start", async (event, ctx) => {
    ctxRef = ctx;
    ui = ctx?.mode === "tui";
    sessionId = sid(ctx);
    if (!ui) return;
    let file: string | undefined;
    try {
      file = ctx?.sessionManager?.getSessionFile?.() ?? undefined;
    } catch {}
    startReport = {
      hook_event_name: "session_start",
      source: event?.reason ?? "startup",
      transcript_path: file,
    };
    void report("session-start", startReport);
    if (!active) {
      active = true;
      void newsLoop();
    }
  });

  pi.on("session_shutdown", async () => {
    active = false;
    waiting = false;
    waitGen += 1;
    deps.stopRuns();
  });

  pi.registerCommand?.("herd-status", {
    description: "herd: the gate mode, open dialogs and pending news of this session",
    handler: async (_args: string, ctx: any) => {
      const text = `herd ${herdSession}: gate ${gateMode() ?? "invalid"}, dialogs ${dialogs}, pending news ${pendingNews}, last pointed ${lastPointed ?? "-"}, failed turn open ${failedOpen}, messages ${waiting ? "by hook" : "typed"}`;
      try {
        (ctx ?? ctxRef)?.ui?.notify?.(text, "info");
      } catch {}
    },
  });
}

/** The entry point Pi calls: herd's binary and its delivery from herd.json beside this file. */
export default function herdExtension(pi: PiLike): void {
  let file: string | null = null;
  try {
    file = fileURLToPath(import.meta.url);
  } catch {}
  const { exe, deliver } = file ? herdJsonBeside(file) : { exe: null, deliver: "keys" as const };
  install(pi, realDeps(exe), harnessIdOf(file), deliver);
}
