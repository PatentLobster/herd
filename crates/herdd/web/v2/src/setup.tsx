// Get started (Settings, s=start), its compact card on Home, and What's new. Each capability of
// herd (setup.ts) shows whether this profile has it on, and turns on from here: a form whose
// keys go to herdd as one profile.set, the lane form, or an example put into the file editor.
// Every change shows herdd's dry run right under its row, with Save; a loosening then waits
// for the owner's Approve, shown in the same place.

import { useEffect, useState } from "react";
import { isRepo, lanesOf, mergeOf, withRepo, type Doc, type KindInfo } from "./profile_edit";
import * as P from "./profile_store";
import { DraftCard, LastSaved } from "./profile_ui";
import { CAPABILITIES, capability, fieldText, GROUPS, groupId, LANE_STYLES, laneValue, newLane, settingsHash, setsOf, STATE_WORDS, stateOf, unapprovedKeys, type Capability, type CapState, type Docs, type Field, type LaneDraft, type LaneStyle, type ProfileFileName } from "./setup_caps";
import * as S from "./store";
import * as api from "./api";
import type { SeenPrefs } from "./types";
import { isRead, WHATS_NEW, WHATS_NEW_VERSION } from "./whatsnew";

/** What the owner has read or hidden, from herd's board settings, and a change to it. Kept in
 * herd (state/board-settings.json), never in the browser's storage. */
function useSeen(): { seen: SeenPrefs | null; save: (patch: Partial<SeenPrefs>) => void } {
  const data = S.useStore(s => s.settings.data);
  const [mine, setMine] = useState<SeenPrefs | null>(null);
  const seen = mine || (data ? data.seen || { whats_new: null, setup_hidden: false } : null);
  const save = (patch: Partial<SeenPrefs>) => {
    const next = { ...(seen || { whats_new: null, setup_hidden: false }), ...patch };
    setMine(next);
    api.call("settings.set", { seen: next }).then(() => S.load("settings"), e => S.toast("Not saved: " + (e instanceof Error ? e.message : String(e))));
  };
  return { seen, save };
}

/** The three files' live and approved copies, read once and again after changes. */
export function useDocs(): { docs: Docs; ready: boolean; kinds: KindInfo[] } {
  const pr = P.useFile("profile.toml"), po = P.useFile("policy.toml"), ru = P.useFile("rules.toml");
  const docs: Docs = {};
  const put = (f: ProfileFileName, e: { data?: { doc: Doc | null; approved_doc: Doc | null } }) => { if (e.data) docs[f] = { live: e.data.doc, approved: e.data.approved_doc }; };
  put("profile.toml", pr); put("policy.toml", po); put("rules.toml", ru);
  return { docs, ready: !!(pr.data && po.data && ru.data), kinds: (po.data && po.data.kinds) || [] };
}

const go = (hash: string) => { if (location.hash !== "#" + hash) location.hash = hash; };
const PILL: Record<CapState, string> = { off: "", waits: "warn", on: "ok" };
const tableWords = (c: Capability) => (c.table === "lane" ? "[[lane]]" : `[${c.table}]`);

// ------------------------------------------------------------------ forms

function FieldInput({ f, value, set, id }: { f: Field; value: string | boolean; set: (v: string | boolean) => void; id: string }) {
  if (f.type === "bool") return <label className="tick"><input type="checkbox" id={id} checked={!!value} onChange={e => set(e.target.checked)} /> {f.label}</label>;
  const control = f.type === "select"
    ? <select id={id} value={String(value)} onChange={e => set(e.target.value)}>{(f.options || []).map(([v, l]) => <option key={v} value={v}>{l}</option>)}</select>
    : <input id={id} type={f.type === "number" ? "number" : "text"} className={f.type === "argv" || f.type === "list" ? "mono" : undefined} min={f.min} max={f.max} placeholder={f.placeholder} value={String(value)} onChange={e => set(e.target.value)} />;
  return <label htmlFor={id}><span>{f.label}{f.required ? "" : f.type === "text" || f.type === "list" ? " (optional)" : ""}</span>{control}{f.help ? <small>{f.help}</small> : null}</label>;
}

/** A capability's keys, filled from the approved copy (what herd runs with, not a change that
 * waits); Check sends the ones the owner changed as one change. `pending`: keys a change not
 * yet approved sets otherwise, named under the form. */
function FieldsForm({ c, doc, pending, origin, onDone }: { c: Capability; doc: Doc | null; pending: string[]; origin: string; onDone: () => void }) {
  const [v, setV] = useState<Record<string, string | boolean>>(() => Object.fromEntries((c.fields || []).map(f => [f.key, fieldText(doc, c.table, f)])));
  const [err, setErr] = useState<string | null>(null);
  const go = () => {
    let sets;
    try { sets = setsOf(c, doc, v); } catch (e) { setErr(e instanceof Error ? e.message : String(e)); return; }
    setErr(null);
    if (!sets.length) { S.toast(`${c.file} already says this.`); return; }
    void P.proposeSets(c.file, sets, `${c.words || c.title}: ${c.file} [${c.table}]`, origin);
    onDone();
  };
  return (
    <form className="setform" aria-label={c.title} onSubmit={e => { e.preventDefault(); go(); }}>
      {(c.fields || []).map(f => <FieldInput key={f.key} f={f} id={`${origin}-${f.key}`} value={v[f.key] ?? ""} set={x => setV({ ...v, [f.key]: x })} />)}
      <div className="acts"><button className="btn pri" type="submit">Check</button><button className="btn ghost" type="button" onClick={onDone}>Cancel</button></div>
      {err ? <p className="why bad">{err}</p> : null}
      {pending.length ? <p className="why warnw" data-unapproved>The form starts from the approved {c.file}. A change to it that is not approved sets {pending.join(", ")}: it is not in the form, and it still waits for your approval.</p> : null}
    </form>
  );
}

/** A repository herd may merge in, by the merge queue or directly. */
function MergeForm({ doc, origin, onDone }: { doc: Doc | null; origin: string; onDone: () => void }) {
  const m = mergeOf(doc);
  const [repo, setRepo] = useState("");
  const [how, setHow] = useState<"queue" | "direct">("queue");
  const [err, setErr] = useState<string | null>(null);
  const go = () => {
    if (!isRepo(repo)) { setErr("A repository is owner/name, such as example-org/app."); return; }
    setErr(null);
    void P.propose("policy.toml", ["merge", how], withRepo(m[how], repo, true), `[merge] ${how}: add ${repo.trim()}`, origin);
    onDone();
  };
  return (
    <form className="setform" aria-label="A repository herd may merge in" onSubmit={e => { e.preventDefault(); go(); }}>
      <label htmlFor={origin + "-repo"}><span>Repository</span><input id={origin + "-repo"} type="text" className="mono" placeholder="example-org/app" value={repo} onChange={e => setRepo(e.target.value)} /></label>
      <label htmlFor={origin + "-how"}><span>How</span><select id={origin + "-how"} value={how} onChange={e => setHow(e.target.value as "queue" | "direct")}>
        <option value="queue">queue: add the approved PR to the merge queue</option><option value="direct">direct: merge it on the head the ready gate passed</option>
      </select></label>
      <div className="acts"><button className="btn pri" type="submit">Check</button><button className="btn ghost" type="button" onClick={onDone}>Cancel</button></div>
      {err ? <p className="why bad">{err}</p> : null}
      <p className="why">At [levels] pr.merge click you approve each merge; a lane's dark table can say auto.</p>
    </form>
  );
}

/** A new lane: its name, the items it covers, what its lights raise, its hours. */
export function LaneForm({ doc, kinds, origin, onDone }: { doc: Doc | null; kinds: KindInfo[]; origin: string; onDone: () => void }) {
  const [f, setF] = useState<LaneDraft>(newLane);
  const [err, setErr] = useState<string | null>(null);
  const merge = mergeOf(doc);
  const known = kinds.length ? kinds.map(k => k.kind) : undefined;
  const go = () => {
    let v;
    try { v = laneValue(f, lanesOf(doc).map(l => l.name), known); } catch (e) { setErr(e instanceof Error ? e.message : String(e)); return; }
    setErr(null);
    void P.propose("policy.toml", ["lane", f.name.trim()], v, `Add lane ${f.name.trim()}${f.automerge ? ", merging by itself while dark" : ""}`, origin);
    onDone();
  };
  const id = (k: string) => `${origin}-lane-${k}`;
  return (
    <form className="setform laneform" aria-label="A new lane" onSubmit={e => { e.preventDefault(); go(); }}>
      <label htmlFor={id("name")}><span>Name</span><input id={id("name")} type="text" className="mono" placeholder="docs" value={f.name} onChange={e => setF({ ...f, name: e.target.value })} /></label>
      <label htmlFor={id("by")}><span>Covers</span><span className="pair">
        <select id={id("by")} value={f.by} aria-label="What the lane covers" onChange={e => setF({ ...f, by: e.target.value as LaneDraft["by"], match: "" })}>
          <option value="repo">a repository</option><option value="plan">a plan</option><option value="kind">a kind of item</option><option value="all">every item</option>
        </select>
        {f.by === "kind" ? (
          <select id={id("match")} aria-label="Kind" value={f.match} onChange={e => setF({ ...f, match: e.target.value })}><option value="">pick…</option><option value="pr">pr</option><option value="direct">direct</option><option value="research">research</option><option value="task">task</option></select>
        ) : f.by === "all" ? null : <input id={id("match")} type="text" className="mono" aria-label={f.by === "repo" ? "Repository" : "Plan"} placeholder={f.by === "repo" ? "example-org/docs" : "plan id"} value={f.match} onChange={e => setF({ ...f, match: e.target.value })} />}
      </span><small>An item is in the first lane that matches it; an item in none is always Lit.</small></label>
      <fieldset className="styles"><legend>Its lights</legend>
        {(Object.keys(LANE_STYLES) as LaneStyle[]).map(k => (
          <label key={k} className="tick"><input type="radio" name={id("style")} value={k} checked={f.style === k} onChange={() => setF({ ...f, style: k })} /> <b>{LANE_STYLES[k].label}</b> <small>{LANE_STYLES[k].says}</small></label>
        ))}
      </fieldset>
      <label htmlFor={id("hours")}><span>At most hours a switch</span><input id={id("hours")} type="number" min={1} max={168} value={f.max_hours} onChange={e => setF({ ...f, max_hours: e.target.value })} /></label>
      <label className="tick"><input type="checkbox" id={id("shadow")} checked={f.shadow} onChange={e => setF({ ...f, shadow: e.target.checked })} /> Shadow: until it is dark, record what dark would do</label>
      <label className="tick"><input type="checkbox" id={id("automerge")} checked={f.automerge} onChange={e => setF({ ...f, automerge: e.target.checked })} /> Merge by itself while dark{merge.queue.length + merge.direct.length ? "" : " (needs a repository under Let herd merge)"}</label>
      <div className="acts"><button className="btn pri" type="submit" id={id("check")}>Check</button><button className="btn ghost" type="button" onClick={onDone}>Cancel</button></div>
      {err ? <p className="why bad">{err}</p> : null}
      <p className="why">A new lane waits for your approval. Its light starts Lit: nothing changes until you switch it Dim or Dark under Lanes. Dim and dark sessions start in their sandbox, which needs [sandbox] gh_token in profile.toml.</p>
    </form>
  );
}

// ------------------------------------------------------------------ a row

function SetupRow({ c, docs, kinds, open, setOpen }: { c: Capability; docs: Docs; kinds: KindInfo[]; open: boolean; setOpen: (on: boolean) => void }) {
  const st = stateOf(c, docs);
  const origin = "setup-" + c.id;
  const live = docs[c.file]?.live ?? null;
  const approved = docs[c.file]?.approved ?? null;
  // A change the owner saved from this row shows under it with its own words; any other change
  // that isn't approved may not be the owner's.
  const savedHere = P.useP(s => s.lastOrigin === origin && !!s.last && !!s.last.ack);
  const inFile = !!(live && live[c.table] !== undefined);
  const needs = c.needs ? c.needs(docs) : null;
  const ex = c.example ? c.example(docs) : null;
  const form = !!(c.fields || c.special);
  const insert = async () => {
    if (!ex) return;
    await P.insertExample(c.file, ex);
    go(settingsHash("files"));
    S.toast(`The example is at the end of ${c.file}, not saved yet: edit it, then Check and Save.`);
  };
  const edit = async () => { await P.openEditor(c.file); go(settingsHash("files")); };
  return (
    <div className="srow" id={origin} data-cap={c.id} data-state={st}>
      <span className={"tagc " + PILL[st]}>{STATE_WORDS[st]}</span>
      <div className="sw">
        <b>{c.title}</b> <small className="mono">{c.file} {tableWords(c)}</small>
        <p className="why">{c.what}</p>
        {needs && st !== "on" ? <p className="why warnw">{needs}</p> : null}
        {st === "waits" && !savedHere ? <p className="why warnw" data-unapproved>It is on only in a change to {c.file} that is not approved, so herd runs without it. That change may not be yours: read it before you approve it.</p> : null}
      </div>
      <div className="acts">
        {form ? <button className={"btn" + (st === "off" ? " pri" : "")} aria-expanded={open} onClick={() => setOpen(!open)}>{st === "off" ? (c.special === "lane" ? "Add a lane" : c.special === "merge" ? "Add a repository" : "Turn on") : c.special === "lane" ? "Add another" : c.special === "merge" ? "Add another" : "Change"}</button> : null}
        {ex && !inFile ? <button className={"btn" + (form || st !== "off" ? "" : " pri")} onClick={() => void insert()}>Insert example</button> : null}
        {!form && inFile ? <button className="btn" onClick={() => void edit()}>Edit {c.file}</button> : null}
        {st === "waits" ? <a className="btn" href={"#" + settingsHash("auto", "pending")}>Review the change</a> : null}
        {st !== "off" && c.manage ? <a className="btn ghost" href={"#" + c.manage}>Where it lives</a> : null}
      </div>
      {open ? (
        <div className="sform">
          {c.special === "lane" ? <LaneForm doc={live} kinds={kinds} origin={origin} onDone={() => setOpen(false)} />
            : c.special === "merge" ? <MergeForm doc={live} origin={origin} onDone={() => setOpen(false)} />
              : <FieldsForm c={c} doc={approved} pending={unapprovedKeys(c, docs)} origin={origin} onDone={() => setOpen(false)} />}
        </div>
      ) : null}
      <div className="sform"><DraftCard origin={origin} /><LastSaved origin={origin} /></div>
    </div>
  );
}

/** Settings › Get started: What's new, then each group of capabilities. `at` (`setup-<id>`)
 * opens that row. */
export function GetStarted({ at }: { at: string | null }) {
  const { docs, ready, kinds } = useDocs();
  const [open, setOpen] = useState<string | null>(null);
  useEffect(() => { if (at && at.startsWith("setup-")) { const c = capability(at.slice(6)); if (c && (c.fields || c.special)) setOpen(c.id); } }, [at]);
  const on = CAPABILITIES.filter(c => stateOf(c, docs) === "on").length;
  return (
    <div className="stack">
      <section aria-label="Get started" id="set-get-started">
        <h2 className="h">Get started <small>{ready ? `${on} of ${CAPABILITIES.length} on in your profile` : "reading your profile"}</small></h2>
        <p className="why">Most of what herd does stays off until your profile turns it on. Each row says what it is and whether it is on; turn one on here. herd checks the change and shows what it does before you Save, and anything that lets herd do more waits for your Approve, right under the row.</p>
      </section>
      <WhatsNewCard />
      {GROUPS.map(([g, says]) => (
        <section key={g} aria-label={g} id={"set-" + groupId(g)}>
          <h2 className="h">{g} <small>{says}</small></h2>
          <div className="card setup">
            {!ready ? <p className="stamp pad">Reading your profile.</p> : CAPABILITIES.filter(c => c.group === g).map(c => (
              <SetupRow key={c.id} c={c} docs={docs} kinds={kinds} open={open === c.id} setOpen={x => setOpen(x ? c.id : null)} />
            ))}
          </div>
        </section>
      ))}
    </div>
  );
}

// ------------------------------------------------------------------ What's new

/** The whole list, in Settings: folded once dismissed. */
function WhatsNewCard() {
  const { seen, save } = useSeen();
  const gone = isRead(seen);
  return (
    <section aria-label="What's new" id="set-whats-new">
      <h2 className="h">What's new <small>on the board lately</small></h2>
      <details className="card whatsnew" open={!gone}>
        <summary className="pad">{gone ? `${WHATS_NEW.length} things, read` : `${WHATS_NEW.length} things you may not have seen`}</summary>
        <ul>{WHATS_NEW.map(n => <li key={n.title}><b>{n.title}</b> <span className="why">{n.text}</span> <a href={n.href}>{n.link}</a></li>)}</ul>
        {gone ? null : <div className="acts pad"><button className="btn ghost" id="whatsnew-read" disabled={!seen} onClick={() => save({ whats_new: WHATS_NEW_VERSION })}>Mark as read</button></div>}
      </details>
    </section>
  );
}


/** Home's card while Get started isn't done or dismissed: the core capabilities left, and What's
 * new until it is read. */
export function HomeSetup() {
  const { docs, ready } = useDocs();
  const { seen, save } = useSeen();
  if (!seen) return null;
  const setupGone = seen.setup_hidden;
  const newGone = isRead(seen);
  const core = CAPABILITIES.filter(c => c.core);
  const left = core.filter(c => stateOf(c, docs) !== "on");
  const showSetup = ready && !setupGone && left.length > 0;
  if (!showSetup && newGone) return null;
  return (
    <div className="card homesetup" id="home-setup" role="region" aria-label="Get started and what's new">
      {showSetup ? (
        <div className="hs">
          <div className="hsh"><b>Get started</b><small>{core.length - left.length} of {core.length} on</small><span className="sp" />
            <button className="btn ghost" aria-label="Hide Get started on Home" onClick={() => save({ setup_hidden: true })}>Hide</button></div>
          <p className="why">Most of herd stays off until your profile turns it on.</p>
          <ul className="hslist">{left.map(c => <li key={c.id}><span className={"tagc " + PILL[stateOf(c, docs)]}>{STATE_WORDS[stateOf(c, docs)]}</span> <a href={"#" + settingsHash("start", "setup-" + c.id)}>{c.title}</a></li>)}</ul>
          <a href={"#" + settingsHash("start")}>Everything herd can do</a>
        </div>
      ) : null}
      {newGone ? null : (
        <div className="hs" id="home-whatsnew">
          <div className="hsh"><b>What's new</b><small>{WHATS_NEW.length} things</small><span className="sp" />
            <button className="btn ghost" aria-label="Mark what's new as read" onClick={() => save({ whats_new: WHATS_NEW_VERSION })}>Mark read</button></div>
          <ul className="hslist">{WHATS_NEW.slice(0, 5).map(n => <li key={n.title}><a href={n.href}>{n.title}</a> <small className="why">{n.link}</small></li>)}</ul>
          <a href={"#" + settingsHash("start", "whats-new")}>All of it</a>
        </div>
      )}
    </div>
  );
}
