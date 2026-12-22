// The lanes' plain functions, and how the board words a lane.switch.
//
//   bun test crates/herdd/web/v2/

import { describe, expect, test } from "bun:test";
import { describe as describeCmd, resultSummary } from "./attention";
import { allLitParams, canTake, coverWords, defaultLaneUntil, gradeWords, laneItems, lanesNotLit, litSkipOffered, lightsWords, lightWords, nextOpeningWords, notLitWords, presetLengthWords, promoteStep, presetLights, presetNames, presetWord, raisesWords, scheduleWords, shadowLayerWords, shadowWords, skippedWords, startWords, switchedWords, switchParams } from "./lanes";
import type { Item, Lane, Policy } from "./types";

const lane = (over: Partial<Lane> = {}): Lane => ({ name: "docs", match: { repo: "example-org/docs" }, dim: { "nudge.ci": "click" }, dark: {}, max_hours: 4, light: "lit", ...over });

describe("the lanes", () => {
  test("a lane takes Lit always, dim or dark only when that table raises a kind", () => {
    const l = lane();
    expect(canTake(l, "lit")).toBe(true);
    expect(canTake(l, "dim")).toBe(true);
    expect(canTake(l, "dark")).toBe(false);
  });

  test("a notice that a lane meets the bar offers the owner's step, while it still applies", () => {
    const now = new Date(2026, 11, 6, 14, 20).getTime();
    const meets = { runs: 3, passed: 3, false_positives: 0, overrides: 0, standing: "meets" as const, why: "x", done: 3 };
    const docs = lane({ dark: { "nudge.continue": "auto" }, grade: meets });
    const step = promoteStep({ lane: "docs", light: "dark" }, [docs], now)!;
    // The same switch as herd lane docs dark --until 18:00: the default end, within max_hours.
    expect(step.label).toBe("Set docs Dark until 18:00");
    expect(step.params).toEqual({ lights: { docs: "dark" }, expires_at: new Date(2026, 11, 6, 18, 0).toISOString() });
    expect(step.title).toContain("herd lane docs dark --until 18:00");
    expect(step.title).toContain("It raises continue nudges to auto.");
    // Dim is lighter than dark: still offered.
    expect(promoteStep({ lane: "docs", light: "dark" }, [{ ...docs, light: "dim", until: new Date(now + 3600000).toISOString() }], now)).not.toBeNull();
    // Nothing to offer: no card, no such lane, a lane below the bar now, a light the lane
    // can't take, or a lane at that light already.
    expect(promoteStep(undefined, [docs], now)).toBeNull();
    expect(promoteStep({ lane: "infra", light: "dark" }, [docs], now)).toBeNull();
    expect(promoteStep({ lane: "docs", light: "dark" }, [{ ...docs, grade: { ...meets, standing: "below" } }], now)).toBeNull();
    expect(promoteStep({ lane: "docs", light: "dark" }, [{ ...docs, dark: {} }], now)).toBeNull();
    expect(promoteStep({ lane: "docs", light: "dark" }, [{ ...docs, light: "dark", until: new Date(now + 3600000).toISOString() }], now)).toBeNull();
    // A switch past its end reads Lit: offered again.
    expect(promoteStep({ lane: "docs", light: "dark" }, [{ ...docs, light: "dark", until: new Date(now - 60000).toISOString() }], now)).not.toBeNull();
    expect(promoteStep({ lane: "docs", light: "dark" }, null, now)).toBeNull();
  });

  test("params: an end for dim and dark, none when every lane is lit, the preset kept", () => {
    const now = new Date(2026, 11, 6, 22, 0).getTime();
    expect(switchParams({ docs: "dark" }, "07:00", now)).toEqual({ lights: { docs: "dark" }, expires_at: new Date(2026, 11, 7, 7, 0).toISOString() });
    expect(switchParams({ docs: "lit", infra: "lit" }, "07:00", now, "today")).toEqual({ lights: { docs: "lit", infra: "lit" }, preset: "today" });
    expect(switchParams({ docs: "dim", infra: "lit" }, "23:30", now, "night").preset).toBe("night");
    expect(() => switchParams({ docs: "dim" }, "soon", now)).toThrow(/like 07:00/);
    expect(() => switchParams({}, "07:00", now)).toThrow(/no lane/);
  });

  test("a preset is what policy.show gives, or null when policy.toml has none", () => {
    const p = { presets: { today: { docs: "lit" }, night: { docs: "dark" }, evening: { docs: "dim" } }, preset_lengths: { night: { until: "07:00" }, evening: { for: "3h" } } } as unknown as Policy;
    expect(presetLights(p, "today")).toEqual({ docs: "lit" });
    expect(presetLights(p, "night")).toEqual({ docs: "dark" });
    expect(presetLights(p, "recommended")).toBeNull();
    expect(presetLights(null, "today")).toBeNull();
    // Today first, then the owner's own by name; each with its length when it has one.
    expect(presetNames(p)).toEqual(["today", "evening", "night"]);
    expect(presetNames(null)).toEqual([]);
    expect(presetWord("today")).toBe("Today");
    expect(presetWord("late-night")).toBe("Late-night");
    expect(presetLengthWords(p, "night")).toBe("until 07:00");
    expect(presetLengthWords(p, "evening")).toBe("for 3h");
    expect(presetLengthWords(p, "today")).toBe("");
  });

  test("a later start: From starts it at the next such time, and the end comes after it", () => {
    const now = new Date(2026, 11, 6, 10, 0).getTime();
    expect(switchParams({ docs: "dark" }, "07:00", now, undefined, "22:00")).toEqual({
      lights: { docs: "dark" },
      starts_at: new Date(2026, 11, 6, 22, 0).toISOString(),
      expires_at: new Date(2026, 11, 7, 7, 0).toISOString(),
    });
    // Lit applies at once, whatever From says; a preset with a length of its own sends no end.
    expect(switchParams({ docs: "lit" }, "07:00", now, undefined, "22:00")).toEqual({ lights: { docs: "lit" } });
    expect(switchParams({ docs: "dark" }, "07:00", now, "evening", "", true)).toEqual({ lights: { docs: "dark" }, preset: "evening" });
    expect(switchParams({ docs: "dark" }, "07:00", now, "evening", "22:00", true)).toEqual({ lights: { docs: "dark" }, preset: "evening", starts_at: new Date(2026, 11, 6, 22, 0).toISOString() });
    expect(() => switchParams({ docs: "dark" }, "07:00", now, undefined, "late")).toThrow(/like 22:00/);
  });

  test("the switchboard: what each position raises, the items in a lane, its schedule and later start", () => {
    const l = lane({ dark: { "nudge.continue": "auto", "session.wake": "auto" } });
    expect(raisesWords(l, "lit")).toBe("the levels");
    expect(raisesWords(lane(), "dark")).toBe("nothing");
    expect(raisesWords(l, "dark")).toMatch(/ to auto, .* to auto$/);
    const item = (id: string, name: string | null, state = "todo") => ({ id, state, lane: { name, light: "lit", why: "" } }) as unknown as Item;
    expect(laneItems([item("demo/2", "docs"), item("demo/1", "docs"), item("demo/3", "docs", "done"), item("demo/4", "infra"), item("demo/5", null)], "docs").map(i => i.id)).toEqual(["demo/1", "demo/2"]);
    expect(laneItems(undefined, "docs")).toEqual([]);
    const s = { days: ["mon", "tue"], from: "22:00", until: "07:00", light: "dark" as const, timezone: "Europe/Paris" };
    expect(scheduleWords(s)).toBe("opens dark on mon, tue from 22:00 until 07:00 (Europe/Paris)");
    expect(scheduleWords({ ...s, timezone: null })).toBe("opens dark on mon, tue from 22:00 until 07:00");
    const next = new Date(2026, 11, 8, 22, 0).toISOString();
    expect(nextOpeningWords({ ...s, next })).toBe("next at 22:00 on Tue 8 Dec");
    // Lit, skip next: on a lane with a next opening that Lit would change.
    const sched = { ...l, schedule: { ...s, next } } as Lane;
    expect(litSkipOffered({ ...sched, light: "dark" })).toBe(true);
    expect(litSkipOffered({ ...sched, light: "lit" })).toBe(false);
    expect(litSkipOffered({ ...sched, light: "lit", start: { light: "dark", from: next, until: null, command: "c_1" } })).toBe(true);
    expect(litSkipOffered({ ...l, light: "dark", schedule: { ...s } } as Lane)).toBe(false);
    expect(litSkipOffered({ ...l, light: "dark" } as Lane)).toBe(false);
    expect(nextOpeningWords({ ...s, next, skipped: new Date(2026, 11, 7, 22, 0).toISOString() })).toBe("next at 22:00 on Tue 8 Dec · the opening at 22:00 on Mon 7 Dec is skipped");
    expect(startWords({ light: "dark", from: new Date(2026, 11, 6, 22, 0).toISOString(), until: new Date(2026, 11, 7, 7, 0).toISOString(), command: "c_1" })).toBe("turns dark at 22:00 until 07:00");
    expect(skippedWords({ lane: "docs", window: new Date(2026, 11, 6, 22, 0).toISOString() })).toBe("Lane docs won't open at 22:00.");
    expect(switchedWords({ lights: [{ lane: "docs", light: "dark", from: new Date(2026, 11, 6, 22, 0).toISOString(), until: new Date(2026, 11, 7, 7, 0).toISOString() }], starts_at: "x", revoked: [] })).toBe("Lane docs turns dark at 22:00 until 07:00.");
  });

  test("the banner: the lanes that aren't Lit, and All lit now turns every lane Lit", () => {
    const now = new Date(2026, 11, 6, 22, 0).getTime();
    const docs = lane({ light: "dark", until: new Date(2026, 11, 7, 7, 0).toISOString() });
    const infra = lane({ name: "infra", light: "dim", until: new Date(2026, 11, 7, 6, 0).toISOString() });
    const ranOut = lane({ name: "old", light: "dark", until: new Date(2026, 11, 6, 21, 0).toISOString() });
    expect(lanesNotLit([lane({ name: "lit" }), docs, ranOut], now)).toEqual([docs]);
    expect(lanesNotLit(undefined, now)).toEqual([]);
    expect(notLitWords([docs])).toBe("Lane docs is dark until 07:00.");
    expect(notLitWords([docs, infra])).toBe("2 lanes aren't Lit: docs dark until 07:00, infra dim until 06:00.");
    expect(allLitParams([docs, infra])).toEqual({ lights: { docs: "lit", infra: "lit" }, preset: "today" });
  });

  test("words", () => {
    expect(lightWords({ light: "lit", until: null })).toBe("lit");
    expect(lightWords({ light: "dark", until: new Date(2026, 11, 7, 7, 0).toISOString() })).toBe("dark until 07:00");
    expect(coverWords(lane())).toBe("repo example-org/docs");
    expect(coverWords(lane({ match: {} }))).toBe("every item");
    expect(lightsWords({ docs: "dark", infra: "lit" })).toBe("docs dark, infra lit");
    expect(switchedWords({ lights: [{ lane: "docs", light: "dark", until: new Date(2026, 11, 7, 7, 0).toISOString() }, { lane: "infra", light: "lit" }], revoked: [] })).toBe("Lane docs is dark until 07:00. Lane infra is lit.");
    expect(switchedWords(null)).toBe("Done.");
  });

  test("a lane's grades, its shadow, and the shadow layer of a trace", () => {
    expect(gradeWords(undefined)).toBe("");
    expect(gradeWords({ runs: 3, passed: 2, false_positives: 1, overrides: 0, standing: "below", why: "x", done: 3 })).toBe("3 runs · 2 passed · 1 false positive · 0 overrides · below the bar");
    expect(gradeWords({ runs: 1, passed: 1, false_positives: 0, overrides: 1, standing: "few", why: "x", done: 1 })).toBe("1 run · 1 passed · 0 false positives · 1 override · too few runs to grade");
    expect(gradeWords({ runs: 20, passed: 20, false_positives: 0, overrides: 0, standing: "meets", why: "x", done: 20 })).toMatch(/meets the bar$/);
    expect(gradeWords({ runs: 3, passed: 3, false_positives: 1, overrides: 0, reverts: 1, standing: "below", why: "x", done: 3 })).toBe("3 runs · 3 passed · 1 false positive (1 reverted) · 0 overrides · below the bar");
    expect(shadowWords(undefined)).toBe("");
    expect(shadowWords({ would_run: 4, approved: 1, dismissed: 2, waiting: 1 })).toBe("shadow: dark would have run 4 · you approved 1, dismissed 2 · 1 waits");
    expect(shadowLayerWords({ lane: "docs", level: "auto", run: true })).toBe("lane docs dark would give auto and run it by itself; nothing changed");
    expect(shadowLayerWords({ lane: "docs", level: "click", run: false })).toBe("lane docs dark would give click; nothing changed");
  });

  test("the default end fits the shortest lane, on the hour", () => {
    const now = new Date(2026, 11, 6, 10, 20).getTime();
    expect(defaultLaneUntil([lane(), lane({ name: "infra", max_hours: 2 })], now)).toBe("12:00");
    expect(defaultLaneUntil([lane({ max_hours: 12 })], now)).toBe("14:00");
  });

  test("a lane.switch on a card and in the log", () => {
    const end = new Date(2026, 11, 7, 7, 0).toISOString();
    const nameOf = (s: string) => s;
    expect(describeCmd({ kind: "lane.switch", params: { lights: { docs: "dark" }, expires_at: end } }, nameOf)).toBe("Switch lane docs to dark until 07:00");
    expect(describeCmd({ kind: "lane.switch", params: { lights: { docs: "dark", infra: "dim" }, expires_at: end, preset: "night" } }, nameOf)).toBe("Apply the preset night: docs dark, infra dim until 07:00");
    expect(describeCmd({ kind: "lane.switch", params: { lights: { docs: "lit", infra: "lit" } } }, nameOf)).toBe("Set lanes docs lit, infra lit");
    expect(resultSummary({ status: "done", result: { lights: [{ lane: "docs", light: "dark" }], revoked: [] } })).toBe("docs dark");
    expect(describeCmd({ kind: "lane.switch", params: { lights: { docs: "dark" }, starts_at: new Date(2026, 11, 6, 22, 0).toISOString(), expires_at: end } }, nameOf)).toBe("Switch lane docs to dark from 22:00 until 07:00");
    expect(describeCmd({ kind: "lane.skip", params: { lane: "docs" } }, nameOf)).toBe("Skip the next opening of lane docs");
  });
});
