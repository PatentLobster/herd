// The Inbox's kinds and order, the notices' Mark seen rule, stories from events, the owner's
// diff and the merge runway's order (attention.ts).

import { expect, test } from "bun:test";
import { approveLabel, budgetWords, changedWords, localTimes, describe, eventCursor, fyiSeen, holdMade, inboxOf, itemBudgetWords, lineDiff, litSentence, needsHerdr, ownBlock, ownWords, runway, stories, capWho, sentence, supervisorWords, tokens, spawnItem, usd, why, yesText } from "./attention";
import type { Board, BoardRow, CmdFull, HerdEventFull, Pr, Session } from "./types";

const row = (o: Partial<BoardRow> & { key: string }): BoardRow => ({ why: null, text: null, session: null, item: null, commands: [], ...o });
const sess = (id: string, o: Partial<Session> = {}): Session => ({ id, harness: "claude", harness_session: null, role: "worker", name: id, plan: null, item: null, state: "live", status: "idle", blocked_kind: null, pane: null, where: null, perm: null, contract_via: null, resume: null, ...o });
const board = (needs: BoardRow[], finished: BoardRow[] = [], notices: BoardRow[] = []): Board => ({
  cursor: "e:10", profile: "p", paused: false, herdr: "connected", forge: "ok", web_session: true, plans: [], unseen: notices.length,
  sections: { needs_you: needs, notices, finished, working: [], safe_to_close: [], stale: [], idle: [] },
});

test("the Inbox's four kinds, in order: approvals, left for you, suggestions, replies", () => {
  const b = board([
    row({ key: "command:c1", why: "suggestion", commands: [{ id: "c1", kind: "nudge.continue", level: "suggest" }] }),
    row({ key: "event:m.e.5", why: "unconfirmed", text: "restored" }),
    row({ key: "command:c2", why: "suggestion", commands: [{ id: "c2", kind: "session.close", level: "click" }] }),
    row({ key: "session:s1", why: "blocked", session: { id: "s1" } }),
    row({ key: "command:c3", why: "suggestion", commands: [{ id: "c3", kind: "ack", level: null }] }),
  ], [row({ key: "session:s2", session: { id: "s2" } }), row({ key: "session:s3", session: { id: "s3" } })]);
  const sessions = [sess("s1", { status: "blocked", status_at: "2026-11-30T10:00:00Z" }), sess("s2", { status_at: "2026-11-30T10:30:00Z" }), sess("s3", { status_at: "2026-11-30T09:00:00Z" })];
  const ib = inboxOf(b, sessions, [], () => true, new Set());
  expect(ib.rows.map(x => x.key)).toEqual(["command:c2", "command:c3", "session:s1", "event:m.e.5", "command:c1", "session:s3", "session:s2"]);
  expect(ib.counts).toEqual({ approve: 2, left: 2, suggest: 1, reply: 2 });
  expect(ib.total).toBe(7);
  // A row of a hidden repository and a resolved one leave; hidden ones are counted apart.
  const ib2 = inboxOf(b, sessions, [], r => r.key !== "session:s1", new Set(["command:c1"]));
  expect(ib2.total).toBe(5);
  expect(ib2.hidden).toBe(1);
});

test("Mark seen never moves the inbox cursor past a row that needs a look", () => {
  expect(eventCursor("event:7f3a.ab12.1205")).toBe("ab12:1205");
  expect(eventCursor("command:c1")).toBeNull();
  const rows = [{ key: "event:m.ab12.1205" }];
  const notices = [{ key: "event:m.ab12.1211" }, { key: "event:m.ab12.1201" }];
  expect(fyiSeen(rows, notices)).toEqual({ cursor: "ab12:1201", keys: ["event:m.ab12.1201"], kept: 1 });
  expect(fyiSeen([], notices)).toEqual({ cursor: "ab12:1211", keys: ["event:m.ab12.1211", "event:m.ab12.1201"], kept: 0 });
});

test("a story per command, with the signal that led to it and what it waits on", () => {
  const ev = (seq: number, kind: string, o: Partial<HerdEventFull> = {}): HerdEventFull => ({ id: "m.e." + seq, cursor: "e:" + seq, ts: new Date(Date.UTC(2026, 10, 30, 10, seq)).toISOString(), kind, subject: {}, payload: {}, actor: { kind: "herdd", id: "" }, cause: null, ...o });
  const events = [
    ev(1, "signal.session.idle_stuck", { subject: { session: "s1" } }),
    ev(2, "cmd.decided", { cause: "c_1", payload: { command: "c_1", kind: "nudge.continue", status: "suggested", level: "click" } }),
    ev(3, "session.status", { subject: { session: "s1" }, payload: { status: "idle" } }),
    ev(4, "herdr.lost"),
  ];
  const c: CmdFull = { id: "c_1", kind: "nudge.continue", status: "suggested", level: "click", reason: "resting 20 minutes", result: null, class: "act", params: { session: "s1" }, actor: { kind: "herdd", id: "" }, channel: "internal", cause: "m.e.1", rendered: null, created_at: null, expires_at: null };
  const st = stories(events, new Map([["c_1", c]]), id => (id === "s1" ? "worker-1" : "x"));
  expect(st.map(s => s.key)).toEqual(["e:m.e.4", "c:c_1"]);
  const one = st[1]!;
  expect(one.title).toBe("Nudge worker-1 to go on");
  expect(one.ask).toBe(true);
  expect(one.chain.map(l => l.text)).toEqual(["session idle stuck", "filed at click", "waits for you"]);
  expect(one.text).toBe("herd asked at click, because resting 20 minutes. It waits for your approval.");
  expect(capWho("you")).toBe("You");
});

test("a review.start card says which head gets a reviewer and what yes does", () => {
  const c: CmdFull = { id: "c_2", kind: "review.start", status: "suggested", level: "suggest", reason: "level suggest: waiting for the owner", result: null, class: "act", params: { item: "demo/3b", sha: "abc1234def" }, actor: { kind: "herdd", id: "" }, channel: "internal", cause: null, rendered: null, created_at: null, expires_at: null };
  expect(describe(c, () => "")).toBe("Start a reviewer for demo/3b at abc1234");
  expect(yesText(c, null)).toBe("herd makes a worktree of the PR's branch with wt, opens a new pane there and starts a reviewer for abc1234, as herd pr-session does. herd does nothing if the head moved or a verdict came first. At suggest herd does not run it on its own: Do it now files your own request.");
  expect(ownBlock(c, () => undefined)).toBeNull();
  expect(needsHerdr(c.kind)).toBe(true);
  expect(approveLabel({ ...c, level: "click" })).toBe("Approve start");
});

test("a dispatch.next card says which worker starts, why, and what yes does", () => {
  const c: CmdFull = { id: "c_1", kind: "dispatch.next", status: "suggested", level: "suggest", reason: "level suggest: waiting for the owner", result: null, class: "act", params: { item: "demo/3b", harness: "claude", perm: "reviewed", why: "3a merged; 3b can start" }, actor: { kind: "herdd", id: "" }, channel: "internal", cause: null, rendered: null, created_at: null, expires_at: null };
  expect(describe(c, () => "")).toBe("Start a Claude worker for demo/3b");
  // The reason is herd's own line, not the level.
  expect(why(c)).toBe("3a merged; 3b can start");
  expect(yesText(c, null)).toBe("herd opens a new pane and starts the item's worker with permission mode reviewed, as herd spawn does. At suggest herd does not run it on its own: Do it now files your own request.");
  // At suggest the board can file the owner's own request; it needs herdr, as any start does.
  expect(ownBlock(c, () => undefined)).toBeNull();
  expect(needsHerdr(c.kind)).toBe(true);
  const click = { ...c, level: "click" };
  expect(approveLabel(click)).toBe("Approve start");
  expect(yesText(click, null)).toBe("herd opens a new pane and starts the item's worker with permission mode reviewed, as herd spawn does.");
  // Sent back because its level fell before herd acted: the card says that, after what made
  // the item ready. A nudge has no line of its own, so the reason is the whole of it.
  const fell = "its level fell from auto to click before herd acted: the away window that raised it has ended";
  expect(why({ ...click, reason: fell })).toBe("3a merged; 3b can start, and " + fell);
  expect(why({ kind: "nudge.continue", reason: fell, params: {} })).toBe(fell);
  expect(why({ kind: "nudge.continue", reason: "herd has no record of who approved this, so it waits for you", params: {} })).toBe("herd has no record of who approved this, so it waits for you");
  // Sent back by the worker limit, or held by a pause: that is what the card says.
  expect(why({ ...c, reason: "cap" })).toBe("the worker limit in policy.toml is reached; herd files it again when there is room");
  expect(why({ ...c, reason: "paused" })).toBe("paused");
  // Withdrawn or refused later, it still says why it was filed.
  expect(why({ ...c, status: "dismissed", reason: "superseded" })).toBe("3a merged; 3b can start");
  // Any other kind keeps its reason, and a level alone is no reason.
  expect(why({ ...c, kind: "session.start" })).toBeNull();
  // In a story: herd suggested it, because of the merge.
  const ev = (seq: number, kind: string, o: Partial<HerdEventFull> = {}): HerdEventFull => ({ id: "m.e." + seq, cursor: "e:" + seq, ts: new Date(Date.UTC(2026, 10, 30, 10, seq)).toISOString(), kind, subject: {}, payload: {}, actor: { kind: "herdd", id: "" }, cause: null, ...o });
  const st = stories([ev(1, "cmd.decided", { cause: "c_1", subject: { plan: "demo", item: "demo/3b" }, payload: { command: "c_1", kind: "dispatch.next", status: "suggested", level: "suggest" } })], new Map([["c_1", c]]), () => "");
  expect(st[0]!.title).toBe("Start a Claude worker for demo/3b");
  expect(st[0]!.text).toContain("because 3a merged; 3b can start");
});

test("the owner's diff of a profile file", () => {
  expect(lineDiff("a\nb\nc", "a\nb\nc")).toEqual([]);
  expect(lineDiff("a\nb\nc\nd\ne\nf", "a\nb\nc\nX\ne\nf", 1)).toEqual(["@@ line 3", " c", "-d", "+X", " e"]);
});

test("the merge runway: drafts out, fewest gates to go first", () => {
  const pr = (number: number, o: Partial<Pr>): Pr => ({ repo: "a/b", number, url: "", title: "", state: "open", draft: false, checks: { state: "success" }, mergeable: "yes", behind: false, review: "approved", threads: { unresolved: 0, counted: 0 }, item: null, session: null, ...o });
  const list = runway([pr(1, { checks: { state: "failure" }, review: "none" }), pr(2, { draft: true }), pr(3, {}), pr(4, { behind: true })]);
  expect(list.map(p => p.number)).toEqual([3, 4, 1]);
});

test("the supervisor in words: its mode, today's meter and a spent budget", () => {
  const s = { mode: "on_call" as "on_call" | "on_shift" | "off", configured: true, budget_usd: 2, max_wakes: 40, today: { wakes: 3, usd: 0.0412 }, stopped: false, decided: [] };
  expect(supervisorWords(s)).toBe("supervisor on call: 3 wakes, $0.04 of $2.00 today");
  expect(supervisorWords({ ...s, today: { wakes: 40, usd: 1.2 }, stopped: true })).toBe("supervisor on call: 40 wakes, $1.20 of $2.00 today, budget spent until midnight");
  expect(supervisorWords({ ...s, mode: "off", configured: false, budget_usd: null, max_wakes: null })).toBe("supervisor off, none set up in rules.toml");
  expect(describe({ kind: "supervisor.mode", params: { mode: "on_call" } }, n => String(n))).toBe("Put herd's supervisor on call");
  const ev = (payload: Record<string, unknown>): HerdEventFull => ({ id: "m.e.1", cursor: "e:1", ts: "2026-11-30T10:00:00.000Z", kind: "supervisor.decided", subject: { item: "demo/3c" }, payload, actor: { kind: "supervisor", id: "" }, cause: null });
  expect(sentence(ev({ signal: "ready_idle", decision: "act", text: "3c is ready", command: "herd spawn demo/3c" }), n => String(n))).toBe("herd's supervisor woke for idle ready work for demo/3c and chose act: 3c is ready (suggests herd spawn demo/3c).");
  expect(sentence(ev({ signal: "needs_user", decision: null, error: "timeout" }), n => String(n))).toBe("herd's supervisor gave no answer about a question (timeout).");
  // On shift: what herd filed for it, or why it filed nothing.
  expect(supervisorWords({ ...s, mode: "on_shift" })).toBe("supervisor on shift: 3 wakes, $0.04 of $2.00 today");
  // A switch with an end says when it ends and what comes then; the fuse says when it lets go.
  const until = new Date(2026, 11, 21, 7, 0).toISOString();
  const quiet = new Date(2026, 11, 21, 6, 20).toISOString();
  expect(supervisorWords({ ...s, mode: "on_shift", until, then: "on_call" })).toBe("supervisor on shift until 07:00, then on call: 3 wakes, $0.04 of $2.00 today");
  expect(supervisorWords({ ...s, tells_hour: 6, max_tells: 6, quiet_until: quiet })).toBe("supervisor on call: 3 wakes, $0.04 of $2.00 today, quiet until 06:20 after 6 cards this hour");
  expect(sentence(ev({ signal: "turn_done", decision: "silent" }), n => String(n))).toBe("herd's supervisor woke for a finished turn for demo/3c and chose silent.");
  const went: HerdEventFull = { id: "m.e.3", cursor: "e:3", ts: "2026-11-30T10:00:00.000Z", kind: "policy.loosened", subject: {}, payload: { what: "supervisor", detail: { mode: "on_shift", from: "on_call", until, then: "on_call" } }, actor: { kind: "owner", id: "" }, cause: null };
  expect(sentence(went, n => String(n))).toBe("herd's supervisor went on shift until 07:00, then on call.");
  expect(sentence(ev({ signal: "ready_idle", decision: "act", text: "hold it", filed: { kind: "lit.force", filed: true, status: "done" } }), n => String(n))).toBe("herd's supervisor woke for idle ready work for demo/3c and chose act: hold it (filed lit.force, done).");
  expect(sentence(ev({ signal: "ready_idle", decision: "act", text: "merge it", filed: { kind: "pr.merge", filed: false, reason: "not_allowed", message: "never pr.merge" } }), n => String(n))).toBe("herd's supervisor woke for idle ready work for demo/3c and chose act: merge it (herd did not file pr.merge: never pr.merge).");
  const fell: HerdEventFull = { id: "m.e.2", cursor: "e:2", ts: "2026-11-30T10:00:00.000Z", kind: "policy.tightened", subject: {}, payload: { what: "supervisor", detail: { mode: "on_call", from: "on_shift", why: "it reached today's budget" } }, actor: { kind: "herdd", id: "" }, cause: null };
  expect(sentence(fell, n => String(n))).toBe("herd's supervisor went back on call: it reached today's budget.");
  expect(describe({ kind: "supervisor.mode", params: { mode: "on_shift" } }, n => String(n))).toBe("Put herd's supervisor on shift");
});

test("costs read in dollars to the cent and tokens in short; a budget says where the lane stands", () => {
  expect([usd(0), usd(0.004), usd(0.85), usd(1.05), usd(12.345)]).toEqual(["$0.00", "under $0.01", "$0.85", "$1.05", "$12.35"]);
  expect([tokens(950), tokens(34_000), tokens(1_234_567), tokens(45_000_000)]).toEqual(["950", "34k", "1.2M", "45M"]);
  const lane = { lane: "docs", today_usd: 1.05, budget_usd: 1, state: "over" };
  expect(budgetWords(lane)).toBe("$1.05 of $1.00: new work waits until midnight");
  expect(budgetWords({ ...lane, today_usd: 0.85, state: "warn" })).toBe("$0.85 of $1.00: near the budget");
  expect(budgetWords({ ...lane, today_usd: 0.1, state: "ok" })).toBe("$0.10 of $1.00");
  expect(budgetWords({ ...lane, state: "unread" })).toBe("not counted yet: new work waits");
  expect(budgetWords({ ...lane, budget_usd: null, state: "ok" })).toBe("no budget");
});

test("herd's own calls say what their program did not report; an item's budget says where herd holds it", () => {
  expect(ownWords({ today_usd: 0.25 })).toBe("$0.25");
  expect(ownWords({ today_usd: 0.25, unknown_calls: 1 })).toBe("$0.25 and 1 call of unknown cost");
  expect(ownWords({ today_usd: 0, unknown_calls: 3 })).toBe("$0.00 and 3 calls of unknown cost");
  expect(itemBudgetWords({ hold_at_usd: null })).toBe("no budget");
  expect(itemBudgetWords({ hold_at_usd: 10, held: false })).toBe("holds at $10.00");
  expect(itemBudgetWords({ hold_at_usd: 20, held: true })).toBe("held: lift it on its panel · holds at $20.00");
  const h = { id: "budget", source: "budget", reason: "budget: demo/a spent $10.20 in all, past $10.00 at $10.00 [budget] per item", by: { kind: "herdd", id: "" }, at: "2026-12-20T07:00:00.000Z" };
  expect(holdMade(h, n => String(n))).toBe("herd, when the item spent another whole budget per item");
  expect(litSentence("policy.tightened", { what: "lit", detail: "demo/a", reason: h.reason, hold: h.id, source: "budget" })).toBe("demo/a was forced Lit by herd: " + h.reason + ".");
});

test("a take over's hold says who took the session over, and is not herd's", () => {
  const h = { id: "takeover:s_1", source: "takeover", reason: "w-3b is taken over (fixing the config)", by: { kind: "owner", id: "" }, at: "2026-11-28T07:00:00.000Z" };
  expect(holdMade(h, n => String(n))).toBe("you, by taking over its session");
  expect(holdMade({ ...h, by: { kind: "local", id: "" } }, n => String(n))).toBe("a shell on this machine, by taking over its session");
  expect(litSentence("policy.tightened", { what: "lit", detail: "demo/3b", reason: h.reason, hold: h.id, source: "takeover" })).toBe("demo/3b was forced Lit: w-3b is taken over (fixing the config).");
});

test("changedWords: names the fields herd changed, as the object herd sends", () => {
  expect(changedWords({ title: "x", repo: "a/b" })).toBe(": title, repo");
});
test("changedWords: says what a dependency event did", () => {
  expect(changedWords({ deps_add: ["checkout/3a"] })).toBe(": depends on checkout/3a now");
  expect(changedWords({ deps_remove: ["checkout/1"] })).toBe(": no longer depends on checkout/1");
});
test("changedWords: a list of field names reads the same, never as indexes", () => {
  expect(changedWords(["title"])).toBe(": title");
  expect(changedWords(null)).toBe("");
  expect(changedWords("title")).toBe("");
});

test("spawnItem: the item of a herd spawn line", () => {
  expect(spawnItem("herd spawn docs-refresh/4")).toBe("docs-refresh/4");
  expect(spawnItem("  herd spawn demo/3c ")).toBe("demo/3c");
});
test("spawnItem: nothing for any other line", () => {
  expect(spawnItem("herd spawn docs-refresh/4 --force")).toBeNull();
  expect(spawnItem("herd close docs-3")).toBeNull();
  expect(spawnItem("herd spawn ../x")).toBeNull();
  expect(spawnItem(null)).toBeNull();
});

test("localTimes: herd's ISO times read as a day and a clock here", () => {
  const iso = "2026-11-27T23:00:00.000Z";
  const now = Date.parse("2026-12-20T12:00:00Z");
  const t = localTimes(`lane docs did not open for its schedule's opening at ${iso}: herd is paused`, now);
  expect(t).not.toContain(iso);
  expect(t).toMatch(/opening at \d{1,2} Nov \d\d:\d\d: herd is paused$/);
  expect(localTimes("until 2026-12-20T12:00:00Z", now)).toMatch(/^until today \d\d:\d\d$/);
  expect(localTimes("no time here, PR #415", now)).toBe("no time here, PR #415");
});
