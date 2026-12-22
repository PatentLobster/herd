// The answers and params of the herdd calls board v2 uses, hand-written from
// docs/reference/wire.md and the recordings in web/dev/recorded/. One file, so a change to
// the wire shows up in one place.

export type HerdrState = "connected" | "readonly" | "unreachable" | "off";

/** One protocol error (wire.md section 3). */
export interface WireError { code: string; message: string; detail?: Record<string, unknown>; next?: string | null }

// ------------------------------------------------------------------ layout.get

export interface Rect { x: number; y: number; w: number; h: number }

/** One pane of a tab at herdr's geometry, in cells. */
export interface LayoutPane extends Rect {
  pane: string;
  focused: boolean;
  /** The live or starting session row bound to the pane, managed or not; null when none. */
  session: string | null;
  /** herdr's agent kind in the pane; null for a plain shell. */
  agent: string | null;
  /** The name the owner gave the pane in herdr; null when none. */
  label: string | null;
}

/** One split of a tab, as herdr reports it: the rectangle it divides, the direction of the
 * cut (`right`: side by side, `down`: stacked) and the first side's share. */
export interface LayoutSplit extends Rect { direction: string; ratio: number }

export interface LayoutTab {
  id: string;
  label: string;
  area: Rect;
  /** One pane fills the tab (herdr's zoom); the focused pane is the zoomed one. */
  zoomed?: boolean;
  /** The tab's splits; empty for a one-pane tab. */
  splits?: LayoutSplit[];
  panes: LayoutPane[];
}
export interface LayoutWorkspace { id: string; label: string; tabs: LayoutTab[] }
export interface Layout { herdr: HerdrState; at: string | null; workspaces: LayoutWorkspace[] }

// ------------------------------------------------------------------ sessions.list

export type SessionState = "starting" | "live" | "exited" | "lost";
export type SessionStatus = "idle" | "working" | "done" | "blocked" | "unknown";

export interface Session {
  id: string;
  harness: string;
  harness_session: string | null;
  role: string | null;
  name: string | null;
  plan: string | null;
  item: string | null;
  state: SessionState | null;
  status: SessionStatus | null;
  blocked_kind: string | null;
  pane: string | null;
  where: string | null;
  perm: string | null;
  contract_via: string | null;
  resume: string[] | null;
  blocked_text?: string;
  status_at?: string;
  created_at?: string;
  last_milestone_at?: string;
  last_turn_at?: string;
  model?: string;
  composer_dirty?: boolean;
  restored?: boolean;
  has_news?: boolean;
  focusable?: boolean;
  unavailable?: Record<string, string>;
  /** Left out while the session is free: herd may type into it at its levels. */
  guard?: Guard;
  /** How herd's messages reach it now: `hook` (Claude Code's hooks carry them) or `keys`
   * (typed once the pane rests). Only for live sessions herd started. */
  delivery?: "hook" | "keys";
  /** The judge's latest answer about it; left out while the judge never answered. */
  judged?: Judged;
  /** For a live agent herd did not start: the roles session.adopt may give it, those among
   * planner, worker and desk its harness's manifest lists. */
  adopt_roles?: string[];
}

/** The judge's latest answer about a session (profile.md section 6, "The judge"): its verdict
 * (null when it gave no answer), its one line or what went wrong, why it gave none, and when.
 * `reason` is a program's text: shown as plain text. */
export interface Judged {
  verdict: "done" | "continue" | "needs_user" | "blocked" | null;
  reason: string;
  error?: string;
  at: string;
}

/** A session's guard (wire.md section 8, "Take over and hand back"). `guarded`: herd asks
 * the owner before it acts on it. `held`: the owner took it over, herd types nothing into it
 * and parks what it would do there until the owner hands it back. */
export interface Guard {
  mode: "guarded" | "held";
  /** Who set it; for `held`, who holds it (the owner on the board, or `local` from a shell). */
  by: { kind: string; id: string };
  since: string;
  reason?: string;
  /** While held: the acts herd parked since it was taken over. */
  parked?: number;
}

// ------------------------------------------------------------------ board.get

export interface BoardRow {
  key: string;
  why: string | null;
  text: string | null;
  session: { id: string; name?: string | null; role?: string | null; status?: SessionStatus | null; item?: string | null } | null;
  item: { id: string } | null;
  commands: { id: string; kind: string; level: string | null }[];
  since?: string;
  /** On a card of herd's supervisor: its decision, and for `act` the command it suggests. */
  supervisor?: { decision: string; command?: string };
  /** On a row that asks you to decide: its decision card. */
  card?: Card;
  /** On herd's notice that a lane meets the bar: the light it earned, which a button sets. */
  promote?: { lane: string; light: Light };
  /** On a notice the board can act on: a review herd won't start past its rounds, or an
   * issue with no acceptance criteria. */
  notice?: NoticeAct;
}
/** A decision card (wire.md section 7, "Decision cards"), as the Inbox row shows it. */
export interface Card {
  key: string;
  kind: "approval" | "question";
  /** herd's own short line. */
  title: string;
  /** What is asked: the question as the agent wrote it, or why the command waits. */
  ask: string;
  options: CardOption[];
  /** Where the board says more, such as `/#cmd/<id>`. */
  link: string;
  expires_at: string | null;
  command: string | null;
  session: string | null;
  item: string | null;
}
export type CardOption = "approve" | "deny" | "reply" | "later";
/** One command herd's supervisor filed on shift that ran without your click, with its undo
 * (wire.md section 7, `supervisor.decided`). */
export interface SupervisorDecided {
  command: string;
  kind: string;
  at: string;
  status: string;
  item: string | null;
  session: string | null;
  text: string | null;
  /** What you file to take it back; null when it can't be, or was. */
  undo: { kind: Kind; label: string; params: Record<string, unknown> } | null;
  undone: boolean;
  why_not: string | null;
}
/** herd's supervisor on the board: its mode, today's meter and what it decided without you
 * (wire.md section 7). */
export interface BoardSupervisor {
  mode: "off" | "on_call" | "on_shift";
  /** When a switch with an end ends, and the mode herd puts it back in then. */
  until?: string | null;
  then?: "off" | "on_call" | null;
  configured: boolean;
  budget_usd: number | null;
  max_wakes: number | null;
  /** The fuse: the most cards it puts in front of you in any hour, the cards of the last
   * hour, and while the fuse holds its wakes, until when. */
  max_tells?: number | null;
  tells_hour?: number;
  quiet_until?: string | null;
  today: { wakes: number; usd: number };
  stopped: boolean;
  decided: SupervisorDecided[];
}
export type BoardSection = "needs_you" | "notices" | "finished" | "working" | "safe_to_close" | "stale" | "idle";
export interface BoardPlan { id: string; title: string; state?: string; planner: string | null; counts: Record<string, number>; startable: string[] }
export interface Board {
  cursor: string;
  profile: string;
  paused: boolean;
  herdr: HerdrState;
  forge: string;
  forge_why?: string;
  web_session: boolean;
  sections: Record<BoardSection, BoardRow[]>;
  plans: BoardPlan[];
  unseen: number;
  /** The live away window's end, when one is open. */
  away_until?: string | null;
  /** herd's supervisor; left out while it is off and none is set up. */
  supervisor?: BoardSupervisor;
  /** Review backpressure; left out while policy.toml has no `[backpressure]` table. */
  backpressure?: BoardBackpressure;
  /** The cost ledger rolled up; left out while it is empty and no budget or supervisor is set. */
  costs?: BoardCosts;
}
/** Today's spend and the total of one group, in US dollars. */
export interface CostSum { today_usd: number; total_usd: number }
/** The cost ledger on the board (wire.md section 7): what herd read from the sessions' transcripts. */
export interface BoardCosts extends CostSum {
  /** Whether `[transcripts]` names a folder: without one herd reads nothing. */
  reading: boolean;
  lanes: (CostSum & { lane: string; budget_usd: number | null; warn_usd: number | null; state: "ok" | "warn" | "over" | "unread"; unpriced: string[] })[];
  /** The day's total against `[budget] total`; null without one. */
  total: { budget_usd: number; warn_usd: number; state: "ok" | "warn" | "over" | "unread" } | null;
  /** `[budget] item`: herd holds an item each time it spends this much more; null without one. */
  item_budget_usd: number | null;
  /** A role of herd's own calls (judge, supervisor) has `own`, and the calls today whose program reported no cost. */
  roles: (CostSum & { role: string; own?: boolean; unknown_calls?: number })[];
  plans: (CostSum & { plan: string })[];
  /** `hold_at_usd`: what the item has spent in all when herd holds it next; `held`: a budget hold stands. */
  items: (CostSum & { item: string; plan: string | null; lane: string | null; hold_at_usd?: number | null; held?: boolean })[];
  models: { model: string; input: number; output: number; cache_read: number; cache_write: number; usd: number | null }[];
  uncounted: { session: string; name: string | null; role: string | null; harness: string; item: string | null; lane: string | null; status: string; why: string }[];
  uncounted_total: number;
  /** The supervisor's own spend today, as its program reported it, and its budget. */
  supervisor: { today_usd: number; budget_usd: number | null } | null;
}
/** What waits for the owner, and whether it holds new work in dim and dark lanes (wire.md section 7). */
export interface BoardBackpressure {
  waiting: number;
  on: boolean;
  queue: { item: string; pr: string | null; why: "ready" | "verdict" | "approved" }[];
}

// ------------------------------------------------------------------ pane.peek

export interface PanePeek { pane: string; session: string | null; text: string | null }
export interface PanePeekResult { panes: PanePeek[] }

// ------------------------------------------------------------------ prs.list (the part the Floor reads)

export interface Pr {
  repo: string;
  number: number;
  url: string;
  title: string;
  state: string;
  draft: boolean;
  checks: { state: string | null; failed?: string[] } | null;
  mergeable: string | null;
  behind: boolean | null;
  review: string | null;
  threads: { unresolved: number; counted: number | null } | null;
  item: { id: string } | string | null;
  session: { id: string } | string | null;
}
export interface PrsList { prs: Pr[]; merged?: Pr[]; forge: string; forge_why?: string | null }

// ------------------------------------------------------------------ library.list (the part the panel reads)

export interface Artifact {
  path: string;
  category: string;
  title: string;
  description: string;
  updated: string | null;
  url: string | null;
  live_session: { id: string; name: string | null } | null;
}
export interface LibraryList { available: boolean; why: string | null; artifacts: Artifact[] }

// ------------------------------------------------------------------ settings.get / settings.set

export type Group = "tab" | "plan" | "state" | "none";
export type Sort = "need" | "quiet" | "name" | "pane" | "mine";
export type FloorLayoutKind = "tiles" | "rows" | "map";

/** A saved Floor view: the filter, the chip, the grouping, the sort and the layout. */
export interface FloorView { name: string; q: string; chip: string | null; group: Group; sort: Sort; layout: FloorLayoutKind }

/** This machine's Floor preferences (herdd keeps them in state/board-settings.json). */
export interface FloorPrefs {
  group: Group | null;
  sort: Sort | null;
  layout: FloorLayoutKind | null;
  /** My order: tile keys, first to last. */
  order: string[];
  /** Pinned tile keys. */
  pins: string[];
  views: FloorView[];
}
/** What the owner has read or hidden on this machine's board: What's new by its version, and
 * Home's Get started card. */
export interface SeenPrefs { whats_new: string | null; setup_hidden: boolean }
export interface Settings { repos: unknown[]; hidden: string[]; floor: FloorPrefs; seen?: SeenPrefs; file: string }
export interface SettingsSet { hidden?: string[]; floor?: FloorPrefs; seen?: SeenPrefs }

// ------------------------------------------------------------------ cmd.submit

export type CommandStatus = "suggested" | "approved" | "running" | "done" | "failed" | "refused" | "unknown" | "dismissed" | "expired";
export interface Command {
  id: string;
  kind: string;
  status: CommandStatus;
  level: string | null;
  reason: string | null;
  result: Record<string, unknown> | null;
}
export interface SubmitResult { command: Command }

/** The params of each command kind the Floor sends (wire.md section 8). */
export interface KindParams {
  "pane.focus": { session: string } | { pane: string };
  "pane.reply": { session: string; text: string };
  "pane.move": { pane: string; tab: string; target?: string; split: "right" | "down"; ratio?: number };
  "pane.swap": { pane: string; target: string };
  "pane.resize": { pane: string; direction: "left" | "right" | "up" | "down"; amount: number };
  "session.close": { session: string; force?: boolean };
  "nudge.continue": { session: string };
  "nudge.report": { session: string };
  "nudge.ci": { session: string };
  "nudge.conflict": { session: string };
  "nudge.comments": { session: string };
  "session.take_over": { session: string; reason?: string };
  "session.hand_back": { session: string; note?: string };
  "session.guard": { session: string; mode: "free" | "guarded" };
  /** Gives an agent herd did not start a role, in place: exactly one of session or pane. */
  "session.adopt": { session?: string; pane?: string; role: "planner" | "worker" | "desk"; plan?: string; item?: string };
  "supervisor.mode": { mode: "off" | "on_call" | "on_shift"; until?: string };
}
export type Kind = keyof KindParams;

// ------------------------------------------------------------------ events

export interface HerdEvent {
  id: string;
  cursor: string;
  ts: string;
  kind: string;
  subject: { plan?: string; item?: string; session?: string };
  payload: Record<string, unknown>;
}

/** The answer of POST /api/session, as api.ts keeps it for its tab. */
export interface SignIn { token: string; profile?: string; machine?: string; expires_at?: string | null }

// --- board-v2-work ---
// Plans, PRs, Library and Start a session: the calls they make beyond the Floor's, as wire.md
// section 7 and the recordings give them.

/** A work item (items.list, items.get). */
export interface Item {
  id: string;
  plan: string;
  key: string;
  title: string;
  done_rule: string;
  state: string;
  repo: string | null;
  ticket: string | null;
  branch: string | null;
  pr: number | null;
  head_sha: string | null;
  land_sha: string | null;
  verdict: string | null;
  depends_on: string[];
  startable: boolean;
  note_path: string | null;
  /** Its live worker herd started, or null. */
  session: string | null;
  updated_at: string;
  /** Its lane and light, and why. Left out while policy.toml has no lane and the item is
   * not forced Lit. */
  lane?: ItemLane;
}
/** An item's lane (null: in none), its light now, the sentence that says why, the switch
 * behind a dim or dark light with its end, and its holds while the item is forced Lit. */
export interface ItemLane { name: string | null; light: Light; why: string; grant?: string; until?: string | null; holds?: Hold[] }
/** One hold of a forced Lit: its id among the item's holds, what made it (`move`: herd, when
 * a change moved the item into a lane; `force`: a lit.force), why, who made it and when. An
 * item is forced Lit while it has at least one. */
export interface Hold { id: string; source: string; reason: string; by: { kind: string; id: string }; at: string }
export type Light = "lit" | "dim" | "dark";
/** A preset of the lanes' lights (profile.md section 3, "Presets"): `today`, herd's own, or a
 * name of `[presets]`. */
export type PresetName = string;

/** One command row as items.get and cmd.list give it. */
export interface CommandRow {
  id: string;
  kind: string;
  status: CommandStatus;
  level: string | null;
  reason: string | null;
  created_at: string;
  params?: Record<string, unknown>;
}

/** items.get: the item, its reports (agent text, shown as plain text), sessions, incidents and commands. */
export interface ItemDetail {
  item: Item;
  reports: { id?: string; body: unknown; session?: string | null; created_at?: string }[];
  sessions: Session[];
  incidents: { id: number; kind: string; subject: string; open: boolean }[];
  commands: CommandRow[];
}

/** One event as events.read gives it (HerdEvent with its actor). */
export interface WorkEvent extends HerdEvent { actor?: { kind: string; id: string } }
export interface EventsRead { events: WorkEvent[]; next: string; head: string; more: boolean }

/** hello: what this herdd can do; `harness.<name>` names the harnesses it starts. */
export interface Hello { daemon: string; rev: number; api: number; profile: string; machine: string; head: string; paused: boolean; capabilities: string[] }

/** prs.list's whole PR (the Floor reads only the part in Pr). */
export interface PrFull extends Omit<Pr, "item" | "session"> {
  branch: string;
  base: string;
  ticket: string | null;
  need: "action" | "ready" | "review" | "draft" | null;
  additions: number;
  deletions: number;
  created_at: string;
  updated_at: string;
  item: { id: string; plan: string; state: string; title: string } | null;
  session: { id: string; name: string | null; role: string | null; harness: string; state: string; status: string | null } | null;
  commands: { id: string; kind: string; status: string; level: string | null }[];
}
export interface PrsFull { prs: PrFull[]; merged: PrFull[]; forge: string; forge_why?: string | null; fetched_at: string | null; host?: string }

/** library.list's whole artifact (the Floor's panel reads only the part in Artifact). */
export interface ArtifactFull extends Artifact {
  slug: string;
  created: string | null;
  has_page: boolean;
  thumb: string | null;
  thumb_state: "ready" | "making" | "failed" | "none" | string;
  session: { id: string | null; harness: string | null; herd: string | null; resume: string | null } | null;
  live_session: { id: string; name: string | null; role?: string | null; state?: string | null } | null;
  /** The artifact's version (0 before versions were counted) and who made it. */
  version?: number;
  author?: ArtifactAuthor | null;
  /** How many comments the owner left on it. */
  comment_count?: number;
}
export interface ArtifactAuthor { at: string | null; op: string | null; harness: string | null; session: string | null; herd: string | null }
/** One comment of the owner's, and whether herd sent it to the session that made the artifact. */
export interface ArtifactComment {
  id: string;
  at: string;
  author: string;
  text: string;
  state: "waiting" | "sent" | "not_sent" | string;
  note: string | null;
}
export interface LibraryFull {
  available: boolean;
  why: string | null;
  content_origin: string | null;
  links_base: string | null;
  categories: string[];
  artifacts: ArtifactFull[];
  skipped?: number;
}
/** library.get: the artifact, its links and every session that published it. */
export interface ArtifactPage extends ArtifactFull {
  links: Record<string, string>;
  sessions: { id: string | null; harness: string | null; herd: string | null; cwd?: string | null; resume: string | null; herd_session: { id: string; name: string | null; role: string | null; state: string | null } | null }[];
  /** The thread, oldest first; where a new comment goes (null: nowhere, comment_note says why);
   *  and how long herd waits after the last comment before it sends them. */
  comments?: ArtifactComment[];
  comment_to?: { id: string; name: string | null; role?: string | null; state?: string | null } | null;
  comment_note?: string | null;
  comment_quiet_s?: number;
}

/** The params of the two starts these screens send (wire.md section 8). */
export interface StartParams {
  role: string;
  plan?: string;
  item?: string;
  harness?: string;
  perm?: string;
  model?: string;
  repo?: string;
  workspace?: string;
  focus?: boolean;
  force?: boolean;
  prompt?: string;
  cwd?: string;
}
export interface WorkKindParams {
  "session.start": StartParams;
  "pr_session.start": { repo: string; pr: number; task: "ci" | "conflict" | "comments" | "review" };
  "nudge.ci": { session: string };
  "nudge.conflict": { session: string };
  "nudge.comments": { session: string };
}

// --- board-v2-attention ---
// Home, Activity, the profile changes review and command detail.

/** Who filed a command or caused an event (wire.md section 5). */
export interface CmdActor { kind: string; id: string }

/** A command as cmd.get and cmd.list give it (data.md section 7). The Inbox builds a partial
 * one from a board row before cmd.list answers, so some fields may be null. */
export interface CmdFull extends Omit<Command, "status"> {
  status: CommandStatus | "observed";
  class: string;
  params: Record<string, unknown>;
  actor: CmdActor | null;
  channel: string | null;
  cause: string | null;
  rendered: string | null;
  created_at: string | null;
  expires_at: string | null;
  /** Who approved an act command that is approved or ran: you on the board, or herd by
   * itself at level auto. Left out for one that waits or was never approved. */
  approved_by?: "owner" | "herd";
  /** cmd.get only: the decide() trace stored with the command's level. */
  trace?: LevelTrace[];
}
export interface CmdListAnswer { commands: CmdFull[]; more: boolean }

/** An event with who caused it (wire.md section 6). */
export interface HerdEventFull extends HerdEvent { actor: CmdActor | null; channel?: string; cause: string | null }
export interface EventsReadAnswer { events: HerdEventFull[]; next: string; head: string; more: boolean }

/** One layer of decide()'s trace (policy.show with kind). */
export type LevelTrace = TraceLayer;
export interface KindPolicy { paused: boolean; kind?: string; class?: string; level?: string | null; trace?: LevelTrace[] }

/** One file of an ack (ack.diff). */
export interface AckDiffFile {
  file: string;
  listed_hash: string | null;
  live_hash: string | null;
  acked_hash?: string | null;
  matches: boolean;
  class: string;
  summary: string[] | string | null;
  argv: ({ rule?: string; argv?: string[] } | string[])[] | null;
  diff: string | null;
  diff_truncated?: boolean;
  error: string | null;
}
export interface AckDiffAnswer { id: string; status: string; matches: boolean; files: AckDiffFile[] }
/** The live text of one file of an ack, for the owner to edit (ack.file). */
export interface AckFileAnswer { id: string; file: string; listed_hash: string; live_hash: string; matches: boolean; content: string | null; error: string | null }
/** herdd's problem with an edited file (ack.approve_edited, reason invalid). */
export interface AckEditError { file?: string; line?: number | null; key?: string | null; message: string; suggestion?: string | null }

/** An item whose PR is open with no live session (board.get's orphans). */
export interface OrphanRow { item: string; pr: string; why: string }
/** An item's repository, for the rows Settings hides (items.list). */
export interface ItemRepo { id: string; repo: string | null }
// --- board-v2-shell ---

// ------------------------------------------------------------------ sessions.timeline

/** One session's strip: the buckets (0 the oldest) with a mark of each kind. */
export interface TimelineRow { session: string; owner: number[]; agent: number[]; nudge: number[] }
/** Six hours before `until` in `buckets` buckets of `bucket_s` seconds; `until` is the end of
 * the bucket that holds now. */
export interface Timeline { since: string; until: string; bucket_s: number; buckets: number; sessions: TimelineRow[] }

// ------------------------------------------------------------------ policy.show

export type Level = "off" | "observe" | "suggest" | "click" | "auto";
/** A live grant. A switch (origin lane) also names its lane and the light it switches it to. */
export interface Grant { id: string; origin?: string; kinds: string[]; level: Level | string; plan?: string | null; repo?: string | null; created_at?: string; expires_at?: string | null; lane?: string; light?: string }
/** A lane of policy.toml as policy.show gives it: what it covers, what dim and dark raise,
 * the longest switch, and its light now. */
export interface Lane { name: string; match: { repo?: string; plan?: string; kind?: string; paths?: string[] }; dim: Record<string, string>; dark: Record<string, string>; max_hours: number; max_risk?: number; max_complexity?: number; max_files?: number; max_lines?: number; light: Light; grant?: string | null; until?: string | null; /** false while policy.toml says `sandbox = false`: its sessions start without their sandbox while it is dim or dark. Left out otherwise. */ sandbox?: boolean; /** While policy.toml has [grades]. */ grade?: LaneGrade; /** While the lane is in shadow. */ shadow?: LaneShadow; /** While the lane has a schedule. */ schedule?: LaneSchedule; /** While a later start of the lane waits. */ start?: LaneStart }
/** A lane's schedule as policy.toml has it, with the next opening herd hasn't decided
 * (`next`, `ends`) and the one you skipped while it is to come or under way (`skipped`). */
export interface LaneSchedule { days: string[]; from: string; until: string; light: Light; timezone?: string | null; next?: string; ends?: string; skipped?: string }
/** A lane's later start: its light from `from` until `until` (none for lit), and the lane.switch that set it. */
export interface LaneStart { light: Light; from: string; until?: string | null; command: string }
/** A lane's grades over its last runs (profile.md section 3, "[grades]"): how many runs, how
 * many independent review passed, the false positives (reverts among them) and the owner's overrides, where that
 * stands against the bar and why, and how many of its items are done. */
export interface LaneGrade { runs: number; passed: number; false_positives: number; overrides: number; /** Of the false positives, the runs whose merged pull request was reverted. */ reverts?: number; standing: "few" | "meets" | "below"; why: string; done: number }
/** A lane in shadow: of its latest commands that dark would have run by itself, how many the
 * owner approved, dismissed, and how many still wait. */
export interface LaneShadow { would_run: number; approved: number; dismissed: number; waiting: number }
/** policy.toml's [grades] as policy.show gives it, with the window of runs graded. */
export interface GradesBar { runs: number; pass: number; false_positives: number; overrides: number; audit: number; window: number }
/** policy.toml's [away] as policy.show gives it, with the live window's end. */
export interface Away { kinds: string[]; new_work: string[]; max_hours: number; until?: string | null }
export interface PendingFile { file: string; content_hash: string; command: string | null }
/** One layer of decide()'s trace (wire.md section 7). */
export interface TraceLayer { layer: string; level?: string; file?: string; acknowledged?: boolean; none?: boolean; grant?: string; why?: string; paused?: boolean; lane?: string | null; light?: string; holds?: Hold[]; ignored?: string; gives?: string; /** The lane layer of an item outside its lane's band: why it stays Lit. */ band?: string; /** The `sent_back` layer: the level the command was approved at, and by whom. */ from?: string; approved_by?: "owner" | "herd"; /** The `shadow` layer: whether dark would have run it by itself. */ run?: boolean }
/** policy.toml [hand_back] parked: what herd does, after a hand back, with its own acts it
 * parked while you held the session. */
export type HandBackParked = "cards" | "type" | "drop";
export interface Policy {
  paused: boolean;
  pause_reason?: string;
  levels: Record<string, string>;
  grants: Grant[];
  pending: PendingFile[];
  /** null until a profile is acknowledged. */
  away?: Away | null;
  /** The lanes of policy.toml in file order. Left out while it has none. */
  lanes?: Lane[];
  /** While there are lanes: each preset policy.toml has (today always) and the light it gives
   * every lane. */
  presets?: Record<PresetName, Record<string, Light>>;
  /** How long each preset that says so lasts: `{until: "07:00"}` or `{for: "8h"}`. */
  preset_lengths?: Record<PresetName, { until?: string; for?: string }>;
  /** While policy.toml has [grades] and lanes: the bar each lane's grade is held to. */
  grades?: GradesBar;
  /** What a hand back does with the acts herd parked, from policy.toml [hand_back]; left out
   * until a profile is acknowledged. */
  hand_back?: { parked: HandBackParked };
  kind?: string;
  class?: string;
  level?: string | null;
  trace?: TraceLayer[];
}

// ------------------------------------------------------------------ settings repos (Hello and Item: see board-v2-work above)

export interface SettingsRepo { repo: string; items: number; open: number; shown: boolean }

/** The commands the frame, Settings and the command bar send besides the Floor's. */
export interface KindParams {
  "policy.pause": { reason?: string };
  "policy.resume": Record<string, never>;
  "grant.create": { origin: "away"; kinds: string[]; level: "auto" | "click"; expires_at: string; plan?: string; repo?: string };
  "grant.revoke": { grant: string } | { origin: "away" };
  /** Lifts holds of a forced Lit: the ones `holds` names, each only while it still reads as
   * named (the board sends the holds as the panel shows them), or all of them without
   * `holds`. The switch of the item's lane applies to it again once no hold is left. */
  "lit.clear": { item: string; holds?: Hold[] };
  /** Closes an item herd will never finish: done at once for the owner, refused while a
   * session is at work on it. `reason`, one line, becomes the why of its `item.state`. */
  "item.close": { item: string; reason?: string };
  /** Sets each named lane's light: its switches end, and dim or dark gets a new one until
   * `expires_at` (never past the lane's max_hours). Lit everywhere takes no end. With
   * `starts_at` herd sets them then; a preset with its own length needs no end. */
  "lane.switch": { lights: Record<string, Light>; starts_at?: string; expires_at?: string; preset?: PresetName };
  /** Skips the next opening of the lane's schedule. */
  "lane.skip": { lane: string };
}

// --- board-v2-parity ---
// What the owner does from a shell that the board does too: items and plans made and edited,
// forge facts read again, an item's contract, a merge checked first, herd's panes tidied, and
// the cleanup's rescues.

/** The record and act kinds these screens send besides the ones above (wire.md section 8). */
export interface KindParams {
  "item.create": { plan: string; key: string; title?: string; kind?: "pr" | "direct" | "research" | "task"; repo?: string; depends_on?: string[]; note_path?: string; harness?: string; perm?: string; model?: string };
  "item.set": { item: string; set: Record<string, string>; deps_add?: string[]; deps_remove?: string[] };
  "plan.register": { plan: string; create?: boolean; title?: string };
  "facts.refresh": { plan: string } | { item: string };
  "pr.merge": { item: string; sha?: string };
  "review.start": { item: string; sha: string };
  "lit.force": { item: string; reason: string };
  "item.verdict": { item: string; verdict: "merge" | "fix"; sha: string; note?: string };
}

/** contract.get: the role contract a session got, or (`role`) the one that role would get now. */
export interface ContractAnswer { role: string; text: string; hash: string; preview?: boolean }

/** One pane of layout.tidy's plan: where it comes from and which pane it goes next to. */
export interface TidyPane { pane: string; session: string; name: string | null; role: string; label: string; from: string; split: { pane: string; direction: string } | null }
export interface TidyGroup { plan: string | null; label: string; in_place: boolean; tabs: { label: string; panes: TidyPane[] }[] }
/** layout.tidy: the plan per workspace, the counts, and with `apply` what was done. */
export interface TidyAnswer {
  applied: boolean;
  workspaces: { workspace: string; label: string; groups: TidyGroup[]; left_alone: string[] }[];
  moves: number; moved: number; renames: number; renamed: number;
  closes: string[]; closed: string[]; errors: string[];
}

/** One rescue the cleanup kept before it removed a worktree (rescues.list). */
export interface Rescue {
  dir: string; made_at: string; expires_at: string | null; session: string; item: string | null;
  worktree: string; git_dir: string; ref: string; head: string; copied: number; left_out: number;
}
export interface RescuesAnswer { root: string; days: number | null; rescues: Rescue[] }

/** A notice the board can act on (board.get's notice rows): herd starts no reviewer past
 * `[reviews] rounds` (`review`, the head), or an issue lists no acceptance criteria (`intake`,
 * the issue's address). */
export interface NoticeAct { kind: "review" | "intake" | string; sha?: string; url?: string }
