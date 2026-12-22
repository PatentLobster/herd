// The frame's and the command bar's plain functions and the strip's maths.
//
//   bun test crates/herdd/web/v2/

import { describe, expect, test } from "bun:test";
import { bucketLeft, fuzzy, runs, stripWords } from "./shell";
import type { Board } from "./types";
import { inboxCount } from "./words";

describe("the six-hour strip", () => {
  test("consecutive buckets are one burst; repeats and order do not matter", () => {
    expect(runs([])).toEqual([]);
    expect(runs([3])).toEqual([[3, 1]]);
    expect(runs([0, 1, 2, 12, 70, 71])).toEqual([[0, 3], [12, 1], [70, 2]]);
    expect(runs([5, 4, 4, 6, 9])).toEqual([[4, 3], [9, 1]]);
  });
  test("a bucket sits at its middle, newest at the right", () => {
    expect(bucketLeft(0, 72)).toBeCloseTo(100 / 144);
    expect(bucketLeft(71, 72)).toBeCloseTo(100 - 100 / 144);
  });
  test("its words count replies, stretches of work and nudges", () => {
    const row = { session: "s_x", owner: [3, 40], agent: [1, 2, 3, 30], nudge: [50] };
    expect(stripWords(row, 72, 300)).toBe("Last 6 hours: 2 replies from you, working in 2 stretches (about 20 min), 1 nudge from herd.");
    expect(stripWords({ session: "s_x", owner: [], agent: [], nudge: [] }, 72, 300)).toBe("Last 6 hours: no reply from you, no turn.");
    expect(stripWords(undefined, 72, 300)).toMatch(/^No timeline/);
  });
});

describe("the command bar's match", () => {
  test("words, starts of words and letters in order, best first", () => {
    expect(fuzzy("", "anything")).toBe(0);
    expect(fuzzy("zz", "example-c")).toBeNull();
    const whole = fuzzy("example-c", "example-c Idle")!;
    const loose = fuzzy("exc", "example-c Idle")!;
    expect(whole).toBeGreaterThan(loose);
    expect(fuzzy("open pane", "Open example-c's pane")!).toBeGreaterThan(fuzzy("open pane", "example-c Idle · Examples › one beside two") ?? -1);
    expect(fuzzy("PAUSE", "Pause herd…")).not.toBeNull();
  });
});

describe("the frame's Home count", () => {
  test("needs you and the sessions that replied; notices never count", () => {
    const row = { key: "k", why: null, text: null, session: null, item: null, commands: [] };
    const b = { sections: { needs_you: [row, row], finished: [row], notices: [row, row, row], working: [], safe_to_close: [], stale: [], idle: [] } } as unknown as Board;
    expect(inboxCount(b)).toBe(3);
    expect(inboxCount(undefined)).toBe(0);
  });
});
