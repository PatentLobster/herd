// What Plans, PRs, Library and Start a session share: the reads the Floor does not make
// (items.list, items.get, an item's events, hello, library.list, library.get), the Library's one
// write (library.comment), what each screen's controls are set to while the page is open (never
// in browser storage), the hash parameters, and the pure words and models of the work.
// board.get, sessions.list, prs.list and settings.get come from store.ts, which reads them for
// the Floor anyway.

import { useEffect, useSyncExternalStore } from "react";
import * as api from "./api";
import { changedWords, guardSentence, handedBack, litSentence, takenOver } from "./attention";
import * as S from "./store";
import type {
  ArtifactComment, ArtifactFull, ArtifactPage, Board, BoardPlan, EventsRead, Hello, Item, ItemDetail, Kind, LibraryFull, PrFull, PrsFull, Session,
  WorkEvent, WorkKindParams,
} from "./types";

// ------------------------------------------------------------------ calls

/** The calls these screens make that api.ts's Methods does not name. */
interface Calls {
  hello: [{ client: string }, Hello];
  "items.list": [Record<string, never>, { items: Item[] }];
  "items.get": [{ item: string }, ItemDetail];
  "events.read": [{ since: string; limit: number; item?: string }, EventsRead];
  "library.list": [Record<string, never>, LibraryFull];
  "library.get": [{ path: string }, { artifact: ArtifactPage }];
  "library.comment": [{ path: string; text: string }, { comment: ArtifactComment }];
}
const rawCall = api.call as unknown as (m: string, p: unknown) => Promise<unknown>;
function rpc<M extends keyof Calls>(m: M, p: Calls[M][0]): Promise<Calls[M][1]> { return rawCall(m, p) as Promise<Calls[M][1]>; }

/** One command from these screens, through the store's act (busy, toast, refetch). */
export function actW<K extends keyof WorkKindParams>(key: string, kind: K, params: WorkKindParams[K], verbs: { done?: string; running?: string } = {}) {
  return S.act(key, kind as unknown as Kind, params as never, verbs).then(c => { void S.load("prs"); schedule(["items"]); return c; });
}

// ------------------------------------------------------------------ state

export interface StartForm {
  role: string; plan: string; item: string; harness: string; perm: string; model: string;
  repo: string; workspace: string; focus: boolean; force: boolean; prompt: string; cwd: string;
}
export const START_BLANK: StartForm = { role: "worker", plan: "", item: "", harness: "", perm: "", model: "", repo: "", workspace: "", focus: false, force: false, prompt: "", cwd: "" };

export interface UI {
  plansView: "lines" | "items";
  group: "plan" | "need" | "repo";
  q: string;
  /** Plans whose done run is unfolded into stations. */
  unfolded: Set<string>;
  prQ: string;
  prGroup: "need" | "repo" | "plan";
  /** The task picked for a PR's new session, by repo#number. */
  prTask: Record<string, string>;
  libQ: string;
  libCat: string;
  libOpen: boolean;
  libSort: string;
  libView: "cards" | "list";
  start: StartForm;
  /** The hash the Start form last took its plan and item from. */
  startFrom: string;
}

export interface WorkState {
  items: S.Entry<Item[]>;
  hello: S.Entry<Hello>;
  library: S.Entry<LibraryFull>;
  detail: Map<string, S.Entry<ItemDetail>>;
  events: Map<string, S.Entry<WorkEvent[]>>;
  pages: Map<string, S.Entry<ArtifactPage>>;
  ui: UI;
}

let state: WorkState = {
  items: { loading: false }, hello: { loading: false }, library: { loading: false },
  detail: new Map(), events: new Map(), pages: new Map(),
  ui: { plansView: "lines", group: "plan", q: "", unfolded: new Set(), prQ: "", prGroup: "need", prTask: {}, libQ: "", libCat: "", libOpen: false, libSort: "updated", libView: "cards", start: { ...START_BLANK }, startFrom: "" },
};
const fns = new Set<() => void>();
function set(patch: Partial<WorkState>) { state = { ...state, ...patch }; for (const fn of fns) fn(); }
const sub = (fn: () => void) => { fns.add(fn); return () => { fns.delete(fn); }; };
export const workState = () => state;

/** A slice of these screens' state; the component renders again when it changes. */
export function useWork<T>(sel: (s: WorkState) => T): T { return useSyncExternalStore(sub, () => sel(state)); }
export function setUI(patch: Partial<UI>) { set({ ui: { ...state.ui, ...patch } }); }

// ------------------------------------------------------------------ reads

type Key = "items" | "hello" | "library";
const loaders: { [K in Key]: () => Promise<NonNullable<WorkState[K]["data"]>> } = {
  items: () => rpc("items.list", {}).then(r => r.items || []),
  hello: () => rpc("hello", { client: "herd-web" }),
  library: () => rpc("library.list", {}),
};
const running = new Set<Key>();
const again = new Set<Key>();
const asError = (e: unknown) => (e instanceof api.RpcError ? e : new api.RpcError({ code: "internal", message: String(e) }));

export function load(k: Key): Promise<void> {
  if (running.has(k)) { again.add(k); return Promise.resolve(); }
  running.add(k);
  set({ [k]: { ...state[k], loading: true } } as Partial<WorkState>);
  return loaders[k]().then(
    data => { set({ [k]: { data, loading: false } } as Partial<WorkState>); if (k === "library") pollThumbs(); },
    e => set({ [k]: { ...state[k], error: asError(e), loading: false } } as Partial<WorkState>),
  ).finally(() => { running.delete(k); if (again.delete(k)) void load(k); });
}

/** Reads what a screen needs once, and keeps it fresh from the event stream after. */
export function useLoad(...keys: Key[]) {
  useEffect(() => {
    boot();
    for (const k of keys) if (!state[k].data && !state[k].loading) void load(k);
  }, [keys.join()]);
}

async function itemEvents(id: string): Promise<WorkEvent[]> {
  const head = (S.getState().board.data && S.getState().board.data!.cursor) || "";
  const [epoch, hs] = head.split(":");
  const since = epoch ? `${epoch}:${Math.max(0, (Number(hs) || 0) - 200)}` : "0";
  try { return (await rpc("events.read", { since, limit: 250, item: id })).events || []; } catch (e) {
    // Older events were pruned: read from the oldest kept, as the board does.
    if (e instanceof api.RpcError && e.code === "gap") return (await rpc("events.read", { since: "0", limit: 250, item: id })).events || [];
    throw e;
  }
}

function putMap<T>(k: "detail" | "events" | "pages", id: string, v: S.Entry<T>) {
  const m = new Map(state[k] as Map<string, S.Entry<T>>);
  m.set(id, v);
  set({ [k]: m } as Partial<WorkState>);
}

/** items.get and the item's events, for the item panel. */
export function loadItem(id: string) {
  putMap("detail", id, { ...(state.detail.get(id) || {}), loading: true });
  putMap("events", id, { ...(state.events.get(id) || {}), loading: true });
  rpc("items.get", { item: id }).then(d => putMap("detail", id, { data: d, loading: false }), e => putMap("detail", id, { error: asError(e), loading: false }));
  itemEvents(id).then(d => putMap("events", id, { data: d, loading: false }), e => putMap("events", id, { error: asError(e), loading: false }));
}

/** library.get for the page viewer. */
export function loadPage(path: string) {
  putMap("pages", path, { ...(state.pages.get(path) || {}), loading: true });
  rpc("library.get", { path }).then(r => putMap("pages", path, { data: r.artifact, loading: false }), e => putMap("pages", path, { error: asError(e), loading: false }));
}

/** library.comment: leaves the owner's comment on an artifact, then reads its page again. True
 *  when herdd took it. */
export async function postComment(path: string, text: string): Promise<boolean> {
  try {
    await rpc("library.comment", { path, text });
  } catch (e) {
    S.toast("The comment was not saved: " + asError(e).message);
    return false;
  }
  loadPage(path);
  schedule(["library"]);
  return true;
}

// While a preview is being made the list is read again every few seconds.
let thumbTimer: ReturnType<typeof setTimeout> | undefined;
function pollThumbs() {
  const l = state.library.data;
  if (thumbTimer || !l || !l.artifacts.some(a => a.thumb_state === "making")) return;
  thumbTimer = setTimeout(() => { thumbTimer = undefined; if (S.getState().route === "library") void load("library"); }, 2500);
}

// What an event makes stale here (the board's rules); 250 ms debounce.
let debounce: ReturnType<typeof setTimeout> | undefined;
const stale = new Set<string>();
function schedule(keys: string[]) {
  for (const k of keys) stale.add(k);
  if (debounce) return;
  debounce = setTimeout(() => {
    debounce = undefined;
    const ks = [...stale];
    stale.clear();
    for (const k of ks) {
      if (k === "items" || k === "hello" || k === "library") { if (state[k].data || state[k].error) void load(k); }
      else if (k === "prs") void S.load("prs");
      else if (k.startsWith("item:")) loadItem(k.slice(5));
    }
  }, 250);
}

let booted = false;
function boot() {
  if (booted) return;
  booted = true;
  api.subscribe(n => {
    if (n.type === "gap") { schedule(["items", "hello", "library", ...[...state.detail.keys()].map(i => "item:" + i)]); return; }
    if (n.type !== "event") return;
    const e = n.event, k = e.kind;
    const keys: string[] = [];
    if (/^(item|plan)\./.test(k) || k === "fact.changed" || /^session\.(started|ended|finished)$/.test(k)) keys.push("items");
    // An item's lane and light follow the switches, forced Lit and the approved policy.toml.
    if (/^(grant|policy)\./.test(k)) keys.push("items", ...[...state.detail.keys()].map(i => "item:" + i));
    if (/^herdr\./.test(k)) keys.push("hello");
    if (e.subject && e.subject.item && state.detail.has(e.subject.item)) keys.push("item:" + e.subject.item);
    // A PR's waiting commands and its session come from commands and sessions too.
    if (/^(cmd|session)\./.test(k) && ["prs", "plans"].includes(S.getState().route)) keys.push("prs");
    if (keys.length) schedule(keys);
  });
  api.onAuth(a => { if (a === "in") schedule(["items", "hello", "library"]); });
}

// ------------------------------------------------------------------ the hash

/** The hash's parameters after the screen: `#plans&item=checkout%2F1c` gives { item: "checkout/1c" }. */
export function hashParams(hash: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const part of hash.replace(/^#/, "").split("&").slice(1)) {
    const i = part.indexOf("=");
    if (i < 1) continue;
    try { out[part.slice(0, i)] = decodeURIComponent(part.slice(i + 1)); } catch { /* a malformed part is left out */ }
  }
  return out;
}
const onHash = (fn: () => void) => { window.addEventListener("hashchange", fn); return () => window.removeEventListener("hashchange", fn); };
/** The hash's parameters; the component renders again when they change. */
export function useHashParams(): Record<string, string> {
  const h = useSyncExternalStore(onHash, () => location.hash);
  return hashParams(h);
}
/** `#screen&k=v`, with the values encoded; empty values are left out. */
export function href(screen: string, params: Record<string, string | null | undefined> = {}): string {
  return "#" + screen + Object.entries(params).filter(([, v]) => v).map(([k, v]) => `&${k}=${encodeURIComponent(v!)}`).join("");
}

/** `/` focuses the screen's search box, unless the owner is typing somewhere already. */
export function useSlashFocus(id: string) {
  useEffect(() => {
    const on = (e: KeyboardEvent) => {
      if (e.key !== "/" || e.metaKey || e.ctrlKey || e.altKey) return;
      const t = e.target as HTMLElement | null;
      if (t && (t.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName))) return;
      const el = document.getElementById(id);
      if (el) { e.preventDefault(); el.focus(); }
    };
    window.addEventListener("keydown", on);
    return () => window.removeEventListener("keydown", on);
  }, [id]);
}

/** Opens a session's panel on the Floor. */
export function onFloor(session: string) { S.select("s:" + session); S.go("floor"); }

// ------------------------------------------------------------------ words

export const HARNESS: Record<string, string> = { claude: "Claude", codex: "Codex", pi: "Pi", cursor: "Cursor" };
export const harnessName = (h: string | null | undefined) => (h ? HARNESS[h] || h : "agent");
export const DONE_WHEN: Record<string, string> = { pr_merged: "PR merges", commit_on_default: "commit lands on main", report_accepted: "you accept the report", manual: "you mark it done" };
export const plural = (n: number, one: string, many = one + "s") => `${n} ${n === 1 ? one : many}`;

const tms = (ts: string | null | undefined) => { const v = Date.parse(ts || ""); return Number.isNaN(v) ? 0 : v; };
const pad = (n: number) => String(n).padStart(2, "0");
const MON = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
export function clock(ts: string | null | undefined): string { const ms = tms(ts); if (!ms) return ""; const d = new Date(ms); return pad(d.getHours()) + ":" + pad(d.getMinutes()); }
export function day(ts: string | null | undefined, now = Date.now()): string {
  const ms = tms(ts);
  if (!ms) return "";
  const d = new Date(ms), n = new Date(now);
  const same = d.getFullYear() === n.getFullYear() && d.getMonth() === n.getMonth() && d.getDate() === n.getDate();
  return (same ? "today " : d.getDate() + " " + MON[d.getMonth()] + " ") + clock(ts);
}
/** "just now", "5 min ago", "3 h ago", "4 d ago", then the date. */
export function ago(ts: string | null | undefined, now = Date.now()): string {
  const ms = tms(ts);
  if (!ms) return "unknown";
  const m = Math.round((now - ms) / 60000);
  if (m < 1) return "just now";
  if (m < 60) return m + " min ago";
  if (m < 48 * 60) return Math.floor(m / 60) + " h ago";
  if (m < 14 * 24 * 60) return Math.floor(m / 1440) + " d ago";
  return day(ts, now).replace(/ \d\d:\d\d$/, "");
}
/** v1's short age: 40m, 5h, 3d. */
export function ageShort(ts: string | null | undefined, now = Date.now()): string {
  const ms = tms(ts);
  if (!ms) return "";
  const m = Math.max(0, Math.floor((now - ms) / 60000));
  return m < 60 ? m + "m" : m < 1440 ? Math.floor(m / 60) + "h" : Math.floor(m / 1440) + "d";
}

/** Drops control characters from what the owner copies into a terminal. */
export const pasteSafe = (t: string) => String(t ?? "").replace(/[\u0000-\u001f\u007f-\u009f]/g, "");
export function copy(text: string) {
  const t = pasteSafe(text);
  if (!navigator.clipboard) { S.toast("Copy is not available here. The command is: " + t); return; }
  navigator.clipboard.writeText(t).then(() => S.toast("Copied: " + t), () => S.toast("Copy failed. The command is: " + t));
}

// ------------------------------------------------------------------ addresses from data

/** A page on the content host (http://localhost:<port>/a/...), the only address outside the app
 * the board links or frames; null for anything else (dom.js pageUrl). */
export function pageUrl(v: unknown): string | undefined {
  const s = String(v ?? "");
  return /^http:\/\/localhost:[0-9]{1,5}\/a\/[A-Za-z0-9_.\/-]*$/.test(s) && !s.includes("/../") && !s.includes("/./") ? s : undefined;
}
/** A page preview on the board's own host (/api/thumb/<category>/<slug>?v=<n>). */
export function thumbUrl(v: unknown): string | undefined {
  const s = String(v ?? "");
  return /^\/api\/thumb\/[A-Za-z0-9_][A-Za-z0-9_.-]*\/[A-Za-z0-9_][A-Za-z0-9_.-]*\?v=[0-9]{1,20}$/.test(s) ? s : undefined;
}
/** A pull request on the forge (https://<host>/<owner>/<repo>/pull/<n>), built by herdd. */
export function prUrl(v: unknown): string | undefined {
  const s = String(v ?? "");
  return /^https:\/\/[A-Za-z0-9.-]{1,100}\/[A-Za-z0-9_.-]{1,100}\/[A-Za-z0-9_.-]{1,100}\/pull\/[0-9]{1,9}$/.test(s) && !/\/\.\.?\//.test(s) ? s : undefined;
}

// ------------------------------------------------------------------ Settings' hidden repositories

/** Items and PRs of repositories this machine hides (Settings) leave these screens. */
export const shownItems = (list: Item[], hidden: string[] | undefined) => (hidden && hidden.length ? list.filter(i => !(i.repo && hidden.includes(i.repo))) : list);
export const shownPrs = (list: PrFull[], hidden: string[] | undefined) => (hidden && hidden.length ? list.filter(p => !hidden.includes(p.repo)) : list);

// ------------------------------------------------------------------ Plans: lines and stations

/** A station's look: done (folded into the run), not started, running, waiting on checks or
 * review, ready, needs you, failing. */
export type StationSt = "merged" | "todo" | "work" | "review" | "ready" | "you" | "bad";
export const STATION_WORD: Record<StationSt, string> = { merged: "done", todo: "not started", work: "running", review: "waiting on checks or review", ready: "ready", you: "needs you", bad: "failing" };

/** Items in their plan's order: keys compared with numbers as numbers (2a before 10). */
export const byKey = (a: Item, b: Item) => a.key.localeCompare(b.key, undefined, { numeric: true, sensitivity: "base" });
export const isDone = (i: Item) => i.state === "done" || i.state === "closed";

/** The sessions board.get says wait on the owner (a suggestion about one does not: the Floor's rule). */
export function needsYou(board: Board | undefined): Set<string> {
  const out = new Set<string>();
  for (const r of (board && board.sections.needs_you) || []) if (r.session && r.why !== "suggestion") out.add(r.session.id);
  return out;
}

/** An item's PR among prs.list's open ones, by the item that tracks it. */
export function prOfItem(prs: PrsFull | undefined, id: string): PrFull | undefined {
  return prs ? prs.prs.find(p => p.item && p.item.id === id) : undefined;
}

/** How a station looks: from its state, unless its worker waits on the owner or its PR fails. */
export function stationOf(i: Item, needs: Set<string>, pr: PrFull | undefined, session: Session | undefined): StationSt {
  if (isDone(i)) return "merged";
  if (i.session && needs.has(i.session)) return "you";
  if (session && session.state === "lost") return "bad";
  if (pr && pr.checks && (pr.checks.state === "failure" || pr.checks.state === "error")) return "bad";
  if (i.state === "blocked") return "you";
  if (i.state === "running") return "work";
  if (i.state === "draft") return "review";
  if (i.state === "ready") return "ready";
  return "todo";
}

export interface Line {
  plan: BoardPlan;
  items: Item[];
  /** The done and closed items, folded into one segment. */
  run: Item[];
  /** Everything not done yet, station by station. */
  frontier: Item[];
}

/** One line per plan, in board.get's order: every plan with items or a planner, and plans
 * that only items name. An empty Ad hoc plan is left out. */
export function linesOf(board: Board | undefined, items: Item[]): Line[] {
  const plans: BoardPlan[] = [...((board && board.plans) || [])];
  for (const i of items) if (!plans.some(p => p.id === i.plan)) plans.push({ id: i.plan, title: i.plan, planner: null, counts: {}, startable: [] });
  return plans.map(plan => {
    const mine = items.filter(i => i.plan === plan.id).sort(byKey);
    return { plan, items: mine, run: mine.filter(isDone), frontier: mine.filter(i => !isDone(i)) };
  }).filter(l => l.items.length || l.plan.planner || l.plan.id !== "adhoc");
}

/** "CP" for "Checkout payments": the plan's short code. */
export function planCode(title: string): string {
  const w = title.split(/[^A-Za-z0-9]+/).filter(Boolean);
  if (!w.length) return "?";
  return (w.length === 1 ? w[0]!.slice(0, 3) : w.slice(0, 3).map(x => x[0]).join("")).toUpperCase();
}

/** "1a – 4 · 3 done", or "2 done, 1 closed". */
export function runText(run: Item[]): string {
  if (!run.length) return "";
  const done = run.filter(i => i.state === "done").length, closed = run.length - done;
  const span = run.length === 1 ? run[0]!.key : `${run[0]!.key} – ${run[run.length - 1]!.key}`;
  return `${span} · ${[done ? done + " done" : "", closed ? closed + " closed" : ""].filter(Boolean).join(", ")}`;
}

/** The order and colours of the state bars (the old Work screen's). */
export const STATE_ORDER: [string, string][] = [["todo", "--faint"], ["running", "--work"], ["draft", "--review"], ["blocked", "--you"], ["ready", "--ready"], ["done", "--merged"], ["closed", "--line2"]];
export const tally = (items: Item[]) => { const c: Record<string, number> = {}; for (const i of items) c[i.state] = (c[i.state] || 0) + 1; return c; };

/** The old Work screen's "by need" groups. */
export const NEED_GROUPS = ["Needs you", "Waiting on checks or review", "In progress", "Finished"];
export function needOf(i: Item, needs: Set<string>): string {
  if (i.session && needs.has(i.session)) return "Needs you";
  if (isDone(i)) return "Finished";
  if (i.state === "ready" || i.state === "draft") return "Waiting on checks or review";
  return "In progress";
}
export const itemMatches = (i: Item, q: string) => !q || (i.key + " " + i.title + " " + (i.repo || "") + " " + i.id + " " + (i.ticket || "") + " " + (i.branch || "")).toLowerCase().includes(q.trim().toLowerCase());

/** May the owner start a session for it from the board: not started yet, or startable. */
export const canStart = (i: Item) => i.state === "todo" || i.startable;

/** May the owner close it from the board: not done or closed already. */
export const canClose = (i: Item) => i.state !== "done" && i.state !== "closed";

/** The toast of item.close, read from its answer: closed now or already, and the items that
 * depend on it, which won't start while it is closed. */
export function closedWords(result: Record<string, unknown> | null | undefined): string {
  const deps = result && Array.isArray(result.dependants) ? result.dependants.filter((d): d is string => typeof d === "string") : [];
  const head = result && result.already ? "It was closed already." : "Closed. herd never starts it again.";
  if (!deps.length) return head;
  const names = deps.length > 1 ? deps.slice(0, -1).join(", ") + " and " + deps[deps.length - 1] : deps[0];
  return `${head} ${names} ${deps.length > 1 ? "depend" : "depends"} on it and won't start while it is closed.`;
}

// ------------------------------------------------------------------ PRs

export const NEEDS: [string, string][] = [["action", "Needs action"], ["ready", "Ready to merge"], ["review", "Waiting on review"], ["draft", "Drafts"]];
export const TASKS: [string, string][] = [["ci", "Fix CI"], ["conflict", "Rebase"], ["comments", "Comments"], ["review", "Review"]];
export const NUDGES: ["ci" | "conflict" | "comments", "nudge.ci" | "nudge.conflict" | "nudge.comments", string][] = [["ci", "nudge.ci", "Fix CI"], ["conflict", "nudge.conflict", "Rebase"], ["comments", "nudge.comments", "Address comments"]];

/** What a PR needs its worker to do, in order: ci, conflict, comments. */
export function prTasks(p: PrFull): string[] {
  const out: string[] = [];
  if (p.checks && p.checks.state === "failure") out.push("ci");
  if (p.mergeable === "conflict" || p.behind) out.push("conflict");
  if ((p.threads && (p.threads.counted || 0) > 0) || p.review === "changes_requested") out.push("comments");
  return out;
}
/** The task a new session starts with: the first thing the PR needs, else a review. */
export const startTask = (p: PrFull) => prTasks(p)[0] || "review";

/** PRs that match the search: repository, number, title, ticket, branch, plan item, session. */
export function prFilter(list: PrFull[], q: string): PrFull[] {
  const t = String(q || "").trim().toLowerCase();
  if (!t) return list;
  return list.filter(p => [p.repo, "#" + p.number, p.repo + "#" + p.number, p.title, p.ticket, p.branch, p.item && p.item.id, p.session && p.session.name]
    .filter(Boolean).join(" ").toLowerCase().includes(t));
}

/** [heading, rows] groups, newest update first inside each; `planTitle` names a plan id. */
export function prGroups(list: PrFull[], by: "need" | "repo" | "plan", planTitle: (id: string) => string): [string, PrFull[]][] {
  const rows = list.slice().sort((a, b) => String(b.updated_at || "").localeCompare(String(a.updated_at || "")));
  const groups = new Map<string, PrFull[]>();
  const put = (k: string, p: PrFull) => { if (!groups.has(k)) groups.set(k, []); groups.get(k)!.push(p); };
  if (by === "repo") {
    for (const p of rows) put(p.repo, p);
    return [...groups].sort((a, b) => b[1].length - a[1].length || a[0].localeCompare(b[0]));
  }
  if (by === "plan") {
    const NONE = "Not in a plan";
    for (const p of rows) put(p.item && p.item.plan !== "adhoc" ? planTitle(p.item.plan) : NONE, p);
    return [...groups].sort((a, b) => Number(a[0] === NONE) - Number(b[0] === NONE) || a[0].localeCompare(b[0]));
  }
  for (const [k] of NEEDS) groups.set(k, []);
  for (const p of rows) put(p.need || "review", p);
  return NEEDS.map(([k, label]): [string, PrFull[]] => [label, groups.get(k) || []]).filter(g => g[1].length);
}

/** The PR's stripe colour (a Floor state class) and its one reason in words. */
export function prReason(p: PrFull): { st: "bad" | "rest" | "work" | "quiet" | "close"; text: string; title?: string } {
  const t = p.threads || { unresolved: 0, counted: 0 };
  const failed = (p.checks && p.checks.failed) || [];
  const st = p.state === "merged" ? "close" : p.need === "action" ? "bad" : p.need === "ready" ? "rest" : p.need === "draft" ? "quiet" : "work";
  if (p.state === "merged") return { st, text: "Merged" };
  if (p.checks && (p.checks.state === "failure" || p.checks.state === "error")) return { st, text: "CI failing" + (failed.length ? ": " + failed.slice(0, 2).join(", ") + (failed.length > 2 ? " +" + (failed.length - 2) : "") : ""), title: failed.join(", ") || "a check failed" };
  if (p.mergeable === "conflict") return { st, text: "Conflict with base" };
  if (p.review === "changes_requested") return { st, text: "Changes requested" };
  if ((t.counted || 0) > 0) return { st, text: plural(t.counted || 0, "thread") + " to answer", title: "Open review threads that count (herd item threads)" };
  if (p.behind) return { st, text: "Behind base" };
  if (p.checks && p.checks.state === "pending") return { st, text: "CI running" };
  if (p.draft) return { st, text: "Draft" };
  if (t.unresolved > 0) return { st, text: t.unresolved + " unresolved" };
  if (p.review === "approved") return { st, text: "Ready" };
  return { st, text: "Waiting on review" };
}

// ------------------------------------------------------------------ the Library

/** Category colours: v1's six categories keep theirs, any other name gets one by its letters. */
const CATC: Record<string, string> = { designs: "--work", plans: "--plan-teal", reviews: "--you", incidents: "--bad", boards: "--ready", misc: "--merged" };
const CATX = ["--plan-pink", "--plan-orange", "--plan-olive", "--review", "--plan-teal"];
export const CAT_ORDER = Object.keys(CATC);
export function catColor(c: string): string {
  if (CATC[c]) return `var(${CATC[c]})`;
  let n = 0;
  for (const ch of String(c)) n = (n * 31 + ch.charCodeAt(0)) >>> 0;
  return `var(${CATX[n % CATX.length]})`;
}

export const LIB_SORTS: [string, string][] = [["updated", "Newest"], ["oldest", "Oldest"], ["created", "Recently created"], ["title", "Title"], ["category", "Category"], ["open", "Open sessions first"]];
const newest = (a: ArtifactFull, b: ArtifactFull) => tms(b.updated || b.created) - tms(a.updated || a.created);

/** The artifacts that match the search, the category and the Open sessions chip, in the
 * chosen order; `live` says which open session made one (null when none is open). */
export function libFilter(list: ArtifactFull[], q: string, cat: string, o: { open?: boolean; sort?: string; live?: (a: ArtifactFull) => { id: string; name?: string | null } | null } = {}): ArtifactFull[] {
  const t = String(q || "").trim().toLowerCase();
  const live = o.live || ((a: ArtifactFull) => a.live_session || null);
  const hay = (a: ArtifactFull) => {
    const s = a.session || { id: null, harness: null }, l = live(a) || { id: "", name: "" };
    return [a.title, a.path, a.description, a.category, s.id, s.harness, l.name, l.id].map(x => String(x || "")).join(" ").toLowerCase();
  };
  const out = list.filter(a => (!cat || a.category === cat) && (!o.open || live(a)) && (!t || hay(a).includes(t)));
  const cmp: Record<string, (a: ArtifactFull, b: ArtifactFull) => number> = {
    updated: newest,
    oldest: (a, b) => -newest(a, b),
    created: (a, b) => tms(b.created || b.updated) - tms(a.created || a.updated),
    title: (a, b) => String(a.title || a.path).localeCompare(String(b.title || b.path), undefined, { sensitivity: "base" }),
    category: (a, b) => String(a.category).localeCompare(String(b.category)) || newest(a, b),
    open: (a, b) => (live(b) ? 1 : 0) - (live(a) ? 1 : 0) || newest(a, b),
  };
  return out.slice().sort(cmp[o.sort || "updated"] || newest);
}
export const updatedToday = (list: ArtifactFull[], now = Date.now()) => list.filter(a => now - tms(a.updated || a.created) < 86400000).length;

/** "v3 by Claude 0b5c1a2f": the version and who made it. Empty before versions were counted. */
export function versionWords(a: ArtifactFull): string {
  if (!a.version) return "";
  const w = a.author;
  if (!w) return "v" + a.version;
  const who = w.harness ? harnessName(w.harness) + (w.session ? " " + w.session.slice(0, 8) : "") : w.herd ? "herd " + w.herd : "";
  return "v" + a.version + (who ? " by " + who : "");
}

/** Where a comment is: waiting for the quiet period, sent, or not sent. */
export function commentState(c: ArtifactComment): string {
  return c.state === "waiting" ? "waiting to send" : c.state === "sent" ? "sent to the session" : c.state === "not_sent" ? "not sent" : c.state;
}

// ------------------------------------------------------------------ events as sentences

/** One event of an item as a plain sentence; agent text inside it stays text. */
export function sentence(e: WorkEvent, name: (sid: string | undefined) => string): string {
  const p = (e.payload || {}) as Record<string, unknown>;
  const sub = e.subject || {};
  const str = (v: unknown) => (v == null ? "" : String(v));
  const sn = name(sub.session);
  const tgt = sub.session ? " for " + sn : sub.item ? " for " + sub.item : "";
  const set = changedWords(p.set);
  switch (e.kind) {
    case "item.created": return `Item ${str(sub.item)} was created.`;
    case "item.changed": return `Item ${str(sub.item)} changed${set}.`;
    case "item.state": return `Item ${str(sub.item)} moved from ${str(p.from)} to ${str(p.to)}${p.why ? ": " + str(p.why) : ""}.`;
    case "item.milestone": return `${sn} posted milestone ${str(p.milestone)}${p.text ? ": " + str(p.text) : ""}.`;
    case "item.report": return `${sn} filed a report.`;
    case "item.verdict": return `Verdict ${str(p.verdict)}${p.sha ? " at " + str(p.sha) : ""}${p.counted === false ? " (not counted)" : ""}.`;
    case "message.posted": return `Message to ${sn}${p.text ? ": " + str(p.text) : "."}`;
    case "session.started": return `${sn} started as ${str(p.role) || "an agent"}${p.harness ? " (" + harnessName(str(p.harness)) + ")" : ""}.`;
    case "session.bound": return `herd bound ${sn}${p.pane ? " to pane " + str(p.pane) : ""}.`;
    case "session.changed": return `${sn} changed${set}.`;
    case "session.finished": return `${sn} finished.`;
    case "session.taken_over": return takenOver(sn, p);
    case "session.handed_back": return handedBack(sn, p);
    case "session.ended": return `${sn} ended${p.why ? " (" + str(p.why) + ")" : ""}.`;
    case "session.status": return p.status === "blocked" ? `${sn} is blocked on a ${str(p.blocked_kind)} prompt${p.text ? ": " + str(p.text) : ""}.` : `${sn} is ${p.status === "idle" || p.status === "done" ? "resting" : str(p.status)}.`;
    case "cmd.decided": return `${str(p.kind) || "A command"}${tgt} was filed as ${str(p.status)}${p.level ? " at level " + str(p.level) : ""}.`;
    case "cmd.approved": return `${str(p.kind) || "A command"}${tgt} was approved.`;
    case "cmd.started": return `${str(p.kind) || "A command"}${tgt} started.`;
    case "cmd.finished": return `${str(p.kind) || "A command"}${tgt} ended ${str(p.status)}${p.reason && !/^level \w+:/.test(str(p.reason)) ? ": " + str(p.reason) : ""}.`;
    case "fact.changed": return `The ${str(p.source) || "forge"} reports ${str(p.subject).replace(/^pr:/, "")} changed${Array.isArray(p.changed) ? ": " + p.changed.join(", ") : ""}.`;
    case "notice.raised": return "Notice: " + str(p.text);
    case "policy.tightened": case "policy.loosened":
      // An item's own policy events: a hold forced it Lit, or holds were lifted.
      if (p.what === "guard") return guardSentence(sn, p);
      if (p.what !== "lit") return `${e.kind}${tgt}.`;
      return litSentence(e.kind, p);
    default: return e.kind.startsWith("signal.") ? `Signal ${e.kind.slice(7).replace(/[._]/g, " ")}${tgt}.` : `${e.kind}${tgt}.`;
  }
}
