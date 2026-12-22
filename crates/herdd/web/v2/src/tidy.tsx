// Settings' cards for what a shell did alone: herd's panes tidied into one tab per plan, with
// the plan first (layout.tidy, then with apply), the rescues the cleanup kept before it removed
// a worktree and how to get one back (rescues.list), and where herd may merge by itself: the
// global level of pr.merge, and per lane whether its dim or dark table raises pr.merge to auto,
// whether the [grades] audit still holds its merges, and which repositories of [merge] it
// covers, all from the approved policy.toml herd runs on.

import { useEffect, useState } from "react";
import * as api from "./api";
import { mergeOf } from "./profile_edit";
import * as S from "./store";
import type { Lane, Policy, Rescue, RescuesAnswer, TidyAnswer } from "./types";
import { copy, href, plural } from "./work";
import { ageText } from "./words";

// ------------------------------------------------------------------ tidy

/** Where a pane goes in the plan: first in its tab, or beside another. */
const place = (p: TidyAnswer["workspaces"][number]["groups"][number]["tabs"][number]["panes"][number]) =>
  !p.split ? "first pane" : p.split.direction === "down" ? "below " + p.split.pane : "right of " + p.split.pane;

/** The toast of an applied tidy. */
export function tidyWords(a: TidyAnswer): string {
  const parts = [a.moved ? "moved " + plural(a.moved, "pane") : null, a.renamed ? `renamed ${a.renamed}` : null, a.closed.length ? "closed " + plural(a.closed.length, "tab") : null].filter((x): x is string => !!x);
  const done = parts.length ? `herd ${parts.length > 1 ? parts.slice(0, -1).join(", ") + " and " + parts[parts.length - 1] : parts[0]}.` : "Nothing needed moving: herd's panes were in place.";
  return a.errors.length ? done + ` ${plural(a.errors.length, "step")} failed: ${a.errors[0]}` : done;
}

/** Tidy herd's panes: Preview reads herdr's layout and shows the plan (layout.tidy), Apply
 * does it (layout.tidy with apply), as herd layout tidy does. Panes herd didn't start, the
 * desk and routines stay where they are. */
export function TidyCard() {
  const [plan, setPlan] = useState<{ data?: TidyAnswer; error?: string; loading: boolean } | null>(null);
  const [applying, setApplying] = useState(false);
  const preview = async () => {
    setPlan({ loading: true });
    try { setPlan({ data: await api.call("layout.tidy", {}), loading: false }); } catch (e) { setPlan({ error: e instanceof Error ? e.message : String(e), loading: false }); }
  };
  const apply = async () => {
    setApplying(true);
    try {
      const a = await api.call("layout.tidy", { apply: true });
      S.toast(tidyWords(a));
      setPlan({ data: a, loading: false });
      void S.load("layout");
    } catch (e) {
      S.toast("herd tidied nothing: " + (e instanceof Error ? e.message : String(e)));
    } finally { setApplying(false); }
  };
  const d = plan && plan.data;
  const nothing = d && !d.applied && !d.moves && !d.renames;
  return (
    <div className="card" id="tidy-card">
      <p className="why pad">herd regroups its own planner, worker and reviewer panes into one tab per plan, planner first, and names them. Panes herd didn't start, your desk and routines stay where they are. Preview shows the plan and changes nothing.</p>
      {plan && plan.loading ? <p className="stamp pad">Reading herdr's layout.</p> : null}
      {plan && plan.error ? <p className="line bad pad">{plan.error}</p> : null}
      {d ? (
        <div className="tidyplan pad" id="tidy-plan">
          <p className="sub">{d.applied ? tidyWords(d) : nothing ? "Everything is in place: nothing to move or rename." : `The plan: ${plural(d.moves, "pane")} to move, ${d.renames} to rename${d.closes.length ? `, ${plural(d.closes.length, "tab")} to close as they empty` : ""}.`}</p>
          {d.workspaces.length ? d.workspaces.map(w => (
            <div key={w.workspace} className="tidyws">
              <b>{w.label || w.workspace}</b>
              {w.groups.map(g => (
                <div key={g.label} className="tidyg">
                  <span>{g.label}: {g.in_place ? "in place" : `${d.applied ? "regrouped into" : "moves into"} ${plural(g.tabs.length, "tab")}`}</span>
                  {g.in_place ? null : g.tabs.map(t => (
                    <ul key={t.label}><li><b>tab {t.label}</b></li>{t.panes.map(p => <li key={p.pane}><code>{p.pane}</code> {p.name || p.session} · {place(p)} · from tab {p.from}, named {p.label}</li>)}</ul>
                  ))}
                </div>
              ))}
              {w.left_alone.length ? <small>Left where they are: {w.left_alone.join(", ")}</small> : null}
            </div>
          )) : <p className="empty">No live planner, worker or reviewer pane of herd's to group.</p>}
          {d.errors.map((e, n) => <p key={n} className="line bad">Not done: {e}</p>)}
        </div>
      ) : null}
      <div className="acts pad">
        <button className="btn" id="tidy-preview" disabled={!!(plan && plan.loading) || applying} onClick={() => void preview()}>{d ? "Preview again" : "Preview"}</button>
        {d && !d.applied && !nothing ? <button className="btn pri" id="tidy-apply" disabled={applying} onClick={() => void apply()}>{applying ? "Tidying" : "Apply"}</button> : null}
      </div>
    </div>
  );
}

// ------------------------------------------------------------------ rescues

/** How to get a rescue back from a shell: a branch on the head its ref keeps, and its ignored
 * files copied back. Quoted for a POSIX shell. */
export function restoreCommands(r: Rescue): { branch: string; files: string | null } {
  const q = (s: string) => "'" + s.replace(/'/g, "'\\''") + "'";
  const name = "rescue/" + (r.item || r.session).replace(/[^A-Za-z0-9._/-]/g, "-") + "-" + r.head.slice(0, 7);
  return {
    branch: `git --git-dir ${q(r.git_dir)} branch ${q(name)} ${q(r.ref)}`,
    files: r.copied ? `cp -R ${q(r.dir + "/files/.")} ${q(r.worktree)}` : null,
  };
}

function Cmd({ text }: { text: string }) {
  return <span className="supcmd"><code>{text}</code><button className="btn" title="Copy the command" aria-label={"Copy: " + text} onClick={() => copy(text)}>Copy</button></span>;
}

/** The rescues herd's cleanup kept before it removed a worktree (rescues.list): each one's
 * item, worktree, head and files, when herd drops it, and the commands that bring it back. */
export function RescuesSection() {
  const [r, setR] = useState<{ data?: RescuesAnswer; error?: string; loading: boolean }>({ loading: true });
  useEffect(() => {
    let on = true;
    api.call("rescues.list", {}).then(d => { if (on) setR({ data: d, loading: false }); }, e => { if (on) setR({ error: e instanceof Error ? e.message : String(e), loading: false }); });
    return () => { on = false; };
  }, []);
  const now = Date.now();
  const d = r.data;
  return (
    <div className="stack">
      <section aria-label="Rescues">
        <h2 className="h">Rescues <small>{d ? `${plural(d.rescues.length, "rescue")}${d.days ? `, each kept ${d.days} days` : ""}` : "what the cleanup kept of removed worktrees"}</small></h2>
        <p className="why">Before herd removes a worktree it keeps a rescue: a ref on the worktree's head in the repository, so its commits stay, and a copy of its ignored files in {d ? d.root : "state/rescue/"}. herd drops a rescue after [cleanup] rescue_days. To get one back, run its commands in a shell: the first makes a branch on the head, the second copies the files back into a worktree of yours.</p>
        {r.loading ? <p className="stamp">Reading the rescues.</p> : r.error ? <p className="line bad">{r.error}</p> : !d!.rescues.length ? <div className="card"><p className="empty pad">No rescues. herd keeps one each time its cleanup removes a worktree.</p></div> : (
          <div className="card rescues" id="rescues">
            {d!.rescues.map(x => {
              const c = restoreCommands(x);
              const made = Date.parse(x.made_at), ends = x.expires_at ? Date.parse(x.expires_at) : NaN;
              return (
                <div key={x.dir} className="repo rescue" data-ref={x.ref}>
                  <span className="nm">{x.item ? <a href={href("plans", { item: x.item })}>{x.item}</a> : x.session}</span>
                  <small>{[`head ${x.head.slice(0, 7)}`, `${plural(x.copied, "file")} kept${x.left_out ? `, ${x.left_out} left out` : ""}`, Number.isNaN(made) ? null : `made ${ageText(now - made)} ago`, Number.isNaN(ends) ? null : ends > now ? `dropped in ${ageText(ends - now)}` : "dropped at the next look"].filter(Boolean).join(" · ")}<br />{x.worktree}</small>
                  <div className="cmds"><Cmd text={c.branch} />{c.files ? <Cmd text={c.files} /> : null}</div>
                </div>
              );
            })}
          </div>
        )}
      </section>
    </div>
  );
}

// ------------------------------------------------------------------ who merges by itself

/** Whether herd merges by itself in a lane now, and why not, as herd decides it: [levels]
 * pr.merge, the table of the lane's light (dim or dark), the [grades] audit, and the
 * repositories of [merge] it covers. */
export function laneMergeWords(l: Lane, merge: { queue: string[]; direct: string[] }, p: Pick<Policy, "levels" | "grades">): { on: boolean; words: string } {
  const repo = l.match.repo;
  const way = repo ? (merge.queue.includes(repo) ? "queue" : merge.direct.includes(repo) ? "direct" : null) : null;
  const listed = [...merge.queue, ...merge.direct];
  const covers = repo ? (way ? `${repo} (${way})` : `${repo}, which [merge] doesn't list`) : listed.length ? `any repository of [merge] its items are in: ${listed.join(", ")}` : "no repository: [merge] lists none";
  const level = p.levels["pr.merge"] || "click";
  // Below suggest in [levels], herd ignores what a lane's switch would raise.
  if (level === "off" || level === "observe") return { on: false, words: `[levels] pr.merge is ${level}, so no lane raises it: herd merges nothing by itself here. Covers ${covers}.` };
  const everywhere = level === "auto";
  const lights = (["dim", "dark"] as const).filter(x => l[x]["pr.merge"] === "auto");
  if (!everywhere && !lights.length) return { on: false, words: `Neither its dim nor its dark table raises pr.merge: herd files merges here for your click. Covers ${covers}.` };
  // The audit: herd's own merges in a lane wait for your click until that many of its items
  // are done (0 when herd could not count them).
  const audit = p.grades ? p.grades.audit : 0;
  const done = l.grade ? l.grade.done : 0;
  const audited = audit > 0 && done < audit;
  const on = !audited && (everywhere || (lights as string[]).includes(l.light)) && (repo ? !!way : listed.length > 0);
  const when = everywhere ? "At any light, since [levels] pr.merge is auto," : lights.length > 1 ? "While it is dim or dark" : `While it is ${lights[0]}`;
  const now = audited ? ` Not yet: the [grades] audit holds each of its merges for your click until ${audit} of its items are done, and ${done} are.` : everywhere ? "" : ` It is ${l.light} now${on ? ", so it does" : ""}.`;
  return { on, words: `${when} herd merges by itself in ${covers}.${now}` };
}

/** Where herd may merge a pull request by itself: [levels] pr.merge, then each lane. `doc` is
 * the approved policy.toml, the one herd runs on. */
export function MergeWhoCard({ p, doc }: { p: Policy; doc: Parameters<typeof mergeOf>[0] }) {
  const merge = mergeOf(doc);
  const level = p.levels["pr.merge"] || "click";
  const lanes = p.lanes || [];
  return (
    <div className="card" id="merge-who">
      <div className="repo"><span className="nm">Everywhere</span><small>[levels] pr.merge is {level}: {level === "auto" ? "herd merges by itself in every repository [merge] lists" : "herd files each merge it would do and waits for your click"}.</small></div>
      {lanes.map(l => {
        const w = laneMergeWords(l, merge, p);
        return <div key={l.name} className={"repo" + (w.on ? "" : " off")} data-lane={l.name} data-merges={w.on ? "yes" : "no"}><span className="nm">Lane {l.name}</span><small>{w.words}</small></div>;
      })}
      <p className="why pad">Even then herd doesn't merge by itself while a hard stop is in play on the PR, while you hold one of the item's sessions, or while a breaker, a band or a hold keeps the item Lit. Change it under Lane tables, Merging and <a href={href("settings", { s: "files" })}>Profile files</a>.</p>
    </div>
  );
}
