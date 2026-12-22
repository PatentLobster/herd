// The away window (wire.md section 8, grant.create and grant.revoke; profile.md section 3,
// [away]): while the owner is away, the kinds policy.toml lists run on their own until a
// local time. Plain functions here; Settings' Autopilot and the frame's banner use them.

import type { Away } from "./types";

/** A kind in plain words, for the away window and its banner. */
const KW: Record<string, string> = {
  "nudge.ci": "CI nudges", "nudge.conflict": "conflict nudges", "nudge.comments": "review comment nudges",
  "nudge.continue": "continue nudges", "nudge.report": "report nudges", "close.done": "closing finished sessions",
  "session.wake": "wakes", "dispatch.next": "starting the next item", "review.start": "starting reviews",
  "session.close": "closing sessions", "session.restart": "restarts", "worktree.remove": "removing worktrees",
  "pr.merge": "merges",
};
export const kindWords = (k: string) => KW[k] || k;

/** "A, B and C", capitalised; "Nothing" for none. */
export function plainKinds(kinds: string[]): string {
  const w = kinds.map(kindWords);
  const t = w.length > 1 ? w.slice(0, -1).join(", ") + " and " + w[w.length - 1] : w[0] || "Nothing";
  return t.charAt(0).toUpperCase() + t.slice(1);
}

/** The next time the clock shows `hhmm` (local) after `from`, as epoch ms; NaN for a bad value. */
export function nextLocal(hhmm: string, from: number): number {
  const m = /^(\d{1,2}):(\d{2})$/.exec(String(hhmm || "").trim());
  if (!m || +m[1]! > 23 || +m[2]! > 59) return NaN;
  const d = new Date(from);
  d.setHours(+m[1]!, +m[2]!, 0, 0);
  if (d.getTime() <= from) d.setDate(d.getDate() + 1);
  return d.getTime();
}

/** The kinds a window would raise: [away].kinds, plus new_work when asked. */
export function awayKinds(away: Away, newWork: boolean): string[] {
  const kinds = [...(away.kinds || [])];
  if (newWork) for (const k of away.new_work || []) if (!kinds.includes(k)) kinds.push(k);
  return kinds;
}

/** grant.create's params for the Start away window form; throws with a sentence to show. */
export function awayParams(until: string, newWork: boolean, away: Away | null | undefined, now: number) {
  if (!away) throw new Error("No profile is approved yet, so no away window can open.");
  const end = nextLocal(until, now);
  if (Number.isNaN(end)) throw new Error("Give the end as a time like 18:30.");
  if (end - now > (away.max_hours || 0) * 3600000) throw new Error(`An away window lasts at most ${away.max_hours} hours (policy.toml [away] max_hours). Pick an earlier time.`);
  const kinds = awayKinds(away, newWork);
  if (!kinds.length) throw new Error("policy.toml [away] names no kinds, so an away window would change nothing.");
  return { origin: "away" as const, kinds, level: "auto" as const, expires_at: new Date(end).toISOString() };
}

/** A default end: up to four hours from now, on the hour, within max_hours. */
export function defaultUntil(away: Away | null | undefined, now: number): string {
  const hrs = Math.max(1, Math.min(4, (away && away.max_hours) || 4));
  const d = new Date(now + hrs * 3600000);
  return String(d.getHours()).padStart(2, "0") + ":00";
}

/** Clock time of an RFC 3339 instant, local, "HH:MM". */
export function hhmm(ts: string | null | undefined): string {
  const t = Date.parse(String(ts || ""));
  if (Number.isNaN(t)) return "";
  const d = new Date(t);
  return String(d.getHours()).padStart(2, "0") + ":" + String(d.getMinutes()).padStart(2, "0");
}
