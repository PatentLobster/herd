// What the session panel says of the judge's latest answer (words.ts): every outcome named,
// with its reason, and what herd did when the judge gave no answer.
//
//   bun test crates/herdd/web/v2/

import { expect, test } from "bun:test";
import type { Judged } from "./types";
import { judgedLine } from "./words";

const NOW = Date.parse("2026-12-20T10:00:00Z");
const at = (minAgo: number) => new Date(NOW - minAgo * 60000).toISOString();
const j = (o: Partial<Judged>): Judged => ({ verdict: "done", reason: "", at: at(12), ...o });

test("each outcome is named with its reason", () => {
  expect(judgedLine(undefined, NOW)).toBeNull();
  expect(judgedLine(j({ verdict: "done", reason: "the draft PR is open" }), NOW)).toBe("herd's judge said done 12 min ago: the draft PR is open.");
  expect(judgedLine(j({ verdict: "continue", reason: "the tests are still to write" }), NOW)).toBe("herd's judge said continue 12 min ago: the tests are still to write.");
  expect(judgedLine(j({ verdict: "blocked", reason: "the tests need a database it can't reach." }), NOW)).toBe("herd's judge said blocked 12 min ago: the tests need a database it can't reach.");
  // needs_user keeps its Inbox row as well; the panel names it too.
  expect(judgedLine(j({ verdict: "needs_user", reason: "which database to use?", at: at(0) }), NOW)).toBe("herd's judge said needs you just now: which database to use?");
  expect(judgedLine(j({ verdict: "done", reason: "" }), NOW)).toBe("herd's judge said done 12 min ago.");
});

test("no answer says why, and that herd nudges as without a judge", () => {
  expect(judgedLine(j({ verdict: null, error: "timeout", reason: "killed after 30 s (timeout_s)" }), NOW))
    .toBe("herd's judge gave no answer 12 min ago (timeout): killed after 30 s (timeout_s). herd files its nudge as it would without a judge.");
});

test("a long reason is cut short and kept on one line", () => {
  const line = judgedLine(j({ verdict: "continue", reason: "a\nb " + "x".repeat(300) }), NOW)!;
  expect(line.startsWith("herd's judge said continue 12 min ago: a b xxx")).toBe(true);
  expect(line.endsWith("x…")).toBe(true);
  expect(line.length).toBeLessThan(220);
});
