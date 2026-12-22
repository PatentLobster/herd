// PRs, after v1's /prs: the owner's open pull requests as the
// forge last read them (prs.list), grouped by what they need, by repository or by plan, with a
// search. A row: the title (a link to the PR on the forge), its reference, ticket, branch and
// size, four gate lights (CI, review, base, threads) and one reason in words, the plan item and
// the session herd started that hold it, its age, and its acts: a nudge per need typed into its
// worker, Start a session (pr_session.start) when none holds it, a waiting command's link to
// Home, Merge… (the item's panel, where herd checks the merge first) for a ready item, Refresh
// (facts.refresh of its item) and Open on GitHub.

import { useEffect } from "react";
import { refreshFacts } from "./edit";
import { FloorLink } from "./plans";
import { css, planColor, useNow } from "./shared";
import * as S from "./store";
import type { FloorModel } from "./words";
import type { PrFull, PrsFull, Session, WorkKindParams } from "./types";
import { gatesOf, sessionName } from "./words";
import {
  NUDGES, TASKS, actW, ago, ageShort, href, plural, prFilter, prGroups, prReason, prTasks, prUrl, setUI, shownPrs, startTask,
  useHashParams, useSlashFocus, useWork,
} from "./work";

const WEEK = 7 * 86400000;

function Gates({ pr }: { pr: PrFull }) {
  const g = gatesOf(pr);
  const t = ["CI", "review", "base", "threads"].map((n, i) => n + ": " + ({ "": "ok", n: "failing", w: "waiting", o: "not yet" } as Record<string, string>)[g[i]!]).join(", ");
  return <span className="gates" title={t} aria-label={t}>{g.map((c, i) => <i key={i} className={c || undefined} />)}</span>;
}

interface Ctx { byId: Map<string, Session>; pm: FloorModel; now: number; busy: Set<string>; tasks: Record<string, string> }

/** The plan item and the session that hold a PR. */
function Holder({ pr, c }: { pr: PrFull; c: Ctx }) {
  const s = pr.session;
  const live = s ? c.byId.get(s.id) : undefined;
  return (
    <div className="ses">
      {pr.item ? <a className="wk-item-chip" href={href("plans", { item: pr.item.id })} style={css({ "--pc": pr.item.plan !== "adhoc" ? planColor(c.pm, pr.item.plan) : undefined })} title={`Item ${pr.item.id} (${pr.item.state})`}>{pr.item.id}</a> : null}
      {s ? <FloorLink sid={s.id} className="wk-sess">{s.name || s.id}{" · " + (live ? (live.status === "idle" || live.status === "done" ? "resting" : live.status || live.state) : s.status || s.state)}</FloorLink>
        : pr.state === "open" ? <span className="wk-nos">no session</span> : null}
    </div>
  );
}

function Acts({ pr, c }: { pr: PrFull; c: Ctx }) {
  const out = [];
  const s = pr.session;
  const ref = `${pr.repo}#${pr.number}`;
  for (const w of pr.commands.filter(x => x.status === "suggested")) {
    out.push(<a key={w.id} className="btn you" href="#home" title={`${w.kind} waits for you in Home`}>{w.kind === "pr_session.start" ? "Start waits" : "Nudge waits"}</a>);
  }
  if (s) {
    // What sessions.list says the act check would refuse for typing into this pane.
    const live = c.byId.get(s.id);
    const un = (live && live.unavailable) || {};
    const off = live && live.restored ? "restored without herd's flags" : un["session.wake"] || un["pane.reply"] || null;
    const need = prTasks(pr);
    for (const [task, kind, label] of NUDGES) {
      if (!need.includes(task)) continue;
      const key = kind + ":" + s.id;
      out.push(
        <button key={kind} className="btn" disabled={!!off || c.busy.has(key)}
          title={off ? "herd cannot type into this pane: " + off : `Types herd's ${kind} line into ${s.name || s.id} when its pane rests`}
          onClick={() => void actW(key, kind, { session: s.id }, { running: "The nudge is typed once the pane rests.", done: `Nudged ${s.name || s.id}.` })}>{label}</button>,
      );
    }
  } else if (pr.state === "open") {
    const chosen = c.tasks[ref] || startTask(pr);
    const key = `pr:${ref}:${chosen}`;
    out.push(
      <span key="start" className="wk-start">
        <select value={chosen} aria-label={`Task for a new session on ${ref}`} onChange={e => setUI({ prTask: { ...c.tasks, [ref]: e.target.value } })}>
          {TASKS.map(([k, t]) => <option key={k} value={k}>{t}</option>)}
        </select>
        <button className="btn pri" disabled={c.busy.has(key)} title={`A worktree on ${pr.branch || "the PR branch"}, a new tab, the agent with this task`}
          onClick={() => void actW(key, "pr_session.start", { repo: pr.repo, pr: pr.number, task: chosen as WorkKindParams["pr_session.start"]["task"] }, {
            running: `Starting a session on ${ref}. Its tile shows on the Floor.`, done: `Started a session on ${ref}.`,
          })}>Start a session</button>
      </span>,
    );
  }
  if (pr.item) {
    const item = pr.item.id;
    if (pr.item.state === "ready") out.push(<a key="merge" className="btn" href={href("plans", { item, tool: "merge" })} title="The item's panel: Merge… checks the merge with GitHub first, then merges">Merge…</a>);
    out.push(<button key="refresh" className="btn ghost" disabled={c.busy.has("refresh:item:" + item)} title="Reads this PR from the forge now" onClick={() => void refreshFacts({ item }, ref)}>Refresh from the forge</button>);
  }
  const url = prUrl(pr.url);
  if (url) out.push(<a key="gh" className="btn ghost" href={url} target="_blank" rel="noopener noreferrer" title="Review and comments happen on GitHub">GitHub ↗</a>);
  return <div className="acts">{out}</div>;
}

function Row({ pr, c }: { pr: PrFull; c: Ctx }) {
  const why = prReason(pr);
  const sub = [`${pr.repo}#${pr.number}`, pr.ticket, pr.branch, `+${pr.additions || 0} −${pr.deletions || 0}`].filter(Boolean).join(" · ");
  const age = Date.parse(pr.updated_at);
  const quiet = !Number.isNaN(age) && c.now - age > WEEK;
  const url = prUrl(pr.url);
  return (
    <div className={"prrow s-" + why.st} data-pr={`${pr.repo}#${pr.number}`}>
      <div className="wk-min">
        <a className="t" href={url} target="_blank" rel="noopener noreferrer" title="Open on GitHub">{pr.title || `${pr.repo}#${pr.number}`}</a>
        <div className="m">{sub}</div>
      </div>
      <div className="why" title={why.title}><Gates pr={pr} /><span>{why.text}</span></div>
      <Holder pr={pr} c={c} />
      <span className={"age" + (quiet ? " quiet" : "")} title={(quiet ? "quiet: no update since " : "last updated ") + ago(pr.updated_at, c.now)}>{ageShort(pr.updated_at, c.now)}</span>
      {pr.state === "open" ? <Acts pr={pr} c={c} /> : <div className="acts">{url ? <a className="btn ghost" href={url} target="_blank" rel="noopener noreferrer">GitHub ↗</a> : null}</div>}
    </div>
  );
}

let lastHash: string | null = null;

export function Prs() {
  useSlashFocus("wk-prq");
  const p = useHashParams();
  const ui = useWork(s => s.ui);
  const e = S.useStore(s => s.prs);
  const board = S.useStore(s => s.board.data);
  const sessions = S.useStore(s => s.sessions.data);
  const hidden = S.useStore(s => s.settings.data && s.settings.data.hidden);
  const busy = S.useStore(s => s.busy);
  const now = useNow();
  // `#prs&q=owner/name#12` (the Plans item panel's link) searches for that PR.
  useEffect(() => { if (p.q != null && location.hash !== lastHash) { lastHash = location.hash; setUI({ prQ: p.q }); } }, [p.q]);
  const d = e.data as PrsFull | undefined;
  const c: Ctx = {
    byId: new Map((sessions || []).map((x): [string, Session] => [x.id, x])),
    pm: { plans: new Map((board ? board.plans : []).map(x => [x.id, x.title])) } as unknown as FloorModel,
    now, busy, tasks: ui.prTask,
  };
  const planTitle = (id: string) => (board && board.plans.find(x => x.id === id)?.title) || id;

  const bar = (
    <div className="bar">
      <input className="search" id="wk-prq" type="search" value={ui.prQ} placeholder="Search PRs, tickets, branches  ( / )" aria-label="Search PRs" autoComplete="off"
        onChange={ev => setUI({ prQ: ev.target.value })} onKeyDown={ev => { if (ev.key === "Escape" && ui.prQ) { ev.stopPropagation(); setUI({ prQ: "" }); } }} />
      <span className="sp" />
      <label className="ctl">Group <select value={ui.prGroup} onChange={ev => setUI({ prGroup: ev.target.value as "need" })}>
        <option value="need">What they need</option><option value="repo">Repository</option><option value="plan">Plan</option>
      </select></label>
    </div>
  );
  if (!d) {
    return (
      <section className="view wk-prs" aria-label="Pull requests">
        {bar}
        <p className="stamp">{e.error ? "The PR list could not be read: " + e.error.message : "Loading your PRs."}</p>
      </section>
    );
  }
  const all = shownPrs(d.prs || [], hidden);
  const hiddenN = (d.prs || []).length - all.length;
  const list = prFilter(all, ui.prQ);
  const groups = prGroups(list, ui.prGroup, planTitle);
  const count = (k: string) => all.filter(x => (x.need || "review") === k).length;
  const merged = shownPrs(d.merged || [], hidden);
  const forge = d.forge === "ok"
    ? <>forge <b className="ok">ok</b>{d.fetched_at ? " · read " + ago(d.fetched_at, now) : ""}</>
    : <>forge <b className="bad">{d.forge || "off"}</b>{d.forge_why ? ": " + d.forge_why : ""}</>;
  let body;
  if (d.forge !== "ok" && !all.length) {
    body = <div className="card"><p className="empty wk-pad">{d.forge === "off"
      ? `The forge is off${d.forge_why ? " (" + d.forge_why + ")" : ""}. Set [forge] in profile.toml (kind, account, owners) and approve the change.`
      : `The forge could not be read${d.forge_why ? ": " + d.forge_why : ""}. herd tries again on its next poll.`}</p></div>;
  } else if (!list.length) {
    body = <div className="card"><p className="empty wk-pad">{ui.prQ ? `No open PRs match “${ui.prQ}”.` : "No open PRs."}</p></div>;
  } else {
    body = groups.map(([label, rows]) => (
      <section key={label} className="wk-group" aria-label={label}>
        <div className="sect">{label} · {rows.length}</div>
        <div className="card">{rows.map(x => <Row key={`${x.repo}#${x.number}`} pr={x} c={c} />)}</div>
      </section>
    ));
  }
  return (
    <section className="view wk-prs" aria-label="Pull requests">
      {bar}
      <p className="stamp wk-sum">
        {`${all.length} open · ${count("action")} need action · ${count("ready")} ready · ${count("review")} waiting on review · ${count("draft")} drafts · ${merged.length} merged this week`}
        {hiddenN ? <> · <a href="#settings">{plural(hiddenN, "PR")} in repositories hidden by Settings</a></> : null}
        <span className="wk-forge">{forge}</span>
      </p>
      {body}
      {merged.length ? (
        <details className="wk-merged">
          <summary>Merged this week · {merged.length}</summary>
          <div className="card">{merged.map(x => <Row key={`${x.repo}#${x.number}`} pr={x} c={c} />)}</div>
        </details>
      ) : null}
    </section>
  );
}
