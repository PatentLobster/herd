// What Home, Activity, the profile changes review and command detail say, built from herdd's
// answers: the Inbox's four kinds and what each row asks, the notices' Mark seen rule, events
// as sentences, stories grouped from events by command, the merge runway's order and the
// owner's diff of a profile file. Pure: no store, no React, so it can be tested alone.

import type { Board, BoardRow, BoardSupervisor, CmdActor, CmdFull, HerdEventFull, Hold, Pr, Session } from "./types";
import { hhmm, kindWords } from "./away";
import { adoptAs, ageText } from "./words";

// ------------------------------------------------------------------ time and words

const pad = (n: number) => String(n).padStart(2, "0");
const MON = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const DAY = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
export const ms = (ts: string | null | undefined) => (ts ? Date.parse(ts) : NaN);
export function clock(ts: string | null | undefined): string { const t = ms(ts); if (Number.isNaN(t)) return ""; const d = new Date(t); return pad(d.getHours()) + ":" + pad(d.getMinutes()); }
/** "today 10:28" or "29 Nov 10:28". */
export function day(ts: string | null | undefined, now = Date.now()): string {
  const t = ms(ts); if (Number.isNaN(t)) return "";
  const d = new Date(t), n = new Date(now);
  const same = d.getFullYear() === n.getFullYear() && d.getMonth() === n.getMonth() && d.getDate() === n.getDate();
  return (same ? "today " : d.getDate() + " " + MON[d.getMonth()] + " ") + clock(ts);
}
/** A text herd wrote (a notice, a row) with each ISO time in it as this browser's day and clock:
 * "at 2026-11-27T23:00:00.000Z" reads "at 28 Nov 00:00" here. */
export function localTimes(text: string, now = Date.now()): string {
  return (text || "").replace(/\b\d{4}-\d\d-\d\dT\d\d:\d\d(?::\d\d(?:\.\d+)?)?(?:Z|[+-]\d\d:\d\d)/g, iso => day(iso, now) || iso);
}
/** "Mon 30 Nov · 12:31". */
export function stampOf(now: number): string { const d = new Date(now); return `${DAY[d.getDay()]} ${d.getDate()} ${MON[d.getMonth()]} · ${pad(d.getHours())}:${pad(d.getMinutes())}`; }
/** "in 2 h 10 min", "expired" or "never". */
export function ahead(ts: string | null | undefined, now = Date.now()): string {
  const t = ms(ts); if (Number.isNaN(t)) return "never";
  let m = Math.round((t - now) / 60000);
  if (m <= 0) return "expired";
  const h = Math.floor(m / 60); m %= 60;
  return "in " + (h ? h + " h" + (m ? " " + m + " min" : "") : m + " min");
}
export const cap = (s: string) => (s ? s.charAt(0).toUpperCase() + s.slice(1) : s);
/** Who, at the start of a sentence: herd stays lowercase, as everywhere on the board. */
export const capWho = (s: string) => (s === "herd" || !s ? s || "herd" : cap(s));
/** "just now" or "5 min ago". */
export function ago(ms: number): string { const a = ageText(ms); return a === "now" ? "just now" : a + " ago"; }
export const plural = (n: number, w: string, ws = w + "s") => `${n} ${n === 1 ? w : ws}`;
export const HARNESS: Record<string, string> = { claude: "Claude", codex: "Codex", pi: "Pi" };
export const harnessName = (h: string | null | undefined) => (h && HARNESS[h]) || h || "agent";

/** What the board calls a session: its pane's name, else its agent name, else its id's tail. */
export type NameOf = (sid: string | null | undefined) => string;

/** Who an actor is, in words. */
export function who(a: CmdActor | null | undefined, nameOf: NameOf): string {
  if (!a) return "";
  if (a.kind === "herdd") return "herd";
  if (a.kind === "owner") return "you";
  if (a.kind === "local") return "a shell on this machine";
  if (a.kind === "session") return nameOf(a.id);
  if (a.kind === "rule") return "rule " + a.id;
  if (a.kind === "supervisor") return "herd's supervisor";
  return a.kind;
}

/** A switch of the supervisor's mode, as policy.loosened or policy.tightened says it. */
function supervisorSentence(p: Record<string, unknown>): string {
  const d = (p.detail || {}) as Record<string, unknown>;
  const mode = modeWords(d.mode);
  if (d.why) return "herd's supervisor went back " + mode + ": " + str(d.why) + ".";
  const end = d.until ? " until " + hhmm(str(d.until)) + ", then " + modeWords(d.then) : "";
  return mode === "off" ? "herd's supervisor was switched off." : "herd's supervisor went " + mode + end + ".";
}

const modeWords = (m: unknown) => (m === "on_shift" ? "on shift" : m === "on_call" ? "on call" : "off");

/** The supervisor's mode, when a switch of it ends, today's meter and its fuse, in words
 * (board.get `supervisor`). */
export function supervisorWords(s: BoardSupervisor): string {
  const mode = modeWords(s.mode) + (s.until ? ` until ${hhmm(s.until)}, then ${modeWords(s.then)}` : "");
  if (!s.configured) return `supervisor ${mode}, none set up in rules.toml`;
  const meter = `${plural(s.today.wakes, "wake")}, $${s.today.usd.toFixed(2)} of $${(s.budget_usd ?? 0).toFixed(2)} today`;
  const quiet = s.quiet_until ? `, quiet until ${hhmm(s.quiet_until)} after ${plural(s.tells_hour ?? 0, "card")} this hour` : "";
  return `supervisor ${mode}: ${meter}${s.stopped ? ", budget spent until midnight" : ""}${quiet}`;
}

/** US dollars to the cent; an amount under a cent says so rather than reading as nothing. */
export const usd = (n: number) => (n > 0 && n < 0.005 ? "under $0.01" : "$" + n.toFixed(2));

/** A token count in short: 950, 34k, 1.2M. */
export function tokens(n: number): string {
  if (n >= 1e6) return (n / 1e6).toFixed(n >= 1e7 ? 0 : 1) + "M";
  if (n >= 1e3) return Math.round(n / 1e3) + "k";
  return String(n);
}

/** What a lane's budget says today (board.get `costs.lanes`), in words. */
export function budgetWords(l: { lane: string; today_usd: number; budget_usd: number | null; state: string }): string {
  if (l.budget_usd == null) return "no budget";
  const of = usd(l.today_usd) + " of " + usd(l.budget_usd);
  if (l.state === "over") return of + ": new work waits until midnight";
  if (l.state === "warn") return of + ": near the budget";
  if (l.state === "unread") return "not counted yet: new work waits";
  return of;
}

/** What one of herd's own roles spent today, with the calls whose program reported no cost. */
export function ownWords(r: { today_usd: number; unknown_calls?: number }): string {
  const n = r.unknown_calls || 0;
  return usd(r.today_usd) + (n ? " and " + n + (n === 1 ? " call" : " calls") + " of unknown cost" : "");
}

/** Where an item stands against `[budget] item` (board.get `costs.items`), in words. */
export function itemBudgetWords(i: { held?: boolean; hold_at_usd?: number | null }): string {
  if (i.hold_at_usd == null) return "no budget";
  return (i.held ? "held: lift it on its panel · " : "") + "holds at " + usd(i.hold_at_usd);
}

// ------------------------------------------------------------------ commands

/** The reason of a command herd sent back to wait right before acting (wire.md section 8,
 * "Right before herd acts"): herd had approved it by itself and its level fell, or herd has
 * no record of who approved it. The card must say it: it is why the command did not run. */
export const SENT_BACK = /^(its level fell |herd has no record of who approved this)/;

/** A reason that says why, not one that only names the level ("level click: ..."). A
 * dispatch.next was filed because its item became ready, and carries herd's own line about
 * that ("3a merged; 3b can start"); one held by a pause or sent back by a worker limit says
 * that instead, and one sent back because its level fell says both. */
export function why(c: { reason: string | null; kind?: string; params?: Record<string, unknown> } | null): string | null {
  const r = c && c.reason;
  if (c && c.kind === "dispatch.next") {
    if (r === "cap") return "the worker limit in policy.toml is reached; herd files it again when there is room";
    const w = c.params && c.params.why;
    const line = typeof w === "string" ? w.trim().replace(/\.$/, "") : "";
    if (line && r && SENT_BACK.test(r)) return line + ", and " + r.replace(/\.$/, "");
    if (line && r !== "paused") return line;
  }
  return r && !/^level \w+:/.test(r) ? r.replace(/\.$/, "") : null;
}

/** Kinds the board can file today; the rest of the act kinds are not built yet. */
export const RUNNABLE = ["session.start", "dispatch.next", "session.close", "policy.pause", "policy.resume", "session.wake", "session.restart", "nudge.continue", "nudge.report", "nudge.ci", "nudge.conflict", "nudge.comments", "pr_session.start", "pr.merge", "review.start", "pane.focus", "pane.reply", "message.post", "close.done", "worktree.remove"];
/** Kinds that need herdr to act: they type into, open or close a pane. */
const PANE_KIND = /^(session\.(start|close|adopt)|close\.done|dispatch\.next|pane\.|nudge\.|pr_session\.start|review\.start|message\.post)/;
export const needsHerdr = (kind: string) => PANE_KIND.test(kind);
const PR_TASK: Record<string, string> = { ci: "fix CI", conflict: "rebase and fix the conflict", comments: "address the review comments", review: "review it" };
const FORGE_NUDGE: Record<string, string> = { "nudge.ci": "Ask {n} to fix CI", "nudge.conflict": "Ask {n} to rebase and fix the conflict", "nudge.comments": "Ask {n} to address the review comments" };
const str = (v: unknown) => (typeof v === "string" ? v : v == null ? "" : String(v));

/** The item of a supervisor's `herd spawn PLAN/KEY` line, which the Start form does as well;
 * null for any other line. */
export function spawnItem(command: string | null | undefined): string | null {
  const m = /^herd spawn ([A-Za-z0-9][A-Za-z0-9._-]{0,63}\/[A-Za-z0-9][A-Za-z0-9._-]{0,63})$/.exec((command || "").trim());
  return m ? m[1]! : null;
}

/** What an `item.changed` changed, from its `set` (wire.md: the changed fields, an object; a
 * dependency added or dropped is `deps_add` or `deps_remove` with the keys): ": title, repo",
 * ": depends on 3a now". A list of field names reads the same; anything else says nothing. */
export function changedWords(set: unknown): string {
  if (!set || typeof set !== "object") return "";
  const o = Array.isArray(set) ? Object.fromEntries(set.filter(k => typeof k === "string").map(k => [k, null])) : set as Record<string, unknown>;
  const deps = (v: unknown) => (Array.isArray(v) ? v.map(str).filter(Boolean).join(", ") : "");
  const words = Object.keys(o).map(k => k === "deps_add" ? (deps(o[k]) ? "depends on " + deps(o[k]) + " now" : "a dependency added")
    : k === "deps_remove" ? (deps(o[k]) ? "no longer depends on " + deps(o[k]) : "a dependency dropped") : k);
  return words.length ? ": " + words.join(", ") : "";
}

/** What a command does, in a few words: "Close nightly-backup", "Start a Claude worker for checkout/3". */
export function describe(c: Pick<CmdFull, "kind" | "params">, nameOf: NameOf): string {
  const p = c.params || {};
  const nm = p.session ? nameOf(str(p.session)) : "";
  switch (c.kind) {
    case "session.close": return (p.force ? "Force close " : "Close ") + nm;
    case "close.done": return "Close " + nm + ": its work is done";
    case "worktree.remove": return "Remove the worktree of " + nm;
    case "session.start": return "Start a " + (p.harness ? harnessName(str(p.harness)) + " " : "") + (str(p.role) || "session") + (p.item ? " for " + str(p.item) : p.plan ? " in plan " + str(p.plan) : "");
    case "dispatch.next": return "Start a " + (p.harness ? harnessName(str(p.harness)) + " " : "") + "worker for " + str(p.item);
    case "session.wake": return "Wake " + nm;
    case "session.restart": return "Restart " + nm;
    case "nudge.continue": return "Nudge " + nm + " to go on";
    case "nudge.report": return "Ask " + nm + " for its report";
    case "pr_session.start": return "Start a session on " + str(p.repo) + "#" + str(p.pr) + " to " + (PR_TASK[str(p.task)] || str(p.task));
    case "pr.merge": return "Merge the PR of " + str(p.item) + (p.sha ? " at " + str(p.sha).slice(0, 7) : "");
    case "review.start": return "Start a reviewer for " + str(p.item) + (p.sha ? " at " + str(p.sha).slice(0, 7) : "");
    case "policy.pause": return "Pause herd" + (p.reason ? ": " + str(p.reason) : "");
    case "policy.resume": return "Resume herd";
    case "supervisor.mode": return p.mode === "off" ? "Switch herd's supervisor off" : p.mode === "on_shift" ? "Put herd's supervisor on shift" : "Put herd's supervisor on call";
    case "grant.create":
      // A switch (a grant that names a lane); an away window keeps its plain words.
      if (p.lane) return "Switch lane " + str(p.lane) + " to " + str(p.light) + (p.expires_at ? " until " + clock(str(p.expires_at)) : "");
      return c.kind;
    case "lane.switch": {
      // One lane ("Switch lane docs to dark until 07:00") or several, maybe a preset, maybe
      // from a later time ("from 22:00 until 07:00").
      const lights = Object.entries((p.lights as Record<string, unknown>) || {}).map(([n, l]) => [n, str(l)]);
      const end = (p.starts_at ? ` from ${clock(str(p.starts_at))}` : "") + (p.expires_at ? " until " + clock(str(p.expires_at)) : "");
      const [one] = lights;
      if (!p.preset && one && lights.length === 1) return "Switch lane " + one[0] + " to " + one[1] + end;
      return (p.preset ? "Apply the preset " + str(p.preset) + ": " : "Set lanes ") + lights.map(([n, l]) => n + " " + l).join(", ") + end;
    }
    case "lane.skip": return "Skip the next opening of lane " + str(p.lane);
    case "lit.force": return "Force " + str(p.item) + " Lit" + (p.reason ? ": " + str(p.reason) : "");
    // A clear that waits names the holds it lifts (herdd records them when the clear is
    // filed); the card lists them one by one. Without holds it is a clear of them all.
    case "lit.clear": {
      const n = holdsOf(p.holds).length;
      return n ? "Lift " + plural(n, "hold") + " of " + str(p.item) : "Clear the forced Lit of " + str(p.item);
    }
    case "pane.reply": return "Reply to " + nm;
    case "session.adopt": return "Adopt " + (nm || "the agent in pane " + str(p.pane)) + " " + adoptAs(str(p.role), str(p.plan), str(p.item));
    case "pane.focus": return "Open the pane of " + (nm || str(p.pane));
    case "message.post": return "Message for " + nameOf(str(p.to));
    case "ack": { const n = Array.isArray(p.files) ? p.files.length : 1; return "Approve " + plural(n, "changed profile file"); }
    case "pane.move": return "Move pane " + str(p.pane) + " to tab " + str(p.tab);
    case "pane.swap": return "Swap panes " + str(p.pane) + " and " + str(p.target);
    case "pane.resize": return "Resize pane " + str(p.pane);
    default:
      if (FORGE_NUDGE[c.kind]) return FORGE_NUDGE[c.kind]!.replace("{n}", nm);
      return c.kind + (nm ? " for " + nm : p.item ? " for " + str(p.item) : "");
  }
}

/** The holds a list on the wire names (an item's lane, a lit.clear's params or result, an
 * event): only entries that are holds, so a list from another build reads as far as it can. */
export function holdsOf(v: unknown): Hold[] {
  return Array.isArray(v) ? v.filter((h): h is Hold => !!h && typeof h === "object" && typeof (h as Hold).id === "string") : [];
}

/** What made a hold and who, in words. */
export function holdMade(h: Hold, nameOf: NameOf): string {
  const by = who(h.by, nameOf) || "an unknown caller";
  if (h.source === "move") return h.by && h.by.kind === "herdd" ? "herd, when a plan note moved the item into a lane" : "herd, when a change by " + by + " moved the item into a lane";
  if (h.source === "hard_stop") return "herd, when the item's pull request changed a hard-stop file";
  if (h.source === "band") return "herd, when the item's pull request went past its lane's band";
  if (h.source === "breaker") return "herd, when a breaker tripped on the item";
  if (h.source === "budget") return "herd, when the item spent another whole budget per item";
  if (h.source === "force") return by + ", with lit.force";
  if (h.source === "takeover") return by + ", by taking over its session";
  return str(h.source) + ", by " + by;
}

/** One hold in words: its reason, what made it, who and when. */
export function holdWords(h: Hold, nameOf: NameOf, now = Date.now()): string {
  return str(h.reason) + " · made by " + holdMade(h, nameOf) + (day(h.at, now) ? " · " + day(h.at, now) : "");
}

/** What a command acts on, in words. */
export function target(c: Pick<CmdFull, "kind" | "params">, nameOf: NameOf): string {
  const p = c.params || {};
  if (p.session) return nameOf(str(p.session));
  if (p.to) return nameOf(str(p.to));
  if (p.item) return str(p.item);
  if (p.repo && p.pr) return `${str(p.repo)}#${str(p.pr)}`;
  if (c.kind === "ack") return "profile";
  if (c.kind.startsWith("policy.")) return "herd";
  return "";
}

/** An item's own policy event as a sentence: a hold was made (`policy.tightened`), or holds
 * were lifted (`policy.loosened`), which leaves the item forced Lit while others are left. */
export function litSentence(kind: string, p: Record<string, unknown>): string {
  const item = str(p.detail);
  if (kind === "policy.tightened") return item + " was forced Lit" + (p.source === "move" || p.source === "hard_stop" || p.source === "band" || p.source === "breaker" || p.source === "budget" ? " by herd" : "") + (p.reason ? ": " + str(p.reason) : "") + ".";
  const n = holdsOf(p.holds).length, left = typeof p.left === "number" ? p.left : 0;
  if (!left) return item + " is no longer forced Lit.";
  return plural(n, "hold") + " of " + item + " " + (n === 1 ? "was" : "were") + " lifted; " + (left === 1 ? "1 other still holds" : left + " others still hold") + " it Lit.";
}

/** What yes does, for a command waiting for the owner: the third of the board's questions. */
export function yesText(c: CmdFull, s: Session | null): string {
  const p = c.params || {};
  const atSuggest = c.level === "suggest";
  const suggestNote = atSuggest ? " At suggest herd does not run it on its own: Do it now files your own request." : "";
  switch (c.kind) {
    case "ack": { const n = Array.isArray(p.files) ? p.files.length : 1; return "herd uses " + (n > 1 ? "all " + n + " at once" : "it") + " instead of the copies you last approved."; }
    case "session.close": return "herd closes it" + (s && s.pane ? " in pane " + s.pane : "") + " now" + (p.force ? ", even if a turn is running. Unsaved work in the pane is lost." : ".");
    case "close.done": return "herd closes it" + (s && s.pane ? " in pane " + s.pane : "") + ", since its item is done or closed. The conversation stays resumable." + suggestNote;
    case "worktree.remove": return "herd asks wt about the worktree again and, if it is still merged, clean and unused, removes it with wt rm. The branch stays." + suggestNote;
    case "session.start": return "herd opens a new pane and starts it" + (p.perm ? " with permission mode " + str(p.perm) : "") + (p.model ? " on " + str(p.model) : "") + ".";
    case "dispatch.next": return "herd opens a new pane and starts the item's worker" + (p.perm ? " with permission mode " + str(p.perm) : "") + (p.model ? " on " + str(p.model) : "") + ", as herd spawn does." + suggestNote;
    case "session.wake": return "herd types one fixed line into its pane once it rests, telling it to read its news with herd events.";
    case "session.restart": return (s && s.state === "lost" ? "herd starts it again in a new pane, with its conversation resumed." : herdHolds(s) ? "herd closes the pane herdr restored without typing into it, then starts it again in a new pane, in its sandbox, with its conversation resumed." : "herd closes its pane once it rests, then starts it again in a new pane with its conversation resumed.") + suggestNote;
    case "policy.resume": return "Commands run again at their levels. Resuming approves nothing that waits.";
    case "session.adopt": {
      const agent = s ? (s.name || "the agent") + " (" + [harnessName(s.harness), s.pane ? "pane " + s.pane : ""].filter(Boolean).join(", ") + ")" : "the agent";
      return "herd makes " + agent + " its " + (p.role === "planner" ? "planner of " + str(p.plan) : p.role === "worker" ? "worker of " + str(p.item) : "desk") + " where it runs, with no restart, and types one line into it once the pane rests: Run `herd contract` and follow it. From then on herd types into it and may close it, as it does any session it started.";
    }
    case "supervisor.mode": return p.mode === "off" ? "herd stops waking its supervisor." : p.mode === "on_shift" ? "herd's supervisor also acts: it may start a ready item, stop or restart a session, nudge a worker or hold an item Lit, each within your levels, and never merges, approves or loosens anything. What runs without you is listed on Home, with an undo where there is one. Over its budget it goes back on call." : "herd wakes its supervisor when a session asks you something, a breaker trips, ready work sits idle or a pull request waits long. Each wake costs a little, up to the daily budget in rules.toml. It only posts cards: it runs nothing.";
    case "grant.create": {
      if (!p.lane) return "herd runs it now.";
      const kinds = Array.isArray(p.kinds) ? p.kinds.map(k => kindWords(str(k))) : [];
      return "while it is on, herd raises " + (kinds.length ? kinds.join(", ") : "every kind in the lane's " + str(p.light) + " table") + " for the items of lane " + str(p.lane) + ", as far as that table allows.";
    }
    case "lane.switch": return (p.starts_at ? "At " + clock(str(p.starts_at)) + " herd sets each lane named here to its light" : "herd sets each lane named here to its light at once") + ", ending the lane's earlier switch. A dim or dark lane raises the kinds of that table in policy.toml for its items until the end given" + (p.preset && !p.expires_at ? " (the preset's own length)" : "") + ", or the lane's max_hours if that comes first; a lit lane is back to the levels.";
    case "lit.clear": {
      const n = holdsOf(p.holds).length;
      return "herd lifts " + (n === 1 ? "the hold listed here" : n ? "the " + n + " holds listed here" : "every hold of the item") + (n ? ", and no other. If one of them has gone or reads differently by then, it lifts nothing" : "") + ". Once nothing holds " + str(p.item) + ", the switch of its lane reaches it again: while that lane is dim or dark, commands about it are raised as for the lane's other items.";
    }
    case "pr_session.start": return "herd makes a worktree of the PR's branch with wt, opens a new pane there and starts " + (p.task === "review" ? "a reviewer" : "a worker") + "." + suggestNote;
    case "pr.merge": return "herd reads the PR from GitHub again and, if its head is still " + (p.sha ? str(p.sha).slice(0, 7) : "the one its ready gate passed") + " and its checks and reviews still pass, merges it or adds it to the merge queue, as [merge] in policy.toml says for its repository. GitHub refuses it too if the head moves." + suggestNote;
    case "review.start": return "herd makes a worktree of the PR's branch with wt, opens a new pane there and starts a reviewer for " + (p.sha ? str(p.sha).slice(0, 7) : "the head its ready gate passed") + ", as herd pr-session does. herd does nothing if the head moved or a verdict came first." + suggestNote;
    default:
      if (/^nudge\./.test(c.kind)) return "herd types the fixed line below into its pane once it rests." + suggestNote;
      if (atSuggest) return RUNNABLE.includes(c.kind) ? "At suggest herd does not run it on its own. Do it now files your own request, which runs at once." : "At suggest herd does not run it on its own, and the board cannot run " + c.kind + " yet.";
      return "herd runs it now.";
  }
}

/** The Approve button's words. */
export function approveLabel(c: CmdFull): string {
  return ({ "session.close": c.params && c.params.force ? "Approve force close" : "Approve close", "session.start": "Approve start", "dispatch.next": "Approve start", "review.start": "Approve start", "pr.merge": "Approve merge", "policy.resume": "Approve resume", "close.done": "Approve close", "worktree.remove": "Approve remove" } as Record<string, string>)[c.kind] || "Approve";
}

/** A loosening filed by a session or a shell needs a second step (cmd.approve with confirm). */
export const needsConfirm = (c: CmdFull) => c.class === "loosen" && !!c.actor && (c.actor.kind === "session" || c.actor.kind === "local");

/** Why Do it now is off for c, or null. herd never acts on an agent it did not start. */
export function ownBlock(c: CmdFull, sessionOf: (id: string) => Session | undefined): string | null {
  if (!RUNNABLE.includes(c.kind)) return "Not built yet: the board cannot run " + c.kind + ".";
  const sid = c.params && str(c.params.session || c.params.to);
  const s = sid ? sessionOf(sid) : undefined;
  if (s && s.restored) {
    // herd holds a restored agent that runs outside its sandbox for exactly this restart.
    if (c.kind === "session.restart" && herdHolds(s)) return null;
    return c.kind === "session.restart" ? "Close the restored pane yourself, then restart." : "herd did not start this agent, so it never acts on it.";
  }
  return null;
}

/** Whether herd itself holds the session: herdr restored it outside its sandbox, and herd
 * types nothing into it until its restart starts it there again. */
export const herdHolds = (s: Session | null | undefined) => !!s && !!s.guard && s.guard.mode === "held" && s.guard.by.kind === "herdd";

/** Whether the owner's own request went through, so the suggestion it replaces can go. */
export const wentThrough = (status: string) => ["approved", "running", "done"].includes(status);

/** A command's result in a few words: the session, pane and name it made, else a short form. */
export function resultSummary(c: Pick<CmdFull, "result" | "status">): string {
  const r = c.result as Record<string, unknown> | null;
  if (r == null) return ["suggested", "approved", "running"].includes(c.status) ? "none yet" : "none";
  if (typeof r !== "object") return String(r);
  const bits: string[] = [];
  if (r.name) bits.push(str(r.name));
  if (r.session && r.session !== r.name) bits.push("session " + str(r.session).slice(-6));
  if (r.pane) bits.push("pane " + str(r.pane));
  // A start that ran in its sandbox.
  if (c.status === "done" && startSandboxWords(r)) bits.push(startSandboxWords(r));
  if (typeof r.error === "string") bits.push(r.error);
  if (Array.isArray(r.edited) && r.edited.length) bits.push("approved with your changes");
  // A lane.switch: each lane's light now.
  if (Array.isArray(r.lights)) bits.push(r.lights.map(x => (x && typeof x === "object" ? str((x as Record<string, unknown>).lane) + " " + str((x as Record<string, unknown>).light) : "")).join(", "));
  // A lit.clear: how many holds it lifted, and how many still hold the item.
  if (Array.isArray(r.cleared) && Array.isArray(r.holds)) bits.push(plural(r.cleared.length, "hold") + " lifted" + (r.holds.length ? ", " + (r.holds.length === 1 ? "1 still holds" : r.holds.length + " still hold") + " the item Lit" : ""));
  if (bits.length) return bits.join(" · ");
  const raw = JSON.stringify(r);
  return raw.length > 60 ? "see details" : raw;
}

/** The sandbox step of a start's result (wire.md section 8, `session.start`): the lane and
 * light the session started confined for, and `kept` when herd started it in its sandbox
 * again because its start before was. null for a start without one. */
export function sandboxStep(result: unknown): { lane: string; light: string; kept: boolean } | null {
  const steps = result && typeof result === "object" ? (result as { steps?: unknown }).steps : null;
  if (!Array.isArray(steps)) return null;
  for (const s of steps) {
    const sb = s && typeof s === "object" ? (s as { sandbox?: unknown }).sandbox : null;
    if (sb && typeof sb === "object") {
      const x = sb as Record<string, unknown>;
      return { lane: str(x.lane), light: str(x.light), kept: x.kept === true };
    }
  }
  return null;
}

/** A start's sandbox in a few words: "in its sandbox (lane docs, dim)", or "kept in its
 * sandbox (lane docs, dim)"; empty for a start without one. */
export function startSandboxWords(result: unknown): string {
  const sb = sandboxStep(result);
  return sb ? `${sb.kept ? "kept in its sandbox" : "in its sandbox"} (lane ${sb.lane}, ${sb.light})` : "";
}

/** What the session panel says when the session's latest start kept it in its sandbox, from
 * its commands newest first (cmd.list); null otherwise, or when that start isn't among them. */
export function keptLine(cmds: Pick<CmdFull, "kind" | "status" | "result">[]): string | null {
  const last = cmds.find(c => c.kind === "session.start" || c.kind === "session.restart");
  const sb = last && last.status === "done" ? sandboxStep(last.result) : null;
  if (!sb || !sb.kept) return null;
  return `Kept in its sandbox: it started confined before, so herd started it in its sandbox again (lane ${sb.lane}, ${sb.light}). Its restarts keep it there until it exits or you take it over.`;
}

/** A command's status as the board says it: a held approve is "held". */
export function statusWord(c: Pick<CmdFull, "status" | "reason">): string {
  return c.status === "approved" && /held/.test(c.reason || "") ? "held" : c.status;
}
export const ENDED = ["done", "failed", "refused", "unknown", "dismissed", "expired", "observed"];

// ------------------------------------------------------------------ the Inbox

export type InboxKind = "approve" | "left" | "suggest" | "reply";
export const KIND_ORDER: InboxKind[] = ["approve", "left", "suggest", "reply"];
export const KIND_TAG: Record<InboxKind, string> = { approve: "Approval", left: "Left for you", suggest: "Suggestion", reply: "Replied" };
export const KIND_CHIP: Record<InboxKind, string> = { approve: "Approvals", left: "Left for you", suggest: "Suggestions", reply: "Replies" };

/** One row of the Inbox. */
export interface InboxRow {
  key: string;
  kind: InboxKind;
  /** board.get's `why` (`blocked`, `suggestion`, `unknown`, …), or `finished` for a reply. */
  why: string;
  row: BoardRow;
  sid: string | null;
  session: Session | null;
  /** The command the row is about, with its full fields when cmd.list gave them. */
  cmd: CmdFull | null;
  item: string | null;
  /** Since when it waits (ms epoch), null when unknown. */
  since: number | null;
}

/** The kind of a needs_you row: a command waiting for a click (or an ack) is an approval, one
 * at suggest a suggestion, anything else herd left for the owner. */
export function kindOf(r: BoardRow, c: { level: string | null } | null): InboxKind {
  if (r.why === "suggestion") return c && c.level === "suggest" ? "suggest" : "approve";
  return "left";
}

/** The key of an event row (`event:<machine>.<epoch>.<seq>`) as a cursor `<epoch>:<seq>`. */
export function eventCursor(key: string): string | null {
  if (!key.startsWith("event:")) return null;
  const id = key.slice(6).split(".");
  return id.length >= 3 ? id[id.length - 2] + ":" + id[id.length - 1] : null;
}
function parseCursor(cur: string | null): { epoch: string; seq: number } | null {
  const m = /^([0-9a-f]+):(\d+)$/.exec(cur || "");
  return m ? { epoch: m[1]!, seq: Number(m[2]) } : null;
}

/** What Mark seen may send for `list` (notices, newest first). The inbox cursor is one marker
 * for notices and for the rows of the Inbox that came from the inbox (an unknown outcome, a
 * restored session, an unmapped permission mode), so marking notices seen never moves it past
 * such a row. The cursor to send (null when nothing can be marked), the notices
 * it marks, and how many stay. */
export function fyiSeen(rows: { key: string }[], list: { key: string }[]): { cursor: string | null; keys: string[]; kept: number } {
  let held: { epoch: string; seq: number } | null = null;
  for (const r of rows) { const c = parseCursor(eventCursor(r.key)); if (c && (!held || c.seq < held.seq)) held = c; }
  const ok = list.filter(r => { const c = parseCursor(eventCursor(r.key)); return !!c && (!held || c.epoch !== held.epoch || c.seq < held.seq); });
  return { cursor: ok.length ? eventCursor(ok[0]!.key) : null, keys: ok.map(r => r.key), kept: list.length - ok.length };
}

export interface InboxModel {
  rows: InboxRow[];
  counts: Record<InboxKind, number>;
  total: number;
  /** Rows of repositories this machine hides (Settings). */
  hidden: number;
  /** Notices, newest first (never counted). */
  notices: BoardRow[];
}

/** The Inbox: board.get's needs_you (approvals, what herd left, suggestions) and its finished
 * turns (replies), in that order; within a kind, approvals and suggestions as herdd filed them,
 * what herd left blocked first, replies longest waiting first. `shown(row, cmd)` is false for a
 * row of a repository Settings hides; `resolved` keys leave at once after an act. */
export function inboxOf(board: Board | undefined, sessions: Session[] | undefined, pending: CmdFull[] | undefined,
  shown: (r: BoardRow, c: CmdFull | null, s: Session | null) => boolean, resolved: Set<string>): InboxModel {
  const counts: Record<InboxKind, number> = { approve: 0, left: 0, suggest: 0, reply: 0 };
  if (!board) return { rows: [], counts, total: 0, hidden: 0, notices: [] };
  const byId = new Map((sessions || []).map(s => [s.id, s]));
  const cmds = new Map((pending || []).map(c => [c.id, c]));
  const out: InboxRow[] = [];
  let hidden = 0;
  const add = (r: BoardRow, kind: InboxKind, why: string, c: CmdFull | null) => {
    if (resolved.has(r.key)) return;
    const sid = (r.session && r.session.id) || (c && c.params && typeof c.params.session === "string" ? c.params.session : null);
    const s = sid ? byId.get(sid) || null : null;
    if (!shown(r, c, s)) { hidden++; return; }
    const at = r.since || (kind === "reply" || why === "blocked" ? s && s.status_at : null) || (c && c.created_at) || null;
    const since = at ? Date.parse(at) : NaN;
    out.push({ key: r.key, kind, why, row: r, sid, session: s, cmd: c, item: (r.item && r.item.id) || (s && s.item) || null, since: Number.isNaN(since) ? null : since });
  };
  for (const r of board.sections.needs_you || []) {
    if (r.why === "notice") continue;
    const c0 = r.commands && r.commands[0];
    const full = c0 ? cmds.get(c0.id) : undefined;
    const c: CmdFull | null = full ? full : c0 ? { id: c0.id, kind: c0.kind, level: c0.level, status: "suggested", class: "act", params: {}, actor: null, channel: null, cause: null, reason: r.text, rendered: null, created_at: null, expires_at: null, result: null } : null;
    add(r, kindOf(r, c), r.why || "", c);
  }
  for (const r of board.sections.finished || []) add(r, "reply", "finished", null);
  const blockedFirst = (x: InboxRow) => (x.why === "blocked" ? 0 : x.why === "milestone_blocked" ? 1 : 2);
  const rank = new Map(KIND_ORDER.map((k, i) => [k, i]));
  const order = new Map(out.map((x, i) => [x.key, i]));
  out.sort((a, b) => rank.get(a.kind)! - rank.get(b.kind)!
    || (a.kind === "left" ? blockedFirst(a) - blockedFirst(b) : 0)
    || (a.kind === "reply" ? (a.since ?? Infinity) - (b.since ?? Infinity) : 0)
    || order.get(a.key)! - order.get(b.key)!);
  for (const x of out) counts[x.kind]++;
  const notices = (board.sections.notices || []).filter(r => !resolved.has(r.key));
  return { rows: out, counts, total: out.length, hidden, notices };
}

/** Shortens a notice that ends in a long list ("…: a, b, c, d, e") to its first few items. */
export function shortList(text: string, n = 3): string {
  const m = /^([^:]*:\s*)(.+)$/s.exec(text || "");
  if (!m) return text || "";
  const items = m[2]!.replace(/\.$/, "").split(/,\s*/);
  if (items.length <= n + 1) return text;
  return m[1] + items.slice(0, n).join(", ") + " and " + (items.length - n) + " more";
}

// ------------------------------------------------------------------ the merge runway

/** A PR's gates that are not green yet (CI, review, base, threads). */
export function openGates(pr: Pr): number {
  let n = 0;
  if (!(pr.checks && pr.checks.state === "success")) n++;
  if (pr.review !== "approved") n++;
  if (pr.mergeable === "no" || pr.mergeable === "conflict" || pr.behind) n++;
  if (pr.threads && pr.threads.unresolved > 0) n++;
  return n;
}
/** The open PRs closest to merge, drafts left out: fewest gates to go first. */
export function runway(prs: Pr[], n = 4): Pr[] {
  return prs.filter(p => p.state === "open" && !p.draft).map((p, i) => ({ p, i, g: openGates(p) }))
    .sort((a, b) => a.g - b.g || a.i - b.i).slice(0, n).map(x => x.p);
}
/** Whether every gate of an open PR is green: it can merge. */
export const canMerge = (pr: Pr) => pr.state === "open" && !pr.draft && openGates(pr) === 0;
/** The first need of a PR as a nudge kind, or null when it needs none. */
export function needOf(pr: Pr): { kind: "nudge.ci" | "nudge.conflict" | "nudge.comments"; label: string; task: string } | null {
  if (pr.checks && (pr.checks.state === "failure" || pr.checks.state === "error")) return { kind: "nudge.ci", label: "Fix CI", task: "ci" };
  if (pr.mergeable === "no" || pr.mergeable === "conflict" || pr.behind) return { kind: "nudge.conflict", label: "Rebase", task: "conflict" };
  if (pr.threads && pr.threads.unresolved > 0) return { kind: "nudge.comments", label: "Address comments", task: "comments" };
  return null;
}
/** One reason in words for the runway row. */
export function prReason(pr: Pr): string {
  const bits: string[] = [];
  const ci = pr.checks && pr.checks.state;
  if (ci === "failure" || ci === "error") bits.push("CI failing" + (pr.checks!.failed && pr.checks!.failed.length ? ": " + pr.checks!.failed.slice(0, 2).join(", ") : ""));
  else if (ci === "pending") bits.push("CI running");
  else if (ci === "success") bits.push("CI green");
  if (pr.mergeable === "no" || pr.mergeable === "conflict") bits.push("conflict");
  else if (pr.behind) bits.push("behind base");
  if (pr.review === "approved") bits.push("approved");
  else if (pr.review === "changes_requested") bits.push("changes requested");
  if (pr.threads && pr.threads.unresolved > 0) bits.push(plural(pr.threads.counted ?? pr.threads.unresolved, "thread"));
  return bits.join(" · ");
}

/** A plan's short code: its title's initials (up to three), else its id. */
export function planCode(id: string, title: string): string {
  const w = (title || id).split(/[\s\-_/]+/).filter(Boolean);
  const c = w.length > 1 ? w.slice(0, 3).map(x => x[0]).join("") : (w[0] || id).slice(0, 3);
  return c.toUpperCase();
}

// ------------------------------------------------------------------ events as sentences

const pauseReason = (p: Record<string, unknown>) => (typeof p.detail === "string" ? p.detail : p.detail && typeof (p.detail as Record<string, unknown>).reason === "string" ? str((p.detail as Record<string, unknown>).reason) : "");

/** Who an event's `by` names, as the owner reads it. */
const byWords = (v: unknown) => {
  const k = v && typeof v === "object" ? str((v as Record<string, unknown>).kind) : "";
  return k === "owner" ? "You" : k === "local" ? "You (from a shell)" : k === "herdd" ? "herd" : k || "Someone";
};

/** `session.taken_over`: who holds the session now, and what herd parked at once. */
export function takenOver(sn: string, p: Record<string, unknown>): string {
  const parked = Array.isArray(p.parked) && p.parked.length ? "; herd parked " + plural(p.parked.length, "waiting act") : "";
  const by = byWords(p.by);
  if (by === "herd") return "herd holds " + sn + (p.reason ? ": " + str(p.reason) : "") + parked + ".";
  return by + " took " + sn + " over" + (p.reason ? ": " + str(p.reason) : "") + parked + ".";
}

/** `session.handed_back`: the hold ended, what herd parked, and the note. After the owner's
 * hand back herd looks at its own parked acts again; after its own hold they stay dropped. */
export function handedBack(sn: string, p: Record<string, unknown>): string {
  const n = Array.isArray(p.dropped) ? p.dropped.length : 0;
  if (byWords(p.held_by) === "herd") return "herd's hold of " + sn + " ended (" + (n ? "herd dropped " + plural(n, "parked act") : "nothing was parked") + ").";
  const parked = n ? "herd looks again at " + plural(n, "parked act") + (p.reply ? " after your note" : "") : "nothing was parked";
  return sn + " was handed back (" + parked + ")" + (p.reply ? "; herd types your note next" : "") + ".";
}

/** `policy.tightened` or `policy.loosened` with `what: "guard"`: a session's guard mode. */
export function guardSentence(sn: string, p: Record<string, unknown>): string {
  return p.mode === "guarded" ? "herd asks you before it acts on " + sn + " now." : "herd acts on " + sn + " at its levels again.";
}

/** One event as a plain sentence (agent text inside stays text). */
export function sentence(e: HerdEventFull, nameOf: NameOf): string {
  const p = e.payload || {}, sub = e.subject || {};
  const sn = sub.session ? nameOf(sub.session) : "a session";
  const tgt = sub.session ? " for " + sn : sub.item ? " for " + sub.item : "";
  const k = e.kind || "";
  const list = (v: unknown) => (Array.isArray(v) ? v.map(str) : []);
  switch (k) {
    case "herdd.started": return "herd started" + (p.daemon ? " (version " + str(p.daemon) + ")" : "") + (p.new_epoch ? " with a new event stream" : "") + ".";
    case "config.loaded": {
      if (p.ok === false) return "herd could not load the profile" + (list(p.errors).length ? ": " + list(p.errors).join("; ") : "") + ".";
      const pend = list(p.pending);
      return "herd reloaded the profile." + (pend.length ? " " + plural(pend.length, "file") + " wait for your approval: " + pend.join(", ") + "." : "");
    }
    case "plan.registered": return "Plan " + (sub.plan || "") + " was registered" + (p.planner ? " with planner " + nameOf(str(p.planner)) : "") + ".";
    case "plan.imported": return "Plan " + (sub.plan || "") + " was imported.";
    case "item.created": return "Item " + (sub.item || "") + " was created.";
    case "item.changed": return "Item " + (sub.item || "") + " changed" + changedWords(p.set) + ".";
    case "item.milestone": return sn + " posted milestone " + str(p.milestone) + (sub.item ? " on " + sub.item : "") + (p.text ? ": " + str(p.text) : "") + ".";
    // (Written with a template: the source lint reads a quote after the word "from" as an import.)
    case "item.state": return `Item ${sub.item || ""} moved from ${str(p.from)} to ${str(p.to)}${p.why ? ": " + str(p.why) : ""}.`;
    case "item.report": return sn + " filed a report" + (sub.item ? " on " + sub.item : "") + ".";
    case "item.verdict": return "Verdict " + str(p.verdict) + (sub.item ? " on " + sub.item : "") + (p.sha ? " at " + str(p.sha) : "") + (p.counted === false ? " (not counted)" : "") + ".";
    case "message.posted": return "Message to " + sn + (p.text ? ": " + str(p.text) : ".");
    case "session.started": return sn + " started as " + (str(p.role) || "an agent") + (p.harness ? " (" + harnessName(str(p.harness)) + ")" : "") + (p.pane ? " in pane " + str(p.pane) : "") + ".";
    case "session.bound": return "herd bound " + sn + (p.pane ? " to pane " + str(p.pane) : "") + (p.restored ? " after herdr restored it" : "") + ".";
    case "session.id_changed": return sn + " got a new harness session id.";
    case "session.nested": return sn + " started an agent inside its pane.";
    case "session.changed": return sn + " changed" + (p.set && typeof p.set === "object" ? ": " + Object.keys(p.set).join(", ") : "") + ".";
    case "session.finished": return sn + " finished.";
    case "session.adopted": return (str(p.name) || sn) + " adopted " + adoptAs(str(p.role), str(p.plan), str(p.item)) + ".";
    case "session.taken_over": return takenOver(sn, p);
    case "session.handed_back": return handedBack(sn, p);
    case "session.ended": return sn + " ended" + (p.why ? " (" + str(p.why) + ")" : "") + ".";
    case "session.status": return p.status === "blocked" ? sn + " is blocked on a " + str(p.blocked_kind) + " prompt" + (p.text ? ": " + str(p.text) : "") + "." : sn + " is " + (p.status === "idle" || p.status === "done" ? "resting" : str(p.status)) + ".";
    case "cmd.decided": return (str(p.kind) || "A command") + tgt + " was filed as " + str(p.status) + (p.level ? " at level " + str(p.level) : "") + (p.reason ? ": " + str(p.reason) : "") + ".";
    case "cmd.approved": return (str(p.kind) || "A command") + tgt + " was approved" + (p.reason ? " (" + str(p.reason) + ")" : "") + ".";
    case "cmd.started": return (str(p.kind) || "A command") + tgt + " started" + (p.by ? ", asked by " + nameOf(str(p.by)) : "") + ".";
    case "cmd.finished": return (str(p.kind) || "A command") + tgt + " ended " + str(p.status) + (p.reason && !/^level \w+:/.test(str(p.reason)) ? ": " + str(p.reason) : "") + ".";
    case "policy.tightened": return p.what === "pause" ? "herd was paused" + (pauseReason(p) ? ": " + pauseReason(p) : "") + "." : p.what === "lit" ? litSentence(e.kind, p) : p.what === "guard" ? guardSentence(sn, p) : p.what === "supervisor" ? supervisorSentence(p) : "Policy was tightened (" + str(p.what) + ").";
    case "supervisor.decided": {
      const sig = ({ needs_user: "a question", breaker: "a breaker", ready_idle: "idle ready work", pr_waiting: "a waiting pull request", turn_done: "a finished turn", judge_blocked: "the judge's blocked" } as Record<string, string>)[str(p.signal)] || str(p.signal);
      if (!p.decision) return "herd's supervisor gave no answer about " + sig + (p.error ? " (" + str(p.error) + ")" : "") + ".";
      const f = (p.filed || null) as Record<string, unknown> | null;
      const filed = !f ? "" : f.filed !== true ? " (herd did not file " + str(f.kind) + ": " + str(f.message || f.reason) + ")" : " (filed " + str(f.kind) + ", " + str(f.status) + ")";
      return "herd's supervisor woke for " + sig + tgt + " and chose " + str(p.decision) + (p.text ? ": " + str(p.text) : "") + (p.command ? " (suggests " + str(p.command) + ")" : "") + filed + ".";
    }
    case "policy.loosened": {
      const d = (p.detail || {}) as Record<string, unknown>;
      if (p.what === "guard") return guardSentence(sn, p);
      return p.what === "resume" ? "herd was resumed." : p.what === "ack" ? (d.file ? "You approved " + str(d.file) + (d.edited ? " with your changes" : "") + "." : "Profile changes were approved.") : p.what === "grant" ? "A grant was created." : p.what === "lit" ? litSentence(e.kind, p) : p.what === "supervisor" ? supervisorSentence(p) : "Policy was loosened (" + str(p.what) + ").";
    }
    case "grant.created": return (p.lane ? "Lane " + str(p.lane) + " is " + str(p.light) + ": its items let " : "A grant lets ") + (list(p.kinds).map(kindWords).join(", ") || "some kinds") + " run at " + str(p.level) + (p.expires_at ? " until " + clock(str(p.expires_at)) : "") + ".";
    case "grant.ended": return "Grant " + str(p.grant) + (p.why === "revoked" ? " was revoked" : " ended" + (p.why ? " (" + str(p.why) + ")" : "")) + ".";
    case "fact.changed": return "The " + (str(p.source) || "forge") + " reports " + str(p.subject).replace(/^pr:/, "") + " changed" + (list(p.changed).length ? ": " + list(p.changed).join(", ") : "") + ".";
    case "rule.fired": {
      const err = p.error as { message?: string } | string | undefined;
      return "Rule " + str(p.rule) + " fired" + (p.why === "event" ? " on " + (str(p.event_kind) || "an event") : p.period ? " for " + clock(str(p.period)) : "") + (p.late ? ", late because herd was down" : "") + (err ? ", but nothing was filed: " + (typeof err === "string" ? err : err.message || "") : p.status ? "; its command is " + str(p.status) : "") + ".";
    }
    case "rule.skipped": return "Rule " + str(p.rule) + " did not fire" + (({ missed: ": herd was down at its time and it is too late now", running: ": its previous routine session is still live", rate: ": it reached its rate for now" } as Record<string, string>)[str(p.why)] || (p.why ? ": " + str(p.why) : "")) + ".";
    case "notice.raised": return "Notice: " + str(p.text);
    case "file.written": return p.what === "digest" ? "herd wrote the daily digest to " + (str(p.path) || "its file") + "." : "herd wrote " + (str(p.path) || "a file") + ".";
    case "spool.rejected": return "A spooled command was rejected" + (p.message ? ": " + str(p.message) : "") + ".";
    case "herdr.connected": return "herd connected to herdr" + (p.why ? " (" + str(p.why) + ")" : "") + ".";
    case "herdr.lost": return "herd lost its connection to herdr" + (p.why ? " (" + str(p.why) + ")" : "") + ".";
    case "forge.ok": return "The forge answers again.";
    case "forge.failed": return "The forge cannot be reached" + (p.why ? " (" + str(p.why) + ")" : "") + ".";
    default:
      if (k.startsWith("signal.")) return "Signal " + k.slice(7).replace(/[._]/g, " ") + tgt + ".";
      return k + tgt + ".";
  }
}

/** Who acted, for the Who filter: herd on its own, the owner, an agent, or a shell. */
export type WhoKey = "herd" | "you" | "agents" | "all";
export function actorKey(a: CmdActor | null | undefined): Exclude<WhoKey, "all"> | "shell" {
  const k = a && a.kind;
  if (k === "owner") return "you";
  if (k === "session") return "agents";
  if (k === "local") return "shell";
  return "herd";
}

// ------------------------------------------------------------------ stories

/** One link of a story's chain: what happened, and whether it went through or was held. */
export interface Link { text: string; tone: "" | "ok" | "held" | "bad" }
export interface Story {
  key: string;
  /** When it happened last (the newest event's time). */
  ts: string;
  title: string;
  text: string;
  chain: Link[];
  /** It waits for the owner (a command suggested or held). */
  ask: boolean;
  /** The command the story is about. */
  command: string | null;
  /** Who started it (the command's actor, else the first event's). */
  actor: CmdActor | null;
  plan: string | null;
  events: HerdEventFull[];
}

const TONE: Record<string, Link["tone"]> = { done: "ok", approved: "ok", running: "", suggested: "held", held: "held", dismissed: "held", expired: "held", failed: "bad", refused: "bad", unknown: "bad" };
/** Events that tell an outcome on their own, with no command behind them. */
const ALONE = /^(notice\.raised|herdr\.(lost|connected)|forge\.(ok|failed)|item\.state|plan\.(registered|imported)|policy\.(loosened|tightened)|grant\.(created|ended)|session\.(started|ended)|config\.loaded|herdd\.started|signal\.)/;

function linkOf(e: HerdEventFull, cmdReason: string | null = null): Link {
  const p = e.payload || {};
  if (e.kind === "cmd.decided") return { text: str(p.status) === "suggested" ? "filed at " + (str(p.level) || "no level") : str(p.status) + (p.level ? " at " + str(p.level) : ""), tone: TONE[str(p.status)] ?? "" };
  if (e.kind === "cmd.approved") return { text: "approved" + (p.reason && !/^level/.test(str(p.reason)) && str(p.reason) !== cmdReason ? " (" + str(p.reason) + ")" : ""), tone: "ok" };
  if (e.kind === "cmd.started") return { text: "started", tone: "" };
  if (e.kind === "cmd.finished") return { text: str(p.status), tone: TONE[str(p.status)] ?? "" };
  if (e.kind.startsWith("signal.")) return { text: e.kind.slice(7).replace(/[._]/g, " "), tone: "" };
  if (e.kind === "policy.loosened" && p.what === "ack") { const d = (p.detail || {}) as Record<string, unknown>; return { text: str(d.file) + (d.edited ? " (your edit)" : "") + " installed", tone: "ok" }; }
  if (e.kind === "session.started") return { text: "session started", tone: "ok" };
  if (e.kind === "session.adopted") return { text: "adopted", tone: "ok" };
  if (e.kind === "message.posted") return { text: "message stored", tone: "ok" };
  if (e.kind === "notice.raised") return { text: "notice", tone: "" };
  return { text: e.kind, tone: "" };
}

/** Stories: one per command, from the events whose cause (or payload) names it, with the signal
 * that led to it first when it is loaded; outcome events with no command stand alone. Events
 * oldest first in; stories newest first out. */
export function stories(events: HerdEventFull[], commands: Map<string, CmdFull>, nameOf: NameOf): Story[] {
  const byCmd = new Map<string, HerdEventFull[]>();
  const byId = new Map(events.map(e => [e.id, e]));
  const out: Story[] = [];
  const cmdOf = (e: HerdEventFull): string | null => {
    const p = e.payload || {};
    if (e.kind.startsWith("cmd.") && typeof p.command === "string") return p.command;
    return e.cause && e.cause.startsWith("c_") ? e.cause : null;
  };
  const used = new Set<string>();
  for (const e of events) {
    const c = cmdOf(e);
    if (!c) continue;
    if (!byCmd.has(c)) byCmd.set(c, []);
    byCmd.get(c)!.push(e);
  }
  for (const [id, evs] of byCmd) {
    const c = commands.get(id);
    const first = evs[0]!, last = evs[evs.length - 1]!;
    const fin = [...evs].reverse().find(e => e.kind === "cmd.finished" || e.kind === "cmd.decided" || e.kind === "cmd.approved" || e.kind === "cmd.started");
    const kind = (c && c.kind) || str(fin && fin.payload.kind) || str(first.payload.kind) || "command";
    const status = c ? statusWord(c) : str(fin && fin.payload.status);
    const trigger = c && c.cause ? byId.get(c.cause) : undefined;
    if (trigger) used.add(trigger.id);
    const chain: Link[] = [];
    if (trigger) chain.push(linkOf(trigger));
    for (const e of evs) { const l = linkOf(e, c ? c.reason : null); if (!chain.length || chain[chain.length - 1]!.text !== l.text) chain.push(l); }
    if (status === "held") chain.push({ text: "types when the pane rests", tone: "held" });
    else if (status === "suggested") chain.push({ text: "waits for you", tone: "held" });
    const what = c ? describe(c, nameOf) : kind + (first.subject.session ? " for " + nameOf(first.subject.session) : "");
    const actor = (c && c.actor) || first.actor || null;
    const by = who(actor, nameOf);
    const reason = c && status !== "held" ? why(c) : null;
    const end: Record<string, string> = {
      done: "It is done.", running: "It is running.", approved: "It was approved and runs next.", held: "It waits for the pane to rest, then herd types it.",
      suggested: c && c.level === "suggest" ? "herd suggests it and does not run it on its own." : "It waits for your approval.",
      failed: "It failed.", refused: "herd refused it.", unknown: "Its outcome is unknown: herd never retries it.", dismissed: "It was dismissed.", expired: "It expired before anyone approved it.",
    };
    const text = `${capWho(by)} asked${c && c.level ? " at " + c.level : ""}${reason ? ", because " + reason : ""}. ${end[status] || ""}${c && c.result && (status === "failed" || status === "refused") && typeof c.result === "object" && (c.result as Record<string, unknown>).error ? " " + str((c.result as Record<string, unknown>).error) : ""}`.trim();
    out.push({ key: "c:" + id, ts: last.ts, title: what, text, chain, ask: status === "suggested" || status === "held", command: id, actor, plan: first.subject.plan || (trigger && trigger.subject.plan) || null, events: trigger ? [trigger, ...evs] : evs });
  }
  for (const e of events) {
    if (cmdOf(e) || used.has(e.id) || !ALONE.test(e.kind)) continue;
    if (e.cause && byCmd.has(e.cause)) continue;
    out.push({ key: "e:" + e.id, ts: e.ts, title: sentence(e, nameOf).replace(/\.$/, ""), text: "", chain: [linkOf(e)], ask: false, command: null, actor: e.actor || null, plan: e.subject.plan || null, events: [e] });
  }
  return out.sort((a, b) => Date.parse(b.ts) - Date.parse(a.ts) || b.key.localeCompare(a.key));
}

// ------------------------------------------------------------------ the owner's diff

/** A line diff from a to b: lines prefixed ' ', '-' or '+', with `context` unchanged lines
 * around each change and '@@ line N' before each hunk (N counts lines of b). Null when the
 * texts are too long to compare here; [] when they are the same. */
export function lineDiff(a: string, b: string, context = 2): string[] | null {
  const A = String(a).split("\n"), B = String(b).split("\n");
  let pre = 0;
  while (pre < A.length && pre < B.length && A[pre] === B[pre]) pre++;
  let suf = 0;
  while (suf < A.length - pre && suf < B.length - pre && A[A.length - 1 - suf] === B[B.length - 1 - suf]) suf++;
  const a2 = A.slice(pre, A.length - suf), b2 = B.slice(pre, B.length - suf);
  if (!a2.length && !b2.length) return [];
  if (a2.length * b2.length > 4000000) return null;
  const n = a2.length, m = b2.length;
  const L = Array.from({ length: n + 1 }, () => new Uint32Array(m + 1));
  for (let i = n - 1; i >= 0; i--) for (let j = m - 1; j >= 0; j--) L[i]![j] = a2[i] === b2[j] ? L[i + 1]![j + 1]! + 1 : Math.max(L[i + 1]![j]!, L[i]![j + 1]!);
  const ops: [string, string, number][] = [];
  for (let k = 0; k < pre; k++) ops.push([" ", A[k]!, k + 1]);
  let i = 0, j = 0;
  while (i < n || j < m) {
    if (i < n && j < m && a2[i] === b2[j]) { ops.push([" ", a2[i]!, pre + j + 1]); i++; j++; }
    else if (i < n && (j === m || L[i + 1]![j]! >= L[i]![j + 1]!)) { ops.push(["-", a2[i]!, pre + j + 1]); i++; }
    else { ops.push(["+", b2[j]!, pre + j + 1]); j++; }
  }
  for (let k = B.length - suf; k < B.length; k++) ops.push([" ", B[k]!, k + 1]);
  const keep = ops.map(() => false);
  ops.forEach((o, x) => { if (o[0] !== " ") for (let y = Math.max(0, x - context); y <= Math.min(ops.length - 1, x + context); y++) keep[y] = true; });
  const res: string[] = [];
  let last = -2;
  ops.forEach((o, x) => {
    if (!keep[x]) return;
    if (x !== last + 1) res.push("@@ line " + o[2]);
    res.push(o[0] + o[1]);
    last = x;
  });
  return res;
}

/** The class of a diff line for colour: file header, hunk, added, removed or context. */
export function diffClass(l: string, unified: boolean): string | undefined {
  if (unified && (l.startsWith("+++") || l.startsWith("---"))) return "d-file";
  if (l.startsWith("@@")) return "d-hunk";
  if (l.startsWith("+")) return "d-add";
  if (l.startsWith("-")) return "d-del";
  return undefined;
}

/** A pull request's page on the forge (https://<host>/<owner>/<repo>/pull/<n>), the only
 * address outside the app these screens link: herdd's prs.list builds it from the profile's
 * forge host and the PR's checked repository and number; null for anything else. */
export function prUrl(v: unknown): string | null {
  const s = String(v == null ? "" : v);
  return /^https:\/\/[A-Za-z0-9.-]{1,100}\/[A-Za-z0-9_.-]{1,100}\/[A-Za-z0-9_.-]{1,100}\/pull\/[0-9]{1,9}$/.test(s) && !/\/\.\.?\//.test(s) ? s : null;
}
