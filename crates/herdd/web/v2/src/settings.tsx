// Settings (#settings), six sections, each part with an address (#settings&s=auto&at=merging)
// and an index beside them (a select on a phone):
// - Get started (setup.tsx): every capability of herd, whether the profile has it on, and a
//   form or an example that turns it on; What's new.
// - Autopilot: pause and resume with a reason; what herd may do alone, kind by kind, on the
//   five-step scale with the level now and its caps from policy.show, each row opening its
//   decide() trace and a select that changes the kind's level in policy.toml; the switchboard
//   (lane.switch: one lane or a preset, now or later; lane.skip: a schedule's next opening) and
//   each lane's tables; [merge], [reviews], [cleanup], [hand_back] and [notices]; the
//   supervisor's mode and meter (supervisor.mode); the away window (start, end) and live grants
//   (revoke); who merges by itself ([levels] pr.merge and each lane); the profile changes
//   waiting, with Approve. A change to a profile file is checked
//   by herd first (profile.set with check) and shown with what applies at once and what waits;
//   Save writes it, and a loosening still waits for the owner's Approve.
// - Profile files: profile.toml, policy.toml, rules.toml and the harness manifests in an
//   editor, with Check and Save (profile.read, profile.write).
// - Repositories: which repositories this computer's board shows (settings.get/set `hidden`).
// - Floor and panes: the Floor's grouping, sort, layout and saved views (settings `floor`), and
//   herd's panes tidied into one tab per plan (layout.tidy, a preview first).
// - Rescues: what the cleanup kept of each worktree it removed, and how to get it back
//   (rescues.list).

import { holdsOf, plural, supervisorWords } from "./attention";
import { useEffect, useState } from "react";
import * as api from "./api";
import { awayKinds, awayParams, defaultUntil, hhmm, kindWords } from "./away";
import { awayStart, PauseControl, revoke } from "./frame";
import { canTake, coverWords, defaultLaneUntil, gradeWords, laneItems, laneSandboxWords, LIGHT_WORDS, LIGHTS, lightsWords, litSkipOffered, lightWords, nextOpeningWords, presetLengthWords, presetLights, presetNames, presetWord, raisesWords, scheduleWords, shadowLayerWords, shadowWords, skippedWords, startWords, switchedWords, switchParams } from "./lanes";
import { loadTraces, usePolicy, type Trace } from "./policy";
import { lanesOf as lanesOfDoc, setLevel, type KindInfo } from "./profile_edit";
import * as P from "./profile_store";
import { DraftCard, FilesSection, LaneTablesCard, LastSaved, LevelPick, MergeCard, NoticesCard, PendingAck, SwitchesCard } from "./profile_ui";
import * as S from "./store";
import type { BoardSupervisor, FloorLayoutKind, Group, HandBackParked, KindParams, Lane, Light, Policy, PresetName, SettingsRepo, Sort, TraceLayer } from "./types";
import { MergeWhoCard, RescuesSection, TidyCard } from "./tidy";
import { GetStarted } from "./setup";
import { PARTS, placeOf, SECTIONS, settingsHash, type Section } from "./setup_caps";
import { useLoad, useWork } from "./work";
import { ageText, handBackWords } from "./words";

/** The five levels, the word for each on the scale and what it means. */
export const LEVELS: [string, string, string][] = [
  ["off", "off", "never made"],
  ["observe", "watch", "recorded as \"would have\", not shown"],
  ["suggest", "hint", "shown, you act yourself"],
  ["click", "click", "shown with Approve"],
  ["auto", "auto", "runs on its own"],
];
const rankOf = (l: string | null | undefined) => LEVELS.findIndex(x => x[0] === l);

/** Scrolls to a part of Settings once it is on screen: `set-<at>`, or a Get started row. */
function scrollToPart(at: string) {
  let n = 0;
  const tick = () => {
    const el = document.getElementById("set-" + at) || document.getElementById(at);
    if (el) { el.scrollIntoView({ block: "start" }); return; }
    if (++n < 20) setTimeout(tick, 100);
  };
  setTimeout(tick, 30);
}

export function Settings() {
  const [place, setPlace] = useState(() => placeOf(location.hash));
  const sec = place.s;
  useEffect(() => { const f = () => setPlace(placeOf(location.hash)); window.addEventListener("hashchange", f); return () => window.removeEventListener("hashchange", f); }, []);
  useEffect(() => { if (place.at) scrollToPart(place.at); }, [place.s, place.at]);
  const pick = (k: Section, at?: string) => {
    setPlace({ s: k, at: at || null });
    history.replaceState(null, "", "#" + settingsHash(k, at));
    if (!at) window.scrollTo(0, 0); else scrollToPart(at);
  };
  const parts = PARTS[sec] || [];
  return (
    <section className="view" aria-label="Settings">
      <div className="set">
        <nav aria-label="Settings sections">
          {SECTIONS.map(([k, label]) => (
            <div key={k} className="setnav">
              <button aria-current={sec === k ? "true" : undefined} onClick={() => pick(k)}>{label}</button>
              {sec === k && parts.length ? <ul className="parts" aria-label={label + " parts"}>{parts.map(([at, l]) => <li key={at}><a href={"#" + settingsHash(k, at)} aria-current={place.at === at ? "true" : undefined} onClick={e => { e.preventDefault(); pick(k, at); }}>{l}</a></li>)}</ul> : null}
            </div>
          ))}
        </nav>
        <div className="setbody">
          <label className="setjump">
            <span>Go to</span>
            <select aria-label="Go to a part of Settings" value={sec + "|" + (place.at || "")} onChange={e => { const [k, at] = e.target.value.split("|"); pick(k as Section, at || undefined); }}>
              {SECTIONS.map(([k, label]) => [
                <option key={k} value={k + "|"}>{label}</option>,
                ...(PARTS[k] || []).map(([at, l]) => <option key={k + at} value={k + "|" + at}>{"\u00a0\u00a0" + l}</option>),
              ])}
            </select>
          </label>
          {sec === "auto" || sec === "files" || sec === "start" ? <div className="pstick"><DraftCard /><LastSaved /></div> : null}
          {sec === "start" ? <GetStarted at={place.at} /> : sec === "auto" ? <Autopilot /> : sec === "files" ? <FilesSection /> : sec === "repos" ? <Repos /> : sec === "rescues" ? <RescuesSection /> : <FloorSection />}
        </div>
      </div>
    </section>
  );
}

// ------------------------------------------------------------------ Autopilot

function Pips({ level, kind }: { level: string | null | undefined; kind: string }) {
  const r = rankOf(level);
  const label = `${kind}: ${level == null ? "no level" : level}`;
  return (
    <span className="pips" data-l={r < 0 ? undefined : r} role="img" aria-label={label} title={label}>
      {LEVELS.map(([l], i) => <i key={l} className={(r > 0 ? i <= r : i === 0 && r === 0) ? "on" : undefined} />)}
    </span>
  );
}

/** The lane layer of a trace in words: the lane, its light, the switch and what it did. */
export function laneWords(x: TraceLayer): string {
  if (!x.lane) return x.why || "no lane";
  const parts = [`lane ${x.lane} is ${x.light || "lit"}`];
  // Forced Lit: the reason of its one hold, or how many hold it (the trace lists them).
  const holds = holdsOf(x.holds);
  if (holds.length) parts.push(holds.length === 1 ? "forced Lit: " + holds[0]!.reason : `forced Lit by ${holds.length} holds`);
  // Lit for a reason of its own and no hold to show: outside the lane's band, or herd could
  // not read the item's holds.
  else if (x.band) parts.push(x.band);
  else if (x.why) parts.push(x.why);
  if (x.grant) parts.push("switch " + x.grant);
  if (x.ignored) parts.push("ignored: " + x.ignored);
  if (x.none) parts.push("it does not raise this kind");
  if (x.gives) parts.push(`it gives ${x.gives}, and the level was ${x.level} already`);
  return parts.join(" · ");
}

function TraceList({ t }: { t: Trace | undefined }) {
  if (!t || t.loading) return <p className="stamp">Reading the trace.</p>;
  if (t.error || !t.data) return <p className="why">{t.error || "No trace."}</p>;
  const list: TraceLayer[] = t.data.trace || [];
  const what = (x: TraceLayer) => x.layer === "lane" ? laneWords(x) : x.layer === "shadow" ? shadowLayerWords(x) : x.why || (x.file ? x.file + (x.acknowledged ? ", acknowledged" : ", waiting for your approval") : x.grant ? "grant " + x.grant : x.layer === "pause" ? (x.paused ? "herd is paused" : "not paused") : x.none ? "none live" : "");
  return (
    <div className="trace">
      <ol>{list.map((x, i) => { const lv = x.layer === "shadow" ? undefined : x.level; return <li key={i}><b>{x.layer}</b><span className={"lvl" + (lv ? " l-" + lv : "")}>{lv || (x.layer === "pause" ? (x.paused ? "paused" : "—") : "—")}</span><small>{what(x)}</small></li>; })}</ol>
      <p className="why">Result: {t.data.level || "no level"}{t.data.class ? ` · ${t.data.class} kind` : ""}</p>
    </div>
  );
}

/** A kind's row's second line: its level in policy.toml, the level now when a grant or a cap
 * changes it, and the cap its trace names. */
export function levelLine(set: string, t: Trace | undefined): string {
  const tr = (t && t.data && t.data.trace) || [];
  const now = t && t.data ? t.data.level : undefined;
  const cap = tr.find(x => x.layer === "cap");
  const grant = tr.find(x => x.layer === "grants" && !x.none);
  const parts = [set];
  if (now && now !== set) parts.push(`now ${now}${grant && grant.level === now ? " through a grant" : cap ? " under a cap" : ""}`);
  if (cap && cap.why) parts.push("cap: " + cap.why);
  return parts.join(" · ");
}

function Levels({ p }: { p: Policy }) {
  const traces = usePolicy().traces;
  const pf = P.useFile("policy.toml").data;
  const info = (k: string): KindInfo | undefined => (pf && pf.kinds ? pf.kinds.find(x => x.kind === k) : undefined);
  const [open, setOpen] = useState<Set<string>>(new Set());
  const kinds = Object.keys(p.levels).sort();
  // Every kind's trace once: its level now and its caps.
  useEffect(() => { void loadTraces(kinds); }, [kinds.join(",")]);
  return (
    <div className="card levels">
      {p.paused ? <p className="why paused">herd is paused: nothing runs at any level until you resume.</p> : null}
      <div className="scale" aria-hidden="true">{LEVELS.map(([l, w]) => <span key={l} title={l}>{w}</span>)}</div>
      {kinds.map(k => {
        const t = traces.get(k);
        const now = t && t.data ? t.data.level : undefined;
        const set = p.levels[k];
        const isOpen = open.has(k);
        return (
          <div key={k} className={"lv" + (isOpen ? " open" : "")}>
            <button className="k" aria-expanded={isOpen} onClick={() => { const n = new Set(open); if (n.has(k)) n.delete(k); else n.add(k); setOpen(n); }}>
              <span className="tw" aria-hidden="true">{isOpen ? "▾" : "▸"}</span>{k}
            </button>
            <Pips level={now ?? set} kind={k} />
            <div className="d">{levelLine(set ?? "no level", t)}</div>
            {(() => {
              const ki = info(k);
              if (!ki || !pf) return null;
              const mine = setLevel(pf.doc, ki);
              const words = [mine.written ? null : "the compiled default", "ceiling " + ki.max, pf.approved_doc && setLevel(pf.approved_doc, ki).level !== mine.level ? `approved: ${setLevel(pf.approved_doc, ki).level}, yours waits for your approval` : null].filter(Boolean).join(" · ");
              return <div className="lvset"><span>policy.toml</span><LevelPick value={mine.level} k={ki} label={`Level of ${k} in policy.toml`} disabled={!pf.doc} onPick={v => void P.propose("policy.toml", ["levels", k], v, `${k} to ${v}`)} /><span>{words}</span></div>;
            })()}
            {isOpen ? <TraceList t={t} /> : null}
          </div>
        );
      })}
    </div>
  );
}

/** What the away card says while no away window is open. Another live grant (a lane's switch,
 * say) still raises its kinds, so then the card does not say every kind runs at its level
 * from policy.toml. */
export function noAwayText(liveGrants: number): string {
  return liveGrants ? "No away window is open. The grants below are live until they end or you revoke them." : "No away window is open: every kind runs at its level from policy.toml.";
}

/** The away window: open (its end, End now) or a form to start one; every live grant with
 * Revoke. grant.create is checked by herdd against [away]; the board only fills the params. */
function AwayCard({ p, now }: { p: Policy | null; now: number }) {
  const busy = S.useStore(s => s.busy);
  const away = p ? p.away : undefined;
  const [until, setUntil] = useState(() => defaultUntil(away, now));
  const [newWork, setNewWork] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  if (!p) return <div className="card grants"><p className="stamp">Reading herd's policy.</p></div>;
  const grants = p.grants || [];
  const live = grants.filter(g => g.origin === "away");
  const end = live.map(g => g.expires_at || "").sort().pop();
  const start = async () => {
    let params;
    try { params = awayParams(until, newWork, away, Date.now()); } catch (e) { setErr(e instanceof Error ? e.message : String(e)); return; }
    setErr(null);
    await awayStart(params);
  };
  return (
    <div className="card grants" id="away-card">
      {live.length ? (
        <div className="awayon">
          <p><b>Away until {hhmm(end)}.</b> The kinds below run on their own until then; everything else still waits for you.</p>
          <button className="btn you" id="away-end" disabled={busy.has("away:end")} onClick={() => void revoke(null)}>End now</button>
        </div>
      ) : <p className="empty">{noAwayText(grants.length)}</p>}
      {grants.length ? <h3 className="sub">Live grants</h3> : null}
      {grants.map(g => (
        <div key={g.id} className="grant" data-grant={g.id}>
          <span className="kinds">{(g.kinds || []).map(kindWords).join(", ") || "every kind"}</span>
          <span className={"lvl l-" + g.level}>{g.level}</span>
          <small>{[g.origin === "away" ? "away window" : g.origin === "lane" && g.lane ? `lane ${g.lane} is ${g.light || "switched"}` : g.origin, g.plan ? "plan " + g.plan : null, g.repo ? "repo " + g.repo : null, g.expires_at ? "until " + hhmm(g.expires_at) + " (" + ageText(Date.parse(g.expires_at) - now) + " left)" : null].filter(Boolean).join(" · ") || "all plans and repositories"}</small>
          <button className="btn" disabled={busy.has("revoke:" + g.id)} title="End this grant now" onClick={() => void revoke(g.id)}>Revoke</button>
        </div>
      ))}
      {!away ? <p className="why">An away window needs an approved profile.</p> : live.length ? null : (
        <form className="awayform" id="away-form" onSubmit={e => { e.preventDefault(); void start(); }}>
          <p className="sub">While you are away these run on their own, without your approve:</p>
          <p className="kindlist">{awayKinds(away, newWork).map(k => <span key={k} className="chip" title={k}>{kindWords(k)}</span>)}</p>
          <label>Until <input type="time" id="away-until" value={until} aria-label="Until" onChange={e => setUntil(e.target.value)} /></label>
          {(away.new_work || []).length ? (
            <label className="tick"><input type="checkbox" id="away-new-work" checked={newWork} onChange={e => setNewWork(e.target.checked)} /> also start new work ({away.new_work.map(kindWords).join(", ")})</label>
          ) : null}
          <div><button className="btn pri" type="submit" id="away-start" disabled={busy.has("away")}>{busy.has("away") ? "Starting" : "Start away window"}</button></div>
          {err ? <p className="why bad">{err}</p> : null}
          <p className="why">At most {away.max_hours} hours. Caps, the deny list and pause still apply. End it any time.</p>
        </form>
      )}
    </div>
  );
}

/** Sets lights (lane.switch): done at once, since the owner's click on the board is the
 * approval. The toast says what herd set, with the ends herdd gave. */
async function setLights(key: string, params: KindParams["lane.switch"]) {
  await S.act(key, "lane.switch", params, { done: c => switchedWords(c.result) });
}

/** The most items a lane's row names; the rest are counted. */
const ROW_ITEMS = 5;

/** The switchboard: the lanes of policy.toml, each with its light, a Lit, Dim, Dark switch,
 * what each position raises, the items in it, its schedule with Skip, and a later start that
 * waits; above them the presets. Dim and dark last until the time set here, or a preset's own
 * length, and never past a lane's max_hours; with From they start later. Lit ends a lane's
 * switch, and its later start, at once. */
function LanesCard({ p, lanes, now }: { p: Policy; lanes: Lane[]; now: number }) {
  useLoad("items");
  const busy = S.useStore(s => s.busy);
  const items = useWork(s => s.items.data);
  const [until, setUntil] = useState(() => defaultLaneUntil(lanes, now));
  const [from, setFrom] = useState("");
  const [err, setErr] = useState<string | null>(null);
  const go = async (key: string, lights: Record<string, Light>, preset?: PresetName) => {
    let params;
    const own = !!preset && !!presetLengthWords(p, preset);
    try { params = switchParams(lights, until, Date.now(), preset, from, own); } catch (e) { setErr(e instanceof Error ? e.message : String(e)); return; }
    setErr(null);
    await setLights(key, params);
  };
  const skip = (lane: string) => void S.act("lane-skip:" + lane, "lane.skip", { lane }, { done: c => skippedWords(c.result) });
  // Lit ends the switch now, and the schedule would open the lane again at its next opening:
  // Lit, skip next does both, one command after the other, each at once. The skip goes first:
  // after Lit no switch of the owner's stands, so an opening between the two would open.
  const litSkip = async (lane: string) => {
    const sk = await S.act("lane-skip:" + lane, "lane.skip", { lane }, { quiet: true });
    if (sk && sk.status === "done") void S.act("lane:" + lane, "lane.switch", { lights: { [lane]: "lit" } }, { done: () => skippedWords(sk.result) });
  };
  return (
    <div className="card lanes" id="lanes-card">
      <div className="presets" role="group" aria-label="Presets">
        <span className="sub">Presets</span>
        {presetNames(p).map(name => {
          const lights = presetLights(p, name);
          const length = presetLengthWords(p, name);
          return (
            <button key={name} className="btn" id={"preset-" + name} disabled={!lights || busy.has("lanes:" + name)}
              title={lights ? lightsWords(lights) + (length ? " · " + length : "") : `policy.toml has no preset ${name}: write it under [presets] and approve the change`}
              onClick={() => { if (lights) void go("lanes:" + name, lights, name); }}>{presetWord(name)}</button>
          );
        })}
        <span className="sp" />
        <label>From <input type="time" id="lanes-from" value={from} aria-label="Lights from" onChange={e => setFrom(e.target.value)} /></label>
        <label>Until <input type="time" id="lanes-until" value={until} aria-label="Lights until" onChange={e => setUntil(e.target.value)} /></label>
      </div>
      {lanes.map(l => {
        const mine = laneItems(items, l.name);
        return (
          <div key={l.name} className="lanerow" data-lane={l.name} data-light={l.light}>
            <span className="nm">{l.name}</span>
            <small>{coverWords(l)} · {lightWords(l)} · at most {l.max_hours} {l.max_hours === 1 ? "hour" : "hours"}
              {laneSandboxWords(l) ? <span className="nosandbox" title="policy.toml says sandbox = false: while the lane is dim or dark its sessions start as a Lit lane's do, without their sandbox. A session that started in its sandbox stays in it."> · {laneSandboxWords(l)}</span> : null}
              <span className="raises"><br />Dim raises {raisesWords(l, "dim")}; Dark raises {raisesWords(l, "dark")}.</span>
              <span className="laneitems"><br />{mine.length ? <>{mine.length === 1 ? "1 item: " : `${mine.length} items: `}{mine.slice(0, ROW_ITEMS).map((i, n) => <span key={i.id}>{n ? ", " : ""}<a href={"#plans&item=" + i.id}>{i.id}</a></span>)}{mine.length > ROW_ITEMS ? ` and ${mine.length - ROW_ITEMS} more` : ""}</> : items ? "No open item in this lane." : "Reading its items."}</span>
              {l.schedule ? <span className="schedule"><br />Schedule: {scheduleWords(l.schedule)}{nextOpeningWords(l.schedule) ? " · " + nextOpeningWords(l.schedule) : ""}</span> : null}
              {l.start ? <span className="start"><br />Later start: {startWords(l.start)}</span> : null}
              {l.grade ? <span className="grade" data-standing={l.grade.standing} title={l.grade.why}><br />{gradeWords(l.grade)}</span> : null}
              {l.shadow ? <span className="shadow"><br />{shadowWords(l.shadow)}</span> : null}</small>
            <span className="seg" role="radiogroup" aria-label={`Light of lane ${l.name}`}>
              {LIGHTS.map(v => (
                <button key={v} type="button" role="radio" aria-checked={l.light === v} className={l.light === v ? "on" : undefined}
                  disabled={!canTake(l, v) || busy.has("lane:" + l.name)}
                  title={!canTake(l, v) ? `lane ${l.name} has no ${v} table in policy.toml` : v === "lit" ? "End this lane's switch, and its later start, now" : `Raise ${raisesWords(l, v)} for this lane's items ${from ? "from " + from + " " : ""}until ${until}`}
                  onClick={() => { if (v !== "lit" || l.light !== "lit" || l.start) void go("lane:" + l.name, { [l.name]: v }); }}>{LIGHT_WORDS[v]}</button>
              ))}
            </span>
            {l.schedule && l.schedule.next ? <button className="btn" id={"skip-" + l.name} disabled={busy.has("lane-skip:" + l.name)} title={`The opening at ${hhmm(l.schedule.next)} doesn't happen`} onClick={() => skip(l.name)}>Skip next</button> : null}
            {litSkipOffered(l) && l.schedule && l.schedule.next ? <button className="btn" id={"litskip-" + l.name} disabled={busy.has("lane:" + l.name) || busy.has("lane-skip:" + l.name)} title={`End this lane's switch now, and the opening at ${hhmm(l.schedule.next)} doesn't happen: Lit alone leaves it to open`} onClick={() => void litSkip(l.name)}>Lit, skip next</button> : null}
          </div>
        );
      })}
      {err ? <p className="why bad">{err}</p> : null}
      <p className="why">Dim and dark last until the time above, or a preset's own length, and never longer than the lane's own hours. With From they start then, once; leave it empty to start now. Lit ends a lane's switch and its later start at once. Today turns every lane Lit. A schedule opens its lane by itself and tells you each time, unless the lane has a switch of yours then: yours stands. Lit doesn't stop the next opening; Skip next skips it, and Lit, skip next does both. Nothing opens while herd is paused. Caps, the deny list, pause, hard stops and items forced Lit still hold.{p.grades ? ` Lanes are graded over their last ${p.grades.window} runs: a lane below the bar is set Lit by herd, and one that meets it gets a card. Only you set a light darker.` : ""}</p>
    </div>
  );
}

/** herd's supervisor: Off, On call, On shift, and today's meter from board.get. Off and a mode
 * below the current one tighten; a higher mode is the owner's own click. All apply at once. */
function SupervisorCard({ sup }: { sup: BoardSupervisor | undefined }) {
  const busy = S.useStore(s => s.busy);
  const mode = sup ? sup.mode : "off";
  const configured = !!(sup && sup.configured);
  const [len, setLen] = useState("");
  const set = (m: "off" | "on_call" | "on_shift") => {
    if (m === mode) return;
    const until = supervisorUntil(len, mode, m, Date.now());
    void S.act("supervisor", "supervisor.mode", until ? { mode: m, until } : { mode: m });
  };
  const MODES: ["off" | "on_call" | "on_shift", string, string][] = [
    ["off", "Off", "herd doesn't wake it"],
    ["on_call", "On call", configured ? "woken by a question, a breaker, idle ready work or a long-waiting PR; posts cards only" : "add [supervisor] to rules.toml and approve it first"],
    ["on_shift", "On shift", configured ? "also starts ready work, stops or restarts a session, nudges a worker or holds an item Lit, within your levels" : "add [supervisor] to rules.toml and approve it first"],
  ];
  return (
    <div className="card lanes supcard" id="supervisor-card">
      <div className="lanerow" data-light={mode === "on_shift" ? "dark" : mode === "on_call" ? "dim" : "lit"}>
        <span className="nm">Supervisor</span>
        <small>{sup ? supervisorWords(sup) : "supervisor off, none set up in rules.toml"}</small>
        <span className="seg" role="radiogroup" aria-label="Supervisor mode">
          {MODES.map(([m, label, title]) => (
            <button key={m} type="button" role="radio" aria-checked={mode === m} className={mode === m ? "on" : undefined} title={title}
              disabled={(m !== "off" && !configured) || busy.has("supervisor")}
              onClick={() => set(m)}>{label}</button>
          ))}
        </span>
        <label className="suplen">For <select id="supervisor-for" value={len} aria-label="How long a switch up lasts" title="A switch up with an end: then herd puts the supervisor back in the mode it has now" onChange={e => setLen(e.target.value)}>
          {SUP_LENGTHS.map(([v, l]) => <option key={v} value={v}>{l}</option>)}
        </select></label>
      </div>
      {configured ? null : <div className="pad grid8"><p className="empty">No supervisor is set up. It is a program of yours, such as claude -p with a small model, that herd wakes when something may need you: it stays quiet, notes a line in the digest, posts a card, or on shift acts within your levels.</p><div className="acts"><a className="btn pri" href={"#" + settingsHash("start", "setup-supervisor")}>Set up the supervisor</a></div></div>}
      <p className="why">Each wake makes one decision: stay silent, add a line to today's digest, post a card for you, or act. On call an act is a card with one herd command for you to run. On shift herd files it for the supervisor, within your levels: starting a ready item, stopping or restarting a session, nudging a worker or holding an item Lit, never a merge, an approval or anything that loosens. What ran without you is on Home, with an undo where there is one, and when you come back one card sums up the shift. Off applies at once. For gives a switch up an end: then herd puts the supervisor back in the mode it has now. A switch down takes no end.{sup && sup.budget_usd != null ? ` Its budget is $${sup.budget_usd.toFixed(2)} or ${sup.max_wakes} wakes a day; past it, it sleeps until midnight, and on shift it goes back on call.` : ""}{sup && sup.max_tells != null ? ` It puts at most ${plural(sup.max_tells, "card")} in front of you in any hour; past that its wakes wait.` : ""}</p>
    </div>
  );
}

const HAND_BACK: [HandBackParked, string][] = [
  ["cards", "each comes back as a card that waits for your click"],
  ["type", "each runs at its level, typed after your note"],
  ["drop", "nothing comes back: your note is all the session gets"],
];

/** policy.toml [hand_back] parked as herd runs it now. The Hand back select under Reviews and cleanup changes it:
 * `type` waits for your approval, `cards` and `drop` apply at once. */
function HandBackCard({ p }: { p: Policy | null }) {
  if (!p) return <div className="card"><p className="stamp">Reading herd's policy.</p></div>;
  const now = (p.hand_back && p.hand_back.parked) || "cards";
  return (
    <div className="card handback pad grid8">
      {HAND_BACK.map(([v, says]) => (
        <p key={v} className={v === now ? "" : "why"}><span className={"stpill " + (v === now ? "r" : "")}>{v}</span> {says}{v === now ? " (now)" : ""}</p>
      ))}
      <p className="why">{handBackWords(now)} Your note is always typed first. Change it with the Hand back select under Reviews and cleanup: <span className="mono">type</span> waits for your approval, <span className="mono">cards</span> and <span className="mono">drop</span> apply at once.</p>
    </div>
  );
}

/** How long a switch of the supervisor up lasts: no end, or hours. */
export const SUP_LENGTHS: [string, string][] = [["", "no end"], ["1", "1 hour"], ["2", "2 hours"], ["4", "4 hours"], ["8", "8 hours"], ["12", "12 hours"], ["24", "1 day"]];
const SUP_RANK: Record<string, number> = { off: 0, on_call: 1, on_shift: 2 };
/** The `until` of a supervisor.mode: only a switch to a higher mode takes an end (herd refuses
 * one with a lower mode or off), `hours` from now. */
export function supervisorUntil(hours: string, from: string, to: string, now: number): string | undefined {
  const h = Number(hours);
  if (!hours || !(h > 0) || (SUP_RANK[to] ?? 0) <= (SUP_RANK[from] ?? 0)) return undefined;
  return new Date(now + h * 3600000).toISOString();
}

function Autopilot() {
  const pol = usePolicy();
  const p = pol.data;
  const board = S.useStore(s => s.board.data);
  const paused = p ? p.paused : !!(board && board.paused);
  const acks = p ? [...new Set(p.pending.map(x => x.command).filter((x): x is string => !!x))] : [];
  const pfile = P.useFile("policy.toml").data;
  const now = Date.now();
  return (
    <div className="stack">
      <section aria-label="Pause" id="set-pause">
        <h2 className="h">Pause <small>{paused ? "nothing acts while herd is paused; approvals wait" : "pausing stops every act at once; approvals wait until you resume"}</small></h2>
        <div className="card pausecard">
          <span className={"stpill " + (paused ? "p" : "r")}>{paused ? "paused" : "running"}</span>
          <PauseControl compact />
          {paused && p && p.pause_reason ? <p className="why">Reason: {p.pause_reason}</p> : null}
          {paused ? <p className="why">Resuming approves nothing. Held commands stay waiting.</p> : null}
        </div>
      </section>
      <section aria-label="What herd may do alone" id="set-levels">
        <h2 className="h">What herd may do alone <small>from policy.toml: pick a level, see what it does, then save; a higher level waits for your approval</small><a href="#activity">see what it did</a></h2>
        {pol.error && !p ? <p className="line bad">{pol.error}</p> : null}
        {p ? <Levels p={p} /> : <p className="stamp">Reading herd's levels.</p>}
        <div className="card legend">
          {LEVELS.map(([l, w, d], i) => <div key={l}><span className="pips" data-l={i}><i className="on" /></span><b>{w}</b>{w !== l ? <small>{l}</small> : null}<span>{d}</span></div>)}
        </div>
      </section>
      <section aria-label="Lanes" id="set-lanes">
        <h2 className="h">Lanes <small>turn the lights down where herd may do more on its own, from policy.toml [[lane]]</small></h2>
        {p && p.lanes && p.lanes.length ? <LanesCard p={p} lanes={p.lanes} now={now} />
          : <div className="card"><div className="pad grid8">
            <p className="empty">{p ? "No lane is switched on yet." : "Reading herd's lanes."} A lane groups items by repository, plan or kind; switching it Dim or Dark here lets herd do more of their work by itself, until a time you pick. Presets, schedules and Lit, skip next show here once you have one.</p>
            <div className="acts"><a className="btn pri" href={"#" + settingsHash("start", "setup-lane")}>Add a lane</a><a className="btn ghost" href={"#" + settingsHash("auto", "lane-tables")}>Lane tables</a></div>
            {pfile && lanesOfDoc(pfile.doc).length ? <p className="why">Your new lane waits for your approval below; it shows here once approved.</p> : null}
          </div></div>}
      </section>
      <section aria-label="Lane tables" id="set-lane-tables">
        <h2 className="h">Lane tables <small>what each lane's dim and dark lights may raise, from policy.toml [[lane]]</small></h2>
        {pfile ? <LaneTablesCard doc={pfile.doc} kinds={pfile.kinds || []} /> : <p className="stamp">Reading policy.toml.</p>}
      </section>
      <section aria-label="Merging" id="set-merging">
        <h2 className="h">Merging <small>where herd may merge a pull request, from policy.toml [merge]</small></h2>
        {pfile ? <MergeCard doc={pfile.doc} /> : <p className="stamp">Reading policy.toml.</p>}
      </section>
      <section aria-label="Who merges by itself" id="set-who-merges">
        <h2 className="h">Who merges by itself <small>where herd may merge without your click: [levels] pr.merge, each lane's dim and dark tables and the [grades] audit, as approved</small></h2>
        {p ? <MergeWhoCard p={p} doc={pfile ? pfile.approved_doc : null} /> : <p className="stamp">Reading herd's levels.</p>}
      </section>
      <section aria-label="Reviews and cleanup" id="set-reviews">
        <h2 className="h">Reviews and cleanup <small>work herd does by itself while its table is in policy.toml</small></h2>
        {pfile ? <SwitchesCard doc={pfile.doc} approved={pfile.approved_doc} /> : <p className="stamp">Reading policy.toml.</p>}
      </section>
      <section aria-label="Notices" id="set-notices">
        <h2 className="h">Notices <small>a program of yours each notice goes to, from profile.toml [notices]</small></h2>
        <NoticesCard />
      </section>
      <section aria-label="Supervisor" id="set-supervisor">
        <h2 className="h">Supervisor <small>a program in rules.toml herd wakes when something may need you</small></h2>
        <SupervisorCard sup={board ? board.supervisor : undefined} />
      </section>
      <section aria-label="Away window and grants" id="set-away">
        <h2 className="h">Away window <small>while you are away, the kinds policy.toml [away] lists run on their own</small></h2>
        <AwayCard p={p} now={now} />
      </section>
      <section aria-label="Hand back" id="set-hand-back">
        <h2 className="h">Hand back <small>what herd does with what it parked while you held a session, from policy.toml [hand_back]; change it under Reviews and cleanup above</small></h2>
        <HandBackCard p={p} />
      </section>
      <section aria-label="Profile changes waiting" id="set-pending">
        <h2 className="h">Profile changes waiting</h2>
        <div className="card pending">
          {acks.length ? acks.map(id => <PendingAck key={id} id={id} />)
            : p && p.pending.length ? p.pending.map(x => <p key={x.file} className="mono">{x.file}</p>)
              : <p className="empty">No profile files wait for you.</p>}
        </div>
      </section>
    </div>
  );
}

// ------------------------------------------------------------------ Repositories

const ownerOf = (repo: string) => (repo.includes("/") ? repo.split("/")[0]! : "");
/** The repositories grouped by owner, bare names last (the current board's groupRepos). */
export function groupRepos(repos: SettingsRepo[]): { owner: string; list: SettingsRepo[] }[] {
  const g = new Map<string, SettingsRepo[]>();
  for (const r of repos) { const o = ownerOf(r.repo); if (!g.has(o)) g.set(o, []); g.get(o)!.push(r); }
  return [...g.entries()].sort(([a], [b]) => Number(!a) - Number(!b) || a.localeCompare(b)).map(([owner, list]) => ({ owner, list: list.slice().sort((a, b) => a.repo.localeCompare(b.repo)) }));
}
/** The hidden list after showing or hiding `repos`. */
export function withShown(hidden: string[], repos: string[], shown: boolean): string[] {
  const out = new Set(hidden);
  for (const r of repos) { if (shown) out.delete(r); else out.add(r); }
  return [...out].sort();
}

function Repos() {
  const e = S.useStore(s => s.settings);
  const [busy, setBusy] = useState(false);
  const d = e.data;
  const repos = ((d && d.repos) || []) as SettingsRepo[];
  const hidden = (d && d.hidden) || [];
  const save = async (list: string[]) => {
    setBusy(true);
    try {
      await api.call("settings.set", { hidden: list });
      await S.load("settings");
      S.toast(list.length ? `This computer hides ${list.length} ${list.length === 1 ? "repository" : "repositories"}.` : "This computer shows every repository.");
    } catch (x) {
      S.toast("Settings were not saved: " + (x instanceof Error ? x.message : String(x)));
    } finally { setBusy(false); }
  };
  const shownN = repos.filter(r => r.shown).length;
  return (
    <div className="stack">
      <section aria-label="Repositories">
        <h2 className="h">Repositories shown on the board <small>{d ? `this computer · ${shownN} of ${repos.length} shown` : "this computer"}</small></h2>
        <p className="why">On this computer the board leaves a hidden repository's items, rows and PRs out of what it lists and counts. Sessions stay on the Floor, since a session is not tied to one repository. herd saves the list in {(d && d.file) || "state/board-settings.json"} under its home on this computer, so another machine keeps its own.</p>
        {e.error ? <p className="line bad">{e.error.message}</p> : null}
        {!d ? <p className="stamp">Reading the settings.</p>
          : !repos.length ? <div className="card"><p className="empty pad">No repositories yet. An item names its repository when a planner creates it or a worker sets it.</p></div>
            : groupRepos(repos).map(g => {
              const on = g.list.filter(r => r.shown).length;
              const names = g.list.map(r => r.repo);
              return (
                <div key={g.owner || "~"} className="card repos" aria-label={g.owner || "Repositories without an owner"} role="group">
                  <div className="rgh">
                    <b>{g.owner || "no owner"}</b><small>{on} of {g.list.length} shown</small>
                    <span className="sp" />
                    <button className="btn" disabled={busy || on === g.list.length} onClick={() => void save(withShown(hidden, names, true))}>Show all</button>
                    <button className="btn" disabled={busy || on === 0} onClick={() => void save(withShown(hidden, names, false))}>Hide all</button>
                  </div>
                  {g.list.map(r => (
                    <div key={r.repo} className={"repo" + (r.shown ? "" : " off")}>
                      <button className="tog" role="switch" aria-checked={r.shown} aria-label={(r.shown ? "Hide " : "Show ") + r.repo} disabled={busy} onClick={() => void save(withShown(hidden, [r.repo], !r.shown))} />
                      <span className="nm">{r.repo}</span>
                      <small>{r.items ? `${r.items} ${r.items === 1 ? "item" : "items"}, ${r.open} open` : "no items now"}{r.shown ? "" : " · hidden"}</small>
                    </div>
                  ))}
                </div>
              );
            })}
      </section>
    </div>
  );
}

// ------------------------------------------------------------------ Floor and panes

const CHIP_WORDS: Record<string, string> = { need: "Needs me", mine: "Mine, not herd's", close: "Safe to close" };
const GROUP_WORDS: Record<string, string> = { tab: "by workspace › tab", plan: "by plan", state: "by state", none: "no grouping" };
const SORT_WORDS: Record<string, string> = { need: "needs me first", quiet: "quiet longest", name: "by name", pane: "pane order", mine: "my order" };

function FloorSection() {
  const prefs = S.useStore(s => s.floor);
  const loaded = S.useStore(s => !!s.settings.data);
  const pol = usePolicy();
  const group = prefs.group || "tab", sort = prefs.sort || "need", layout = prefs.layout || "tiles";
  const closeDone = pol.data ? pol.data.levels["close.done"] : null;
  const board = S.useStore(s => s.board.data);
  const chipWords = (c: string | null) => {
    if (!c || c === "all") return "Everything";
    if (c.startsWith("plan:")) { const p = board && board.plans.find(x => x.id === c.slice(5)); return "plan " + ((p && p.title) || c.slice(5)); }
    return CHIP_WORDS[c] || c;
  };
  const viewWords = (v: (typeof prefs.views)[number]) => [chipWords(v.chip), v.q ? `filter "${v.q}"` : null, GROUP_WORDS[v.group] || v.group, SORT_WORDS[v.sort] || v.sort, v.layout].filter(Boolean).join(" · ");
  return (
    <div className="stack">
      <section aria-label="Floor and panes" id="set-floor-prefs">
        <h2 className="h">Floor and panes <small>this computer's, kept by herd {loaded ? "" : "(reading)"}</small></h2>
        <div className="card">
          <div className="repo"><span className="nm">Grouping</span><small><select aria-label="Grouping" value={group} onChange={e => S.setGroup(e.target.value as Group)}>
            <option value="tab">Workspace › tab</option><option value="plan">Plan</option><option value="state">State</option><option value="none">None</option>
          </select></small></div>
          <div className="repo"><span className="nm">Sort</span><small><select aria-label="Sort" value={sort} onChange={e => S.setSort(e.target.value as Sort)}>
            <option value="need">Needs me first</option><option value="quiet">Quiet longest</option><option value="name">Name</option><option value="pane">Pane order</option><option value="mine">My order</option>
          </select></small></div>
          <div className="repo"><span className="nm">Layout</span><small><select aria-label="Layout" value={layout} onChange={e => S.setLayout(e.target.value as FloorLayoutKind)}>
            <option value="tiles">Tiles</option><option value="rows">Rows</option><option value="map">Map (herdr's splits)</option>
          </select></small></div>
          <div className="repo"><span className="nm">Pinned tiles</span><small>{prefs.pins.length ? `${prefs.pins.length} pinned` : "none"}</small></div>
          <div className="repo"><span className="nm">Close a worker's pane when its PR merges</span><small>follows close.done in Autopilot{closeDone ? ` (${closeDone})` : ""}</small></div>
        </div>
      </section>
      <section aria-label="Tidy herd's panes" id="set-tidy">
        <h2 className="h">Tidy herd's panes <small>one tab per plan in herdr, as herd layout tidy does</small></h2>
        <TidyCard />
      </section>
      <section aria-label="Saved views" id="set-views">
        <h2 className="h">Saved views <small>{prefs.views.length} of 30 · saved from the Floor's chip row</small></h2>
        <div className="card">
          {prefs.views.length ? prefs.views.map(v => (
            <div key={v.name} className="repo view">
              <span className="nm">{v.name}</span>
              <small>{viewWords(v)}</small>
              <button className="btn ghost" aria-label={`Delete the view ${v.name}`} onClick={() => { S.dropView(v.name); S.toast(`Deleted the view ${v.name}.`); }}>Delete</button>
            </div>
          )) : <p className="empty pad">No saved views. On the Floor, pick a chip, a grouping and a sort, then Save this view.</p>}
        </div>
      </section>
    </div>
  );
}
