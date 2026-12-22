// Editing the profile from Settings: the files herdd hands out (profile.read), the one change
// on screen with herdd's dry run of it (profile.set with check), and the Profile files editor
// (profile.write with check, then without). Every change is checked by herdd before it is
// offered, so the owner sees what will happen (applies at once, or waits for approval) before
// Save. A write never approves anything: a loosening waits in an ack, approved with the
// existing Approve (attn.approve).

import { useEffect, useSyncExternalStore } from "react";
import * as api from "./api";
import { refresh } from "./policy";
import * as S from "./store";
import { isConflict, writtenWords, type CheckResult, type FileError, type ProfileFile } from "./profile_edit";

/** The one structured change on screen. */
export interface Draft {
  file: string;
  path: (string | number)[];
  /** null removes the key. */
  value: unknown;
  /** Several keys as one change (profile.set `sets`), instead of path and value. */
  sets?: SetOne[];
  /** Where on the page the change was asked for (a Get started row), so it shows there. */
  origin?: string;
  /** What the owner asked for, in words. */
  label: string;
  base: string;
  check?: CheckResult;
  error?: string;
  errors?: FileError[];
  busy: boolean;
}

/** The Profile files editor. */
export interface Editor {
  file: string;
  base: string;
  original: string;
  text: string;
  check?: CheckResult;
  errors: FileError[];
  /** The file changed on disk since it was read: its new hash. */
  conflict: string | null;
  error?: string;
  busy: boolean;
}

/** One key of a change with several (profile.set `sets`); a null value removes the key. */
export interface SetOne { path: (string | number)[]; value: unknown }

interface PState {
  files: Map<string, { data?: ProfileFile; error?: string; loading: boolean }>;
  draft: Draft | null;
  editor: Editor | null;
  /** What the last save did, kept so its ack shows with Approve. */
  last: CheckResult | null;
  /** The origin of the draft the last save wrote. */
  lastOrigin?: string;
  /** What the owner asked for in the last save, in words (the draft's label). */
  lastLabel?: string;
}

let state: PState = { files: new Map(), draft: null, editor: null, last: null };
const fns = new Set<() => void>();
function set(p: Partial<PState>) { state = { ...state, ...p }; for (const fn of fns) fn(); }
const sub = (fn: () => void) => { fns.add(fn); return () => { fns.delete(fn); }; };
export const getP = () => state;
export function useP<T>(sel: (s: PState) => T): T { return useSyncExternalStore(sub, () => sel(state)); }

const call = <T>(method: string, params: object): Promise<T> => api.call(method as api.Method, params as never) as unknown as Promise<T>;
const errText = (e: unknown) => (e instanceof Error ? e.message : String(e));
const errorsOf = (e: unknown): FileError[] | null => {
  if (!(e instanceof api.RpcError) || e.detail.reason !== "invalid" || !Array.isArray(e.detail.errors)) return null;
  return e.detail.errors as FileError[];
};

function putFile(file: string, v: { data?: ProfileFile; error?: string; loading: boolean }) {
  const m = new Map(state.files); m.set(file, v); set({ files: m });
}

/** Reads `file` from herdd again. */
export async function loadFile(file: string): Promise<ProfileFile | undefined> {
  const had = state.files.get(file);
  putFile(file, { ...(had || {}), loading: true });
  try {
    const data = await call<ProfileFile>("profile.read", { file });
    putFile(file, { data, loading: false });
    return data;
  } catch (e) {
    putFile(file, { ...(had || {}), error: errText(e), loading: false });
    return undefined;
  }
}

let wired = false;
function wire() {
  if (wired) return;
  wired = true;
  // A profile change, by the board or by hand, lands as policy.* or config.* events, or a new
  // ack: read the files on screen again.
  let t: ReturnType<typeof setTimeout> | undefined;
  api.subscribe(n => {
    if (n.type === "gap" || (n.type === "event" && /^(policy\.|config\.|cmd\.)/.test(n.event.kind))) {
      clearTimeout(t);
      t = setTimeout(() => { for (const f of state.files.keys()) void loadFile(f); }, 300);
    }
  });
}

/** `file` as herdd has it, read once the page is signed in and again after changes. */
export function useFile(file: string) {
  const e = useP(s => s.files.get(file));
  const auth = S.useStore(s => s.auth);
  useEffect(() => { wire(); if (auth === "in" && !state.files.has(file)) void loadFile(file); }, [file, auth]);
  return e || { loading: true };
}

// ------------------------------------------------------------------ one structured change

/** Asks herdd what setting `path` to `value` would do (profile.set with check), and puts the
 * answer on screen with Save and Cancel. Nothing is written yet. */
export async function propose(file: string, path: (string | number)[], value: unknown, label: string, origin?: string) {
  await proposeDraft({ file, path, value, label, origin });
}

/** As propose, for several keys of one file as one change (profile.set `sets`). */
export async function proposeSets(file: string, sets: SetOne[], label: string, origin?: string) {
  if (sets.length === 1) return propose(file, sets[0]!.path, sets[0]!.value, label, origin);
  await proposeDraft({ file, path: [], value: null, sets, label, origin });
}

/** profile.set's params for a draft: its path and value, or its sets. */
const keysOf = (d: Pick<Draft, "path" | "value" | "sets">) => (d.sets ? { sets: d.sets } : { path: d.path, value: d.value });

async function proposeDraft(x: { file: string; path: (string | number)[]; value: unknown; sets?: SetOne[]; label: string; origin?: string }) {
  const { file } = x;
  const f = state.files.get(file)?.data || await loadFile(file);
  if (!f) { S.toast(`herd could not read ${file}.`); return; }
  const d: Draft = { ...x, base: f.hash, busy: true };
  if (!d.origin) delete d.origin;
  if (!d.sets) delete d.sets;
  set({ draft: d });
  try {
    const check = await call<CheckResult>("profile.set", { file, ...keysOf(d), base_hash: f.hash, check: true });
    if (state.draft !== d) return;
    set({ draft: { ...d, check, errors: check.errors || [], busy: false } });
  } catch (e) {
    if (state.draft !== d) return;
    if (isConflict(e instanceof api.RpcError ? e : null)) void loadFile(file);
    set({ draft: { ...d, busy: false, error: isConflict(e instanceof api.RpcError ? e : null) ? `${file} changed on disk since the board read it. Make the change again on the new version.` : errText(e) } });
  }
}

export const cancelDraft = () => set({ draft: null });

/** Writes the change on screen: exactly what the dry run showed, from the same base. */
export async function saveDraft() {
  const d = state.draft;
  if (!d || d.busy || !d.check || (d.check.errors && d.check.errors.length)) return;
  set({ draft: { ...d, busy: true } });
  try {
    const r = await call<CheckResult>("profile.set", { file: d.file, ...keysOf(d), base_hash: d.base });
    set({ draft: null, last: r, lastOrigin: d.origin, lastLabel: d.label });
    S.toast(writtenWords(r));
    refresh();
    void loadFile(d.file);
  } catch (e) {
    const errs = errorsOf(e);
    const conflict = isConflict(e instanceof api.RpcError ? e : null);
    if (conflict) void loadFile(d.file);
    set({ draft: { ...d, busy: false, errors: errs || d.errors, error: conflict ? `${d.file} changed on disk since the board read it. Nothing was written; make the change again on the new version.` : errs ? undefined : errText(e) } });
  }
}

// ------------------------------------------------------------------ the Profile files editor

/** Opens `file` in the editor, from herdd's copy. */
export async function openEditor(file: string) {
  const f = await loadFile(file);
  if (!f) { set({ editor: { file, base: "", original: "", text: "", errors: [], conflict: null, busy: false, error: state.files.get(file)?.error || `herd could not read ${file}.` } }); return; }
  if (f.text == null) { set({ editor: { file, base: f.hash, original: "", text: "", errors: [], conflict: null, busy: false, error: f.error || `${file} cannot be edited here.` } }); return; }
  set({ editor: { file, base: f.hash, original: f.text, text: f.text, errors: [], conflict: null, busy: false } });
}

export function typeText(text: string) {
  const e = state.editor;
  if (!e) return;
  // A check was of the text before this change: it goes once the owner types.
  set({ editor: { ...e, text, check: undefined, errors: [] } });
}

async function writeEditor(check: boolean) {
  const e = state.editor;
  if (!e || e.busy) return;
  set({ editor: { ...e, busy: true, error: undefined } });
  const params = { file: e.file, text: e.text, base_hash: e.base, ...(check ? { check: true } : {}) };
  try {
    const r = await call<CheckResult>("profile.write", params);
    const cur = state.editor;
    if (!cur || cur.file !== e.file || cur.text !== e.text) { if (cur) set({ editor: { ...cur, busy: false } }); return; }
    if (check) { set({ editor: { ...cur, busy: false, check: r, errors: r.errors || [] } }); return; }
    S.toast(writtenWords(r));
    set({ last: r, lastOrigin: undefined, lastLabel: undefined });
    refresh();
    const f = await loadFile(e.file);
    set({ editor: { file: e.file, base: r.hash, original: e.text, text: e.text, errors: [], conflict: null, busy: false, check: r, ...(f && f.hash !== r.hash ? { conflict: f.hash } : {}) } });
  } catch (x) {
    const cur = state.editor || e;
    const errs = errorsOf(x);
    if (isConflict(x instanceof api.RpcError ? x : null)) {
      const h = x instanceof api.RpcError && typeof x.detail.hash === "string" ? x.detail.hash : "";
      set({ editor: { ...cur, busy: false, conflict: h || "changed" } });
      void loadFile(e.file);
      return;
    }
    set({ editor: { ...cur, busy: false, errors: errs || [], error: errs ? undefined : errText(x) } });
  }
}

/** Check: herdd's dry run of the text in the box. */
export const checkEditor = () => writeEditor(true);
/** Save: the text in the box, from the hash the box started from. */
export const saveEditor = () => writeEditor(false);

/** The file changed on disk: drop my text and load the new version. */
export const reloadEditor = () => { const e = state.editor; if (e) void openEditor(e.file); };

/** The file changed on disk: keep my text, and start it from the new version (the next Check
 * and Save compare against that version, so the owner sees what the other change did). */
export async function rebaseEditor() {
  const e = state.editor;
  if (!e) return;
  const f = await loadFile(e.file);
  if (!f) return;
  set({ editor: { ...e, base: f.hash, original: f.text || "", conflict: null, check: undefined, errors: [] } });
}

export const closeEditor = () => set({ editor: null });

/** Opens `file` in the editor with `snippet` added at its end, unsaved: the owner reads it,
 * edits it, then Check and Save as for any change. */
export async function insertExample(file: string, snippet: string) {
  const e = state.editor;
  if (e && e.file === file && e.text !== e.original) { typeText(e.text.replace(/\n*$/, "\n\n") + snippet); return; }
  await openEditor(file);
  const now = state.editor;
  if (!now || now.file !== file || now.error) return;
  typeText((now.text ? now.text.replace(/\n*$/, "\n\n") : "") + snippet);
}
export const clearLast = () => set({ last: null, lastOrigin: undefined, lastLabel: undefined });
