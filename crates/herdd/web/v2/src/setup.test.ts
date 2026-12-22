import { expect, test } from "bun:test";
import { CAPABILITIES, capability, fieldText, forgeOn, laneValue, newLane, PARTS, placeOf, SECTIONS, settingsEntries, setsOf, STATE_WORDS, stateOf, unapprovedKeys, type Docs } from "./setup_caps";
import { isRead, WHATS_NEW, WHATS_NEW_VERSION } from "./whatsnew";

const docs = (policy: object, approved: object = policy, profile: object = {}): Docs => ({
  "policy.toml": { live: policy, approved },
  "profile.toml": { live: profile, approved: profile },
  "rules.toml": { live: {}, approved: {} },
});

test("each capability is off, waits for the owner, or on", () => {
  const reviews = capability("reviews")!;
  expect(stateOf(reviews, docs({}))).toBe("off");
  expect(stateOf(reviews, docs({ reviews: { rounds: 2 } }, {}))).toBe("waits");
  expect(stateOf(reviews, docs({ reviews: {} }))).toBe("on");
  const lane = capability("lane")!;
  expect(stateOf(lane, docs({ lane: [{ name: "docs" }] }))).toBe("on");
  expect(stateOf(lane, docs({ lane: [] }))).toBe("off");
  const merge = capability("merge")!;
  expect(stateOf(merge, docs({ merge: { queue: [] } }))).toBe("off");
  expect(stateOf(merge, docs({ merge: { direct: ["example-org/app"] } }))).toBe("on");
  // A file herd hasn't handed out yet: off.
  expect(stateOf(capability("supervisor")!, {})).toBe("off");
  // On only in a change that isn't approved: not called the owner's, since an agent can write
  // the profile too.
  expect(STATE_WORDS.waits).toBe("not approved");
  expect(STATE_WORDS.waits).not.toContain("you");
});

test("the keys a change not yet approved sets otherwise are named apart from the form", () => {
  const dispatch = capability("dispatch")!;
  expect(unapprovedKeys(dispatch, docs({ dispatch: { max_workers: 50 } }, {}))).toEqual(["max_workers = 50"]);
  expect(unapprovedKeys(dispatch, docs({ dispatch: { max_workers: 2 } }, { dispatch: { max_workers: 2, max_workers_per_plan: 1 } }))).toEqual(["max_workers_per_plan taken out"]);
  expect(unapprovedKeys(dispatch, docs({ dispatch: { max_workers: 2 } }))).toEqual([]);
  // The form starts from the approved copy: the waiting value is not in it.
  expect(fieldText({}, "dispatch", dispatch.fields![0]!)).toBe("2");
});

test("GitHub is on with an account and owners, unless kind is none", () => {
  expect(forgeOn({ forge: { account: "me", owners: ["example-org"] } })).toBe(true);
  expect(forgeOn({ forge: { kind: "none", account: "me", owners: ["example-org"] } })).toBe(false);
  expect(forgeOn({ forge: { kind: "github", account: "", owners: ["example-org"] } })).toBe(false);
  expect(forgeOn({ forge: { kind: "github", account: "me", owners: [] } })).toBe(false);
  expect(forgeOn({})).toBe(false);
  expect(capability("intake")!.needs!(docs({}, {}, { forge: { kind: "none" } }))).toMatch(/Connect GitHub first/);
});

test("a form sends only the keys that change, and every key when it turns a table on", () => {
  const forge = capability("forge")!;
  const doc = { forge: { kind: "none", host: "github.com", account: "" } };
  expect(fieldText(doc, "forge", forge.fields![0]!)).toBe("none");
  expect(fieldText(doc, "forge", forge.fields![2]!)).toBe("");
  // An empty label is intake off: the form suggests one.
  expect(fieldText({ intake: { label: "" } }, "intake", capability("intake")!.fields![0]!)).toBe("herd");
  const sets = setsOf(forge, doc, { kind: "github", account: "me", owners: "example-org, me example-org", default_owner: "" });
  expect(sets).toEqual([
    { path: ["forge", "kind"], value: "github" },
    { path: ["forge", "account"], value: "me" },
    { path: ["forge", "owners"], value: ["example-org", "me"] },
  ]);
  expect(() => setsOf(forge, doc, { kind: "github", account: "", owners: "x" })).toThrow(/gh account/);
  const reviews = capability("reviews")!;
  expect(setsOf(reviews, {}, { rounds: "2" })).toEqual([{ path: ["reviews", "rounds"], value: 2 }]);
  expect(setsOf(reviews, { reviews: { rounds: 2 } }, { rounds: "2" })).toEqual([]);
  expect(() => setsOf(reviews, {}, { rounds: "0" })).toThrow(/from 1/);
  const breakers = capability("breakers")!;
  expect(setsOf(breakers, { breakers: { ci_rounds: 2, no_progress: 4, fix_rounds: 2, foreign_commits: true, red_base: true, out_of_scope: true } }, { ci_rounds: "3", no_progress: "4", fix_rounds: "2", foreign_commits: true, red_base: false, out_of_scope: true }))
    .toEqual([{ path: ["breakers", "ci_rounds"], value: 3 }, { path: ["breakers", "red_base"], value: false }]);
  const notices = capability("notices")!;
  expect(setsOf(notices, {}, { argv: '/home/user/bin/to-inbox "a b"' })).toEqual([{ path: ["notices", "argv"], value: ["/home/user/bin/to-inbox", "a b"] }]);
  expect(() => setsOf(notices, {}, { argv: "to-inbox" })).toThrow(/absolute path/);
  expect(() => setsOf(capability("deny")!, {}, { repos: "nope" })).toThrow(/owner\/name/);
});

test("a new lane from the form: its match, the tables of its style, auto-merge, its hours", () => {
  const f = { ...newLane(), name: "docs", match: "example-org/docs" };
  expect(laneValue(f, [])).toEqual({
    match: { repo: "example-org/docs" },
    dim: { "nudge.continue": "click" },
    dark: { "nudge.continue": "auto", "nudge.ci": "auto", "session.wake": "auto" },
    max_hours: 8, shadow: true,
  });
  const v = laneValue({ ...f, style: "hands_off", automerge: true, shadow: false, by: "all" }, [], ["nudge.continue", "nudge.ci", "pr.merge"]);
  expect(v).toEqual({ dim: { "nudge.continue": "click", "nudge.ci": "click" }, dark: { "nudge.continue": "auto", "nudge.ci": "auto", "pr.merge": "auto" }, max_hours: 8 });
  expect(() => laneValue(f, ["docs"])).toThrow(/already/);
  expect(() => laneValue({ ...f, name: "Docs Lane" }, [])).toThrow(/name/);
  // herd's rule for a lane's name: lower case letters, digits and -, no _.
  expect(() => laneValue({ ...f, name: "docs_site" }, [])).toThrow(/digits and -/);
  expect(laneValue({ ...f, name: "docs-site-2" }, []).max_hours).toBe(8);
  expect(() => laneValue({ ...f, name: "a".repeat(33) }, [])).toThrow(/name/);
  expect(() => laneValue({ ...f, match: "docs" }, [])).toThrow(/owner\/name/);
  expect(() => laneValue({ ...f, max_hours: "0" }, [])).toThrow(/1 to 168/);
});

test("examples name the lanes the file has", () => {
  const d = docs({ lane: [{ name: "docs" }, { name: "web app" }] });
  expect(capability("presets")!.example!(d)).toContain('lights = { docs = "dark", "web app" = "dark" }');
  expect(capability("presets")!.example!(docs({}))).toBeNull();
  expect(capability("budget")!.example!(d)).toContain("lanes = { docs = 5.0");
  expect(capability("budget")!.example!(docs({}))).not.toContain("lanes =");
  expect(Bun.TOML.parse(capability("grades")!.example!(d)!)).toEqual({ grades: { runs: 20, pass: 90, false_positives: 5, overrides: 10, audit: 50 } });
  for (const id of ["supervisor", "judge", "caps"]) expect(() => Bun.TOML.parse(capability(id)!.example!(d)!)).not.toThrow();
});

test("every capability has a unique id, a form or an example, and a known group", () => {
  const ids = CAPABILITIES.map(c => c.id);
  expect(new Set(ids).size).toBe(ids.length);
  for (const c of CAPABILITIES) expect(!!(c.fields || c.special || c.example)).toBe(true);
});

test("Settings' places: a section and a part from the hash; the command bar's entries", () => {
  expect(placeOf("#settings&s=auto&at=merging")).toEqual({ s: "auto", at: "merging" });
  expect(placeOf("#settings&s=start")).toEqual({ s: "start", at: null });
  expect(placeOf("#settings&s=nope")).toEqual({ s: "auto", at: null });
  expect(SECTIONS[0]![0]).toBe("start");
  const e = settingsEntries();
  expect(e.some(([h, l]) => h === "settings&s=start&at=setup-reviews" && /Review each ready head/.test(l))).toBe(true);
  expect(e.some(([h]) => h === "settings&s=auto&at=supervisor")).toBe(true);
  expect(e.filter(([h]) => h.startsWith("settings&s=auto&at=")).length).toBe(PARTS.auto!.length);
});

test("What's new is read per version, from herd's settings", () => {
  expect(WHATS_NEW.length).toBeGreaterThan(5);
  for (const n of WHATS_NEW) expect(n.href.startsWith("#")).toBe(true);
  expect(isRead({ whats_new: WHATS_NEW_VERSION })).toBe(true);
  expect(isRead({ whats_new: "older" })).toBe(false);
  expect(isRead(null)).toBe(false);
});
