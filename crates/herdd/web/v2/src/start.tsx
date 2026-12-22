// Start a session: the session.start form, every setting visible before it runs. Harnesses come
// from hello's capabilities, plans from board.get, items from items.list. `#start&plan=…&item=…`
// (a plan's or an item's Start a session) fills the plan and the item, every other setting at
// its default. A PR session starts from the PRs screen, where the PR and its task are picked.

import { useEffect } from "react";
import * as S from "./store";
import type { StartParams } from "./types";
import { START_BLANK, actW, harnessName, setUI, useHashParams, useLoad, useWork, type StartForm } from "./work";

// The roles session.start runs. A reviewer starts on a pull request instead (PRs screen,
// pr_session.start task review): herd refuses session.start for it.
const ROLES = ["worker", "planner", "desk", "routine"];
const PERMS: [string, string][] = [["", "what the role allows"], ["ask", "ask"], ["reviewed", "reviewed"], ["unattended", "unattended"]];

/** The session.start params of the form: empty fields are left out. */
export function startParams(f: StartForm): StartParams {
  const p: StartParams = { role: f.role || "worker" };
  for (const k of ["plan", "item", "harness", "perm", "model", "repo", "workspace"] as const) if (f[k].trim()) p[k] = f[k].trim();
  if (f.focus) p.focus = true;
  if (f.force) p.force = true;
  if (p.role === "routine") { if (f.prompt.trim()) p.prompt = f.prompt.trim(); if (f.cwd.trim()) p.cwd = f.cwd.trim(); }
  return p;
}

/** The form a link fills: one that names a role, a plan or an item starts from the blank form
 * with those, so nothing of the last start (force, a permission mode, a harness, a model, a
 * repository, a workspace) carries over. A link that names a plan or an item names its role
 * too, or means a worker. A bare #start keeps the form as it is. */
export function linkedForm(f: StartForm, p: Record<string, string | undefined>): StartForm {
  const role = p.role && ROLES.includes(p.role) ? p.role : undefined;
  if (!role && p.plan === undefined && p.item === undefined) return f;
  return { ...START_BLANK, role: role || "worker", plan: p.plan ?? "", item: p.item ?? "" };
}

export function Start() {
  useLoad("items", "hello");
  const p = useHashParams();
  const f = useWork(s => s.ui.start);
  const from = useWork(s => s.ui.startFrom);
  const items = useWork(s => s.items.data) || [];
  const hello = useWork(s => s.hello);
  const board = S.useStore(s => s.board.data);
  const busy = S.useStore(s => s.busy);
  const hash = typeof location === "undefined" ? "" : location.hash;
  // The plan, item and role in the hash fill the form once per hash; a bare #start keeps it.
  useEffect(() => {
    if (from === hash) return;
    setUI({ start: linkedForm(f, p), startFrom: hash });
  }, [hash]);
  // Leaving the screen forgets the hash, so the same link followed again fills the form again.
  useEffect(() => () => setUI({ startFrom: "" }), []);

  const set = <K extends keyof StartForm>(k: K, v: StartForm[K]) => setUI({ start: { ...f, [k]: v } });
  const harnesses = ((hello.data && hello.data.capabilities) || []).filter(c => c.startsWith("harness.")).map(c => c.slice(8));
  const plans = (board ? board.plans : []);
  const open = items.filter(i => (!f.plan || i.plan === f.plan) && i.state !== "done" && i.state !== "closed");
  const running = [...busy].some(k => k.startsWith("start:"));
  const item = items.find(i => i.id === f.item);

  const submit = async () => {
    const params = startParams(f);
    const c = await actW("start:" + JSON.stringify(params), "session.start", params, { running: `Starting the ${params.role}. Its tile shows on the Floor.`, done: `Started the ${params.role}.` });
    if (c && c.status !== "failed" && c.status !== "refused") S.go("floor");
  };
  const sel = (label: string, k: "role" | "plan" | "item" | "harness" | "perm", opts: [string, string][]) => (
    <label>{label}<select id={"st-" + k} value={f[k]} onChange={e => set(k, e.target.value)}>{opts.map(([v, l]) => <option key={v} value={v}>{l}</option>)}</select></label>
  );
  const txt = (label: string, k: "model" | "repo" | "workspace" | "prompt" | "cwd", ph: string) => (
    <label>{label}<input id={"st-" + k} type="text" value={f[k]} placeholder={ph} onChange={e => set(k, e.target.value)} /></label>
  );
  return (
    <section className="view wk-startv" aria-label="Start a session">
      <div className="bar">
        <span className="seg" role="group" aria-label="Kind">
          <button aria-pressed="true" className="mono">session.start</button>
          <a className="mono" href="#prs" title="A PR session starts from the PRs screen: pick the PR and its task there">pr_session.start</a>
        </span>
        <span className="sp" />
        <button className="btn ghost" onClick={() => setUI({ start: { ...START_BLANK }, startFrom: hash })}>Clear</button>
      </div>
      <form className="card wk-form" onSubmit={e => { e.preventDefault(); void submit(); }}>
        <h2>Start a session</h2>
        <p className="why">Every setting is visible before it runs. It runs at once because it is your request{board && board.paused ? ", but herd is paused, so it will wait." : "."}</p>
        <div className="wk-grid">
          {sel("Role", "role", ROLES.map(r => [r, r]))}
          {sel("Plan", "plan", [["", "none"], ...plans.map((x): [string, string] => [x.id, x.title && x.title !== x.id ? `${x.id} (${x.title})` : x.id])])}
          {sel("Item", "item", [["", "none"], ...open.map((i): [string, string] => [i.id, `${i.id} ${i.title}`]), ...(f.item && !open.some(i => i.id === f.item) ? [[f.item, f.item] as [string, string]] : [])])}
          {sel("Harness", "harness", [["", "the role's default"], ...harnesses.map((x): [string, string] => [x, harnessName(x)])])}
          {sel("Permission mode", "perm", PERMS)}
          {txt("Model", "model", "harness default")}
          {txt("Repository", "repo", item && item.repo ? `the item's: ${item.repo}` : "owner/name, or the item's")}
          {txt("Workspace", "workspace", "the role's workspace")}
          {f.role === "routine" ? <>{txt("Prompt (a prompt template in the profile)", "prompt", "")}{txt("Folder", "cwd", "under a [paths] root")}</> : null}
          <label className="wk-check"><input id="st-focus" type="checkbox" checked={f.focus} onChange={e => set("focus", e.target.checked)} /> focus the new pane</label>
          <label className="wk-check"><input id="st-force" type="checkbox" checked={f.force} onChange={e => set("force", e.target.checked)} /> force (start even if one is live)</label>
        </div>
        {item ? <p className="why">Item {item.id}: {item.title} ({item.state}{item.repo ? ", " + item.repo : ""}). This start uses the harness, permission mode and model you pick here, not the ones set on the item: those are for herd's own start of it.</p> : null}
        {hello.error ? <p className="line bad">The harnesses could not be read: {hello.error.message}</p> : null}
        <div className="acts">
          <button className="btn pri" type="submit" disabled={running}>{running ? "Starting" : "Start"}</button>
          <a className="btn ghost" href={f.plan ? "#plans" : "#floor"}>Cancel</a>
        </div>
      </form>
    </section>
  );
}
