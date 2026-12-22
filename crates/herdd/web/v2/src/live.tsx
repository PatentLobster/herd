// The live view of a session: herdr's picture of its pane, drawn by term.ts's emulator as
// text, over the page. Read-only until the owner holds the session; then "Type here" takes
// herdr's keyboard of the pane and every key goes to it, until Let go, Hand back, closing the
// view, or herd ending it (a hand back from anywhere, another controller in herdr).

import { useEffect, useReducer, useRef, useState, type ClipboardEvent, type KeyboardEvent } from "react";
import { createPortal } from "react-dom";
import * as api from "./api";
import { css } from "./shared";
import * as S from "./store";
import { BOLD, colour, DIM, INVERSE, ITALIC, keyBytes, pasteBytes, runs, Screen, STRIKE, UNDER, type Run } from "./term";
import type { Command } from "./types";

/** herdd takes at most this much typing at once. */
const INPUT_MAX = 64 * 1024;

type Phase = { kind: "opening" } | { kind: "live" } | { kind: "closed"; reason: string };

const bytesOf = (b64: string) => Uint8Array.from(atob(b64), c => c.charCodeAt(0));
const errText = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** A run's classes and, for a colour beyond the 16, its style. */
function look(r: Run, cursor: boolean): { className: string; style?: ReturnType<typeof css> } {
  let fg = r.fg, bg = r.bg;
  const cls: string[] = [];
  if (r.at & INVERSE) {
    [fg, bg] = [bg, fg];
    if (fg < 0) cls.push("fi");
    if (bg < 0) cls.push("bi");
  }
  if (fg >= 0 && fg < 16) cls.push("f" + fg);
  if (bg >= 0 && bg < 16) cls.push("b" + bg);
  if (r.at & BOLD) cls.push("tb");
  if (r.at & DIM) cls.push("td");
  if (r.at & ITALIC) cls.push("ti");
  if (r.at & UNDER) cls.push("tu");
  if (r.at & STRIKE) cls.push("ts");
  if (cursor && r.cursor) cls.push("cur");
  const style: Record<string, string> = {};
  if (fg >= 16) style.color = colour(fg);
  if (bg >= 16) style.background = colour(bg);
  return { className: cls.join(" "), style: Object.keys(style).length ? css(style) : undefined };
}

export function LiveView({ sid, name, mine, takeOff, onTakeOver, onHandBack }: {
  sid: string;
  name: string;
  /** The owner holds the session (a take over, not herd's own hold). */
  mine: boolean;
  /** Why the session can't be taken over, or null. */
  takeOff: string | null;
  onTakeOver: () => Promise<Command | null>;
  onHandBack: () => Promise<void>;
}) {
  const [phase, setPhase] = useState<Phase>({ kind: "opening" });
  const [control, setControl] = useState(false);
  const [note, setNote] = useState<string | null>(null);
  const [opened, reopen] = useReducer((n: number) => n + 1, 0);
  const [, redraw] = useReducer((n: number) => n + 1, 0);
  const screen = useRef<Screen | null>(null);
  const view = useRef<string | null>(null);
  const term = useRef<HTMLDivElement>(null);
  const queue = useRef<string[]>([]);
  const sending = useRef(false);

  useEffect(() => {
    const dec = new TextDecoder();
    let raf = 0;
    const draw = () => { if (!raf) raf = requestAnimationFrame(() => { raf = 0; redraw(); }); };
    setPhase({ kind: "opening" });
    setControl(false);
    view.current = null;
    const close = api.openTerm(sid, n => {
      if (n.type === "hello") {
        view.current = n.view;
        screen.current = new Screen(n.cols, n.rows);
        setPhase({ kind: "live" });
        draw();
      } else if (n.type === "frame") {
        const s = screen.current || (screen.current = new Screen(n.cols, n.rows));
        s.resize(n.cols, n.rows);
        s.write(dec.decode(bytesOf(n.data), { stream: true }));
        draw();
      } else if (n.type === "control") {
        setControl(n.control);
        setNote(n.control ? null : n.reason);
      } else {
        view.current = null;
        queue.current = [];
        setControl(false);
        setPhase({ kind: "closed", reason: n.reason });
      }
    });
    return () => { close(); cancelAnimationFrame(raf); view.current = null; };
  }, [sid, opened]);

  useEffect(() => { if (control && term.current) term.current.focus(); }, [control]);

  /** Sends what was typed, in order, one call at a time: keys together, a paste alone. */
  const flush = async () => {
    if (sending.current) return;
    sending.current = true;
    try {
      while (queue.current.length) {
        const v = view.current;
        if (!v) { queue.current = []; break; }
        const q = queue.current;
        const paste = q.findIndex(t => t.startsWith("\x1b[200~"));
        const text = paste === 0 ? q.shift()! : q.splice(0, paste < 0 ? q.length : paste).join("");
        try {
          await api.call("term.input", { view: v, text });
        } catch (e) {
          queue.current = [];
          setControl(false);
          setNote(errText(e));
          break;
        }
      }
    } finally {
      sending.current = false;
    }
  };
  const type = (text: string) => {
    if (!control) return;
    if (new TextEncoder().encode(text).length > INPUT_MAX) { S.toast("That paste is too long: the view types at most 64 KB at once."); return; }
    queue.current.push(text);
    void flush();
  };

  const grab = async () => {
    const v = view.current;
    if (!v) return;
    try {
      const r = await api.call("term.control", { view: v });
      setControl(r.control);
      setNote(null);
    } catch (e) {
      S.toast(errText(e));
    }
  };
  const letGo = async () => {
    const v = view.current;
    setControl(false);
    if (v) { try { await api.call("term.release", { view: v }); } catch { /* the view or its keyboard is gone already */ } }
  };
  const takeOver = async () => {
    const c = await onTakeOver();
    if (c && c.status === "done") await grab();
  };
  const handBack = async () => {
    await letGo();
    await onHandBack();
  };

  // While the view has the keyboard, a key in the terminal is the pane's, not the page's.
  const onKey = (e: KeyboardEvent<HTMLDivElement>) => {
    if (!control || e.nativeEvent.isComposing) return;
    const b = keyBytes(e);
    if (b == null) return;
    e.preventDefault();
    e.stopPropagation();
    type(b);
  };
  const onPaste = (e: ClipboardEvent<HTMLDivElement>) => {
    if (!control) return;
    e.preventDefault();
    const t = e.clipboardData.getData("text/plain");
    if (t) type(pasteBytes(t));
  };

  const s = screen.current;
  const live = phase.kind === "live";
  const says = phase.kind === "opening" ? "Opening herdr's view of the pane."
    : phase.kind === "closed" ? phase.reason
    : control ? "Your keys go to the pane. Let go to stop typing; Hand back to let herd act on it again."
    : mine ? (note ? note + ". " : "") + "You hold it. Type here to send your keys to the pane."
    : "Read-only. Take it over to type into it.";
  // Over the page, outside the panel it opens from.
  return createPortal(
    <section className={"livesheet" + (control ? " typing" : "")} role="dialog" aria-label={`Live view of ${name}`} onKeyDown={e => { if (e.key === "Escape" && !control) S.setWatch(false); }}>
      <header>
        <div>
          <h2>{name}</h2>
          <p className="says" role="status">{says}</p>
        </div>
        <div className="acts">
          {live && !mine ? <button className="btn pri" disabled={!!takeOff} title={takeOff || "You hold it, and your keys go to its pane"} onClick={() => void takeOver()}>Take over</button> : null}
          {live && mine && !control ? <button className="btn pri" title="Your keys go to the pane through herdr" onClick={() => void grab()}>Type here</button> : null}
          {control ? <button className="btn" title="Your keys stop going to the pane; you still hold it" onClick={() => void letGo()}>Let go</button> : null}
          {mine ? <button className="btn" title="Ends your hold: herd types your note, if you wrote one, as its next message" onClick={() => void handBack()}>Hand back</button> : null}
          {phase.kind === "closed" ? <button className="btn" onClick={reopen}>Open again</button> : null}
          <button className="btn ghost" title="Closes the live view" onClick={() => S.setWatch(false)}>Close</button>
        </div>
      </header>
      <div className="lb">
        {s ? (
          <div ref={term} className="term" tabIndex={0} aria-label={`${name}'s terminal`} style={css({ "--cols": s.cols, "--rows": s.rows })} onKeyDown={onKey} onPaste={onPaste}>
            {s.lines.map((_, y) => (
              <div key={y} className="tl">
                {runs(s, y).map((r, i) => { const l = look(r, live); return <span key={i} className={l.className || undefined} style={l.style}>{r.text}</span>; })}
              </div>
            ))}
          </div>
        ) : null}
      </div>
    </section>,
    document.body,
  );
}
