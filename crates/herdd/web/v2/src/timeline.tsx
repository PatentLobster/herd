// The Floor's six-hour strip per session: marks above the line for the
// owner's replies and messages, bars below it for the agent's turns, diamonds for herd's
// nudges; newest at the right. herdd computes it (`sessions.timeline`, five-minute buckets);
// the Floor reads it once while it is shown and again, debounced, after an event that adds a
// mark, and every minute so the strip moves on.

import { useEffect, useSyncExternalStore } from "react";
import * as api from "./api";
import { bucketLeft, runs, stripWords } from "./shell";
import { css } from "./shared";
import type { Timeline, TimelineRow } from "./types";

interface TlState { data: Timeline | null; rows: Map<string, TimelineRow>; error: string | null }
let state: TlState = { data: null, rows: new Map(), error: null };
const fns = new Set<() => void>();
const sub = (fn: () => void) => { fns.add(fn); return () => { fns.delete(fn); }; };
function set(p: Partial<TlState>) { state = { ...state, ...p }; for (const fn of fns) fn(); }

// Read only while a strip is on screen; an event while none is marks it stale.
let users = 0;
let stale = true;
let running = false;
let again = false;
let timer: ReturnType<typeof setTimeout> | undefined;
let minute: ReturnType<typeof setInterval> | undefined;

async function load() {
  if (running) { again = true; return; }
  if (api.authState() !== "in") return;
  running = true;
  stale = false;
  try {
    const data = await api.call("sessions.timeline", {});
    set({ data, rows: new Map(data.sessions.map(r => [r.session, r])), error: null });
  } catch (e) {
    set({ error: e instanceof Error ? e.message : String(e) });
  } finally {
    running = false;
    if (again) { again = false; void load(); }
  }
}
/** Reads again after `ms`, once for any number of calls meanwhile. */
function soon(ms = 1500) {
  if (!users) { stale = true; return; }
  clearTimeout(timer);
  timer = setTimeout(() => void load(), ms);
}

/** The events that add a mark or a session. */
export const marksFor = (kind: string) => kind === "session.status" || kind === "cmd.finished" || kind === "message.posted" || kind === "session.started" || kind === "session.bound";

let wired = false;
function wire() {
  if (wired) return;
  wired = true;
  api.subscribe(n => {
    if (n.type === "gap") soon(300);
    else if (n.type === "event" && marksFor(n.event.kind)) soon();
  });
  api.onAuth(a => { if (a === "in") soon(0); });
}

/** The strips of every session, read while a component that shows one is mounted. */
export function useTimeline(): TlState {
  useEffect(() => {
    wire();
    if (users++ === 0) {
      if (stale || !state.data) void load();
      minute = setInterval(() => void load(), 60000);
    }
    return () => { if (--users === 0) { clearInterval(minute); clearTimeout(timer); } };
  }, []);
  return useSyncExternalStore(sub, () => state);
}

function Marks({ row, n }: { row: TimelineRow; n: number }) {
  return (
    <>
      {runs(row.agent).map(([i, k]) => <span key={"a" + i} className="a" style={css({ left: (i / n) * 100 + "%", width: `max(2px, ${(k / n) * 100}%)` })} />)}
      {row.owner.map(i => <span key={"u" + i} className="u" style={css({ left: bucketLeft(i, n) + "%" })} />)}
      {row.nudge.map(i => <span key={"n" + i} className="n" style={css({ left: bucketLeft(i, n) + "%" })} />)}
    </>
  );
}

/** The strip on a tile or a row: the six hours before now, newest at the right. */
export function Beat({ sid }: { sid: string | null }) {
  const t = useTimeline();
  const n = (t.data && t.data.buckets) || 72;
  const row = sid ? t.rows.get(sid) : undefined;
  const words = t.data ? stripWords(row, n, t.data.bucket_s) : "Reading the last six hours.";
  return (
    <span className="hb" role="img" aria-label={words} title={words}>
      {row ? <Marks row={row} n={n} /> : null}
    </span>
  );
}

/** The panel's strip: larger, with the hours under it and what each mark is. */
export function BigBeat({ sid }: { sid: string }) {
  const t = useTimeline();
  const n = (t.data && t.data.buckets) || 72;
  const row = t.rows.get(sid);
  const hours = t.data ? Math.round((n * t.data.bucket_s) / 3600) : 6;
  const words = t.error && !t.data ? "herd did not send the timeline: " + t.error : t.data ? stripWords(row, n, t.data.bucket_s) : "Reading the last six hours.";
  return (
    <div className="hbig">
      <div className="h">Last {hours} hours</div>
      <span className="hb big" role="img" aria-label={words}>
        {row ? <Marks row={row} n={n} /> : null}
      </span>
      <div className="hticks" aria-hidden="true">{[hours, (hours * 2) / 3, hours / 3].map(h => <span key={h}>{Math.round(h)}h</span>)}<span>now</span></div>
      <p className="hkey"><i className="u" />you <i className="a" />its turns <i className="n" />herd's nudges</p>
      <p className="hsay">{words}</p>
    </div>
  );
}
