// The lanes' lights (wire.md section 8, lane.switch and lane.skip; profile.md section 3,
// "Lanes", "Schedules" and "Presets"): the owner sets a lane's light, or applies a preset,
// now or from a later time, until a local time; skips a schedule's next opening; and from
// the banner turns every lane Lit. herdd checks every switch against its lane and ends it at
// the lane's max_hours at the latest; the board only fills the params. Plain functions here;
// Settings' Lanes card and the frame's banner use them.

import { hhmm, kindWords, nextLocal } from "./away";
import type { Item, KindParams, Lane, LaneGrade, LaneSchedule, LaneShadow, LaneStart, Light, Policy, PresetName, TraceLayer } from "./types";

export const LIGHTS: Light[] = ["lit", "dim", "dark"];
export const LIGHT_WORDS: Record<Light, string> = { lit: "Lit", dim: "Dim", dark: "Dark" };
export const TODAY = "today";

/** Whether a lane can take a light: Lit always; dim and dark only when their table raises a
 * kind, since herdd refuses a switch that raises nothing. */
export function canTake(l: Lane, light: Light): boolean {
  return light === "lit" || Object.keys((l[light] as Record<string, string> | undefined) || {}).length > 0;
}

/** What a light raises in a lane, read from its table: "continue nudge to auto, wake to
 * auto"; "nothing" for an empty table, "the levels" for Lit. */
export function raisesWords(l: Lane, light: Light): string {
  if (light === "lit") return "the levels";
  const t = Object.entries((l[light] as Record<string, string> | undefined) || {});
  return t.length ? t.map(([k, lv]) => kindWords(k) + " to " + lv).join(", ") : "nothing";
}

/** The presets policy.show gives: Today first, then the owner's in name order. */
export function presetNames(p: Policy | null | undefined): PresetName[] {
  const names = Object.keys((p && p.presets) || {}).filter(n => n !== TODAY).sort();
  return p && p.presets && p.presets[TODAY] ? [TODAY, ...names] : names;
}

/** A preset's name on its button: "Today", "Night", "Late-night". */
export function presetWord(name: PresetName): string {
  return name ? name[0]!.toUpperCase() + name.slice(1) : name;
}

/** The lights a preset gives every lane, as herdd has them, or null when policy.toml has no
 * such preset. */
export function presetLights(p: Policy | null | undefined, name: PresetName): Record<string, Light> | null {
  const set = p && p.presets ? p.presets[name] : undefined;
  return set && Object.keys(set).length ? { ...set } : null;
}

/** How long a preset lasts when policy.toml says: "until 07:00", "for 8h"; empty otherwise. */
export function presetLengthWords(p: Policy | null | undefined, name: PresetName): string {
  const l = p && p.preset_lengths ? p.preset_lengths[name] : undefined;
  return l && l.until ? "until " + l.until : l && l.for ? "for " + l.for : "";
}

/** lane.switch's params for the lights asked; throws with a sentence to show. A light that
 * lets herd do more ends at `until`, the next time the clock shows it after the start, unless
 * the preset has a length of its own (`ownLength`), which herdd reads. `from`, when given,
 * makes it a later start at the next time the clock shows it; Lit always applies at once. */
export function switchParams(lights: Record<string, Light>, until: string, now: number, preset?: PresetName, from?: string, ownLength = false): KindParams["lane.switch"] {
  if (!Object.keys(lights).length) throw new Error("policy.toml has no lane to switch.");
  const p: KindParams["lane.switch"] = { lights: { ...lights } };
  if (preset) p.preset = preset;
  if (Object.values(lights).every(l => l === "lit")) return p;
  let start = now;
  if (from && from.trim()) {
    start = nextLocal(from, now);
    if (Number.isNaN(start)) throw new Error("Give the start as a time like 22:00.");
    p.starts_at = new Date(start).toISOString();
  }
  if (ownLength) return p;
  const end = nextLocal(until, start);
  if (Number.isNaN(end)) throw new Error("Give the end as a time like 07:00.");
  p.expires_at = new Date(end).toISOString();
  return p;
}

/** The lanes that aren't Lit now: a switch past its end reads Lit, since no event says it
 * ended. */
export function lanesNotLit(lanes: Lane[] | null | undefined, now: number): Lane[] {
  return (lanes || []).filter(l => l.light !== "lit" && !(l.until && Date.parse(l.until) <= now));
}

/** The banner's sentence while lanes aren't Lit: "Lane docs is dark until 07:00." or
 * "2 lanes aren't Lit: docs dark until 07:00, infra dim until 06:00." */
export function notLitWords(off: Lane[]): string {
  const one = (l: Lane) => `${l.light}${l.until ? " until " + hhmm(l.until) : ""}`;
  if (off.length === 1) return `Lane ${off[0]!.name} is ${one(off[0]!)}.`;
  return `${off.length} lanes aren't Lit: ${off.map(l => l.name + " " + one(l)).join(", ")}.`;
}

/** lane.switch's params for All lit now: every lane Lit, as Today does. */
export function allLitParams(lanes: Lane[]): KindParams["lane.switch"] {
  return { lights: Object.fromEntries(lanes.map(l => [l.name, "lit" as Light])), preset: TODAY };
}

/** The items of a lane that aren't done, by id. */
export function laneItems(items: Item[] | null | undefined, lane: string): Item[] {
  return (items || []).filter(i => i.lane && i.lane.name === lane && i.state !== "done" && i.state !== "closed").sort((a, b) => a.id.localeCompare(b.id));
}

/** A lane's schedule in words: "opens dark on mon, tue, wed, thu, fri from 22:00 until
 * 07:00 (Europe/Paris)". */
export function scheduleWords(s: LaneSchedule): string {
  return `opens ${s.light} on ${s.days.join(", ")} from ${s.from} until ${s.until}${s.timezone ? " (" + s.timezone + ")" : ""}`;
}

/** When it opens next, and what was skipped: "next at 22:00 on Mon 8 Dec · the opening at
 * 22:00 is skipped". Times are this computer's. */
export function nextOpeningWords(s: LaneSchedule): string {
  const day = (ts: string) => new Date(Date.parse(ts)).toLocaleDateString("en-GB", { weekday: "short", day: "numeric", month: "short" });
  const bits = [];
  if (s.next) bits.push(`next at ${hhmm(s.next)} on ${day(s.next)}`);
  if (s.skipped) bits.push(`the opening at ${hhmm(s.skipped)} on ${day(s.skipped)} is skipped`);
  return bits.join(" · ");
}

/** Whether a lane's row offers "Lit, skip next": its schedule has a next opening, and Lit would
 * end something (a switch or a later start). Lit alone leaves the next opening to come; this
 * skips it and ends the switch (lane.skip, then lane.switch, so the opening can't come between). */
export function litSkipOffered(l: Lane): boolean {
  return !!l.schedule?.next && (l.light !== "lit" || !!l.start);
}

/** A later start in words: "turns dark at 22:00 until 07:00", "turns lit at 22:00". */
export function startWords(st: LaneStart): string {
  return `turns ${st.light} at ${hhmm(st.from)}${st.until ? " until " + hhmm(st.until) : ""}`;
}

/** A lane's light now, with its end: "dark until 07:00", "lit". */
export function lightWords(l: Pick<Lane, "light" | "until">): string {
  return l.light === "lit" || !l.until ? "lit" : `${l.light} until ${hhmm(l.until)}`;
}

/** A lane whose sessions start without their sandbox (`sandbox = false` in policy.toml) says
 * so on its row: "sandbox off". Empty while its dim and dark starts run in their sandbox. */
export function laneSandboxWords(l: Pick<Lane, "sandbox">): string {
  return l.sandbox === false ? "sandbox off" : "";
}

/** What a lane covers, in words: "repo acme/docs", "kind research", "every item". */
export function coverWords(l: Pick<Lane, "match">): string {
  const parts = Object.entries(l.match || {}).map(([k, v]) => k + " " + (Array.isArray(v) ? v.join(" ") : v));
  return parts.length ? parts.join(", ") : "every item";
}

/** The lights of a lane.switch in a few words: "docs dark, infra lit". */
export function lightsWords(lights: Record<string, string> | null | undefined): string {
  return Object.entries(lights || {}).map(([n, l]) => n + " " + l).join(", ");
}

/** What a done lane.switch set, from its answer: "Lane docs is dark until 07:00. Lane infra
 * is lit." The end is herdd's, which a lane's max_hours may have brought forward. */
export function switchedWords(result: unknown): string {
  const lights = result && typeof result === "object" && Array.isArray((result as { lights?: unknown }).lights) ? (result as { lights: { lane: string; light: string; from?: string | null; until?: string | null }[] }).lights : [];
  if (!lights.length) return "Done.";
  return lights.map(x => x.from ? `Lane ${x.lane} turns ${x.light} at ${hhmm(x.from)}${x.until ? " until " + hhmm(x.until) : ""}.` : `Lane ${x.lane} is ${x.light}${x.until ? " until " + hhmm(x.until) : ""}.`).join(" ");
}

/** What a done lane.skip skipped, from its answer: "Lane docs won't open at 22:00." */
export function skippedWords(result: unknown): string {
  const r = (result && typeof result === "object" ? result : {}) as { lane?: string; window?: string };
  return r.lane && r.window ? `Lane ${r.lane} won't open at ${hhmm(r.window)}.` : "Done.";
}

/** A default end for the card: up to four hours from now, on the hour, within the shortest
 * max_hours of the lanes (so one time suits every lane). */
export function defaultLaneUntil(lanes: Lane[], now: number): string {
  const shortest = Math.min(4, ...lanes.map(l => l.max_hours || 4));
  const d = new Date(now + Math.max(1, shortest) * 3600000);
  return String(d.getHours()).padStart(2, "0") + ":00";
}

/** A lane's grades in a few words: "3 runs · 2 passed · 1 false positive · 0 overrides ·
 * below the bar", with "(1 reverted)" after the false positives when a revert counted. Empty
 * without a grade. */
export function gradeWords(g: LaneGrade | undefined): string {
  if (!g) return "";
  const n = (k: number, one: string, many: string) => `${k} ${k === 1 ? one : many}`;
  const standing = g.standing === "meets" ? "meets the bar" : g.standing === "below" ? "below the bar" : "too few runs to grade";
  const fp = n(g.false_positives, "false positive", "false positives") + (g.reverts ? ` (${g.reverts} reverted)` : "");
  return [n(g.runs, "run", "runs"), `${g.passed} passed`, fp, n(g.overrides, "override", "overrides"), standing].join(" · ");
}

/** The owner's step that herd's notice that a lane meets the bar offers: lane.switch's params
 * to set the light the lane earned until the default end, the button's words and what it
 * does. null when the lane is gone, no longer meets the bar, can't take the light, or is at
 * that light or a darker one now. herd never sets it: the step runs on the owner's click. */
export function promoteStep(promote: { lane: string; light: Light } | undefined, lanes: Lane[] | null | undefined, now: number): { label: string; title: string; params: KindParams["lane.switch"] } | null {
  if (!promote) return null;
  const l = (lanes || []).find(x => x.name === promote.lane);
  if (!l || !l.grade || l.grade.standing !== "meets" || !canTake(l, promote.light)) return null;
  const on = lanesNotLit([l], now).length ? LIGHTS.indexOf(l.light) : 0;
  if (on >= LIGHTS.indexOf(promote.light)) return null;
  const until = defaultLaneUntil([l], now);
  return {
    label: `Set ${l.name} ${LIGHT_WORDS[promote.light]} until ${until}`,
    title: `Sets lane ${l.name} ${promote.light} until ${until}, as herd lane ${l.name} ${promote.light} --until ${until} does. It raises ${raisesWords(l, promote.light)}.`,
    params: switchParams({ [l.name]: promote.light }, until, now),
  };
}

/** A lane in shadow in a few words: "shadow: dark would have run 4 · you approved 1,
 * dismissed 2 · 1 waits". Empty when the lane is not in shadow. */
export function shadowWords(s: LaneShadow | undefined): string {
  if (!s) return "";
  return `shadow: dark would have run ${s.would_run} · you approved ${s.approved}, dismissed ${s.dismissed} · ${s.waiting} ${s.waiting === 1 ? "waits" : "wait"}`;
}

/** The shadow layer of a trace in words: what the dark light would have given, which changed
 * nothing. */
export function shadowLayerWords(t: Pick<TraceLayer, "lane" | "level" | "run">): string {
  return `lane ${t.lane || ""} dark would give ${t.level || "no level"}${t.run ? " and run it by itself" : ""}; nothing changed`;
}
