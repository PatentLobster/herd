// An in-memory stand-in for herdd's web API, for working on the board without herd or herdr.
// server.ts serves it over HTTP; contract.test.ts compares its answers with recorded real ones.
//
// The shapes follow herdd's (wire.md sections 6 to 8 and the recordings in recorded/). State
// lives in memory and changes: approving and dismissing move commands, submitting files
// commands and events, a reply waits while its pane works, pause and resume work, and with a
// tick the sessions change status on their own. Every change appends the event herdd would
// append, which the server pushes on the SSE stream.

import { readFileSync, readdirSync, statSync, existsSync } from "node:fs";
import { join, resolve, relative } from "node:path";
import { createHash } from "node:crypto";
import { DATA, ACK_FILES, PANE_LABELS } from "./sample-data.js";
import { libraryList, libraryGet, libraryComment, cleanComment, createComments, createThumbs, SAMPLE_STORE, type ThumbMode } from "./library.ts";
// Board v2's layout maths: the mock keeps each tab's pane rectangles and derives herdr's split
// tree, its splits and the changes a move, swap or resize makes from them.
import type { Hold } from "../v2/src/types.ts";
import { treeOf, rects as treeRects, cut, swap as swapLeaves, insertBeside, type Node as TreeNode } from "../v2/src/layout.ts";

export const SCENARIOS: Record<string, string> = {
  default: "the mock's sample data: three plans, a permission prompt, a plan dialog, a herd ask question, a restored and an unmanaged agent, profile changes waiting with diffs",
  empty: "a fresh install: no sessions, herdr off, only the first profile acknowledgement",
  paused: "the sample data while herd is paused, with a reason",
  "herdr-lost": "the sample data while herdr cannot be reached",
  inbox: "board v2's Home and Activity: the sample data with two agents that replied, commands at every status (held, failed, refused, unknown, dismissed, expired, observed) and about 270 more events",
  busy: "many workspaces, tabs and panes (about 40 sessions) for layout work",
  bare: "the sample data with a bare profile, as a new owner has it: no lane, no [merge], [reviews] or [cleanup], GitHub off, no supervisor, nothing waiting",
};

const PROFILE_DIR = resolve(import.meta.dir, "../../../../profiles/example");

// ------------------------------------------------------------------ small helpers

const clone = <T>(v: T): T => JSON.parse(JSON.stringify(v));
const iso = (ms: number) => new Date(ms).toISOString();
const sha = (s: string) => "sha256:" + createHash("sha256").update(s).digest("hex");
const ISO_RE = /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?Z$/;

/** Moves every timestamp in v by delta ms, so the sample data reads as "just now". */
function shiftTimes(v: any, delta: number): any {
  if (typeof v === "string") return ISO_RE.test(v) ? iso(Date.parse(v) + delta) : v;
  if (Array.isArray(v)) return v.map(x => shiftTimes(x, delta));
  if (v && typeof v === "object") { const o: any = {}; for (const [k, x] of Object.entries(v)) o[k] = shiftTimes(x, delta); return o; }
  return v;
}

/** A small seeded random source, so a scenario plays out the same way every time. */
function rng(seed: number) {
  let a = seed >>> 0;
  return () => { a = (a + 0x6d2b79f5) >>> 0; let t = a; t = Math.imul(t ^ (t >>> 15), t | 1); t ^= t + Math.imul(t ^ (t >>> 7), t | 61); return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
}

const B32 = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";
function ulid(ms: number, rand: () => number) {
  let t = "", m = ms;
  for (let i = 0; i < 10; i++) { t = B32[m % 32] + t; m = Math.floor(m / 32); }
  let r = "";
  for (let i = 0; i < 16; i++) r += B32[Math.floor(rand() * 32)];
  return t + r;
}

export class WireError extends Error {
  constructor(public code: string, message: string, public detail?: Record<string, unknown>, public next?: string) { super(message); }
  body() {
    const b: any = { code: this.code, message: this.message };
    if (this.detail) b.detail = this.detail;
    if (this.next) b.next = this.next;
    return b;
  }
}
const E = (code: string, message: string, detail?: Record<string, unknown>, next?: string) => new WireError(code, message, detail, next);

// ------------------------------------------------------------------ the model

/** An open live view (GET /api/term/<session>): the session it shows, whether it has the
 * keyboard, and its stream. The picture is the session's last words as a terminal, with a
 * prompt line that shows what the owner types. */
interface View { session: string; control: boolean; typed: string; drawn: string; push: (kind: string, data: any) => void; timer: ReturnType<typeof setInterval> }

type Json = any;
interface Sess {
  id: string; harness: string; harness_session: string | null; role: string | null; name: string | null;
  plan: string | null; item: string | null; state: string; status: string; blocked_kind: string | null;
  blocked_text: string | null; pane: string | null; perm: string | null; contract_via: string | null;
  status_at: string | null; created_at: string | null; last_milestone_at: string | null; model: string | null;
  last_turn_at: string | null; composer_dirty: boolean; restored: boolean; has_news: boolean; unavailable: Record<string, string>;
  snip: string; turnDone: boolean;
  /** Its guard while it is not free; `back_to` (never sent) is the mode a hand back restores. */
  guard?: { mode: string; by: Json; since: string; reason?: string; back_to: string } | null;
  /** The judge's latest answer about it, as sessions.list carries it (`judged`). */
  judged?: Json;
}
interface Cmd {
  id: string; kind: string; class: string; params: Json; actor: Json; channel: string; cause: string | null;
  status: string; level: string | null; reason: string | null; rendered: string | null; created_at: string;
  expires_at: string | null; result: Json;
  // Kept for the mock's own use, never sent: the ack's files, the trace of a leveled kind.
  diffs?: Json[]; held?: boolean;
  /** An ack filed for a change the owner saved from Settings (profile.write, profile.set). */
  boardEdit?: boolean;
  /** Parked by the hold that began at this time (a take over). */
  parked?: string;
}
interface Pane { pane: string; x: number; y: number; w: number; h: number; focused: boolean; session: string | null; agent: string | null; label: string | null }
interface Tab { id: string; label: string; panes: Pane[]; zoomed?: boolean }
interface Ws { id: string; label: string; tabs: Tab[] }

const LEVEL_KINDS = ["close.done", "dispatch.next", "merge", "nudge.ci", "nudge.comments", "nudge.conflict", "nudge.continue", "nudge.report", "pr_session.start", "review.start", "session.close", "session.restart", "session.start", "session.wake", "worktree.remove"];
const COMPILED: Record<string, string> = { "close.done": "suggest", "dispatch.next": "suggest", merge: "off", "nudge.ci": "suggest", "nudge.comments": "suggest", "nudge.conflict": "suggest", "nudge.continue": "suggest", "nudge.report": "suggest", "pr_session.start": "click", "review.start": "suggest", "session.close": "click", "session.restart": "suggest", "session.start": "click", "session.wake": "click", "worktree.remove": "suggest" };
const CLASS: Record<string, string> = {
  "plan.register": "record", "plan.import": "record", "item.create": "record", "item.set": "record", "item.milestone": "record", "item.report": "record", "item.verdict": "record",
  "item.done": "record", "item.close": "record", "item.reopen": "record", "message.post": "record", "session.finish": "record", "facts.refresh": "record",
  "policy.pause": "tighten", "grant.revoke": "tighten", "grant.create": "loosen", "policy.resume": "loosen", ack: "loosen",
  "lit.force": "tighten", "lit.clear": "loosen", "lane.switch": "loosen", "lane.skip": "tighten",
  "session.take_over": "tighten", "session.hand_back": "loosen", "session.guard": "loosen", "supervisor.mode": "loosen",
  "session.adopt": "loosen",
};
/** The roles session.adopt may give an agent of each harness: those among planner, worker and
 * desk its manifest lists (harness.md). */
const ADOPT_ROLES: Record<string, string[]> = { claude: ["planner", "worker", "desk"], codex: ["worker"], cursor: ["worker"], pi: ["worker"] };
/** The statuses a command ends in. */
const ENDED = new Set(["done", "failed", "refused", "unknown", "dismissed", "expired", "observed"]);
/** The kinds that type into a session's pane: refused `held` while the owner holds it. */
const TYPING_KINDS = new Set(["pane.reply", "session.wake", "session.restart", "session.close", "nudge.continue", "nudge.report", "nudge.ci", "nudge.conflict", "nudge.comments"]);
/** The lanes of the mock's policy.toml (profile.md section 3, "Lanes"): the items of the docs
 * repository, and an infrastructure lane no item is in, which has no dark table and says
 * `sandbox = false`. A switch of a lane is a grant of origin lane. */
const LANES = [
  { name: "docs", match: { repo: "acme/docs-site" } as Record<string, string>, dim: { "nudge.continue": "click" } as Record<string, string>, dark: { "nudge.continue": "auto", "session.wake": "auto" } as Record<string, string>, max_hours: 8 },
  { name: "infra", match: { repo: "acme/infra-live" } as Record<string, string>, dim: { "nudge.ci": "click" } as Record<string, string>, dark: {} as Record<string, string>, max_hours: 4, sandbox: false },
];
/** The mock's [grades] (profile.md section 3, "[grades]"), each lane's grade, and the docs
 * lane in shadow. */
const GRADES_BAR = { runs: 20, pass: 90, false_positives: 5, overrides: 10, audit: 50, window: 30 };
const LANE_GRADES: Record<string, Json> = {
  docs: { runs: 22, passed: 21, false_positives: 0, overrides: 1, standing: "meets", done: 41, why: "lane docs meets the bar over its last 22 runs: independent review passed 21 (95%), 0 false positives (0%), 1 override (4%)" },
  infra: { runs: 4, passed: 3, false_positives: 0, overrides: 1, standing: "few", done: 6, why: "lane infra has 4 graded runs; herd grades a lane from 20" },
};
const LANE_SHADOW: Record<string, Json> = { docs: { would_run: 6, approved: 4, dismissed: 1, waiting: 1 } };
/** The docs lane's schedule: weeknights dark from 22:00 until 07:00, this computer's time. */
const DOCS_SCHEDULE = { days: ["mon", "tue", "wed", "thu", "fri"], from: "22:00", until: "07:00", light: "dark" };
/** The part of the mock's policy.toml the sample's own copy leaves out: [merge], [reviews] and
 * the lanes, as policy.show's lanes have them. */
const POLICY_TAIL = `
[merge]                                  # where herd may merge a pull request
queue = ["acme/docs-site"]

[reviews]                                # herd starts a reviewer for each ready head
rounds = 2

[[lane]]
name = "docs"
match = { repo = "acme/docs-site" }
dim = { "nudge.continue" = "click" }
dark = { "nudge.continue" = "auto", "session.wake" = "auto" }
max_hours = 8
shadow = true
schedule = { days = ["mon", "tue", "wed", "thu", "fri"], from = "22:00", until = "07:00", light = "dark" }

[[lane]]
name = "infra"
match = { repo = "acme/infra-live" }
dim = { "nudge.ci" = "click" }
max_hours = 4
sandbox = false
`;
/** The bare scenario's policy.toml after [away]: the example's guard rails, and no lane,
 * [merge], [reviews] or [cleanup]. */
const BARE_POLICY_TAIL = `
[caps]
"nudge.continue" = { per_session = 2 }

[hard_stops]
paths = ["AGENTS.md", "CLAUDE.md", ".claude/**", ".github/**"]
`;
/** The bare scenario's [forge]: off. */
const BARE_FORGE = `
[forge]
kind = "none"
`;
/** The mock's profile.toml, as profile.read hands it out. */
const PROFILE_TOML = `# Who you are and where things are (profile.md section 2).
schema = 0
name = "work"

[notices]                                # each notice given to a program of yours
argv = []
`;
/** The mock's [presets]: the light each names; a lane a preset doesn't name is lit. Night
 * lasts until 07:00 by itself. */
const PRESETS: Record<string, Record<string, string>> = { recommended: { docs: "dim" }, night: { docs: "dark", infra: "dim" } };
const PRESET_LENGTHS: Record<string, Json> = { night: { until: "07:00" } };
/** The next local `hh:mm` after `from` on one of `days` (mon first). */
function nextAt(hhmm: string, days: string[], from: number): number {
  const [h, m] = hhmm.split(":").map(Number);
  const d = new Date(from);
  d.setHours(h!, m!, 0, 0);
  for (let i = 0; i < 9; i++) {
    const day = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"][d.getDay()]!;
    if (d.getTime() > from && days.includes(day)) return d.getTime();
    d.setDate(d.getDate() + 1);
  }
  return NaN;
}
/** What each preset gives every lane, as policy.show sends it; today is every lane lit. */
const presetLights = () => Object.fromEntries([["today", {}], ...Object.entries(PRESETS)].map(([name, set]) => [name, Object.fromEntries(LANES.map(l => [l.name, (set as Record<string, string>)[l.name] || "lit"]))]));
const INPUT_KIND: Record<string, string> = { pr_merged: "pr", commit_on_default: "direct", report_accepted: "research", manual: "task" };
for (const k of [...LEVEL_KINDS, "rule.exec", "pane.focus", "pane.reply", "pane.answer", "pane.move", "pane.swap", "pane.resize"]) CLASS[k] ??= "act";
// herd's merge is pr.merge (the sample's level table still names it merge).
CLASS["pr.merge"] = "act";
/** The owner's records and the merge the parity screens send, answered by paritySubmit. */
const PARITY_KINDS = new Set(["plan.register", "item.create", "item.set", "facts.refresh", "item.verdict", "pr.merge"]);
const LAYOUT_KINDS = new Set(["pane.move", "pane.swap", "pane.resize"]);
/** Every tab's area, in cells. */
const AREA = { x: 0, y: 0, w: 200, h: 50 };
const FORGE_KINDS = new Set(["nudge.ci", "nudge.conflict", "nudge.comments"]);
const ITEM_STATES = ["blocked", "closed", "done", "draft", "ready", "running", "todo"];

export interface MockOptions {
  scenario?: string;
  /** Milliseconds between status changes on the Floor; 0 turns them off. */
  tickMs?: number;
  /** Delay before a running command finishes, in ms. */
  actMs?: number;
  seed?: number;
  /** The store the Library reads (default dev/sample-store); null: no artifacts store in use. */
  libraryRoot?: string | null;
  /** The page previews: "sample" (default: the pictures in dev/sample-thumbs), "making" (each
   *  page is made for a moment first) or "failed" (no browser). */
  thumbs?: ThumbMode;
  /** Where pages are served: the dev server's content host (a function when the port is not
   * known yet). */
  contentOrigin?: string | (() => string);
  /** How long a burst of comments waits for quiet before it counts as sent, in ms (herdd's
   *  default is 30 s; the mock's is 8 s). */
  commentQuietMs?: number;
}

export type Listener = (ev: Json) => void;

/** Who calls: the board is always the owner on the web; a test can ask as someone else. */
export interface Caller { kind: string; channel: string }
const OWNER_WEB: Caller = { kind: "owner", channel: "web" };

export function createMock(opts: MockOptions = {}) {
  const scenario = opts.scenario || "default";
  if (!SCENARIOS[scenario]) throw new Error(`unknown scenario ${scenario}: one of ${Object.keys(SCENARIOS).join(", ")}`);
  const actMs = opts.actMs ?? 900;
  /** The bare profile: the files say only what a new owner's do. */
  const bare = scenario === "bare";
  const rand = rng(opts.seed ?? 7);
  const timers = new Set<ReturnType<typeof setTimeout>>();
  const later = (ms: number, fn: () => void) => { const t = setTimeout(() => { timers.delete(t); fn(); }, ms); timers.add(t); };
  const listeners = new Set<Listener>();
  const views = new Map<string, View>();

  const D0 = (DATA as any).D;
  const delta = Date.now() - Date.parse(D0.now);
  const D = shiftTimes(clone(D0), delta);
  const SNIP: Record<string, string> = clone((DATA as any).SNIP);

  const st = {
    machine: "7f3a9c21",
    // A new epoch per mock: switching scenarios looks like a new event log to the page.
    epoch: Math.floor(rand() * 0xffffffff).toString(16).padStart(8, "0"),
    profile: "work",
    seq: 0,
    oldest: 1,
    events: [] as Json[],
    inbox: 0,
    paused: false,
    herdr: "connected" as "connected" | "unreachable" | "off",
    sessions: new Map<string, Sess>(),
    commands: new Map<string, Cmd>(),
    items: new Map<string, Json>(),
    // This machine's board settings (herdd keeps them in HERD_HOME/state/board-settings.json).
    hidden: [] as string[],
    // Board v2's Floor preferences, in the same file.
    floor: { group: null, sort: null, layout: null, order: [], pins: [], views: [] } as Json,
    /** What the owner has read or hidden (settings `seen`). */
    seen: { whats_new: null, setup_hidden: false } as Json,
    plans: [] as Json[],
    reports: new Map<string, Json[]>(),
    layout: [] as Ws[],
    grants: [] as Json[],
    /** The holds of each item forced Lit, oldest first: an item is forced Lit while it has
     * at least one. */
    lit: new Map<string, Hold[]>(),
    levels: { ...COMPILED } as Record<string, string>,
    caps: {} as Record<string, number>,
    pending: [] as Json[],
    paneSeq: 0,
    // The live text of each profile file an ack lists: what ack.file hands out and an edit's
    // base_hash must match.
    files: new Map<string, string>(),
    // herd's supervisor: the mock's rules.toml has one; the sample puts it on call.
    supervisor: { mode: "off" as "off" | "on_call" | "on_shift", configured: true, budget_usd: 2, max_wakes: 40, wakes: 0, usd: 0, until: null as string | null, then: null as string | null },
    // The `[backpressure]` number of the mock's policy.toml (null: no table). The sample's
    // queue is under it; /dev/backpressure/<n> changes it.
    backpressure: 5 as number | null,
    // What lane docs spent today against its `[budget]` of $5.00, in dollars; /dev/budget/over
    // puts it past the budget.
    docsSpent: 3.1,
    // The later starts that wait, by lane (`policy_state` rows `start:<lane>`).
    starts: new Map<string, Json>(),
    // The docs schedule's openings the owner skipped, by start in ms.
    skipped: [] as number[],
  };
  const now = () => iso(Date.now());

  // What policy.toml [away] allows, as the example profile has it (profile.md section 3).
  const AWAY = { kinds: ["nudge.ci", "nudge.conflict", "nudge.comments", "nudge.continue", "close.done", "session.wake"], new_work: ["dispatch.next"], max_hours: 16 };
  /** The live grants: not revoked and not expired (expiry appends no event). */
  const liveGrants = () => st.grants.filter(g => !g.revoked_at && Date.parse(g.expires_at) > Date.now());
  /** An item's lane: the first in file order that matches it. */
  const laneOfItem = (i: Json) => LANES.find(l => (!l.match.repo || l.match.repo === i.repo) && (!l.match.plan || l.match.plan === i.plan) && (!l.match.kind || l.match.kind === INPUT_KIND[i.done_rule]));
  /** The switch that sets a lane's light: its darkest live one. */
  const switchOf = (lane: string) => liveGrants().filter(g => g.origin === "lane" && g.lane === lane).sort((a, b) => (a.light === "dark" ? 1 : 0) - (b.light === "dark" ? 1 : 0)).pop();
  /** An item's `lane` as herdd sends it: its lane, its light and why. */
  function itemLane(i: Json): Json {
    const lane = laneOfItem(i);
    const holds = st.lit.get(i.id) || [];
    if (holds.length) return { name: lane ? lane.name : null, light: "lit", holds: clone(holds), why: holds.length === 1 ? `forced Lit: ${holds[0]!.reason}` : `forced Lit: ${holds.length} holds` };
    if (!lane) return { name: null, light: "lit", why: "in no lane, so always Lit" };
    const w = switchOf(lane.name);
    if (!w) return { name: lane.name, light: "lit", why: `lane ${lane.name} is Lit: no switch is on` };
    return { name: lane.name, light: w.light, grant: w.id, until: w.expires_at, why: `lane ${lane.name} is ${w.light} until ${w.expires_at}` };
  }
  const awayUntil = () => { const ends = liveGrants().filter(g => g.origin === "away").map(g => g.expires_at).sort(); return ends.length ? ends[ends.length - 1] : null; };


  // ---------------------------------------------------------------- events

  function emit(kind: string, o: { actor?: Json; channel?: string; cause?: string | null; subject?: Json; payload?: Json; ts?: string } = {}) {
    const seq = ++st.seq;
    const ev = {
      id: `${st.machine}.${st.epoch}.${seq}`, cursor: `${st.epoch}:${seq}`, ts: o.ts || now(), profile: st.profile, kind,
      actor: o.actor || { kind: "herdd", id: "" }, channel: o.channel || "internal", cause: o.cause ?? null,
      subject: o.subject || {}, payload: o.payload || {},
    };
    st.events.push(ev);
    for (const fn of listeners) { try { fn(ev); } catch { /* a stream that went away */ } }
    return ev;
  }
  const head = () => `${st.epoch}:${st.seq}`;
  const OWNER = { actor: { kind: "owner", id: "" }, channel: "web" };

  function subjectOf(c: { params?: Json }): Json {
    const p = c.params || {};
    const sid = p.session || (typeof p.to === "string" && st.sessions.has(p.to) ? p.to : null);
    const s = sid ? st.sessions.get(sid) : null;
    const item = p.item || (s && s.item) || null;
    const plan = p.plan || (s && s.plan) || (item && st.items.get(item)?.plan) || null;
    const out: Json = {};
    if (plan) out.plan = plan;
    if (item) out.item = item;
    if (sid) out.session = sid;
    return out;
  }
  function cmdEvent(kind: string, c: Cmd, o: { actor?: Json; channel?: string } = {}) {
    const payload: Json = { command: c.id, kind: c.kind };
    if (c.level) payload.level = c.level;
    if (c.reason) payload.reason = c.reason;
    payload.status = c.status;
    if (c.actor.kind === "session") payload.by = c.actor.id;
    return emit(kind, { actor: o.actor || { kind: "herdd", id: "" }, channel: o.channel || "internal", cause: c.id, subject: subjectOf(c), payload });
  }

  // ---------------------------------------------------------------- wire shapes

  function whereOf(pane: string | null): string | null {
    if (!pane) return null;
    for (const ws of st.layout) for (const t of ws.tabs) if (t.panes.some(p => p.pane === pane)) return `${ws.label} › ${t.label}`;
    return null;
  }
  function resumeOf(s: Sess): string[] | null {
    if (!s.harness_session || !s.role) return null;
    if (s.harness === "claude") return ["claude", "--resume", s.harness_session];
    if (s.harness === "codex") return ["codex", "resume", s.harness_session];
    if (s.harness === "pi") return ["pi", "--session", s.harness_session];
    return null;
  }
  function wireSession(s: Sess, full = true): Json {
    const o: Json = {
      id: s.id, harness: s.harness, harness_session: s.harness_session, role: s.role, name: s.name, plan: s.plan, item: s.item,
      state: s.state, status: s.status, blocked_kind: s.blocked_kind, pane: s.pane, where: full ? whereOf(s.pane) : null,
      perm: s.perm, contract_via: s.contract_via, resume: full ? resumeOf(s) : null,
    };
    if (!full) return o;
    if (s.blocked_text != null) o.blocked_text = s.blocked_text;
    if (s.status_at) o.status_at = s.status_at;
    if (s.created_at) o.created_at = s.created_at;
    if (s.last_milestone_at) o.last_milestone_at = s.last_milestone_at;
    if (s.model) o.model = s.model;
    if (s.composer_dirty) o.composer_dirty = true;
    if (s.restored) o.restored = true;
    if (s.has_news) o.has_news = true;
    if (s.last_turn_at) o.last_turn_at = s.last_turn_at;
    // herdd's act check for the owner's pane.focus: every live row, herd's own or not.
    if (s.state === "live") o.focusable = st.herdr === "connected";
    const un: Record<string, string> = { ...s.unavailable };
    // A live agent herd did not start: the roles it may be adopted as.
    if (s.state === "live" && s.role == null && !s.restored) o.adopt_roles = [...(ADOPT_ROLES[s.harness] || [])];
    if (Object.keys(un).length) o.unavailable = un;
    if (s.guard) o.guard = guardWire(s);
    if (s.judged) o.judged = clone(s.judged);
    // How herd's messages reach it: Claude Code's hooks carry them, other harnesses get them typed.
    if (s.role && s.state === "live") o.delivery = s.harness === "claude" ? "hook" : "keys";
    return o;
  }
  /** A session's guard as sessions.list shows it, with what herd parked while it is held. */
  function guardWire(s: Sess): Json {
    const g = s.guard!;
    const o: Json = { mode: g.mode, by: clone(g.by), since: g.since };
    if (g.reason) o.reason = g.reason;
    if (g.mode === "held") o.parked = parkedOf(s).length;
    return o;
  }
  const parkedOf = (s: Sess): Cmd[] => (s.guard && s.guard.mode === "held" ? [...st.commands.values()].filter(c => c.parked === s.guard!.since && c.params.session === s.id) : []);
  const wireCommand = (c: Cmd): Json => clone({
    id: c.id, kind: c.kind, class: c.class, params: c.params, actor: c.actor, channel: c.channel, cause: c.cause, status: c.status,
    level: c.level, reason: c.reason, rendered: c.rendered, created_at: c.created_at, expires_at: c.expires_at, result: c.result,
  });
  const wireItem = (i: Json): Json => clone({
    id: i.id, plan: i.plan, key: i.key, title: i.title, done_rule: i.done_rule, state: i.state, repo: i.repo ?? null, ticket: i.ticket ?? null,
    branch: i.branch ?? null, pr: i.pr ?? null, head_sha: i.head_sha ?? null, land_sha: i.land_sha ?? null, verdict: i.verdict ?? null,
    depends_on: i.depends_on || [], startable: !!i.startable, note_path: i.note_path ?? null, session: workerOf(i.id), updated_at: i.updated_at,
    lane: itemLane(i),
  });
  function workerOf(item: string): string | null {
    for (const s of st.sessions.values()) if (s.item === item && s.role === "worker" && (s.state === "live" || s.state === "starting")) return s.id;
    return null;
  }

  // ---------------------------------------------------------------- reads

  const liveSessions = (states = ["starting", "live"]) => [...st.sessions.values()].filter(s => states.includes(s.state))
    .sort((a, b) => (a.created_at || "").localeCompare(b.created_at || ""));

  function board(): Json {
    const needs: Json[] = [];
    const placed = new Set<string>();
    const summary = (s: Sess) => ({ id: s.id, name: s.name, role: s.role, status: s.status, item: s.item });
    const live = liveSessions(["live"]);
    for (const s of live) {
      if (s.status !== "blocked") continue;
      placed.add(s.id);
      // A question from herd ask has its decision card, as herdd's cards.rs makes it.
      const card = s.blocked_kind === "question" ? { card: { key: `ask:${s.id}`, kind: "question", title: `${s.name} asks you a question${s.item ? " about " + s.item : ""}`, ask: s.blocked_text || "a question", options: ["reply", "later"], link: "/#home", expires_at: null, command: null, session: s.id, item: s.item || null } } : {};
      needs.push({ key: `session:${s.id}`, why: "blocked", text: s.blocked_text, session: summary(s), item: s.item ? { id: s.item } : null, commands: [], ...card });
    }
    const suggested = [...st.commands.values()].filter(c => c.status === "suggested").sort((a, b) => a.created_at.localeCompare(b.created_at));
    for (const c of suggested) {
      const subj = subjectOf(c);
      // An act at click has its decision card; a loosening is approved at the board only.
      const about = subj.item || subj.session;
      const card = c.class === "act" && c.level === "click" ? { card: { key: `command:${c.id}`, kind: "approval", title: `Approve ${c.kind}${about ? " for " + about : ""}?`, ask: c.reason || `${c.kind} waits for your click`, options: ["approve", "deny"], link: `/#cmd/${c.id}`, expires_at: c.expires_at, command: c.id, session: subj.session || null, item: subj.item || null } } : {};
      needs.push({ key: `command:${c.id}`, why: "suggestion", text: c.reason, session: subj.session ? { id: subj.session } : null, item: subj.item ? { id: subj.item } : null, commands: [{ id: c.id, kind: c.kind, level: c.level }], ...card });
    }
    // What needs a look is a needs_you row: an unknown outcome, a restored session
    // (`unconfirmed`), an unmapped permission mode (`perm_unknown`), a breaker that tripped
    // (`breaker`). Any other notice is there
    // to read: `notices`, newest first, at most 50, and `unseen` counts those
    // only. Notices of kind `ack` and `unknown` repeat a row already in needs_you: left out.
    let unseen = 0;
    const notices: Json[] = [];
    const LOOK: Record<string, string> = { restored: "unconfirmed", perm_unknown: "perm_unknown", breaker: "breaker" };
    for (const e of st.events) {
      const seq = Number(e.cursor.split(":")[1]);
      if (seq <= st.inbox) continue;
      const unknown = e.kind === "cmd.finished" && e.payload.status === "unknown";
      if (e.kind !== "notice.raised" && !unknown) continue;
      if (e.kind === "notice.raised" && (e.payload.kind === "ack" || e.payload.kind === "unknown")) continue;
      const subj = { session: e.subject.session ? { id: e.subject.session } : null, item: e.subject.item ? { id: e.subject.item } : null };
      if (unknown) { needs.push({ key: `event:${e.id}`, why: "unknown", text: `command ${e.payload.command} ended unknown`, ...subj, commands: [] }); continue; }
      if (LOOK[e.payload.kind]) { needs.push({ key: `event:${e.id}`, why: LOOK[e.payload.kind], text: e.payload.text ?? null, ...subj, commands: [] }); continue; }
      unseen++;
      // A card of herd's supervisor carries its decision and, for act, the command.
      const sup = e.payload.kind === "supervisor" && e.payload.decision ? { supervisor: e.payload.command ? { decision: e.payload.decision, command: e.payload.command } : { decision: e.payload.decision } } : {};
      // herd's card that a lane meets the [grades] bar names the light it earned.
      const promote = e.payload.kind === "grades" && e.payload.lane && e.payload.light ? { promote: { lane: e.payload.lane, light: e.payload.light } } : {};
      // A notice the board can act on: herd starts no reviewer past [reviews] rounds (the head), or
      // an issue lists no acceptance criteria (its address).
      const act = e.payload.kind === "review" && e.payload.capped && e.payload.sha ? { notice: { kind: "review", sha: e.payload.sha } }
        : e.payload.kind === "intake" && e.payload.thin && e.payload.url ? { notice: { kind: "intake", url: e.payload.url } } : {};
      notices.unshift({ key: `event:${e.id}`, why: "notice", text: e.payload.text ?? null, ...subj, commands: [], since: e.ts, ...sup, ...promote, ...act });
    }
    const sections: Json = { needs_you: needs, notices: notices.slice(0, 50), safe_to_close: [], finished: [], working: [], stale: [], idle: [] };
    for (const s of live) {
      if (placed.has(s.id)) continue;
      const row = { key: `session:${s.id}`, why: null, text: null, session: summary(s), item: s.item ? { id: s.item } : null, commands: [] };
      // As herdd's projection: a worker or reviewer resting on a done or closed item is safe to close.
      const it = s.item ? st.items.get(s.item) : undefined;
      if ((s.role === "worker" || s.role === "reviewer") && it && (it.state === "done" || it.state === "closed") && (s.status === "idle" || s.status === "done")) sections.safe_to_close.push(row);
      else if (s.turnDone) sections.finished.push(row);
      else if (s.status === "working") sections.working.push(row);
      else sections.idle.push(row);
    }
    const plans = st.plans.map(p => {
      const counts: Json = Object.fromEntries(ITEM_STATES.map(k => [k, 0]));
      for (const i of st.items.values()) if (i.plan === p.id) counts[i.state] = (counts[i.state] || 0) + 1;
      return { id: p.id, title: p.title, state: p.state, planner: p.planner, counts, startable: [] };
    });
    const forge = st.herdr === "off" ? { forge: "off", forge_why: "no acknowledged profile" } : { forge: "ok" };
    const orphans = prRows().filter(r => r.state === "open" && r.item && !r.session).map(r => ({ item: r.item.id, pr: `${r.repo}#${r.number}`, why: "open PR, no live session" }));
    const backpressure = st.backpressure === null ? {} : { backpressure: { waiting: st.backpressure, on: reviewQueue().length >= st.backpressure, queue: reviewQueue() } };
    const sv = st.supervisor;
    const supervisor = sv.configured || sv.mode !== "off" ? { supervisor: { mode: sv.mode, until: sv.until || null, then: sv.until ? sv.then : null, configured: sv.configured, budget_usd: sv.budget_usd, max_wakes: sv.max_wakes, max_tells: 6, today: { wakes: sv.wakes, usd: Math.round(sv.usd * 10000) / 10000 }, tells_hour: 0, quiet_until: null, stopped: sv.wakes >= sv.max_wakes || sv.usd >= sv.budget_usd, decided: [] } } : {};
    return { cursor: head(), profile: st.profile, paused: st.paused, away_until: awayUntil(), herdr: st.herdr, ...forge, web_session: true, sections, orphans, plans, unseen, ...supervisor, ...backpressure, costs: costs() };
  }

  /** The cost ledger rolled up, as herdd sends it (wire.md section 7): synthetic numbers, lane
   * docs with a budget of $5.00 and infra with none, a $20.00 total and $10.00 per item. */
  function costs(): Json {
    const docs = st.docsSpent, infra = 1.42, planner = 0.38, judge = 0.12;
    const today = docs + infra + planner + judge;
    const state = docs >= 5 ? "over" : docs >= 4 ? "warn" : "ok";
    const r2 = (n: number) => Math.round(n * 100) / 100;
    return {
      reading: true, today_usd: r2(today), total_usd: r2(today + 21.7),
      lanes: [
        { lane: "docs", today_usd: docs, total_usd: r2(docs + 12.4), budget_usd: 5, warn_usd: 4, state, unpriced: [] },
        { lane: "infra", today_usd: infra, total_usd: 9.3, budget_usd: null, warn_usd: null, state: "ok", unpriced: [] },
      ],
      total: { budget_usd: 20, warn_usd: 16, state: today >= 20 ? "over" : today >= 16 ? "warn" : "ok" },
      item_budget_usd: 10,
      roles: [
        { role: "judge", today_usd: judge, total_usd: 0.9, own: true, unknown_calls: 1 },
        { role: "planner", today_usd: planner, total_usd: 2.1 },
        { role: "worker", today_usd: r2(docs + infra), total_usd: r2(docs + infra + 19.6) },
      ],
      plans: [{ plan: "checkout", today_usd: r2(docs + infra + planner), total_usd: r2(today + 21.7) }],
      items: [
        { item: "checkout/1c", plan: "checkout", lane: "docs", today_usd: docs, total_usd: r2(docs + 12.4), hold_at_usd: Math.ceil((docs + 12.4 + 0.001) / 10) * 10, held: docs + 12.4 >= 10 },
        { item: "checkout/2a", plan: "checkout", lane: "infra", today_usd: infra, total_usd: 9.3, hold_at_usd: 10, held: false },
      ],
      models: [
        { model: "claude-opus-5-5", input: 41_200, output: 312_000, cache_read: 18_400_000, cache_write: 920_000, usd: r2(today + 20.1) },
        { model: "example-local", input: 9_000, output: 4_100, cache_read: 0, cache_write: 0, usd: null },
      ],
      uncounted: [{ session: "s_cursor01", name: "w-cursor", role: "worker", harness: "cursor", item: "checkout/2a", lane: "infra", status: "unsupported", why: "herd reads no transcript of cursor" }],
      uncounted_total: 1,
      supervisor: { today_usd: st.supervisor.usd, budget_usd: st.supervisor.budget_usd },
    };
  }

  /** Puts lane docs past its budget, or back under it. */
  function setBudget(over: boolean) {
    st.docsSpent = over ? 5.2 : 3.1;
    emit("notice.raised", { payload: { kind: "budget", lane: "docs", text: over ? "Lane docs spent $5.20 today, its whole $5.00 budget. herd starts no new work there until midnight; sessions already running go on" : "Lane docs spent $3.10 of its $5.00 budget today" } });
  }

  function layout(): Json {
    if (st.herdr !== "connected") return { herdr: st.herdr, at: null, workspaces: [] };
    return {
      herdr: "connected", at: now(),
      workspaces: st.layout.map(ws => ({ id: ws.id, label: ws.label, tabs: ws.tabs.map(t => ({ id: t.id, label: t.label, area: { ...AREA }, zoomed: !!t.zoomed, splits: splitsOf(treeOf(t)), panes: t.panes.map(p => ({ ...p })) })) })),
    };
  }

  // ---------------------------------------------------------------- herdr's split tree

  /** herdr's split list of a tree: each split's rectangle, direction and ratio. */
  function splitsOf(tree: TreeNode | null): Json[] {
    const out: Json[] = [];
    const walk = (n: TreeNode, r: { x: number; y: number; w: number; h: number }) => {
      if (n.kind === "leaf") return;
      out.push({ direction: n.dir === "row" ? "right" : "down", ratio: Math.round(n.ratio * 1000) / 1000, ...r });
      const a = n.dir === "row" ? Math.round(r.w * n.ratio) : Math.round(r.h * n.ratio);
      if (n.dir === "row") { walk(n.a, { ...r, w: a }); walk(n.b, { ...r, x: r.x + a, w: r.w - a }); }
      else { walk(n.a, { ...r, h: a }); walk(n.b, { ...r, y: r.y + a, h: r.h - a }); }
    };
    if (tree) walk(tree, { ...AREA });
    return out;
  }
  /** Lays a tab's panes out from `tree`. */
  function apply(t: Tab, tree: TreeNode | null) {
    const at = new Map(treeRects(tree, { ...AREA }).map(r => [r.pane, r]));
    for (const p of t.panes) { const r = at.get(p.pane); if (r) Object.assign(p, { x: r.x, y: r.y, w: r.w, h: r.h }); }
  }
  function placeOf(pane: string): { ws: Ws; t: Tab; p: Pane } | null {
    for (const ws of st.layout) for (const t of ws.tabs) { const p = t.panes.find(x => x.pane === pane); if (p) return { ws, t, p }; }
    return null;
  }
  /** pane.move, pane.swap, pane.resize as herdr does them; null when done, else herdr's reason. */
  function relayout(c: Cmd): { reason: string; why: string } | { result: Json } {
    const p = c.params;
    const from = placeOf(p.pane);
    if (!from) return { reason: "no_pane", why: `herdr has no pane ${p.pane} now` };
    if (c.kind === "pane.swap") {
      const to = placeOf(p.target);
      if (!to) return { reason: "no_pane", why: `herdr has no pane ${p.target} now` };
      if (p.target === p.pane) return { reason: "same_pane", why: "a pane does not swap with itself" };
      if (to.t !== from.t) return { reason: "cross_tab", why: "herdr swaps panes of one tab only" };
      apply(from.t, swapLeaves(treeOf(from.t), p.pane, p.target));
      return { result: { pane: p.pane, target: p.target, changed: true } };
    }
    if (c.kind === "pane.resize") {
      const tree = treeOf(from.t);
      // herdr moves the nearest split above the pane that cuts the way asked.
      const way = p.direction === "left" || p.direction === "right" ? "row" : "col";
      let path: (0 | 1)[] | null = null;
      const find = (n: TreeNode, here: (0 | 1)[]): boolean => {
        if (n.kind === "leaf") return n.pane === p.pane;
        const inA = find(n.a, [...here, 0]), inB = !inA && find(n.b, [...here, 1]);
        if ((inA || inB) && path == null && n.dir === way) path = here;
        return inA || inB;
      };
      if (tree) find(tree, []);
      if (path == null) return { result: { pane: p.pane, direction: p.direction, amount: p.amount, changed: false } };
      let n: TreeNode = tree!;
      for (const step of path as (0 | 1)[]) n = n.kind === "split" ? (step ? n.b : n.a) : n;
      if (n.kind !== "split") return { result: { pane: p.pane, direction: p.direction, amount: p.amount, changed: false } };
      const grow = p.direction === "right" || p.direction === "down";
      const before = n.ratio;
      n.ratio = Math.min(0.9, Math.max(0.1, before + (grow ? p.amount : -p.amount)));
      apply(from.t, tree);
      return { result: { pane: p.pane, direction: p.direction, amount: p.amount, changed: n.ratio !== before } };
    }
    // herd's order (herd-exec acts.rs): the panes, the tab, its workspace, the target's tab,
    // then herdr's own answer.
    if (p.target && !placeOf(p.target)) return { reason: "no_pane", why: `herdr has no pane ${p.target} now` };
    const dest = st.layout.flatMap(ws => ws.tabs.map(t => ({ ws, t }))).find(x => x.t.id === p.tab);
    if (!dest) return { reason: "no_tab", why: `herdr has no tab ${p.tab} now` };
    if (dest.ws !== from.ws) return { reason: "other_workspace", why: "herdr would give the pane a new id in another workspace" };
    if (p.target && !dest.t.panes.some(x => x.pane === p.target)) return { reason: "target_not_in_tab", why: `pane ${p.target} is not in tab ${p.tab}` };
    if (dest.t === from.t) return { reason: "same_tab", why: "the pane is in that tab already" };
    if (dest.t.zoomed) return { reason: "zoomed_tab", why: "herdr does not move a pane into a zoomed tab" };
    const target = p.target || (dest.t.panes.find(x => x.focused) || dest.t.panes[dest.t.panes.length - 1])?.pane;
    const fromTree = cut(treeOf(from.t), p.pane);
    const toTree = insertBeside(treeOf(dest.t), target, p.pane, p.split === "right" ? "row" : "col", p.ratio ?? 0.5);
    from.t.panes = from.t.panes.filter(x => x !== from.p);
    dest.t.panes.push({ ...from.p, focused: false });
    apply(from.t, fromTree);
    apply(dest.t, toTree);
    from.ws.tabs = from.ws.tabs.filter(t => t.panes.length);
    return { result: { pane: p.pane, tab: p.tab, changed: true } };
  }

  function peek(p: Json): Json {
    const panes = p.panes;
    if (!Array.isArray(panes) || panes.length < 1 || panes.length > 24) throw E("bad_request", "panes: 1 to 24 pane ids", { param: "panes" });
    const lines = p.lines ?? 12;
    // One pane may be read at up to a screen (the panel's live view); several at a few lines.
    const max = panes.length === 1 ? 200 : 12;
    if (!Number.isInteger(lines) || lines < 1 || lines > max) throw E("bad_request", "lines is 1 to 12, or to 200 for one pane", { param: "lines" });
    return {
      panes: panes.map((pane: string) => {
        const s = [...st.sessions.values()].find(x => x.pane === pane && x.state === "live");
        const ours = s && s.role && !s.restored && st.herdr === "connected";
        return { pane, session: ours ? s!.id : null, text: ours ? s!.snip.split("\n").slice(-lines).join("\n") : null };
      }),
    };
  }

  function cmdList(p: Json): Json {
    const limit = p.limit ?? 50;
    if (!Number.isInteger(limit) || limit < 1 || limit > 200) throw E("bad_request", "limit is at most 200", { param: "limit" });
    let list = [...st.commands.values()];
    if (p.statuses?.length) list = list.filter(c => p.statuses.includes(c.status));
    if (p.session) list = list.filter(c => subjectOf(c).session === p.session);
    if (p.item) list = list.filter(c => subjectOf(c).item === p.item);
    if (p.kinds?.length) list = list.filter(c => p.kinds.some((k: string) => (k.endsWith(".*") ? c.kind.startsWith(k.slice(0, -1)) : c.kind === k)));
    list.sort((a, b) => b.created_at.localeCompare(a.created_at) || b.id.localeCompare(a.id));
    return { commands: list.slice(0, limit).map(wireCommand), more: list.length > limit };
  }

  /** Where a cursor stands: the seq after which to read, or the gap herdd would answer. */
  function cursorSeq(since: string): number {
    if (since === "0") return st.oldest - 1;
    if (since === "head") return st.seq;
    const m = /^([0-9a-f]+):(\d+)$/.exec(since || "");
    if (!m) throw E("bad_request", "since: a cursor, \"0\" or \"head\"", { param: "since" });
    const gap = (reason: string, message: string) => E("gap", message, { reason, oldest: `${st.epoch}:${st.oldest}`, head: head() }, "herd board --json");
    if (m[1] !== st.epoch) throw gap("epoch_changed", "cursor is from another epoch");
    const seq = Number(m[2]);
    if (seq > st.seq) throw gap("ahead", "cursor is past the head");
    if (seq + 1 < st.oldest) throw gap("pruned", "events after the cursor were pruned");
    return seq;
  }
  function matches(e: Json, f: Json): boolean {
    if (f.kinds?.length && !f.kinds.some((k: string) => (k.endsWith(".*") ? e.kind.startsWith(k.slice(0, -1)) : e.kind === k))) return false;
    for (const k of ["plan", "item", "session"]) if (f[k] && e.subject[k] !== f[k]) return false;
    if (f.inbox && !(e.kind === "notice.raised" || (e.kind === "cmd.finished" && e.payload.status === "unknown"))) return false;
    return true;
  }
  function eventsRead(p: Json): Json {
    const limit = p.limit ?? 200;
    if (!Number.isInteger(limit) || limit < 1 || limit > 1000) throw E("bad_request", "limit: 1 to 1000", { param: "limit" });
    let from: number;
    if (p.consumer) {
      if (p.consumer !== "inbox") throw E("refused", "the web owner moves only the inbox consumer", { reason: "not_allowed" });
      from = st.inbox;
    } else from = cursorSeq(String(p.since ?? ""));
    const out: Json[] = [];
    let next = from, more = false;
    for (const e of st.events) {
      const seq = Number(e.cursor.split(":")[1]);
      if (seq <= from) continue;
      if (out.length >= limit) { more = true; break; }
      next = seq;
      if (matches(e, p)) out.push(clone(e));
    }
    if (!more) next = st.seq;
    if (p.ack && p.consumer === "inbox") st.inbox = next;
    return { events: out, next: `${st.epoch}:${next}`, head: head(), more };
  }

  function trace(kind: string): Json[] {
    const t: Json[] = [{ layer: "compiled", level: COMPILED[kind] }, { layer: "profile", level: st.levels[kind], file: "policy.toml", acknowledged: true }];
    const g = liveGrants().find(x => x.kinds.includes(kind));
    t.push(g ? { layer: "grants", level: g.level, grant: g.id } : { layer: "grants", none: true });
    if (st.caps[kind]) t.push({ layer: "cap", level: g ? g.level : st.levels[kind], why: `at most ${st.caps[kind]} per session` });
    t.push({ layer: "pause", paused: st.paused });
    return t;
  }
  const levelOf = (kind: string) => { const g = liveGrants().find(x => x.kinds.includes(kind)); return g ? g.level : st.levels[kind] ?? null; };

  /** The docs schedule as policy.show gives it: the next opening not skipped, and the
   * skipped one while it is to come. */
  function docsSchedule(): Json {
    const t = Date.now();
    let next = nextAt(DOCS_SCHEDULE.from, DOCS_SCHEDULE.days, t);
    while (st.skipped.includes(next)) next = nextAt(DOCS_SCHEDULE.from, DOCS_SCHEDULE.days, next);
    const ends = nextAt(DOCS_SCHEDULE.until, ["mon", "tue", "wed", "thu", "fri", "sat", "sun"], next);
    const skipped = st.skipped.filter(w => w > t).sort().pop();
    return { ...clone(DOCS_SCHEDULE), timezone: null, next: iso(next), ends: iso(ends), ...(skipped ? { skipped: iso(skipped) } : {}) };
  }

  function policyShow(p: Json): Json {
    const out: Json = {
      paused: st.paused, levels: Object.fromEntries(LEVEL_KINDS.map(k => [k, st.levels[k]])),
      grants: liveGrants().map(g => ({ id: g.id, origin: g.origin, kinds: g.kinds, level: g.level, plan: g.plan, repo: g.repo, created_at: g.created_at, expires_at: g.expires_at, ...(g.origin === "lane" ? { lane: g.lane, light: g.light } : {}) })),
      away: { ...clone(AWAY), until: awayUntil() },
      lanes: bare ? bareLanes() : LANES.map(l => { const w = switchOf(l.name); return { ...clone(l), light: w ? w.light : "lit", grant: w ? w.id : null, until: w ? w.expires_at : null, grade: clone(LANE_GRADES[l.name]), ...(LANE_SHADOW[l.name] ? { shadow: clone(LANE_SHADOW[l.name]) } : {}), ...(l.name === "docs" ? { schedule: docsSchedule() } : {}), ...(st.starts.has(l.name) ? { start: clone(st.starts.get(l.name)) } : {}) }; }),
      presets: bare ? { today: Object.fromEntries(bareLanes().map(l => [l.name, "lit"])) } : presetLights(),
      preset_lengths: bare ? {} : clone(PRESET_LENGTHS),
      ...(bare ? {} : { grades: clone(GRADES_BAR) }),
      hand_back: { parked: "cards" },
      pending: clone(st.pending),
    };
    if (st.paused) {
      const ev = [...st.events].reverse().find(e => e.kind === "policy.tightened" && e.payload.what === "pause");
      if (ev && typeof ev.payload.detail === "string" && ev.payload.detail) out.pause_reason = ev.payload.detail;
    }
    if (p.kind) {
      if (!CLASS[p.kind]) throw E("bad_request", `invalid command kind: ${JSON.stringify(p.kind)}`, { param: "kind" });
      Object.assign(out, { kind: p.kind, class: CLASS[p.kind], level: levelOf(p.kind), trace: LEVEL_KINDS.includes(p.kind) ? trace(p.kind) : [] });
    }
    return out;
  }

  /** The bare profile's lanes: the approved policy.toml's, each Lit (the mock switches none). */
  function bareLanes(): Json[] {
    let doc: Json = {};
    try { doc = Bun.TOML.parse(acked.get("policy.toml") ?? ""); } catch { /* none */ }
    return (Array.isArray(doc.lane) ? doc.lane : []).filter((l: Json) => l && typeof l.name === "string")
      .map((l: Json) => ({ name: l.name, match: l.match || {}, dim: l.dim || {}, dark: l.dark || {}, max_hours: l.max_hours ?? 8, light: "lit", grant: null, until: null }));
  }

  function ackDiff(p: Json): Json {
    const c = st.commands.get(p.id);
    if (!c) throw E("not_found", `no command ${p.id}`, { command: p.id });
    if (c.kind !== "ack") throw E("bad_request", `command ${p.id} is not an ack`, { param: "id" });
    return { id: c.id, status: c.status, matches: true, files: clone(c.diffs || []) };
  }

  function ackOf(id: unknown): Cmd {
    const c = st.commands.get(String(id ?? ""));
    if (!c) throw E("not_found", `no command ${id}`, { command: id });
    if (c.kind !== "ack") throw E("bad_request", `command ${c.id} is a ${c.kind}, not an ack`, { param: "id" });
    return c;
  }
  const absent = "absent";
  const liveHash = (file: string) => (st.files.has(file) ? sha(st.files.get(file)!) : absent);

  /** ack.file: the live text of one file the ack lists, for the owner to edit. */
  function ackFile(p: Json, caller: Caller): Json {
    if (caller.channel !== "web") throw E("bad_request", "ack.file is served to the web app only");
    const c = ackOf(p.id);
    const f = (c.params.files || []).find((x: Json) => x.file === p.file);
    if (!f) throw E("bad_request", `${p.file} is not listed in ack ${c.id}`, { param: "file", reason: "not_listed" });
    const live = liveHash(f.file);
    const text = st.files.get(f.file);
    return {
      id: c.id, file: f.file, listed_hash: f.content_hash, live_hash: live, matches: live === f.content_hash,
      content: text ?? null, error: text == null ? `${f.file} was removed from the profile: there is nothing to edit` : null,
    };
  }

  /** The mock's stand-in for herd's load checks: a TOML file must parse. */
  function editErrors(file: string, content: string): Json[] {
    if (!file.endsWith(".toml")) return [];
    try { Bun.TOML.parse(content); return []; } catch (e: any) {
      return [{ file, line: e?.position?.line ?? null, key: null, message: String(e?.message || e).replace(/^BuildMessage: /, ""), suggestion: null }];
    }
  }
  /** The levels a policy.toml text sets, every other leveled kind at its compiled default. */
  function levelsIn(text: string): Record<string, string> {
    const t: Json = Bun.TOML.parse(text);
    const out: Record<string, string> = {};
    for (const k of LEVEL_KINDS) out[k] = typeof t?.levels?.[k] === "string" ? t.levels[k] : COMPILED[k];
    return out;
  }

  /** ack.approve_edited: approve an ack with the owner's own version of some of its files. */
  function approveEdited(p: Json, caller: Caller): Json {
    if (caller.kind !== "owner" || caller.channel !== "web") throw E("owner_required", "only the owner on the web channel approves profile files with changes");
    if (p.confirm !== true) throw E("precondition", "approving with changes takes confirm: show the owner which files they edited first", { reason: "confirm" });
    const edits: Json[] = Array.isArray(p.edits) ? p.edits : [];
    if (!edits.length) throw E("bad_request", "give at least one edited file, or use cmd.approve", { param: "edits" });
    const c = ackOf(p.id);
    if (c.status !== "suggested") throw E("precondition", `command ${c.id} is ${c.status}, not suggested`, { reason: "state" });
    const listed: Json[] = c.params.files || [];
    edits.forEach((e, i) => {
      if (!e || typeof e.file !== "string" || typeof e.base_hash !== "string" || typeof e.content !== "string") throw E("bad_request", "each edit is {file, base_hash, content}", { param: "edits" });
      if (edits.slice(0, i).some(x => x.file === e.file)) throw E("bad_request", `${e.file} is edited twice: give each file once`, { param: "edits", file: e.file });
      if (!listed.some(f => f.file === e.file)) throw E("bad_request", `${e.file} is not listed in ack ${c.id}`, { param: "edits", file: e.file, reason: "not_listed" });
    });
    const changed = (file: string, message: string) => E("precondition", message, { reason: "changed", file }, "open the review again: herd files a new ack for the new version");
    for (const e of edits) {
      const live = liveHash(e.file);
      if (live === absent) throw changed(e.file, `${e.file} was removed from the profile: there is nothing to edit`);
      if (live !== e.base_hash) throw changed(e.file, `${e.file} changed since you opened it: its hash is ${live}, not ${e.base_hash}`);
      if (live !== listed.find(f => f.file === e.file).content_hash) throw changed(e.file, `${e.file} changed after this ack was filed: it no longer has the listed hash`);
    }
    const errors = edits.flatMap(e => editErrors(e.file, e.content));
    if (errors.length) {
      const first = errors[0];
      const more = errors.length > 1 ? ` (and ${errors.length - 1} more)` : "";
      const detail: Json = { param: "edits", reason: "invalid", file: first.file, errors };
      if (first.line != null) detail.line = first.line;
      throw E("bad_request", `${first.file}${first.line != null ? ` line ${first.line}` : ""}: ${first.message}${more}`, detail);
    }
    // Past every refusal: the ack is done, the owner's copies are the live files.
    const installed = listed.filter(f => !edits.some(e => e.file === f.file) && liveHash(f.file) === f.content_hash).map(f => ({ file: f.file, content_hash: f.content_hash }));
    const edited = edits.map(e => {
      const agent = st.files.get(e.file)!;
      const agent_hash = sha(agent);
      return { file: e.file, agent_hash, owner_hash: sha(e.content), agent_copy: "state/agent-versions/" + agent_hash.slice(7), agent_size: new TextEncoder().encode(agent).length };
    });
    for (const e of edits) st.files.set(e.file, e.content);
    c.status = "done";
    cmdEvent("cmd.approved", c, OWNER); cmdEvent("cmd.finished", c, OWNER);
    for (const f of installed) emit("policy.loosened", { ...OWNER, cause: c.id, payload: { detail: { content_hash: f.content_hash, file: f.file }, what: "ack" } });
    for (const x of edited) emit("policy.loosened", { ...OWNER, cause: c.id, payload: { detail: { agent_hash: x.agent_hash, content_hash: x.owner_hash, edited: true, file: x.file }, what: "ack" } });
    // The owner's own approve raises no notice (I4).
    c.result = { installed, edited };
    st.pending = st.pending.filter(x => x.command !== c.id);
    const policy = [...installed.map(f => f.file), ...edited.map(x => x.file)].includes("policy.toml") ? st.files.get("policy.toml") : undefined;
    if (policy != null) Object.assign(st.levels, levelsIn(policy));
    for (const f of [...installed.map(x => x.file), ...edited.map(x => x.file)]) if (st.files.has(f)) acked.set(f, st.files.get(f)!);
    emit("config.loaded", { cause: c.id, payload: { acknowledged: true, errors: [], ok: true, pending: [] } });
    if (st.herdr === "off") connectLater();
    return { command: wireCommand(c) };
  }

  function itemsGet(p: Json): Json {
    const i = st.items.get(p.item);
    if (!i) throw E("not_found", `no item ${p.item}`, { item: p.item });
    const sessions = [...st.sessions.values()].filter(s => s.item === i.id).map(s => wireSession(s, false));
    const incidents = [...st.sessions.values()].filter(s => s.item === i.id && s.turnDone).map((s, n) => ({ id: n + 1, kind: "session.turn_done", subject: `session:${s.id}`, open: true }));
    return { item: wireItem(i), reports: clone(st.reports.get(i.id) || []), sessions, incidents, commands: cmdList({ item: i.id, limit: 200 }).commands };
  }

  // ---------------------------------------------------------------- acting

  function resolveSession(ref: unknown): Sess {
    const r = String(ref ?? "");
    const byId = st.sessions.get(r);
    if (byId) return byId;
    const ok = (s: Sess) => s.role && !s.restored && (s.state === "live" || s.state === "lost");
    const found = [...st.sessions.values()].filter(s => ok(s) && (s.name === r || (s.pane === r && s.state === "live")));
    if (found.length === 1) return found[0];
    if (found.length > 1) throw E("precondition", `${r} names more than one session`, { reason: "ambiguous" });
    throw E("not_found", `no session herd started is named ${r} or runs in pane ${r}`, { session: r });
  }
  const resting = (s: Sess) => s.status === "idle" || s.status === "done";
  const managed = (s: Sess, what: string) => {
    if (!s.role) throw E("refused", `herd did not start ${s.name || s.id}, so it never ${what}`, { reason: "not_allowed" });
    if (s.restored) throw E("refused", `${s.name || s.id} was restored without herd's flags, so herd never ${what}`, { reason: "not_allowed" });
  };
  function setStatus(s: Sess, status: string, extra: Json = {}) {
    s.status = status; s.status_at = now();
    if (status === "working") s.last_turn_at = s.status_at;
    if (status !== "blocked") { s.blocked_kind = null; s.blocked_text = null; }
    const payload: Json = { status };
    if (status === "blocked") { payload.blocked_kind = s.blocked_kind; payload.text = s.blocked_text; }
    emit("session.status", { subject: subjectOf({ params: { session: s.id } }), payload: { ...payload, ...extra } });
    if (resting(s)) later(150, () => typeHeld(s));
  }
  function addSnip(s: Sess, line: string) { s.snip = (s.snip + "\n" + line).split("\n").slice(-12).join("\n"); }

  /** Commands that waited for the pane to rest: typed now, one after the other. */
  function typeHeld(s: Sess) {
    if (!resting(s) || st.paused || st.herdr !== "connected") return;
    const held = [...st.commands.values()].filter(c => c.held && c.status === "approved" && c.params.session === s.id);
    for (const c of held) {
      c.held = false; c.reason = null;
      start(c);
      finish(c, "done", { session: s.id, typed: true });
      addSnip(s, "❯ " + (c.rendered || c.kind).split("\n")[0]);
      if (c.kind === "session.wake") s.has_news = false;
      setStatus(s, "working");
      s.turnDone = false;
      return;
    }
  }
  function start(c: Cmd) { c.status = "running"; cmdEvent("cmd.started", c); }
  function finish(c: Cmd, status: string, result: Json = null) { c.status = status; c.result = result; cmdEvent("cmd.finished", c); }

  function nextPane(wsLabel: string, tabLabel: string): string {
    let ws = st.layout.find(w => w.label === wsLabel);
    if (!ws) { ws = { id: `w${st.layout.length + 1}`, label: wsLabel, tabs: [] }; st.layout.push(ws); }
    const pane = `${ws.id}:p${++st.paneSeq + 20}`;
    ws.tabs.push({ id: `${ws.id}:t${ws.tabs.length + 1}`, label: tabLabel, panes: [{ pane, x: 0, y: 0, w: 200, h: 50, focused: true, session: null, agent: null, label: null }] });
    return pane;
  }
  function dropPane(pane: string | null) {
    if (!pane) return;
    for (const ws of st.layout) for (const t of ws.tabs) {
      const i = t.panes.findIndex(p => p.pane === pane);
      if (i < 0) continue;
      t.panes.splice(i, 1);
      tile(t);
    }
    for (const ws of st.layout) ws.tabs = ws.tabs.filter(t => t.panes.length);
    st.layout = st.layout.filter(ws => ws.tabs.length);
  }
  /** Lays a tab's panes out again as an even grid, after one closed. */
  function tile(t: Tab) {
    const n = t.panes.length;
    if (!n) return;
    const cols = Math.ceil(Math.sqrt(n)), rows = Math.ceil(n / cols);
    const w = Math.floor(200 / cols), h = Math.floor(50 / rows);
    t.panes = t.panes.map((p, k) => {
      const c = k % cols, r = Math.floor(k / cols);
      return { ...p, x: c * w, y: r * h, w: c === cols - 1 ? 200 - c * w : w, h: r === rows - 1 ? 50 - r * h : h };
    });
  }
  function bindPane(pane: string, s: Sess) {
    for (const ws of st.layout) for (const t of ws.tabs) for (const p of t.panes) if (p.pane === pane) { p.session = s.id; p.agent = s.harness; }
  }

  /** What an approved or owner-run act does; it finishes after actMs. */
  function run(c: Cmd) {
    if (st.paused) { c.status = "suggested"; c.reason = "paused"; c.level = levelOf(c.kind) ?? "click"; cmdEvent("cmd.decided", c, OWNER); return; }
    const sid = c.params.session;
    const s = sid ? st.sessions.get(sid) : undefined;
    const typing = ["pane.reply", "session.wake", "nudge.continue", "nudge.report", ...FORGE_KINDS].includes(c.kind);
    if (typing && s && !resting(s)) {
      // The typing gate: while the pane is in use the command waits, approved, until it rests.
      c.status = "approved"; c.held = true; c.reason = "held: the pane is working; types when it rests";
      return;
    }
    // herdd answers `approved` and starts the act right after, as the recordings show.
    later(60, () => {
      if (c.status !== "approved") return;
      if ((c.kind === "session.start" || c.kind === "dispatch.next") && c.result == null) startSession(c);
      else start(c);
      later(actMs, () => complete(c));
    });
  }

  /** The end of a running act: what it did, then `cmd.finished`. */
  function complete(c: Cmd) {
    if (c.status !== "running") return;
    const sid = c.params.session;
    const s = sid ? st.sessions.get(sid) : undefined;
    const typing = ["pane.reply", "session.wake", "nudge.continue", "nudge.report", ...FORGE_KINDS].includes(c.kind);
    {
      switch (c.kind) {
        case "session.close": {
          if (!s) return finish(c, "failed", { error: "no session" });
          s.state = "ended";
          emit("session.ended", { subject: subjectOf(c), payload: { why: c.params.force ? "force closed" : "closed" } });
          dropPane(s.pane);
          return finish(c, "done", { session: s.id, forced: !!c.params.force });
        }
        case "pane.focus": {
          // By session (herd's own row or one herd did not start) or by pane id.
          const pane = s ? s.pane : c.params.pane;
          if (!st.layout.some(ws => ws.tabs.some(t => t.panes.some(p => p.pane === pane)))) { c.reason = "no_pane"; return finish(c, "failed", { pane, why: `herdr has no pane ${pane} now` }); }
          for (const ws of st.layout) for (const t of ws.tabs) if (t.panes.some(p => p.pane === pane)) for (const p of t.panes) p.focused = p.pane === pane;
          return finish(c, "done", s ? { session: sid, pane, focused: true } : { pane, focused: true });
        }
        case "session.restart": {
          if (!s) return finish(c, "failed", { error: "no session" });
          s.restored = false; s.contract_via = "flag"; s.perm = s.perm || "reviewed";
          emit("session.started", { subject: subjectOf(c), payload: { harness: s.harness, role: s.role, restarted: true } });
          setStatus(s, "idle");
          return finish(c, "done", { session: s.id, pane: s.pane });
        }
        case "session.start": case "dispatch.next": return bound(c);
        case "pane.move": case "pane.swap": case "pane.resize": {
          const r = relayout(c);
          if ("reason" in r) { c.reason = r.reason; return finish(c, "failed", { pane: c.params.pane, why: r.why }); }
          return finish(c, "done", r.result);
        }
        default: {
          if (s && typing) {
            addSnip(s, "❯ " + (c.rendered || c.kind).split("\n")[0]);
            if (c.kind === "session.wake") s.has_news = false;
            finish(c, "done", { session: s.id, typed: true });
            setStatus(s, "working"); s.turnDone = false;
            return;
          }
          return finish(c, "done", null);
        }
      }
    }
  }

  /** A started session's agent is up: the row goes live in its pane. */
  function bound(c: Cmd) {
    const ns = st.sessions.get(c.result.session);
    if (!ns || c.status !== "running") return;
    ns.state = "live"; ns.harness_session ??= crypto.randomUUID(); ns.contract_via = "flag";
    emit("session.bound", { subject: subjectOf({ params: { session: ns.id } }), payload: { pane: ns.pane, terminal: `term_${st.paneSeq}` } });
    if (ns.item) { const it = st.items.get(ns.item); if (it && it.state === "todo") { it.state = "running"; emit("item.state", { subject: { plan: it.plan, item: it.id }, payload: { from: "todo", to: "running", why: "worker live" } }); } }
    addSnip(ns, "● Reading the contract");
    setStatus(ns, "working");
    finish(c, "done", { ...c.result, harness_session: ns.harness_session, prompt_started: true, steps: ["cwd", "render", { pane: ns.pane }, "shell", "agent.start", "ready", "bound", "typed"] });
  }

  function startSession(c: Cmd) {
    // A dispatch.next names only its item: the plan is the item's.
    const p = c.kind === "dispatch.next" ? { ...c.params, role: "worker", plan: String(c.params.item).split("/")[0] } : c.params;
    const id = "s_" + ulid(Date.now(), rand);
    const role = p.role || "worker";
    const name = p.item ? String(p.item).replace("/", "-") : `${p.plan || "adhoc"}-${role === "planner" ? "plan" : role}`;
    const plan = p.plan ? st.plans.find(x => x.id === p.plan) : null;
    const pane = nextPane(p.workspace || "Work", name);
    const s: Sess = {
      id, harness: p.harness || "claude", harness_session: null, role, name, plan: p.plan || null, item: p.item || null, state: "starting", status: "unknown",
      blocked_kind: null, blocked_text: null, pane, perm: p.perm || (role === "planner" ? "ask" : "reviewed"), contract_via: null, status_at: null,
      created_at: now(), last_milestone_at: null, model: p.model || null, composer_dirty: false, restored: false, has_news: false, unavailable: {},
      snip: `herd: starting ${p.harness || "claude"} for ${p.item || p.plan || role}`, turnDone: false,
    };
    st.sessions.set(id, s);
    bindPane(pane, s);
    if (role === "planner" && plan && !plan.planner) plan.planner = id;
    c.result = { session: id, pane, name, harness: s.harness };
    emit("session.started", { subject: subjectOf({ params: { session: id } }), payload: { harness: s.harness, role } });
    start(c);
  }

  function rendered(kind: string, p: Json, s?: Sess): string | null {
    if (kind === "pane.reply") return p.text;
    if (kind === "session.wake") return "You have news: run herd events to read it.";
    if (kind === "nudge.continue") return `You have been resting on ${s?.item || "your item"} with no milestone for a while. Carry on, or run herd ask if you are stuck.`;
    if (kind === "nudge.report") return `Your item ${s?.item || ""} needs its report. Write it with herd report, then mark it ready.`;
    if (kind === "nudge.ci") return `CI is failing on the PR of ${s?.item || "your item"}. Find out why from the failing checks, fix it and push.`;
    if (kind === "nudge.conflict") return `The PR of ${s?.item || "your item"} has a merge conflict with its base branch. Bring the branch up to date, resolve the conflict and push.`;
    if (kind === "nudge.comments") return `There are review comments on the PR of ${s?.item || "your item"} that count. Run: herd item threads ${s?.item || ""}`;
    if (kind === "pr_session.start") return `CI is failing on ${p.repo}#${p.pr}. Work in {worktree}. Find out why from the failing checks, fix it and push.`;
    return null;
  }

  function checkText(text: unknown, max: number) {
    if (typeof text !== "string" || !text.trim()) throw E("bad_request", "text must not be blank", { param: "text" });
    if (new TextEncoder().encode(text).length > max) throw E("bad_request", `text is at most ${max / 1024} KiB`, { param: "text" });
    if (/[\u0000-\u0009\u000b-\u001f\u007f]/.test(text)) throw E("bad_request", "text holds a control character", { param: "text" });
  }

  function submit(p: Json, caller: Caller = OWNER_WEB): Json {
    const id = String(p.id || "");
    if (!/^c_[0-9A-HJKMNP-TV-Z]{26}$/.test(id)) throw E("bad_request", "id: c_ and a ULID", { param: "id" });
    const kind = String(p.kind || "");
    const params = p.params && typeof p.params === "object" ? p.params : {};
    if (!CLASS[kind]) throw E("bad_request", `invalid command kind: ${JSON.stringify(kind)}`, { param: "kind" });
    const old = st.commands.get(id);
    if (old) {
      if (old.kind === kind && JSON.stringify(old.params) === JSON.stringify(params)) return { command: wireCommand(old) };
      throw E("id_conflict", `command ${id} exists with other params`, { command: id });
    }
    if (["pane.answer", "merge", "worktree.remove", "close.done", "rule.exec"].includes(kind))
      throw E("unsupported", `${kind} is not built in this build`, { kind });
    const cls = CLASS[kind];
    if (kind === "lit.force" || kind === "lit.clear") return litSubmit(caller, id, kind, cls, params);
    if (kind === "lane.switch") return laneSwitchSubmit(caller, id, cls, params);
    if (kind === "lane.skip") return laneSkipSubmit(caller, id, cls, params);
    if (kind === "session.take_over" || kind === "session.hand_back" || kind === "session.guard") return guardSubmit(caller, id, kind, cls, params);
    if (kind === "supervisor.mode") return supervisorSubmit(caller, id, cls, params);
    if (kind === "session.adopt") return adoptSubmit(caller, id, cls, params);
    if (kind === "item.close") return itemCloseSubmit(caller, id, cls, params);
    if (caller.kind !== "owner" || caller.channel !== "web") return submitAs(caller, id, kind, cls, params);
    if (PARITY_KINDS.has(kind)) return paritySubmit(id, kind, cls, params, p.dry_run === true);
    if (kind === "grant.create" || kind === "grant.revoke") return grantSubmit(id, kind, cls, params);
    let s: Sess | undefined;
    let resolved = { ...params };
    if ("session" in params) { s = resolveSession(params.session); resolved.session = s.id; }
    if (kind === "message.post") {
      checkText(params.text, 8192);
      s = resolveSession(params.to);
      managed(s, "posts to it");
      if (s.state === "ended") throw E("precondition", `${s.name} has ended`, { reason: "state" });
      resolved = { text: params.text, to: s.id };
    }
    if (kind === "pane.reply") { checkText(params.text, 4096); managed(s!, "types into it"); if (s!.status === "blocked" && s!.blocked_kind !== "question") throw E("precondition", "the pane waits on its own prompt: answer it in the pane", { reason: "blocked" }); }
    // The owner may focus any live pane: herd's own, one herd did not start, or a pane id.
    if (kind === "pane.focus") {
      if (s && s.state !== "live") throw E("precondition", `session ${s.id} is ${s.state}, not live`, { reason: "state" });
      if (!s && (typeof params.pane !== "string" || !params.pane.trim())) throw E("bad_request", "pane.focus: give session or pane", { param: "session" });
      if (st.herdr !== "connected") throw E("unavailable", "herdr cannot be reached", { what: "herdr" });
    }
    // The owner at the board may move, swap and resize any pane: params only here; what
    // herdr says comes when the command runs.
    if (LAYOUT_KINDS.has(kind)) {
      const line = (k: string, v: unknown) => { if (typeof v !== "string" || !v.trim() || v.length > 64) throw E("bad_request", `${kind}: ${k} is a pane id`, { param: k }); };
      line("pane", params.pane);
      if (kind === "pane.move") {
        line("tab", params.tab);
        if (params.target != null) line("target", params.target);
        if (params.split !== "right" && params.split !== "down") throw E("bad_request", "split is right or down", { param: "split" });
        if (params.ratio != null && !(params.ratio >= 0.1 && params.ratio <= 0.9)) throw E("bad_request", "ratio is 0.1 to 0.9", { param: "ratio" });
      }
      if (kind === "pane.swap") line("target", params.target);
      if (kind === "pane.resize") {
        if (!["left", "right", "up", "down"].includes(params.direction)) throw E("bad_request", "direction is left, right, up or down", { param: "direction" });
        if (!(params.amount >= 0.01 && params.amount <= 0.5)) throw E("bad_request", "amount is 0.01 to 0.5", { param: "amount" });
      }
      if (st.herdr !== "connected") throw E("unavailable", "herdr cannot be reached", { what: "herdr" });
    }
    if (kind === "session.wake") { managed(s!, "wakes it"); if (!s!.has_news) throw E("precondition", `${s!.name} has no unread news`, { reason: "already_read" }); }
    if (kind === "session.restart") { if (s!.restored) throw E("precondition", "Close the restored pane yourself, then restart.", { reason: "in_use" }); managed(s!, "restarts it"); if (!s!.harness_session) throw E("precondition", "no harness session id to resume", { reason: "no_harness_session" }); if (s!.state === "live" && !resting(s!)) throw E("precondition", `${s!.name} is working: it can be restarted when it rests`, { reason: "busy" }); }
    if (kind === "session.close") { managed(s!, "closes it"); if (s!.state !== "live") throw E("precondition", `${s!.name} is not live`, { reason: "state" }); }
    if (kind.startsWith("nudge.")) managed(s!, "nudges it");
    // A forge nudge needs an item with a PR, as herdd says (no_pr).
    if (FORGE_KINDS.has(kind) && !prRows().some(r => r.session && r.session.id === s!.id)) throw E("precondition", `${s!.name} works on no PR`, { reason: "no_pr" });
    // dispatch.next starts the worker of a todo item whose dependencies are done, as herdd says.
    if (kind === "dispatch.next") {
      const it = typeof params.item === "string" ? st.items.get(params.item) : undefined;
      if (!it) throw E("not_found", `no item ${params.item}`, { item: params.item });
      if (it.state !== "todo") throw E("precondition", `item ${it.id} is ${it.state}, not todo`, { reason: "state" });
      if ([...st.sessions.values()].some(x => x.item === it.id && x.role === "worker" && x.state !== "ended")) throw E("precondition", `item ${it.id} has a worker session`, { reason: "worker_exists" });
    }
    // review.start starts a reviewer for a ready item's PR, as herdd says.
    if (kind === "review.start") {
      const it = typeof params.item === "string" ? st.items.get(params.item) : undefined;
      if (!it) throw E("not_found", `no item ${params.item}`, { item: params.item });
      if (it.state !== "ready") throw E("precondition", `item ${it.id} is ${it.state}, not ready`, { reason: "state" });
    }
    if (kind === "pr_session.start") {
      const row = prRows().find(r => r.repo === params.repo && r.number === params.pr);
      if (!row || row.state !== "open") throw E("precondition", `${params.repo}#${params.pr} is not open`, { reason: "state" });
      if (row.session) throw E("precondition", `${params.repo}#${params.pr} has a live session`, { reason: "worker_exists" });
    }
    // A held session: herd types nothing into it, the owner's own request included (a close
    // with force types nothing).
    if (s && s.guard && s.guard.mode === "held" && TYPING_KINDS.has(kind) && !(kind === "session.close" && params.force)) {
      const c: Cmd = { id, kind, class: cls, params: resolved, ...OWNER, cause: null, status: "refused", level: levelOf(kind), reason: "held", rendered: null, created_at: now(), expires_at: null, result: null, parked: s.guard.since };
      st.commands.set(id, c);
      cmdEvent("cmd.decided", c, OWNER);
      return { command: wireCommand(c) };
    }
    const t = Date.now();
    const c: Cmd = {
      id, kind, class: cls, params: resolved, ...OWNER, cause: null, status: "done", level: null, reason: null,
      rendered: rendered(kind, resolved, s), created_at: iso(t), expires_at: cls === "act" || (cls === "loosen" && kind !== "ack") ? iso(t + 600000) : null, result: null,
    };
    st.commands.set(id, c);
    if (cls === "record") {
      if (kind === "message.post") { s!.has_news = true; emit("message.posted", { ...OWNER, cause: id, subject: subjectOf({ params: { session: s!.id } }), payload: { from: "owner", text: resolved.text } }); }
      else emit(kind.replace(/\.[a-z]+$/, ".changed"), { ...OWNER, cause: id, subject: subjectOf(c), payload: { set: resolved } });
    } else if (kind === "policy.pause") {
      st.paused = true;
      const detail = typeof params.reason === "string" && params.reason.trim() ? params.reason.trim() : null;
      emit("policy.tightened", { ...OWNER, cause: id, payload: detail ? { detail, what: "pause" } : { what: "pause" } });
    } else if (kind === "policy.resume") {
      st.paused = false;
      // The owner's own resume raises no notice (I4).
      emit("policy.loosened", { ...OWNER, cause: id, payload: { what: "resume" } });
      for (const x of st.commands.values()) if (x.status === "approved" && x.held && x.params.session) { const hs = st.sessions.get(x.params.session); if (hs) later(100, () => typeHeld(hs)); }
    } else {
      // An owner's act on the web: the request is the click.
      c.status = "approved";
      if (st.paused) { c.status = "suggested"; c.level = levelOf(kind) ?? "click"; c.reason = "paused"; cmdEvent("cmd.decided", c, OWNER); }
      else { cmdEvent("cmd.decided", c, OWNER); run(c); }
    }
    return { command: wireCommand(c) };
  }

  /** The owner's plan.register, item.create, item.set, facts.refresh and item.verdict, as herdd
   * checks and records them, and pr.merge with its dry run: herd's checks of a merge on the
   * item, its holds first, with [merge] read from the approved policy.toml, as herd reads it. */
  function paritySubmit(id: string, kind: string, cls: string, params: Json, dry: boolean): Json {
    const t = Date.now();
    const c: Cmd = { id, kind, class: cls, params: clone(params), ...OWNER, cause: null, status: "done", level: null, reason: null, rendered: null, created_at: iso(t), expires_at: null, result: null };
    const itemOf = (v: unknown) => { const i = typeof v === "string" ? st.items.get(v) : undefined; if (!i) throw E("not_found", `no item ${v}`, { item: v }); return i; };
    const oneLine = (v: unknown, param: string, max = 200) => { if (v != null && (typeof v !== "string" || !v.trim() || v.length > max || /[\u0000-\u001f\u007f]/.test(v))) throw E("bad_request", `${param}: one line of at most ${max} characters`, { param }); };
    const qualify = (plan: string, d: string) => (d.includes("/") ? d : `${plan}/${d}`);
    if (kind === "plan.register") {
      if (typeof params.plan !== "string" || !/^[a-z0-9][a-z0-9_-]{0,63}$/.test(params.plan)) throw E("bad_request", "plan: lowercase letters, digits, - and _", { param: "plan" });
      oneLine(params.title, "title");
      if (!st.plans.some(x => x.id === params.plan)) {
        if (!params.create) throw E("not_found", `no plan ${params.plan}`, { plan: params.plan }, `herd register ${params.plan} --create`);
        st.plans.push({ id: params.plan, title: params.title || "", state: "active", planner: null });
        emit("plan.registered", { ...OWNER, cause: id, subject: { plan: params.plan }, payload: {} });
      }
    } else if (kind === "item.create") {
      const plan = st.plans.find(x => x.id === params.plan);
      if (!plan) throw E("not_found", `no plan ${params.plan}`, { plan: params.plan });
      if (typeof params.key !== "string" || !/^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/.test(params.key)) throw E("bad_request", "key: letters, digits, ., - and _", { param: "key" });
      oneLine(params.title, "title");
      const iid = `${plan.id}/${params.key}`;
      if (st.items.has(iid)) throw E("precondition", `item ${iid} exists`, { reason: "exists" });
      const RULES: Record<string, string> = { pr: "pr_merged", direct: "commit_on_default", research: "report_accepted", task: "manual" };
      if (params.kind != null && !RULES[params.kind]) throw E("bad_request", "kind: pr, direct, research or task", { param: "kind" });
      const deps = (params.depends_on || []).map((d: string) => qualify(plan.id, d));
      const it = { id: iid, plan: plan.id, key: params.key, title: params.title || "", done_rule: params.kind ? RULES[params.kind] : "manual", state: "todo", repo: params.repo ?? null, ticket: null, branch: null, pr: null, head_sha: null, land_sha: null, verdict: null, depends_on: deps, startable: !deps.length, note_path: params.note_path ?? null, updated_at: now() };
      st.items.set(iid, it);
      emit("item.created", { ...OWNER, cause: id, subject: { plan: plan.id, item: iid }, payload: { done_rule: it.done_rule } });
    } else if (kind === "item.set") {
      const i = itemOf(params.item);
      const set: Record<string, unknown> = params.set && typeof params.set === "object" ? params.set : {};
      for (const [k, v] of Object.entries(set)) {
        if (!/^[a-z_]+$/.test(k) || typeof v !== "string") throw E("bad_request", "set: lowercase keys with text values", { param: "set" });
        if (k === "pr") { if (!/^[0-9]+$/.test(v)) throw E("bad_request", "set: pr is a number", { param: "set" }); i.pr = Number(v); }
        else i[k] = v;
      }
      const add = (params.deps_add || []).map((d: string) => qualify(i.plan, d)), drop = (params.deps_remove || []).map((d: string) => qualify(i.plan, d));
      i.depends_on = [...new Set([...(i.depends_on || []).filter((d: string) => !drop.includes(d)), ...add])];
      i.updated_at = now();
      // As herd's store does: the changed fields as an object, then one event per dependency.
      if (Object.keys(set).length) emit("item.changed", { ...OWNER, cause: id, subject: { plan: i.plan, item: i.id }, payload: { set } });
      for (const d of add) emit("item.changed", { ...OWNER, cause: id, subject: { plan: i.plan, item: i.id }, payload: { set: { deps_add: [d] } } });
      for (const d of drop) emit("item.changed", { ...OWNER, cause: id, subject: { plan: i.plan, item: i.id }, payload: { set: { deps_remove: [d] } } });
    } else if (kind === "facts.refresh") {
      if (params.plan != null) { if (!st.plans.some(x => x.id === params.plan)) throw E("not_found", `no plan ${params.plan}`, { plan: params.plan }); }
      else itemOf(params.item);
      c.result = { refreshed: true };
    } else if (kind === "item.verdict") {
      const i = itemOf(params.item);
      if (params.verdict !== "merge" && params.verdict !== "fix") throw E("bad_request", "verdict: merge or fix", { param: "verdict" });
      if (typeof params.sha !== "string" || params.sha.length < 7) throw E("bad_request", "sha: at least 7 characters", { param: "sha" });
      if (i.state === "done" || i.state === "closed") throw E("precondition", `item ${i.id} is ${i.state}`, { reason: "state" });
      const head = i.head_sha || "";
      const counted = !!head && (head.startsWith(params.sha) || params.sha.startsWith(head));
      if (counted) { i.verdict = params.verdict; if (params.verdict === "fix" && i.state === "ready") i.state = "draft"; }
      c.result = { counted, head: head || null };
      emit("item.verdict", { ...OWNER, cause: id, subject: { plan: i.plan, item: i.id }, payload: { verdict: params.verdict, sha: params.sha, counted } });
    } else if (kind === "pr.merge") {
      const i = itemOf(params.item);
      if (i.done_rule !== "pr_merged") throw E("precondition", `item ${i.id} is not a pr item`, { reason: "done_rule" });
      // As herd-exec's merge::held: a breaker's, a band's, a lit.force's or a hard stop's hold
      // (or one of a source herd doesn't know) stops every merge of the item, the owner's too.
      const stop = (st.lit.get(i.id) || []).filter(h => !["move", "budget", "takeover"].includes(h.source));
      if (stop.length) {
        const what = (h: Hold) => (h.source === "breaker" ? `a breaker (${h.reason})` : h.source === "band" ? `its lane's band (${h.reason})` : h.source === "force" ? `a lit.force (${h.reason})` : h.source === "hard_stop" ? `a hard stop (${h.reason})` : `a ${h.source} hold (${h.reason})`);
        const [it, them] = stop.length === 1 ? ["it", "that hold"] : ["them", "those holds"];
        throw E("precondition", `item ${i.id} is held by ${stop.map(what).join(" and ")}, so herd merges it for nobody until you lift ${them}: clear ${it} on the item's panel, or run herd item lit ${i.id} --clear ${stop.map(h => "--hold " + h.id).join(" ")}`, { reason: "held" });
      }
      if (i.state !== "ready") throw E("precondition", `item ${i.id} is ${i.state}: herd merges only a ready item`, { reason: "state" });
      if (!i.repo || !i.pr) throw E("precondition", `item ${i.id} records no pull request`, { reason: "pr" });
      let merge: Json = {};
      ensureFiles();
      try { merge = (Bun.TOML.parse(acked.get("policy.toml") || "") as Json).merge || {}; } catch { merge = {}; }
      const way = (merge.queue || []).includes(i.repo) ? "queue" : (merge.direct || []).includes(i.repo) ? "direct" : null;
      if (!way) throw E("precondition", `policy.toml's [merge] does not name ${i.repo}: herd merges nothing there`, { reason: "merge_off" });
      const sha = i.head_sha || "";
      if (params.sha && !sha.startsWith(params.sha)) throw E("precondition", `the ready gate passed ${i.repo}#${i.pr} at ${sha.slice(0, 7)}, not ${params.sha}`, { reason: "sha" });
      c.params = { item: i.id, sha };
      c.level = levelOf("merge") ?? "click";
      c.expires_at = iso(t + 600000);
      c.status = st.paused ? "suggested" : "approved";
      if (st.paused) c.reason = "paused";
      if (dry) return { command: wireCommand(c), dry_run: true };
      st.commands.set(id, c);
      cmdEvent("cmd.decided", c, OWNER);
      if (!st.paused) {
        c.status = "done";
        c.result = way === "queue" ? { act: "queue", head: sha, queued: true, position: 1 } : { act: "direct", head: sha, merged: true, method: "squash", merge_sha: "m" + sha.slice(1) };
        cmdEvent("cmd.finished", c);
      }
      return { command: wireCommand(c) };
    }
    if (dry) return { command: wireCommand(c), dry_run: true };
    st.commands.set(id, c);
    return { command: wireCommand(c) };
  }

  /** When a lane.switch's dim and dark switches end: `expires_at`, else its preset's own
   * length from its start; NaN when it has neither. */
  function switchEnd(params: Json, starts: number): number {
    if (params.expires_at != null) return Date.parse(params.expires_at);
    const len = params.preset != null ? PRESET_LENGTHS[params.preset] : undefined;
    if (!len) return NaN;
    return len.until ? nextAt(len.until, ["mon", "tue", "wed", "thu", "fri", "sat", "sun"], starts) : starts + 3 * 3600000;
  }

  /** lane.switch, as herdd checks it for every caller: each lane in policy.toml and able to
   * take its light, an end for dim and dark (or a preset's own length) and none for lit, a
   * later start only for dim and dark, and a preset's very lights. The owner's runs at once,
   * and so does one that only turns lanes lit; anyone else's waits. */
  function laneSwitchSubmit(caller: Caller, id: string, cls: string, params: Json): Json {
    const lights: Record<string, string> = params.lights && typeof params.lights === "object" ? params.lights : {};
    const names = Object.keys(lights);
    if (!names.length) throw E("bad_request", "lane.switch: lights: name at least one lane", { param: "lights" });
    for (const n of names) {
      const lane = LANES.find(l => l.name === n);
      if (!lane) throw E("bad_request", `policy.toml has no lane ${n}`, { param: "lights" });
      const light = lights[n]!;
      if (!["lit", "dim", "dark"].includes(light)) throw E("bad_request", `lane.switch: lights: lane ${n}: ${JSON.stringify(light)} is not lit, dim or dark`, { param: "lights" });
      if (light !== "lit" && !Object.keys(lane[light as "dim" | "dark"]).length) throw E("bad_request", `lane ${n} raises nothing when ${light} (policy.toml)`, { param: "lights" });
    }
    const onlyLit = names.every(n => lights[n] === "lit");
    const t = Date.now();
    if (onlyLit && params.expires_at != null) throw E("bad_request", "lane.switch: expires_at: only with a lane set to dim or dark: lit ends a switch, it makes none", { param: "expires_at" });
    if (onlyLit && params.starts_at != null) throw E("bad_request", "lane.switch: starts_at: only with a lane set to dim or dark: lit applies at once", { param: "starts_at" });
    const starts = params.starts_at != null ? Date.parse(params.starts_at) : t;
    if (Number.isNaN(starts) || (params.starts_at != null && starts <= t)) throw E("bad_request", "a later start must be later than now", { param: "starts_at" });
    if (params.preset != null) {
      const want = presetLights()[params.preset];
      if (!/^[a-z0-9][a-z0-9-]{0,31}$/.test(String(params.preset))) throw E("bad_request", "lane.switch: preset: a lane name", { param: "preset" });
      if (!want) throw E("bad_request", `policy.toml has no preset ${params.preset} ([presets])`, { param: "preset" });
      if (JSON.stringify(Object.entries(want).sort()) !== JSON.stringify(Object.entries(lights).sort())) throw E("bad_request", `the preset ${params.preset} sets every lane: ${Object.entries(want).map(([n, l]) => n + " " + l).join(", ")} (policy.toml)`, { param: "lights" });
    }
    if (!onlyLit) {
      if (params.expires_at == null && params.preset == null) throw E("bad_request", "lane.switch: expires_at: a lane set to dim or dark needs an end: a switch always ends", { param: "expires_at" });
      const ends = switchEnd(params, starts);
      if (params.expires_at == null && Number.isNaN(ends)) throw E("bad_request", `the preset ${params.preset} has no length in policy.toml: give an end`, { param: "expires_at" });
      if (Number.isNaN(ends)) throw E("bad_request", "lane.switch: expires_at: not an RFC 3339 time", { param: "expires_at" });
      if (ends <= starts) throw E("bad_request", "a switch must end later than it starts", { param: "expires_at" });
    }
    const owner = caller.kind === "owner" && caller.channel === "web";
    const who = owner ? OWNER : { actor: { kind: caller.kind, id: "" }, channel: caller.channel };
    const c: Cmd = { id, kind: "lane.switch", class: cls, params: { ...params }, ...who, cause: null, status: "done", level: null, reason: null, rendered: null, created_at: iso(t), expires_at: null, result: null };
    st.commands.set(id, c);
    if (!owner && !onlyLit) {
      c.status = "suggested"; c.reason = "the owner confirms in the web app"; c.expires_at = iso(t + 600000);
      cmdEvent("cmd.decided", c, who);
      return { command: wireCommand(c) };
    }
    cmdEvent("cmd.decided", c, who);
    setLights(c, who);
    return { command: wireCommand(c) };
  }

  /** lane.skip, a tightening for every caller: the docs schedule's next opening doesn't
   * happen. */
  function laneSkipSubmit(caller: Caller, id: string, cls: string, params: Json): Json {
    if (params.lane !== "docs") throw E("bad_request", `lane ${params.lane} has no schedule in policy.toml`, { param: "lane" });
    const t = Date.now();
    const sc = docsSchedule();
    const window = Date.parse(sc.next);
    st.skipped.push(window);
    const who = caller.kind === "owner" && caller.channel === "web" ? OWNER : { actor: { kind: caller.kind, id: "" }, channel: caller.channel };
    const c: Cmd = { id, kind: "lane.skip", class: cls, params: { ...params }, ...who, cause: null, status: "done", level: null, reason: null, rendered: null, created_at: iso(t), expires_at: null, result: { lane: "docs", window: sc.next, until: sc.ends } };
    st.commands.set(id, c);
    cmdEvent("cmd.decided", c, who);
    emit("lane.skipped", { ...who, cause: id, payload: { lane: "docs", window: sc.next, why: "skipped", command: id } });
    return { command: wireCommand(c) };
  }

  /** Sets each lane's light of a lane.switch: the lane's live switches end, and dim or dark
   * gets a new switch of its whole table, ending at its end or the lane's max_hours; a lane
   * turned lit loses its later start. With starts_at it stores the later starts instead. */
  function setLights(c: Cmd, who: Json) {
    const t = Date.now();
    const lights: Record<string, string> = c.params.lights;
    const out: Json[] = [], revoked: string[] = [];
    if (c.params.starts_at != null) {
      const starts = Date.parse(c.params.starts_at);
      const ends = switchEnd(c.params, starts);
      for (const [name, light] of Object.entries(lights)) {
        const lane = LANES.find(l => l.name === name)!;
        const until = light === "lit" ? null : iso(Math.min(ends, starts + lane.max_hours * 3600000));
        st.starts.set(name, { light, from: iso(starts), until, command: c.id });
        emit("policy.loosened", { ...who, cause: c.id, payload: { what: "start", detail: name, light, starts_at: iso(starts), until, command: c.id } });
        out.push({ lane: name, light, from: iso(starts), until });
      }
      c.result = { lights: out, starts_at: iso(starts), revoked };
      return;
    }
    for (const [name, light] of Object.entries(lights)) {
      const lane = LANES.find(l => l.name === name)!;
      for (const g of liveGrants().filter(x => x.origin === "lane" && x.lane === name)) {
        g.revoked_at = iso(t);
        revoked.push(g.id);
        emit("grant.ended", { ...who, cause: c.id, payload: { grant: g.id, why: "revoked" } });
        emit("policy.tightened", { ...who, cause: c.id, payload: { detail: g.id, what: "grant" } });
      }
      if (light === "lit") {
        const start = st.starts.get(name);
        if (start) {
          st.starts.delete(name);
          emit("policy.tightened", { ...who, cause: c.id, payload: { what: "start", detail: name, why: "lit", command: start.command } });
        }
        out.push({ lane: name, light, grant: null, until: null });
        continue;
      }
      const ends = Math.min(switchEnd(c.params, t), t + lane.max_hours * 3600000);
      const g = { id: "c_" + ulid(t, rand), origin: "lane", lane: name, light, kinds: Object.keys(lane[light as "dim" | "dark"]), level: "auto", plan: null, repo: null, created_at: iso(t), expires_at: iso(ends) };
      st.grants.push(g);
      emit("grant.created", { ...who, cause: c.id, payload: { expires_at: g.expires_at, grant: g.id, kinds: g.kinds, lane: name, level: "auto", light } });
      emit("policy.loosened", { ...who, cause: c.id, payload: { detail: g.id, what: "grant" } });
      out.push({ lane: name, light, grant: g.id, until: g.expires_at });
    }
    c.result = { lights: out, revoked };
  }

  /** The owner's grant.create and grant.revoke on the web, as herdd answers them. */
  function grantSubmit(id: string, kind: string, cls: string, params: Json): Json {
    const t = Date.now();
    const c: Cmd = { id, kind, class: cls, params: { ...params }, ...OWNER, cause: null, status: "done", level: null, reason: null, rendered: null, created_at: iso(t), expires_at: null, result: null };
    if (kind === "grant.create" && params.origin === "lane") {
      // A switch: held to its lane's table for the light and to the lane's max_hours.
      const lane = LANES.find(l => l.name === params.lane);
      if (params.light !== "dim" && params.light !== "dark") throw E("bad_request", "grant.create: light: dim or dark", { param: "light" });
      if (!lane) throw E("bad_request", `policy.toml has no lane ${params.lane}`, { param: "lane" });
      const table = lane[params.light as "dim" | "dark"];
      const kinds: string[] = Array.isArray(params.kinds) && params.kinds.length ? params.kinds : Object.keys(table);
      for (const k of kinds) if (!(k in table)) throw E("bad_request", `${k} is not in the ${params.light} table of lane ${lane.name} (policy.toml)`, { param: "kinds" });
      if (!kinds.length) throw E("bad_request", `lane ${lane.name} raises nothing when ${params.light} (policy.toml)`, { param: "light" });
      const ends = Date.parse(params.expires_at);
      if (Number.isNaN(ends)) throw E("bad_request", "grant.create: expires_at: not an RFC 3339 time", { param: "expires_at" });
      if (ends <= t) throw E("bad_request", "a grant must end later than now", { param: "expires_at" });
      if (ends - t > lane.max_hours * 3600000 + 60000) throw E("bad_request", `a switch of lane ${lane.name} lasts at most ${lane.max_hours} hours (policy.toml [[lane]] max_hours)`, { param: "expires_at" });
      const g = { id, origin: "lane", lane: lane.name, light: params.light, kinds: [...kinds], level: params.level || "auto", plan: null, repo: null, created_at: iso(t), expires_at: iso(ends) };
      st.commands.set(id, c);
      st.grants.push(g);
      cmdEvent("cmd.decided", c, OWNER);
      emit("grant.created", { ...OWNER, cause: id, payload: { expires_at: ends, grant: id, kinds: g.kinds, lane: g.lane, level: g.level, light: g.light } });
      emit("policy.loosened", { ...OWNER, cause: id, payload: { detail: id, what: "grant" } });
      return { command: wireCommand(c) };
    }
    if (kind === "grant.create") {
      if (params.origin !== "away") throw E("bad_request", "grant.create: origin: away or lane", { param: "origin" });
      const kinds = Array.isArray(params.kinds) ? params.kinds : [];
      if (!kinds.length) throw E("bad_request", "grant.create: kinds: name at least one act kind", { param: "kinds" });
      for (const k of kinds) if (!AWAY.kinds.includes(k) && !AWAY.new_work.includes(k)) throw E("bad_request", `${k} is not in policy.toml [away] kinds or new_work`, { param: "kinds" });
      if (params.level !== undefined && !["click", "auto"].includes(params.level)) throw E("bad_request", "grant.create: level: click or auto", { param: "level" });
      const ends = Date.parse(params.expires_at);
      if (Number.isNaN(ends)) throw E("bad_request", "grant.create: expires_at: not an RFC 3339 time", { param: "expires_at" });
      if (ends <= t) throw E("bad_request", "a grant must end later than now", { param: "expires_at" });
      if (ends - t > AWAY.max_hours * 3600000 + 60000) throw E("bad_request", `a grant lasts at most ${AWAY.max_hours} hours (policy.toml [away] max_hours)`, { param: "expires_at" });
      const g = { id, origin: "away", kinds: [...kinds], level: params.level || "auto", plan: params.plan ?? null, repo: params.repo ?? null, created_at: iso(t), expires_at: iso(ends) };
      st.commands.set(id, c);
      st.grants.push(g);
      cmdEvent("cmd.decided", c, OWNER);
      emit("grant.created", { ...OWNER, cause: id, subject: { plan: g.plan }, payload: { expires_at: ends, grant: id, kinds: g.kinds, level: g.level } });
      // The owner's own grant raises no notice (I4).
      emit("policy.loosened", { ...OWNER, cause: id, subject: { plan: g.plan }, payload: { detail: id, what: "grant" } });
      return { command: wireCommand(c) };
    }
    const hasGrant = typeof params.grant === "string", hasOrigin = typeof params.origin === "string";
    if (hasGrant === hasOrigin) throw E("bad_request", "grant.revoke: grant: give grant or origin, exactly one", { param: "grant" });
    if (hasOrigin && params.origin !== "away" && params.origin !== "lane") throw E("bad_request", "grant.revoke: origin: away or lane", { param: "origin" });
    if (hasGrant && !st.grants.some(g => g.id === params.grant)) throw E("not_found", `no grant ${params.grant}`, { grant: params.grant });
    const ids = hasGrant ? [params.grant] : liveGrants().filter(g => g.origin === params.origin).map(g => g.id);
    st.commands.set(id, c);
    cmdEvent("cmd.decided", c, OWNER);
    const revoked: string[] = [];
    // As herdd: a grant revoked already is kept and ends nothing again (done, revoked: []).
    for (const gid of ids) {
      const g = st.grants.find(x => x.id === gid);
      if (!g || g.revoked_at) continue;
      g.revoked_at = iso(t);
      revoked.push(gid);
      emit("grant.ended", { ...OWNER, cause: id, subject: { plan: g.plan }, payload: { grant: gid, why: "revoked" } });
      emit("policy.tightened", { ...OWNER, cause: id, subject: { plan: g.plan }, payload: { detail: gid, what: "grant" } });
    }
    c.result = { revoked };
    return { command: wireCommand(c) };
  }

  /** The place of a caller's lit.force among an item's holds, as herdd names it. */
  const holderOf = (by: { kind: string; id: string }) => (by.id ? `${by.kind}:${by.id}` : by.kind);

  /** Makes a hold on an item, as herdd's store does. A hold of the source `move` is herd's
   * one hold of that source; a `force` is the hold of the caller who made it, and takes the
   * place of that caller's earlier one only. Returns the hold and whether anything changed. */
  function holdLit(item: Json, source: "move" | "force", by: { kind: string; id: string }, reason: string, who: Json, cause: string | null): [Hold, boolean] {
    const id = source === "force" ? `force:${holderOf(by)}` : source;
    const holds = st.lit.get(item.id) || [];
    const there = holds.find(h => h.id === id);
    if (there && there.reason === reason && there.by.kind === by.kind && there.by.id === by.id) return [there, false];
    const hold: Hold = { id, source, reason, by: { kind: by.kind, id: by.id }, at: iso(Date.now()) };
    st.lit.set(item.id, [...holds.filter(h => h.id !== id), hold]);
    emit("policy.tightened", { ...who, cause, subject: { plan: item.plan, item: item.id }, payload: { by: hold.by, detail: item.id, hold: id, reason, source, what: "lit" } });
    return [hold, true];
  }

  /** The holds of an item a lit.clear lifts: the ones it names, each there and reading as
   * named, or all of them when it names none. One that is gone or reads differently refuses
   * the whole clear (`precondition`, reason `changed`). */
  function holdsToLift(item: Json, named: unknown): Hold[] {
    const holds = st.lit.get(item.id) || [];
    if (named === undefined) return holds.slice();
    if (!Array.isArray(named) || !named.length) throw E("bad_request", "lit.clear: holds: name at least one hold, or leave holds out to clear them all", { param: "holds" });
    const changed = (message: string) => E("precondition", message, { reason: "changed" });
    return named.map((n: Json, k: number) => {
      if (!n || typeof n.id !== "string" || !n.id) throw E("bad_request", "lit.clear: holds: each names a hold by its id", { param: "holds.id" });
      if (named.slice(0, k).some((x: Json) => x && x.id === n.id)) throw E("bad_request", `lit.clear: holds: the hold ${n.id} is named twice`, { param: "holds" });
      const h = holds.find(x => x.id === n.id);
      if (!h) throw changed(`item ${item.id} has no hold ${n.id} now: file a new clear for what holds it`);
      const same = (n.source === undefined || n.source === h.source) && (n.reason === undefined || n.reason === h.reason) && (n.at === undefined || n.at === h.at)
        && (n.by === undefined || (n.by && n.by.kind === h.by.kind && n.by.id === h.by.id));
      if (!same) throw changed(`the hold ${n.id} of item ${item.id} reads differently now (${h.reason}): file a new clear for it`);
      return h;
    });
  }

  /** Lifts holds from an item for the lit.clear `c`: one policy.loosened that lists them and
   * says how many are left, and the notice of a loosening unless the clear is the owner's
   * own (I4). */
  function liftHolds(c: Cmd, item: Json, lift: Hold[]) {
    const left = (st.lit.get(item.id) || []).filter(h => !lift.includes(h));
    if (lift.length) {
      if (left.length) st.lit.set(item.id, left); else st.lit.delete(item.id);
      emit("policy.loosened", { ...OWNER, cause: c.id, subject: { plan: item.plan, item: item.id }, payload: { detail: item.id, holds: clone(lift), left: left.length, what: "lit" } });
      const ids = lift.map(h => h.id).join(", ");
      const text = left.length ? `${ids} lifted from ${item.id}, which is still forced Lit: ${left.length} other hold${left.length === 1 ? " holds" : "s hold"} it` : `${item.id} is no longer forced Lit (${ids} lifted): the switch of its lane applies to it again`;
      if (c.actor.kind !== "owner") emit("notice.raised", { ...OWNER, cause: c.id, payload: { kind: "loosened", text } });
    }
    c.result = { cleared: clone(lift), holds: clone(left) };
  }

  /** lit.force and lit.clear. A lit.force runs at once for every caller and makes that
   * caller's own hold. A lit.clear runs at once for the owner on the web; from anyone else
   * it waits for the owner, and names in full every hold it asks to lift. */
  function litSubmit(caller: Caller, id: string, kind: string, cls: string, params: Json): Json {
    if (typeof params.item !== "string" || !params.item) throw E("bad_request", `${kind}: item: an item id`, { param: "item" });
    const reason = typeof params.reason === "string" ? params.reason.trim() : "";
    if (kind === "lit.force" && !reason) throw E("bad_request", "lit.force: reason: say why the item is forced Lit", { param: "reason" });
    if (kind === "lit.clear" && Object.keys(params).some(k => k !== "item" && k !== "holds")) throw E("bad_request", "lit.clear takes item and holds", { param: Object.keys(params).find(k => k !== "item" && k !== "holds") });
    const i = st.items.get(params.item);
    if (!i) throw E("not_found", `no item ${params.item}`, { item: params.item });
    const owner = caller.kind === "owner" && caller.channel === "web";
    const who = owner ? OWNER : { actor: { kind: caller.kind, id: "" }, channel: caller.channel };
    const c: Cmd = { id, kind, class: cls, params: { ...params }, ...who, cause: null, status: "done", level: null, reason: null, rendered: null, created_at: iso(Date.now()), expires_at: null, result: null };
    if (kind === "lit.force") {
      st.commands.set(id, c);
      cmdEvent("cmd.decided", c, who);
      const [hold, forced] = holdLit(i, "force", who.actor, reason, who, id);
      c.result = { forced, hold: clone(hold) };
      return { command: wireCommand(c) };
    }
    const lift = holdsToLift(i, params.holds);
    if (owner) {
      st.commands.set(id, c);
      cmdEvent("cmd.decided", c, who);
      liftHolds(c, i, lift);
      return { command: wireCommand(c) };
    }
    if (!lift.length) throw E("precondition", `item ${i.id} is not forced Lit`, { reason: "state" });
    // The waiting clear names every hold it asks to lift, as herd reads it now.
    c.params = { holds: clone(lift), item: i.id };
    c.status = "suggested"; c.reason = "the owner confirms in the web app"; c.expires_at = iso(Date.now() + 600000);
    st.commands.set(id, c);
    cmdEvent("cmd.decided", c, who);
    return { command: wireCommand(c) };
  }

  /** item.close, as herdd answers it (data.md section 4, "Closing an item"): it runs at once
   * for the owner on the web and for a shell, and a session's is refused. A done item and an
   * item a session works on are not closed; a closed one answers `already`. */
  function itemCloseSubmit(caller: Caller, id: string, cls: string, params: Json): Json {
    const extra = Object.keys(params).find(k => k !== "item" && k !== "reason");
    if (extra) throw E("bad_request", "item.close takes item and reason", { param: extra });
    if (typeof params.item !== "string" || !params.item) throw E("bad_request", "item.close: item: an item id", { param: "item" });
    const r = params.reason;
    if (r != null && (typeof r !== "string" || !r.trim() || new TextEncoder().encode(r).length > 200 || /[\u0000-\u001f\u007f]/.test(r))) throw E("bad_request", "reason: one line of at most 200 characters", { param: "reason" });
    const i = st.items.get(params.item);
    if (!i) throw E("not_found", `no item ${params.item}`, { item: params.item });
    const owner = caller.kind === "owner" && caller.channel === "web";
    const who = owner ? OWNER : { actor: { kind: caller.kind, id: "" }, channel: caller.channel };
    const c: Cmd = { id, kind: "item.close", class: cls, params: { ...params }, ...who, cause: null, status: "done", level: null, reason: null, rendered: null, created_at: now(), expires_at: null, result: null };
    const keep = () => { st.commands.set(id, c); cmdEvent("cmd.decided", c, who); return { command: wireCommand(c) }; };
    if (!owner && caller.kind !== "local") { c.status = "refused"; c.reason = "not_allowed"; return keep(); }
    if (i.state === "done") throw E("precondition", `item ${i.id} is done: a done item stays done`, { reason: "state" });
    const dependants = [...st.items.values()].filter(x => (x.depends_on || []).includes(i.id) && x.state !== "done" && x.state !== "closed").map(x => x.id).sort();
    if (i.state === "closed") { c.result = { already: true, dependants }; return keep(); }
    const at = [...st.sessions.values()].filter(s => s.item === i.id && (s.state === "starting" || s.state === "live")).map(s => s.id);
    if (at.length) throw E("precondition", `item ${i.id} has a session at work on it (${at.join(", ")}): close it first`, { reason: "live_session", sessions: at }, `herd close ${at[0]}`);
    const from = i.state;
    c.result = { from, dependants };
    keep();
    i.state = "closed"; i.startable = false; i.updated_at = now();
    emit("item.state", { ...who, cause: id, subject: { plan: i.plan, item: i.id }, payload: { from, to: "closed", why: typeof r === "string" ? r : "closed by hand" } });
    return { command: wireCommand(c) };
  }

  /** session.take_over, session.hand_back and session.guard, as herdd answers the owner on the
   * web and a shell (`local`); a session is refused. A take over runs at once and parks the
   * session's waiting acts; a hand back and a guard back to free from a shell wait for the
   * owner, a guard to guarded runs at once. */
  function guardSubmit(caller: Caller, id: string, kind: string, cls: string, params: Json): Json {
    const owner = caller.kind === "owner" && caller.channel === "web";
    if (!owner && caller.kind !== "local") throw E("refused", `only the owner sends ${kind}: in the web app, or with herd from a shell`, { reason: "not_allowed" });
    const s = resolveSession(params.session);
    const who = owner ? OWNER : { actor: { kind: caller.kind, id: "" }, channel: caller.channel };
    const t = Date.now();
    const c: Cmd = { id, kind, class: cls, params: { ...params, session: s.id }, ...who, cause: null, status: "done", level: null, reason: null, rendered: null, created_at: iso(t), expires_at: null, result: null };
    const subject = subjectOf({ params: { session: s.id } });
    const live = () => { managed(s, "holds it"); if (s.state !== "live") throw E("precondition", `session ${s.id} is ${s.state}, not live`, { reason: "state" }); };
    if (kind === "session.take_over") {
      live();
      st.commands.set(id, c);
      cmdEvent("cmd.decided", c, who);
      if (s.guard && s.guard.mode === "held") { c.result = { guard: guardWire(s), parked: [], already: true }; return { command: wireCommand(c) }; }
      const since = iso(t), from = s.guard ? s.guard.mode : "free";
      s.guard = { mode: "held", by: clone(who.actor), since, back_to: from, ...(params.reason ? { reason: String(params.reason) } : {}) };
      const parked: string[] = [];
      for (const x of st.commands.values()) {
        if (x.class !== "act" || x.params.session !== s.id || (x.status !== "suggested" && x.status !== "approved")) continue;
        x.status = "dismissed"; x.reason = "held"; x.held = false; x.parked = since;
        cmdEvent("cmd.finished", x, who);
        parked.push(x.id);
      }
      emit("session.taken_over", { ...who, cause: id, subject, payload: { by: clone(who.actor), from, parked, ...(params.reason ? { reason: String(params.reason) } : {}) } });
      c.result = { guard: guardWire(s), parked };
      return { command: wireCommand(c) };
    }
    if (kind === "session.hand_back") {
      if (!s.guard || s.guard.mode !== "held") throw E("precondition", `session ${s.id} is not held: there is nothing to hand back`, { reason: "state" });
      if (params.note != null) { checkText(params.note, 4096); c.rendered = params.note; }
      st.commands.set(id, c);
      if (!owner) {
        c.status = "suggested"; c.reason = "the owner confirms in the web app"; c.expires_at = iso(t + 600000);
        cmdEvent("cmd.decided", c, who);
        return { command: wireCommand(c) };
      }
      cmdEvent("cmd.decided", c, who);
      handBack(c, s);
      return { command: wireCommand(c) };
    }
    live();
    if (params.mode !== "free" && params.mode !== "guarded") throw E("bad_request", "session.guard: mode: free or guarded", { param: "mode" });
    const cur = s.guard ? s.guard.mode : "free";
    if (cur === "held") throw E("precondition", `session ${s.id} is held: hand it back first, and it goes back to its mode then`, { reason: "held" });
    st.commands.set(id, c);
    if (!owner && params.mode === "free" && cur !== "free") {
      c.status = "suggested"; c.reason = "the owner confirms in the web app"; c.expires_at = iso(t + 600000);
      cmdEvent("cmd.decided", c, who);
      return { command: wireCommand(c) };
    }
    cmdEvent("cmd.decided", c, who);
    setGuard(c, s, who);
    return { command: wireCommand(c) };
  }

  /** Ends the owner's hold: the session goes back to its mode, nothing parked runs as it was,
   * and the note is typed as the owner's pane.reply. Then herd looks again at what it parked
   * of its own. */
  function handBack(c: Cmd, s: Sess) {
    const g = s.guard!;
    const dropped = parkedOf(s).map(x => x.id);
    const reply = c.params.note ? "c_" + ulid(Date.now(), rand) : null;
    emit("session.handed_back", { ...OWNER, cause: c.id, subject: subjectOf({ params: { session: s.id } }), payload: { held_by: clone(g.by), since: g.since, mode: g.back_to, dropped, reply } });
    s.guard = g.back_to === "free" ? null : { mode: g.back_to, by: clone(g.by), since: now(), back_to: "free" };
    for (const v of views.values()) if (v.session === s.id) termEnd(v, "you no longer hold the session");
    c.result = { mode: g.back_to, dropped, reply };
    if (reply) submit({ id: reply, kind: "pane.reply", params: { session: s.id, text: c.params.note } });
    if (g.by.kind !== "herdd" && dropped.length) lookAgain(c, s, dropped, reply);
  }

  /** herd's second look after a hand back of the owner's (wire.md section 8, "Take over and
   * hand back"), once the note's reply has ended: each act it parked of its own, oldest first,
   * is withdrawn when its item is done or closed or it was parked twice, and otherwise filed
   * again from herd, with the parked one as its cause. What came of each is the hand back's
   * `result.again`. Anyone else's parked act stays as it ended. */
  function lookAgain(back: Cmd, s: Sess, dropped: string[], reply: string | null) {
    const r = reply ? st.commands.get(reply) : undefined;
    if (r && !ENDED.has(r.status)) { later(250, () => lookAgain(back, s, dropped, reply)); return; }
    const filed: Cmd[] = [];
    const again: Json[] = [];
    for (const id of dropped) {
      const p = st.commands.get(id);
      if (!p || p.actor.kind !== "herdd") continue;
      const entry: Json = { parked: p.id, kind: p.kind };
      const it = subjectOf(p).item ? st.items.get(subjectOf(p).item) : undefined;
      if (filed.some(x => x.kind === p.kind && JSON.stringify(x.params) === JSON.stringify(p.params))) Object.assign(entry, { withdrawn: "duplicate", why: "herd parked the same act before, and files it again once" });
      else if (it && (it.state === "done" || it.state === "closed")) Object.assign(entry, { withdrawn: "item_" + it.state, why: `its item ${it.id} is ${it.state}` });
      else { const n = refile(p, s); filed.push(p); Object.assign(entry, { command: n.id, status: n.status }); }
      again.push(entry);
    }
    back.result = { ...back.result, again };
  }

  /** An act herd files again in place of a parked one, at its level now: auto runs (at most
   * click while the session is guarded), click and suggest wait for the owner, observe only
   * records it and off refuses it. */
  function refile(p: Cmd, s: Sess): Cmd {
    const t = Date.now();
    const at = levelOf(p.kind);
    const level = at === "auto" && s.guard && s.guard.mode === "guarded" ? "click" : at;
    const c: Cmd = {
      id: "c_" + ulid(t, rand), kind: p.kind, class: p.class, params: clone(p.params), actor: { kind: "herdd", id: "" }, channel: "internal", cause: p.id,
      status: "suggested", level, reason: `level ${level}: waiting for the owner`, rendered: p.rendered, created_at: iso(t), expires_at: iso(t + 600000), result: null,
    };
    st.commands.set(c.id, c);
    if (level === "auto" && !st.paused) { c.status = "approved"; c.reason = "level auto"; cmdEvent("cmd.decided", c); run(c); return c; }
    if (level === "suggest") c.reason = "level suggest: shown, no approve button";
    if (level === "observe") { c.status = "observed"; c.reason = "level observe: recorded, not shown"; }
    if (level === "off" || level == null) { c.status = "refused"; c.reason = "level_off"; }
    cmdEvent("cmd.decided", c);
    return c;
  }

  /** Sets a session's guard to free or guarded. */
  function setGuard(c: Cmd, s: Sess, who: Json) {
    const from = s.guard ? s.guard.mode : "free";
    const mode = c.params.mode;
    c.result = { mode, from };
    if (from === mode) return;
    s.guard = mode === "free" ? null : { mode, by: clone(who.actor), since: now(), back_to: "free" };
    emit(mode === "guarded" ? "policy.tightened" : "policy.loosened", { ...who, cause: c.id, subject: subjectOf({ params: { session: s.id } }), payload: { what: "guard", detail: s.id, mode, from, by: clone(who.actor) } });
  }

  /** cmd.submit from anyone but the owner on the web, as herdd answers a shell on this
   * machine: a pause runs at once, a resume is stored suggested for the owner to confirm, an
   * ack is owner_required. Besides lit.force and lit.clear (litSubmit), the mock takes
   * nothing else from such a caller. */
  /** supervisor.mode as herdd takes it: a mode below the current one (off below on_call below
   * on_shift) runs at once for anyone, a higher one at once from the owner on the web and
   * waits for anyone else. */
  function supervisorSubmit(caller: Caller, id: string, cls: string, params: Json): Json {
    const mode = params.mode;
    const RANK = ["off", "on_call", "on_shift"];
    if (!RANK.includes(mode)) throw E("bad_request", "supervisor.mode: mode: off, on_call or on_shift", { param: "mode" });
    if (mode !== "off" && !st.supervisor.configured) throw E("precondition", "no supervisor is set up: add [supervisor] to rules.toml and approve it on the board", { reason: "no_supervisor" });
    const from = st.supervisor.mode;
    const until = params.until;
    if (until != null) {
      if (typeof until !== "string" || Number.isNaN(Date.parse(until)) || Date.parse(until) <= Date.now()) throw E("bad_request", "until: the end is not in the future", { param: "until" });
      if (RANK.indexOf(mode) <= RANK.indexOf(from)) throw E("precondition", `herd's supervisor is ${from.replace("_", " ")} now: an end bounds only a switch to a higher mode`, { reason: "not_higher" });
    }
    const owner = caller.kind === "owner" && caller.channel === "web";
    const who = owner ? OWNER : { actor: { kind: caller.kind, id: "" }, channel: caller.channel };
    const t = Date.now();
    const c: Cmd = { id, kind: "supervisor.mode", class: cls, params: until ? { mode, until } : { mode }, ...who, cause: null, status: "done", level: null, reason: null, rendered: null, created_at: iso(t), expires_at: null, result: null };
    st.commands.set(id, c);
    if (!owner && RANK.indexOf(mode) > RANK.indexOf(from)) {
      c.status = "suggested"; c.reason = "the owner confirms in the web app"; c.expires_at = iso(t + 600000);
      cmdEvent("cmd.decided", c, who);
      return { command: wireCommand(c) };
    }
    cmdEvent("cmd.decided", c, who);
    if (st.supervisor.mode !== mode || (st.supervisor.until || null) !== (until || null)) {
      st.supervisor.then = until ? from : null;
      st.supervisor.until = until || null;
      st.supervisor.mode = mode;
      emit(RANK.indexOf(mode) < RANK.indexOf(from) ? "policy.tightened" : "policy.loosened", { ...who, cause: id, payload: { what: "supervisor", detail: { mode, from, command: id } } });
    }
    return { command: wireCommand(c) };
  }

  /** One wake of the supervisor that posted a card (tell or act), as herdd records it. */
  function supervisorCard(signal: string, decision: string, text: string, command: string | null, subject: Json, cost: number, ts?: string) {
    const SUP = { actor: { kind: "supervisor", id: "" }, channel: "internal" };
    st.supervisor.wakes++; st.supervisor.usd += cost;
    emit("supervisor.decided", { ...SUP, subject, ts, payload: { signal, key: signal + ":" + (subject.item || subject.session || ""), why: text, decision, text, ...(command ? { command } : {}), cost_usd: cost, ms: 2100 } });
    emit("notice.raised", { ...SUP, subject, ts, payload: { kind: "supervisor", decision, text: "herd's supervisor: " + text, ...(command ? { command } : {}) } });
  }

  /** session.adopt (wire.md section 8): gives an agent herd did not start a role, in place.
   * The owner on the web runs it at once; a shell's waits for the owner, who confirms it;
   * anyone else is refused. herdd checks again when the owner approves. */
  function adoptSubmit(caller: Caller, id: string, cls: string, params: Json): Json {
    const owner = caller.kind === "owner" && caller.channel === "web";
    if (!owner && caller.kind !== "local") throw E("refused", "only the owner adopts an agent: in the web app, or with herd from a shell", { reason: "not_allowed" });
    const hasS = params.session != null, hasP = params.pane != null;
    if (hasS && hasP) throw E("bad_request", "session.adopt: give session or pane, not both", { param: "pane" });
    if (!hasS && !hasP) throw E("bad_request", "session.adopt: give session or pane", { param: "session" });
    if (!["planner", "worker", "desk"].includes(params.role)) throw E("bad_request", "session.adopt: role is planner, worker or desk", { param: "role" });
    if (params.role === "planner" && (typeof params.plan !== "string" || !params.plan.trim())) throw E("bad_request", "session.adopt: a planner needs plan", { param: "plan" });
    if (params.role === "worker" && (typeof params.item !== "string" || !/^[^/\s]+\/[^/\s]+$/.test(params.item))) throw E("bad_request", "session.adopt: a worker needs item, as plan/key", { param: "item" });
    const s = adoptRow(params);
    const stored: Json = { ...params, session: s.id };
    delete stored.pane;
    adoptCheck(s, stored);
    const who = owner ? OWNER : { actor: { kind: caller.kind, id: "" }, channel: caller.channel };
    const t = Date.now();
    const c: Cmd = { id, kind: "session.adopt", class: cls, params: stored, ...who, cause: null, status: "done", level: null, reason: null, rendered: null, created_at: iso(t), expires_at: null, result: null };
    st.commands.set(id, c);
    if (!owner) {
      c.status = "suggested"; c.reason = "the owner confirms in the web app"; c.expires_at = iso(t + 600000);
      cmdEvent("cmd.decided", c, who);
      return { command: wireCommand(c) };
    }
    cmdEvent("cmd.decided", c, who);
    adoptRun(c, s);
    return { command: wireCommand(c) };
  }
  /** The row session.adopt names: by id, or the live row in the pane. */
  function adoptRow(p: Json): Sess {
    if (p.session != null) {
      const s = st.sessions.get(String(p.session));
      if (!s) throw E("not_found", `no session ${p.session}`, { session: String(p.session) });
      return s;
    }
    const s = [...st.sessions.values()].find(x => x.pane === p.pane && x.state === "live");
    if (!s) throw E("not_found", `no agent runs in pane ${p.pane}`, { pane: String(p.pane) });
    return s;
  }
  /** herdd's checks of an adoption, at submit and again at approval. */
  function adoptCheck(s: Sess, p: Json) {
    const nm = s.name || s.id;
    if (s.role) throw E("precondition", `${nm} is herd's ${s.role} already`, { reason: "state" });
    if (s.state !== "live" || !s.pane) throw E("precondition", `${nm} is ${s.state}, not live in a pane`, { reason: "state" });
    if (!(ADOPT_ROLES[s.harness] || []).includes(p.role)) throw E("refused", `a ${s.harness} agent cannot be herd's ${p.role}: its manifest does not list the role`, { reason: "not_allowed" });
    const liveRow = (x: Sess) => x.state === "starting" || x.state === "live";
    if (p.role === "planner") {
      const plan = st.plans.find(x => x.id === p.plan);
      if (!plan) throw E("not_found", `no plan ${p.plan}`, { plan: p.plan });
      const cur = plan.planner ? st.sessions.get(plan.planner) : undefined;
      if (cur && liveRow(cur)) throw E("precondition", `plan ${plan.id} has a live planner, ${cur.name || cur.id}`, { reason: "in_use" });
    }
    if (p.role === "worker") {
      const i = st.items.get(p.item);
      if (!i) throw E("not_found", `no item ${p.item}`, { item: p.item });
      if (i.state === "done" || i.state === "closed") throw E("precondition", `item ${i.id} is ${i.state}`, { reason: "state" });
      if (workerOf(i.id)) throw E("precondition", `item ${i.id} has a live worker`, { reason: "in_use" });
      const lane = itemLane(i);
      if (lane.light === "dim" || lane.light === "dark") throw E("precondition", `item ${i.id} is in lane ${lane.name}, ${lane.light}: its worker starts in its sandbox, so herd starts a new one`, { reason: "sandbox" }, `herd spawn ${i.id}`);
    }
    if (p.role === "desk") {
      const desk = [...st.sessions.values()].find(x => x.role === "desk" && liveRow(x) && !x.restored);
      if (desk) throw E("precondition", `the desk is live already: ${desk.name || desk.id}`, { reason: "in_use" });
    }
  }
  /** The name a start gives the role (harness.md section 2), past the names live agents hold:
   * what herdr renames an agent it lists without a name to, when herd adopts it. */
  function roleName(role: string, plan: string | null, item: string | null): string {
    const raw = role === "planner" ? `${plan}-plan` : role === "worker" ? `${plan}-${String(item).split("/")[1]}` : "desk";
    let base = raw.toLowerCase().replace(/[^a-z0-9_-]/g, "-");
    if (!/^[a-z]/.test(base)) base = "h" + base;
    const held = new Set([...st.sessions.values()].filter(x => x.state === "live" && x.name).map(x => x.name));
    let name = base.slice(0, 32);
    for (let n = 2; held.has(name); n++) name = base.slice(0, 32 - `-${n}`.length) + `-${n}`;
    return name;
  }
  /** What an adoption does: an unnamed agent gets the role's name, the row its role, the plan
   * its planner or the item its worker, a notice unless the owner did it on the web, and herd
   * types the contract line as the owner's pane.reply once the pane rests. */
  function adoptRun(c: Cmd, s: Sess) {
    const p = c.params;
    const role = String(p.role);
    const item: string | null = role === "worker" ? String(p.item) : null;
    const plan: string | null = role === "planner" ? String(p.plan) : item ? st.items.get(item)!.plan : null;
    if (!s.name) s.name = roleName(role, plan, item);
    s.role = role; s.plan = plan; s.item = item;
    s.contract_via = "first_prompt"; s.perm = null; s.restored = false;
    const subject: Json = { session: s.id };
    if (plan) subject.plan = plan;
    if (item) subject.item = item;
    if (role === "planner") {
      st.plans.find(x => x.id === plan)!.planner = s.id;
      emit("plan.registered", { ...OWNER, cause: c.id, subject: { plan }, payload: { planner: s.id } });
    }
    if (item) {
      const i = st.items.get(item)!;
      if (i.state === "todo") {
        i.state = "running"; i.updated_at = now();
        emit("item.state", { ...OWNER, cause: c.id, subject, payload: { from: "todo", to: "running", why: "worker live" } });
      }
    }
    emit("session.adopted", { ...OWNER, cause: c.id, subject, payload: { role, name: s.name, pane: s.pane, ...(plan ? { plan } : {}), ...(item ? { item } : {}) } });
    if (!(c.actor.kind === "owner" && c.channel === "web")) emit("notice.raised", { ...OWNER, cause: c.id, subject, payload: { kind: "loosened", text: `herd adopted ${s.name || s.id} (${s.id}) as a ${role}: herd acts on it now` } });
    const reply = "c_" + ulid(Date.now(), rand);
    c.result = { session: s.id, role, name: s.name, plan, item, reply };
    submit({ id: reply, kind: "pane.reply", params: { session: s.id, text: "Run `herd contract` and follow it." } });
  }

  function submitAs(caller: Caller, id: string, kind: string, cls: string, params: Json): Json {
    if (kind === "ack") throw E("owner_required", "only the owner on the web channel acknowledges profile files");
    if (kind !== "policy.pause" && kind !== "policy.resume") throw E("unsupported", `the mock takes only policy.pause and policy.resume from a ${caller.kind} caller`, { kind });
    const who = { actor: { kind: caller.kind, id: "" }, channel: caller.channel };
    const t = Date.now();
    const c: Cmd = {
      id, kind, class: cls, params: { ...params }, ...who, cause: null, status: "done", level: null, reason: null,
      rendered: null, created_at: iso(t), expires_at: kind === "policy.resume" ? iso(t + 600000) : null, result: null,
    };
    st.commands.set(id, c);
    if (kind === "policy.pause") {
      st.paused = true;
      const detail = typeof params.reason === "string" && params.reason.trim() ? params.reason.trim() : null;
      emit("policy.tightened", { ...who, cause: id, payload: detail ? { detail, what: "pause" } : { what: "pause" } });
    } else {
      c.status = "suggested"; c.reason = "the owner confirms in the web app";
      cmdEvent("cmd.decided", c, who);
    }
    return { command: wireCommand(c) };
  }

  function approve(p: Json): Json {
    const c = st.commands.get(p.id);
    if (!c) throw E("not_found", `no command ${p.id}`, { command: p.id });
    if (c.status !== "suggested") throw E("precondition", `command ${c.id} is ${c.status}, not suggested`, { reason: "state" });
    if (c.kind === "ack") {
      c.status = "done";
      cmdEvent("cmd.approved", c, OWNER); cmdEvent("cmd.finished", c, OWNER);
      for (const f of c.params.files) emit("policy.loosened", { ...OWNER, cause: c.id, payload: { detail: { content_hash: f.content_hash, file: f.file }, what: "ack" } });
      // herdd filed it for the owner's review: the owner's approve raises no notice.
      st.pending = st.pending.filter(x => x.command !== c.id);
      if (c.params.files.some((f: Json) => f.file === "policy.toml")) for (const [k, v] of Object.entries(pendingLevels)) st.levels[k] = v;
      installAcked(c);
      emit("config.loaded", { cause: c.id, payload: { acknowledged: true, errors: [], ok: true, pending: [] } });
      if (st.herdr === "off") connectLater();
      return { command: wireCommand(c) };
    }
    if (c.class === "loosen" && c.actor.kind !== "owner" && !p.confirm) throw E("precondition", "approving this loosening takes a second confirmation", { reason: "confirm" });
    if (c.kind === "policy.resume") {
      // As herdd: approved and finished in one go, the pause lifted, and a notice only when
      // the resume is not the owner's own (filed by a session, a shell, a rule or herdd).
      c.status = "done";
      cmdEvent("cmd.approved", c, OWNER); cmdEvent("cmd.finished", c, OWNER);
      st.paused = false;
      emit("policy.loosened", { ...OWNER, cause: c.id, payload: { what: "resume" } });
      if (c.actor.kind !== "owner") emit("notice.raised", { ...OWNER, cause: c.id, payload: { kind: "loosened", text: "herd resumed" } });
      return { command: wireCommand(c) };
    }
    if (c.kind === "lane.switch") {
      // As herdd: the lights are set when the owner approves, and a switch someone else asked
      // for raises its notice.
      c.status = "done";
      cmdEvent("cmd.approved", c, OWNER);
      setLights(c, OWNER);
      cmdEvent("cmd.finished", c, OWNER);
      emit("notice.raised", { ...OWNER, cause: c.id, payload: { kind: "loosened", text: (c.result.lights as Json[]).filter(x => x.until).map(x => x.from ? `lane ${x.lane} turns ${x.light} at ${x.from} until ${x.until}` : `lane ${x.lane} is ${x.light} until ${x.until}`).join(", ") } });
      return { command: wireCommand(c) };
    }
    if (c.kind === "session.hand_back" || c.kind === "session.guard") {
      // As herdd: done when the owner approves; one filed from a shell raises its notice.
      const s = resolveSession(c.params.session);
      if (c.kind === "session.hand_back" && (!s.guard || s.guard.mode !== "held")) throw E("precondition", `session ${s.id} is not held: there is nothing to hand back`, { reason: "state" });
      if (c.kind === "session.guard" && s.guard && s.guard.mode === "held") throw E("precondition", `session ${s.id} is held: hand it back first, and it goes back to its mode then`, { reason: "held" });
      c.status = "done";
      cmdEvent("cmd.approved", c, OWNER);
      if (c.kind === "session.hand_back") handBack(c, s); else setGuard(c, s, OWNER);
      cmdEvent("cmd.finished", c, OWNER);
      emit("notice.raised", { ...OWNER, cause: c.id, payload: { kind: "loosened", text: c.kind === "session.hand_back" ? `session ${s.id} was handed back: herd acts on it again` : `session ${s.id} is free: herd acts on it at its levels again` } });
      return { command: wireCommand(c) };
    }
    if (c.kind === "session.adopt") {
      // As herdd: every check again, then done when the owner approves, with its notice.
      const s = adoptRow(c.params);
      adoptCheck(s, c.params);
      c.status = "done";
      cmdEvent("cmd.approved", c, OWNER);
      adoptRun(c, s);
      cmdEvent("cmd.finished", c, OWNER);
      return { command: wireCommand(c) };
    }
    if (c.kind === "lit.clear") {
      // The clear lifts the holds its card shows and no other: each must be there and read
      // as herd stored it when the clear was filed. A hold made since is not named and stays.
      const i = st.items.get(c.params.item);
      if (!i) throw E("not_found", `no item ${c.params.item}`, { item: c.params.item });
      if (!Array.isArray(c.params.holds)) throw E("precondition", `this clear of item ${i.id} names no hold: file a new one`, { reason: "changed" });
      const lift = holdsToLift(i, c.params.holds);
      c.status = "done";
      cmdEvent("cmd.approved", c, OWNER);
      liftHolds(c, i, lift);
      cmdEvent("cmd.finished", c, OWNER);
      return { command: wireCommand(c) };
    }
    if (st.paused && c.class === "act") return { command: wireCommand(c) };
    c.status = "approved";
    cmdEvent("cmd.approved", c, OWNER);
    run(c);
    return { command: wireCommand(c) };
  }

  /** After the first acknowledgement herdd connects to herdr. */
  function connectLater() {
    later(actMs, () => {
      st.herdr = "connected";
      if (!st.layout.length) st.layout.push({ id: "w1", label: "main", tabs: [{ id: "w1:t1", label: "1", panes: [{ pane: "w1:p1", x: 0, y: 0, w: 200, h: 50, focused: true, session: null, agent: null, label: null }] }] });
      emit("herdr.connected", { payload: { lifetime: 1, why: "connected" } });
    });
  }

  function dismiss(p: Json): Json {
    const c = st.commands.get(p.id);
    if (!c) throw E("not_found", `no command ${p.id}`, { command: p.id });
    if (c.status !== "suggested" && !(c.status === "approved" && c.held)) throw E("precondition", `command ${c.id} is ${c.status}, not suggested`, { reason: "state" });
    c.status = "dismissed"; c.held = false;
    cmdEvent("cmd.finished", c, OWNER);
    return { command: wireCommand(c) };
  }

  function eventsAck(p: Json): Json {
    if (p.consumer !== "inbox") throw E("refused", "the web owner moves only the inbox consumer", { reason: "not_allowed" });
    const seq = cursorSeq(String(p.cursor ?? ""));
    st.inbox = Math.max(st.inbox, seq);
    return { consumer: "inbox", cursor: `${st.epoch}:${seq}` };
  }

  function hello(): Json {
    const caps = ["events.follow", "http", "sse"];
    if (st.herdr === "connected") caps.push("herdr");
    caps.push("harness.claude", "harness.codex", "harness.pi");
    return { protocol: "herd", api: 0, rev: 3, daemon: "0.1.0", profile: st.profile, machine: st.machine, epoch: st.epoch, head: head(), paused: st.paused, capabilities: caps };
  }

  // ---------------------------------------------------------------- editing the profile

  /** The approved copy of each file the board edits (herdd's state/acked/). */
  const acked = new Map<string, string>();
  const EDITABLE = ["profile.toml", "policy.toml", "rules.toml", "harness/claude.toml"];
  function policyText(): string {
    const lv = LEVEL_KINDS.map(k => `${JSON.stringify(k).padEnd(19)}= ${JSON.stringify(st.levels[k])}`).join("\n");
    return `# Levels, away set, caps and deny-lists (profile.md section 3).\nschema = 0\n\n[levels]                                 # one line per leveled act kind\n${lv}\n\n[away]\nkinds = ${JSON.stringify(AWAY.kinds).replace(/,/g, ", ")}\nnew_work = ["dispatch.next"]\nmax_hours = 16\n${bare ? BARE_POLICY_TAIL : POLICY_TAIL}`;
  }
  /** Every file the board edits has a live copy and an approved one. */
  function ensureFiles() {
    const first: Record<string, () => string> = { "policy.toml": policyText, "profile.toml": () => (bare ? PROFILE_TOML + BARE_FORGE : PROFILE_TOML), "rules.toml": () => (bare ? "schema = 0\n" : (ACK_FILES as Record<string, string>)["rules.toml"] || "schema = 0\n"), "harness/claude.toml": () => 'id = "claude"\nroles = ["planner", "worker", "reviewer"]\n' };
    for (const [f, make] of Object.entries(first)) {
      if (!acked.has(f)) acked.set(f, st.files.has(f) && f !== "policy.toml" ? st.files.get(f)! : make());
      if (!st.files.has(f)) st.files.set(f, acked.get(f)!);
    }
  }
  /** After an ack is approved its files are the approved copies; a board edit's levels apply. */
  function installAcked(c: Cmd) {
    for (const f of c.params.files || []) if (st.files.has(f.file)) acked.set(f.file, st.files.get(f.file)!);
    if (c.boardEdit && (c.params.files || []).some((f: Json) => f.file === "policy.toml")) Object.assign(st.levels, levelsIn(st.files.get("policy.toml")!));
  }
  const rankOf = (l: unknown) => ["off", "observe", "suggest", "click", "auto"].indexOf(String(l));
  const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
  /** The mock's stand-in for herd's classes: does `b` loosen anything of `a`? */
  function loosens(file: string, a: Json, b: Json): boolean {
    if (file === "rules.toml" || file.startsWith("harness/")) return !same(a, b);
    if (file === "profile.toml") {
      // Every table but [notices] is guarded (profile.md section 4); a notices program loosens.
      for (const k of new Set([...Object.keys(a), ...Object.keys(b)])) if (k !== "notices" && !same(a[k], b[k])) return true;
      return !same(a.notices?.argv || [], b.notices?.argv || []) && (b.notices?.argv || []).length > 0;
    }
    const lvl = (d: Json, k: string) => d.levels?.[k] ?? COMPILED[k] ?? "suggest";
    for (const k of new Set([...Object.keys(a.levels || {}), ...Object.keys(b.levels || {})])) if (rankOf(lvl(b, k)) > rankOf(lvl(a, k))) return true;
    for (const t of ["reviews", "cleanup", "hand_back"]) if (b[t] && !a[t]) return true;
    for (const w of ["queue", "direct"]) if ((b.merge?.[w] || []).some((r: string) => !(a.merge?.[w] || []).includes(r))) return true;
    for (const l of b.lane || []) {
      const o = (a.lane || []).find((x: Json) => x.name === l.name);
      if (!o) return true;
      for (const light of ["dim", "dark"]) for (const [k, v] of Object.entries(l[light] || {})) if (rankOf(v) > rankOf(o[light]?.[k] ?? "off")) return true;
      if (l.sandbox === false && o.sandbox !== false) return true;
      if (l.schedule && !same(l.schedule, o.schedule)) return true;
      if ((l.max_hours ?? 0) > (o.max_hours ?? 0)) return true;
    }
    return false;
  }
  /** A line diff from `a` to `b` (longest common subsequence), unified enough for the board. */
  function lineDiff(file: string, a: string, b: string): string {
    if (a === b) return "";
    const x = a.replace(/\n$/, "").split("\n"), y = b.replace(/\n$/, "").split("\n");
    const n = x.length, m = y.length;
    const L: number[][] = Array.from({ length: n + 1 }, () => new Array(m + 1).fill(0));
    for (let i = n - 1; i >= 0; i--) for (let j = m - 1; j >= 0; j--) L[i]![j] = x[i] === y[j] ? L[i + 1]![j + 1]! + 1 : Math.max(L[i + 1]![j]!, L[i]![j + 1]!);
    const out = [`--- approved/${file}`, `+++ new/${file}`, `@@ -1,${n} +1,${m} @@`];
    let i = 0, j = 0;
    while (i < n || j < m) {
      if (i < n && j < m && x[i] === y[j]) { out.push(" " + x[i]); i++; j++; }
      else if (j < m && (i >= n || L[i]![j + 1]! >= L[i + 1]![j]!)) out.push("+" + y[j++]);
      else out.push("-" + x[i++]);
    }
    return out.join("\n") + "\n";
  }
  /** What a new copy does against the approved one (or `before`), as herdd's profile.write
   * check says it: each change marked as loosening or not, and every change of a file that
   * waits waiting with it. */
  function preview(file: string, text: string, before: string = acked.get(file) ?? ""): Json {
    let a: Json, b: Json;
    try { a = file.endsWith(".toml") && before ? Bun.TOML.parse(before) : {}; b = Bun.TOML.parse(file.endsWith(".toml") ? text : ""); } catch { a = null; b = null; }
    if (!file.endsWith(".toml") || !a || !b) return { class: before === text ? "unchanged" : "guarded", waits: before !== text, changes: before === text ? [] : [{ what: ["changes the file"], waits: true, loosens: true }], diff: lineDiff(file, before, text), diff_truncated: false };
    const changes: Json[] = [];
    for (const k of new Set([...Object.keys(a), ...Object.keys(b)])) {
      if (same(a[k], b[k])) continue;
      if (k === "levels") {
        for (const kind of new Set([...Object.keys(a.levels || {}), ...Object.keys(b.levels || {})])) {
          if (same(a.levels?.[kind], b.levels?.[kind])) continue;
          const cand = { ...clone(a), levels: { ...(a.levels || {}), [kind]: b.levels?.[kind] } };
          const l = loosens(file, a, cand);
          changes.push({ what: [`${kind} from ${a.levels?.[kind] ?? COMPILED[kind] ?? "its default"} to ${b.levels?.[kind] ?? COMPILED[kind] ?? "its default"}`], waits: l, loosens: l });
        }
        continue;
      }
      const cand = { ...clone(a), [k]: b[k] };
      if (!(k in b)) delete cand[k];
      const l = loosens(file, a, cand);
      changes.push({ what: [`${k in a ? (k in b ? "changes" : "removes") : "adds"} ${Array.isArray(b[k] ?? a[k]) ? k : "[" + k + "]"}`], waits: l, loosens: l });
    }
    const waits = loosens(file, a, b);
    const cls = before === text ? "unchanged" : !changes.length ? "free" : waits ? "guarded" : "tighten";
    if (!changes.length && before !== text) changes.push({ what: ["changes only comments, spacing or order"], waits: false, loosens: false });
    const none = !changes.some(c => c.loosens);
    for (const c of changes) { c.waits = waits; c.loosens = waits && (c.loosens || none); }
    return { class: cls, waits, changes, diff: lineDiff(file, before, text), diff_truncated: false };
  }
  /** The value at a profile.set path in a parsed file: a key, or a lane by its name. */
  function valueAt(doc: Json, path: unknown[]): unknown {
    let v: any = doc;
    for (const seg of path) {
      if (v == null || typeof v !== "object") return undefined;
      v = Array.isArray(v) ? (typeof seg === "number" ? v[seg] : v.find((t: Json) => t && t.name === seg)) : v[seg as string];
    }
    return v;
  }
  function profileCaller(method: string, caller: Caller) {
    if (caller.kind !== "owner" || caller.channel !== "web") throw E("refused", `${method} is the owner's, on the board only`, { reason: "not_allowed" });
  }
  function profileFileOf(p: Json): string {
    const file = p.file ?? "policy.toml";
    ensureFiles();
    if (typeof file !== "string" || !EDITABLE.includes(file)) throw E("bad_request", `${file} is not a file the board edits: profile.toml, policy.toml, rules.toml or a harness manifest the profile has`, { param: "file", file });
    return file;
  }
  function profileRead(p: Json, caller: Caller): Json {
    profileCaller("profile.read", caller);
    const file = profileFileOf(p);
    const text = st.files.get(file) ?? "";
    const pending = st.pending.find(x => x.file === file) || null;
    let doc: Json = null, approved: Json = null;
    try { doc = Bun.TOML.parse(text); } catch { /* null: it does not parse */ }
    try { approved = Bun.TOML.parse(acked.get(file) ?? ""); } catch { /* idem */ }
    const out: Json = {
      file, files: EDITABLE.slice(), exists: st.files.has(file), hash: sha(text), approved_hash: acked.has(file) ? sha(acked.get(file)!) : "absent",
      class: doc ? preview(file, text).class : "guarded", pending: pending ? { content_hash: pending.content_hash, command: pending.command } : null, text, doc, approved_doc: approved,
    };
    if (file === "policy.toml") out.kinds = LEVEL_KINDS.map(k => ({ kind: k, default: COMPILED[k], max: k === "merge" ? "click" : "auto" }));
    return out;
  }
  /** profile.write and profile.set after the edit: check, then write and file the ack or apply.
   * `own`, for a profile.set: the owner's change made on the approved copy, installed with the
   * write when it applies at once though something else waits in the file. */
  function checkOrWrite(file: string, text: string, base: string | undefined, check: boolean, extra: Json = {}, own: string | null = null): Json {
    const live = st.files.get(file) ?? "";
    const liveHash = sha(live);
    if (!check && base == null) throw E("bad_request", "a write names the hash it starts from (profile.read's hash, or \"absent\")", { param: "base_hash" });
    if (base != null && base !== liveHash) throw E("precondition", `${file} changed since you read it: its hash is ${liveHash}, not ${base}`, { reason: "changed", file, hash: liveHash }, "read the file again, then make your change on the new version");
    const errors = editErrors(file, text).map(e => ({ ...e, column: null }));
    const out: Json = { ...extra, file, base_hash: liveHash, hash: sha(text) };
    const ownText: string | null = extra.own_text ?? null;
    delete out.own_text;
    if (check) {
      const pv = errors.length ? { class: "guarded", waits: true, changes: [], diff: "", diff_truncated: false } : preview(file, text);
      return { ...out, check: true, ok: !errors.length, errors, changed: text !== live, ...pv };
    }
    if (errors.length) {
      const first = errors[0];
      throw E("bad_request", `${file}${first.line != null ? ` line ${first.line}` : ""}: ${first.message}`, { param: "text", reason: "invalid", file, errors, ...(first.line != null ? { line: first.line } : {}) });
    }
    const pv = preview(file, text);
    const yoursApplied = (r: Json) => (r.yours ? { ...r, yours: { ...r.yours, applied: acked.get(file) === text || (ownText != null && acked.get(file) === ownText) } } : r);
    if (text === live) return yoursApplied({ ...out, ...pv, written: false, applied: acked.get(file) === text, ack: null });
    st.files.set(file, text);
    if (own != null) {
      acked.set(file, own);
      if (file === "policy.toml") Object.assign(st.levels, levelsIn(own));
      emit("policy.tightened", { payload: { what: "ack", detail: { content_hash: sha(own), file } } });
    }
    if (!pv.waits) {
      acked.set(file, text);
      if (file === "policy.toml") Object.assign(st.levels, levelsIn(text));
      emit("policy.tightened", { payload: { what: "ack", detail: { content_hash: sha(text), file } } });
      emit("config.loaded", { payload: { acknowledged: true, errors: [], ok: true, pending: st.pending.map(x => x.file) } });
      return yoursApplied({ ...out, ...pv, written: true, applied: true, ack: null });
    }
    return yoursApplied({ ...out, ...pv, written: true, applied: false, ack: fileAck(file, text) });
  }
  /** As herdd's watcher when `file` waits with `text`: every open ack is withdrawn and one ack
   * lists every file that waits. Its id. */
  function fileAck(file: string, text: string): string {
    const waiting = new Map<string, string>(st.pending.map(x => [x.file, x.content_hash]));
    waiting.set(file, sha(text));
    for (const c of st.commands.values()) if (c.kind === "ack" && c.status === "suggested") { c.status = "dismissed"; cmdEvent("cmd.finished", c); }
    const id = "c_" + ulid(Date.now(), rand);
    const files = [...waiting.entries()].map(([f, h]) => ({ file: f, content_hash: h }));
    const ack: Cmd = {
      id, kind: "ack", class: "loosen", params: { files }, actor: { kind: "herdd", id: "" }, channel: "internal", cause: null, status: "suggested", level: null,
      reason: "profile files wait for the owner's acknowledgement", rendered: null, created_at: now(), expires_at: null, result: null, boardEdit: true,
      diffs: files.map(f => { const pv2 = preview(f.file, st.files.get(f.file) ?? ""); return { file: f.file, listed_hash: f.content_hash, live_hash: f.content_hash, acked_hash: acked.has(f.file) ? sha(acked.get(f.file)!) : null, matches: true, class: "guarded", summary: pv2.changes.flatMap((c: Json) => c.what), argv: [], diff: pv2.diff, diff_truncated: false, error: null }; }),
    };
    st.commands.set(id, ack);
    st.pending = files.map(f => ({ file: f.file, content_hash: f.content_hash, command: id }));
    cmdEvent("cmd.decided", ack);
    emit("notice.raised", { payload: { kind: "ack", text: "profile files wait for acknowledgement: " + files.map(f => f.file).join(", ") } });
    return id;
  }
  /** An agent (or an editor) writes a profile file by hand, as /dev/profile/<file> does: what
   * loosens waits in an ack, as herdd's watcher has it. */
  function agentWrites(file: string, text: string) {
    profileFileOf({ file });
    st.files.set(file, text);
    if (preview(file, text).waits) fileAck(file, text);
    else { acked.set(file, text); if (file === "policy.toml") Object.assign(st.levels, levelsIn(text)); }
    emit("config.loaded", { payload: { acknowledged: true, errors: [], ok: true, pending: st.pending.map(x => x.file) } });
  }
  function profileWrite(p: Json, caller: Caller): Json {
    profileCaller("profile.write", caller);
    const file = profileFileOf(p);
    if (typeof p.text !== "string") throw E("bad_request", "params: missing field `text`", { param: "text" });
    return checkOrWrite(file, p.text, p.base_hash ?? undefined, p.check === true);
  }
  /** TOML text of a parsed file: the mock does not keep comments (herdd does). */
  function tomlOf(doc: Json): string {
    const key = (k: string) => (/^[A-Za-z0-9_-]+$/.test(k) ? k : JSON.stringify(k));
    const isTable = (v: unknown) => !!v && typeof v === "object" && !Array.isArray(v);
    const val = (v: any): string => (typeof v === "string" ? JSON.stringify(v) : typeof v !== "object" ? String(v) : Array.isArray(v) ? "[" + v.map(val).join(", ") + "]" : "{ " + Object.entries(v).map(([k, x]) => `${key(k)} = ${val(x)}`).join(", ") + " }");
    const aot = (v: unknown) => Array.isArray(v) && v.length > 0 && v.every(isTable);
    let out = "";
    for (const [k, v] of Object.entries(doc)) if (!isTable(v) && !aot(v)) out += `${key(k)} = ${val(v)}\n`;
    for (const [k, v] of Object.entries(doc)) if (isTable(v)) { out += `\n[${key(k)}]\n`; for (const [k2, v2] of Object.entries(v as Json)) out += `${key(k2)} = ${val(v2)}\n`; }
    for (const [k, v] of Object.entries(doc)) if (aot(v)) for (const t of v as Json[]) { out += `\n[[${key(k)}]]\n`; for (const [k2, v2] of Object.entries(t)) out += `${key(k2)} = ${val(v2)}\n`; }
    return out;
  }
  /** One key of profile.set on a parsed file, as herd-profile's edit::set: tables made on the
   * way, a lane named by its name or position, and a path that ends at a lane's name setting,
   * adding or removing that whole [[lane]]. */
  function setPath(doc: Json, path: unknown[], value: unknown) {
    const last = String(path[path.length - 1]);
    if (path.length === 2 && path[0] === "lane" && doc.lane == null && value != null) doc.lane = [];
    let node: any = doc;
    for (const seg of path.slice(0, -1)) {
      if (Array.isArray(node)) node = typeof seg === "number" ? node[seg] : node.find((t: Json) => t && t.name === seg);
      else { if (node[seg as string] == null && value != null) node[seg as string] = {}; node = node[seg as string]; }
      if (node == null) { if (value == null) return; throw E("bad_request", `no table ${String(seg)}`, { param: "path" }); }
    }
    if (Array.isArray(node)) {
      const at = node.findIndex((t: Json) => t && t.name === last);
      if (value == null) { if (at >= 0) node.splice(at, 1); if (!node.length && path[0] === "lane") delete doc.lane; return; }
      if (!value || typeof value !== "object" || Array.isArray(value)) throw E("bad_request", `lane ${last} is a table`, { param: "path" });
      const t = { name: last, ...Object.fromEntries(Object.entries(clone(value) as Json).filter(([k]) => k !== "name")) };
      if (at >= 0) node[at] = t; else node.push(t);
      return;
    }
    if (value == null) delete node[last]; else node[last] = clone(value);
  }

  function profileSet(p: Json, caller: Caller): Json {
    profileCaller("profile.set", caller);
    const file = profileFileOf(p);
    const path: unknown[] = Array.isArray(p.path) ? p.path : [];
    if (p.sets != null) {
      if (p.path != null || !Array.isArray(p.sets) || !p.sets.length || p.sets.length > 16) throw E("bad_request", "sets has 1 to 16 keys, each with its own path and value", { param: "sets" });
      for (const one of p.sets) if (!Array.isArray(one.path) || !one.path.length || one.path.length > 8) throw E("bad_request", "path has 1 to 8 parts", { param: "path" });
    } else if (!path.length || path.length > 8) throw E("bad_request", "path has 1 to 8 parts", { param: "path" });
    if (p.check !== true && p.base_hash == null) throw E("bad_request", "a write names the hash it starts from (profile.read's hash, or \"absent\")", { param: "base_hash" });
    const live = st.files.get(file) ?? "";
    if (p.base_hash != null && p.base_hash !== sha(live)) throw E("precondition", `${file} changed since you read it`, { reason: "changed", file, hash: sha(live) }, "read the file again, then make your change on the new version");
    let doc: Json;
    try { doc = Bun.TOML.parse(live); } catch { throw E("bad_request", "the file does not parse", { param: "path" }); }
    const before = clone(doc);
    const sets: { path: unknown[]; value: unknown }[] = Array.isArray(p.sets) ? p.sets : [{ path, value: p.value }];
    for (const one of sets) setPath(doc, one.path, one.value);
    const text = tomlOf(doc);
    // As herdd: the owner's change made on the approved copy too when the change already waiting
    // in the file doesn't touch its keys; `yours` what it does there, `already_waiting` the rest.
    const approved = acked.get(file);
    let own: string | null = null;
    if (approved != null) {
      try {
        const a = Bun.TOML.parse(approved) as Json;
        if (sets.every(one => one.path.every(x => typeof x === "string") && same(valueAt(before, one.path), valueAt(a, one.path)))) {
          for (const one of sets) setPath(a, one.path, one.value);
          own = live === approved ? text : tomlOf(a);
        }
      } catch { own = null; }
    }
    const yours = own == null ? null : preview(file, own);
    const rest = own != null && own !== text ? preview(file, text, own) : null;
    const already = own != null ? (rest && rest.waits ? rest : null) : live !== (approved ?? "") && preview(file, text).waits ? preview(file, live) : null;
    const install = own != null && live !== approved && own !== approved && yours && !yours.waits && p.check !== true ? own : null;
    return checkOrWrite(file, text, sha(live), p.check === true, { ...(p.sets ? { sets: clone(p.sets) } : { path: clone(path) }), text, yours, already_waiting: already, own_text: own }, install);
  }

  const METHODS: Record<string, (p: Json, caller: Caller) => Json> = {
    hello: () => hello(),
    "board.get": () => board(),
    "sessions.list": p => ({ sessions: liveSessions(p.states?.length ? p.states : ["starting", "live"]).filter(s => !p.plan || s.plan === p.plan).map(s => wireSession(s)) }),
    "layout.get": () => layout(),
    "pane.peek": peek,
    "cmd.list": cmdList,
    // cmd.get alone gives the trace stored with a command's level. The mock stores none, so
    // it answers how the kind is decided now.
    "cmd.get": p => { const c = st.commands.get(p.id); if (!c) throw E("not_found", `no command ${p.id}`, { command: p.id }); return { command: { ...wireCommand(c), ...(c.level !== null && LEVEL_KINDS.includes(c.kind) ? { trace: trace(c.kind) } : {}) } }; },
    "ack.diff": ackDiff,
    "ack.file": ackFile,
    "ack.approve_edited": approveEdited,
    "policy.show": policyShow,
    "items.list": p => ({ items: [...st.items.values()].filter(i => (!p.plan || i.plan === p.plan) && (!p.state?.length || p.state.includes(i.state))).map(wireItem) }),
    "items.get": itemsGet,
    "events.read": eventsRead,
    "events.ack": eventsAck,
    "cmd.submit": submit,
    "cmd.approve": approve,
    "cmd.dismiss": dismiss,
    "settings.get": (p, caller) => { webOnly("settings.get", caller); return settingsOf(); },
    "settings.set": (p, caller) => {
      webOnly("settings.set", caller);
      if (caller.kind !== "owner") throw E("owner_required", "only the owner on the web channel changes the board's settings");
      if (!p || Object.keys(p).some(k => k !== "hidden" && k !== "floor" && k !== "seen") || (p.hidden == null && p.floor == null && p.seen == null)) throw E("bad_request", "settings.set takes hidden, floor, seen or more than one", { param: "hidden" });
      if (p.seen != null) {
        const sn = p.seen;
        if (typeof sn !== "object" || Object.keys(sn).some(k => k !== "whats_new" && k !== "setup_hidden") || (sn.whats_new != null && (typeof sn.whats_new !== "string" || !sn.whats_new.trim() || sn.whats_new.length > 64)) || (sn.setup_hidden != null && typeof sn.setup_hidden !== "boolean")) throw E("bad_request", "seen: whats_new is one line of at most 64 bytes, setup_hidden true or false", { param: "seen" });
      }
      let hidden: string[] | null = null;
      if (p.hidden != null) {
        if (!Array.isArray(p.hidden)) throw E("bad_request", "hidden is a list of repositories", { param: "hidden" });
        const out = new Set<string>();
        for (const r of p.hidden) {
          if (typeof r !== "string" || !r.trim() || new TextEncoder().encode(r).length > 200 || /[\u0000-\u001f\u007f]/.test(r)) throw E("bad_request", "a repository is one line of at most 200 bytes, not blank", { param: "hidden" });
          out.add(r.trim());
        }
        hidden = [...out].sort();
      }
      if (p.floor != null) checkFloor(p.floor);
      if (hidden) st.hidden = hidden;
      if (p.floor != null) st.floor = { group: null, sort: null, layout: null, order: [], pins: [], views: [], ...clone(p.floor) };
      if (p.seen != null) st.seen = { whats_new: null, setup_hidden: false, ...clone(p.seen) };
      return settingsOf();
    },
    "library.list": (p, caller) => { webOnly("library.list", caller); return library.list(p); },
    "prs.list": (_, caller) => { webOnly("prs.list", caller); return prsList(); },
    "library.get": (p, caller) => { webOnly("library.get", caller); return library.get(p); },
    "library.comment": (p, caller) => { webOnly("library.comment", caller); return library.comment(p); },
    "sessions.timeline": (p, caller) => { webOnly("sessions.timeline", caller); return timeline(p); },
    "presence.here": (_, caller) => { webOnly("presence.here", caller); return {}; },
    "term.control": termControl,
    "term.input": termInput,
    "term.release": termRelease,
    "contract.get": contractGet,
    "layout.tidy": (p, caller) => { webOnly("layout.tidy", caller); return tidy(p.apply === true); },
    "rescues.list": (_, caller) => { webOnly("rescues.list", caller); return rescuesList(); },
    "profile.read": profileRead,
    "profile.write": profileWrite,
    "profile.set": profileSet,
  };

  /** contract.get: a session's contract as it got it, or (`role`) the one that role would get
   * now, marked `preview`. The text is short: the mock has no templates. */
  function contractGet(p: Json): Json {
    if (p.session != null) {
      const s = resolveSession(p.session);
      if (!s.role) throw E("not_found", `session ${s.id} has no contract file`, { session: s.id });
      const text = `<!-- herd: session=${s.id} harness=${s.harness} harness_session=${s.harness_session || "-"} -->\n# You are herd's ${s.role}${s.item ? " for " + s.item : ""}\n\nWork on your item, report milestones with herd milestone, and read your news with herd events.\n`;
      return { role: s.role, text, hash: sha(text) };
    }
    const ROLES = ["worker", "planner", "reviewer", "desk", "routine"];
    if (!ROLES.includes(p.role)) throw E("bad_request", "role: worker, planner, reviewer, desk or routine", { param: "role" });
    const i = p.item != null ? st.items.get(p.item) : undefined;
    if (p.item != null && !i) throw E("not_found", `no item ${p.item}`, { item: p.item });
    const text = `<!-- herd: session=preview harness=${p.harness || "claude"} harness_session=- -->\n# You are herd's ${p.role}${i ? ` for ${i.id}: ${i.title}` : ""}\n\n${p.role === "reviewer" ? "Review the pull request at the head herd names, then give your verdict with herd item verdict." : "Work on your item, report milestones with herd milestone, and read your news with herd events."}\n`;
    return { role: p.role, text, hash: sha(text), preview: true };
  }

  /** layout.tidy: herd's live planners, workers and reviewers grouped by plan, one tab each, in
   * the workspace of their first pane. With apply the mock only says what it did. */
  function tidy(apply: boolean): Json {
    if (st.herdr !== "connected") throw E("unavailable", "herdr is not connected", { what: "herdr" });
    const own = liveSessions(["live"]).filter(s => s.pane && (s.role === "planner" || s.role === "worker" || s.role === "reviewer") && !s.restored);
    const tabOf = (pane: string) => { for (const w of st.layout) for (const t of w.tabs) if (t.panes.some(x => x.pane === pane)) return { w, t }; return null; };
    const byWs = new Map<string, { label: string; plans: Map<string, Sess[]> }>();
    for (const s of own) {
      const at = tabOf(s.pane!);
      if (!at) continue;
      const w = byWs.get(at.w.id) || { label: at.w.label, plans: new Map() };
      const key = s.plan || "";
      w.plans.set(key, [...(w.plans.get(key) || []), s]);
      byWs.set(at.w.id, w);
    }
    let moves = 0, renames = 0;
    const workspaces = [...byWs.entries()].map(([ws, w]) => ({
      workspace: ws, label: w.label, left_alone: [],
      groups: [...w.plans.entries()].map(([plan, list]) => {
        const sorted = list.slice().sort((a, b) => Number(b.role === "planner") - Number(a.role === "planner"));
        const label = plan ? (st.plans.find(x => x.id === plan)?.title || plan) : "no plan";
        const tabs = new Set(sorted.map(s => tabOf(s.pane!)!.t.id));
        const inPlace = tabs.size === 1;
        if (!inPlace) moves += sorted.length;
        renames += sorted.length;
        return {
          plan: plan || null, label, in_place: inPlace,
          tabs: [{ label, panes: sorted.map((s, n) => ({ pane: s.pane, session: s.id, name: s.name, role: s.role, label: `${s.role} ${s.item || plan}`, from: tabOf(s.pane!)!.t.label, split: n ? { pane: sorted[n - 1]!.pane, direction: n % 2 ? "right" : "down" } : null })) }],
        };
      }),
    }));
    return { applied: apply, workspaces, moves, moved: apply ? moves : 0, renames, renamed: apply ? renames : 0, closes: [], closed: [], errors: [] };
  }

  /** rescues.list: two rescues the cleanup kept, one of them past its days soon. */
  function rescuesList(): Json {
    const root = "/home/user/.herd/state/rescue";
    const at = (days: number) => iso(Date.now() - days * 86400000);
    const one = (made: number, session: string, item: string | null, head: string, copied: number, left: number) => ({
      dir: `${root}/${Date.parse(at(made))}-${session}`, made_at: at(made), expires_at: at(made - 30), session, item,
      worktree: `/home/user/src/shop-api.wt/${(item || session).replace("/", "-")}`, git_dir: "/home/user/src/shop-api/.git",
      ref: `refs/herd/rescue/${item || session}/${head.slice(0, 12)}`, head, copied, left_out: left,
    });
    return { root, days: 30, rescues: [one(2, "s_01JFA0Q8Z6T0V9W4K3M7N5P1E5", "checkout/1a", "4c1e9b07aa3d5e21f0b6", 3, 0), one(27, "s_01JF9Z0Q8Z6T0V9W4K3M7N5P1R", null, "a9d0c3e5f7b1d2e4c6a8", 0, 2)] };
  }

  /** Two notices the board can act on: herd starts no reviewer for an item past [reviews]
   * rounds, and an issue that lists no acceptance criteria. */
  function parityNotices() {
    emit("notice.raised", { subject: { plan: "checkout", item: "checkout/1c" }, payload: { kind: "review", capped: true, sha: "e2d93aa5c0ffee11", text: "item checkout/1c has had 2 review rounds, as many as [reviews] rounds allows, so herd starts no reviewer for e2d93aa. Review it yourself, or start one (Start a reviewer on the board, or herd pr-session acme/shop-api 415)" } });
    emit("notice.raised", { subject: { plan: "checkout", item: "checkout/4" }, payload: { kind: "intake", thin: true, url: "https://github.com/example-org/shop-api/issues/77", text: "example-org/shop-api#77 lists no acceptance criteria, so herd won't start checkout/4 by itself: add a \"Done when\" section or a checklist to the issue, or start the item yourself (Start it anyway on the board, or herd spawn checkout/4)" } });
  }

  /** settings.get's answer: every repository the items name and every hidden one. */
  function settingsOf(): Json {
    const by = new Map<string, { items: number; open: number }>();
    for (const i of st.items.values()) {
      if (!i.repo) continue;
      const e = by.get(i.repo) || { items: 0, open: 0 };
      e.items++;
      if (i.state !== "done" && i.state !== "closed") e.open++;
      by.set(i.repo, e);
    }
    for (const h of st.hidden) if (!by.has(h)) by.set(h, { items: 0, open: 0 });
    const repos = [...by.entries()].sort(([a], [b]) => a.localeCompare(b)).map(([repo, e]) => ({ repo, items: e.items, open: e.open, shown: !st.hidden.includes(repo) }));
    return { repos, hidden: st.hidden.slice(), floor: clone(st.floor), seen: clone(st.seen), file: "state/board-settings.json" };
  }
  /** herdd's checks of the Floor's preferences (settings.rs). */
  function checkFloor(f: Json) {
    const bad = (why: string) => { throw E("bad_request", why, { param: "floor" }); };
    const KEYS = ["group", "sort", "layout", "order", "pins", "views"];
    if (!f || typeof f !== "object" || Array.isArray(f) || Object.keys(f).some(k => !KEYS.includes(k))) bad("floor takes " + KEYS.join(", "));
    const G = ["tab", "plan", "state", "none"], O = ["need", "quiet", "name", "pane", "mine"], L = ["tiles", "rows", "map"];
    const line = (v: unknown, max: number, blank = false) => typeof v === "string" && (blank || !!v.trim()) && v.length <= max && !/[\u0000-\u001f\u007f]/.test(v);
    if ((f.group != null && !G.includes(f.group)) || (f.sort != null && !O.includes(f.sort)) || (f.layout != null && !L.includes(f.layout))) bad("a known group, sort and layout");
    for (const k of ["order", "pins"]) if (f[k] != null && (!Array.isArray(f[k]) || f[k].length > 500 || !f[k].every((x: unknown) => line(x, 200)))) bad(k + ": at most 500 tile keys");
    if (f.views != null && (!Array.isArray(f.views) || f.views.length > 30)) bad("at most 30 saved views");
    for (const v of f.views || []) {
      const VK = ["name", "q", "chip", "group", "sort", "layout"];
      if (!v || typeof v !== "object" || Object.keys(v).some(k => !VK.includes(k)) || !line(v.name, 60) || (v.q != null && !line(v.q, 200, true)) || (v.chip != null && !line(v.chip, 200)) || !G.includes(v.group) || !O.includes(v.sort) || !L.includes(v.layout)) bad("a view has a name, a filter, a known group, sort and layout");
    }
  }

  // ---------------------------------------------------------------- the PRs screen (prs.list)

  /** Synthetic PRs in herdd's prs.list shape: the sample items' PRs, a few of the owner's that
   *  no item tracks, and one merged this week. Built from the items and sessions as they are. */
  function prRows(): Json[] {
    const ago = (ms: number) => new Date(Date.parse(now()) - ms).toISOString();
    const H = 3600000;
    const base = (repo: string, number: number, o: Json): Json => ({
      repo, number, url: `https://github.com/${repo}/pull/${number}`, title: "", branch: "", base: "main", draft: false, state: "open",
      head: "9f2c1ab0000000000000000000000000000000aa", checks: { state: "success", failed: [] }, mergeable: "yes", behind: false,
      review: "none", threads: { unresolved: 0, counted: 0 }, created_at: ago(30 * H), updated_at: ago(2 * H), additions: 40, deletions: 6,
      author: "you", ticket: null, need: "review", item: null, session: null, commands: [], ...o,
    });
    const holder = (id: string) => {
      const i = st.items.get(id);
      if (!i) return {};
      const s = liveSessions(["starting", "live"]).find(x => x.item === id && (x.role === "worker" || x.role === "reviewer"));
      const waiting = [...st.commands.values()].filter(c => c.item === id && ["nudge.ci", "nudge.conflict", "nudge.comments", "pr_session.start"].includes(c.kind) && ["suggested", "approved", "running"].includes(c.status));
      return {
        item: { id, plan: i.plan, state: i.state, title: i.title },
        session: s ? { id: s.id, name: s.name, role: s.role, harness: s.harness, state: s.state, status: s.status } : null,
        commands: waiting.map(c => ({ id: c.id, kind: c.kind, status: c.status, level: c.level })),
      };
    };
    return [
      base("acme/shop-api", 415, { title: "Retry failed card captures with backoff", branch: "you/shop-314-capture-retry", ticket: "SHOP-314", review: "approved", need: "ready", additions: 212, deletions: 31, updated_at: ago(0.5 * H), ...holder("checkout/1c") }),
      base("acme/shop-api", 418, { title: "Show saved cards on the checkout page", branch: "you/shop-320-saved-cards", ticket: "SHOP-320", checks: { state: "failure", failed: ["unit-tests", "lint"] }, threads: { unresolved: 3, counted: 2 }, need: "action", updated_at: ago(1.2 * H), ...holder("checkout/2a") }),
      base("acme/shop-api", 420, { title: "Bump the payment SDK to 7.2", branch: "you/shop-330-sdk-bump", ticket: "SHOP-330", mergeable: "conflict", behind: true, need: "action", updated_at: ago(26 * H), additions: 8, deletions: 8 }),
      base("acme/shop-web", 77, { title: "Copy changes on the order summary", branch: "you/shop-335-summary-copy", ticket: "SHOP-335", checks: { state: "pending", failed: [] }, updated_at: ago(5 * H), additions: 14, deletions: 9 }),
      base("acme/infra-tools", 31, { title: "Draft: rotate the staging certificates", branch: "you/ops-61-cert-rotation", ticket: "OPS-61", draft: true, need: "draft", updated_at: ago(9 * 24 * H), additions: 64, deletions: 2 }),
      base("acme/shop-api", 412, { title: "Add idempotency keys to the payment endpoint", branch: "you/shop-311-idempotency-keys", ticket: "SHOP-311", state: "merged", review: "approved", updated_at: ago(30 * H), ...holder("checkout/1a") }),
      // Board v2's Plans and PRs (board-v2-work): a ready PR of the release plan, and two merged.
      ...(st.items.has("release-train/5") ? [
        base("acme/shop-web", 80, { title: "Release 4.2: the new checkout flag on by default", branch: "you/rel-42-flag", ticket: "REL-42", review: "approved", need: "ready", updated_at: ago(3 * H), additions: 18, deletions: 4, ...holder("release-train/5") }),
        base("acme/shop-api", 413, { title: "Store card tokens in the vault", branch: "you/shop-312-vault-tokens", ticket: "SHOP-312", state: "merged", review: "approved", updated_at: ago(50 * H), ...holder("checkout/1b") }),
        base("acme/docs-site", 88, { title: "Fix broken links in the API guide", branch: "you/docs-88-links", ticket: null, state: "merged", review: "approved", updated_at: ago(70 * H), ...holder("docs-refresh/1") }),
      ] : []),
    ];
  }
  function prsList(): Json {
    const rows = prRows();
    if (st.herdr === "off") return { prs: [], merged: [], fetched_at: null, forge: "off", forge_why: "no acknowledged profile", host: "github.com" };
    return { prs: rows.filter(r => r.state === "open"), merged: rows.filter(r => r.state === "merged"), fetched_at: new Date(Date.parse(now()) - 40000).toISOString(), forge: "ok", forge_why: null, host: "github.com" };
  }

  // ---------------------------------------------------------------- board v2's session strips (sessions.timeline)

  /** Six hours in five-minute buckets, as herdd draws them (board_api.rs `strip`). */
  const TL_B = 300000, TL_N = 72;
  // The mock's past: what each session did in the hours before the mock started, made up once
  // per session from its id (herdd reads it from its event log and commands).
  const tlPast = new Map<string, { owner: number[]; nudges: number[]; spans: [number, number][] }>();
  const tlT0 = Date.now();
  function pastOf(s: Sess) {
    let p = tlPast.get(s.id);
    if (p) return p;
    let h = 0;
    for (const ch of s.id) h = (h * 31 + ch.charCodeAt(0)) >>> 0;
    const r = rng(h || 1);
    p = { owner: [], nudges: [], spans: [] };
    const M = 60000;
    // Back from the start of its current state: bursts of work, some started by the owner's
    // reply and, for a resting worker, the odd nudge from herd.
    let t = Math.min(tlT0, Date.parse(s.status_at || "") || tlT0) - (5 + Math.floor(r() * 25)) * M;
    const bursts = s.role ? 3 + Math.floor(r() * 5) : 1 + Math.floor(r() * 3);
    for (let i = 0; i < bursts && t > tlT0 - 6 * 3600000; i++) {
      const len = (4 + Math.floor(r() * 36)) * M;
      p.spans.push([t - len, t]);
      if (r() < 0.45) p.owner.push(t - len - Math.floor(r() * 3) * M);
      else if (s.role === "worker" && r() < 0.3) p.nudges.push(t - len - M);
      t -= len + (10 + Math.floor(r() * 50)) * M;
    }
    tlPast.set(s.id, p);
    return p;
  }

  function timeline(p: Json): Json {
    for (const k of Object.keys(p)) if (k !== "sessions") throw E("bad_request", `unknown field \`${k}\`, expected \`sessions\``);
    const want: unknown = p.sessions ?? [];
    if (!Array.isArray(want)) throw E("bad_request", "sessions: an array of session ids", { param: "sessions" });
    if (want.length > 200) throw E("bad_request", "give at most 200 sessions", { param: "sessions" });
    for (const id of want) if (typeof id !== "string" || !/^s_[0-9A-HJKMNP-TV-Z]{26}$/i.test(id)) throw E("bad_request", `${id} is not a session id`, { param: "sessions" });
    const t = Date.now();
    const until = (Math.floor(t / TL_B) + 1) * TL_B, since = until - TL_N * TL_B;
    const idx = (x: number) => Math.min(TL_N - 1, Math.max(0, Math.floor((x - since) / TL_B)));
    const inside = (x: number) => x >= since && x < until;
    const ids: string[] = want.length ? (want as string[]) : liveSessions().map(s => s.id);
    const TYPING = ["pane.reply", "nudge.continue", "nudge.report", "nudge.ci", "nudge.conflict", "nudge.comments", "session.wake"];
    const sessions = ids.map(id => {
      const s = st.sessions.get(id);
      const owner: number[] = [], nudges: number[] = [], spans: [number, number][] = [];
      if (s) {
        const past = pastOf(s);
        owner.push(...past.owner); nudges.push(...past.nudges); spans.push(...past.spans);
        // The log: its turns, the owner's messages, the typing that ended done.
        let open: number | null = null;
        for (const e of st.events) {
          if (e.subject.session !== id) continue;
          const at = Date.parse(e.ts);
          if (e.kind === "session.status") {
            if (e.payload.status === "working") { if (open == null) open = at; }
            else if (open != null) { spans.push([open, at]); open = null; }
          } else if (e.kind === "message.posted" && (e.payload.from === "owner" || e.payload.from === "local")) owner.push(at);
          else if (e.kind === "cmd.finished" && e.payload.status === "done" && TYPING.includes(e.payload.kind)) {
            const c = st.commands.get(e.payload.command);
            if (!c || (c.result && c.result.typed === false)) continue;
            if (c.kind === "pane.reply") { if (c.actor.kind === "owner" || c.actor.kind === "local") owner.push(at); }
            else nudges.push(at);
          }
        }
        // A turn that runs now (a sample session whose turn started before the log did).
        if (open == null && s.status === "working") open = Date.parse(s.status_at || "") || t;
        if (open != null) spans.push([open, Math.max(open, t)]);
      }
      const points = (xs: number[]) => [...new Set(xs.filter(inside).map(idx))].sort((a, b) => a - b);
      const agent = new Set<number>();
      for (const [a0, b0] of spans) {
        const a = Math.max(a0, since), b = Math.max(b0, a + 1);
        if (b <= since || a >= until) continue;
        for (let i = idx(a); i <= idx(b - 1); i++) agent.add(i);
      }
      return { session: id, owner: points(owner), agent: [...agent].sort((x, y) => x - y), nudge: points(nudges) };
    });
    return { since: iso(since), until: iso(until), bucket_s: TL_B / 1000, buckets: TL_N, sessions };
  }

  // ------------------------------------------------------------------------------ the Library

  function webOnly(method: string, caller: Caller) {
    if (caller.channel !== "web") throw E("bad_request", `${method} is served to the web app only`);
  }
  const libRoot = opts.libraryRoot === undefined ? SAMPLE_STORE : opts.libraryRoot;
  const origin = () => (typeof opts.contentOrigin === "function" ? opts.contentOrigin() : opts.contentOrigin) || "http://localhost:4850";
  const herdSessions = () => [...st.sessions.values()].map(s => ({ id: s.id, harness: s.harness, harness_session: s.harness_session, name: s.name, role: s.role, state: s.state, created_at: s.created_at ?? undefined }));
  const thumbs = createThumbs(undefined, opts.thumbs || "sample");
  const comments = createComments(opts.commentQuietMs);
  const goodPath = (p: Json) => {
    if (typeof p.path !== "string" || !/^[A-Za-z0-9_][A-Za-z0-9_.-]*\/[A-Za-z0-9_][A-Za-z0-9_.-]*$/.test(p.path)) throw E("bad_request", "path must be <category>/<slug>", { param: "path" });
  };
  const noStore = () => E("unavailable", "no artifacts store: set [paths].artifacts_config in profile.toml", { what: "artifacts" });
  const library = {
    list(p: Json): Json {
      if (!libRoot) return { available: false, why: "no artifacts store: set [paths].artifacts_config in profile.toml", content_origin: null, links_base: null, categories: [], artifacts: [], skipped: 0 };
      return libraryList(libRoot, origin(), origin(), p, herdSessions(), thumbs, comments);
    },
    get(p: Json): Json {
      if (!libRoot) throw noStore();
      goodPath(p);
      const r = libraryGet(libRoot, origin(), p.path, herdSessions(), thumbs, comments);
      if (!r) throw E("not_found", `no artifact ${p.path}`, { path: p.path });
      return r;
    },
    comment(p: Json): Json {
      if (!libRoot) throw noStore();
      goodPath(p);
      const t = cleanComment(p.text);
      if ("why" in t) throw E("bad_request", t.why, { param: "text" });
      const r = libraryComment(libRoot, p.path, t.text, herdSessions(), comments);
      if (!r) throw E("not_found", `no artifact ${p.path}`, { path: p.path });
      return r;
    },
  };

  // ------------------------------------------------------------------------------ live views

  const TERM_COLS = 100, TERM_ROWS = 25;
  const b64 = (t: string | Uint8Array) => Buffer.from(t).toString("base64");

  function termPicture(s: Sess, v: View): string {
    const lines = (s.snip || "").split("\n").filter(l => !/^\s*❯\s*$/.test(l)).slice(-(TERM_ROWS - 2));
    const body = lines.map((l, i) => `\x1b[${i + 1};1H` + (/^[●✓]/.test(l) ? `\x1b[32m${l[0]}\x1b[0m${l.slice(1)}` : l)).join("");
    const prompt = `\x1b[${lines.length + 2};1H\x1b[1m❯\x1b[0m ${v.typed}`;
    return `\x1b[?2026h\x1b[?25l\x1b[2J\x1b[H${body}${prompt}\x1b[?25h\x1b[?2026l`;
  }
  function termDraw(v: View) {
    const s = st.sessions.get(v.session);
    if (!s) return;
    const pic = termPicture(s, v);
    if (pic === v.drawn) return;
    v.drawn = pic;
    v.push("frame", { seq: 0, cols: TERM_COLS, rows: TERM_ROWS, full: true, data: b64(pic) });
  }
  function termEnd(v: View, reason: string) {
    if (!v.control) return;
    v.control = false;
    v.push("control", { control: false, reason });
  }

  /** Opens a live view of a session for the dev server's stream; returns its close. A session
   * herd may not read gets `closed` at once, as herdd answers. */
  function termOpen(session: string, push: (kind: string, data: Json) => void): () => void {
    const s = st.sessions.get(session);
    if (!s || s.state !== "live" || !s.role || s.restored || st.herdr !== "connected") {
      push("closed", { reason: "herd shows only the panes of live agents it started and bound since herdr connected." });
      return () => {};
    }
    const id = createHash("sha256").update(String(rand())).digest("hex").slice(0, 32);
    const v: View = { session: s.id, control: false, typed: "", drawn: "", push, timer: setInterval(() => termDraw(v), 300) };
    views.set(id, v);
    push("hello", { view: id, session: s.id, pane: s.pane, cols: TERM_COLS, rows: TERM_ROWS });
    termDraw(v);
    return () => { clearInterval(v.timer); views.delete(id); };
  }

  /** Bytes for every view of a session, as one frame of herdr's (a dev control). */
  function termBytes(session: string, bytes: Uint8Array): number {
    let n = 0;
    for (const v of views.values()) if (v.session === session) { v.push("frame", { seq: 0, cols: TERM_COLS, rows: TERM_ROWS, full: false, data: b64(bytes) }); n++; }
    return n;
  }

  function viewOf(p: Json, caller: Caller): View {
    webOnly("term.*", caller);
    const v = typeof p.view === "string" ? views.get(p.view) : undefined;
    if (!v) throw E("not_found", `no open view ${p.view}: open the session's live view again`, { reason: "no_view" });
    return v;
  }
  const heldByOwner = (v: View) => { const s = st.sessions.get(v.session); return !!s && s.state === "live" && !!s.guard && s.guard.mode === "held" && s.guard.by.kind !== "herdd"; };

  function termControl(p: Json, caller: Caller): Json {
    const v = viewOf(p, caller);
    if (v.control) return { control: true };
    if (!heldByOwner(v)) throw E("precondition", "take the session over first: the keyboard is yours only while you hold it", { reason: "not_held" });
    v.control = true;
    v.push("control", { control: true, reason: null });
    return { control: true };
  }

  function termInput(p: Json, caller: Caller): Json {
    const v = viewOf(p, caller);
    if (typeof p.text !== "string" || Buffer.byteLength(p.text) > 65536) throw E("bad_request", "text: at most 65536 bytes at once", { param: "text" });
    if (!v.control) throw E("precondition", "this view doesn't have the keyboard", { reason: "no_control" });
    if (!heldByOwner(v)) { termEnd(v, "you no longer hold the session"); throw E("precondition", "you no longer hold the session: take it over again to type", { reason: "not_held" }); }
    // The pane echoes what it is sent: printable text on the prompt line, Enter sends the line.
    const text = p.text.replace(/\x1b\[20[01]~/g, "").replace(/\x1b(\[[0-9;]*[A-Za-z~]|O.|.)/g, "");
    for (const ch of text) {
      if (ch === "\r") { const s = st.sessions.get(v.session); if (s) addSnip(s, "❯ " + v.typed); v.typed = ""; }
      else if (ch === "\x7f" || ch === "\b") v.typed = [...v.typed].slice(0, -1).join("");
      else if (ch >= " ") v.typed += ch;
    }
    termDraw(v);
    return {};
  }

  function termRelease(p: Json, caller: Caller): Json {
    termEnd(viewOf(p, caller), "you let go");
    return {};
  }

  /** One request object in, one response object out, as POST /api/rpc answers. The dev server
   * always calls as the owner on the web; a test may pass another caller. */
  function rpc(req: Json, caller: Caller = OWNER_WEB): Json {
    if (!req || typeof req !== "object" || typeof req.id !== "string") return { id: "", error: { code: "bad_request", message: "a request needs a string id" } };
    const fn = METHODS[req.method];
    if (!fn) return { id: req.id, error: { code: "unknown_method", message: `unknown method ${req.method}`, detail: { method: req.method } } };
    try {
      return { id: req.id, result: fn(req.params && typeof req.params === "object" ? req.params : {}, caller) };
    } catch (e) {
      if (e instanceof WireError) return { id: req.id, error: e.body() };
      return { id: req.id, error: { code: "internal", message: String((e as Error)?.message || e) } };
    }
  }

  // ---------------------------------------------------------------- the floor moving on its own

  function tick() {
    if (st.herdr !== "connected") return;
    const cand = liveSessions(["live"]).filter(s => s.role && !s.restored && s.status !== "blocked");
    if (!cand.length) return;
    const s = cand[Math.floor(rand() * cand.length)];
    if (s.status === "working") {
      addSnip(s, "✻ Done. Waiting for the next step.\n❯");
      if (s.role === "worker") s.turnDone = true;
      setStatus(s, "idle");
    } else {
      s.turnDone = false;
      addSnip(s, ["● Running the unit tests", "● Edit src/checkout/retry.ts", "● Reading the failing check log", "● Searching for the old client"][Math.floor(rand() * 4)]);
      setStatus(s, "working");
    }
  }
  let tickTimer: ReturnType<typeof setInterval> | null = null;
  if (opts.tickMs) tickTimer = setInterval(tick, opts.tickMs);

  /** What waits for the owner, as herdd counts it for `[backpressure]` (profile.md section 3):
   * an item that is ready, a draft with a merge verdict, or one whose open PR is ready to merge;
   * one entry per PR. Ordered by item id. */
  function reviewQueue(): Json[] {
    const mergeable = new Set(prRows().filter(r => r.state === "open" && r.need === "ready").map(r => `${r.repo}#${r.number}`));
    const out: Json[] = [];
    for (const i of [...st.items.values()].sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0))) {
      if (i.state === "done" || i.state === "closed") continue;
      const pr = i.repo && i.pr ? `${i.repo}#${i.pr}` : null;
      if (pr && out.some(w => w.pr === pr)) continue;
      const why = i.state === "ready" ? "ready" : i.state === "draft" && i.verdict === "merge" ? "verdict" : pr && mergeable.has(pr) ? "approved" : null;
      if (why) out.push({ item: i.id, pr, why });
    }
    return out;
  }

  /** A change of policy.toml's `[backpressure]` number (null: the table taken out), as if the
   * owner had approved it. */
  function setBackpressure(n: number | null) {
    st.backpressure = n;
    emit("policy.tightened", { payload: { what: "ack", detail: { file: "policy.toml", class: "tighten" } } });
  }

  function setHerdr(state: "connected" | "unreachable") {
    if (st.herdr === state) return;
    st.herdr = state;
    emit(state === "connected" ? "herdr.connected" : "herdr.lost", { payload: { why: state === "connected" ? "reconnected; terminal ids re-read" : "socket closed" } });
  }

  // ---------------------------------------------------------------- scenarios

  /** Board v2's Map needs split tabs: a workspace with a 2 × 2 tab and a one-beside-two tab,
   * holding two workers of herd's, an agent herd did not start and plain shells. */
  function addExamples() {
    const ws: Ws = { id: `w${st.layout.length + 1}`, label: "Examples", tabs: [] };
    st.layout.push(ws);
    // The sample's pane ids do not follow its workspace ids: these use a prefix none of them has.
    const P = (n: number, x: number, y: number, w: number, h: number, extra: Partial<Pane> = {}): Pane => ({ pane: `w9:p${n}`, x, y, w, h, focused: false, session: null, agent: null, label: null, ...extra });
    ws.tabs.push({ id: `${ws.id}:t1`, label: "2 × 2", panes: [
      P(1, 0, 0, 100, 25, { focused: true }), P(2, 0, 25, 100, 25, { agent: "claude", label: "scratch" }),
      P(3, 100, 0, 100, 25), P(4, 100, 25, 100, 25),
    ] });
    ws.tabs.push({ id: `${ws.id}:t2`, label: "one beside two", panes: [
      P(5, 0, 0, 100, 50, { focused: true }), P(6, 100, 0, 100, 25, { label: "logs" }), P(7, 100, 25, 100, 25),
    ] });
    const at = (min: number) => iso(Date.now() - min * 60000);
    const worker = (id: string, name: string, pane: string, status: string, min: number, item: string | null) => S({
      id, harness: "claude", harness_session: crypto.randomUUID(), role: "worker", name, plan: "checkout", item, pane, status, perm: "reviewed",
      contract_via: "flag", status_at: at(min), created_at: at(min + 30), last_turn_at: at(min), model: "opus",
      snip: status === "working" ? "● Running the integration tests\n  42 passed, 3 to go" : "✓ Pushed the branch\n❯ ",
    });
    for (const s of [
      worker("s_01JFA0Q8Z6T0V9W4K3M7N5PEX1", "example-a", "w9:p1", "working", 4, null),
      worker("s_01JFA0Q8Z6T0V9W4K3M7N5PEX2", "example-b", "w9:p4", "idle", 25, null),
      // example-c finished checkout/1a, whose PR merged: herd lists it as safe to close.
      worker("s_01JFA0Q8Z6T0V9W4K3M7N5PEX3", "example-c", "w9:p5", "idle", 70, "checkout/1a"),
    ]) st.sessions.set(s.id, s);
  }

  /** Agents herd did not start, to adopt: the claude agent in the 2 × 2 tab, which herdr lists
   * without a name (herd names it when it adopts it), and two named ones in a tab of their own. A
   * shell asked to adopt triage as the planner of docs-refresh: its card waits on Home. */
  function addAdoptable() {
    const ws = st.layout.find(w => w.label === "Personal")!;
    const P = (n: number, x: number): Pane => ({ pane: `w7:p${n}`, x, y: 0, w: 100, h: 50, focused: n === 1, session: null, agent: null, label: null });
    ws.tabs.push({ id: `${ws.id}:t${ws.tabs.length + 1}`, label: "side work", panes: [P(1, 0), P(2, 100)] });
    const at = (min: number) => iso(Date.now() - min * 60000);
    const own = (id: string, name: string | null, pane: string, min: number) => S({
      id, harness: "claude", harness_session: crypto.randomUUID(), name, pane, status: "idle", status_at: at(min), created_at: at(min + 40), last_turn_at: at(min), model: "opus",
    });
    for (const s of [
      own("s_01JFA0Q8Z6T0V9W4K3M7N5PAD0", null, "w9:p2", 50),
      own("s_01JFA0Q8Z6T0V9W4K3M7N5PAD1", "spike", "w7:p1", 12),
      own("s_01JFA0Q8Z6T0V9W4K3M7N5PAD2", "triage", "w7:p2", 6),
    ]) st.sessions.set(s.id, s);
    submit({ id: "c_01JFA1B2C3D4E5F6G7H8J9KAD1", kind: "session.adopt", params: { session: "s_01JFA0Q8Z6T0V9W4K3M7N5PAD2", role: "planner", plan: "docs-refresh" } }, { kind: "local", channel: "socket" });
  }

  let pendingLevels: Record<string, string> = {};
  const S = (o: Partial<Sess> & { id: string }): Sess => ({
    harness: "claude", harness_session: null, role: null, name: null, plan: null, item: null, state: "live", status: "idle", blocked_kind: null,
    blocked_text: null, pane: null, perm: null, contract_via: null, status_at: null, created_at: null, last_milestone_at: null, model: null,
    last_turn_at: null, composer_dirty: false, restored: false, has_news: false, unavailable: {}, snip: "", turnDone: false, ...o,
  });

  function loadSample() {
    st.machine = D.hello.machine;
    // Events from the sample, renumbered into this mock's epoch.
    for (const e of D.events) {
      st.seq = Number(e.cursor.split(":")[1]) - 1;
      const payload = e.kind === "notice.raised" && e.payload.kind === "pending_ack" ? { ...e.payload, kind: "ack" } : e.payload;
      emit(e.kind, { actor: e.actor, channel: e.channel, cause: e.cause, subject: e.subject, payload, ts: e.ts });
    }
    st.oldest = Number(D.events[0].cursor.split(":")[1]);
    st.inbox = Number(D.inbox.cursor.split(":")[1]);
    st.plans = [{ id: "adhoc", title: "Ad hoc", state: "active", planner: null }, ...D.board.plans.map((p: Json) => ({ id: p.id, title: p.title, state: "active", planner: p.planner }))];
    for (const i of D.items) st.items.set(i.id, clone(i));
    st.reports.set("checkout/1a", [{ id: "r_1a", body: "Idempotency keys are stored for 24 hours.\nA repeated request with the same key returns the first answer.", session: null }]);
    st.reports.set("checkout/1c", [{ id: "r_1c", body: "Captures retry with exponential backoff, capped at 30 s.\n<b>Not bold</b>: report text stays plain text.", session: "s_01JFA0Q8Z6T0V9W4K3M7N5P1E5" }]);
    // Layout in cells, from the sample's percentages.
    for (const t of D.layout) {
      let ws = st.layout.find(w => w.label === t.workspace);
      if (!ws) st.layout.push(ws = { id: `w${st.layout.length + 1}`, label: t.workspace, tabs: [] });
      ws.tabs.push({ id: `${ws.id}:t${ws.tabs.length + 1}`, label: t.tab, panes: t.panes.map((p: Json) => ({ pane: p.pane, x: Math.round(p.x * 2), y: Math.round(p.y / 2), w: Math.round(p.w * 2), h: Math.round(p.h / 2), focused: false, session: null, agent: null, label: PANE_LABELS[p.pane] || null })) });
    }
    // A herd ask question next to the plan dialog.
    const docs = st.layout.find(w => w.label === "Work")!.tabs.find(t => t.label === "Docs refresh")!;
    docs.panes = [{ ...docs.panes[0], w: 100 }, { pane: "w2:p2", x: 100, y: 0, w: 100, h: 50, focused: false, session: null, agent: null, label: null }];
    st.items.set("docs-refresh/3", { id: "docs-refresh/3", plan: "docs-refresh", key: "3", title: "Move the API reference to its own section", done_rule: "commit_on_default", state: "running", repo: "acme/docs-site", ticket: null, branch: "you/api-reference", pr: null, head_sha: null, land_sha: null, verdict: null, depends_on: [], startable: false, updated_at: shiftTimes("2026-11-28T07:20:00.000Z", delta) });
    for (const [i, x] of D.sessions.entries()) {
      // When each last started a turn: the running turn's start, else spread over the day.
      const turn = x.status === "working" ? x.status_at : x.status_at ? iso(Date.parse(x.status_at) - (i * 97 + 4) * 60000) : null;
      const s = S({ ...pick(x), last_turn_at: turn, snip: SNIP[x.pane] || "", unavailable: {} });
      st.sessions.set(s.id, s);
    }
    st.sessions.set("s_01JFA0Q8Z6T0V9W4K3M7N5P1LB", S({
      id: "s_01JFA0Q8Z6T0V9W4K3M7N5P1LB", harness: "codex", harness_session: "019a7f10-docs3", role: "worker", name: "docs-3", plan: "docs-refresh", item: "docs-refresh/3",
      status: "blocked", blocked_kind: "question", blocked_text: "Should the API reference keep the old URLs as redirects, or can they break?", pane: "w2:p2", perm: "reviewed",
      contract_via: "flag", status_at: shiftTimes("2026-11-28T07:33:00.000Z", delta), created_at: shiftTimes("2026-11-28T07:05:00.000Z", delta), model: "gpt-5.6-codex",
      snip: "herd ask: Should the API reference keep the old URLs\n  as redirects, or can they break?\nwaiting for an answer (herd events --wait)",
    }));
    emit("session.status", { subject: { plan: "docs-refresh", item: "docs-refresh/3", session: "s_01JFA0Q8Z6T0V9W4K3M7N5P1LB" }, payload: { status: "blocked", blocked_kind: "question", text: "Should the API reference keep the old URLs as redirects, or can they break?" } });
    // herd's supervisor is on call: the question woke it and it told the owner; idle ready work
    // woke it too, and it suggested the command that starts it.
    st.supervisor.mode = "on_call";
    supervisorCard("needs_user", "tell", "docs-3 asks whether the old API URLs may break; it waits for you", null, { plan: "docs-refresh", item: "docs-refresh/3", session: "s_01JFA0Q8Z6T0V9W4K3M7N5P1LB" }, 0.0011);
    supervisorCard("ready_idle", "act", "docs-refresh/4 has been ready to start for an hour and no worker is working", "herd spawn docs-refresh/4", { plan: "docs-refresh", item: "docs-refresh/4" }, 0.0009);
    // Lane docs meets the [grades] bar: herd's one notice names the light it earned, and Home
    // shows the owner's button that sets it.
    emit("notice.raised", { payload: { kind: "grades", lane: "docs", standing: "meets", light: "dark", text: "Lane docs has earned a darker light: it meets the bar over its last 22 runs: independent review passed 21 (95%), 0 false positives (0%), 1 override (4%). herd changes nothing: set its light with the button here, under Settings, Autopilot, Lanes, or with herd lane docs dark --until HH:MM" } });
    // Unread news for the planner, so Wake has something to point at; a reviewer whose Codex
    // version has no tested composer, so Reply and Wake say why they are off.
    st.sessions.get("s_01JFA0Q8Z6T0V9W4K3M7N5P1A1")!.has_news = true;
    st.sessions.get("s_01JFA0Q8Z6T0V9W4K3M7N5P1E5")!.unavailable = { "pane.reply": "no_composer", "session.wake": "no_composer" };
    st.sessions.get("s_01JFA0Q8Z6T0V9W4K3M7N5P1D4")!.turnDone = true;
    // The judge answered about checkout-r1's stuck stretch (incident 88), and herd filed the nudge.
    st.sessions.get("s_01JFA0Q8Z6T0V9W4K3M7N5P1D4")!.judged = { verdict: "continue", reason: "The retry tests are half written and the last run passed; it should carry on.", at: iso(Date.now() - 12 * 60000) };
    addExamples();
    addAdoptable();
    for (const s of st.sessions.values()) if (s.pane) bindPane(s.pane, s);
    for (const c of D.commands) {
      const cmd: Cmd = { ...(pickCmd(c) as Cmd) };
      if (c.kind === "ack") cmd.diffs = c.diffs.map((d: Json) => {
        // The agent's version of each file is the sample's text, so ack.file can hand it out.
        const text: string = ((ACK_FILES as Record<string, string>)[d.file] ?? d.diff) + (d.file === "policy.toml" ? POLICY_TAIL : "");
        st.files.set(d.file, text);
        const hash = sha(text);
        return { file: d.file, listed_hash: hash, live_hash: hash, acked_hash: sha("acked:" + d.file), matches: true, class: d.class, summary: [d.loosens], argv: d.argv ? [{ rule: "notify", argv: d.argv }] : [], diff: d.diff, diff_truncated: false, error: null };
      });
      if (c.kind === "ack") cmd.params = { files: cmd.diffs!.map(d => ({ content_hash: d.listed_hash, file: d.file })) };
      if (c.status === "approved" && /held/.test(c.reason || "")) cmd.held = true;
      st.commands.set(cmd.id, cmd);
    }
    // nudge.ci needs the forge in this build: the sample's held one is shown done instead.
    const ci = st.commands.get("c_01JFA1B2C3D4E5F6G7H8J9K006");
    if (ci) { ci.status = "done"; ci.held = false; ci.result = { session: ci.params.session, typed: true }; }
    // The sample's starting worker comes up a few seconds in.
    const c3 = st.commands.get("c_01JFA1B2C3D4E5F6G7H8J9K001");
    if (c3) { c3.result = { session: "s_01JFA0Q8Z6T0V9W4K3M7N5P1C3", pane: "w1:p5", name: "checkout-3", harness: "claude" }; if (opts.tickMs) later(4000, () => bound(c3)); }
    const ack = st.commands.get("c_01JFA1B2C3D4E5F6G7H8J9K003")!;
    st.pending = ack.params.files.map((f: Json) => ({ file: f.file, content_hash: f.content_hash, command: ack.id }));
    pendingLevels = { "nudge.ci": "auto" };
    for (const [k, v] of Object.entries(D.policy.levels)) st.levels[k] = v as string;
    st.caps = { "nudge.continue": 2, "nudge.comments": 3, "session.wake": 2 };
    st.grants = D.policy.grants.map((g: Json) => ({ id: g.id, origin: g.origin, kinds: g.kinds, level: g.level, plan: g.plan, repo: g.repo, created_at: g.created_at, expires_at: g.expires_at }));
    st.seq = Math.max(st.seq, ...st.events.map(e => Number(e.cursor.split(":")[1])));
  }
  function pick(x: Json): Partial<Sess> & { id: string } {
    const keys = ["id", "harness", "harness_session", "role", "name", "plan", "item", "state", "status", "blocked_kind", "blocked_text", "pane", "perm", "contract_via", "status_at", "created_at", "last_milestone_at", "model", "composer_dirty", "restored"];
    return Object.fromEntries(keys.map(k => [k, x[k] ?? (k === "composer_dirty" || k === "restored" ? false : null)])) as any;
  }
  function pickCmd(c: Json): Json {
    const keys = ["id", "kind", "class", "params", "actor", "channel", "cause", "status", "level", "reason", "rendered", "created_at", "expires_at", "result"];
    return clone(Object.fromEntries(keys.map(k => [k, c[k] ?? null])));
  }

  function loadEmpty() {
    st.machine = "7f3a9c21";
    st.profile = "example";
    st.herdr = "off";
    st.plans = [{ id: "adhoc", title: "Ad hoc", state: "active", planner: null }];
    const files = profileFiles();
    const id = "c_" + ulid(Date.now() - 4000, rand);
    const t = iso(Date.now() - 4000);
    const ack: Cmd = {
      id, kind: "ack", class: "loosen", params: { files: files.map(f => ({ content_hash: f.hash, file: f.file })) }, actor: { kind: "herdd", id: "" }, channel: "internal",
      cause: null, status: "suggested", level: null, reason: "profile files wait for the owner's acknowledgement", rendered: null, created_at: t, expires_at: null, result: null,
      diffs: files.map(f => ({ file: f.file, listed_hash: f.hash, live_hash: f.hash, acked_hash: null, matches: true, class: f.file === "policy.toml" ? "direction" : "guarded",
        summary: ["a new file: nothing of it was acknowledged before"], argv: [], diff: f.diff, diff_truncated: false, error: null })),
    };
    st.commands.set(id, ack);
    st.pending = files.map(f => ({ file: f.file, content_hash: f.hash, command: id }));
    for (const f of files) st.files.set(f.file, f.text);
    emit("herdd.started", { ts: t, payload: { api: 0, daemon: "0.1.0", epoch: st.epoch, new_epoch: true, rev: 3 } });
    cmdEvent("cmd.decided", ack);
    emit("notice.raised", { ts: t, payload: { kind: "ack", text: "profile files wait for acknowledgement: " + files.map(f => f.file).join(", ") } });
    emit("config.loaded", { ts: t, payload: { acknowledged: false, errors: [], ok: true, pending: files.map(f => f.file) } });
  }
  function profileFiles(): { file: string; hash: string; diff: string; text: string }[] {
    const out: { file: string; hash: string; diff: string; text: string }[] = [];
    const walk = (dir: string) => {
      for (const n of readdirSync(dir).sort()) {
        const p = join(dir, n);
        if (statSync(p).isDirectory()) walk(p);
        else {
          const text = readFileSync(p, "utf8");
          const lines = text.replace(/\n$/, "").split("\n");
          const file = relative(PROFILE_DIR, p);
          out.push({ file, text, hash: sha(text), diff: `--- /dev/null\n+++ profile/${file}\n@@ -0,0 +1,${lines.length} @@\n` + lines.map(l => "+" + l).join("\n") + "\n" });
        }
      }
    };
    if (existsSync(PROFILE_DIR)) walk(PROFILE_DIR);
    else out.push({ file: "policy.toml", text: "schema = 0\n", hash: sha("schema = 0\n"), diff: "--- /dev/null\n+++ profile/policy.toml\n@@ -0,0 +1,1 @@\n+schema = 0\n" });
    const order = (f: string) => (f.includes("/") ? 1 : 0);
    return out.sort((a, b) => order(a.file) - order(b.file) || a.file.localeCompare(b.file));
  }

  function loadBusy() {
    loadSample();
    // Keep the sample's three plans and add workspaces full of panes.
    const harnesses = ["claude", "codex", "claude", "pi", "claude", "codex"];
    const statuses = ["working", "working", "idle", "working", "done", "blocked", "working", "idle"];
    const shapes = [1, 2, 3, 4, 6, 9, 2, 5];
    let n = 0;
    const plansBusy = ["checkout", "docs-refresh", "ops-chores"];
    for (const [wi, label] of ["Fleet", "Review", "Night shift"].entries()) {
      const ws: Ws = { id: `w${10 + wi}`, label, tabs: [] };
      st.layout.push(ws);
      for (let ti = 0; ti < 4; ti++) {
        const count = shapes[(wi * 4 + ti) % shapes.length];
        const tab: Tab = { id: `${ws.id}:t${ti + 1}`, label: `${label.toLowerCase().replace(" ", "-")}-${ti + 1}`, panes: [] };
        const cols = Math.ceil(Math.sqrt(count)), rows = Math.ceil(count / cols);
        for (let k = 0; k < count; k++) {
          const c = k % cols, r = Math.floor(k / cols);
          const pane = `${ws.id}:p${k + 1 + ti * 10}`;
          const w = Math.floor(200 / cols), h = Math.floor(50 / rows);
          tab.panes.push({ pane, x: c * w, y: r * h, w: c === cols - 1 ? 200 - c * w : w, h: r === rows - 1 ? 50 - r * h : h, focused: k === 0, session: null, agent: null, label: null });
          n++;
          if (k === count - 1 && count > 2) continue; // a plain shell now and then
          const plan = plansBusy[n % 3];
          const key = `b${n}`;
          const item = n % 4 === 0 ? null : `${plan}/${key}`;
          if (item) st.items.set(item, { id: item, plan, key, title: `Busy item ${n}: ${["tidy the retry module", "write the migration note", "split the long test file", "rename the payment client"][n % 4]}`, done_rule: "pr_merged", state: ["running", "draft", "ready", "todo"][n % 4], repo: "acme/shop-api", depends_on: [], startable: false, updated_at: now() });
          const status = statuses[n % statuses.length];
          const id = "s_01JFB0QQQQ" + String(n).padStart(16, "0");
          const name = item ? item.replace("/", "-") : `routine-${n}`;
          st.sessions.set(id, S({
            id, harness: harnesses[n % harnesses.length], harness_session: `busy-${n}`, role: n % 11 === 0 ? null : item ? (n % 7 === 0 ? "reviewer" : "worker") : "routine",
            name: n % 9 === 0 ? `${name}-with-a-rather-long-session-name-for-wrapping` : name, plan: item ? plan : null, item, status,
            blocked_kind: status === "blocked" ? (n % 2 ? "permission" : "question") : null,
            blocked_text: status === "blocked" ? (n % 2 ? "Bash: npm run migrate -- --env staging --confirm (in services/payments, a long command that wraps)" : "Which of the two retry policies should the client use by default?") : null,
            pane, perm: "reviewed", contract_via: "flag", status_at: iso(Date.now() - n * 61000), created_at: iso(Date.now() - n * 300000), model: n % 3 === 1 ? "gpt-5.6-codex" : null,
            snip: `● step ${n}: ${["Running the unit tests", "Edit src/retry.ts", "Reading the failing log", "Waiting for review"][n % 4]}\n  ${"·".repeat(n % 30)}\n❯`,
          }));
        }
        ws.tabs.push(tab);
      }
    }
    addExamples();
    for (const s of st.sessions.values()) if (s.pane) bindPane(s.pane, s);
  }

  /** Board v2's Home and Activity (the inbox scenario): the sample data, a second agent that
   * replied, commands at every status with the events herdd appends for each, a notice more,
   * and a stretch of session, forge and command events from the sample's last event to now,
   * so Activity reads 200 back without a gap and Load older reaches the pruned one. */
  function loadInbox() {
    loadSample();
    const sid = (name: string) => [...st.sessions.values()].find(s => s.name === name)!.id;
    const SESS = { r1: sid("checkout-r1"), a2: sid("checkout-2a"), exA: sid("example-a"), exB: sid("example-b"), exC: sid("example-c"), plan: sid("checkout-planner"), rev: sid("checkout-1c-review"), dep: sid("dependency-check") };
    // A second worker finished its turn and waits: a reply in the Inbox, with its last words.
    const b = st.sessions.get(SESS.exB)!;
    b.turnDone = true; b.status = "idle"; b.status_at = iso(Date.now() - 41 * 60000);
    b.snip = "✓ Rebased on main and pushed.\n  The flaky retry test passes 20 runs in a row.\nShould I also split the long test file, or leave it for another item?\n❯ ";
    const HERD = { kind: "herdd", id: "" };
    // The sample's events move three hours back (the herd ask, stamped at load, just after the
    // others), so the stretch below fits after them and seq and time go the same way.
    for (const [i, e] of st.events.entries()) e.ts = i && i === st.events.length - 1 ? iso(Date.parse(st.events[i - 1].ts) + 20000) : iso(Date.parse(e.ts) - 3 * 3600000);
    const last = Date.parse(st.events[st.events.length - 1].ts);
    const t0 = last + 60000, t1 = Date.now() - 90000;
    const N = 272;
    // Slot i of the stretch, plus a few seconds (a chain's events stay inside its slot).
    const at = (i: number, sec = 0) => iso(t0 + ((t1 - t0) * i) / N + sec * 1000);
    let n = 0;
    const mk = (kind: string, params: Json, actor: Json, o: Partial<Cmd>): Cmd => {
      const c: Cmd = { id: "c_01JFC0ATTN" + String(++n).padStart(16, "0"), kind, class: CLASS[kind] || "act", params, actor, channel: actor.kind === "owner" ? "web" : actor.kind === "session" ? "socket" : "internal",
        cause: null, status: "done", level: null, reason: null, rendered: rendered(kind, params, params.session ? st.sessions.get(params.session) : undefined), created_at: now(), expires_at: null, result: null, ...o };
      st.commands.set(c.id, c);
      return c;
    };
    const ev = (kind: string, c: Cmd, ts: string, status: string, extra: Json = {}, actor: Json = HERD) => {
      const payload: Json = { command: c.id, kind: c.kind, status, ...extra };
      if (c.level) payload.level = c.level;
      if (c.actor.kind === "session") payload.by = c.actor.id;
      emit(kind, { actor, channel: actor.kind === "owner" ? "web" : "internal", cause: c.id, subject: subjectOf(c), payload, ts });
    };
    const OWN = { kind: "owner", id: "" };
    // Each chain: what starts it (a signal or a click), then the command's own events.
    const chains: Record<number, () => void> = {
      12: () => { // herd nudged a red CI on its own, at auto: done
        const sig = emit("signal.pr.ci_failed", { subject: subjectOf({ params: { session: SESS.a2 } }), payload: { incident: 101, subject: "pr:acme/shop-api#418", head: "a1b2c3d" }, ts: at(12) });
        const c = mk("nudge.ci", { session: SESS.a2, incident: 101 }, HERD, { level: "auto", reason: "level auto: away window grant", created_at: at(12), cause: sig.id, result: { session: SESS.a2, typed: true } });
        ev("cmd.decided", c, at(12), "approved"); ev("cmd.started", c, at(12, 4), "running"); ev("cmd.finished", c, at(12, 8), "done");
      },
      40: () => { // the planner's start failed
        const c = mk("session.start", { role: "worker", plan: "checkout", item: "checkout/4", harness: "claude", perm: "reviewed" }, { kind: "session", id: SESS.plan }, { level: "auto", reason: "level auto: a planner's spawn in its own plan", created_at: at(40), result: { error: "herdr refused the split: the tab has no room for another pane" } });
        ev("cmd.decided", c, at(40), "approved"); ev("cmd.started", c, at(40, 3), "running"); c.status = "failed"; ev("cmd.finished", c, at(40, 9), "failed", { reason: "herdr refused the split: the tab has no room for another pane" });
      },
      70: () => { // a third continue was over the cap: refused
        const sig = emit("signal.session.idle_stuck", { subject: subjectOf({ params: { session: SESS.r1 } }), payload: { incident: 102, subject: "session:" + SESS.r1, head: at(60) }, ts: at(70) });
        const c = mk("nudge.continue", { session: SESS.r1, incident: 102 }, HERD, { status: "refused", level: "auto", reason: "cap: at most 2 continues per session", created_at: at(70), cause: sig.id });
        ev("cmd.decided", c, at(70), "refused", { reason: c.reason }); ev("cmd.finished", c, at(70), "refused", { reason: c.reason });
      },
      95: () => { // a wake the owner dismissed
        const c = mk("session.wake", { session: SESS.exC }, HERD, { status: "dismissed", level: "click", reason: "level click: waiting for the owner", created_at: at(95), expires_at: iso(Date.parse(at(95)) + 600000) });
        ev("cmd.decided", c, at(95), "suggested", { reason: c.reason }); ev("cmd.finished", c, at(95, 12), "dismissed", {}, OWN);
      },
      120: () => { // a PR session nobody approved in time
        const c = mk("pr_session.start", { repo: "acme/shop-web", pr: 77, task: "review" }, HERD, { status: "expired", level: "click", reason: "level click: waiting for the owner", created_at: at(120), expires_at: at(120, 15) });
        ev("cmd.decided", c, at(120), "suggested", { reason: c.reason }); ev("cmd.finished", c, at(120, 15), "expired");
      },
      160: () => { // at observe herd only records what it would have done
        const c = mk("close.done", { session: SESS.r1 }, HERD, { status: "observed", level: "observe", reason: "level observe: recorded, not shown", created_at: at(160) });
        ev("cmd.decided", c, at(160), "observed");
      },
      200: () => { // the owner's reply ended unknown: a row in the Inbox until marked seen
        const c = mk("pane.reply", { session: SESS.rev, text: "Keep the old names as aliases for one release." }, OWN, { level: null, reason: "herdr did not answer the send; herd cannot tell whether it was typed", created_at: at(200) });
        ev("cmd.decided", c, at(200), "approved", {}, OWN); ev("cmd.started", c, at(200, 2), "running"); c.status = "unknown"; ev("cmd.finished", c, at(200, 9), "unknown", { reason: c.reason });
      },
      232: () => emit("notice.raised", { payload: { kind: "forge_wait", text: "acme/shop-web#77 has waited two days for a review." }, ts: at(232) }),
      250: () => { // the owner's report nudge waits for the pane to rest
        const c = mk("nudge.report", { session: SESS.exA }, OWN, { status: "approved", level: "click", reason: "held: the pane is working; types when it rests", created_at: at(250), held: true });
        ev("cmd.decided", c, at(250), "approved", {}, OWN);
      },
    };
    const flip = [SESS.a2, SESS.exA, SESS.rev, SESS.dep, SESS.plan, SESS.exC];
    const facts = ["pr:acme/shop-api#418", "pr:acme/shop-api#415", "pr:acme/shop-web#77", "pr:acme/shop-api#420"];
    for (let i = 0; i < N; i++) {
      if (chains[i]) { chains[i](); continue; }
      if (i % 7 === 3) { emit("fact.changed", { subject: {}, payload: { source: "forge", subject: facts[i % facts.length], head: "h" + i, changed: [i % 2 ? "checks.state: pending to success" : "updated_at"] }, ts: at(i) }); continue; }
      const s = st.sessions.get(flip[i % flip.length])!;
      emit("session.status", { subject: subjectOf({ params: { session: s.id } }), payload: { status: Math.floor(i / flip.length) % 2 ? "idle" : "working" }, ts: at(i) });
    }
  }

  if (scenario === "empty") loadEmpty();
  else if (scenario === "busy") loadBusy();
  else if (scenario === "inbox") loadInbox();
  else loadSample();
  if (scenario === "paused") {
    st.paused = true;
    emit("policy.tightened", { ...OWNER, payload: { detail: "lunch break", what: "pause" } });
  }
  if (scenario === "herdr-lost") setHerdr("unreachable");
  if (bare) {
    // Nothing waits, and every file the board edits starts as the bare profile's, approved.
    for (const c of st.commands.values()) if (c.kind === "ack" && c.status === "suggested") c.status = "dismissed";
    st.pending = [];
    pendingLevels = {};
    for (const f of ["profile.toml", "policy.toml", "rules.toml"]) st.files.delete(f);
    Object.assign(st.supervisor, { mode: "off", configured: false, until: null, then: null });
  }
  if (scenario !== "empty") addWork();

  /** Board v2's Plans (board-v2-work): every sample plan gets work that is done (its merged
   * run) and work ahead (its frontier), and a plan with no planner, mostly shipped. */
  function addWork() {
    const at = (h: number) => iso(Date.now() - h * 3600000);
    const item = (id: string, o: Json) => {
      const [plan, key] = id.split("/");
      st.items.set(id, { id, plan, key, title: "", done_rule: "pr_merged", state: "todo", repo: null, ticket: null, branch: null, pr: null, head_sha: null, land_sha: null, verdict: null, depends_on: [], startable: false, note_path: null, updated_at: at(4), ...o });
    };
    item("checkout/1b", { title: "Store card tokens in the vault", state: "done", repo: "acme/shop-api", ticket: "SHOP-312", branch: "you/shop-312-vault-tokens", pr: 413, land_sha: "4be81c0", updated_at: at(50) });
    item("checkout/2b", { title: "Saved cards: ask for 3-D Secure again", state: "blocked", repo: "acme/shop-api", depends_on: ["checkout/2a"], updated_at: at(6) });
    item("checkout/5", { title: "Turn the new client on for a tenth of the traffic", repo: "acme/shop-api", depends_on: ["checkout/3"], updated_at: at(20) });
    item("docs-refresh/1", { title: "Fix broken links in the API guide", state: "done", done_rule: "commit_on_default", repo: "acme/docs-site", branch: "you/docs-88-links", pr: 88, land_sha: "a91d2e7", updated_at: at(70) });
    item("docs-refresh/4", { title: "Add a changelog page", done_rule: "commit_on_default", repo: "acme/docs-site", updated_at: at(9) });
    item("ops-chores/backups", { title: "Check that the nightly backups restore", state: "done", done_rule: "manual", repo: "acme/infra-tools", updated_at: at(80) });
    item("ops-chores/alerts", { title: "Quiet the disk alerts on the build hosts", state: "done", done_rule: "commit_on_default", repo: "acme/infra-tools", updated_at: at(40) });
    item("ops-chores/logs", { title: "Keep build logs for 30 days, not 90", done_rule: "commit_on_default", repo: "acme/infra-tools", updated_at: at(12) });
    st.plans.push({ id: "release-train", title: "Mobile release 4.2", state: "active", planner: null });
    for (const [k, title] of [["1", "Cut the release branch"], ["2", "Freeze the strings"], ["3a", "Ship the beta to testers"], ["3b", "Fix the two beta crashes"], ["4", "Write the store notes"]] as const) {
      item(`release-train/${k}`, { title, state: "done", repo: "acme/shop-web", updated_at: at(200 - Number.parseInt(k, 10) * 30) });
    }
    item("release-train/5", { title: "Turn the new checkout flag on by default", state: "ready", repo: "acme/shop-web", ticket: "REL-42", branch: "you/rel-42-flag", pr: 80, updated_at: at(3) });
    item("release-train/6", { title: "Submit to the stores", depends_on: ["release-train/5"], updated_at: at(3) });
    item("release-train/7", { title: "Watch the crash rate for a week", done_rule: "manual", depends_on: ["release-train/6"], updated_at: at(3) });
    // Two holds on this item: herd held it when its worker moved it into the lane, and the
    // worker forced it Lit when it asked something. It is forced Lit until both are lifted.
    if (st.items.has("docs-refresh/3")) {
      const worker = [...st.sessions.values()].find(x => x.item === "docs-refresh/3");
      const by = worker ? { kind: "session", id: worker.id } : { kind: "local", id: "" };
      st.lit.set("docs-refresh/3", [
        { id: "move", source: "move", reason: "moved into lane docs when its repository changed", by, at: at(0.9) },
        { id: `force:${holderOf(by)}`, source: "force", reason: "the worker asked a question", by, at: at(0.3) },
      ]);
    }
    st.reports.set("release-train/3b", [{ id: "r_3b", body: "Both crashes came from the old image cache.\nFixed by clearing it on upgrade; no crash in 2 days of beta.", session: null }]);
    emit("item.state", { subject: { plan: "checkout", item: "checkout/2b" }, payload: { from: "todo", to: "blocked", why: "waits for checkout/2a" } });
    emit("item.report", { actor: { kind: "session", id: "s_01JFA0Q8Z6T0V9W4K3M7N5P1E5" }, channel: "socket", subject: { plan: "checkout", item: "checkout/1c", session: "s_01JFA0Q8Z6T0V9W4K3M7N5P1E5" }, payload: {} });
  }

  /** A shell on this machine (a local caller) files a command (a dev control): policy.pause,
   * policy.resume, a lit.force or lit.clear of an item, or a lane.switch. A resume, a clear and
   * a switch that turns a light down then wait in Needs you for the owner's confirmed approve. */
  function shell(kind: string, params: Json = {}): Json {
    return rpc({ id: "dev", method: "cmd.submit", params: { id: "c_" + ulid(Date.now(), rand), kind, params } }, { kind: "local", channel: "socket" });
  }

  /** Sets a session's status by hand (a dev control), as if herdr had reported it. */
  function setSessionStatus(id: string, status: string): boolean {
    const s = st.sessions.get(id) || [...st.sessions.values()].find(x => x.name === id || x.pane === id);
    if (!s || s.state !== "live" || !["idle", "working", "done", "blocked"].includes(status)) return false;
    if (status === "blocked") { s.blocked_kind = "question"; s.blocked_text = "Which of the two options should I take?"; }
    if (status === "working") s.turnDone = false;
    setStatus(s, status);
    return true;
  }

  return {
    scenario,
    rpc,
    tick,
    setHerdr,
    setBackpressure,
    setBudget,
    parityNotices,
    agentWrites,
    setSessionStatus,
    shell,
    /** The Library's page previews: the picture of a path for GET /api/thumb, and the mode. */
    thumbs,
    /** The answer of POST /api/session for a token the server made. */
    session: (token: string, days = 7) => ({ write_token: token, expires_at: iso(Date.now() + days * 86400000), profile: st.profile, machine: st.machine }),
    get machine() { return st.machine; },
    get epoch() { return st.epoch; },
    head,
    /** Events after a cursor for the SSE stream, or the gap error it gets instead. */
    after(since: string | null): { events: Json[] } | { gap: Json } {
      try {
        const from = since ? cursorSeq(since) : st.seq;
        return { events: st.events.filter(e => Number(e.cursor.split(":")[1]) > from).map(clone) };
      } catch (e) {
        if (e instanceof WireError && e.code === "gap") return { gap: e.body() };
        return { gap: E("gap", "cursor is from another epoch", { reason: "epoch_changed", oldest: `${st.epoch}:${st.oldest}`, head: head() }, "herd board --json").body() };
      }
    },
    subscribe(fn: Listener) { listeners.add(fn); return () => listeners.delete(fn); },
    /** GET /api/term/<session>'s events, and frames of a test's own bytes for its views. */
    termOpen,
    termBytes,
    stop() { if (tickTimer) clearInterval(tickTimer); for (const t of timers) clearTimeout(t); timers.clear(); listeners.clear(); for (const v of views.values()) clearInterval(v.timer); views.clear(); },
  };
}

export type Mock = ReturnType<typeof createMock>;
