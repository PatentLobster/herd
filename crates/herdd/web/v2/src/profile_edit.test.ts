// Editing the profile from Settings: the plain functions.
//
//   bun test crates/herdd/web/v2/

import { describe, expect, test } from "bun:test";
import { addableKinds, argvText, autoMerge, autoMergeWords, changeTag, changeWords, errorWords, isConflict, isRepo, lanesOf, levelChoices, lineNumbers, lineStart, mergeOf, outcomeWords, ownApplied, ownView, raises, scheduleValue, setLevel, splitAck, splitArgv, withRepo, writtenWords, type CheckResult } from "./profile_edit";

const KINDS = [
  { kind: "merge", default: "off", max: "click" },
  { kind: "pr.merge", default: "click", max: "auto" },
  { kind: "nudge.ci", default: "suggest", max: "auto" },
];
const DOC = {
  schema: 0,
  levels: { "pr.merge": "click" },
  merge: { queue: ["example-org/app"] },
  lane: [
    { name: "docs", dim: { "nudge.ci": "click" }, max_hours: 8, schedule: { days: ["mon"], from: "23:00", until: "07:00", light: "dark" } },
    { name: "app", dark: { "pr.merge": "auto" }, max_hours: 4, shadow: true, sandbox: false },
    { dim: {} },
  ],
};
const result = (over: Partial<CheckResult> = {}): CheckResult => ({ file: "policy.toml", base_hash: "a", hash: "b", class: "tighten", waits: false, changes: [{ what: ["x"], waits: false }], diff: "", diff_truncated: false, ...over });

describe("levels", () => {
  test("a kind takes the levels up to its ceiling; a lane's table only click and auto", () => {
    expect(levelChoices("click")).toEqual(["off", "observe", "suggest", "click"]);
    expect(levelChoices("auto", true)).toEqual(["click", "auto"]);
    expect(levelChoices("click", true)).toEqual(["click"]);
    expect(raises("click", "auto")).toBe(true);
    expect(raises("auto", "suggest")).toBe(false);
  });
  test("a kind the file leaves out has its compiled default", () => {
    expect(setLevel(DOC, KINDS[1]!)).toEqual({ level: "click", written: true });
    expect(setLevel(DOC, KINDS[2]!)).toEqual({ level: "suggest", written: false });
    expect(setLevel(null, KINDS[0]!)).toEqual({ level: "off", written: false });
  });
});

describe("lanes and merging", () => {
  test("the lanes as the file has them, auto-merge where dark sets pr.merge to auto", () => {
    const l = lanesOf(DOC);
    expect(l.map(x => x.name)).toEqual(["docs", "app"]);
    expect(l[0]!.sandbox).toBe(true);
    expect(l[1]!.sandbox).toBe(false);
    expect(l[1]!.shadow).toBe(true);
    expect(l[0]!.schedule).toEqual({ days: ["mon"], from: "23:00", until: "07:00", light: "dark" });
    expect(autoMerge(l[0]!)).toBe(false);
    expect(autoMerge(l[1]!)).toBe(true);
    expect(addableKinds(KINDS, l[0]!.dim).map(k => k.kind)).toEqual(["merge", "pr.merge"]);
    expect(lanesOf(null)).toEqual([]);
  });
  test("[merge] lists, and what auto-merge needs", () => {
    const m = mergeOf(DOC);
    expect(m).toEqual({ queue: ["example-org/app"], direct: [] });
    expect(autoMergeWords(m)).toContain("example-org/app (queue)");
    expect(autoMergeWords({ queue: [], direct: [] })).toContain("merges nowhere");
    expect(withRepo(m.queue, "example-org/docs", true)).toEqual(["example-org/app", "example-org/docs"]);
    expect(withRepo(["example-org/app"], "example-org/app", true)).toEqual(["example-org/app"]);
    expect(withRepo(["example-org/app"], "example-org/app", false)).toEqual([]);
    expect(isRepo("example-org/app")).toBe(true);
    expect(isRepo("app")).toBe(false);
    expect(isRepo("a/b/c")).toBe(false);
  });
  test("a schedule from the form", () => {
    expect(scheduleValue({ days: ["fri", "mon"], from: "23:00", until: "07:00", light: "dark", timezone: " Europe/Paris " })).toEqual({ days: ["mon", "fri"], from: "23:00", until: "07:00", light: "dark", timezone: "Europe/Paris" });
    expect(() => scheduleValue({ days: [], from: "23:00", until: "07:00", light: "dark", timezone: "" })).toThrow("day");
    expect(() => scheduleValue({ days: ["mon"], from: "25:00", until: "07:00", light: "dark", timezone: "" })).toThrow("times");
    expect(() => scheduleValue({ days: ["mon"], from: "23:00", until: "07:00", light: "lit", timezone: "" })).toThrow("dim or dark");
  });
});

describe("a program's words", () => {
  test("argv from a line and back", () => {
    expect(splitArgv("/home/user/bin/to-inbox --tag herd")).toEqual(["/home/user/bin/to-inbox", "--tag", "herd"]);
    expect(splitArgv(`/bin/post "a b" 'c d' e\\ f ""`)).toEqual(["/bin/post", "a b", "c d", "e f", ""]);
    expect(splitArgv("   ")).toEqual([]);
    expect(() => splitArgv(`/bin/x "open`)).toThrow("quote");
    const argv = ["/bin/post", "a b", "plain", ""];
    expect(splitArgv(argvText(argv))).toEqual(argv);
  });
});

describe("what herd says about a copy", () => {
  test("errors with their line and column", () => {
    expect(errorWords({ line: 3, column: 7, message: "expected `]`" })).toBe("Line 3, column 7: expected `]`");
    expect(errorWords({ line: 4, message: "unknown field", suggestion: "levels" })).toBe("Line 4: unknown field Did you mean levels?");
    expect(errorWords({ key: "lane[0].dark", message: "x" })).toBe("lane[0].dark: x");
  });
  test("a dry run says whether it applies at once or waits", () => {
    expect(outcomeWords(result())).toContain("Applies at once");
    expect(outcomeWords(result({ class: "free" }))).toContain("changes nothing herd decides with");
    expect(outcomeWords(result({ class: "guarded", waits: true, changes: [{ what: ["a"], waits: true, loosens: true }, { what: ["b"], waits: true, loosens: false }] }))).toContain("1 of 2 changes loosen, and the rest wait with them");
    expect(outcomeWords(result({ class: "guarded", waits: true }))).toContain("Waits for your approval");
    expect(outcomeWords(result({ errors: [{ message: "x" }] }))).toContain("nothing is written");
    expect(outcomeWords(result({ changed: false, class: "unchanged", changes: [] }))).toContain("No change");
    expect(changeWords({ what: ["raises pr.merge to auto", "adds [reviews]."], waits: true })).toBe("Raises pr.merge to auto; adds [reviews].");
  });
  test("what a write did", () => {
    expect(writtenWords(result({ written: true, applied: true }))).toContain("herd runs on it now");
    expect(writtenWords(result({ written: true, applied: false, ack: "c_1" }))).toContain("waits for your approval");
    expect(writtenWords(result({ written: false }))).toContain("nothing to write");
    // The owner's change applied at once; a change that was already waiting still waits.
    const own = result({ written: true, applied: false, ack: "c_2", yours: { ...result(), applied: true } });
    expect(ownApplied(own)).toBe(true);
    expect(writtenWords(own)).toBe("Saved policy.toml. herd runs on your change now; a change that was already waiting in it still waits for your approval.");
  });
  test("a change in a file that waits never says it applies at once", () => {
    expect(changeTag({ what: ["a"], waits: false, loosens: false })).toBe("applies at once");
    expect(changeTag({ what: ["a"], waits: true, loosens: true })).toBe("waits for approval");
    expect(changeTag({ what: ["a"], waits: true, loosens: false })).toBe("waits with the rest of the file");
  });
  test("the owner's change is shown apart from what already waits, never as theirs", () => {
    const whole = result({ class: "guarded", waits: true, changes: [{ what: ["lane docs: dark no longer raises pr.merge"], waits: true, loosens: false }, { what: ["adds example-org/app to merge.direct"], waits: true, loosens: true }] });
    const yours = { class: "tighten", waits: false, changes: [{ what: ["lane docs: dark no longer raises pr.merge"], waits: false, loosens: false }], diff: "", diff_truncated: false };
    const already = { class: "guarded", waits: true, changes: [{ what: ["adds example-org/app to merge.direct"], waits: true, loosens: true }], diff: "", diff_truncated: false };
    const r = { ...whole, yours, already_waiting: already };
    expect(ownView(r).waits).toBe(false);
    expect(ownView(r).changes).toEqual(yours.changes);
    expect(ownView(whole)).toBe(whole);
    const files = [{ file: "policy.toml", summary: ["the whole file"] }, { file: "rules.toml", summary: "adds a rule" }];
    // Scenario A: the owner's tightening applied; the agent's change in the same file, and
    // another file, are already waiting, not from this save.
    expect(splitAck({ ...r, written: true, yours: { ...yours, applied: true } }, files)).toEqual({
      mine: null,
      already: [{ file: "policy.toml", what: "Adds example-org/app to merge.direct." }, { file: "rules.toml", what: "adds a rule" }],
    });
    // Scenario B: the owner's own change waits; the other file was already waiting.
    const on = result({ class: "guarded", waits: true, written: true, applied: false, yours: { ...yours, class: "guarded", waits: true, applied: false }, already_waiting: null });
    expect(splitAck(on, files)).toEqual({ mine: "policy.toml", already: [{ file: "rules.toml", what: "adds a rule" }] });
    // Both in one file: the owner's change, and the rest named apart.
    expect(splitAck({ ...on, already_waiting: already }, files.slice(0, 1))).toEqual({ mine: "policy.toml", already: [{ file: "policy.toml", what: "Adds example-org/app to merge.direct." }] });
  });
  test("a conflict is a precondition with reason changed", () => {
    expect(isConflict({ code: "precondition", detail: { reason: "changed" } })).toBe(true);
    expect(isConflict({ code: "precondition", detail: { reason: "confirm" } })).toBe(false);
    expect(isConflict(null)).toBe(false);
  });
  test("line numbers and where a line starts", () => {
    expect(lineNumbers("a\nb\nc")).toBe("1\n2\n3");
    expect(lineNumbers("")).toBe("1");
    expect(lineStart("a\nbb\nc", 3)).toBe(5);
    expect(lineStart("a", 9)).toBe(1);
  });
});
