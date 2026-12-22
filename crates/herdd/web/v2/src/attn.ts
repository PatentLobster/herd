// The state of Home, Activity, the profile changes review and command detail, beside the
// shared store (store.ts): the commands waiting or running (cmd.list), command details and
// their traces (cmd.get, policy.show {kind}), ack diffs (ack.diff), the event window Activity
// reads (events.read by cursor), and what the owner has under way (busy actions, confirms,
// edits of profile files, the Inbox's filter). Reply drafts are the shared store's, so a draft
// typed on Home shows in the Floor's panel and back. herdd's answers are refetched on the
// events that touch them, as the shared store does.

import { useEffect, useSyncExternalStore } from "react";
import * as api from "./api";
import * as S from "./store";
import type { Entry } from "./store";
import type { AckEditError, CmdFull, CmdListAnswer, EventsReadAnswer, HerdEventFull, ItemRepo, Kind } from "./types";
import type { InboxKind, WhoKey } from "./attention";
import { wentThrough } from "./attention";

/** One file of an ack the owner edits: loading, refused, or its live text and the owner's. */
export type Edit = { loading: true } | { fileError: string } | { base: string; original: string; text: string };
export interface EditOut { file: string; base_hash: string; content: string }

export type ActTab = "stories" | "events" | "commands" | "costs";

export interface AState {
  /** herdd's answers by key: `pending`, `all`, `items`, `cmd:<id>`, `scmds:<session>`, `trace:<kind>`, `diff:<id>`. */
  data: Map<string, Entry<unknown>>;
  ev: { list: HerdEventFull[]; startSeq: number | null; loaded: boolean; loading: boolean; error: string | null; pruned: boolean };
  busy: Set<string>;
  /** Rows the owner acted on: they leave the Inbox at once, before board.get says so. */
  resolved: Set<string>;
  /** The second step on screen: `loosen:<id>`, `ack:<id>` (Approve all), `edit:<id>` (with my changes), `close:<sid>`. */
  confirm: string | null;
  /** herdd refused an Approve because the level dropped: the level it named, by command. */
  levelNow: Map<string, string>;
  /** Why the owner's own request (Do it now) did not go through, by command. */
  ownFail: Map<string, string>;
  // the profile changes review
  seen: Map<string, Set<string>>;
  file: Map<string, string>;
  edits: Map<string, Map<string, Edit>>;
  errs: Map<string, AckEditError[]>;
  snap: { id: string; edits: EditOut[] } | null;
  note: string | null;
  // Home
  kind: InboxKind | null;
  focus: string | null;
  /** Inbox rows whose reply box the owner opened. */
  open: Set<string>;
  /** The last lines of the panes of replied sessions (pane.peek), by pane. */
  said: Map<string, string | null>;
  // Activity
  tab: ActTab;
  plan: string;
  who: WhoKey;
  session: string;
  ekind: string;
  cstat: string | null;
}

let state: AState = {
  data: new Map(), ev: { list: [], startSeq: null, loaded: false, loading: false, error: null, pruned: false },
  busy: new Set(), resolved: new Set(), confirm: null, levelNow: new Map(), ownFail: new Map(),
  seen: new Map(), file: new Map(), edits: new Map(), errs: new Map(), snap: null, note: null,
  kind: null, focus: null, open: new Set(), said: new Map(),
  tab: "stories", plan: "", who: "all", session: "", ekind: "", cstat: null,
};
const fns = new Set<() => void>();
export function set(patch: Partial<AState>) { state = { ...state, ...patch }; for (const fn of fns) fn(); }
const sub = (fn: () => void) => { fns.add(fn); return () => { fns.delete(fn); }; };
export const getA = () => state;
export function useA<T>(sel: (s: AState) => T): T { return useSyncExternalStore(sub, () => sel(state)); }

/** One protocol call this module makes, typed by the caller (the shared client's method table
 * is left as it is). */
export const call = <T>(method: string, params: object): Promise<T> => api.call(method as api.Method, params as never) as unknown as Promise<T>;

// ------------------------------------------------------------------ data

function fetchOf(key: string): Promise<unknown> {
  if (key === "pending") return call<CmdListAnswer>("cmd.list", { statuses: ["suggested", "approved", "running"], limit: 200 }).then(r => r.commands || []);
  if (key === "all") return call<CmdListAnswer>("cmd.list", { limit: 200 });
  if (key === "items") return call<{ items: ItemRepo[] }>("items.list", {}).then(r => (r.items || []).map(i => ({ id: i.id, repo: i.repo })));
  if (key.startsWith("cmd:")) return call<{ command: CmdFull }>("cmd.get", { id: key.slice(4) }).then(r => r.command);
  if (key.startsWith("scmds:")) return call<CmdListAnswer>("cmd.list", { session: key.slice(6), limit: 12 });
  if (key.startsWith("trace:")) return call("policy.show", { kind: key.slice(6) });
  if (key.startsWith("diff:")) return call("ack.diff", { id: key.slice(5) });
  return Promise.reject(new Error("unknown key " + key));
}
const running = new Set<string>();
const again = new Set<string>();
function put(key: string, e: Entry<unknown>) { const d = new Map(state.data); d.set(key, e); set({ data: d }); }

/** Reads `key` again; a read already running is followed by one more. */
export function load(key: string): Promise<void> {
  if (running.has(key)) { again.add(key); return Promise.resolve(); }
  running.add(key);
  put(key, { ...(state.data.get(key) || {}), loading: true });
  return fetchOf(key).then(
    data => put(key, { data, loading: false }),
    (e: unknown) => put(key, { ...(state.data.get(key) || {}), error: e instanceof api.RpcError ? e : new api.RpcError({ code: "internal", message: String(e) }), loading: false }),
  ).finally(() => { running.delete(key); if (again.delete(key)) void load(key); });
}

/** `key`'s answer, read once when a screen first needs it and again when an event touches it. */
export function useData<T>(key: string | null): Entry<T> {
  const e = useA(s => (key ? s.data.get(key) : undefined));
  const auth = S.useStore(s => s.auth);
  useEffect(() => { if (key && auth === "in" && !getA().data.has(key)) void load(key); }, [key, auth]);
  return (e as Entry<T> | undefined) || { loading: !!key };
}

let debounce: ReturnType<typeof setTimeout> | undefined;
const stale = new Set<string>();
function schedule(keys: string[]) {
  for (const k of keys) stale.add(k);
  if (debounce) return;
  debounce = setTimeout(() => {
    debounce = undefined;
    const ks = [...stale];
    stale.clear();
    for (const k of ks) void load(k);
  }, 250);
}
/** The loaded keys an event makes stale. */
export function staleKeys(kind: string, loaded: string[]): string[] {
  const hit = (pre: string) => loaded.filter(k => k === pre || k.startsWith(pre));
  const out = new Set<string>();
  if (kind.startsWith("cmd.") || kind === "config.loaded") for (const k of [...hit("pending"), ...hit("all"), ...hit("cmd:"), ...hit("scmds:"), ...hit("diff:")]) out.add(k);
  if (kind === "config.loaded" || kind.startsWith("policy.") || kind.startsWith("grant.")) for (const k of hit("trace:")) out.add(k);
  if (kind.startsWith("item.") || kind.startsWith("plan.")) for (const k of hit("items")) out.add(k);
  return [...out];
}

api.subscribe(n => {
  if (n.type === "gap") {
    schedule([...state.data.keys()]);
    if (state.ev.loaded) { set({ ev: { ...state.ev, loaded: false, list: [], startSeq: null } }); void loadEvents(false); }
    return;
  }
  if (n.type !== "event") return;
  const e = n.event as HerdEventFull;
  const keys = staleKeys(e.kind, [...state.data.keys()]);
  if (keys.length) schedule(keys);
  if (state.ev.loaded && !state.ev.list.some(x => x.id === e.id)) set({ ev: { ...state.ev, list: [...state.ev.list, e] } });
  if (e.kind === "session.status" && state.said.size) void peekReplied([...state.said.keys()]);
});

// ------------------------------------------------------------------ Activity's event window

/** Reads the 200 events before the head, or 200 more before the oldest
 * shown. A pruned gap reads from the oldest event kept ("0") and says so. */
export async function loadEvents(older: boolean) {
  const ev = state.ev;
  if (ev.loading) return;
  const head = (S.getState().board.data && S.getState().board.data!.cursor) || "";
  const [epoch, hs] = head.split(":");
  const headSeq = Number(hs) || 0;
  const startSeq = Math.max(0, (older && ev.startSeq != null ? ev.startSeq : headSeq) - 200);
  set({ ev: { ...ev, loading: true } });
  const since = epoch ? epoch + ":" + startSeq : "0";
  let r: EventsReadAnswer, from = startSeq, pruned = false;
  try {
    try { r = await call<EventsReadAnswer>("events.read", { since, limit: 250 }); }
    catch (e) {
      if (!(e instanceof api.RpcError) || e.code !== "gap") throw e;
      r = await call<EventsReadAnswer>("events.read", { since: "0", limit: 250 });
      from = 0; pruned = true;
    }
  } catch (e) {
    set({ ev: { ...state.ev, loading: false, error: e instanceof Error ? e.message : String(e) } });
    return;
  }
  const cur = state.ev;
  const got = r.events || [];
  const have = new Set(cur.list.map(x => x.id));
  const seqOf = (x: HerdEventFull) => Number(x.cursor.split(":")[1]) || 0;
  const last = got.length ? seqOf(got[got.length - 1]!) : -1;
  // Older: the new page goes before what is shown. Else the window, then any event the stream
  // brought while it was read.
  const list = older ? [...got.filter(x => !have.has(x.id)), ...cur.list] : [...got, ...cur.list.filter(x => seqOf(x) > last)];
  set({ ev: { list, startSeq: from, loaded: true, loading: false, error: null, pruned: pruned || cur.pruned } });
}

// ------------------------------------------------------------------ the replied sessions' last words

/** The last lines of the panes of replied sessions herd started (pane.peek, up to 24). */
export async function peekReplied(panes: string[]) {
  const want = [...new Set(panes)].slice(0, 24);
  if (!want.length) return;
  try {
    const r = await call<{ panes: { pane: string; text: string | null }[] }>("pane.peek", { panes: want, lines: 6 });
    const m = new Map(state.said);
    for (const p of r.panes) m.set(p.pane, p.text);
    set({ said: m });
  } catch { /* the rows say nothing then */ }
}

// ------------------------------------------------------------------ acting

export function errText(e: unknown): string {
  if (e instanceof api.RpcError) return e.code === "unauthorized" ? "No web session: run herd web open in a terminal." : e.message + (e.next ? " Next: " + e.next : "");
  return e instanceof Error ? e.message : String(e);
}
const add = <T>(s: Set<T>, v: T) => new Set(s).add(v);
const del = <T>(s: Set<T>, v: T) => { const n = new Set(s); n.delete(v); return n; };
function after() { void S.load("board"); void S.load("sessions"); schedule([...state.data.keys()].filter(k => k === "pending" || k === "all" || k.startsWith("cmd:") || k.startsWith("scmds:") || k.startsWith("diff:"))); }

/** Runs `fn` with `key` busy; an error is toasted unless `onErr` handled it; a refetch after. */
export async function run<T>(key: string, fn: () => Promise<T>, onErr?: (e: unknown) => boolean): Promise<T | undefined> {
  if (state.busy.has(key)) return undefined;
  set({ busy: add(state.busy, key) });
  try { return await fn(); }
  catch (e) { if (!(onErr && onErr(e))) S.toast(errText(e)); return undefined; }
  finally { set({ busy: del(state.busy, key) }); after(); }
}

/** The board row a command sits on (its key is what an act resolves), else its own key. */
export function rowKeyOf(id: string): string {
  const b = S.getState().board.data;
  const r = b && (b.sections.needs_you || []).find(x => x.commands && x.commands.some(y => y.id === id));
  return r ? r.key : "command:" + id;
}

const resolve = (key: string | null) => { if (key) set({ resolved: add(state.resolved, key) }); };
function outcome(c: { kind: string; status: string; reason: string | null }, verbs: { done?: string; running?: string } = {}): string {
  if (c.status === "suggested") return /paused/.test(c.reason || "") ? "Filed. herd is paused, so it waits." : "Filed. It waits for approval.";
  if (c.status === "failed" || c.status === "refused" || c.status === "unknown") return `${c.kind} ${c.status}${c.reason ? ": " + c.reason : "."}`;
  if (c.status === "done") return verbs.done || `${c.kind} is done.`;
  return verbs.running || `${c.kind} is ${c.status}.`;
}

/** cmd.approve, with confirm for a loosening filed by a session or a shell. herdd decides again
 * now: a level lowered since the card was filed leaves only Do it now and Dismiss, and a
 * loosening the row could not tell (its command not read yet) gets the second step. */
export async function approve(c: CmdFull, rowKey: string | null, confirm: boolean) {
  const r = await run("approve:" + c.id, () => call<{ command: CmdFull }>("cmd.approve", confirm ? { id: c.id, confirm: true } : { id: c.id }), e => {
    if (!(e instanceof api.RpcError) || e.code !== "precondition") return false;
    if (e.detail.reason === "confirm" && !confirm) { set({ confirm: "loosen:" + c.id }); return true; }
    if (e.detail.reason !== "level") return false;
    const lv = typeof e.detail.level === "string" ? e.detail.level : "suggest";
    const m = new Map(state.levelNow); m.set(c.id, lv);
    set({ levelNow: m, confirm: null });
    S.toast(`The level of ${c.kind} dropped to ${lv} since it was filed: there is no Approve now.`);
    return true;
  });
  if (!r) return;
  set({ confirm: null });
  // While herd is paused herdd hands an act back unchanged, still suggested: the row stays.
  if (r.command.status === "suggested") { S.toast(`herd is paused, so ${c.kind} still waits. Resume herd, then approve it.`); return; }
  resolve(rowKey);
  S.toast("Approved. " + outcome(r.command, { running: `${c.kind} is running now.`, done: `${c.kind} is done.` }));
}

export async function dismiss(c: CmdFull, rowKey: string | null) {
  const r = await run("dismiss:" + c.id, () => call<{ command: CmdFull }>("cmd.dismiss", { id: c.id }));
  if (!r) return;
  resolve(rowKey);
  S.toast(`Dismissed ${c.kind}.`);
}

/** Do it now, for a suggestion at suggest: files the same request as the owner's own, then
 * drops the suggestion once the request went through. A refused or failed request comes back
 * as a result: the suggestion stays, with the reason on it. */
export async function own(c: CmdFull, rowKey: string | null) {
  const fail = (t: string) => { const m = new Map(state.ownFail); m.set(c.id, t); set({ ownFail: m }); };
  const m0 = new Map(state.ownFail); m0.delete(c.id); set({ ownFail: m0 });
  const r = await run("own:" + c.id, () => api.submit("own:" + c.id, c.kind as Kind, (c.params || {}) as never), e => { fail(errText(e)); return false; });
  if (!r) return;
  if (!wentThrough(r.status)) {
    const t = r.status === "suggested" ? outcome(r) : `Your ${c.kind} was ${r.status}${r.reason ? ": " + r.reason : "."}`;
    fail(t);
    S.toast(t);
    return;
  }
  try { await call("cmd.dismiss", { id: c.id }); } catch { /* it may have expired meanwhile */ }
  resolve(rowKey);
  S.toast(outcome(r));
}

/** Mark seen: moves the owner's inbox cursor (events.ack), which marks every older event seen. */
export async function markSeen(cursor: string, keys: string[], kept = 0) {
  const r = await run("seen:" + cursor, () => call("events.ack", { consumer: "inbox", cursor }));
  if (!r) return;
  set({ resolved: new Set([...state.resolved, ...keys]) });
  S.toast(keys.length === 1 && !kept ? "Marked seen, with every older notice." : kept ? `Marked seen. ${kept} ${kept === 1 ? "notice stays" : "notices stay"} until you mark the older row in the Inbox seen.` : "All notices marked seen.");
}

/** A reply typed into a session's pane once it rests, from the shared draft. */
export async function reply(sid: string, name: string) {
  const text = S.getState().drafts.get(sid) || "";
  if (!text.trim()) { S.toast("Write a reply first."); return; }
  const c = await S.act("reply:" + sid, "pane.reply", { session: sid, text }, { done: `Reply typed into ${name}.`, running: "Reply sent. It is typed once the pane rests." });
  if (c && c.status !== "refused" && c.status !== "failed") S.setDraft(sid, "");
}
/** A message stored for a session to read with herd events: nothing is typed into its pane. */
export async function message(sid: string, name: string) {
  const text = S.getState().drafts.get(sid) || "";
  if (!text.trim()) { S.toast("Write a message first."); return; }
  const c = await S.act("msg:" + sid, "message.post" as Kind, { to: sid, text } as never, { done: `Message stored. ${name} reads it with herd events.` });
  if (c && c.status === "done") S.setDraft(sid, "");
}

// ------------------------------------------------------------------ the profile changes review

export const setConfirm = (confirm: string | null) => set({ confirm });
export function openFile(id: string, file: string) { const f = new Map(state.file); f.set(id, file); set({ file: f }); }
export function markOpened(id: string, file: string) {
  const had = state.seen.get(id);
  if (had && had.has(file)) return;
  const m = new Map(state.seen); m.set(id, new Set([...(had || []), file])); set({ seen: m });
}
function putEdit(id: string, file: string, e: Edit | null) {
  const all = new Map(state.edits);
  const m = new Map(all.get(id) || []);
  if (e) m.set(file, e); else m.delete(file);
  all.set(id, m);
  set({ edits: all });
}
/** Edit: the file's live text from herdd (ack.file); the box starts from the agent's version. */
export async function startEdit(id: string, file: string) {
  putEdit(id, file, { loading: true });
  try {
    const r = await call<{ content: string | null; live_hash: string; matches: boolean; error: string | null }>("ack.file", { id, file });
    if (r.error || r.content == null) putEdit(id, file, { fileError: r.error || "herd could not give the file." });
    else if (!r.matches) putEdit(id, file, { fileError: "This file changed after the request was filed. herd files a new request with the new version." });
    else putEdit(id, file, { base: r.live_hash, original: r.content, text: r.content });
  } catch (e) { putEdit(id, file, { fileError: errText(e) }); }
}
export function typeEdit(id: string, file: string, text: string) {
  const e = state.edits.get(id)?.get(file);
  if (!e || !("base" in e)) return;
  putEdit(id, file, { ...e, text });
  // herdd's problems were about the text before this change: they go once the owner types.
  if (state.errs.has(id + "|" + file)) { const m = new Map(state.errs); m.delete(id + "|" + file); set({ errs: m }); }
}
export function dropEdits(id: string, file?: string) {
  const all = new Map(state.edits);
  const m = new Map(all.get(id) || []);
  const errs = new Map(state.errs);
  for (const f of file ? [file] : [...m.keys()]) { m.delete(f); errs.delete(id + "|" + f); }
  all.set(id, m);
  set({ edits: all, errs, ...(m.size ? {} : { confirm: state.confirm === "edit:" + id ? null : state.confirm, snap: null }) });
}
/** The edits that change something, in the ack's file order. */
export function changedEdits(id: string, order: string[]): EditOut[] {
  const m = state.edits.get(id);
  const out: EditOut[] = [];
  if (!m) return out;
  for (const file of order) { const e = m.get(file); if (e && "base" in e && e.text !== e.original) out.push({ file, base_hash: e.base, content: e.text }); }
  return out;
}
/** Opens the confirm of Approve with my changes: the edits are read once, here, and the
 * confirm lists and sends exactly these, so text typed while it is up is never sent unseen. */
export function openEditConfirm(id: string, order: string[]): boolean {
  const snap = changedEdits(id, order);
  if (!snap.length) { set({ note: id }); return false; }
  set({ snap: { id, edits: snap }, confirm: "edit:" + id, note: null });
  return true;
}
export const setNote = (note: string | null) => set({ note });

/** ack.approve_edited: herdd checks each copy as it checks the profile when it loads it; what
 * it refuses is shown next to the file, and nothing was written. */
export async function approveEdited(c: CmdFull, rowKey: string | null, edits: EditOut[]) {
  if (!edits.length) return;
  const errs = new Map([...state.errs].filter(([k]) => !k.startsWith(c.id + "|")));
  set({ errs });
  const r = await run("approve:" + c.id, () => call<{ command: CmdFull }>("ack.approve_edited", { id: c.id, edits, confirm: true }), e => {
    if (!(e instanceof api.RpcError)) return false;
    const d = e.detail as { reason?: string; file?: string; errors?: AckEditError[] };
    if (e.code === "bad_request" && d.reason === "invalid" && Array.isArray(d.errors)) {
      const m = new Map(state.errs);
      for (const x of d.errors) { const k = c.id + "|" + (x.file || d.file); m.set(k, [...(m.get(k) || []), x]); }
      set({ errs: m, confirm: null, snap: null });
      if (d.file) openFile(c.id, d.file);
      S.toast(`herd did not accept your version of ${d.file || "a file"}. Nothing was approved; the problems are shown next to the file.`);
      return true;
    }
    if (e.code === "precondition" && d.reason === "changed" && d.file) {
      const m = new Map(state.errs); m.set(c.id + "|" + d.file, [{ message: "This file changed after you opened it. Cancel edits and review the new version herd files." }]);
      set({ errs: m, confirm: null, snap: null });
      S.toast(`${d.file} changed after you opened it. Nothing was approved.`);
      return true;
    }
    return false;
  });
  if (!r) return;
  set({ confirm: null, snap: null });
  dropEdits(c.id);
  resolve(rowKey);
  S.toast("Approved with your changes to " + edits.map(x => x.file).join(", ") + ".");
}

// ------------------------------------------------------------------ Home and Activity's choices

export const setKind = (kind: InboxKind | null) => set({ kind });
export const setFocus = (focus: string | null) => set({ focus });
export function toggleOpen(key: string, on?: boolean) { set({ open: (on ?? !state.open.has(key)) ? add(state.open, key) : del(state.open, key) }); }
export const setTab = (tab: ActTab) => set({ tab });
export const setFilter = (patch: Partial<Pick<AState, "plan" | "who" | "session" | "ekind" | "cstat">>) => set(patch);
