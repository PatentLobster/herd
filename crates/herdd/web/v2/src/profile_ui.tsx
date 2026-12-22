// Settings' profile editing: the change on screen with herdd's dry run (what applies at once,
// what waits), the pending approval with the existing Approve, the editable cards (lane
// tables, [merge], [reviews] and [cleanup], [hand_back], [notices]) and the Profile files
// editor. Each change is checked by herdd and shown before Save; a loosening still waits for
// the owner's Approve after it is saved.

import { useEffect, useRef, useState } from "react";
import * as A from "./attn";
import { diffClass, needsConfirm, plural } from "./attention";
import { cmdHref } from "./bits";
import { addableKinds, argvText, autoMerge, autoMergeWords, changeTag, changesWords, changeWords, DAYS, errorWords, isRepo, lanesOf, levelChoices, lineNumbers, lineStart, mergeOf, outcomeWords, ownApplied, ownView, scheduleValue, splitArgv, splitAck, withRepo, type CheckResult, type Doc, type DocLane, type FileError, type KindInfo } from "./profile_edit";
import * as P from "./profile_store";
import { LaneForm } from "./setup";
import type { AckDiffAnswer, CmdFull } from "./types";

function Diff({ text, label }: { text: string; label: string }) {
  const lines = text.replace(/\n$/, "").split("\n");
  return <div className="diff" aria-label={label}>{lines.map((l, i) => <div key={i} className={diffClass(l, true)}>{l || " "}</div>)}</div>;
}

function Errors({ list }: { list: FileError[] }) {
  if (!list.length) return null;
  return (
    <div className="callout bad" role="alert"><b>herd would not load this, so nothing is written.</b>
      <ul>{list.map((e, i) => <li key={i}>{errorWords(e)}</li>)}</ul>
    </div>
  );
}

/** What a dry run says: the outcome, each change marked, the diff behind a disclosure. */
export function CheckView({ r }: { r: CheckResult }) {
  const bad = !!(r.errors && r.errors.length);
  return (
    <div className="grid8">
      <Errors list={r.errors || []} />
      {!bad ? <div className={"callout " + (r.waits ? "warn" : "you")}><b>{outcomeWords(r)}</b></div> : null}
      {!bad && r.changes.length ? (
        <ul className="pchanges">
          {r.changes.map((c, i) => <li key={i}><span className={"tagc " + (c.waits ? "warn" : "ok")}>{changeTag(c)}</span><span>{changeWords(c)}</span></li>)}
        </ul>
      ) : null}
      {r.diff ? <details className="pdiff"><summary>Diff against the approved copy</summary><Diff text={r.diff} label={"Diff of " + r.file} />{r.diff_truncated ? <p className="sub">The diff is cut short.</p> : null}</details> : null}
    </div>
  );
}

/** What else waits in the file of a change, which the change didn't make: named apart, never as
 * the owner's. */
export function AlreadyWaiting({ r }: { r: CheckResult }) {
  const w = r.already_waiting;
  if (!w || !w.changes.length) return null;
  const how = !r.yours ? `Your change is to something this waiting change also changes, so herd can't weigh it apart: it waits with it, and one approval covers both.`
    : r.yours.waits ? `One approval covers the whole file: approving your change approves this too.`
      : `It keeps waiting for your approval. Your change applies without it.`;
  return (
    <div className="callout warn" data-already={r.file}>
      <b>Already waiting in {r.file}, not from this change:</b> {changesWords(w.changes)}
      <p className="why">{how}</p>
      {w.diff ? <details className="pdiff"><summary>Its diff</summary><Diff text={w.diff} label={"Diff of what already waits in " + r.file} /></details> : null}
    </div>
  );
}

/** The one change on screen: herdd's dry run of it, then Save or Cancel. With `origin`, only a
 * change asked for there (a Get started row); without, only one asked for nowhere in
 * particular. */
export function DraftCard({ origin }: { origin?: string } = {}) {
  const d = P.useP(s => s.draft);
  const at = useRef<HTMLDivElement>(null);
  const shown = !!d && d.origin === origin;
  useEffect(() => { if (shown && origin && at.current) at.current.scrollIntoView({ block: "nearest", behavior: "smooth" }); }, [shown, d && d.label]);
  if (!d || !shown) return null;
  const bad = !!(d.errors && d.errors.length);
  const own = d.check ? ownView(d.check) : null;
  return (
    <div className="card pedit" id={origin ? undefined : "profile-draft"} data-draft={origin || "settings"} ref={at} role="region" aria-label="Your change">
      <div className="phead"><b>{d.label}</b><span className="mono sub">{d.file}</span></div>
      {d.error ? <p className="line bad">{d.error}</p> : null}
      {own ? <CheckView r={{ ...own, errors: d.errors || own.errors }} /> : d.busy ? <p className="sub">herd is checking the change.</p> : null}
      {d.check && !bad ? <AlreadyWaiting r={d.check} /> : null}
      {!d.check && bad ? <Errors list={d.errors!} /> : null}
      <div className="acts">
        <button className="btn pri" id="profile-save" disabled={d.busy || !d.check || bad || !!d.error} onClick={() => void P.saveDraft()}>{d.busy && d.check ? "Saving" : own && own.waits ? "Save, then approve" : "Save"}</button>
        <button className="btn ghost" onClick={P.cancelDraft}>Cancel</button>
      </div>
      <p className="why">Save writes {d.file} in your profile directory, keeping its comments. {own && own.waits ? "herd keeps running on the approved copy until you approve the change below." : "herd runs on your change as soon as it is saved."}</p>
    </div>
  );
}

/** An ack that waits: its files in words, Approve behind a confirm (cmd.approve, as the
 * review page does), Dismiss and the full review. With `saved` (the save that filed it, and
 * what the owner asked for in it), the owner's own change is named apart from what was already
 * waiting, which that save didn't make. */
export function PendingAck({ id, saved, label }: { id: string; saved?: CheckResult; label?: string }) {
  const c = A.useData<CmdFull>("cmd:" + id).data;
  const de = A.useData<AckDiffAnswer>("diff:" + id);
  const confirm = A.useA(s => s.confirm === "ack:" + id);
  const busy = A.useA(s => s.busy.has("approve:" + id));
  const files = de.data && Array.isArray(de.data.files) ? de.data.files : [];
  const locked = files.some(f => f.matches === false);
  const done = c && c.status !== "suggested" ? c.status : null;
  const sum = (s: string[] | string | null) => (Array.isArray(s) ? s.join("; ") : s || "");
  const split = saved ? splitAck(saved, files) : null;
  return (
    <div className="pack" data-ack={id}>
      <p><b>{done ? (done === "done" || done === "approved" ? "Approved: herd runs on these files now." : `This request is ${done}.`) : `${plural(files.length || 1, "profile file")} ${files.length === 1 ? "waits" : "wait"} for your approval.`}</b></p>
      {!files.length ? (de.loading ? <p className="sub">Reading what it changes.</p> : null)
        : split ? (
          <>
            {split.mine ? <ul className="acklist" data-yours><li><span className="mono">{split.mine}</span><small> · your change: {label || changesWords(ownView(saved!).changes)}</small></li></ul> : null}
            {split.already.length ? (
              <>
                <p className="sub" data-not-yours><b>Already waiting, not from this save:</b></p>
                <ul className="acklist" data-already>{split.already.map(f => <li key={f.file}><span className="mono">{f.file}</span>{f.what ? <small> · {f.what}</small> : null}</li>)}</ul>
              </>
            ) : null}
          </>
        ) : <ul className="acklist">{files.map(f => <li key={f.file}><span className="mono">{f.file}</span>{sum(f.summary) ? <small> · {sum(f.summary)}</small> : null}</li>)}</ul>}
      {done ? null : confirm && c ? (
        <div className="acts">
          <button className="btn you" disabled={busy || locked} onClick={() => void A.approve(c, A.rowKeyOf(id), needsConfirm(c))}>Yes, approve {files.length === 1 ? "it" : "all"}</button>
          <button className="btn ghost" onClick={() => A.setConfirm(null)}>Back</button>
          {split && split.already.length ? <p className="why">Approving installs what is listed as already waiting too: read its diff first.</p> : null}
        </div>
      ) : (
        <div className="acts">
          <button className="btn you" disabled={!c || locked} onClick={() => A.setConfirm("ack:" + id)}>Approve</button>
          <a className="btn" href={cmdHref(id)}>Review the diff</a>
          {c ? <button className="btn ghost" disabled={A.getA().busy.has("dismiss:" + id)} onClick={() => void A.dismiss(c, A.rowKeyOf(id))}>Dismiss</button> : null}
        </div>
      )}
      {locked ? <p className="sub">A file changed again after this request was filed: herd files a new one with the new version.</p> : null}
    </div>
  );
}

/** The ack the last save filed: the approval right where the change was made, until the owner
 * closes it. When the owner's change applied at once and something else still waits, it says so,
 * and names that as not from this save. */
export function LastSaved({ origin }: { origin?: string } = {}) {
  const last = P.useP(s => s.last);
  const from = P.useP(s => s.lastOrigin);
  const label = P.useP(s => s.lastLabel);
  const c = A.useData<CmdFull>(last && last.ack ? "cmd:" + last.ack : null).data;
  if (!last || !last.ack || from !== origin) return null;
  const done = !!c && c.id === last.ack && c.status !== "suggested";
  const applied = ownApplied(last);
  return (
    <div className="card pedit" id={origin ? undefined : "profile-waits"} data-waits={origin || "settings"} data-applied={applied ? "yes" : undefined}>
      <div className="phead"><b>Your change to {last.file}{applied ? " applies now" : done ? "" : " waits for your approval"}</b><button className="btn ghost" aria-label="Close" onClick={P.clearLast}>×</button></div>
      {applied ? <p className="why">herd runs on your change now. What is below was already waiting before this save and still waits for your approval.</p> : null}
      <PendingAck id={last.ack} saved={last} label={label} />
    </div>
  );
}

/** A level select for one kind: up to its ceiling, click and auto only in a lane. */
export function LevelPick({ value, k, lane, label, onPick, disabled }: { value: string; k: KindInfo | undefined; lane?: boolean; label: string; onPick: (v: string) => void; disabled?: boolean }) {
  const choices = levelChoices(k ? k.max : "auto", lane);
  const list = choices.includes(value) ? choices : [value, ...choices];
  return (
    <select className="lvpick" aria-label={label} value={value} disabled={disabled} onChange={e => onPick(e.target.value)}>
      {list.map(l => <option key={l} value={l}>{l}</option>)}
    </select>
  );
}

// ------------------------------------------------------------------ lanes

function ScheduleForm({ lane, onDone }: { lane: DocLane; onDone: () => void }) {
  const s = lane.schedule;
  const [f, setF] = useState({ days: s ? s.days : ["mon", "tue", "wed", "thu", "fri"], from: s ? s.from : "23:00", until: s ? s.until : "07:00", light: s ? s.light : "dark", timezone: (s && s.timezone) || "" });
  const [err, setErr] = useState<string | null>(null);
  const go = () => {
    let v;
    try { v = scheduleValue(f); } catch (e) { setErr(e instanceof Error ? e.message : String(e)); return; }
    setErr(null);
    void P.propose("policy.toml", ["lane", lane.name, "schedule"], v, `Lane ${lane.name} opens by itself ${v.light} ${v.days.join(", ")} ${v.from} to ${v.until}`);
    onDone();
  };
  return (
    <div className="schedform" role="group" aria-label={`Schedule of lane ${lane.name}`}>
      <span className="days">{DAYS.map(d => <label key={d}><input type="checkbox" checked={f.days.includes(d)} onChange={e => setF({ ...f, days: e.target.checked ? [...f.days, d] : f.days.filter(x => x !== d) })} />{d}</label>)}</span>
      <label>From <input type="time" value={f.from} onChange={e => setF({ ...f, from: e.target.value })} /></label>
      <label>Until <input type="time" value={f.until} onChange={e => setF({ ...f, until: e.target.value })} /></label>
      <label>Light <select value={f.light} onChange={e => setF({ ...f, light: e.target.value })}><option value="dim">dim</option><option value="dark">dark</option></select></label>
      <label>Time zone <input type="text" placeholder="this machine's" value={f.timezone} onChange={e => setF({ ...f, timezone: e.target.value })} /></label>
      <span className="acts"><button className="btn" onClick={go}>Check</button><button className="btn ghost" onClick={onDone}>Cancel</button></span>
      {err ? <p className="why bad">{err}</p> : null}
    </div>
  );
}

function LaneTable({ lane, light, kinds }: { lane: DocLane; light: "dim" | "dark"; kinds: KindInfo[] }) {
  const t = lane[light];
  const of = (k: string) => kinds.find(x => x.kind === k);
  const add = addableKinds(kinds, t);
  const set = (k: string, v: string | null, words: string) => void P.propose("policy.toml", ["lane", lane.name, light, k], v, words);
  return (
    <div className="ltable" data-light={light}>
      <span className="sub">{light === "dim" ? "Dim raises" : "Dark raises"}</span>
      {Object.keys(t).length ? Object.entries(t).sort(([a], [b]) => a.localeCompare(b)).map(([k, v]) => (
        <span key={k} className="lkind">
          <span className="mono">{k}</span>
          <LevelPick value={v} k={of(k)} lane label={`${k} when lane ${lane.name} is ${light}`} onPick={x => set(k, x, `Lane ${lane.name}: ${light} raises ${k} to ${x}`)} />
          <button className="x" aria-label={`Take ${k} out of ${lane.name}'s ${light} table`} title="Take it out" onClick={() => set(k, null, `Lane ${lane.name}: ${light} no longer raises ${k}`)}>×</button>
        </span>
      )) : <span className="sub">nothing</span>}
      {add.length ? (
        <select className="lvpick" aria-label={`Add a kind to lane ${lane.name}'s ${light} table`} value="" onChange={e => { if (e.target.value) set(e.target.value, "click", `Lane ${lane.name}: ${light} raises ${e.target.value} to click`); }}>
          <option value="">add a kind…</option>
          {add.map(k => <option key={k.kind} value={k.kind}>{k.kind}</option>)}
        </select>
      ) : null}
    </div>
  );
}

/** Each lane's tables, as policy.toml has them: what dim and dark raise, auto-merge, its hours,
 * shadow, sandbox and schedule. */
export function LaneTablesCard({ doc, kinds }: { doc: Doc | null; kinds: KindInfo[] }) {
  const lanes = lanesOf(doc);
  const merge = mergeOf(doc);
  const [sched, setSched] = useState<string | null>(null);
  const [adding, setAdding] = useState(false);
  if (!lanes.length) return (
    <div className="card" id="lane-tables">
      <div className="pad grid8">
        <p className="empty">You have no lane yet. A lane is a group of items, by repository, plan or kind, whose levels you raise together for a while: Dim lets herd do a little more on its own, Dark more, Lit (the default) changes nothing. Until you add one, every item is Lit.</p>
        {adding ? <LaneForm doc={doc} kinds={kinds} origin="lane-tables" onDone={() => setAdding(false)} /> : <div className="acts"><button className="btn pri" id="lane-add" onClick={() => setAdding(true)}>Add a lane</button></div>}
        <DraftCard origin="lane-tables" /><LastSaved origin="lane-tables" />
      </div>
    </div>
  );
  return (
    <div className="card lanes ledit" id="lane-tables">
      {lanes.map(l => (
        <div key={l.name} className="lanerow" data-lane={l.name}>
          <span className="nm">{l.name}</span>
          <LaneTable lane={l} light="dim" kinds={kinds} />
          <LaneTable lane={l} light="dark" kinds={kinds} />
          <div className="lopts">
            <label className="tick"><button className="tog" role="switch" aria-checked={autoMerge(l)} aria-label={`Auto-merge in lane ${l.name}`} onClick={() => void P.propose("policy.toml", ["lane", l.name, "dark", "pr.merge"], autoMerge(l) ? null : "auto", autoMerge(l) ? `Lane ${l.name}: no auto-merge` : `Lane ${l.name}: herd merges by itself while it is dark`)} /> Auto-merge in this lane</label>
            <small>{autoMergeWords(merge)}</small>
          </div>
          <div className="lopts">
            <label>At most <input type="number" min={1} max={168} className="hours" aria-label={`Hours of lane ${l.name}`} defaultValue={l.max_hours ?? ""} key={l.name + ":" + l.max_hours} onBlur={e => { const n = Number(e.target.value); if (Number.isInteger(n) && n > 0 && n !== l.max_hours) void P.propose("policy.toml", ["lane", l.name, "max_hours"], n, `Lane ${l.name}: a switch lasts at most ${n} hours`); }} /> hours a switch</label>
            <label className="tick"><button className="tog" role="switch" aria-checked={l.shadow} aria-label={`Shadow of lane ${l.name}`} onClick={() => void P.propose("policy.toml", ["lane", l.name, "shadow"], l.shadow ? null : true, l.shadow ? `Lane ${l.name}: no shadow` : `Lane ${l.name}: record what dark would do`)} /> Shadow</label>
            <label className="tick"><button className="tog" role="switch" aria-checked={l.sandbox} aria-label={`Sandbox of lane ${l.name}`} onClick={() => void P.propose("policy.toml", ["lane", l.name, "sandbox"], l.sandbox ? false : null, l.sandbox ? `Lane ${l.name}: start its sessions without their sandbox` : `Lane ${l.name}: start its sessions in their sandbox`)} /> Sandbox</label>
          </div>
          <div className="lopts">
            <small>{l.schedule ? `Opens by itself ${l.schedule.light} on ${l.schedule.days.join(", ")}, ${l.schedule.from} to ${l.schedule.until}${l.schedule.timezone ? " " + l.schedule.timezone : ""}.` : "No schedule: it opens only when you switch it."}</small>
            <button className="btn" onClick={() => setSched(sched === l.name ? null : l.name)}>{l.schedule ? "Change schedule" : "Add a schedule"}</button>
            {l.schedule ? <button className="btn ghost" onClick={() => void P.propose("policy.toml", ["lane", l.name, "schedule"], null, `Lane ${l.name}: no schedule`)}>Remove</button> : null}
          </div>
          {sched === l.name ? <ScheduleForm lane={l} onDone={() => setSched(null)} /> : null}
          <div className="lopts"><button className="btn ghost" aria-label={`Delete lane ${l.name}`} title="Shows what it changes first; nothing is written until you Save" onClick={() => void P.propose("policy.toml", ["lane", l.name], null, `Delete lane ${l.name}: its items go back to Lit`, "lane-tables")}>Delete lane</button></div>
        </div>
      ))}
      <div className="lanerow">
        {adding ? <LaneForm doc={doc} kinds={kinds} origin="lane-tables" onDone={() => setAdding(false)} /> : <button className="btn" id="lane-add" onClick={() => setAdding(true)}>Add another lane</button>}
        <DraftCard origin="lane-tables" /><LastSaved origin="lane-tables" />
      </div>
      <p className="why">A light only raises: each kind in a table goes to click or auto, never above its ceiling. More in a table, auto-merge, sandbox off and a schedule loosen and wait for your approval; less applies at once.</p>
    </div>
  );
}

// ------------------------------------------------------------------ [merge]

function RepoList({ which, list, all }: { which: "queue" | "direct"; list: string[]; all: { queue: string[]; direct: string[] } }) {
  const [v, setV] = useState("");
  const [err, setErr] = useState<string | null>(null);
  const add = () => {
    if (!isRepo(v)) { setErr("A repository is owner/name, such as example-org/app."); return; }
    setErr(null);
    void P.propose("policy.toml", ["merge", which], withRepo(all[which], v, true), `[merge] ${which}: add ${v.trim()}`);
    setV("");
  };
  return (
    <div className="repo mlist" data-merge={which}>
      <span className="nm">{which}</span>
      <span className="chips">
        {list.length ? list.map(r => <span key={r} className="chipx"><span className="chip mono">{r}</span><button className="x" aria-label={`Take ${r} out of ${which}`} onClick={() => void P.propose("policy.toml", ["merge", which], withRepo(all[which], r, false), `[merge] ${which}: take out ${r}`)}>×</button></span>) : <small>none</small>}
      </span>
      <form onSubmit={e => { e.preventDefault(); add(); }}><input type="text" placeholder="owner/name" aria-label={`Add a repository to ${which}`} value={v} onChange={e => setV(e.target.value)} /><button className="btn" type="submit">Add</button></form>
      {err ? <p className="why bad">{err}</p> : null}
    </div>
  );
}

export function MergeCard({ doc }: { doc: Doc | null }) {
  const m = mergeOf(doc);
  return (
    <div className="card" id="merge-card">
      <RepoList which="queue" list={m.queue} all={m} />
      <RepoList which="direct" list={m.direct} all={m} />
      <p className="why pad">queue: herd adds an approved pull request to the repository's merge queue. direct: herd merges it on the head its ready gate passed. A repository in neither list herd merges nothing in. Adding one waits for your approval; taking one out applies at once.</p>
    </div>
  );
}

// ------------------------------------------------------------------ switches

const HAND_BACK: [string, string][] = [["cards", "parked acts come back as cards"], ["type", "parked acts are typed after your note"], ["drop", "parked acts are dropped"]];

export function SwitchesCard({ doc, approved }: { doc: Doc | null; approved: Doc | null }) {
  const on = (k: string) => !!(doc && doc[k] && typeof doc[k] === "object");
  const parked = doc && doc.hand_back && typeof doc.hand_back.parked === "string" ? doc.hand_back.parked as string : "";
  
  const sw = (k: string, words: [string, string], what: string) => (
    <div className="repo">
      <button className="tog" role="switch" aria-checked={on(k)} aria-label={what} onClick={() => void P.propose("policy.toml", [k], on(k) ? null : {}, on(k) ? words[1] : words[0])} />
      <span className="nm">{what}</span>
      <small>{on(k) ? `[${k}] is in policy.toml` : `no [${k}] table`}</small>
    </div>
  );
  return (
    <div className="card" id="switches-card">
      {sw("reviews", ["Turn reviews on: herd starts a reviewer for each ready head", "Turn reviews off: herd starts no reviewer"], "Reviews")}
      {sw("cleanup", ["Turn cleanup on: herd closes sessions that are safe to close and removes their worktrees", "Turn cleanup off"], "Cleanup")}
      <div className="repo">
        <span className="nm">Hand back</span>
        <small><select aria-label="What herd does with its parked acts when you hand a session back" value={parked} onChange={e => void P.propose("policy.toml", ["hand_back", "parked"], e.target.value || null, e.target.value ? `[hand_back] parked = ${e.target.value}` : "[hand_back] parked left to herd's default")}>
          <option value="">not set (cards)</option>
          {HAND_BACK.map(([v, w]) => <option key={v} value={v}>{v}: {w}</option>)}
        </select></small>
      </div>
      <p className="why pad">Each table is the switch: with it herd does the work by itself at the levels of its kinds. Turning one on waits for your approval; turning it off applies at once.</p>
    </div>
  );
}

// ------------------------------------------------------------------ [notices]

export function NoticesCard() {
  const f = P.useFile("profile.toml");
  const doc = f.data ? f.data.doc : null;
  const argv: string[] = doc && doc.notices && Array.isArray(doc.notices.argv) ? doc.notices.argv : [];
  const [v, setV] = useState<string | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const text = v ?? argvText(argv);
  const go = () => {
    let next: string[];
    try { next = splitArgv(text); } catch (e) { setErr(e instanceof Error ? e.message : String(e)); return; }
    setErr(null);
    void P.propose("profile.toml", ["notices", "argv"], next, next.length ? `Notices go to ${next[0]}` : "No notice leaves herd");
    setV(null);
  };
  return (
    <div className="card" id="notices-card">
      <form className="repo" onSubmit={e => { e.preventDefault(); go(); }}>
        <span className="nm">Program</span>
        <input type="text" className="mono grow" aria-label="The notices program and its arguments" placeholder="none: no notice leaves herd" value={text} onChange={e => setV(e.target.value)} />
        <button className="btn" type="submit" disabled={!f.data || text === argvText(argv)}>Check</button>
      </form>
      {err ? <p className="why bad pad">{err}</p> : null}
      <p className="why pad">From profile.toml [notices]: an absolute path outside your repositories and its arguments, run without a shell; it gets each notice as JSON on standard input. A new program waits for your approval; none applies at once.</p>
    </div>
  );
}

// ------------------------------------------------------------------ Profile files

export function FilesSection() {
  const ed = P.useP(s => s.editor);
  const pol = P.useFile("policy.toml");
  const files = (pol.data && pol.data.files) || ["profile.toml", "policy.toml", "rules.toml"];
  const area = useRef<HTMLTextAreaElement>(null);
  const gutter = useRef<HTMLPreElement>(null);
  const cur = ed ? ed.file : "";
  const fileState = P.useP(s => (cur ? s.files.get(cur)?.data : undefined));
  useEffect(() => { if (!ed && pol.data) void P.openEditor("policy.toml"); }, [!!pol.data]);
  const dirty = !!ed && ed.text !== ed.original;
  const jump = (e: FileError) => {
    const t = area.current;
    if (!t || !ed || !e.line) return;
    const at = lineStart(ed.text, e.line) + Math.max(0, (e.column || 1) - 1);
    t.focus(); t.setSelectionRange(at, at);
  };
  return (
    <div className="stack">
      <section aria-label="Profile files">
        <h2 className="h">Profile files <small>the TOML in your profile directory, checked by herd before it is written</small></h2>
        <p className="why">Pick a file, change it, press Check to see what herd would do, then Save. herd checks your copy as it checks the profile when it loads it. A change that only tightens applies at once; anything else waits for your approval below, and herd keeps running on the approved copy until you approve. Templates are edited in the profile directory.</p>
        <div className="card pfiles">
          <div className="pbar">
            <select aria-label="Profile file" value={cur} onChange={e => { if (!dirty || confirm(`Drop your changes to ${cur}?`)) void P.openEditor(e.target.value); }}>
              {files.map(f => <option key={f} value={f}>{f}</option>)}
            </select>
            {fileState ? <span className="sub mono">{fileState.exists ? fileState.hash.replace(/^sha256:/, "").slice(0, 12) : "not there yet"}{fileState.class !== "unchanged" ? " · differs from the approved copy" : ""}</span> : null}
            <span className="sp" />
            <button className="btn" id="profile-check" disabled={!ed || ed.busy || !!ed.error} onClick={() => void P.checkEditor()}>Check</button>
            <button className="btn pri" id="profile-file-save" disabled={!ed || ed.busy || !dirty || !!ed.conflict || !!ed.error || (ed.errors.length > 0)} onClick={() => void P.saveEditor()}>Save</button>
            <button className="btn ghost" disabled={!dirty} onClick={() => { if (ed) P.typeText(ed.original); }}>Revert</button>
          </div>
          {ed && ed.error ? <p className="line bad">{ed.error}</p> : null}
          {ed && ed.conflict ? (
            <div className="callout bad" role="alert"><b>{ed.file} changed on disk since you opened it.</b> Nothing was written.
              <div className="acts"><button className="btn" onClick={P.reloadEditor}>Load the new version (drops your changes)</button><button className="btn" onClick={() => void P.rebaseEditor()}>Keep my text, check it against the new version</button></div>
            </div>
          ) : null}
          {ed && !ed.error ? (
            <div className="peditor">
              <pre className="gutter" aria-hidden="true" ref={gutter}>{lineNumbers(ed.text)}</pre>
              <textarea ref={area} className="mono" spellCheck={false} aria-label={"The text of " + ed.file} value={ed.text} rows={24} wrap="off"
                onScroll={e => { if (gutter.current) gutter.current.scrollTop = e.currentTarget.scrollTop; }}
                onChange={e => P.typeText(e.target.value)} />
            </div>
          ) : null}
          {ed && ed.errors.length ? (
            <div className="callout bad" role="alert"><b>herd would not load this, so nothing is written.</b>
              <ul>{ed.errors.map((e, i) => <li key={i}>{e.line ? <button className="linkish" onClick={() => jump(e)}>{errorWords(e)}</button> : errorWords(e)}</li>)}</ul>
            </div>
          ) : null}
          {ed && ed.check && !ed.errors.length ? <CheckView r={ed.check} /> : null}
        </div>
      </section>
    </div>
  );
}
