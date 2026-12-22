// The Floor's side panel for the selected pane: its title, where it sits, the state sentence,
// its last words (pane.peek, where herd may read the pane) and its live view (live.tsx), a
// reply box, the actions and the session's artifacts. Every action is a herdd command; an
// action herd would refuse is off with the reason.

import { useEffect, useState } from "react";
import * as api from "./api";
import { herdHolds, keptLine } from "./attention";
import * as A from "./attn";
import { SessionCommands } from "./command";
import type { Node } from "./layout";
import { LiveView } from "./live";
import { css, Mini, moveTo, position } from "./shared";
import * as S from "./store";
import { usePolicy } from "./policy";
import { BigBeat } from "./timeline";
import type { CmdListAnswer, Item, Kind, Session } from "./types";
import { ADOPT_ROLE_WORDS, adoptAs, adoptBlock, adoptItems, adoptPlans, adoptRoleBlock, adoptable, type AdoptRole, closeBlock, deliveryWord, focusBlock, forgeBlock, guardLine, handBackWords, heldOf, herdrBlock, judgedLine, noPeek, nudgeBlock, prLink, replyBlock, takeOverBlock, ageText, type FloorModel, type Tile } from "./words";

const CAT: Record<string, string> = { designs: "--work", plans: "--plan-teal", reviews: "--you", incidents: "--bad", boards: "--ready", misc: "--merged" };

const NUDGES: [Kind, string, string, boolean][] = [
  ["nudge.continue", "Continue", "Types herd's line that tells it to go on", false],
  ["nudge.report", "Ask for the report", "Types herd's line that asks for its report", false],
  ["nudge.ci", "Fix CI", "Tells it which checks of its PR failed", true],
  ["nudge.conflict", "Fix the conflict", "Asks it to rebase its PR and fix the conflict", true],
  ["nudge.comments", "Answer review comments", "Asks it to address its PR's review comments", true],
];

function LastWords({ x, m }: { x: Tile; m: FloorModel }) {
  const peek = S.useStore(s => s.peek);
  const watch = S.useStore(s => s.watch);
  const why = noPeek(x, m.herdr);
  let body;
  if (why) body = <p className="none">{why}</p>;
  else if (!peek || peek.pane !== x.pane) body = <p className="none">Reading the pane.</p>;
  else if (peek.error) body = <p className="none">{peek.error}</p>;
  else if (peek.text == null) body = <p className="none">herd may not read this pane now: it reads only the panes of agents it started and bound since herdr connected.</p>;
  else if (!peek.text.trim()) body = <p className="none">The pane is empty.</p>;
  else body = <pre>{peek.text.split("\n").slice(-6).join("\n")}</pre>;
  return (
    <div className="talk">
      <div className={watch ? "watching" : undefined}>
        <b>{watch ? "Watching live" : "Its last words"}</b>
        {!why ? <button className="watch" aria-pressed={watch} title={watch ? "Closes the live view" : "Shows its terminal live, from herdr. Read-only until you take it over."} onClick={() => S.setWatch(!watch)}>{watch ? "Stop watching" : "Watch live"}</button> : null}
        {body}
      </div>
    </div>
  );
}

function Artifacts({ sid }: { sid: string }) {
  const lib = S.useStore(s => s.library.get(sid));
  const list = (lib && lib.data && lib.data.available && lib.data.artifacts) || [];
  if (!list.length) return null;
  const now = Date.now();
  return (
    <div className="arts">
      <div className="h">Artifacts · {list.length}</div>
      {list.slice(0, 6).map(a => (
        <a key={a.path} href={a.url || undefined} target="_blank" rel="noopener noreferrer" title={a.description || a.title}>
          <i style={css({ "--cc": `var(${CAT[a.category] || "--merged"})` })} /><span>{a.title || a.path}</span>
          <small>{a.category}{a.updated ? " · " + ageText(now - Date.parse(a.updated)) : ""}</small>
        </a>
      ))}
    </div>
  );
}

/** One line when the session's latest start kept it in its sandbox (its commands, as the
 * panel's list reads them). */
function KeptLine({ sid }: { sid: string }) {
  const e = A.useData<CmdListAnswer>("scmds:" + sid);
  const line = keptLine((e.data && e.data.commands) || []);
  return line ? <p className="why kept">{line}</p> : null;
}

/** The session's PR, opened on the forge in a new tab: open, draft or merged. */
function PrLine({ x }: { x: Tile }) {
  const link = prLink(x.pr);
  if (!link || !x.pr) return null;
  const state = x.pr.state === "merged" ? "merged" : x.pr.draft ? "draft" : "open";
  return (
    <p className="prline">
      <span className={"prst " + state}>{state}</span>
      <a href={link.href} target="_blank" rel="noopener noreferrer" title={link.title}>{link.label}{x.pr.title ? " · " + x.pr.title : ""} ↗</a>
    </p>
  );
}

/** Adopt…'s menu: a role, then the plan or the item it takes. The roles its harness lists,
 * the plans with no live planner, the items with no live worker outside a dim or dark lane;
 * the desk needs nothing. Each is session.adopt, which herdd checks again. */
function AdoptMenu({ s, name, menu }: { s: Session; name: string; menu: string }) {
  const busy = S.useStore(x => x.busy);
  const board = S.useStore(x => x.board.data);
  const plans = (board && board.plans) || [];
  const sessions = S.useStore(x => x.sessions.data) || [];
  const [items, setItems] = useState<Item[] | null>(null);
  useEffect(() => {
    let on = true;
    api.call("items.list", {}).then(r => { if (on) setItems(r.items || []); }, () => { if (on) setItems([]); });
    return () => { on = false; };
  }, [s.id]);
  const key = "adopt:" + s.id;
  const adopt = (role: AdoptRole, to: { plan?: string; item?: string }) => {
    S.setMenu(null);
    void S.act(key, "session.adopt", { session: s.id, role, ...to }, { done: `herd adopted ${name} ${adoptAs(role, to.plan, to.item)}. It types the contract line once the pane rests.` });
  };
  const back = <button role="menuitem" onClick={() => S.setMenu("adopt")}>← Roles</button>;
  if (menu === "adopt:planner") {
    const open = adoptPlans(plans, sessions);
    return (
      <div className="menu" role="menu" aria-label="Adopt as planner of">
        {open.map(p => (
          <button key={p.id} role="menuitem" disabled={busy.has(key)} title={`${name} plans ${p.id}: herd types the contract line into it`} onClick={() => adopt("planner", { plan: p.id })}>
            {p.title || p.id}<small>{p.id}{p.planner ? " · its planner has ended" : " · no planner"}</small>
          </button>
        ))}
        {!open.length ? <button role="menuitem" disabled>Every plan has a live planner</button> : null}
        {back}
      </div>
    );
  }
  if (menu === "adopt:worker") {
    const open = items ? adoptItems(items) : [];
    return (
      <div className="menu" role="menu" aria-label="Adopt as worker of">
        {open.map(i => (
          <button key={i.id} role="menuitem" disabled={busy.has(key)} title={`${name} works on ${i.id}: herd types the contract line into it`} onClick={() => adopt("worker", { item: i.id })}>
            {i.title || i.id}<small>{i.id} · {i.state}{i.state === "todo" ? ", running once adopted" : ""}</small>
          </button>
        ))}
        {!items ? <button role="menuitem" disabled>Reading the items</button> : !open.length ? <button role="menuitem" disabled>No item waits for a worker</button> : null}
        {back}
      </div>
    );
  }
  return (
    <div className="menu" role="menu" aria-label="Adopt as">
      {(["planner", "worker", "desk"] as AdoptRole[]).map(role => {
        const off = adoptRoleBlock(s, role, plans, sessions, items);
        const what = role === "planner" ? "Plans a plan that has no live planner" : role === "worker" ? "Works on an item that has no live worker" : "herd's desk: it answers you about everything";
        return (
          <button key={role} role="menuitem" disabled={!!off || busy.has(key)} title={off || what}
            onClick={() => (role === "desk" ? adopt("desk", {}) : S.setMenu("adopt:" + role))}>
            {ADOPT_ROLE_WORDS[role]}<small>{off || what}</small>
          </button>
        );
      })}
    </div>
  );
}

/** The repeat key of a close (store.act): Force close has its own, so after a lost answer to
 * Confirm close it files a new command, not that one's id with other params. */
export const closeKey = (sid: string, force: boolean) => (force ? "close-force:" : "close:") + sid;

export function Panel({ x, m, pending }: { x: Tile | null; m: FloorModel; pending: Map<string, Node | null> }) {
  const drafts = S.useStore(s => s.drafts);
  const watch = S.useStore(s => s.watch);
  const busy = S.useStore(s => s.busy);
  const menu = S.useStore(s => s.menu);
  const armed = S.useStore(s => s.armed);
  const pins = S.useStore(s => s.floor.pins);
  // What Hand back does with herd's parked acts: policy.toml [hand_back] parked.
  const handBack0 = usePolicy().data?.hand_back?.parked;
  if (!x) {
    return (
      <aside className="card panel" aria-label="Session panel">
        <h2>Nothing selected</h2>
        <p className="empty">Click a tile, a row or a pane to see it here. Double-click opens its pane in herdr.</p>
      </aside>
    );
  }
  const s = x.session;
  const sid = s ? s.id : null;
  const t = x.tab ? m.tabOf.get(x.tab.id) : null;
  const pos = position(m, x, pending);
  const where = x.tab ? `${x.tab.wsLabel} › ${x.tab.label}` : "not on herdr's layout";
  const sub = [where, s ? s.harness : x.agent, s && s.role ? s.role : x.kind === "foreign" ? "not herd's" : x.kind === "shell" ? "plain shell" : null, s && s.perm ? s.perm + " mode" : null, deliveryWord(s)].filter(Boolean).join(" · ");
  const draftKey = sid || x.key;
  const draft = drafts.get(draftKey) || "";
  const replyOff = replyBlock(x);
  const focusOff = focusBlock(x, m.herdr);
  const nudgeOff = nudgeBlock(x);
  const moveOff = herdrBlock(m.herdr) || (!x.pane || !t ? "It has no pane on herdr's layout." : null);
  const closeOff = closeBlock(x);
  const takeOff = takeOverBlock(x);
  const adoptOff = adoptable(x) ? adoptBlock(x, m.herdr) : null;
  const held = heldOf(s);
  // herd's own hold of an agent herdr restored: no note, since herd types nothing into it.
  const herds = herdHolds(s);
  const guarded = !!s && !!s.guard && s.guard.mode === "guarded";
  const guardSays = s ? guardLine(s.guard, Date.now()) : null;
  const judgeSays = s ? judgedLine(s.judged, Date.now()) : null;
  const pinned = pins.includes(x.key);
  const name = x.name;

  const send = async () => {
    if (!sid || !draft.trim()) return;
    const hook = s && s.delivery === "hook" && !draft.trimStart().startsWith("/");
    const c = await S.act("reply:" + sid, "pane.reply", { session: sid, text: draft }, hook
      ? { done: `Reply given to ${name} through its hook.`, running: "Reply sent. Its hook gives it to the agent once its turn ends." }
      : { done: `Reply typed into ${name}.`, running: "Reply sent. It is typed once the pane rests." });
    if (c && c.status !== "refused" && c.status !== "failed") S.setDraft(draftKey, "");
  };
  const takeOver = async () => {
    if (!sid) return null;
    const c = await S.act("take:" + sid, "session.take_over", { session: sid }, { done: `You hold ${name}: herd types nothing into it and parks what it would do there.` });
    if (c && c.status === "done") S.setWatch(true);
    return c;
  };
  const handBack = async () => {
    if (!sid) return;
    const note = draft.trim();
    const c = await S.act("back:" + sid, "session.hand_back", note ? { session: sid, note: draft } : { session: sid }, { done: note ? `Handed ${name} back. herd types your note once the pane rests.` : `Handed ${name} back.` });
    if (c && c.status === "done") { S.setDraft(draftKey, ""); S.setWatch(false); }
  };
  const guard = () => {
    if (sid) void S.act("guard:" + sid, "session.guard", { session: sid, mode: guarded ? "free" : "guarded" }, { done: guarded ? `herd acts on ${name} at its levels again.` : `herd asks you before it acts on ${name}.` });
  };
  const openPane = () => {
    if (s && s.state === "live") void S.act("focus:" + x.key, "pane.focus", { session: s.id }, { done: `${name} is in front in herdr.` });
    else if (x.pane) void S.act("focus:" + x.key, "pane.focus", { pane: x.pane }, { done: `Pane ${x.pane} is in front in herdr.` });
  };
  const tabs = t ? m.tabs.filter(o => o.ws === t.ws && o.id !== t.id) : [];
  const elsewhere = t ? m.tabs.some(o => o.ws !== t.ws) : false;

  return (
    <aside className={"card panel s-" + x.st} aria-label="Session panel">
      <div>
        <div className="sub">{sub}</div>
        <h2>{name}</h2>
        {t && pos ? <div className="geo"><Mini t={t} m={m} sel={x.key} pending={pending} />{pos}</div> : null}
      </div>
      <div className="state">{x.lead}{x.say ? ", " + x.say : ""}.</div>
      <PrLine x={x} />
      {sid ? <BigBeat sid={sid} /> : null}
      {guardSays ? <p className={"guard" + (held ? " held" : "")}>{guardSays}</p> : null}
      {judgeSays ? <p className="why judged">{judgeSays}</p> : null}
      {sid ? <KeptLine sid={sid} /> : null}
      <LastWords x={x} m={m} />
      {watch && sid && !noPeek(x, m.herdr) ? <LiveView key={sid} sid={sid} name={name} mine={!!held && !herds} takeOff={takeOff} onTakeOver={takeOver} onHandBack={handBack} /> : null}
      <div className="reply">
        <textarea value={draft} placeholder={herds ? `herd types nothing into ${name} until its restart` : held ? `A note for ${name}: herd types it as its next message when you hand it back` : `Write to ${name}`} aria-label={held ? "Note" : "Reply"} maxLength={held ? 4096 : 8192} disabled={herds || (!held && !!replyOff)}
          onChange={e => S.setDraft(draftKey, e.target.value)}
          onKeyDown={e => { if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) { e.preventDefault(); void (held ? handBack() : send()); } }} />
      </div>
      {herds ? <p className="why">Its restart, on Home or run by itself where its lane allows, closes this pane and starts it in its sandbox again. Hand it back to leave it running as herdr restored it.</p> : held ? <p className="why">Type in its pane yourself. Hand it back to let herd act on it again: herd types your note first. {handBackWords(handBack0)} <span className="mono">[hand_back] parked = "{handBack0 || "cards"}"</span> in policy.toml.</p> : replyOff && s ? <p className="why">{replyOff}</p> : null}
      <div className="acts">
        {held
          ? <button className="btn pri" disabled={busy.has("back:" + sid)} title={herds ? "Ends herd's hold: the agent keeps running as herdr restored it, outside its sandbox" : "Ends your hold: herd types your note, if you wrote one, as its next message"} onClick={() => void handBack()}>Hand back</button>
          : <button className="btn pri" disabled={!!replyOff || !draft.trim() || (sid != null && busy.has("reply:" + sid))} title={replyOff || "herd types it into the pane once it rests"} onClick={() => void send()}>Send reply</button>}
        <button className="btn" disabled={!!focusOff || busy.has("focus:" + x.key)} title={focusOff || "Brings this pane forward in herdr"} onClick={openPane}>Open pane</button>
        {s && adoptable(x) ? <button className="btn" disabled={!!adoptOff || busy.has("adopt:" + s.id)} title={adoptOff || "Makes it herd's planner, worker or desk where it runs: herd types the contract line into it"} aria-expanded={!!menu && menu.startsWith("adopt")} onClick={() => S.setMenu(menu && menu.startsWith("adopt") ? null : "adopt")}>Adopt…</button> : null}
        {!held && s ? <button className="btn" disabled={!!takeOff || busy.has("take:" + sid)} title={takeOff || "You hold it: herd types nothing into it and parks its nudges, wakes and closes until you hand it back"} onClick={() => void takeOver()}>Take over</button> : null}
        {!held && s ? <button className="btn" aria-pressed={guarded} disabled={!!takeOff || busy.has("guard:" + sid)} title={takeOff || (guarded ? "herd asks you before it acts on it. Click to let it act at its levels again" : "herd asks you before it acts on it, whatever its levels")} onClick={guard}>Ask first</button> : null}
        <button className="btn" disabled={!!nudgeOff} title={nudgeOff || "Nudge it"} aria-expanded={menu === "nudge"} onClick={() => S.setMenu(menu === "nudge" ? null : "nudge")}>Nudge ▾</button>
        <button className="btn" disabled={!!moveOff} title={moveOff || "Move this pane to another tab"} aria-expanded={menu === "move"} onClick={() => S.setMenu(menu === "move" ? null : "move")}>Move to tab ▾</button>
        <button className="btn" onClick={() => S.togglePin(x.key)} aria-pressed={pinned} title="A pinned tile sorts first under Needs me first">{pinned ? "Unpin" : "Pin"}</button>
        {armed === x.key
          ? <>
            <button className="btn danger" disabled={!!sid && busy.has(closeKey(sid, false))} onClick={() => { S.setArmed(null); if (sid) void S.act(closeKey(sid, false), "session.close", { session: sid }, { done: `Closed ${name}.`, running: `Closing ${name}.` }); }}>Confirm close</button>
            <button className="btn danger" id="force-close" disabled={!!sid && busy.has(closeKey(sid, true))} title="Closes the pane at once, even if a turn is running: unsaved work in the pane is lost. The worktree stays" onClick={() => { S.setArmed(null); if (sid) void S.act(closeKey(sid, true), "session.close", { session: sid, force: true }, { done: `Closed ${name}.`, running: `Closing ${name} at once.` }); }}>Force close</button>
            <button className="btn ghost" onClick={() => S.setArmed(null)}>Cancel</button>
          </>
          : <button className="btn ghost" disabled={!!closeOff} title={closeOff || "Closes this session: herd types its exit and waits for the pane to end"} onClick={() => S.setArmed(x.key)}>Close</button>}
        {menu === "nudge" && sid ? (
          <div className="menu" role="menu" aria-label="Nudge">
            {NUDGES.map(([k, label, what, forge]) => {
              const off = forge ? forgeBlock(x) : nudgeOff;
              return (
                <button key={k} role="menuitem" disabled={!!off || busy.has(k + ":" + sid)} title={off || what}
                  onClick={() => { S.setMenu(null); void S.act(k + ":" + sid, k, { session: sid } as never, { done: `Nudged ${name}.`, running: s && s.delivery === "hook" ? "Its hook gives the nudge to the agent once its turn ends." : "The nudge is typed once the pane rests." }); }}>
                  {label}<small>{off || what}</small>
                </button>
              );
            })}
          </div>
        ) : null}
        {menu && menu.startsWith("adopt") && s && adoptable(x) && !adoptOff ? <AdoptMenu s={s} name={name} menu={menu} /> : null}
        {menu === "move" && t ? (
          <div className="menu" role="menu" aria-label="Move to tab">
            {tabs.map(o => (
              <button key={o.id} role="menuitem" disabled={o.zoomed} title={o.zoomed ? "herdr does not move a pane into a zoomed tab" : undefined}
                onClick={() => { S.setMenu(null); moveTo(m, x, o, null, "col", pending); }}>
                {o.label}<small>{`${o.panes.size} ${o.panes.size === 1 ? "pane" : "panes"}${o.zoomed ? " · zoomed" : ""}`}</small>
              </button>
            ))}
            {!tabs.length ? <button role="menuitem" disabled>No other tab in {t.wsLabel}</button> : null}
            {elsewhere ? <button role="menuitem" disabled>Other workspaces<small>herd moves panes within their workspace: herdr would give the pane a new id</small></button> : null}
          </div>
        ) : null}
      </div>
      {sid ? <Artifacts sid={sid} /> : null}
      {sid ? <SessionCommands sid={sid} /> : null}
      {x.kind === "foreign" && (!s || adoptable(x)) ? <p className="why">herd did not start this agent: it may bring it forward and move it, never read it, type into it or close it{s ? ", unless you adopt it" : ""}.</p> : null}
    </aside>
  );
}
