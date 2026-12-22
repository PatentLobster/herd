// What the Floor says about a pane: its state (one of six), the short lead and the rest
// of the sentence, how long it has been quiet, its PR's four gates, and why an action is off.
// Pure: built from the answers of layout.get, sessions.list, board.get and prs.list.

import { treeOf, rects, type Node, type PaneRect } from "./layout";
import type { Board, BoardPlan, BoardRow, Guard, HandBackParked, Item, Judged, Layout, LayoutTab, Pr, PrsList, Session } from "./types";

/** The states: failing, waiting on you, working, resting, safe to close, quiet. */
export type St = "bad" | "you" | "work" | "rest" | "close" | "quiet";
export const RANK: Record<St, number> = { bad: 0, you: 1, work: 2, rest: 3, close: 4, quiet: 5 };
export const ST_TITLE: Record<St, string> = { bad: "Failing", you: "Waiting on you", work: "Working", rest: "Resting", close: "Safe to close", quiet: "Quiet" };

/** A gate light: green, red (`n`), waiting (`w`) or not there yet (`o`). */
export type Gate = "" | "n" | "w" | "o";

/** What runs in a pane: a session herd started, an agent herd did not start (an unmanaged or
 * restored row, or an agent herdr lists with no row), or a plain shell. */
export type PaneKind = "herd" | "foreign" | "shell";

export interface TabRef { ws: string; wsLabel: string; id: string; label: string }

/** One pane (or a session with no pane on the layout) as the Floor shows it. */
export interface Tile {
  key: string;
  pane: string | null;
  tab: TabRef | null;
  session: Session | null;
  kind: PaneKind;
  agent: string | null;
  name: string;
  plan: string | null;
  st: St;
  lead: string;
  say: string;
  /** Since when it is in its state (ms epoch), null when unknown. */
  since: number | null;
  pr: Pr | null;
  gates: Gate[] | null;
  /** Its row in board.get's needs_you, when it has one. */
  row: BoardRow | null;
  /** Its index among the panes of its tab, in herdr's order. */
  order: number;
}

/** One herdr tab with its tree and the panes' rectangles. */
export interface TabView extends TabRef {
  area: { x: number; y: number; w: number; h: number };
  zoomed: boolean;
  focused: string | null;
  tree: Node | null;
  rects: PaneRect[];
  /** The tiles of the tab's panes, by pane id (shells included). */
  panes: Map<string, Tile>;
}

export interface FloorModel {
  tiles: Tile[];
  tabs: TabView[];
  tabOf: Map<string, TabView>;
  /** Plan id → title, in board.get's order. */
  plans: Map<string, string>;
  herdr: string;
}

const short = (id: string) => id.replace(/^s_/, "").slice(-6).toLowerCase();

export function ageText(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  if (s < 60) return "now";
  const m = Math.floor(s / 60);
  if (m < 60) return m + " min";
  const h = Math.floor(m / 60);
  if (h < 24) return m % 60 && h < 3 ? `${h}h ${m % 60}m` : h + "h";
  return Math.floor(h / 24) + "d";
}

const prKey = (v: { id: string } | string | null): string | null => (v == null ? null : typeof v === "string" ? v : v.id);

/** The four gates of a PR: CI, review, base, threads. */
export function gatesOf(pr: Pr): Gate[] {
  const ci = pr.checks && pr.checks.state;
  const g1: Gate = ci === "success" ? "" : ci === "failure" || ci === "error" ? "n" : ci === "pending" ? "w" : "o";
  const g2: Gate = pr.review === "approved" ? "" : pr.review === "changes_requested" ? "n" : "o";
  const g3: Gate = pr.mergeable === "no" || pr.mergeable === "conflict" ? "n" : pr.behind ? "w" : "";
  const g4: Gate = pr.threads && pr.threads.unresolved > 0 ? "w" : "";
  return [g1, g2, g3, g4];
}

const inSection = (b: Board | undefined, sec: keyof Board["sections"], sid: string) =>
  !!b && (b.sections[sec] || []).some(r => r.session && r.session.id === sid);

/** The state, lead and sentence of a session. */
export function classify(s: Session, board: Board | undefined, pr: Pr | null, now: number): Pick<Tile, "st" | "lead" | "say" | "row"> {
  const row = board ? (board.sections.needs_you || []).find(r => r.session && r.session.id === s.id && r.why !== "suggestion") || null : null;
  const since = Date.parse(s.status_at || s.created_at || "");
  const forHow = Number.isNaN(since) ? "" : now - since < 60000 ? "just now" : "for " + ageText(now - since);
  if (row) {
    const lead = row.why === "blocked" ? (s.blocked_kind === "question" ? "Asked you" : "Blocked") : row.why === "unconfirmed" ? "Check it" : "Needs you";
    return { st: "you", lead, say: (row.text || s.blocked_text || "").split("\n")[0]!.slice(0, 160), row };
  }
  if (s.state === "lost") return { st: "bad", lead: "Lost", say: "herd lost its pane", row: null };
  if (pr && pr.checks && (pr.checks.state === "failure" || pr.checks.state === "error")) {
    const failed = (pr.checks.failed || []).slice(0, 3).join(", ");
    return { st: "bad", lead: "CI failing", say: `${pr.repo.split("/").pop()}#${pr.number}${failed ? ": " + failed : ""}`, row: null };
  }
  if (s.state === "starting") return { st: "work", lead: "Starting", say: "waits for its contract", row: null };
  if (s.status === "blocked") return { st: "you", lead: s.blocked_kind === "question" ? "Asked you" : "Blocked", say: (s.blocked_text || "").split("\n")[0]!.slice(0, 160), row: null };
  if (s.status === "working") return { st: "work", lead: "Working", say: forHow, row: null };
  if (inSection(board, "safe_to_close", s.id)) return { st: "close", lead: "Safe to close", say: pr && pr.state === "merged" ? "its PR merged" : "its work is done", row: null };
  if (inSection(board, "stale", s.id)) return { st: "quiet", lead: "Stale", say: forHow, row: null };
  if (pr && pr.state === "open") {
    const ready = pr.checks && pr.checks.state === "success" && pr.review === "approved";
    const why = [pr.checks && pr.checks.state === "pending" ? "CI running" : pr.checks && pr.checks.state === "success" ? "CI green" : "", pr.behind ? "behind base" : ""].filter(Boolean).join(", ");
    return { st: "rest", lead: ready ? "Ready" : "In review", say: why, row: null };
  }
  if (inSection(board, "finished", s.id) || s.status === "done") return { st: "rest", lead: "Turn done", say: forHow, row: null };
  if (s.status === "unknown" || s.status == null) return { st: "quiet", lead: "Unknown", say: "herdr gives no status", row: null };
  return { st: "quiet", lead: s.role === "planner" || s.role === "desk" ? "Resting" : "Idle", say: forHow, row: null };
}

export const sessionName = (s: Session) => s.name || s.role || short(s.id);

/** The Floor's model: every pane of every tab, and the live sessions with no pane on it. */
export function floorModel(layout: Layout | undefined, sessions: Session[] | undefined, board: Board | undefined, prs: PrsList | undefined, now: number): FloorModel {
  const byId = new Map<string, Session>(), byPane = new Map<string, Session>();
  for (const s of sessions || []) { byId.set(s.id, s); if (s.pane && (s.state === "live" || s.state === "starting")) byPane.set(s.pane, s); }
  const prOf = new Map<string, Pr>();
  for (const pr of [...((prs && prs.prs) || []), ...((prs && prs.merged) || [])]) { const sid = prKey(pr.session); if (sid && (pr.state === "open" || !prOf.has(sid))) prOf.set(sid, pr); }
  const plans = new Map<string, string>();
  for (const p of (board && board.plans) || []) plans.set(p.id, p.title || p.id);

  const tile = (s: Session | null, pane: string | null, tab: TabRef | null, agent: string | null, label: string | null, order: number): Tile => {
    if (!s) {
      const kind: PaneKind = agent ? "foreign" : "shell";
      return {
        key: "p:" + pane, pane, tab, session: null, kind, agent, name: label || agent || "shell", plan: null,
        st: "quiet", lead: agent ? "Not herd's" : "Shell", say: agent ? `${agent}, started outside herd` : "no agent", since: null, pr: null, gates: null, row: null, order,
      };
    }
    const pr = prOf.get(s.id) || null;
    const c = classify(s, board, pr, now);
    const kind: PaneKind = s.role != null && !s.restored ? "herd" : "foreign";
    const since = Date.parse(s.status_at || s.created_at || "");
    return {
      key: "s:" + s.id, pane, tab, session: s, kind, agent: agent || s.harness, name: label && kind === "foreign" ? label : sessionName(s), plan: s.plan,
      ...c, since: Number.isNaN(since) ? null : since, pr, gates: pr && pr.state === "open" ? gatesOf(pr) : null, order,
    };
  };

  const tiles: Tile[] = [];
  const tabs: TabView[] = [];
  const tabOf = new Map<string, TabView>();
  const placed = new Set<string>();
  for (const ws of (layout && layout.workspaces) || []) {
    for (const t of ws.tabs) {
      if (!t.panes.length) continue;
      const ref: TabRef = { ws: ws.id, wsLabel: ws.label || ws.id, id: t.id, label: t.label || t.id };
      const view = tabView(ref, t);
      const order = new Map(view.rects.map(r => [r.pane, r.i]));
      for (const p of t.panes) {
        const s = (p.session && byId.get(p.session)) || byPane.get(p.pane) || null;
        if (s) placed.add(s.id);
        const x = tile(s, p.pane, ref, p.agent, p.label, order.get(p.pane) ?? 0);
        view.panes.set(p.pane, x);
        if (x.kind !== "shell") tiles.push(x);
      }
      tabs.push(view);
      tabOf.set(t.id, view);
    }
  }
  for (const s of sessions || []) {
    if (placed.has(s.id) || (s.state !== "live" && s.state !== "starting")) continue;
    tiles.push(tile(s, s.pane, null, null, null, 0));
  }
  return { tiles, tabs, tabOf, plans, herdr: (layout && layout.herdr) || (board && board.herdr) || "off" };
}

export function tabView(ref: TabRef, t: LayoutTab): TabView {
  const tree = treeOf(t);
  const area = t.area && t.area.w > 0 && t.area.h > 0 ? t.area : { x: 0, y: 0, w: Math.max(1, ...t.panes.map(p => p.x + p.w)), h: Math.max(1, ...t.panes.map(p => p.y + p.h)) };
  const focused = t.panes.find(p => p.focused)?.pane || null;
  return { ...ref, area, zoomed: !!t.zoomed, focused, tree, rects: rects(tree, area), panes: new Map() };
}

// ------------------------------------------------------------------ why an action is off

/** Why Open pane is off, or null. The owner may bring any pane forward. */
export function focusBlock(t: Tile, herdr: string): string | null {
  if (herdr !== "connected") return "Waits for herdr to come back.";
  const s = t.session;
  if (!s) return t.pane ? null : "It has no pane.";
  if (s.state !== "live") return "Only a live session has a pane to open.";
  if (s.focusable === false) return refused(s, "pane.focus") || "herd cannot open this pane now.";
  return null;
}

const REFUSED: Record<string, string> = {
  no_composer: "herd has no tested composer check for this harness version, so it types nothing into it.",
  no_harness_session: "herd has no harness session id to resume it with.",
  no_resume: "Its harness has no resume arguments.",
  lifetime: "Waits for herdr to settle after it reconnected.",
  herdr_readonly: "Another herd instance acts on this herdr.",
  state: "Only a live session has a pane to open.",
  not_allowed: "herd did not start this agent.",
};
export function refused(s: Session, kind: string): string | null {
  const r = s.unavailable && s.unavailable[kind];
  return r ? REFUSED[r] || `herd refuses it now (${r}).` : null;
}

/** How herd's messages reach the session, for the panel's line under its name; null when
 * herd sends it none (a session it did not start, or one the owner holds). */
export function deliveryWord(s: Session | null): string | null {
  if (!s || !s.delivery || heldOf(s)) return null;
  return s.delivery === "hook" ? "messages by hook" : "messages typed";
}

/** The session's hold, while the owner holds it. */
export const heldOf = (s: Session | null): Guard | null => (s && s.guard && s.guard.mode === "held" ? s.guard : null);

const HELD = "You hold this session: herd types nothing into it until you hand it back.";

/** Who holds or guards the session and since when, as the panel says it; null while free. */
export function guardLine(g: Guard | undefined, now: number): string | null {
  if (!g) return null;
  const at = Date.parse(g.since);
  const since = Number.isNaN(at) ? "" : now - at < 60000 ? " just now" : " for " + ageText(now - at);
  if (g.mode === "guarded") return "Guarded" + since + ": herd asks you before it acts on it.";
  if (g.by.kind === "herdd") return "Held by herd" + since + ": herdr restored it without herd's flags, so outside its sandbox. herd types nothing into it until its restart starts it there again; a hand back leaves it running as it is.";
  const who = g.by.kind === "local" ? "you, from a shell," : g.by.kind === "owner" ? "you" : g.by.kind;
  const n = g.parked || 0;
  return `Held by ${who}${since}${g.reason ? " (" + g.reason + ")" : ""}. herd parked ${n === 0 ? "nothing" : n === 1 ? "1 act" : n + " acts"}${n === 0 ? "" : "; after a hand back it looks at its own again"}.`;
}

const VERDICT_WORDS: Record<string, string> = { done: "done", continue: "continue", needs_user: "needs you", blocked: "blocked" };

/** The judge's latest answer, as the panel says it: the outcome named, when, and its one line
 * cut short: "herd's judge said blocked 12 min ago: the tests need a database it can't
 * reach." Without an answer it says why. Null when the judge never answered. */
export function judgedLine(j: Judged | undefined, now: number): string | null {
  if (!j) return null;
  const at = Date.parse(j.at);
  const when = Number.isNaN(at) ? "" : now - at < 60000 ? " just now" : " " + ageText(now - at) + " ago";
  const raw = j.reason.replace(/\s+/g, " ").trim();
  const line = raw.length > 160 ? raw.slice(0, 159).trimEnd() + "…" : raw;
  const end = (t: string) => (t && !/[.!?…]$/.test(t) ? t + "." : t);
  if (!j.verdict) return `herd's judge gave no answer${when}${j.error ? " (" + j.error + ")" : ""}${line ? ": " + end(line) : "."} herd files its nudge as it would without a judge.`;
  const said = VERDICT_WORDS[j.verdict] || j.verdict;
  return `herd's judge said ${said}${when}${line ? ": " + end(line) : "."}`;
}

/** Why Take over is off, or null. */
export function takeOverBlock(t: Tile): string | null {
  const s = t.session;
  if (!s || t.kind !== "herd") return "herd holds only sessions it started: it types into nothing else.";
  if (s.state !== "live") return "Only a live session can be taken over.";
  return null;
}

export function replyBlock(t: Tile): string | null {
  const s = t.session;
  if (!s || t.kind !== "herd") return "herd only types into panes it started.";
  if (s.state !== "live") return "Only a live session takes a reply.";
  if (heldOf(s)) return HELD + " Type in its pane, or hand it back with a note.";
  if (s.status === "blocked" && s.blocked_kind !== "question") return "It is blocked on a permission prompt. Answer in the pane: herd never types into it.";
  return refused(s, "pane.reply");
}

export function nudgeBlock(t: Tile): string | null {
  const s = t.session;
  if (!s || t.kind !== "herd" || s.state !== "live") return "herd only nudges a live session it started.";
  if (heldOf(s)) return HELD;
  return refused(s, "session.wake");
}

/** The forge nudges need the session's PR. */
export function forgeBlock(t: Tile): string | null {
  return nudgeBlock(t) || (t.pr ? null : "Its item records no PR: herd nudges about a PR's CI, conflicts and review comments.");
}

export function closeBlock(t: Tile): string | null {
  const s = t.session;
  if (!s || t.kind !== "herd") return "herd closes only sessions it started.";
  if (s.state === "starting") return "It can be closed once it is live.";
  if (s.state !== "live") return "Only a live session can be closed.";
  if (heldOf(s)) return HELD + " Hand it back first, or end it in its pane.";
  return null;
}

/** Why herd cannot change herdr's layout now, or null. */
export function herdrBlock(herdr: string): string | null {
  if (herdr === "connected") return null;
  return herdr === "readonly" ? "Another herd instance acts on this herdr: herd only reads it." : herdr === "off" ? "This profile watches no herdr." : "Waits for herdr to come back.";
}

/** Why the pane cannot move now, or null. */
export function moveBlock(t: Tile, herdr: string): string | null {
  return herdrBlock(herdr) || (!t.pane || !t.tab ? "It has no pane on herdr's layout." : null);
}

// --- adopt ---

/** The roles session.adopt gives. */
export type AdoptRole = "planner" | "worker" | "desk";
export const ADOPT_ROLE_WORDS: Record<AdoptRole, string> = { planner: "Planner", worker: "Worker", desk: "The desk" };

/** Whether the tile is an agent herd did not start with a row herd keeps, the one kind of
 * agent session.adopt takes. */
export const adoptable = (t: Tile): boolean => !!t.session && t.session.role == null && !t.session.restored;

/** Why Adopt… is off for an agent herd did not start, or null. */
export function adoptBlock(t: Tile, herdr: string): string | null {
  const s = t.session;
  if (!s || !adoptable(t)) return "herd adopts only an agent it did not start.";
  if (s.state !== "live") return "Only a live agent can be adopted.";
  const h = herdrBlock(herdr);
  if (h) return h;
  if (s.unavailable && s.unavailable["session.adopt"] === "no_name") return "herdr lists this agent without a name, and herd types only into agents herdr names.";
  if (!s.adopt_roles || !s.adopt_roles.length) return `Its harness, ${s.harness}, lists no role herd can give it.`;
  return null;
}

/** The plans a planner may be adopted into: each whose planner is not starting or live.
 * Ad hoc has no planner. */
export function adoptPlans(plans: BoardPlan[], sessions: Session[]): BoardPlan[] {
  const live = new Set(sessions.filter(s => s.state === "starting" || s.state === "live").map(s => s.id));
  return plans.filter(p => p.id !== "adhoc" && (!p.planner || !live.has(p.planner)));
}

/** The items a worker may be adopted into: not done or closed, with no live worker, and not
 * in a dim or dark lane (whose worker starts in its sandbox, so herd starts a new one). */
export function adoptItems(items: Item[]): Item[] {
  return items.filter(i => i.state !== "done" && i.state !== "closed" && !i.session && !(i.lane && (i.lane.light === "dim" || i.lane.light === "dark")));
}

/** The desk herd started, while it is starting or live. */
export function liveDesk(sessions: Session[]): Session | null {
  return sessions.find(s => s.role === "desk" && (s.state === "starting" || s.state === "live") && !s.restored) || null;
}

/** Why one role of the Adopt… menu is off, or null. `items` is null while they are read. */
export function adoptRoleBlock(s: Session, role: AdoptRole, plans: BoardPlan[], sessions: Session[], items: Item[] | null): string | null {
  if (!(s.adopt_roles || []).includes(role)) return `A ${s.harness} agent cannot be herd's ${role}: its harness lists no such role.`;
  if (role === "planner" && !adoptPlans(plans, sessions).length) return "Every plan has a live planner.";
  if (role === "worker" && items && !adoptItems(items).length) return "No item waits for a worker: each is done, closed, has a live worker or is in a dim or dark lane.";
  if (role === "desk") { const d = liveDesk(sessions); if (d) return `The desk is live already: ${d.name || d.id}.`; }
  return null;
}

/** "as planner of docs-refresh", "as worker of docs-refresh/4" or "as the desk". */
export function adoptAs(role: string, plan: string | null | undefined, item: string | null | undefined): string {
  return role === "planner" ? `as planner of ${plan || "its plan"}` : role === "worker" ? `as worker of ${item || "its item"}` : role === "desk" ? "as the desk" : `as ${role}`;
}

/** What the panel says instead of the last words, or null when herd may read the pane. */
export function noPeek(t: Tile, herdr: string): string | null {
  if (herdr !== "connected") return "herdr is not connected, so herd cannot read the pane.";
  if (t.kind === "shell") return "A plain shell: herd reads only the panes of agents it started.";
  if (t.kind === "foreign") return "herd did not start this agent, so it never reads its pane.";
  if (!t.session || t.session.state !== "live") return "Only a live session's pane is read.";
  return null;
}

// --- board-v2-shell ---

/** The Home count in the frame: what needs the owner (board.get's `needs_you`) and the
 * sessions that replied and wait (`finished`). Notices never count. Home's
 * attention list may refine it. */
export function inboxCount(board: Board | undefined | null): number {
  if (!board) return 0;
  return (board.sections.needs_you || []).length + (board.sections.finished || []).length;
}

/** A pane's PR as a link: its address on the forge (herdd builds it; anything else is dropped)
 * and its short name, "repo#n". */
export function prLink(pr: Pr | null): { href: string; label: string; title: string } | null {
  if (!pr || typeof pr.url !== "string") return null;
  if (!/^https:\/\/[A-Za-z0-9.-]{1,100}\/[A-Za-z0-9_.-]{1,100}\/[A-Za-z0-9_.-]{1,100}\/pull\/[0-9]{1,9}$/.test(pr.url) || /\/\.\.?\//.test(pr.url)) return null;
  const label = `${pr.repo.split("/").pop()}#${pr.number}`;
  const state = pr.state === "merged" ? "merged" : pr.draft ? "draft" : pr.state;
  return { href: pr.url, label, title: `${pr.repo}#${pr.number}${pr.title ? ": " + pr.title : ""} (${state}). Opens on the forge.` };
}

/** What a hand back does with herd's parked acts, by policy.toml [hand_back] parked, in one
 * sentence. With no approved profile, herd uses the default, cards. */
export function handBackWords(parked: HandBackParked | undefined): string {
  switch (parked || "cards") {
    case "type": return "Then herd files again what it parked of its own and types what its levels allow after your note.";
    case "drop": return "Then herd drops what it parked of its own: your note is all the session gets.";
    default: return "Then herd files again what it parked of its own as cards in your Inbox: nothing more is typed until you approve one.";
  }
}
