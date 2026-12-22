// Home: one sentence of where things stand, the Inbox (what
// waits for the owner: approvals, what herd left, suggestions, agents that replied) acting in
// place, the notices "for your information", the merge runway and the plans' progress. Every
// action is a herdd command or the owner's inbox cursor, with the confirms the board has.

import { HomeSetup } from "./setup";
import { useEffect, useMemo, useRef, useState } from "react";
import type { ReactNode } from "react";
import * as A from "./attn";
import {
  ago, ahead, approveLabel, canMerge, cap, capWho, clock, describe, eventCursor, fyiSeen, harnessName, herdHolds, holdsOf, inboxOf, KIND_CHIP, KIND_ORDER, KIND_TAG, needOf, needsConfirm, needsHerdr, localTimes, spawnItem,
  ownBlock, planCode, plural, prReason, prUrl, runway, shortList, stampOf, supervisorWords, who, why, yesText,
  type InboxKind, type InboxModel, type InboxRow, type NameOf,
} from "./attention";
import { cmdHref, GateLights, HoldList, openOnFloor, Quote, useNames } from "./bits";
import { css, planColor, useNow } from "./shared";
import { promoteStep, switchedWords } from "./lanes";
import { usePolicy } from "./policy";
import * as S from "./store";
import type { Board, BoardRow, CmdFull, ItemRepo, Kind, OrphanRow, Pr, Session } from "./types";
import { ageText, floorModel, refused, type FloorModel } from "./words";
import { issueUrl } from "./edit";
import { copy, href } from "./work";

// ------------------------------------------------------------------ the model

/** The Inbox as Home and the nav count read it: rows of repositories Settings hides left out. */
export function useInbox(): InboxModel & { board: Board | undefined; sessions: Session[] | undefined } {
  const board = S.useStore(s => s.board.data);
  const sessions = S.useStore(s => s.sessions.data);
  const hiddenList = S.useStore(s => s.settings.data && s.settings.data.hidden);
  const pending = A.useData<CmdFull[]>("pending");
  const resolved = A.useA(s => s.resolved);
  const hidden = useMemo(() => new Set(hiddenList || []), [hiddenList]);
  const items = A.useData<ItemRepo[]>(hidden.size ? "items" : null);
  const model = useMemo(() => {
    const repo = new Map((items.data || []).map(i => [i.id, i.repo]));
    const shown = (r: BoardRow, c: CmdFull | null, s: Session | null) => {
      if (!hidden.size) return true;
      const it = (r.item && r.item.id) || (s && s.item) || (r.session && r.session.item) || null;
      if (it && hidden.has(repo.get(it) || "")) return false;
      const rp = c && c.params && c.params.repo;
      return !(typeof rp === "string" && hidden.has(rp));
    };
    return inboxOf(board, sessions, pending.data, shown, resolved);
  }, [board, sessions, pending.data, resolved, hidden, items.data]);
  return { ...model, board, sessions };
}
/** The nav's Home count: everything in the Inbox. */
export function useInboxTotal(): number | null {
  const ib = useInbox();
  return ib.board ? ib.total : null;
}

const herdrLost = (b: Board | undefined) => !!b && b.herdr === "unreachable";

/** Why Open pane is off for s, or null (the owner may bring any live pane forward). */
function paneOff(s: Session | null, b: Board | undefined): string | null {
  if (!s) return "It has no session.";
  if (s.state !== "live") return "Only a live session has a pane to open.";
  if (b && b.herdr !== "connected") return "Waits for herdr to come back.";
  if (s.focusable === false) return refused(s, "pane.focus") || "herd cannot open this pane now.";
  return null;
}
const started = (s: Session | null) => !!s && s.role != null && !s.restored;
/** Why herd will not type a reply into s now, or null. */
function replyOff(s: Session | null): string | null {
  if (!started(s)) return "herd only types into panes it started.";
  if (s!.state !== "live") return "Only a live session takes a reply.";
  if (s!.status === "blocked" && s!.blocked_kind !== "question") return "It waits on a permission prompt. Answer in the pane: herd never types into it.";
  return refused(s!, "pane.reply");
}
const messageOff = (s: Session | null) => (started(s) ? null : "herd posts messages only to sessions it started.");

// ------------------------------------------------------------------ one row

interface RowProps { x: InboxRow; nameOf: NameOf; board: Board | undefined; now: number; focus: boolean }

function ReplyBox({ sid, name, mode }: { sid: string; name: string; mode: "reply" | "message" | "both" }) {
  const draft = S.useStore(s => s.drafts.get(sid) || "");
  const busy = S.useStore(s => s.busy);
  const send = () => void (mode === "message" ? A.message(sid, name) : A.reply(sid, name));
  return (
    <div className="reply">
      <textarea value={draft} maxLength={8192} aria-label={mode === "message" ? `Message for ${name}` : `Reply to ${name}`}
        placeholder={mode === "message" ? `A message for ${name} to read with herd events` : "Reply here, herd types it into the pane"}
        onChange={e => S.setDraft(sid, e.target.value)}
        onKeyDown={e => { if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) { e.preventDefault(); send(); } }} />
      <div className="sendcol">
        {mode !== "message" ? <button className="btn you" disabled={!draft.trim() || busy.has("reply:" + sid)} title="herd types it into the pane once it rests" onClick={() => void A.reply(sid, name)}>Send reply</button> : null}
        {mode !== "reply" ? <button className={"btn" + (mode === "message" ? " you" : "")} disabled={!draft.trim() || busy.has("msg:" + sid)} title="Stored for it to read with herd events. Nothing is typed into the pane." onClick={() => void A.message(sid, name)}>Send as message</button> : null}
      </div>
    </div>
  );
}

/** Approve or Do it now, and Dismiss, for a command waiting for the owner. */
export function CmdButtons({ c, rowKey, board, sessionOf }: { c: CmdFull; rowKey: string; board: Board | undefined; sessionOf: (id: string) => Session | undefined }) {
  const busy = A.useA(s => s.busy);
  const confirm = A.useA(s => s.confirm);
  const levelNow = A.useA(s => s.levelNow.get(c.id));
  const level = levelNow || c.level;
  const dismiss = <button className="btn ghost" disabled={busy.has("dismiss:" + c.id)} onClick={() => void A.dismiss(c, rowKey)}>Dismiss</button>;
  if (c.kind === "ack") return <><a className="btn pri" href={cmdHref(c.id)}>Review</a>{dismiss}</>;
  if (level === "suggest") {
    const off = ownBlock(c, sessionOf);
    return <><button className="btn pri" disabled={!!off || busy.has("own:" + c.id)} title={off || "Files your own request, which runs at once, and drops this suggestion"} onClick={() => void A.own(c, rowKey)}>Do it now</button>{dismiss}</>;
  }
  if (herdrLost(board) && needsHerdr(c.kind)) return <><button className="btn you" disabled title="Waits for herdr to come back">{approveLabel(c)}</button>{dismiss}</>;
  if (confirm === "loosen:" + c.id) {
    return <><button className="btn you" disabled={busy.has("approve:" + c.id)} onClick={() => void A.approve(c, rowKey, true)}>Yes, approve</button><button className="btn ghost" onClick={() => A.setConfirm(null)}>Back</button></>;
  }
  return <><button className="btn you" disabled={busy.has("approve:" + c.id)} title={needsConfirm(c) ? "A loosening filed by " + (c.actor && c.actor.kind === "local" ? "a shell" : "an agent") + ": approving takes a second step" : undefined} onClick={() => (needsConfirm(c) ? A.setConfirm("loosen:" + c.id) : void A.approve(c, rowKey, false))}>{approveLabel(c)}</button>{dismiss}</>;
}

function Row({ x, nameOf, board, now, focus }: RowProps) {
  const busy = A.useA(s => s.busy);
  const open = A.useA(s => s.open.has(x.key));
  const levelNow = A.useA(s => (x.cmd ? s.levelNow.get(x.cmd.id) : undefined));
  const ownFail = A.useA(s => (x.cmd ? s.ownFail.get(x.cmd.id) : undefined));
  const said = A.useA(s => (x.session && x.session.pane ? s.said.get(x.session.pane) : undefined));
  const sbusy = S.useStore(s => s.busy);
  const draft = S.useStore(s => (x.sid ? s.drafts.get(x.sid) || "" : ""));
  const sessions = S.useStore(s => s.sessions.data);
  const sessionOf = (id: string) => (sessions || []).find(s => s.id === id);
  const s = x.session, c = x.cmd, r = x.row;
  const name = x.sid ? nameOf(x.sid) : "";
  const age = x.since != null ? ageText(now - x.since) : "";
  let title: ReactNode = "", text: ReactNode = null, extra: ReactNode = null;
  let acts: ReactNode = null;
  let box: ReactNode = null;
  const openBtn = (pri = false) => {
    const off = paneOff(s, board);
    return <button className={"btn" + (pri ? " pri" : "")} disabled={!!off || sbusy.has("focus:s:" + x.sid)} title={off || "Brings its pane forward in herdr"}
      onClick={() => void S.act("focus:s:" + x.sid, "pane.focus", { session: x.sid! }, { done: `${name} is in front in herdr.` })}>Open pane</button>;
  };
  const floorBtn = x.sid && s ? <button className="btn ghost" title="Selects it on the Floor, where its panel opens" onClick={() => openOnFloor(x.sid!)}>Floor</button> : null;
  const cur = eventCursor(x.key);
  const seenBtn = cur ? <button className="btn" disabled={busy.has("seen:" + cur)} title="Marks it and every older notice seen (your inbox cursor)" onClick={() => void A.markSeen(cur, [x.key])}>Mark seen</button> : null;
  const toggle = (label: string, pri: boolean) => <button className={"btn" + (pri ? " pri" : "")} aria-expanded={open || !!draft} onClick={() => A.toggleOpen(x.key, !(open || !!draft))}>{label}</button>;

  if (c && (x.kind === "approve" || x.kind === "suggest")) {
    title = c.kind === "ack" ? "Profile changes" : cap(describe(c, nameOf));
    const from = c.actor ? who(c.actor, nameOf) : "herd";
    const because = why(c);
    if (c.kind === "ack") {
      const files = Array.isArray(c.params.files) ? (c.params.files as { file: string }[]).map(f => f.file) : [];
      text = <>{plural(files.length, "profile file")} changed{files.length ? ": " + shortList(": " + files.join(", ")).slice(2) : ""}. herd keeps running on the copies you last approved until you approve them all.</>;
    } else {
      const yesL = (levelNow || c.level) === "suggest" ? "If you do it" : "If you approve";
      text = <>{capWho(from)} {(levelNow || c.level) === "suggest" ? "suggests it" : "asks"}{because ? ", because " + because : ""}. {yesL}: {yesText(c, s)}{c.expires_at ? " Expires " + ahead(c.expires_at, now) + "." : ""}</>;
      if (c.rendered) extra = <details className="see"><summary>See the text herd types</summary><Quote mono>{c.rendered}</Quote></details>;
      // A clear of a forced Lit lists every hold it would lift, as herd stored them with it.
      if (c.kind === "lit.clear" && holdsOf(c.params.holds).length) extra = <HoldList holds={holdsOf(c.params.holds)} nameOf={nameOf} now={now} />;
    }
    acts = <CmdButtons c={c} rowKey={x.key} board={board} sessionOf={sessionOf} />;
  } else if (x.kind === "reply") {
    title = name;
    const last = typeof said === "string" ? said.split("\n").map(l => l.trim()).filter(Boolean).slice(-2).join(" ") : "";
    text = <>Finished its turn{age ? ` ${age} ago` : ""} and waits for you{s ? ` · ${[s.role, harnessName(s.harness)].filter(Boolean).join(" · ")}` : ""}.</>;
    if (last) extra = <Quote mono>{last}</Quote>;
    const off = replyOff(s);
    acts = <>{off ? null : toggle("Reply", true)}{openBtn()}{floorBtn}</>;
    if ((open || draft) && !off && x.sid) box = <ReplyBox sid={x.sid} name={name} mode="reply" />;
  } else if (x.why === "blocked") {
    const q = s && s.blocked_kind === "question";
    title = q ? `${name} asks` : `${name} waits on a permission prompt`;
    extra = <Quote mono>{(s && s.blocked_text) || r.text || "a prompt in its pane"}</Quote>;
    text = q
      ? <>It asked with herd ask. Reply here and herd types your text once the pane rests, send it a message to read, or answer in the pane.</>
      : <>{harnessName(s && s.harness)} asks to allow this. Answer in the pane: herd never types into a permission prompt. Open pane brings it forward; you can still send it a message to read later.</>;
    const rOff = replyOff(s), mOff = messageOff(s);
    acts = <>{openBtn(!q)}{!q && !mOff ? toggle("Message", false) : null}{floorBtn}</>;
    if (x.sid && (q ? !rOff || !mOff : !mOff) && (open || draft || q)) box = <ReplyBox sid={x.sid} name={name} mode={q ? (rOff ? "message" : mOff ? "reply" : "both") : "message"} />;
  } else {
    // What herd left that is not a prompt: an unknown outcome, a restored session, an unmapped
    // permission mode, a failed turn, a breaker that tripped, a milestone, unread news.
    const what: Record<string, [string, string]> = {
      unknown: ["Unknown outcome", "herd never retries it. Check the pane, then mark it seen."],
      unconfirmed: [`${name || "A session"} needs a look`, herdHolds(s) ? "herd holds it and types nothing into it: its restart starts it in its sandbox again. Mark it seen." : "Check the pane first. herd restarts it with its own flags only after you close a restored pane yourself. Then mark it seen."],
      perm_unknown: [s ? `${name}: permission mode unknown` : "Permission mode unknown", "herd does not know what it may do without asking. Check the pane and its harness settings, then mark it seen."],
      turn_failed: [`${name || "A session"}: a turn failed`, "Its model call failed where herdr showed a finished turn. Check the pane, then mark it seen."],
      breaker: [`${x.item || name || "An item"} is yours again`, "A breaker tripped, so herd stopped working it by itself. Look at the pane, take over or answer it, then clear the breaker on the item's panel to let herd work it again."],
      milestone_blocked: [`${name}: blocked`, "It reported a blocked milestone on its item. Read what it reported."],
      milestone_ready: [`${name}: ready`, "It reported its item ready. Read what it reported."],
      unread: [`${name} has unread news`, "It has not read its news for a while and no wake is pending."],
    };
    const [t, todo] = what[x.why] || [name || cap(x.why.replace(/_/g, " ")), ""];
    title = t;
    text = <>{r.text ? shortList(localTimes(r.text, now)).replace(/([^.!?])$/, "$1.") + " " : ""}{todo}</>;
    const cmdId = /c_[0-9A-HJKMNP-TV-Z]{26}/.exec(r.text || "");
    acts = <>{seenBtn}{s ? openBtn(!seenBtn) : null}{floorBtn}{cmdId ? <a className="btn ghost" href={cmdHref(cmdId[0])}>Details</a> : null}</>;
  }
  const ownOff = c && c.kind !== "ack" && (levelNow || c.level) === "suggest" ? ownBlock(c, sessionOf) : null;
  const note = [levelNow && c ? `The level of ${c.kind} dropped to ${levelNow} since this was filed, so it has no Approve now. Do it now files your own request; Dismiss drops it.` : null, ownOff ? "Do it now is off: " + ownOff : null, ownFail || null].filter(Boolean).join(" ");
  const meta = [x.item, s && s.where].filter(Boolean).join(" · ");
  return (
    <article className={"ib k-" + x.kind + (focus ? " on" : "")} data-key={x.key} tabIndex={0} aria-label={KIND_TAG[x.kind] + ": " + (typeof title === "string" ? title : "")}
      onFocus={() => A.setFocus(x.key)}>
      <div className="tag">{KIND_TAG[x.kind]}{age ? <small>{age}</small> : null}</div>
      <div className="bd">
        <h4>{title}</h4>
        {text ? <p>{text}</p> : null}
        {extra}
        {note ? <p className="warn" role="status">{note}</p> : null}
        {meta || (c && c.kind !== "ack") ? <p className="meta">{meta}{c && c.kind !== "ack" ? <>{meta ? " · " : ""}<a href={cmdHref(c.id)}>Details</a></> : null}</p> : null}
      </div>
      <div className="acts">{acts}</div>
      {box}
    </article>
  );
}
// ------------------------------------------------------------------ for your information, safe to close, orphans

function Fyi({ ib, board, now, nameOf, open, setOpen }: { ib: InboxModel; board: Board; now: number; nameOf: NameOf; open: boolean; setOpen: (v: boolean) => void }) {
  const busy = A.useA(s => s.busy);
  const sbusy = S.useStore(s => s.busy);
  const resolved = A.useA(s => s.resolved);
  const policy = usePolicy();
  const lanes = policy.data ? policy.data.lanes : null;
  const list = ib.notices;
  const unseen = list.length ? Math.max(list.length, board.unseen || 0) : 0;
  // Every row of needs_you that came from the inbox counts, shown or hidden by Settings.
  const held = (board.sections.needs_you || []).filter(r => !resolved.has(r.key));
  const all = fyiSeen(held, list);
  const HELD = "A row in the Inbox is older and is cleared the same way. Look at it and mark it seen first.";
  return (
    <details className="foot fyi" open={open} onToggle={e => setOpen((e.currentTarget as HTMLDetailsElement).open)}>
      <summary>For your information: {unseen ? plural(unseen, "notice") + ", nothing to do." : "no notices."}</summary>
      {list.length ? (
        <>
          <ul className="fyilist">
            {list.map(r => {
              const one = fyiSeen(held, [r]);
              const full = localTimes(r.text || "A notice with no text.", now);
              const short = shortList(full);
              const since = r.since ? Date.parse(r.since) : NaN;
              const step = promoteStep(r.promote, lanes, now);
              return (
                <li key={r.key} data-supervisor={r.supervisor ? r.supervisor.decision : undefined}>
                  <span title={short !== full ? full : undefined}>{short}</span>
                  {r.supervisor && r.supervisor.command ? (
                    <span className="supcmd">
                      <code title="herd never runs it: run it yourself if you agree">{r.supervisor.command}</code>
                      {spawnItem(r.supervisor.command) ? <a className="btn" href={href("start", { plan: spawnItem(r.supervisor.command)!.split("/")[0], item: spawnItem(r.supervisor.command) })} title="The Start form, filled for this item: it does what the command does">Start it</a> : null}
                      <button className="btn ghost" title="Copy the command" onClick={() => copy(r.supervisor!.command!)}>Copy</button>
                    </span>
                  ) : null}
                  <NoticeActs r={r} busy={sbusy} />
                  {step ? <button className="btn promote" id={"promote-" + r.promote!.lane} disabled={sbusy.has("promote:" + r.key)} title={step.title} onClick={() => void S.act("promote:" + r.key, "lane.switch", step.params, { done: c => switchedWords(c.result) })}>{step.label}</button> : null}
                  <small>{[r.session ? nameOf(r.session.id) : null, r.item ? r.item.id : null, Number.isNaN(since) ? null : ago(now - since)].filter(Boolean).join(" · ")}</small>
                  <button className="btn ghost" disabled={!one.cursor || busy.has("seen:" + one.cursor)} title={one.cursor ? "Marks it and every older notice seen" : HELD} onClick={() => one.cursor && void A.markSeen(one.cursor, [r.key])}>Mark seen</button>
                </li>
              );
            })}
          </ul>
          {unseen > list.length ? <p>And {plural(unseen - list.length, "older notice")}, in <a href="#activity">Activity</a>.</p> : null}
          <div className="acts">
            <button className="btn" disabled={!all.cursor || busy.has("seen:" + all.cursor)} title={all.cursor ? undefined : HELD} onClick={() => all.cursor && void A.markSeen(all.cursor, all.keys, all.kept)}>Mark all seen</button>
            <span>{all.kept ? `${plural(all.kept, "notice")} came after a row in the Inbox that needs a look, and ${all.kept === 1 ? "stays" : "stay"} until you mark that row seen.` : "Marking a notice seen also marks every older one seen."}</span>
          </div>
        </>
      ) : <p>Notices herd raises are listed here, apart from what waits for you. None is unread.</p>}
    </details>
  );
}

/** The buttons of a notice herd raises about something you can do at once: herd starts no
 * reviewer past [reviews] rounds (Start a reviewer, review.start on the head it names), or an
 * issue lists no acceptance criteria, so herd won't start its item by itself (the issue, and
 * the Start form for the item). */
function NoticeActs({ r, busy }: { r: BoardRow; busy: Set<string> }) {
  const n = r.notice, item = r.item ? r.item.id : null;
  if (!n || !item) return null;
  if (n.kind === "review" && n.sha) {
    const key = "review:" + r.key;
    return <button className="btn promote" id={"review-" + item.replace(/\W/g, "-")} disabled={busy.has(key)} title={`Starts a reviewer for ${item} at ${n.sha.slice(0, 7)} now, past the rounds [reviews] allows herd`}
      onClick={() => void S.act(key, "review.start", { item, sha: n.sha! }, { running: `Starting a reviewer for ${item}. Its tile shows on the Floor.`, done: `Started a reviewer for ${item}.` })}>Start a reviewer</button>;
  }
  if (n.kind === "intake") {
    const url = issueUrl(n.url);
    return (
      <span className="supcmd">
        {url ? <a className="btn" href={url} target="_blank" rel="noopener noreferrer" title="Add a Done when section or a checklist to the issue">Open the issue ↗</a> : null}
        <a className="btn promote" href={href("start", { plan: item.split("/")[0], item })} title="herd doesn't start it by itself; the Start form starts its worker now">Start it anyway</a>
      </span>
    );
  }
  return null;
}

function More({ board, nameOf, hiddenRepos }: { board: Board; nameOf: NameOf; hiddenRepos: Set<string> }) {
  const confirm = A.useA(s => s.confirm);
  const busy = S.useStore(s => s.busy);
  const close = (board.sections.safe_to_close || []).filter(r => r.session);
  const orphans = (((board as Board & { orphans?: OrphanRow[] }).orphans) || []).filter(o => !hiddenRepos.has(String(o.pr || "").split("#")[0] || ""));
  const decided = (board.supervisor && board.supervisor.decided) || [];
  return (
    <div className="card more">
      {board.supervisor && (board.supervisor.mode === "on_shift" || decided.length) ? (
        <details className="foot" id="home-decided">
          <summary>Decided without you <b>{decided.length}</b></summary>
          {decided.length ? <ul className="fyilist">{decided.map(d => {
            const about = d.session ? nameOf(d.session) : d.item;
            const key = "undo:" + d.command;
            return (
              <li key={d.command} data-kind={d.kind}>
                <span>{d.kind}{about ? " " + about : ""}{d.text ? ": " + d.text : ""} <small>{[d.status, clock(d.at)].join(" · ")}</small></span>
                {d.undo
                  ? <button className="btn" disabled={busy.has(key)} title="Takes back what herd's supervisor did"
                    onClick={() => void S.act(key, d.undo!.kind, d.undo!.params as never, { done: `${d.undo!.label}: done.`, running: `${d.undo!.label}.` })}>{d.undo.label}</button>
                  : <small>{d.undone ? "undone" : "can't be undone: " + (d.why_not || "no undo")}</small>}
              </li>
            );
          })}</ul> : <p>herd's supervisor ran nothing without you in the last day. On shift, what it starts, stops or holds Lit at levels that need no click shows here.</p>}
        </details>
      ) : null}
      <details className="foot">
        <summary>Safe to close <b>{close.length}</b></summary>
        {close.length ? <ul className="fyilist">{close.map(r => {
          const sid = r.session!.id;
          const nm = nameOf(sid);
          return (
            <li key={r.key}>
              <span>{nm} <small>{[r.session!.role, r.item && r.item.id].filter(Boolean).join(" · ")}</small></span>
              <span className="acts">
                {confirm === "close:" + sid
                  ? <><button className="btn danger" disabled={busy.has("close:" + sid)} onClick={() => { A.setConfirm(null); void S.act("close:" + sid, "session.close", { session: sid }, { done: `Closed ${nm}.`, running: `Closing ${nm}.` }); }}>Confirm close</button><button className="btn ghost" onClick={() => A.setConfirm(null)}>Cancel</button></>
                  : <button className="btn" title="Closes this session: herd types its exit and waits for the pane to end" onClick={() => A.setConfirm("close:" + sid)}>Close</button>}
              </span>
            </li>
          );
        })}</ul> : <p>Nothing is safe to close. Sessions whose item is done or closed, or routines that finished, show here.</p>}
      </details>
      <details className="foot">
        <summary>Orphans <b>{orphans.length}</b></summary>
        {orphans.length ? <ul className="fyilist">{orphans.map(o => {
          const [repo, num] = String(o.pr || "").split("#");
          return (
            <li key={o.item + o.pr}>
              <span>{o.item} <small>{o.pr}: {o.why}</small></span>
              <button className="btn" disabled={busy.has("pr:" + o.pr)} title="A worktree on its branch and an agent to review it; pick another task on the PRs screen"
                onClick={() => void S.act("pr:" + o.pr, "pr_session.start" as Kind, { repo, pr: Number(num), task: "review" } as never, { running: `Starting a session on ${o.pr}. Its tile shows on the Floor.`, done: `Started a session on ${o.pr}.` })}>Start a session</button>
            </li>
          );
        })}</ul> : <p>No orphans. Items with an open PR and no session show here.</p>}
      </details>
    </div>
  );
}

// ------------------------------------------------------------------ the runway and the plans

function Runway({ prs, forge, m, hiddenRepos }: { prs: Pr[] | undefined; forge: string | null; m: FloorModel; hiddenRepos: Set<string> }) {
  const busy = S.useStore(s => s.busy);
  const list = runway((prs || []).filter(p => !hiddenRepos.has(p.repo)));
  const tiles = new Map(m.tiles.filter(t => t.session).map(t => [t.session!.id, t]));
  const sidOf = (p: Pr) => (p.session == null ? null : typeof p.session === "string" ? p.session : p.session.id);
  return (
    <div className="card" id="runway">
      {!prs ? <p className="empty pad">Loading your PRs.</p> : !list.length ? <p className="empty pad">{forge && forge !== "ok" ? `The forge is ${forge}: no PR facts yet.` : "No open PRs."}</p> : null}
      {list.map(p => {
        const sid = sidOf(p);
        const t = sid ? tiles.get(sid) : undefined;
        const need = needOf(p);
        const s = t && t.session;
        const canNudge = !!(need && s && t!.kind === "herd" && s.state === "live" && !refused(s, "session.wake"));
        const url = prUrl(p.url);
        return (
          <div className="mini rw" key={p.repo + "#" + p.number}>
            <div className="minw0">
              <div className="t" title={p.title}>{p.title || p.repo + "#" + p.number}</div>
              <div className="m"><GateLights pr={p} /> {p.repo.split("/").pop()}#{p.number}{t ? " · via " + t.name : ""}{prReason(p) ? " · " + prReason(p) : ""}</div>
            </div>
            {canNudge
              ? <button className="btn" disabled={busy.has(need!.kind + ":" + sid)} title={`Asks ${t!.name} to ${need!.label.toLowerCase()}`} onClick={() => void S.act(need!.kind + ":" + sid, need!.kind, { session: sid! }, { done: `Nudged ${t!.name}.`, running: "The nudge is typed once the pane rests." })}>{need!.label}</button>
              : url ? <a className="btn" href={url} target="_blank" rel="noopener noreferrer" title="Review and comments happen on GitHub; herd merges from the item's panel where [merge] names the repository">Open ↗</a> : <span />}
          </div>
        );
      })}
      <div className="foot">herd merges only where your [merge] names the repository; elsewhere you merge on GitHub. <a href="#prs">All PRs</a></div>
    </div>
  );
}

function Plans({ board, m }: { board: Board; m: FloorModel }) {
  const plans = board.plans.map(p => {
    const total = Object.values(p.counts || {}).reduce((a, b) => a + (Number(b) || 0), 0);
    const done = (p.counts.done || 0) + (p.counts.closed || 0);
    return { p, total, done };
  }).filter(x => x.total > 0 || x.p.planner);
  return (
    <div className="card" id="miniplans">
      {plans.length ? plans.map(({ p, total, done }) => (
        <div className="mini" key={p.id} style={css({ "--pc": planColor(m, p.id) })}>
          <span className="code">{planCode(p.id, p.title)}</span>
          <div className="minw0">{p.title || p.id}<div className="pb" role="progressbar" aria-label={`${p.title || p.id}: ${done} of ${total} items done`} aria-valuemin={0} aria-valuemax={total} aria-valuenow={done}><i style={css({ width: (total ? (done / total) * 100 : 0) + "%" })} /></div></div>
          <span className="n">{done}/{total}</span>
        </div>
      )) : <p className="empty pad">No plans with items yet. <a href="#plans">New plan</a> on Plans registers one; its planner files the items, or you add them.</p>}
    </div>
  );
}

// ------------------------------------------------------------------ the sentence

function Brief({ ib, prs }: { ib: InboxModel; prs: Pr[] | undefined }) {
  const blocked = ib.rows.filter(x => x.why === "blocked").length;
  const left = ib.counts.left - blocked;
  const parts: [number, string, string][] = [
    [ib.counts.approve, plural(ib.counts.approve, "approval"), "c-you"],
    [left, plural(left, "thing herd left", "things herd left"), "c-review"],
    [ib.counts.suggest, plural(ib.counts.suggest, "suggestion"), "c-merged"],
    [ib.counts.reply, plural(ib.counts.reply, "reply", "replies"), "c-work"],
  ];
  const shown = parts.filter(p => p[0] > 0);
  const ready = prs ? prs.filter(canMerge).length : 0;
  const waits: ReactNode[] = [];
  shown.forEach((p, i) => { if (i) waits.push(i === shown.length - 1 ? " and " : ", "); waits.push(<em key={p[1]} className={p[2]}>{p[1]}</em>); });
  const one = shown.length === 1 && shown[0]![0] === 1;
  return (
    <h1 className="brief">
      {blocked ? <><em className="c-you">{plural(blocked, "agent")}</em> {blocked === 1 ? "is" : "are"} blocked. </> : "Nothing is blocked. "}
      {shown.length ? <>{waits} {one ? "waits" : "wait"} for you</> : "Nothing waits for you"}
      {prs && ready ? <>, and <em className="c-ready">{plural(ready, "PR")}</em> can merge.</> : "."}
    </h1>
  );
}

// ------------------------------------------------------------------ the screen

const KEYS_HINT = "j k move · a approve · r reply · e done · Enter first button";

export function Home() {
  const ib = useInbox();
  const board = ib.board;
  const boardE = S.useStore(s => s.board);
  const sessions = ib.sessions;
  const layout = S.useStore(s => s.layout.data);
  const prsList = S.useStore(s => s.prs.data);
  const hiddenList = S.useStore(s => s.settings.data && s.settings.data.hidden);
  const kind = A.useA(s => s.kind);
  const focus = A.useA(s => s.focus);
  const now = useNow(30000);
  const nameOf = useNames();
  const [fyiOpen, setFyiOpen] = useState(false);
  const hiddenRepos = useMemo(() => new Set(hiddenList || []), [hiddenList]);
  const m = useMemo(() => floorModel(layout, sessions, board, prsList, now), [layout, sessions, board, prsList, now]);
  const rows = kind ? ib.rows.filter(x => x.kind === kind) : ib.rows;
  const prs = prsList ? prsList.prs.filter(p => !hiddenRepos.has(p.repo)) : undefined;

  // The replied sessions' last lines, read when the set of them changes.
  const replyPanes = ib.rows.filter(x => x.kind === "reply" && started(x.session) && x.session!.pane).map(x => x.session!.pane!).sort().join(" ");
  useEffect(() => { if (replyPanes && board && board.herdr === "connected") void A.peekReplied(replyPanes.split(" ")); }, [replyPanes, board && board.herdr]);

  // j and k move between rows, a approves, r opens the reply box, e is done (Dismiss or Mark
  // seen), Enter presses the first button.
  const rowsRef = useRef(rows);
  rowsRef.current = rows;
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.metaKey || e.ctrlKey || e.altKey) return;
      const t = e.target as HTMLElement;
      if (t && (t.tagName === "INPUT" || t.tagName === "TEXTAREA" || t.tagName === "SELECT" || t.isContentEditable)) return;
      const list = rowsRef.current;
      if (!list.length) return;
      const cur = A.getA().focus;
      const i = Math.max(0, list.findIndex(x => x.key === cur));
      const el = (k: string) => document.querySelector<HTMLElement>(`.ib[data-key="${CSS.escape(k)}"]`);
      const btn = (k: string, re: RegExp) => [...(el(k)?.querySelectorAll<HTMLButtonElement | HTMLAnchorElement>(".acts .btn") || [])].find(b => re.test(b.textContent || "") && !(b as HTMLButtonElement).disabled);
      if (e.key === "j" || e.key === "k") {
        e.preventDefault();
        const n = list[Math.min(list.length - 1, Math.max(0, cur == null ? 0 : i + (e.key === "j" ? 1 : -1)))]!;
        A.setFocus(n.key);
        el(n.key)?.focus();
        el(n.key)?.scrollIntoView({ block: "nearest" });
        return;
      }
      if (cur == null) return;
      if (e.key === "a") { const b = btn(cur, /^(Approve|Yes, approve|Review)/); if (b) { e.preventDefault(); b.click(); } else S.toast("Nothing to approve on this row."); }
      else if (e.key === "r") { const b = btn(cur, /^(Reply|Message)$/); if (b && b.getAttribute("aria-expanded") !== "true") b.click(); setTimeout(() => el(cur)?.querySelector("textarea")?.focus(), 30); e.preventDefault(); }
      else if (e.key === "e") { const b = btn(cur, /^(Dismiss|Mark seen)$/); if (b) { e.preventDefault(); b.click(); } }
      else if (e.key === "Enter" && t && t.classList.contains("ib")) { const b = el(cur)?.querySelector<HTMLElement>(".acts .btn:not(:disabled)"); if (b) { e.preventDefault(); b.click(); } }
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, []);

  if (!board) return <section className="view home"><p className="stamp">{boardE.error ? boardE.error.message : "Loading."}</p></section>;
  const live = (sessions || []).filter(s => s.state === "live" || s.state === "starting").length;
  const planN = board.plans.filter(p => p.id !== "adhoc").length;
  const bad = m.tiles.filter(t => t.st === "bad");
  const failing = bad.length ? `${bad.length === 1 ? "One" : bad.length} failing: ${bad.slice(0, 2).map(t => `${t.name}, ${t.lead.toLowerCase()}${t.say ? " " + t.say : ""}`).join("; ")}${bad.length > 2 ? " and more" : ""}.` : null;
  const forgeNote = board.forge !== "ok" ? `The forge is ${board.forge}${board.forge_why ? ": " + board.forge_why : ""}.` : null;
  const chips: [InboxKind | null, string, number][] = [[null, "All", ib.total], ...KIND_ORDER.map(k => [k, KIND_CHIP[k], ib.counts[k]] as [InboxKind, string, number])];

  return (
    <section className="view home">
      <p className="stamp">{stampOf(now)} · {plural(live, "session")} · {plural(planN, "plan")}{board.paused ? " · paused" : ""}{board.supervisor && board.supervisor.mode !== "off" ? <> · <a href="#settings&s=auto" id="home-supervisor">{supervisorWords(board.supervisor)}</a></> : null}</p>
      <Brief ib={ib} prs={prs} />
      <HomeSetup />
      {failing || forgeNote ? <p className="stamp">{[failing, forgeNote].filter(Boolean).join(" ")}</p> : <p className="stamp" />}
      <div className="cols">
        <div className="minw0">
          <h2 className="h">Inbox <small className="hide-sm">{KEYS_HINT}</small><a href="#activity">what herd did on its own</a></h2>
          <div className="bar" id="ibf" role="toolbar" aria-label="Inbox kinds">
            {chips.map(([k, label, n]) => <button key={label} className="chip" aria-pressed={kind === k} onClick={() => A.setKind(k)}>{label}<b>{n}</b></button>)}
          </div>
          <div className="card" id="inbox">
            {rows.map(x => <Row key={x.key} x={x} nameOf={nameOf} board={board} now={now} focus={focus === x.key} />)}
            {!rows.length ? (
              <div className="ibempty">
                <p>{kind ? `No ${KIND_CHIP[kind].toLowerCase()} wait for you.` : "Nothing waits for you."} herd keeps watching and puts anything new here.</p>
                {ib.notices.length ? <button className="linkish" onClick={() => setFyiOpen(true)}>{plural(Math.max(ib.notices.length, board.unseen || 0), "notice")} to read</button> : null}
              </div>
            ) : null}
            {ib.hidden ? <div className="foot"><a href="#settings">{plural(ib.hidden, "row")} hidden by Settings</a></div> : null}
            <Fyi ib={ib} board={board} now={now} nameOf={nameOf} open={fyiOpen} setOpen={setFyiOpen} />
          </div>
          <More board={board} nameOf={nameOf} hiddenRepos={hiddenRepos} />
        </div>
        <div className="stack">
          <div><h2 className="h">Merge runway <small>CI · review · base · threads</small><a href="#prs">all PRs</a></h2><Runway prs={prs} forge={prsList ? prsList.forge : null} m={m} hiddenRepos={hiddenRepos} /></div>
          <div><h2 className="h">Plans<a href="#plans">open plans</a></h2><Plans board={board} m={m} /></div>
        </div>
      </div>
    </section>
  );
}
