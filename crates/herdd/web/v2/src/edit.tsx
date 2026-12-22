// What the owner does to plans and items from a shell, on the board: a plan registered
// (plan.register with create), an item added (item.create) and edited (item.set, its
// dependencies added and dropped), the forge read again for a plan or an item (facts.refresh),
// an item's role contract read (contract.get), a merge checked first with a dry run of pr.merge
// and then sent, an item forced Lit with a reason (lit.force) and the owner's verdict
// (item.verdict). Each is one command the owner's click files; herd checks it as it checks the
// same command from a shell, and the toast says what it answered.

import { useEffect, useRef, useState } from "react";
import type { ReactNode } from "react";
import * as api from "./api";
import { mergeOf } from "./profile_edit";
import * as P from "./profile_store";
import * as S from "./store";
import type { Command, ContractAnswer, Item, KindParams, Session } from "./types";
import { harnessName, href, load, loadItem, useLoad, useWork } from "./work";

const KINDS: [NonNullable<KindParams["item.create"]["kind"]>, string][] = [
  ["pr", "pr: done when its PR merges"], ["direct", "direct"], ["research", "research"], ["task", "task"],
];
const PERMS: [string, string][] = [["", "what the role allows"], ["ask", "ask"], ["reviewed", "reviewed"], ["unattended", "unattended"]];

/** Keys or item ids in a line: split at commas and spaces, each once. */
export function listOf(text: string): string[] {
  return [...new Set(text.split(/[\s,]+/).map(x => x.trim()).filter(Boolean))];
}

/** The fields of an item the Edit form shows, as text. */
export function itemFields(i: Pick<Item, "title" | "repo" | "ticket" | "branch" | "pr">): { title: string; repo: string; ticket: string; branch: string; pr: string } {
  return { title: i.title || "", repo: i.repo || "", ticket: i.ticket || "", branch: i.branch || "", pr: i.pr == null ? "" : String(i.pr) };
}

/** The `set` of an item.set: each field you changed from what the form showed before you typed
 * in it (`from`), as herd stores it (text), and which of those another session changed since
 * (`moved`). A field you left alone is never sent, so a change made elsewhere while the form was
 * open stays. An empty field leaves the value as it is: item.set sets, it doesn't clear. */
export function changedSet(from: Record<string, string>, now: Record<string, string>, f: Record<string, string>): { set: Record<string, string>; moved: string[] } {
  const set: Record<string, string> = {};
  const moved: string[] = [];
  for (const [k, v] of Object.entries(f)) {
    const t = v.trim();
    if (!t || t === (from[k] ?? "") || t === (now[k] ?? "")) continue;
    set[k] = t;
    if ((now[k] ?? "") !== (from[k] ?? "")) moved.push(k);
  }
  return { set, moved };
}

const FIELD_WORDS: Record<string, string> = { title: "title", repo: "repository", ticket: "ticket", branch: "branch", pr: "PR number" };

/** What the form says before Save when a field you changed was changed elsewhere meanwhile. */
export function movedWords(moved: string[], now: Record<string, string>): string {
  const what = moved.map(k => `the ${FIELD_WORDS[k] || k} is ${now[k] ? `"${now[k]}"` : "empty"} now`);
  return `Since you opened this form, ${what.length > 1 ? what.slice(0, -1).join(", ") + " and " + what[what.length - 1] : what[0]}. Save puts yours over it.`;
}

/** The toast of a facts.refresh: read now, or why not. */
export function refreshWords(result: Record<string, unknown> | null | undefined, what: string): string {
  if (result && result.refreshed === true) return `herd read ${what} from the forge again.`;
  const why = result && typeof result.why === "string" ? result.why : "the forge is off";
  return `herd did not read ${what} now: ${why}.`;
}

/** Reads the forge again for a plan or an item (facts.refresh), as herd refresh does. */
export async function refreshFacts(subject: KindParams["facts.refresh"], what: string) {
  const key = "refresh:" + ("plan" in subject ? "plan:" + subject.plan : "item:" + subject.item);
  const c = await S.act(key, "facts.refresh", subject, { done: c => refreshWords(c.result, what) });
  if (c) { void S.load("prs"); void load("items"); if ("item" in subject) loadItem(subject.item); }
}

function useHarnesses(): string[] {
  useLoad("hello");
  const caps = useWork(s => (s.hello.data && s.hello.data.capabilities) || []);
  return caps.filter(c => c.startsWith("harness.")).map(c => c.slice(8));
}

function Field({ label, children }: { label: string; children: ReactNode }) {
  return <label>{label}{children}</label>;
}

/** An issue's address as a link: https only, with no `..` step and nothing that would break out
 * of the attribute. Anything else is no link. */
export function issueUrl(v: unknown): string | undefined {
  const s = String(v ?? "");
  return /^https:\/\/[A-Za-z0-9.-]{1,100}\/[A-Za-z0-9_.~%\/#?=&+-]{1,400}$/.test(s) && !/\/\.\.?(\/|$)/.test(s) ? s : undefined;
}

// ------------------------------------------------------------------ a new plan

/** New plan: its id and title (plan.register with create), then, ticked, the Start form for its
 * planner. A plan that exists stays as it is. */
export function NewPlan({ onDone }: { onDone: () => void }) {
  const busy = S.useStore(s => s.busy);
  const [id, setId] = useState("");
  const [title, setTitle] = useState("");
  const [planner, setPlanner] = useState(true);
  const key = "plan-new:" + id.trim();
  const go = async () => {
    const plan = id.trim();
    if (!plan) return;
    const c = await S.act(key, "plan.register", { plan, create: true, ...(title.trim() ? { title: title.trim() } : {}) }, { done: `Plan ${plan} is registered.` });
    if (!c || c.status !== "done") return;
    void S.load("board");
    void load("items");
    onDone();
    if (planner) location.hash = href("start", { plan, role: "planner" });
  };
  return (
    <form className="card wk-form" id="plan-new" onSubmit={e => { e.preventDefault(); void go(); }}>
      <h2>New plan</h2>
      <p className="why">herd registers the plan, as herd register PLAN --create does from your shell. Its planner files the items, or you add them here.</p>
      <div className="wk-grid">
        <Field label="Plan id"><input type="text" id="plan-id" value={id} placeholder="checkout" maxLength={64} onChange={e => setId(e.target.value)} /></Field>
        <Field label="Title"><input type="text" id="plan-title" value={title} placeholder="optional" maxLength={200} onChange={e => setTitle(e.target.value)} /></Field>
        <label className="wk-check"><input type="checkbox" id="plan-planner" checked={planner} onChange={e => setPlanner(e.target.checked)} /> then start its planner</label>
      </div>
      <div className="acts">
        <button className="btn pri" type="submit" disabled={!id.trim() || busy.has(key)}>Register the plan</button>
        <button className="btn ghost" type="button" onClick={onDone}>Cancel</button>
      </div>
    </form>
  );
}

// ------------------------------------------------------------------ a new item

/** Add an item to a plan (item.create), as herd item add does. */
export function NewItem({ plan, onDone }: { plan: string; onDone: () => void }) {
  const busy = S.useStore(s => s.busy);
  const harnesses = useHarnesses();
  const [f, setF] = useState({ key: "", title: "", kind: "pr", repo: "", deps: "", note: "", harness: "", perm: "", model: "" });
  const set = (k: keyof typeof f, v: string) => setF({ ...f, [k]: v });
  const key = "item-create:" + plan + "/" + f.key.trim();
  const go = async () => {
    const k = f.key.trim();
    if (!k) return;
    const p: KindParams["item.create"] = { plan, key: k, kind: f.kind as KindParams["item.create"]["kind"] };
    if (f.title.trim()) p.title = f.title.trim();
    if (f.repo.trim()) p.repo = f.repo.trim();
    if (listOf(f.deps).length) p.depends_on = listOf(f.deps);
    if (f.note.trim()) p.note_path = f.note.trim();
    for (const x of ["harness", "perm", "model"] as const) if (f[x].trim()) p[x] = f[x].trim();
    const c = await S.act(key, "item.create", p, { done: `Added ${plan}/${k}.` });
    if (c && c.status === "done") { void load("items"); void S.load("board"); onDone(); }
  };
  return (
    <form className="wk-form wk-inline" id={"item-new-" + plan} onSubmit={e => { e.preventDefault(); void go(); }}>
      <h3 className="sub">Add an item to {plan}</h3>
      <div className="wk-grid">
        <Field label="Key"><input type="text" className="item-key" value={f.key} placeholder="3b" maxLength={64} onChange={e => set("key", e.target.value)} /></Field>
        <Field label="Title"><input type="text" className="item-title" value={f.title} maxLength={200} onChange={e => set("title", e.target.value)} /></Field>
        <Field label="Kind"><select value={f.kind} onChange={e => set("kind", e.target.value)}>{KINDS.map(([v, l]) => <option key={v} value={v}>{l}</option>)}</select></Field>
        <Field label="Repository"><input type="text" value={f.repo} placeholder="owner/name" onChange={e => set("repo", e.target.value)} /></Field>
        <Field label="Depends on"><input type="text" value={f.deps} placeholder="keys or plan/key, comma separated" onChange={e => set("deps", e.target.value)} /></Field>
        <Field label="Note"><input type="text" value={f.note} placeholder="path of its plan note" onChange={e => set("note", e.target.value)} /></Field>
        <Field label="Harness"><select value={f.harness} onChange={e => set("harness", e.target.value)}><option value="">the role's default</option>{harnesses.map(h => <option key={h} value={h}>{harnessName(h)}</option>)}</select></Field>
        <Field label="Permission mode"><select value={f.perm} onChange={e => set("perm", e.target.value)}>{PERMS.map(([v, l]) => <option key={v} value={v}>{l}</option>)}</select></Field>
        <Field label="Model"><input type="text" value={f.model} placeholder="harness default" onChange={e => set("model", e.target.value)} /></Field>
      </div>
      <p className="why">Only a pr item is done on its own, when its PR merges; herd doesn't mark the other kinds done. Harness, permission mode and model are what herd starts its worker with when herd starts the item itself (dispatch.next). Start a session and herd spawn don't read them: they use what you pick there.</p>
      <div className="acts">
        <button className="btn pri" type="submit" disabled={!f.key.trim() || busy.has(key)}>Add the item</button>
        <button className="btn ghost" type="button" onClick={onDone}>Cancel</button>
      </div>
    </form>
  );
}

// ------------------------------------------------------------------ editing an item

/** The toast of an item.set: what changed, and a lane move that forced the item Lit. */
function setWords(c: Command): string {
  const r = c.result || {};
  return typeof r.forced_lit === "string" ? "Saved. The item is forced Lit: " + r.forced_lit : "Saved.";
}

/** Edit an item (item.set): its facts, the harness, permission mode and model herd's own start
 * of it uses, and its dependencies, as herd item set REF k=v --depends-on +KEY,-KEY does. Only
 * the fields you change are sent. */
export function EditItem({ i, onDone }: { i: Item; onDone: () => void }) {
  const busy = S.useStore(s => s.busy);
  const harnesses = useHarnesses();
  const blank = () => ({ ...itemFields(i), harness: "", perm: "", model: "" });
  const [from, setFrom] = useState(() => itemFields(i));
  const [f, setF] = useState(blank);
  const [drop, setDrop] = useState<Set<string>>(new Set());
  const [add, setAdd] = useState("");
  const opened = useRef(i.id);
  const now = itemFields(i);
  useEffect(() => {
    if (opened.current !== i.id) { opened.current = i.id; setFrom(itemFields(i)); setF(blank()); setDrop(new Set()); setAdd(""); return; }
    // A field you haven't touched follows the item, so the form shows what was set meanwhile.
    const ks = (Object.keys(now) as (keyof typeof now)[]).filter(k => f[k] === from[k] && now[k] !== from[k]);
    if (!ks.length) return;
    const nf = { ...f }, nfrom = { ...from };
    for (const k of ks) { nf[k] = now[k]; nfrom[k] = now[k]; }
    setF(nf); setFrom(nfrom);
  }, [i.id, JSON.stringify(now)]);
  const set = (k: keyof ReturnType<typeof blank>, v: string) => setF({ ...f, [k]: v });
  const key = "item-set:" + i.id;
  const { set: changed, moved } = changedSet(from, now, { title: f.title, repo: f.repo, ticket: f.ticket, branch: f.branch, pr: f.pr });
  for (const x of ["harness", "perm", "model"] as const) if (f[x].trim()) changed[x] = f[x].trim();
  const adds = listOf(add).filter(d => !i.depends_on.includes(d));
  // A dependency you unticked that is gone already is no change.
  const drops = [...drop].filter(d => i.depends_on.includes(d));
  const nothing = !Object.keys(changed).length && !adds.length && !drops.length;
  const go = async () => {
    const p: KindParams["item.set"] = { item: i.id, set: changed };
    if (adds.length) p.deps_add = adds;
    if (drops.length) p.deps_remove = drops;
    const c = await S.act(key, "item.set", p, { done: setWords });
    if (c && c.status === "done") { loadItem(i.id); void load("items"); onDone(); }
  };
  const txt = (label: string, k: "title" | "repo" | "ticket" | "branch" | "pr" | "model", ph = "") => (
    <Field label={label}><input type="text" className={"ie-" + k} value={f[k]} placeholder={ph} onChange={e => set(k, e.target.value)} /></Field>
  );
  return (
    <form className="wk-form wk-inline" id="item-edit" onSubmit={e => { e.preventDefault(); void go(); }}>
      <div className="wk-grid">
        {txt("Title", "title")}
        {txt("Repository", "repo", "owner/name")}
        {txt("Ticket", "ticket")}
        {txt("Branch", "branch")}
        {txt("PR number", "pr")}
        <Field label="Harness"><select value={f.harness} onChange={e => set("harness", e.target.value)}><option value="">as it is</option>{harnesses.map(h => <option key={h} value={h}>{harnessName(h)}</option>)}</select></Field>
        <Field label="Permission mode"><select value={f.perm} onChange={e => set("perm", e.target.value)}>{[["", "as it is"], ...PERMS.slice(1)].map(([v, l]) => <option key={v} value={v}>{l}</option>)}</select></Field>
        {txt("Model", "model", "as it is")}
      </div>
      <div className="wk-deps">
        <span className="sub">Depends on</span>
        {i.depends_on.length ? i.depends_on.map(d => (
          <label key={d} className={"chip" + (drop.has(d) ? " off" : "")}>
            <input type="checkbox" checked={!drop.has(d)} aria-label={`Keep the dependency on ${d}`} onChange={e => { const n = new Set(drop); if (e.target.checked) n.delete(d); else n.add(d); setDrop(n); }} /> {d}
          </label>
        )) : <small>nothing</small>}
        <input type="text" className="ie-deps" value={add} placeholder="add: keys or plan/key" aria-label="Dependencies to add" onChange={e => setAdd(e.target.value)} />
      </div>
      <p className="why">Only the fields you change are sent; an empty field leaves its value as it is. Harness, permission mode and model are what herd starts its worker with when herd starts the item itself; Start a session doesn't read them. A new repository that moves the item into a lane forces it Lit only when it isn't you who moves it.</p>
      {moved.length ? <p className="line bad" id="item-edit-moved">{movedWords(moved, now)}</p> : null}
      <div className="acts">
        <button className="btn pri" type="submit" disabled={nothing || busy.has(key)}>{moved.length ? "Save anyway" : "Save"}</button>
        <button className="btn ghost" type="button" onClick={onDone}>Cancel</button>
      </div>
    </form>
  );
}

// ------------------------------------------------------------------ the contract

/** An item's role contract: the one its live worker got when it started (contract.get with
 * its session), else the one a worker or a reviewer would get now (contract.get with the role). */
export function Contract({ i, s }: { i: Item; s: Session | undefined }) {
  const [role, setRole] = useState<"worker" | "reviewer">("worker");
  const [r, setR] = useState<{ data?: ContractAnswer; error?: string; loading: boolean }>({ loading: true });
  const mine = role === "worker" && s && s.role === "worker" ? s : undefined;
  useEffect(() => {
    let on = true;
    setR({ loading: true });
    api.call("contract.get", mine ? { session: mine.id } : { role, plan: i.plan, item: i.id })
      .then(d => { if (on) setR({ data: d, loading: false }); }, e => { if (on) setR({ error: e instanceof Error ? e.message : String(e), loading: false }); });
    return () => { on = false; };
  }, [i.id, role, mine && mine.id]);
  return (
    <div className="wk-sec" id="item-contract">
      <div className="h">Contract
        <span className="seg" role="group" aria-label="Whose contract">
          <button type="button" aria-pressed={role === "worker"} onClick={() => setRole("worker")}>Worker</button>
          <button type="button" aria-pressed={role === "reviewer"} onClick={() => setRole("reviewer")}>Reviewer</button>
        </span>
      </div>
      <p className="why">{mine ? `What ${mine.name || "its worker"} got when it started, read only.` : `What a ${role} of this item would get if it started now, from your profile's contract templates. Read only.`}</p>
      {r.loading ? <p className="empty">Reading the contract.</p> : r.error ? <p className="line bad">{r.error}</p> : <pre className="wk-report wk-contract">{r.data!.text}</pre>}
    </div>
  );
}

// ------------------------------------------------------------------ a merge, checked first

/** How herd would merge in a repository, from the [merge] of the policy.toml it runs on: the
 * approved copy. */
export function mergeWay(doc: Parameters<typeof mergeOf>[0], repo: string | null): "queue" | "direct" | null {
  if (!repo) return null;
  const m = mergeOf(doc);
  return m.queue.includes(repo) ? "queue" : m.direct.includes(repo) ? "direct" : null;
}

/** The words of what a dry run of pr.merge said: the head and the path, or why not. */
export function mergeCheckWords(c: Command, way: "queue" | "direct" | null, ref: string): string {
  const sha = c.result && typeof c.result.sha === "string" ? c.result.sha : "";
  const head = sha ? " at " + sha.slice(0, 7) : "";
  const how = way === "queue" ? `adds ${ref}${head} to its merge queue` : way === "direct" ? `merges ${ref}${head} itself` : `merges ${ref}${head} as [merge] says`;
  if (c.status === "approved" || c.status === "done") return `It passes herd's checks now: herd ${how}. GitHub refuses too if the head moves before then.`;
  if (c.status === "suggested") return `It passes herd's checks, but it would wait for you: ${c.reason || "herd is paused"}.`;
  return `herd would refuse it: ${c.reason || c.status}.`;
}

/** Check merge: a dry run of pr.merge (herd reads the PR from GitHub and runs every check of a
 * merge, and stores and does nothing), then Merge sends it on that head. */
export function MergeCheck({ i }: { i: Item }) {
  const busy = S.useStore(s => s.busy);
  const pf = P.useFile("policy.toml").data;
  const [r, setR] = useState<{ cmd?: Command; error?: string; next?: string | null; loading: boolean } | null>(null);
  const ref = i.repo && i.pr ? `${i.repo}#${i.pr}` : "the PR";
  const way = mergeWay(pf ? pf.approved_doc : null, i.repo);
  const check = async () => {
    setR({ loading: true });
    try {
      const c = await api.dryRun("pr.merge", { item: i.id });
      setR({ cmd: { ...c, result: { sha: (c as Command & { params?: Record<string, unknown> }).params?.sha ?? null } }, loading: false });
    } catch (e) {
      setR({ error: e instanceof Error ? e.message : String(e), next: e instanceof api.RpcError ? e.next : null, loading: false });
    }
  };
  useEffect(() => { setR(null); }, [i.id]);
  const sha = r && r.cmd && r.cmd.result && typeof r.cmd.result.sha === "string" ? r.cmd.result.sha : undefined;
  const key = "merge:" + i.id;
  const ok = r && r.cmd && (r.cmd.status === "approved" || r.cmd.status === "done");
  const merge = async () => {
    const c = await S.act(key, "pr.merge", sha ? { item: i.id, sha } : { item: i.id }, { running: `herd merges ${ref}: the PRs screen shows it when GitHub says so.`, done: `herd merged ${ref}.` });
    if (c) { setR(null); loadItem(i.id); void S.load("prs"); }
  };
  return (
    <div className="wk-sec" id="merge-check">
      <div className="h">Merge <small>{way ? `[merge] ${way}` : i.repo ? `${i.repo} is not in the approved [merge]` : ""}</small></div>
      <p className="why">Check merge reads the PR from GitHub and runs every check herd runs before a merge, as herd merge --dry-run does: nothing is merged.</p>
      {r && r.loading ? <p className="empty">Checking with GitHub.</p> : null}
      {r && r.cmd ? <p className={ok ? "line" : "line bad"} id="merge-said">{mergeCheckWords(r.cmd, way, ref)}</p> : null}
      {r && r.error ? <p className="line bad" id="merge-said">herd would refuse it: {r.error}{r.next ? " Next: " + r.next : ""}</p> : null}
      <div className="acts">
        <button className="btn" id="merge-check-btn" disabled={!!(r && r.loading)} onClick={() => void check()}>{r && !r.loading ? "Check again" : "Check merge"}</button>
        {ok ? <button className="btn you" id="merge-go" disabled={busy.has(key)} title={sha ? `On ${sha.slice(0, 7)}, the head the ready gate passed` : undefined} onClick={() => void merge()}>Merge</button> : null}
      </div>
    </div>
  );
}

// ------------------------------------------------------------------ forced Lit and a verdict

/** Force Lit: your hold on the item with a reason (lit.force), as herd item lit REF --reason
 * does. It applies at once; Clear on its hold lifts it. */
export function ForceLit({ i, onDone }: { i: Item; onDone: () => void }) {
  const busy = S.useStore(s => s.busy);
  const [reason, setReason] = useState("");
  const key = "lit-force:" + i.id;
  const go = async () => {
    const c = await S.act(key, "lit.force", { item: i.id, reason: reason.trim() }, { done: `${i.id} is forced Lit: every command about it waits for you.` });
    if (c && c.status === "done") { loadItem(i.id); void load("items"); onDone(); }
  };
  return (
    <span className="pausectl" role="group" aria-label="Force the item Lit">
      <input value={reason} maxLength={200} placeholder="Why" aria-label="Why" id="lit-force-reason" onChange={e => setReason(e.target.value)}
        onKeyDown={e => { if (e.key === "Enter" && reason.trim()) void go(); if (e.key === "Escape") { e.stopPropagation(); onDone(); } }} />
      <button className="btn" disabled={!reason.trim() || busy.has(key)} onClick={() => void go()}>Force Lit</button>
      <button className="btn ghost" onClick={onDone}>Cancel</button>
    </span>
  );
}

/** The toast of a verdict: counted, or why not. */
function verdictWords(c: Command): string {
  const r = c.result || {};
  return r.counted === false ? "Recorded, but it doesn't count: " + (typeof r.head === "string" ? "the item's head is " + r.head.slice(0, 7) + " now." : "the head moved.") : "The verdict counts.";
}

/** Your verdict on the item's head (item.verdict), as herd item verdict REF merge|fix --sha
 * does: herd takes the owner's as given. A counted fix sends a ready item back to draft. */
export function Verdict({ i, onDone }: { i: Item; onDone: () => void }) {
  const busy = S.useStore(s => s.busy);
  const [v, setV] = useState<"merge" | "fix">("merge");
  const [note, setNote] = useState("");
  const key = "verdict:" + i.id;
  const sha = i.head_sha || "";
  const go = async () => {
    const c = await S.act(key, "item.verdict", { item: i.id, verdict: v, sha, ...(note.trim() ? { note: note.trim() } : {}) }, { done: verdictWords });
    if (c && c.status === "done") { loadItem(i.id); void load("items"); onDone(); }
  };
  return (
    <span className="pausectl" role="group" aria-label="Your verdict">
      <select value={v} aria-label="Verdict" onChange={e => setV(e.target.value as "merge" | "fix")}><option value="merge">merge</option><option value="fix">fix</option></select>
      <span className="q">at {sha.slice(0, 7)}</span>
      <input value={note} maxLength={500} placeholder="Note (optional)" aria-label="Note" onChange={e => setNote(e.target.value)} />
      <button className="btn" disabled={!sha || busy.has(key)} onClick={() => void go()}>Give the verdict</button>
      <button className="btn ghost" onClick={onDone}>Cancel</button>
    </span>
  );
}
