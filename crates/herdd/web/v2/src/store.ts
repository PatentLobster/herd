// The store above the screens: herdd's answers, what the owner set on the Floor (kept by
// herdd per machine), the selection, reply drafts, busy actions and the toast. Screens read it
// with useStore and change it only through the functions here, so leaving a screen keeps the
// drafts and the selection.

import { useSyncExternalStore } from "react";
import * as api from "./api";
import type { Node } from "./layout";
import type { Board, Command, FloorPrefs, FloorView, Group, Kind, KindParams, Layout, LibraryList, PrsList, Session, Settings, Sort, FloorLayoutKind } from "./types";

export type DataKey = "layout" | "sessions" | "board" | "prs" | "settings";

export interface Entry<T> { data?: T; error?: api.RpcError; loading: boolean }

export interface Peek { pane: string; text: string | null; session: string | null; error?: string }

export interface State {
  auth: api.Auth;
  live: boolean;
  route: string;
  layout: Entry<Layout>;
  sessions: Entry<Session[]>;
  board: Entry<Board>;
  prs: Entry<PrsList>;
  settings: Entry<Settings>;
  peek: Peek | null;
  /** The panel shows the selected pane live: a screen of it, read again every few seconds. */
  watch: boolean;
  library: Map<string, Entry<LibraryList>>;
  floor: FloorPrefs;
  /** The filter box and the chip of the view shown now (not kept by herdd). */
  q: string;
  chip: string;
  sel: string | null;
  folded: Set<string>;
  drafts: Map<string, string>;
  busy: Set<string>;
  toast: { text: string; n: number } | null;
  /** Trees the Map shows for tabs while a move, swap or resize is on its way to herdr. */
  pending: Map<string, Node | null>;
  /** The panel's open menu and the close waiting for its confirm. */
  menu: string | null;
  armed: string | null;
}

export const DEFAULT_PREFS: FloorPrefs = { group: "tab", sort: "need", layout: "tiles", order: [], pins: [], views: [] };

let state: State = {
  auth: "unknown", live: false, route: routeOf(),
  layout: { loading: false }, sessions: { loading: false }, board: { loading: false }, prs: { loading: false }, settings: { loading: false },
  peek: null, watch: false, library: new Map(), floor: DEFAULT_PREFS, q: "", chip: "all", sel: null, folded: new Set(),
  drafts: new Map(), busy: new Set(), toast: null, pending: new Map(), menu: null, armed: null,
};
const fns = new Set<() => void>();
function set(patch: Partial<State>) { state = { ...state, ...patch }; for (const fn of fns) fn(); }
const subscribeStore = (fn: () => void) => { fns.add(fn); return () => { fns.delete(fn); }; };
export const getState = () => state;

/** A slice of the store; the component renders again when it changes. */
export function useStore<T>(sel: (s: State) => T): T {
  return useSyncExternalStore(subscribeStore, () => sel(state));
}

// ------------------------------------------------------------------ route

function routeOf(): string {
  if (typeof location === "undefined") return "floor";
  const h = decodeURIComponent(location.hash.slice(1)).split("&")[0] || "";
  return h || "floor";
}
export function go(screen: string) { if (location.hash !== "#" + screen) location.hash = screen; else set({ route: screen }); }

// ------------------------------------------------------------------ data

const loaders: { [K in DataKey]: () => Promise<NonNullable<State[K]["data"]>> } = {
  layout: () => api.call("layout.get", {}),
  sessions: () => api.call("sessions.list", {}).then(r => r.sessions || []),
  board: () => api.call("board.get", {}),
  prs: () => api.call("prs.list", {}),
  settings: () => api.call("settings.get", {}),
};
const running = new Map<DataKey, boolean>();
const again = new Set<DataKey>();

/** Reads `key` again; a read already running is followed by one more. */
export function load(key: DataKey): Promise<void> {
  if (running.get(key)) { again.add(key); return Promise.resolve(); }
  running.set(key, true);
  set({ [key]: { ...state[key], loading: true } } as Partial<State>);
  return loaders[key]().then(
    data => {
      set({ [key]: { data, loading: false } } as Partial<State>);
      after(key);
    },
    (e: unknown) => {
      const error = e instanceof api.RpcError ? e : new api.RpcError({ code: "internal", message: String(e) });
      set({ [key]: { ...state[key], error, loading: false } } as Partial<State>);
    },
  ).finally(() => {
    running.set(key, false);
    if (again.delete(key)) void load(key);
  });
}

function after(key: DataKey) {
  if (key === "settings") {
    const f = state.settings.data && state.settings.data.floor;
    if (f && !prefsTouched) set({ floor: { ...DEFAULT_PREFS, ...f } });
  }
  if (key === "layout" && state.sel) void loadPeek();
}

let debounce: ReturnType<typeof setTimeout> | undefined;
const stale = new Set<DataKey | "peek">();
function schedule(keys: (DataKey | "peek")[]) {
  for (const k of keys) stale.add(k);
  if (debounce) return;
  debounce = setTimeout(() => {
    debounce = undefined;
    const ks = [...stale];
    stale.clear();
    for (const k of ks) { if (k === "peek") refreshSelected(); else void load(k); }
  }, 250);
}

/** What an event makes stale (the current board's rules). */
export function staleFor(kind: string): (DataKey | "peek")[] {
  const k = new Set<DataKey | "peek">(["board"]);
  if (/^(session|cmd|herdr)\./.test(kind)) for (const x of ["sessions", "layout", "peek"] as const) k.add(x);
  if (kind === "fact.changed" || /^(forge|item|signal)\./.test(kind)) { k.add("prs"); k.add("sessions"); }
  // Settings › Repositories lists the repositories items name and those of the open PRs.
  if (kind === "fact.changed" || /^(forge|item|plan)\./.test(kind)) k.add("settings");
  if (kind === "message.posted") k.add("sessions");
  return [...k];
}

const ALL: DataKey[] = ["layout", "sessions", "board", "prs", "settings"];

/** At most this often the board tells herdd you use it (presence.here). */
const HERE_MS = 30000;
let hereAt = 0;
/** You use the board: herd knows you are back, for the card that sums up a supervisor's shift. */
function here() {
  if (document.visibilityState !== "visible" || api.authState() !== "in" || Date.now() - hereAt < HERE_MS) return;
  hereAt = Date.now();
  api.call("presence.here", {}).catch(() => { hereAt = 0; });
}

/** Signs in from this tab or another, reads everything and opens the stream. */
export async function start() {
  api.onAuth(a => { set({ auth: a }); if (a === "in") { here(); void readAll(); } });
  for (const ev of ["pointerdown", "keydown", "wheel"]) window.addEventListener(ev, here, { passive: true });
  document.addEventListener("visibilitychange", here);
  window.addEventListener("hashchange", () => set({ route: routeOf(), menu: null }));
  // After the stream drops (herdd restarted, the network went away), what the screens hold
  // may be stale or an error of a read cut short: read everything again once it is back.
  let dropped = false;
  api.subscribe(n => {
    if (n.type === "open") {
      set({ live: true });
      if (dropped) { dropped = false; for (const k of ALL) void load(k); refreshSelected(); }
    }
    else if (n.type === "closed") { dropped = true; set({ live: false }); }
    else if (n.type === "gap") { for (const k of ALL) void load(k); }
    else {
      const e = n.event;
      if (e.kind === "cmd.finished") {
        const w = finishWaits.get(String(e.payload.command));
        if (w) { finishWaits.delete(String(e.payload.command)); w({ status: String(e.payload.status), reason: e.payload.reason == null ? null : String(e.payload.reason) }); }
      }
      schedule(staleFor(e.kind));
    }
  });
  const a = await api.boot();
  // A sign-in from /auth#code=… replaced the address with /#home, which fires no hashchange.
  set({ auth: a, route: routeOf() });
  if (a === "in") { here(); await readAll(); }
}
async function readAll() {
  await Promise.all(ALL.map(load));
  api.startStream((state.board.data && state.board.data.cursor) || null);
}
export const retrySignIn = () => api.retrySignIn();

// ------------------------------------------------------------------ selection, last words, artifacts

export async function loadPeek() {
  const t = state.sel;
  const pane = t && t.startsWith("p:") ? t.slice(2) : paneOfSel();
  if (!pane) { set({ peek: null }); return; }
  try {
    const r = await api.call("pane.peek", { panes: [pane], lines: 8 });
    const p = r.panes.find(x => x.pane === pane);
    set({ peek: { pane, text: p ? p.text : null, session: p ? p.session : null } });
  } catch (e) {
    set({ peek: { pane, text: null, session: null, error: e instanceof Error ? e.message : String(e) } });
  }
}
function paneOfSel(): string | null {
  const t = state.sel;
  if (!t || !t.startsWith("s:")) return null;
  const s = (state.sessions.data || []).find(x => x.id === t.slice(2));
  return (s && s.pane) || null;
}

/** Opens or closes the live view of the selected session (live.tsx holds its stream). */
export function setWatch(on: boolean) {
  if (on !== state.watch) set({ watch: on });
}

/** Selects a tile, a row or a pane. Selecting the one already selected reads it again. */
export function select(key: string | null) {
  if (key !== state.sel) { set({ sel: key, peek: null, menu: null, armed: null }); setWatch(false); }
  refreshSelected();
}

/** Reads the selection's last words and, for a session, its artifacts. herdd sends no event
 * when a session publishes a page, so the artifacts are read whenever the last words are. */
function refreshSelected() {
  const key = state.sel;
  if (!key) return;
  void loadPeek();
  if (key.startsWith("s:")) void loadLibrary(key.slice(2));
}

export async function loadLibrary(session: string) {
  const m = new Map(state.library);
  m.set(session, { ...(m.get(session) || {}), loading: true });
  set({ library: m });
  try {
    const data = await api.call("library.list", { session });
    const n = new Map(state.library); n.set(session, { data, loading: false }); set({ library: n });
  } catch (e) {
    const n = new Map(state.library); n.set(session, { error: e instanceof api.RpcError ? e : undefined, loading: false }); set({ library: n });
  }
}

// ------------------------------------------------------------------ the Floor's settings

let prefsTouched = false;
let saveTimer: ReturnType<typeof setTimeout> | undefined;

/** Changes the Floor's preferences and saves them to herdd (this machine's settings). */
export function setPrefs(patch: Partial<FloorPrefs>) {
  prefsTouched = true;
  set({ floor: { ...state.floor, ...patch } });
  clearTimeout(saveTimer);
  saveTimer = setTimeout(savePrefs, 400);
}
async function savePrefs() {
  try {
    const r = await api.call("settings.set", { floor: state.floor });
    set({ settings: { data: r, loading: false } });
  } catch (e) {
    toast("The Floor's settings were not saved: " + (e instanceof Error ? e.message : String(e)));
  }
}

export const setQuery = (q: string) => set({ q });
export function setChip(chip: string, view?: Partial<FloorView>) {
  const patch: Partial<FloorPrefs> = {};
  if (view && view.group) patch.group = view.group;
  if (view && view.sort) patch.sort = view.sort;
  if (view && view.layout) patch.layout = view.layout;
  if (view && view.q != null) set({ q: view.q });
  set({ chip });
  if (Object.keys(patch).length) setPrefs(patch);
}
export function setGroup(group: Group) {
  if (group !== "tab" && state.floor.layout === "map") {
    setPrefs({ group, layout: "tiles" });
    toast("Map follows herdr, so it needs Workspace › tab. Switched to Tiles.");
    return;
  }
  setPrefs({ group });
}
export const setSort = (sort: Sort) => setPrefs({ sort });
export function setLayout(layout: FloorLayoutKind) { setPrefs(layout === "map" ? { layout, group: "tab" } : { layout }); }
export function togglePin(key: string) {
  const pins = state.floor.pins.includes(key) ? state.floor.pins.filter(k => k !== key) : [...state.floor.pins, key];
  setPrefs({ pins });
}
/** Puts `key` before `before` in my order (starting from `shown`, the order on screen). */
export function reorder(key: string, before: string, shown: string[]) {
  const base = [...state.floor.order.filter(k => !shown.includes(k)), ...shown].filter(k => k !== key);
  const i = base.indexOf(before);
  base.splice(i < 0 ? base.length : i, 0, key);
  setPrefs({ order: base.slice(-500), sort: "mine" });
}
export function saveView(name: string) {
  const v: FloorView = { name: name.trim().slice(0, 60), q: state.q, chip: state.chip === "all" ? null : state.chip, group: state.floor.group || "tab", sort: state.floor.sort || "need", layout: state.floor.layout || "tiles" };
  const views = [...state.floor.views.filter(x => x.name !== v.name), v].slice(-30);
  setPrefs({ views });
  set({ chip: "view:" + v.name });
}
export function dropView(name: string) {
  setPrefs({ views: state.floor.views.filter(v => v.name !== name) });
  if (state.chip === "view:" + name) set({ chip: "all" });
}
export function toggleFold(key: string) {
  const f = new Set(state.folded);
  if (f.has(key)) f.delete(key); else f.add(key);
  set({ folded: f });
}
export const setDraft = (key: string, text: string) => { const d = new Map(state.drafts); if (text) d.set(key, text); else d.delete(key); set({ drafts: d }); };
export const setMenu = (menu: string | null) => set({ menu });
export const setArmed = (armed: string | null) => set({ armed });

// ------------------------------------------------------------------ toast

let toastN = 0;
let toastTimer: ReturnType<typeof setTimeout> | undefined;
export function toast(text: string) {
  set({ toast: { text, n: ++toastN } });
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => set({ toast: null }), 4000);
}

// ------------------------------------------------------------------ actions

type Verbs = { done?: string | ((c: Command) => string); running?: string; quiet?: boolean };

function outcome(c: Command, verbs: Verbs): string {
  if (c.status === "suggested") return /paused/.test(c.reason || "") ? "Filed. herd is paused, so it waits." : "Filed. It waits for approval.";
  if (c.status === "failed" || c.status === "refused" || c.status === "unknown") return `${c.kind} ${c.status}${c.reason ? ": " + c.reason : "."}`;
  if (c.status === "done") return (typeof verbs.done === "function" ? verbs.done(c) : verbs.done) || `${c.kind} is done.`;
  return verbs.running || `${c.kind} is ${c.status}.`;
}
const errText = (e: unknown) => (e instanceof api.RpcError ? (e.code === "unauthorized" ? "No web session: run herd web open in a terminal." : e.message + (e.next ? " Next: " + e.next : "")) : String(e));

/** One command from the Floor: busy while it runs, a toast with the outcome (unless `quiet`),
 * a refetch after. `done` is the toast of a command that is done: fixed words, or words made
 * from its answer. */
export async function act<K extends Kind>(key: string, kind: K, params: KindParams[K], verbs: Verbs = {}): Promise<Command | null> {
  if (state.busy.has(key)) return null;
  set({ busy: new Set(state.busy).add(key) });
  try {
    const c = await api.submit(key, kind, params);
    if (!verbs.quiet) toast(outcome(c, verbs));
    return c;
  } catch (e) {
    toast(errText(e));
    return null;
  } finally {
    const b = new Set(state.busy); b.delete(key); set({ busy: b });
    schedule(["board", "sessions", "layout", "peek"]);
  }
}

const ENDED = ["done", "failed", "refused", "unknown", "dismissed", "expired"];

/** Why herd or herdr did not move, swap or resize a pane (herd-exec's reasons). */
const LAYOUT_WHY: Record<string, string> = {
  no_pane: "herdr does not have that pane now",
  no_tab: "herdr does not have that tab now",
  other_workspace: "herd moves a pane only within its workspace (herdr would give it a new id)",
  target_not_in_tab: "the pane to go beside is not in that tab any more",
  same_tab: "the pane is in that tab already",
  zoomed_tab: "herdr does not move a pane into a zoomed tab",
  cross_tab: "herdr swaps panes of one tab only",
  same_pane: "a pane does not swap with itself",
  herdr_unavailable: "herdr is not connected",
  herdr_readonly: "another herd instance acts on this herdr",
  not_allowed: "only the owner in the web app arranges panes",
};

// Commands the Floor waits on: their `cmd.finished` event resolves them.
const finishWaits = new Map<string, (r: { status: string; reason: string | null }) => void>();
function finished(id: string, ms: number): Promise<{ status: string; reason: string | null } | null> {
  return new Promise(res => {
    const t = setTimeout(() => { finishWaits.delete(id); res(null); }, ms);
    finishWaits.set(id, r => { clearTimeout(t); res(r); });
  });
}

/** A move, swap or resize: the Map shows `trees` (by tab id) until herdr's layout comes back
 * changed, or puts the tabs back and says why when herdr or herd refused it. */
export async function layoutAct<K extends "pane.move" | "pane.swap" | "pane.resize">(key: string, kind: K, params: KindParams[K], trees: Map<string, Node | null>, done: string) {
  const p = new Map(state.pending);
  for (const [k, v] of trees) p.set(k, v);
  set({ pending: p });
  const clear = () => { const q = new Map(state.pending); for (const k of trees.keys()) q.delete(k); set({ pending: q }); };
  const c = await act(key, kind, params, { quiet: true });
  if (!c) { clear(); return; }
  let end: { status: string; reason: string | null } | null = { status: c.status, reason: c.reason };
  if (!ENDED.includes(c.status)) end = await finished(c.id, 20000);
  if (!end || end.status !== "done") {
    clear();
    const why = end && end.reason ? LAYOUT_WHY[end.reason] || end.reason : null;
    toast(end ? `${kind} ${end.status}${why ? ": " + why : "."}` : `${kind} has not finished yet: the Map shows herdr's layout.`);
    void load("layout");
    return;
  }
  toast(done);
  // herdd may serve the snapshot from before the change once: read it twice.
  await load("layout");
  setTimeout(() => { void load("layout").then(clear); }, 600);
}
