// The sandbox on the board: a lane whose sessions start without it says so on its switchboard
// row, and a start that kept a session in its sandbox says so in its result and on the
// session's panel.
//
//   bun test crates/herdd/web/v2/

import { expect, test } from "bun:test";
import { keptLine, resultSummary, sandboxStep, startSandboxWords } from "./attention";
import { laneSandboxWords } from "./lanes";
import type { CmdFull } from "./types";

test("a lane with sandbox = false says sandbox off; one that keeps its sandbox says nothing", () => {
  expect(laneSandboxWords({ sandbox: false })).toBe("sandbox off");
  expect(laneSandboxWords({})).toBe("");
  expect(laneSandboxWords({ sandbox: true })).toBe("");
});

const steps = (sandbox?: Record<string, unknown>) => ({
  session: "s_01JFA0Q8Z6T0V9W4K3M7N5P1B2", name: "demo-3b", pane: "w1:p2",
  steps: ["cwd", "render", ...(sandbox ? [{ sandbox }] : []), { pane: "w1:p2" }, "shell", "agent.start", "ready", "bound"],
});

test("a start's sandbox step: its lane and light, and whether herd kept the session in it", () => {
  expect(sandboxStep(steps({ lane: "docs", light: "dim" }))).toEqual({ lane: "docs", light: "dim", kept: false });
  expect(sandboxStep(steps({ lane: "docs", light: "dark", kept: true }))).toEqual({ lane: "docs", light: "dark", kept: true });
  expect(sandboxStep(steps())).toBeNull();
  expect(sandboxStep(null)).toBeNull();
  expect(sandboxStep({ steps: "bound" })).toBeNull();
  expect(startSandboxWords(steps({ lane: "docs", light: "dim" }))).toBe("in its sandbox (lane docs, dim)");
  expect(startSandboxWords(steps({ lane: "docs", light: "dark", kept: true }))).toBe("kept in its sandbox (lane docs, dark)");
  expect(startSandboxWords(steps())).toBe("");
});

test("a command's result says a done start ran in its sandbox, or was kept in it", () => {
  expect(resultSummary({ status: "done", result: steps({ lane: "docs", light: "dark", kept: true }) })).toBe("demo-3b · session N5P1B2 · pane w1:p2 · kept in its sandbox (lane docs, dark)");
  expect(resultSummary({ status: "done", result: steps({ lane: "docs", light: "dim" }) })).toMatch(/ · in its sandbox \(lane docs, dim\)$/);
  expect(resultSummary({ status: "done", result: steps() })).toBe("demo-3b · session N5P1B2 · pane w1:p2");
  // A start that failed after its sandbox step didn't run there.
  expect(resultSummary({ status: "failed", result: { ...steps({ lane: "docs", light: "dim" }), herdr: "agent_pane_busy" } })).toBe("demo-3b · session N5P1B2 · pane w1:p2");
});

const cmd = (kind: string, status: CmdFull["status"], result: Record<string, unknown> | null): Pick<CmdFull, "kind" | "status" | "result"> => ({ kind, status, result });

test("the panel's line: only when the session's latest start kept it in its sandbox", () => {
  const kept = cmd("session.restart", "done", steps({ lane: "docs", light: "dark", kept: true }));
  const line = "Kept in its sandbox: it started confined before, so herd started it in its sandbox again (lane docs, dark). Its restarts keep it there until it exits or you take it over.";
  // Newest first, as cmd.list gives them: a nudge after the restart changes nothing.
  expect(keptLine([cmd("nudge.continue", "done", null), kept, cmd("session.start", "done", steps({ lane: "docs", light: "dark" }))])).toBe(line);
  // A resume while it was lost is a session.start, and keeps it too.
  expect(keptLine([{ ...kept, kind: "session.start" }])).toBe(line);
  // Its latest start ran in its sandbox but wasn't kept, ran without one, or didn't end done.
  expect(keptLine([cmd("session.start", "done", steps({ lane: "docs", light: "dark" }))])).toBeNull();
  expect(keptLine([cmd("session.restart", "done", steps()), kept])).toBeNull();
  expect(keptLine([cmd("session.restart", "failed", steps({ lane: "docs", light: "dark", kept: true }))])).toBeNull();
  expect(keptLine([{ ...kept, status: "running", result: null }])).toBeNull();
  expect(keptLine([])).toBeNull();
});
