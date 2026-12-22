// herd's policy as the frame, Settings and the command bar read it: `policy.show` (paused,
// the pause reason, levels, grants, profile files waiting) and, on demand, each kind's
// `policy.show {kind}` with its decide() trace. Read again after a policy, grant or config
// event. Nothing here changes policy: pause and resume are commands (store.act), and levels
// change only through a profile change the owner approves.

import { useEffect, useSyncExternalStore } from "react";
import * as api from "./api";
import type { Policy } from "./types";

export interface Trace { data?: Policy; error?: string; loading: boolean }
interface PolicyState { data: Policy | null; error: string | null; traces: Map<string, Trace> }

let state: PolicyState = { data: null, error: null, traces: new Map() };
const fns = new Set<() => void>();
const sub = (fn: () => void) => { fns.add(fn); return () => { fns.delete(fn); }; };
function set(p: Partial<PolicyState>) { state = { ...state, ...p }; for (const fn of fns) fn(); }

let running = false;
let again = false;
async function load() {
  if (running) { again = true; return; }
  if (api.authState() !== "in") return;
  running = true;
  try {
    const data = await api.call("policy.show", {});
    set({ data, error: null });
    // Traces already read are read again: a level, a grant or the pause changed them.
    const kinds = [...state.traces.keys()];
    if (kinds.length) void loadTraces(kinds, true);
  } catch (e) {
    set({ error: e instanceof Error ? e.message : String(e) });
  } finally {
    running = false;
    if (again) { again = false; void load(); }
  }
}

let timer: ReturnType<typeof setTimeout> | undefined;
function soon(ms = 250) { clearTimeout(timer); timer = setTimeout(() => void load(), ms); }

/** Reads policy.show again soon: a profile file the board just wrote (its ack is no policy
 * event). */
export function refresh() { soon(); }

/** What makes policy.show stale. */
export const policyEvent = (kind: string) => /^(policy\.|grant\.|lane\.)/.test(kind) || kind === "config.loaded";

let wired = false;
function wire() {
  if (wired) return;
  wired = true;
  api.subscribe(n => {
    if (n.type === "gap") soon();
    else if (n.type === "event" && policyEvent(n.event.kind)) soon();
  });
  api.onAuth(a => { if (a === "in") soon(0); });
  if (api.authState() === "in") soon(0);
}

/** Reads each kind's decide() trace (`policy.show {kind}`); `fresh` reads ones already read. */
export async function loadTraces(kinds: string[], fresh = false) {
  const want = kinds.filter(k => fresh || !state.traces.has(k));
  if (!want.length) return;
  const m = new Map(state.traces);
  for (const k of want) m.set(k, { ...(m.get(k) || {}), loading: true });
  set({ traces: m });
  await Promise.all(want.map(async k => {
    let t: Trace;
    try { t = { data: await api.call("policy.show", { kind: k }), loading: false }; } catch (e) { t = { error: e instanceof Error ? e.message : String(e), loading: false }; }
    const n = new Map(state.traces); n.set(k, t); set({ traces: n });
  }));
}

/** herd's policy, read once the page is signed in and kept fresh by the event stream. */
export function usePolicy(): PolicyState {
  useEffect(() => { wire(); }, []);
  return useSyncExternalStore(sub, () => state);
}
