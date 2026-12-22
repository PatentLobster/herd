// The profile changes review: an ack's files with what each loosens, a mark for the ones
// opened, the diff of each from the copy the owner last approved (ack.diff), Approve all behind
// a confirm, Dismiss, and Edit then approve with your edits (ack.file, ack.approve_edited).
// Opening the files is the owner's choice; Approve waits only when a listed file
// changed again or could not be read, so an unseen copy is never approved.

import { useEffect } from "react";
import * as A from "./attn";
import { ago, cap, diffClass, lineDiff, needsConfirm, plural, who } from "./attention";
import { Quote, Status, useNames } from "./bits";
import { useNow } from "./shared";
import type { AckDiffAnswer, AckDiffFile, CmdFull } from "./types";

/** A path that wraps only after a slash, never inside a name. */
function FileName({ path }: { path: string }) {
  const parts = path.split("/");
  return <>{parts.map((p, i) => <span key={i}><span className="nowrap">{p + (i < parts.length - 1 ? "/" : "")}</span>{i < parts.length - 1 ? <wbr /> : null}</span>)}</>;
}

function DiffLines({ lines, unified, label }: { lines: string[]; unified: boolean; label: string }) {
  return <div className="diff" aria-label={label}>{lines.map((l, i) => <div key={i} className={diffClass(l, unified)}>{l || " "}</div>)}</div>;
}

/** herdd gives one short clause per change; they read as one sentence. */
function summaryOf(f: AckDiffFile): string {
  const parts = (Array.isArray(f.summary) ? f.summary : [f.summary]).filter((x): x is string => typeof x === "string" && !!x);
  if (parts.length) return cap(parts.join("; ").replace(/\.$/, "")) + ".";
  return f.class === "direction" ? "Changes levels in policy.toml." : "A guarded profile file.";
}

function Editor({ c, f, e, frozen }: { c: CmdFull; f: AckDiffFile; e: { original: string; text: string }; frozen: boolean }) {
  const errs = A.useA(s => s.errs.get(c.id + "|" + f.file)) || [];
  const d = lineDiff(e.original, e.text);
  return (
    <div className="grid8 ackedit">
      <p className="sub">Your version of {f.file}. herd checks it as it checks the profile when it loads it, and keeps the agent's version for the record.</p>
      {errs.length ? (
        <div className="callout bad" role="alert"><b>herd did not accept this version.</b>
          <ul>{errs.map((x, i) => <li key={i}>{(x.line ? "Line " + x.line + ": " : "") + x.message + (x.suggestion ? " Did you mean " + x.suggestion + "?" : "")}</li>)}</ul>
        </div>
      ) : null}
      {frozen ? <p className="sub">The box is locked while you confirm. Press Back to change it again.</p> : null}
      <textarea className="mono" rows={18} spellCheck={false} readOnly={frozen} aria-label={"Your version of " + f.file} value={e.text} onChange={ev => A.typeEdit(c.id, f.file, ev.target.value)} />
      <h3 className="h">Your changes against the agent's version</h3>
      {d === null ? <div className="diff"><div className="d-hunk">The file is too long to compare here.</div></div>
        : !d.length ? <div className="diff"><div>No changes yet: this is the agent's version.</div></div>
          : <DiffLines lines={d} unified={false} label={"Your changes to " + f.file} />}
      <div className="acts"><button className="btn ghost" disabled={frozen} onClick={() => A.dropEdits(c.id, f.file)}>Discard my edit of this file</button></div>
    </div>
  );
}

export function AckReview({ c }: { c: CmdFull }) {
  const now = useNow(30000);
  const nameOf = useNames();
  const de = A.useData<AckDiffAnswer>("diff:" + c.id);
  const seen = A.useA(s => s.seen.get(c.id));
  const cur = A.useA(s => s.file.get(c.id));
  const edits = A.useA(s => s.edits.get(c.id));
  const errs = A.useA(s => s.errs);
  const confirm = A.useA(s => s.confirm);
  const snap = A.useA(s => (s.snap && s.snap.id === c.id && s.confirm === "edit:" + c.id ? s.snap.edits : null));
  const note = A.useA(s => s.note === c.id);
  const busy = A.useA(s => s.busy.has("approve:" + c.id));
  const dismissing = A.useA(s => s.busy.has("dismiss:" + c.id));
  const listed = (Array.isArray(c.params.files) ? c.params.files : c.params.file ? [{ file: c.params.file, content_hash: c.params.content_hash }] : []) as { file: string; content_hash?: string }[];
  const noDiff = !!de.error && de.error.code === "unknown_method";
  const files: AckDiffFile[] = de.data && Array.isArray(de.data.files) ? de.data.files
    : listed.map(f => ({ file: f.file, listed_hash: f.content_hash || null, live_hash: null, matches: true, class: f.file === "policy.toml" ? "direction" : "guarded", summary: null, argv: null, diff: null, error: null }));
  const d = files.find(f => f.file === cur) || files[0];
  useEffect(() => { if (d && (de.data || noDiff)) A.markOpened(c.id, d.file); }, [c.id, d && d.file, !!de.data, noDiff]);
  const key = A.rowKeyOf(c.id);
  const opened = files.filter(f => seen && seen.has(f.file)).length;
  const changedAgain = files.some(f => f.matches === false && !f.error);
  const unreadable = files.some(f => !!f.error && f.matches === false);
  const locked = changedAgain || unreadable;
  const done = c.status !== "suggested" ? c.status : null;
  const isEdited = (file: string) => { const e = edits && edits.get(file); return !!e && "base" in e && e.text !== e.original; };
  const editing = !done && !!edits && edits.size > 0;
  const canEdit = (f: AckDiffFile) => !done && !locked && !f.error && f.matches !== false && f.live_hash !== "absent" && !noDiff;
  const order = files.map(f => f.file);
  const edited = order.filter(isEdited);
  const result = c.result && Array.isArray((c.result as { edited?: unknown }).edited) ? ((c.result as { edited: { file: string }[] }).edited) : [];

  let box;
  if (done) {
    box = <p><Status c={done} /> {done === "done" || done === "approved" ? (result.length ? `Approved with your changes to ${result.map(x => x.file).join(", ")}. herd now runs on your version; the agent's version is kept for the record.` : "Approved. herd now runs on these files.") : done === "dismissed" ? "Dismissed. herd files a new ack at its next start." : "This ack has ended."}</p>;
  } else if (confirm === "ack:" + c.id) {
    box = <>
      <b>Approve all {plural(files.length, "file")}?</b>
      <ul className="acklist mono">{files.map(f => <li key={f.file}><FileName path={f.file} /></li>)}</ul>
      <div className="acts"><button className="btn you" disabled={busy || locked} onClick={() => void A.approve(c, key, needsConfirm(c))}>Yes, approve all</button><button className="btn ghost" onClick={() => A.setConfirm(null)}>Back</button></div>
    </>;
  } else if (snap) {
    box = <>
      <b>Approve with your changes to {plural(snap.length, "file")}?</b>
      <p className="sub">You edited:</p>
      <ul className="acklist mono">{snap.map(x => <li key={x.file}><FileName path={x.file} /></li>)}</ul>
      {files.length > snap.length ? <p className="sub">The other {plural(files.length - snap.length, "file")} are approved as the agent wrote them.</p> : null}
      <div className="acts"><button className="btn you" disabled={busy || locked || !snap.length} onClick={() => void A.approveEdited(c, key, snap)}>Yes, approve with my changes</button><button className="btn ghost" onClick={() => A.setConfirm(null)}>Back</button></div>
    </>;
  } else if (editing) {
    box = <>
      <div className="acts">
        <button className="btn you" disabled={locked} onClick={() => A.openEditConfirm(c.id, order)}>Approve with my changes</button>
        <button className="btn ghost" onClick={() => { A.dropEdits(c.id); A.setNote(null); }}>Cancel edits</button>
      </div>
      <p className="sub">{note ? "You have not changed anything yet. Change a file, or cancel edits and approve all files." : edited.length ? "You changed " + edited.join(", ") + "." : "Change the file in the box, then approve with your changes."}</p>
    </>;
  } else {
    box = <>
      <div className="acts">
        <button className="btn you" disabled={locked} onClick={() => A.setConfirm("ack:" + c.id)}>Approve all files</button>
        <button className="btn ghost" disabled={dismissing} onClick={() => void A.dismiss(c, key)}>Dismiss</button>
      </div>
      <div className="ackprog" role="progressbar" aria-label="Files opened" aria-valuemin={0} aria-valuemax={files.length} aria-valuenow={opened}><i style={{ width: (files.length ? (opened / files.length) * 100 : 0) + "%" }} /></div>
      <p className="sub">{changedAgain ? "Approve waits for the fresh request herd files with the new version." : unreadable ? "Approve is locked: herd could not read every file." : opened === files.length && files.length ? `All ${plural(files.length, "file")} opened.` : `${opened} of ${files.length} opened. Opening them is optional.`}</p>
    </>;
  }

  const ed = d && edits ? edits.get(d.file) : undefined;
  const diffEl = d && d.diff
    ? <DiffLines lines={String(d.diff).replace(/\n$/, "").split("\n")} unified label={"Unified diff of " + d.file} />
    : <p className="sub">{noDiff ? "This herdd cannot show diffs yet. Compare the file with your last approved copy before you approve." : de.loading && !de.data ? "Loading the diff." : de.error ? de.error.message : "No diff for this file."}</p>;
  let body = diffEl;
  if (ed && "loading" in ed) body = <p className="empty">Loading the file.</p>;
  else if (ed && "fileError" in ed) body = <div className="grid8"><div className="callout bad">{ed.fileError}</div>{diffEl}</div>;
  else if (ed && "base" in ed && d) body = <Editor c={c} f={d} e={ed} frozen={!!snap} />;

  return (
    <div className="ackv">
      <div className="head">
        <h1>Profile changes</h1>
        <span className="lvl l-ack">ack</span>
        <Status c={done || "suggested"} />
        <span className="sub">filed by {who(c.actor, nameOf) || "herd"}{c.created_at ? " " + ago(now - Date.parse(c.created_at)) : ""} · {c.id}</span>
      </div>
      <p className="sub lead">herd keeps running on the copies you last approved until you approve all {plural(files.length, "file")}. There is no partial approve. To change a file before you approve it, open it and press Edit.</p>
      {changedAgain ? <div className="callout bad"><b>These files changed again.</b> herd files a new ack with the new version. Review that one.</div> : null}
      <div className="ackgrid">
        <div className="files">
          <div className="card pad grid8 ackbox">{box}</div>
          {files.map(f => {
            const isSeen = !!seen && seen.has(f.file);
            const bad = (errs.get(c.id + "|" + f.file) || []).length > 0;
            return (
              <button key={f.file} className="file" aria-current={d && f.file === d.file ? "true" : "false"} data-file={f.file} onClick={() => A.openFile(c.id, f.file)}>
                <span className="fn"><span className="fname"><FileName path={f.file} /></span><span className={isSeen ? "seen" : "unseen"}>{isSeen ? "✓ opened" : "not opened"}</span></span>
                <span className="tags">
                  <span className={"tagc " + (f.class === "guarded" ? "warn" : "")}>{f.class || "guarded"}</span>
                  {f.matches === false ? <span className="tagc bad">changed again</span> : null}
                  {isEdited(f.file) ? <span className="tagc ok">your edit</span> : null}
                  {bad ? <span className="tagc bad">needs a fix</span> : null}
                  <span className="hash" title={f.live_hash || f.listed_hash || ""}>{(f.live_hash || f.listed_hash || "").replace(/^sha256:/, "").slice(0, 12)}</span>
                </span>
                <span className="sub">{summaryOf(f)}</span>
              </button>
            );
          })}
        </div>
        {d ? (
          <div className="minw0 grid8">
            <div className="acts fhead">
              <b className="mono"><FileName path={d.file} /></b>
              <span className={"tagc " + (d.class === "guarded" ? "warn" : "")}>{d.class || "guarded"}</span>
              {!ed && canEdit(d) ? <button className="btn" title="Change this file before you approve it" onClick={() => void A.startEdit(c.id, d.file)}>Edit</button> : null}
            </div>
            <div className={"callout " + (d.class === "guarded" ? "warn" : "you")}><b>What the agent changed: </b>{summaryOf(d)}</div>
            {Array.isArray(d.argv) && d.argv.length ? d.argv.map((ra, i) => {
              const argv = Array.isArray(ra) ? ra : Array.isArray(ra.argv) ? ra.argv : [String(ra)];
              const rule = !Array.isArray(ra) && ra.rule ? ra.rule : null;
              return <div key={i}><p className="sub">{rule ? "Rule " + rule + " runs" : "A rule runs"} this program with these arguments:</p><Quote mono>{argv.map(a => JSON.stringify(a)).join(" ")}</Quote></div>;
            }) : null}
            {d.error ? <p className="line bad">{d.error}</p> : null}
            {body}
            {!ed && d.diff_truncated ? <p className="sub">The diff is cut short. Open the file to see the rest.</p> : null}
          </div>
        ) : <p className="empty">No files listed.</p>}
      </div>
    </div>
  );
}
