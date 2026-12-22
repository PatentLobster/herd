// The plain functions of editing the profile from Settings (profile.read, profile.write,
// profile.set): which levels a kind may take, the values the board reads out of a file herdd
// parsed for it, a program's words as argv, and how a dry run is worded. Nothing here talks to
// herdd; profile_store.ts does.

/** A profile file as profile.read gives it. */
export interface ProfileFile {
  file: string;
  files: string[];
  exists: boolean;
  hash: string;
  approved_hash: string;
  /** How the live file stands against the approved copy: unchanged, free, tighten, guarded. */
  class: string;
  /** The ack that lists this file, while it waits. */
  pending: { content_hash: string; command: string | null } | null;
  text: string | null;
  /** The live file as JSON, null when it does not parse. */
  doc: Doc | null;
  /** The approved copy as JSON. */
  approved_doc: Doc | null;
  /** policy.toml only: every kind with a level, its compiled default and ceiling. */
  kinds?: KindInfo[];
  error?: string;
}
export interface KindInfo { kind: string; default: string; max: string }
export type Doc = Record<string, any>;

/** One change of a dry run or a write: whether it waits for the owner's approve, and whether
 * it loosens (a change that doesn't loosen still waits when the file it is in waits). */
export interface Change { what: string[]; waits: boolean; loosens?: boolean }
/** herdd's problem with a copy, with where it is. */
export interface FileError { file?: string; line?: number | null; column?: number | null; key?: string | null; message: string; suggestion?: string | null }
/** What a copy changes against another: its class, whether it waits, each change, the diff. */
export interface Preview {
  class: string;
  waits: boolean;
  changes: Change[];
  diff: string;
  diff_truncated: boolean;
}
/** profile.write / profile.set's answer, with `check` or after the write. */
export interface CheckResult extends Preview {
  file: string;
  base_hash: string;
  hash: string;
  check?: boolean;
  ok?: boolean;
  errors?: FileError[];
  changed?: boolean;
  written?: boolean;
  applied?: boolean;
  ack?: string | null;
  text?: string;
  path?: (string | number)[];
  /** profile.set: the owner's own change, weighed on the approved copy apart from what already
   * waits in the file; `applied` once herd runs on it. Null when it changes what a waiting
   * change also changes, so it can't be told apart from it. */
  yours?: (Preview & { applied?: boolean }) | null;
  /** profile.set: what else in the file waits for the owner's approve, which this change didn't
   * make. */
  already_waiting?: Preview | null;
}

/** The owner's own change of a dry run or a write: `yours` when herdd weighed it apart from what
 * already waits, else the whole file. */
export function ownView(r: CheckResult): CheckResult {
  return r.yours ? { ...r, ...r.yours } : r;
}

/** A change's tag: it applies at once, it loosens and waits, or it only waits because something
 * else in its file loosens. */
export function changeTag(c: Change): string {
  if (!c.waits) return "applies at once";
  return c.loosens === false ? "waits with the rest of the file" : "waits for approval";
}

/** The changes' words as one line. */
export const changesWords = (list: Change[]) => list.map(changeWords).join(" ");

/** Whether herd runs on the owner's change of this write now. */
export const ownApplied = (r: CheckResult) => !!(r.applied || (r.yours && r.yours.applied));

/** One file of an ack, as the board reads it (ack.diff). */
export interface AckLine { file: string; summary: string[] | string | null }

/** An ack a save filed, split for the owner: the file this save changed when the owner's change
 * waits in it, and what was already waiting that this save didn't make: the other files, and
 * the rest of the saved file. */
export function splitAck(saved: CheckResult, files: AckLine[]): { mine: string | null; already: { file: string; what: string }[] } {
  const sum = (s: string[] | string | null) => (Array.isArray(s) ? s.join("; ") : s || "");
  const own = !ownApplied(saved);
  let mine: string | null = null;
  const already: { file: string; what: string }[] = [];
  for (const f of files) {
    if (f.file !== saved.file) { already.push({ file: f.file, what: sum(f.summary) }); continue; }
    if (own) mine = f.file;
    const rest = saved.already_waiting ? changesWords(saved.already_waiting.changes) : own ? "" : sum(f.summary);
    if (rest) already.push({ file: f.file, what: rest });
  }
  return { mine, already };
}

/** The five levels, lowest first. */
export const LEVEL_ORDER = ["off", "observe", "suggest", "click", "auto"];
const rank = (l: string) => LEVEL_ORDER.indexOf(l);

/** The levels a kind may be set to: up to its ceiling; in a lane's dim or dark table only
 * click and auto, since a light only raises. */
export function levelChoices(max: string, lane = false): string[] {
  const top = rank(max) < 0 ? LEVEL_ORDER.length - 1 : rank(max);
  return LEVEL_ORDER.filter((l, i) => i <= top && (!lane || l === "click" || l === "auto"));
}

/** Whether `to` is higher than `from` (a loosening). */
export const raises = (from: string, to: string) => rank(to) > rank(from);

/** A kind's level as policy.toml sets it, or its compiled default when the file leaves it out. */
export function setLevel(doc: Doc | null, k: KindInfo): { level: string; written: boolean } {
  const v = doc && doc.levels && typeof doc.levels[k.kind] === "string" ? doc.levels[k.kind] as string : null;
  return v ? { level: v, written: true } : { level: k.default, written: false };
}

/** A lane as the file has it. */
export interface DocLane { name: string; dim: Record<string, string>; dark: Record<string, string>; max_hours: number | null; shadow: boolean; sandbox: boolean; schedule: DocSchedule | null }
export interface DocSchedule { days: string[]; from: string; until: string; light: string; timezone?: string }

const table = (v: unknown): Record<string, string> => {
  const out: Record<string, string> = {};
  if (v && typeof v === "object" && !Array.isArray(v)) for (const [k, x] of Object.entries(v)) if (typeof x === "string") out[k] = x;
  return out;
};

/** The `[[lane]]` tables of a policy file, in file order; those without a name are left out. */
export function lanesOf(doc: Doc | null): DocLane[] {
  const list = doc && Array.isArray(doc.lane) ? doc.lane : [];
  return list.filter((l: unknown) => !!l && typeof (l as Doc).name === "string").map((l: Doc) => ({
    name: l.name,
    dim: table(l.dim),
    dark: table(l.dark),
    max_hours: typeof l.max_hours === "number" ? l.max_hours : null,
    shadow: l.shadow === true,
    sandbox: l.sandbox !== false,
    schedule: l.schedule && typeof l.schedule === "object" ? { days: Array.isArray(l.schedule.days) ? l.schedule.days : [], from: String(l.schedule.from || ""), until: String(l.schedule.until || ""), light: String(l.schedule.light || "dark"), ...(l.schedule.timezone ? { timezone: String(l.schedule.timezone) } : {}) } : null,
  }));
}

/** Whether a lane's dark light merges by itself: `"pr.merge" = "auto"` in its dark table. */
export const autoMerge = (l: DocLane) => l.dark["pr.merge"] === "auto";

/** The kinds a lane's table may still add: kinds whose ceiling reaches click, not in it yet. */
export function addableKinds(kinds: KindInfo[], t: Record<string, string>): KindInfo[] {
  return kinds.filter(k => !(k.kind in t) && rank(k.max) >= rank("click"));
}

/** `[merge]` as the file has it. */
export function mergeOf(doc: Doc | null): { queue: string[]; direct: string[] } {
  const m = doc && doc.merge && typeof doc.merge === "object" ? doc.merge : {};
  const list = (v: unknown) => (Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : []);
  return { queue: list(m.queue), direct: list(m.direct) };
}

/** An `owner/name` repository name. */
export const isRepo = (s: string) => /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(s.trim());

/** A list with `repo` added (sorted, once) or taken out. */
export function withRepo(list: string[], repo: string, on: boolean): string[] {
  const r = repo.trim();
  const out = list.filter(x => x !== r);
  if (on) out.push(r);
  return on ? [...new Set(out)].sort() : out;
}

/** What auto-merge in a lane needs: the lane's repositories in `[merge]`. The words for its
 * toggle. */
export function autoMergeWords(merge: { queue: string[]; direct: string[] }): string {
  const n = merge.queue.length + merge.direct.length;
  return n ? `herd merges by itself only in the repositories [merge] lists (${[...merge.queue.map(r => r + " (queue)"), ...merge.direct.map(r => r + " (direct)")].join(", ")}), and only while the lane is dark.`
    : "[merge] lists no repository yet, so herd merges nowhere: add the lane's repository below first.";
}

/** A program line as argv: words split at spaces, "double" or 'single' quotes keep spaces, a
 * backslash keeps the next character. */
export function splitArgv(text: string): string[] {
  const out: string[] = [];
  let cur = "", has = false, q: string | null = null;
  for (let i = 0; i < text.length; i++) {
    const c = text[i]!;
    if (q) {
      if (c === q) q = null;
      else if (c === "\\" && q === "\"" && i + 1 < text.length) cur += text[++i];
      else cur += c;
    } else if (c === "\"" || c === "'") { q = c; has = true; }
    else if (c === "\\" && i + 1 < text.length) { cur += text[++i]; has = true; }
    else if (/\s/.test(c)) { if (has || cur) out.push(cur); cur = ""; has = false; }
    else { cur += c; has = true; }
  }
  if (q) throw new Error("a quote is not closed");
  if (has || cur) out.push(cur);
  return out;
}

/** argv as one line the owner can edit, quoting words with spaces or quotes. */
export const argvText = (argv: string[]) => argv.map(a => (a === "" || /[\s"'\\]/.test(a) ? JSON.stringify(a) : a)).join(" ");

/** `HH:MM`. */
export const isHHMM = (s: string) => /^([01]\d|2[0-3]):[0-5]\d$/.test(s);
export const DAYS = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

/** A lane's schedule from the form, or why it is not one. */
export function scheduleValue(f: { days: string[]; from: string; until: string; light: string; timezone: string }): DocSchedule {
  const days = DAYS.filter(d => f.days.includes(d));
  if (!days.length) throw new Error("Pick at least one day.");
  if (!isHHMM(f.from) || !isHHMM(f.until)) throw new Error("From and until are times, such as 23:00.");
  if (f.light !== "dim" && f.light !== "dark") throw new Error("A schedule opens its lane dim or dark.");
  return { days, from: f.from, until: f.until, light: f.light, ...(f.timezone.trim() ? { timezone: f.timezone.trim() } : {}) };
}

/** Where a problem is, then what it is: "Line 3, column 7: …". */
export function errorWords(e: FileError): string {
  const at = e.line ? `Line ${e.line}${e.column ? ", column " + e.column : ""}: ` : e.key ? e.key + ": " : "";
  const file = e.file ? e.file + " " : "";
  return (at ? at : file) + e.message + (e.suggestion ? ` Did you mean ${e.suggestion}?` : "");
}

/** What a dry run says will happen, in one line. */
export function outcomeWords(r: CheckResult): string {
  if (r.errors && r.errors.length) return "herd would not load this: nothing is written.";
  if (r.changed === false || r.class === "unchanged" && !r.changes.length) return "No change from the file as it is.";
  if (!r.waits) return r.class === "free" ? "Applies at once: it changes nothing herd decides with." : "Applies at once: it only tightens.";
  const n = r.changes.filter(c => c.loosens !== false).length;
  return n && n < r.changes.length ? `Waits for your approval: ${n} of ${r.changes.length} changes loosen, and the rest wait with them. herd keeps running on the approved copy until you approve.` : "Waits for your approval: herd keeps running on the approved copy until you approve.";
}

/** What a write did, for the toast. */
export function writtenWords(r: CheckResult): string {
  if (r.written === false) return `${r.file} already says this: nothing to write.`;
  if (r.applied) return `Saved ${r.file}. herd runs on it now.`;
  if (ownApplied(r)) return `Saved ${r.file}. herd runs on your change now; a change that was already waiting in it still waits for your approval.`;
  if (r.ack) return `Saved ${r.file}. It waits for your approval: approve it below.`;
  return `Saved ${r.file}. herd checks it at its next scan.`;
}

/** A change's words as one sentence. */
export function changeWords(c: Change): string {
  const s = c.what.filter(Boolean).join("; ").replace(/\.$/, "");
  return s ? s.charAt(0).toUpperCase() + s.slice(1) + "." : "A change.";
}

/** The line numbers beside an editor's text. */
export function lineNumbers(text: string): string {
  const n = Math.max(1, text.split("\n").length);
  let out = "";
  for (let i = 1; i <= n; i++) out += (i > 1 ? "\n" : "") + i;
  return out;
}

/** The character offset where a 1-based line starts, to put the caret on an error. */
export function lineStart(text: string, line: number): number {
  let at = 0;
  for (let i = 1; i < line; i++) { const n = text.indexOf("\n", at); if (n < 0) return text.length; at = n + 1; }
  return at;
}

/** True when herdd refused a write because the file changed since it was read. */
export const isConflict = (e: { code?: string; detail?: Record<string, unknown> } | null | undefined) => !!e && e.code === "precondition" && !!e.detail && e.detail.reason === "changed";
