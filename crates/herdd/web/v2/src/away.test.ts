// The away window's plain functions.
//
//   bun test crates/herdd/web/v2/

import { describe, expect, test } from "bun:test";
import { awayKinds, awayParams, defaultUntil, kindWords, nextLocal, plainKinds } from "./away";

const AWAY = { kinds: ["nudge.ci", "close.done"], new_work: ["dispatch.next"], max_hours: 16 };

describe("the away window", () => {
  test("the next local time is later today or tomorrow; a bad value is NaN", () => {
    const from = new Date(2026, 11, 6, 10, 30).getTime();
    expect(nextLocal("18:00", from)).toBe(new Date(2026, 11, 6, 18, 0).getTime());
    expect(nextLocal("09:00", from)).toBe(new Date(2026, 11, 7, 9, 0).getTime());
    expect(nextLocal("10:30", from)).toBe(new Date(2026, 11, 7, 10, 30).getTime());
    for (const bad of ["", "25:00", "12:60", "noon", "1830"]) expect(Number.isNaN(nextLocal(bad, from))).toBe(true);
  });
  test("params: [away] kinds, new work only when asked, level auto, within max_hours", () => {
    const now = new Date(2026, 11, 6, 10, 0).getTime();
    const p = awayParams("14:00", false, AWAY, now);
    expect(p).toEqual({ origin: "away", kinds: ["nudge.ci", "close.done"], level: "auto", expires_at: new Date(2026, 11, 6, 14, 0).toISOString() });
    expect(awayParams("14:00", true, AWAY, now).kinds).toEqual(["nudge.ci", "close.done", "dispatch.next"]);
    expect(() => awayParams("09:00", false, { ...AWAY, max_hours: 4 }, now)).toThrow(/at most 4 hours/);
    expect(() => awayParams("x", false, AWAY, now)).toThrow(/like 18:30/);
    expect(() => awayParams("14:00", false, null, now)).toThrow(/approved/);
    expect(() => awayParams("14:00", false, { kinds: [], new_work: [], max_hours: 8 }, now)).toThrow(/names no kinds/);
  });
  test("words", () => {
    expect(kindWords("nudge.ci")).toBe("CI nudges");
    expect(kindWords("merge")).toBe("merge");
    expect(plainKinds(["nudge.ci", "close.done", "session.wake"])).toBe("CI nudges, closing finished sessions and wakes");
    expect(plainKinds([])).toBe("Nothing");
    expect(awayKinds(AWAY, true)).toEqual(["nudge.ci", "close.done", "dispatch.next"]);
    expect(defaultUntil({ ...AWAY, max_hours: 2 }, new Date(2026, 11, 6, 10, 20).getTime())).toBe("12:00");
  });
});
