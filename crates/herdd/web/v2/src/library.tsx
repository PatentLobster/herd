// The Library, after v1's: pages agents made, from the
// artifacts store (library.list). Category chips with counts and an Open sessions chip, a
// search (`/` focuses it, Esc clears it), a sort, Cards with each page's preview (a picture
// herdd serves at /api/thumb/...) or a List, and on each the session that made it: open (a link
// to its panel on the Floor), or closed with Copy resume. A page opens in a sandboxed frame from
// the content host, with the sessions that made it (library.get) and the owner's comments, as
// text, with a box for a new one (library.comment).

import { useEffect, useState } from "react";
import { FloorLink } from "./plans";
import { css, useNow } from "./shared";
import * as S from "./store";
import type { ArtifactFull, ArtifactPage, Session } from "./types";
import { sessionName } from "./words";
import {
  CAT_ORDER, LIB_SORTS, ago, catColor, commentState, copy, day, harnessName, href, libFilter, loadPage, pageUrl, pasteSafe, plural,
  postComment, setUI, thumbUrl, updatedToday, useHashParams, useLoad, useSlashFocus, useWork, versionWords,
} from "./work";

// The sandbox of the page frame: the page's own scripts, popups, dialogs, downloads and forms;
// never allow-same-origin. The content host sends the same flags in its own policy.
const FRAME_SANDBOX = "allow-scripts allow-popups allow-popups-to-escape-sandbox allow-modals allow-downloads allow-forms";

type Live = { id: string; name: string | null; role?: string | null; where?: string | null; status?: string | null; state?: string | null };

/** The open session that made an artifact: herdd names it (live_session), sessions.list says
 * whether it is still open and where its pane is. Before sessions.list answers, herdd's word. */
function liveOf(a: ArtifactFull, byId: Map<string, Session> | null): Live | null {
  const l = a.live_session;
  if (!l || !l.id) return null;
  if (!byId) return l;
  const s = byId.get(l.id);
  return s && (s.state === "starting" || s.state === "live") ? { id: s.id, name: sessionName(s), role: s.role, where: s.where, status: s.status, state: s.state } : null;
}

const resumeText = (s: { resume: string | null; id: string | null } | null) => pasteSafe((s && (s.resume || s.id)) || "");
const whenTitle = (a: ArtifactFull, now: number) => `created ${day(a.created, now) || "unknown"} · updated ${day(a.updated, now) || "unknown"}`;

/** The session line of a card or a row. */
function Own({ a, live }: { a: ArtifactFull; live: Live | null }) {
  if (live) {
    const st = live.state === "starting" ? "work" : live.status === "working" ? "work" : live.status === "blocked" ? "you" : "rest";
    return (
      <FloorLink sid={live.id} className={"from on s-" + st}>
        <span className="dot" /><b>{live.name || live.id}</b><span>{[live.role, live.where].filter(Boolean).join(" · ") || "open"}</span>
      </FloorLink>
    );
  }
  const ss = a.session;
  const resume = resumeText(ss);
  if (ss && resume) {
    return (
      <span className="from">
        <span className="dot" /><span title={ss.id ? "Session " + ss.id : undefined}>session closed</span>
        <button className="btn" title={ss.resume ? "Copies the command that resumes this conversation" : "herd does not know its folder, so only the id is copied"} onClick={() => copy(resume)}>{ss.resume ? "Copy resume" : "Copy id"}</button>
      </span>
    );
  }
  return <span className="from"><span className="dot" /><span>{ss ? "session closed" : "no session recorded"}</span></span>;
}

/** The page preview, or a placeholder in the category's colour saying why there is none. */
function Thumb({ a }: { a: ArtifactFull }) {
  const note = !a.has_page ? "No page" : a.thumb ? "" : a.thumb_state === "making" ? "Making a preview" : "No preview";
  const src = thumbUrl(a.thumb);
  return (
    <a className="th" href={href("library", { page: a.path })} tabIndex={-1} aria-hidden="true">
      <b>{a.title || a.path}</b><i /><i /><i />
      {note ? <span className={"phnote" + (a.thumb_state === "making" ? " making" : "")}>{note}</span> : null}
      {src ? <img src={src} alt="" loading="lazy" decoding="async" onError={e => { e.currentTarget.hidden = true; }} /> : null}
    </a>
  );
}

/** The version, who made it and how many comments it has, as one quiet line. */
function Version({ a }: { a: ArtifactFull }) {
  const v = [versionWords(a), a.comment_count ? plural(a.comment_count, "comment") : ""].filter(Boolean).join(" · ");
  return v ? <small className="wk-ver">{v}</small> : null;
}

function Card({ a, live, cur, now }: { a: ArtifactFull; live: Live | null; cur: boolean; now: number }) {
  return (
    <article className="card art" style={css({ "--cc": catColor(a.category) })} aria-current={cur ? "true" : undefined} data-path={a.path}>
      <Thumb a={a} />
      <div className="bd">
        <div className="cat">{a.category}<span title={whenTitle(a, now)}>{ago(a.updated || a.created, now)}</span></div>
        <h4><a href={href("library", { page: a.path })}>{a.title || a.path}</a></h4>
        {a.description ? <p>{a.description}</p> : null}
        <Version a={a} />
        <Own a={a} live={live} />
      </div>
    </article>
  );
}

function ListRow({ a, live, cur, now }: { a: ArtifactFull; live: Live | null; cur: boolean; now: number }) {
  return (
    <div className="wk-lrow" role="row" style={css({ "--cc": catColor(a.category) })} aria-current={cur ? "true" : undefined} data-path={a.path}>
      <div className="wk-lt" role="cell"><a href={href("library", { page: a.path })}>{a.title || a.path}</a><p>{a.description || a.path}</p><Version a={a} /></div>
      <span className="wk-lc" role="cell">{a.category}</span>
      <div className="wk-lo" role="cell"><Own a={a} live={live} />{a.has_page ? null : <span className="chip">no page</span>}</div>
      <span className="age" role="cell" title={whenTitle(a, now)}>{ago(a.updated || a.created, now)}</span>
    </div>
  );
}

/** The owner's comments on the artifact, as text, and a box for a new one. herd sends new comments
 * to the open session that made it as one message, once the owner has stopped for a while. */
function Comments({ a, path, now }: { a: ArtifactPage; path: string; now: number }) {
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const thread = a.comments || [];
  const waiting = thread.some(c => c.state === "waiting");
  // While one waits to be sent, the page is read again so its state follows.
  useEffect(() => {
    if (!waiting) return;
    const t = setTimeout(() => loadPage(path), 3000);
    return () => clearTimeout(t);
  }, [waiting, path, a]);
  const to = a.comment_to;
  const quiet = Math.round(a.comment_quiet_s || 0);
  const where = to
    ? `herd sends new comments to ${to.name || to.id} as one message, once you stop for ${quiet} s.`
    : a.comment_note || "herd sends comments nowhere for this artifact.";
  const send = async () => {
    if (!text.trim() || busy) return;
    setBusy(true);
    if (await postComment(path, text)) setText("");
    setBusy(false);
  };
  return (
    <div className="wk-comments" aria-label="Comments">
      <div className="h">Comments{thread.length ? <small>{thread.length}</small> : null}</div>
      {thread.length ? (
        <ol>
          {thread.map(c => (
            <li key={c.id} className={"st-" + c.state}>
              <div className="who"><b>{c.author === "owner" ? "You" : c.author}</b><span title={c.at}>{day(c.at, now)}</span><span className="wk-cstate">{commentState(c)}</span></div>
              <p>{c.text}</p>
              {c.note ? <small>{c.note}</small> : null}
            </li>
          ))}
        </ol>
      ) : null}
      <p className="wk-desc">{where}</p>
      <form className="reply" onSubmit={e => { e.preventDefault(); void send(); }}>
        <textarea aria-label="A comment on this artifact" placeholder="Leave a comment for the session that made this" maxLength={4096} value={text} onChange={e => setText(e.target.value)}
          onKeyDown={e => { if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) { e.preventDefault(); void send(); } }} />
        <button className="btn" type="submit" disabled={busy || !text.trim()}>Comment</button>
      </form>
    </div>
  );
}

function Viewer({ path, byId, now }: { path: string; byId: Map<string, Session> | null; now: number }) {
  useEffect(() => { loadPage(path); }, [path]);
  const e = useWork(s => s.pages.get(path));
  const a: ArtifactPage | undefined = e && e.data;
  if (!a) {
    return (
      <div className="card wk-viewer">
        <p className="empty">{e && e.error ? e.error.message : "Loading the page."}</p>
        <a className="btn ghost" href="#library">Close</a>
      </div>
    );
  }
  const url = pageUrl(a.url);
  const links = Object.entries(a.links || {});
  return (
    <div className="card wk-viewer" style={css({ "--cc": catColor(a.category) })} aria-label={"Page: " + (a.title || a.path)}>
      <header>
        <h2>{a.title || a.path}</h2>
        <span className="wk-cat">{a.category}</span>
        <small>updated {day(a.updated, now)}{versionWords(a) ? " · " + versionWords(a) : ""}</small>
        <span className="sp" />
        {url ? <a className="btn" href={url} target="_blank" rel="noopener noreferrer">Open in new tab</a> : null}
        <a className="btn ghost" href="#library">Close</a>
      </header>
      {a.description ? <p className="wk-desc">{a.description}</p> : null}
      <div className="wk-made">
        <div className="h">Made by</div>
        {(a.sessions || []).length ? a.sessions.map((s, n) => {
          const resume = resumeText(s);
          const hs = s.herd_session;
          const open = hs && byId && byId.has(hs.id);
          return (
            <div key={(s.id || "") + n} className="wk-sess-line">
              <div>
                <b>{harnessName(s.harness)}</b>
                <span className="mono">{s.id ? "session " + s.id : "no session id recorded"}</span>
                {hs ? (open ? <FloorLink sid={hs.id} className="btn">Open session panel</FloorLink> : <small>{(hs.name || hs.id) + " · " + (hs.state || "closed")}</small>) : null}
              </div>
              {resume ? (
                <div>
                  <code>{resume}</code>
                  <button className="btn" title={s.resume ? "Copies the command that resumes this conversation" : "herd does not know its folder, so only the id is copied"} onClick={() => copy(resume)}>{s.resume ? "Copy resume" : "Copy id"}</button>
                </div>
              ) : null}
            </div>
          );
        }) : <p className="empty">No session was recorded for this artifact.</p>}
      </div>
      <Comments a={a} path={path} now={now} />
      {links.length ? <p className="wk-desc">Links: {links.map(([k, v], n) => <span key={k} className="mono" title={String(v)}>{(n ? ", " : "") + k + " " + v}</span>)}</p> : null}
      {url
        ? <iframe className="wk-frame" sandbox={FRAME_SANDBOX} referrerPolicy="no-referrer" title={"Page: " + (a.title || a.path)} src={url} />
        : <p className="empty">This artifact has no page (no index.html). Its files are in the store folder {path}.</p>}
    </div>
  );
}

export function Library() {
  useLoad("library");
  useSlashFocus("wk-libq");
  const p = useHashParams();
  const ui = useWork(s => s.ui);
  const e = useWork(s => s.library);
  const sessions = S.useStore(s => s.sessions.data);
  const now = useNow();
  const path = p.page || null;
  const d = e.data;
  const byId = sessions ? new Map(sessions.map((x): [string, Session] => [x.id, x])) : null;
  // A page opens above the cards: bring it into view.
  useEffect(() => { if (path) window.scrollTo(0, 0); }, [path]);

  if (!d || !d.available) {
    return (
      <section className="view wk-lib" aria-label="Library">
        {!d ? <p className="stamp">{e.error ? "The Library could not be read: " + e.error.message : "Loading the library."}</p>
          : <div className="card"><p className="empty wk-pad">No artifacts store is in use. {d.why || ""}</p></div>}
      </section>
    );
  }
  const all = d.artifacts || [];
  const live = (a: ArtifactFull) => liveOf(a, byId);
  const rows = libFilter(all, ui.libQ, ui.libCat, { open: ui.libOpen, sort: ui.libSort, live });
  const by: Record<string, number> = {};
  for (const a of all) by[a.category] = (by[a.category] || 0) + 1;
  const cats = CAT_ORDER.filter(c => by[c]).concat(Object.keys(by).filter(c => !CAT_ORDER.includes(c)).sort());
  const liveN = all.filter(live).length;
  const mismatch = d.links_base && d.content_origin && d.links_base !== d.content_origin;
  const port = String(d.content_origin || "").split(":").pop();
  const filtered = ui.libQ || ui.libCat || ui.libOpen;
  let body;
  if (!all.length) body = <div className="card"><p className="empty wk-pad">No pages yet. Agents publish with the artifacts command.</p></div>;
  else if (!rows.length) {
    body = (
      <div className="card wk-pad">
        <p className="empty">{ui.libQ ? `No artifacts match “${ui.libQ}”.` : "No artifacts match these filters."}</p>
        {filtered ? <button className="btn" onClick={() => setUI({ libQ: "", libCat: "", libOpen: false })}>Clear search and filters</button> : null}
      </div>
    );
  } else if (ui.libView === "list") {
    body = (
      <div className="card wk-lrows" role="table" aria-label="Artifacts">
        <div className="wk-lrow wk-lh" role="row">{["Title", "Category", "Session", "Updated"].map(x => <span key={x} role="columnheader">{x}</span>)}</div>
        {rows.map(a => <ListRow key={a.path} a={a} live={live(a)} cur={path === a.path} now={now} />)}
      </div>
    );
  } else {
    body = <div className="lib">{rows.map(a => <Card key={a.path} a={a} live={live(a)} cur={path === a.path} now={now} />)}</div>;
  }
  return (
    <section className="view wk-lib" aria-label="Library">
      {path ? <Viewer path={path} byId={byId} now={now} /> : null}
      <p className="stamp">
        {`${plural(all.length, "artifact")} · ${liveN} from open sessions · ${updatedToday(all, now)} updated in the last day`}
        {d.skipped ? ` · ${plural(d.skipped, "folder")} could not be read: run artifacts doctor` : ""}
      </p>
      <div className="bar" role="group" aria-label="Filter artifacts">
        <button className="chip" aria-pressed={!ui.libCat} onClick={() => setUI({ libCat: "" })}>All<b>{all.length}</b></button>
        {cats.map(c => (
          <button key={c} className="chip" aria-pressed={ui.libCat === c} style={css({ "--pc": catColor(c) })} onClick={() => setUI({ libCat: ui.libCat === c ? "" : c })}>
            <span className="sw" />{c}<b>{by[c]}</b>
          </button>
        ))}
        <button className="chip" aria-pressed={ui.libOpen} title="Artifacts whose session is open now" onClick={() => setUI({ libOpen: !ui.libOpen })}>
          <span className="sw wk-sw-live" />Open sessions<b>{liveN}</b>
        </button>
      </div>
      <div className="bar">
        <input className="search" id="wk-libq" type="search" value={ui.libQ} placeholder="Search titles, descriptions, sessions  ( / )" aria-label="Search artifacts" autoComplete="off"
          onChange={ev => setUI({ libQ: ev.target.value })} onKeyDown={ev => { if (ev.key === "Escape" && ui.libQ) { ev.stopPropagation(); setUI({ libQ: "" }); } }} />
        <span className="sp" />
        <label className="ctl">Sort <select value={ui.libSort} aria-label="Sort artifacts" onChange={ev => setUI({ libSort: ev.target.value })}>
          {LIB_SORTS.map(([k, t]) => <option key={k} value={k}>{t}</option>)}
        </select></label>
        <span className="seg" role="group" aria-label="Layout">
          <button aria-pressed={ui.libView === "cards"} onClick={() => setUI({ libView: "cards" })}>Cards</button>
          <button aria-pressed={ui.libView === "list"} onClick={() => setUI({ libView: "list" })}>List</button>
        </span>
      </div>
      {mismatch ? (
        <p className="line bad"><b>Links from the artifacts command will not open here.</b> It prints {d.links_base}/a/..., but herd serves pages at {d.content_origin}/a/.... Set <code>serve.port = {port}</code> in the artifacts config.</p>
      ) : null}
      {e.error ? <p className="line bad">{e.error.message}</p> : null}
      {body}
    </section>
  );
}
