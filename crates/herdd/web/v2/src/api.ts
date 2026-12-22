// The one client board v2 talks to herdd through: the write token, POST /api/rpc, command ids
// and the SSE stream. It holds no screen state (store.ts does).
//
// Sign-in: the token comes only from POST /api/session, which this
// board spends when `herd web open` lands on /auth#code=… (the code is taken out of the
// address bar first). It is kept in sessionStorage, so the same tab keeps it on a reload, and
// a BroadcastChannel on the same origin hands it to the other board tabs. This module is the
// only one that touches sessionStorage. The token is sent only as X-Herd-Token.

import type {
  Board, Command, HerdEvent, Kind, KindParams, Layout, LibraryList, PanePeekResult, PrsList,
  Session, Settings, SettingsSet, SignIn, SubmitResult, WireError,
} from "./types";

/** The calls this board makes, with their params and answers. */
export interface Methods {
  "layout.get": [Record<string, never>, Layout];
  "sessions.list": [Record<string, never>, { sessions: Session[] }];
  "board.get": [Record<string, never>, Board];
  "pane.peek": [{ panes: string[]; lines?: number }, PanePeekResult];
  "prs.list": [Record<string, never>, PrsList];
  "library.list": [{ session?: string }, LibraryList];
  "settings.get": [Record<string, never>, Settings];
  "settings.set": [SettingsSet, Settings];
  "cmd.submit": [{ id: string; kind: Kind; params: KindParams[Kind]; dry_run?: boolean }, SubmitResult & { dry_run?: boolean }];
  "presence.here": [Record<string, never>, Record<string, never>];
}
export type Method = keyof Methods;

export class RpcError extends Error {
  code: string;
  detail: Record<string, unknown>;
  next: string | null;
  constructor(e: WireError) {
    super(e.message || e.code);
    this.code = e.code;
    this.detail = e.detail || {};
    this.next = e.next || null;
  }
}

/** Why there is no sign-in: none yet, or the one this page had ended (expired, signed out). */
export type Auth = "unknown" | "in" | "none" | "ended";

const KEY = "herd.web";
const RPC_MS = 30000;
const HIDDEN_MS = 10000;

let token: string | null = null;
let auth: Auth = "unknown";
let refused = false;
let chan: BroadcastChannel | null = null;
let seq = 0;

const authFns = new Set<(a: Auth) => void>();
/** fn(auth) whenever the sign-in changes; returns the unsubscribe. */
export function onAuth(fn: (a: Auth) => void): () => void { authFns.add(fn); return () => { authFns.delete(fn); }; }
function setAuth(a: Auth) { if (a === auth) return; auth = a; for (const fn of authFns) fn(a); }
export const authState = () => auth;

function stored(): SignIn | null {
  try {
    const t = JSON.parse(sessionStorage.getItem(KEY) || "null");
    return t && typeof t.token === "string" ? t : null;
  } catch { return null; }
}
function store(t: SignIn | null) {
  try { if (t) sessionStorage.setItem(KEY, JSON.stringify(t)); else sessionStorage.removeItem(KEY); } catch { /* storage off: memory only */ }
}
function adopt(t: SignIn) { token = t.token; refused = false; store(t); setAuth("in"); }
function signedOut() {
  const had = token != null;
  token = null;
  store(null);
  setAuth(had ? "ended" : "none");
}

function openChannel() {
  if (chan || typeof BroadcastChannel !== "function") return;
  chan = new BroadcastChannel("herd-web");
  chan.onmessage = ev => {
    const m = (ev.data || {}) as SignIn & { type?: string };
    if (m.type === "ask") { const t = stored(); if (token && chan) chan.postMessage({ type: "answer", ...(t || { token }) }); return; }
    if (typeof m.token !== "string") return;
    if (m.type === "signed-in" || (m.type === "answer" && !token)) { adopt(m); resume(); }
  };
}

function askOthers(ms = 400): Promise<boolean> {
  if (!chan || token) return Promise.resolve(!!token);
  chan.postMessage({ type: "ask" });
  return new Promise(res => setTimeout(() => res(!!token), ms));
}

/** Spends the one-time code: the cookie comes back as a header, the token in the body. The
 * other board tabs are told, so a tab that waits on the sign-in wall goes live. */
async function exchange(code: string): Promise<boolean> {
  let r: Response;
  try {
    r = await fetch("/api/session", {
      method: "POST", credentials: "same-origin", cache: "no-store",
      headers: { "Content-Type": "application/json", Accept: "application/json" },
      body: JSON.stringify({ code }),
    });
  } catch { return false; }
  if (!r.ok) return false;
  let j: { write_token?: unknown; profile?: string; machine?: string; expires_at?: string | null };
  try { j = await r.json(); } catch { return false; }
  if (!j || typeof j.write_token !== "string") return false;
  const t: SignIn = { token: j.write_token, profile: j.profile, machine: j.machine, expires_at: j.expires_at };
  adopt(t);
  if (chan) chan.postMessage({ type: "signed-in", ...t });
  return true;
}

/** herd web open lands on /auth#code=<hex>: the code leaves the address bar at once, the page
 * becomes /#home, and the code is spent. Anywhere else the address is left alone. */
async function signInFromAddress() {
  if (location.pathname !== "/auth") return;
  const m = /^#code=([0-9a-f]+)$/.exec(location.hash);
  history.replaceState(null, "", "/#home");
  if (m && !(await exchange(m[1]!))) refused = true;
}

/** Whether the code in the address was refused (used, expired or unknown). */
export const codeRefused = () => refused;

/** Finds the token: the code `herd web open` put in the address, else this tab's
 * sessionStorage, else another board tab. */
export async function boot(): Promise<Auth> {
  openChannel();
  await signInFromAddress();
  if (!token) { const t = stored(); if (t) adopt(t); }
  if (!token) await askOthers();
  if (!token) setAuth("none");
  return auth;
}

/** Asks the other tabs again (the sign-in wall's retry). */
export async function retrySignIn(): Promise<boolean> {
  if (!token) await askOthers();
  if (token) { setAuth("in"); resume(); }
  return !!token;
}

/** One protocol call. Throws RpcError with the protocol's error code. */
export async function call<M extends Method>(method: M, params: Methods[M][0]): Promise<Methods[M][1]> {
  if (!token) throw new RpcError({ code: "unauthorized", message: "No web session: run herd web open" });
  const ac = new AbortController();
  const late = setTimeout(() => ac.abort(), RPC_MS);
  let r: Response;
  try {
    r = await fetch("/api/rpc", {
      method: "POST", credentials: "same-origin", cache: "no-store", signal: ac.signal,
      headers: { "Content-Type": "application/json", "X-Herd-Token": token },
      body: JSON.stringify({ id: "v" + ++seq, method, params }),
    });
  } catch {
    clearTimeout(late);
    throw new RpcError({ code: "unavailable", message: ac.signal.aborted ? "herdd did not answer within 30 s" : "herdd cannot be reached" });
  }
  clearTimeout(late);
  if (r.status === 401 || r.status === 403) { signedOut(); throw new RpcError({ code: "unauthorized", message: "No web session: run herd web open" }); }
  let j: { result?: Methods[M][1]; error?: WireError };
  try { j = await r.json(); } catch { throw new RpcError({ code: "internal", message: "herdd sent an answer the board cannot read" }); }
  if (j.error) throw new RpcError(j.error);
  return j.result as Methods[M][1];
}

// ------------------------------------------------------------------ commands

const B32 = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";
export function ulid(): string {
  let ms = Date.now(), ts = "";
  for (let i = 0; i < 10; i++) { ts = B32[ms % 32] + ts; ms = Math.floor(ms / 32); }
  let rnd = "";
  for (const b of crypto.getRandomValues(new Uint8Array(16))) rnd += B32[b & 31];
  return ts + rnd;
}

// A repeated click on the same action resends the same id while the first is in flight or
// its answer was lost, so nothing acts twice; an answer frees it.
const ids = new Map<string, string>();
/** `cmd.submit` of one kind; `key` names the action for the repeat rule. */
export async function submit<K extends Kind>(key: string, kind: K, params: KindParams[K]): Promise<Command> {
  let id = ids.get(key);
  if (!id) { id = "c_" + ulid(); ids.set(key, id); }
  try {
    const r = await call("cmd.submit", { id, kind, params });
    ids.delete(key);
    return r.command;
  } catch (e) {
    if (!(e instanceof RpcError) || e.code !== "unavailable") ids.delete(key);
    throw e;
  }
}

// ------------------------------------------------------------------ the event stream

export type StreamNote = { type: "event"; event: HerdEvent } | { type: "gap" } | { type: "open" } | { type: "closed" };
const streamFns = new Set<(n: StreamNote) => void>();
/** fn(note) for every event, a gap (read everything again) and the stream opening or
 * closing; returns the unsubscribe. */
export function subscribe(fn: (n: StreamNote) => void): () => void { streamFns.add(fn); return () => { streamFns.delete(fn); }; }
function note(n: StreamNote) { for (const fn of streamFns) { try { fn(n); } catch { /* one listener must not stop the stream */ } } }

let lastId: string | null = null;
let ctrl: AbortController | null = null;
let wanted = false;
let parked = false;
let retry = 0;
let timer: ReturnType<typeof setTimeout> | undefined;
let hideTimer: ReturnType<typeof setTimeout> | undefined;
export let connected = false;

function frame(block: string) {
  let id: string | null = null, ev = "message";
  const data: string[] = [];
  for (const line of block.split(/\r?\n/)) {
    if (!line || line.startsWith(":")) continue;
    const i = line.indexOf(":");
    const f = i < 0 ? line : line.slice(0, i);
    let v = i < 0 ? "" : line.slice(i + 1);
    if (v.startsWith(" ")) v = v.slice(1);
    if (f === "id") id = v; else if (f === "event") ev = v; else if (f === "data") data.push(v);
  }
  if (!data.length) return;
  let payload: unknown;
  try { payload = JSON.parse(data.join("\n")); } catch { return; }
  if (ev === "gap") {
    const p = payload as { detail?: { head?: string } };
    lastId = (p && p.detail && p.detail.head) || null;
    note({ type: "gap" });
    return;
  }
  if (id) lastId = id;
  note({ type: "event", event: payload as HerdEvent });
}

async function connect() {
  clearTimeout(timer);
  if (parked || !token) return;
  if (ctrl) ctrl.abort();
  const my = (ctrl = new AbortController());
  const headers: Record<string, string> = { Accept: "text/event-stream" };
  if (lastId) headers["Last-Event-ID"] = lastId;
  try {
    const r = await fetch("/api/events" + (lastId ? "?since=" + encodeURIComponent(lastId) : ""), { credentials: "same-origin", cache: "no-store", headers, signal: my.signal });
    if (r.status === 401 || r.status === 403) { connected = false; note({ type: "closed" }); signedOut(); return; }
    if (!r.ok || !r.body) throw new Error("status " + r.status);
    connected = true; retry = 0;
    note({ type: "open" });
    const reader = r.body.pipeThrough(new TextDecoderStream()).getReader();
    let buf = "";
    for (;;) {
      const { value, done } = await reader.read();
      if (done) break;
      buf += value;
      let m: RegExpExecArray | null;
      while ((m = /\r?\n\r?\n/.exec(buf))) { const block = buf.slice(0, m.index); buf = buf.slice(m.index + m[0].length); frame(block); }
    }
  } catch (e) {
    if (e instanceof Error && e.name === "AbortError" && my !== ctrl) return;
  }
  if (my !== ctrl) return;
  connected = false;
  note({ type: "closed" });
  const wait = Math.min(15000, 1000 * 2 ** retry++);
  timer = setTimeout(connect, wait);
}

/** Opens the stream after `since` (the board's cursor), or from now. */
export function startStream(since: string | null) {
  lastId = since;
  wanted = true;
  connect();
}
function resume() { if (wanted) connect(); }

// A tab nobody sees lets its stream go after 10 s (the browser opens at most six connections
// to one host, shared by every tab) and opens it again from the last event when it is shown.
if (typeof document !== "undefined") {
  document.addEventListener("visibilitychange", () => {
    clearTimeout(hideTimer);
    if (document.visibilityState === "hidden") {
      hideTimer = setTimeout(() => { parked = true; clearTimeout(timer); const c = ctrl; ctrl = null; if (c) c.abort(); connected = false; note({ type: "closed" }); }, HIDDEN_MS);
      return;
    }
    if (!parked) return;
    parked = false;
    if (wanted) { note({ type: "gap" }); connect(); }
  });
}

// ------------------------------------------------------------------ a live view

/** The live view's keyboard: a view's id comes from its stream's `hello`. */
export interface Methods {
  "term.control": [{ view: string }, { control: boolean }];
  "term.input": [{ view: string; text: string }, Record<string, never>];
  "term.release": [{ view: string }, Record<string, never>];
}

/** What a live view's stream says: its id and size, herdr's frames (ANSI bytes in base64),
 * the keyboard coming or going, and its end. */
export type TermNote =
  | { type: "hello"; view: string; pane: string; cols: number; rows: number }
  | { type: "frame"; cols: number; rows: number; data: string }
  | { type: "control"; control: boolean; reason: string | null }
  | { type: "closed"; reason: string };

function termNote(block: string): TermNote | null {
  let ev = "";
  const data: string[] = [];
  for (const line of block.split(/\r?\n/)) {
    if (line.startsWith("event:")) ev = line.slice(6).trim();
    else if (line.startsWith("data:")) data.push(line.slice(5).replace(/^ /, ""));
  }
  let p: Record<string, unknown>;
  try { p = JSON.parse(data.join("\n")); } catch { return null; }
  if (!p || typeof p !== "object") return null;
  if (ev === "hello") return { type: "hello", view: String(p.view), pane: String(p.pane), cols: Number(p.cols) || 80, rows: Number(p.rows) || 24 };
  if (ev === "frame" && typeof p.data === "string") return { type: "frame", cols: Number(p.cols) || 80, rows: Number(p.rows) || 24, data: p.data };
  if (ev === "control") return { type: "control", control: p.control === true, reason: typeof p.reason === "string" ? p.reason : null };
  if (ev === "closed") return { type: "closed", reason: String(p.reason || "herdr ended the view") };
  return null;
}

/** Opens GET /api/term/<session>, herdr's live picture of the session's pane; fn(note) for
 * each of its events, a `closed` last. Returns the close: the view goes, and with it any
 * keyboard it has. */
export function openTerm(session: string, fn: (n: TermNote) => void): () => void {
  const ac = new AbortController();
  let over = false;
  const end = (reason: string) => { if (!over) { over = true; fn({ type: "closed", reason }); } };
  void (async () => {
    try {
      const r = await fetch("/api/term/" + encodeURIComponent(session), { credentials: "same-origin", cache: "no-store", headers: { Accept: "text/event-stream" }, signal: ac.signal });
      if (r.status === 401 || r.status === 403) { signedOut(); end("No web session: run herd web open"); return; }
      if (!r.ok || !r.body) { end(`herdd answered ${r.status}`); return; }
      const reader = r.body.pipeThrough(new TextDecoderStream()).getReader();
      let buf = "";
      for (;;) {
        const { value, done } = await reader.read();
        if (done || over) break;
        buf += value;
        let m: RegExpExecArray | null;
        while ((m = /\r?\n\r?\n/.exec(buf))) {
          const n = termNote(buf.slice(0, m.index));
          buf = buf.slice(m.index + m[0].length);
          if (!n || over) continue;
          if (n.type === "closed") { end(n.reason); return; }
          fn(n);
        }
      }
      end("herdd ended the view");
    } catch {
      end("herdd cannot be reached");
    }
  })();
  return () => { over = true; ac.abort(); };
}

// --- board-v2-shell ---

/** The calls the frame, Settings, the command bar and the Floor's strips make. */
export interface Methods {
  "sessions.timeline": [{ sessions?: string[] }, import("./types").Timeline];
  "policy.show": [{ kind?: string }, import("./types").Policy];
  "hello": [{ client?: string }, import("./types").Hello];
  "items.list": [Record<string, never>, { items: import("./types").Item[] }];
}

// --- board-v2-parity ---

/** The reads the parity screens make: an item's contract, herd's panes tidied (or the plan of
 * it), and the cleanup's rescues. */
export interface Methods {
  "contract.get": [{ session: string } | { role: string; plan?: string; item?: string; harness?: string }, import("./types").ContractAnswer];
  "layout.tidy": [{ apply?: boolean }, import("./types").TidyAnswer];
  "rescues.list": [Record<string, never>, import("./types").RescuesAnswer];
}

/** `cmd.submit` with `dry_run`: herd decides and checks it as it would, and stores and does
 * nothing. Each check is a new id, so a second look checks again. */
export async function dryRun<K extends Kind>(kind: K, params: KindParams[K]): Promise<Command> {
  const r = await call("cmd.submit", { id: "c_" + ulid(), kind, params, dry_run: true });
  return r.command;
}
