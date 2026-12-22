//! The value sets of data.md and wire.md, moved here from `herd_store::model` so the CLI,
//! herdd and the store share one definition.
//!
//! Two kinds of value set (data.md R5):
//! - closed by design (item state, done rule, session state and status, command status): the
//!   store keeps a `CHECK` for them.
//! - open (actor, channel, role, level, permission mode, origin, source and every kind): plain
//!   `TEXT` in the store, validated on write against the enum here.
//!
//! Every enum has `as_str`, `parse` (returning [`ParseError`]), `ALL`, `Display`, `FromStr`
//! and serde as its string form.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// A value that failed validation: which set or form, and the text given.
///
/// The store maps it to its `Error::Invalid`; herdd answers it as `bad_request`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    /// What was being parsed, for example `"item state"` or `"cursor"`.
    pub what: &'static str,
    /// The text that was given.
    pub value: String,
}

impl ParseError {
    /// A new error for `what` with the given text.
    pub fn new(what: &'static str, value: impl Into<String>) -> ParseError {
        ParseError {
            what,
            value: value.into(),
        }
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid {}: {:?}", self.what, self.value)
    }
}

impl std::error::Error for ParseError {}

macro_rules! text_enum {
    ($(#[$m:meta])* $name:ident, $what:literal { $($(#[$vm:meta])* $var:ident => $s:literal),* $(,)? }) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum $name { $($(#[$vm])* #[doc = concat!("`", $s, "`")] $var),* }

        impl $name {
            /// Every value, in declaration order.
            pub const ALL: &'static [$name] = &[$($name::$var),*];

            /// The wire and storage form.
            pub fn as_str(self) -> &'static str {
                match self { $($name::$var => $s),* }
            }

            /// Parses the wire and storage form.
            pub fn parse(s: &str) -> Result<$name, ParseError> {
                match s {
                    $($s => Ok($name::$var),)*
                    _ => Err(ParseError::new($what, s)),
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromStr for $name {
            type Err = ParseError;
            fn from_str(s: &str) -> Result<$name, ParseError> {
                $name::parse(s)
            }
        }

        impl Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let s = std::borrow::Cow::<str>::deserialize(d)?;
                $name::parse(&s).map_err(serde::de::Error::custom)
            }
        }
    };
}

// ---------------------------------------------------------------- closed sets

text_enum!(
    /// Work item state (data.md section 4).
    ItemState, "item state" {
        Todo => "todo", Running => "running", Draft => "draft", Blocked => "blocked",
        Ready => "ready", Done => "done", Closed => "closed",
    }
);

text_enum!(
    /// How herd learns an item is done (data.md section 4).
    DoneRule, "done rule" {
        PrMerged => "pr_merged", CommitOnDefault => "commit_on_default",
        ReportAccepted => "report_accepted", Manual => "manual",
    }
);

impl DoneRule {
    /// The input names of `--kind`: `pr`, `direct`, `research`, `task`.
    pub fn from_input_kind(kind: &str) -> Result<DoneRule, ParseError> {
        match kind {
            "pr" => Ok(DoneRule::PrMerged),
            "direct" => Ok(DoneRule::CommitOnDefault),
            "research" => Ok(DoneRule::ReportAccepted),
            "task" => Ok(DoneRule::Manual),
            other => Err(ParseError::new("item kind", other)),
        }
    }
}

text_enum!(
    /// A review verdict (data.md section 3, `items.verdict`).
    Verdict, "verdict" { Merge => "merge", Fix => "fix" }
);
text_enum!(
    /// What a row of a verdict's evidence table says of its criterion (agents.md, "An
    /// independent review").
    EvidenceResult, "evidence result" { Pass => "pass", Fail => "fail" }
);
text_enum!(
    /// What the judge says about a worker that rests without progress (profile.md section 6,
    /// "The judge"). Only `continue` leads to `nudge.continue`.
    JudgeVerdict, "judge verdict" {
        Done => "done", Continue => "continue", NeedsUser => "needs_user", Blocked => "blocked",
    }
);
text_enum!(
    /// The supervisor's mode (profile.md section 6, "The supervisor"): `off`, `on_call` (it
    /// wakes on signals and only posts), or `on_shift` (it also files a few kinds, within the
    /// owner's levels). In declaration order, from the mode that lets it do least.
    SupervisorMode, "supervisor mode" { Off => "off", OnCall => "on_call", OnShift => "on_shift" }
);
text_enum!(
    /// What the supervisor decides on one wake (profile.md section 6, "The supervisor"):
    /// nothing, a line in the running digest, a card to the owner, or an act: on call a card
    /// with the herd command it would run, on shift the command herd files for it.
    SupervisorDecision, "supervisor decision" {
        Silent => "silent", Digest => "digest", Tell => "tell", Act => "act",
    }
);
text_enum!(
    /// Plan state (data.md section 3, `plans.state`).
    PlanState, "plan state" { Active => "active", Archived => "archived" }
);
text_enum!(
    /// Session state (data.md section 3, `sessions.state`).
    SessionState, "session state" {
        Starting => "starting", Live => "live", Exited => "exited", Lost => "lost",
    }
);
text_enum!(
    /// The status herdr reports for a session's pane (data.md section 3, `sessions.status`).
    SessionStatus, "session status" {
        Idle => "idle", Working => "working", Blocked => "blocked", Done => "done",
        Unknown => "unknown",
    }
);

impl SessionStatus {
    /// `idle` and `done` are one resting state: `done` only means the pane is outside the
    /// focused tab (data.md section 3).
    pub fn is_resting(self) -> bool {
        matches!(self, SessionStatus::Idle | SessionStatus::Done)
    }
}

text_enum!(
    /// Why a session is blocked (data.md section 3, `sessions.blocked_kind`).
    BlockedKind, "blocked kind" {
        Question => "question", Permission => "permission", Unknown => "unknown",
    }
);
text_enum!(
    /// Command status (data.md section 7).
    CommandStatus, "command status" {
        Observed => "observed", Refused => "refused", Suggested => "suggested",
        Approved => "approved", Running => "running", Done => "done", Failed => "failed",
        Unknown => "unknown", Expired => "expired", Dismissed => "dismissed",
    }
);

impl CommandStatus {
    /// True for a status a command never leaves.
    pub fn is_terminal(self) -> bool {
        !matches!(
            self,
            CommandStatus::Suggested | CommandStatus::Approved | CommandStatus::Running
        )
    }
}

impl ItemState {
    /// The transition table of data.md section 4. `blocked_from` is the state recorded when
    /// the item went `blocked`.
    pub fn may_go(self, to: ItemState, blocked_from: Option<ItemState>) -> bool {
        use ItemState::*;
        match (self, to) {
            (Todo, Running) => true,
            (Running, Draft) => true,
            (Running | Draft, Blocked) => true,
            (Blocked, t) if Some(t) == blocked_from && matches!(t, Running | Draft) => true,
            (Running | Draft, Ready) => true,
            (Ready, Draft) => true,
            (Closed | Done, Todo) => true,
            (from, Done) => !matches!(from, Done | Closed),
            (from, Closed) => !matches!(from, Done | Closed),
            _ => false,
        }
    }
}

// ------------------------------------------------------------------ open sets

text_enum!(
    /// Who is calling (wire.md section 5).
    ActorKind, "actor kind" {
        Owner => "owner", Session => "session", Local => "local", Rule => "rule",
        Herdd => "herdd",
        /// herd's supervisor (profile.md section 6, "The supervisor"): reads the board and
        /// posts cards; on shift it also files a few act and tighten kinds, through the
        /// owner's levels.
        Supervisor => "supervisor",
    }
);
text_enum!(
    /// How a request arrived (wire.md section 5).
    Channel, "channel" {
        Socket => "socket", Spool => "spool", Web => "web", Rule => "rule",
        Internal => "internal",
    }
);
text_enum!(
    /// Session role (data.md section 3, `sessions.role`).
    Role, "role" {
        Planner => "planner", Worker => "worker", Reviewer => "reviewer", Desk => "desk",
        Routine => "routine",
    }
);
text_enum!(
    /// Policy level (profile.md section 3). Ordered: `off < observe < suggest < click < auto`.
    Level, "level" {
        Off => "off", Observe => "observe", Suggest => "suggest", Click => "click",
        Auto => "auto",
    }
);
text_enum!(
    /// Who let an act command run (data.md section 3, `commands.approved_by`): the owner,
    /// with a click on the board or by asking for it there, or herd by itself, because the
    /// command's level was `auto`. Stored with the command when it becomes `approved`, so the
    /// decision right before herd acts tells the two apart without a guess.
    ApprovedBy, "approver" { Owner => "owner", Herd => "herd" }
);
text_enum!(
    /// Permission mode (harness.md section 6). Ordered: `ask < reviewed < unattended`.
    PermMode, "permission mode" {
        Ask => "ask", Reviewed => "reviewed", Unattended => "unattended",
    }
);
text_enum!(
    /// Plan source kind (data.md section 3, `plans.source_kind`).
    SourceKind, "plan source kind" { None => "none", MarkdownDir => "markdown_dir", Linear => "linear", Intake => "intake" }
);
text_enum!(
    /// Fact source (data.md section 6).
    FactSource, "fact source" { Forge => "forge", Git => "git", Artifacts => "artifacts" }
);
text_enum!(
    /// How herd knows an agent received its contract (data.md section 3). `first_prompt`: the
    /// line ``Run `herd contract` and follow it.`` that herd types into a session it adopted.
    ContractVia, "contract delivery" {
        Flag => "flag", Hook => "hook", Refetch => "refetch", FirstPrompt => "first_prompt",
    }
);
text_enum!(
    /// Grant origin: an away window, or the switch of a lane (profile.md section 3).
    GrantOrigin, "grant origin" { Away => "away", Lane => "lane" }
);
text_enum!(
    /// The light a lane is switched to (profile.md section 3, "Lanes"). A lane with no live
    /// switch is Lit, which is no value here: Lit is herd without the lane.
    Light, "light" { Dim => "dim", Dark => "dark" }
);
text_enum!(
    /// A lane's light as the owner sets it with `lane.switch` (wire.md section 8): `lit` ends
    /// the lane's switches, `dim` and `dark` switch it. In declaration order, from the light
    /// that lets herd do least to the one that lets it do most.
    LaneLight, "lane light" { Lit => "lit", Dim => "dim", Dark => "dark" }
);

impl LaneLight {
    /// The light of the switch this setting makes: `None` for `lit`, which makes none.
    pub fn switched(self) -> Option<Light> {
        match self {
            LaneLight::Lit => None,
            LaneLight::Dim => Some(Light::Dim),
            LaneLight::Dark => Some(Light::Dark),
        }
    }
}

impl From<Light> for LaneLight {
    fn from(l: Light) -> LaneLight {
        match l {
            Light::Dim => LaneLight::Dim,
            Light::Dark => LaneLight::Dark,
        }
    }
}

text_enum!(
    /// How far herd may act on one session (wire.md section 8, "Take over and hand back"), in
    /// declaration order from the most herd may do to the least. `free`: herd acts at each
    /// kind's level. `guarded`: herd asks the owner first, so every act on the session that is
    /// not the owner's own waits at `click` at most. `held`: the owner took the session over;
    /// herd types nothing into it and parks every act on it that is not the owner's own.
    GuardMode, "guard mode" { Free => "free", Guarded => "guarded", Held => "held" }
);

/// The preset herd has built in (profile.md section 3, "Presets"): it turns every lane Lit.
/// Every other preset is the owner's own, named in `[presets]`.
pub const PRESET_TODAY: &str = "today";

text_enum!(
    /// What made a hold of a forced Lit (profile.md section 3, "Lanes"). A closed list: herd
    /// writes a hold only for a source named here. `move`: herd's own, made when a change
    /// that is not the owner's on the board lands an item in a lane. `hard_stop`: herd's own,
    /// made when the item's pull request changes a file of `[hard_stops]` at a new head.
    /// `band`: herd's own, made when the item's pull request goes past its lane's band at a
    /// head (a label above it, or more files or lines than it takes), so the drop stays after
    /// the label comes back. `breaker`: herd's own, made when a breaker trips on the item
    /// (`session.looping`, `session.no_progress`, `session.usage_limited`, `pr.foreign_commit`,
    /// `pr.out_of_scope`, `pr.base_red`, `item.fix_rounds`). `budget`: herd's own, made when
    /// the item's sessions spent another whole `[budget] item`. `force`: a `lit.force`, one
    /// hold per caller. `takeover`: the owner's `session.take_over` of a session of the item,
    /// one hold per session, which the session's hand back lifts.
    HoldSource, "hold source" {
        Move => "move", HardStop => "hard_stop", Band => "band", Breaker => "breaker",
        Budget => "budget",
        Force => "force", Takeover => "takeover",
    }
);

impl HoldSource {
    /// Whether an item has one hold of this source per caller (a `lit.force`), not one in
    /// all (a hold herd makes itself).
    pub fn per_caller(self) -> bool {
        matches!(self, HoldSource::Force)
    }

    /// Whether a hold of this source stops every `pr.merge` of its item, the owner's too,
    /// until the owner lifts it (profile.md section 3, "`[merge]`"): a breaker's and a
    /// `lit.force`'s, each of which says hands off, a band's, since the pull request read past
    /// what its lane takes, and a hard stop's, since the pull request changed a file no light
    /// may reach, also when a later push took that change out again. A budget hold doesn't,
    /// since a merge spends nothing. Nor do a takeover (it holds herd's own merge at the
    /// click) or a move (it keeps lane switches away).
    pub fn stops_merge(self) -> bool {
        matches!(
            self,
            HoldSource::Breaker | HoldSource::Band | HoldSource::Force | HoldSource::HardStop
        )
    }

    /// [`HoldSource::stops_merge`] for a source as a hold stores it: one this build doesn't
    /// know stops it (fail closed).
    pub fn stored_stops_merge(source: &str) -> bool {
        HoldSource::parse(source).map_or(true, HoldSource::stops_merge)
    }
}

text_enum!(
    /// A worker's milestone (wire.md section 8, `item.milestone`).
    Milestone, "milestone" {
        Draft => "draft", Blocked => "blocked", Unblocked => "unblocked", Ready => "ready",
    }
);
text_enum!(
    /// Where `pane.move` puts the pane beside its target (wire.md section 8): herdr's split
    /// direction.
    MoveSplit, "split" { Right => "right", Down => "down" }
);
text_enum!(
    /// Which way `pane.resize` moves the nearest split (wire.md section 8): herdr's direction.
    ResizeDirection, "direction" { Left => "left", Right => "right", Up => "up", Down => "down" }
);
text_enum!(
    /// Command class (wire.md section 8).
    CommandClass, "command class" {
        Record => "record", Act => "act", Tighten => "tighten", Loosen => "loosen",
    }
);

text_enum!(
    /// Every command kind of wire.md section 8.
    CommandKind, "command kind" {
        PlanRegister => "plan.register", PlanImport => "plan.import",
        ItemCreate => "item.create", ItemSet => "item.set", ItemMilestone => "item.milestone",
        ItemReport => "item.report", ItemVerdict => "item.verdict", ItemDone => "item.done",
        ItemClose => "item.close", ItemReopen => "item.reopen", MessagePost => "message.post",
        SessionFinish => "session.finish", FactsRefresh => "facts.refresh",
        SessionStart => "session.start", DispatchNext => "dispatch.next",
        ReviewStart => "review.start", PrSessionStart => "pr_session.start",
        SessionRestart => "session.restart", SessionClose => "session.close",
        CloseDone => "close.done", NudgeCi => "nudge.ci", NudgeConflict => "nudge.conflict",
        NudgeComments => "nudge.comments", NudgeContinue => "nudge.continue",
        NudgeReport => "nudge.report", SessionWake => "session.wake",
        WorktreeRemove => "worktree.remove", RuleExec => "rule.exec", PaneFocus => "pane.focus",
        PaneMove => "pane.move", PaneSwap => "pane.swap", PaneResize => "pane.resize",
        PaneReply => "pane.reply", PaneAnswer => "pane.answer", Merge => "merge",
        PrMerge => "pr.merge",
        PolicyPause => "policy.pause", GrantRevoke => "grant.revoke",
        GrantCreate => "grant.create", PolicyResume => "policy.resume", Ack => "ack",
        LitForce => "lit.force", LitClear => "lit.clear", LaneSwitch => "lane.switch",
        LaneSkip => "lane.skip", SessionTakeOver => "session.take_over", SessionHandBack => "session.hand_back",
        SessionGuard => "session.guard", SessionAdopt => "session.adopt",
        SupervisorMode => "supervisor.mode",
    }
);

impl CommandKind {
    /// The class of the kind (wire.md section 8).
    pub fn class(self) -> CommandClass {
        use CommandKind::*;
        match self {
            PlanRegister | PlanImport | ItemCreate | ItemSet | ItemMilestone | ItemReport
            | ItemVerdict | ItemDone | ItemClose | ItemReopen | MessagePost | SessionFinish
            | FactsRefresh => CommandClass::Record,
            SessionStart | DispatchNext | ReviewStart | PrSessionStart | SessionRestart
            | SessionClose | CloseDone | NudgeCi | NudgeConflict | NudgeComments
            | NudgeContinue | NudgeReport | SessionWake | WorktreeRemove | RuleExec | PaneFocus
            | PaneMove | PaneSwap | PaneResize | PaneReply | PaneAnswer | Merge | PrMerge => {
                CommandClass::Act
            }
            PolicyPause | GrantRevoke | LitForce | LaneSkip | SessionTakeOver => {
                CommandClass::Tighten
            }
            GrantCreate
            | PolicyResume
            | Ack
            | LitClear
            | LaneSwitch
            | SessionHandBack
            | SessionGuard
            | SessionAdopt
            | CommandKind::SupervisorMode => CommandClass::Loosen,
        }
    }
}

macro_rules! incident_kinds {
    ($($var:ident => $s:literal),* $(,)?) => {
        /// The signals of data.md section 6 (`incidents.kind`).
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum IncidentKind { $(#[doc = concat!("`", $s, "`")] $var),* }

        impl IncidentKind {
            /// Every value, in declaration order.
            pub const ALL: &'static [IncidentKind] = &[$(IncidentKind::$var),*];

            /// The storage form.
            pub fn as_str(self) -> &'static str {
                match self { $(IncidentKind::$var => $s),* }
            }

            /// The kind of the event appended when the incident opens.
            pub fn signal_str(self) -> &'static str {
                match self { $(IncidentKind::$var => concat!("signal.", $s)),* }
            }

            /// Parses the storage form.
            pub fn parse(s: &str) -> Result<IncidentKind, ParseError> {
                match s {
                    $($s => Ok(IncidentKind::$var),)*
                    _ => Err(ParseError::new("incident kind", s)),
                }
            }
        }

        impl fmt::Display for IncidentKind {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromStr for IncidentKind {
            type Err = ParseError;
            fn from_str(s: &str) -> Result<IncidentKind, ParseError> {
                IncidentKind::parse(s)
            }
        }

        impl Serialize for IncidentKind {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for IncidentKind {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let s = std::borrow::Cow::<str>::deserialize(d)?;
                IncidentKind::parse(&s).map_err(serde::de::Error::custom)
            }
        }
    };
}

incident_kinds!(
    PrCiFailed => "pr.ci_failed", PrConflict => "pr.conflict", PrBehind => "pr.behind",
    PrThreads => "pr.threads", PrChangesRequested => "pr.changes_requested",
    PrMerged => "pr.merged", PrClosed => "pr.closed", ItemLanded => "item.landed",
    PlanBatchDone => "plan.batch_done", SessionBlocked => "session.blocked",
    SessionTurnDone => "session.turn_done", SessionTurnFailed => "session.turn_failed",
    SessionIdleStuck => "session.idle_stuck",
    SessionOverTime => "session.over_time", SessionGone => "session.gone",
    ReportMissing => "report.missing", SessionLooping => "session.looping",
    SessionNoProgress => "session.no_progress", SessionUsageLimited => "session.usage_limited",
    PrForeignCommit => "pr.foreign_commit", PrOutOfScope => "pr.out_of_scope",
    PrBaseRed => "pr.base_red", ItemFixRounds => "item.fix_rounds",
);

macro_rules! event_kinds {
    ($($var:ident => $s:literal),* $(,)?) => {
        /// The event kinds of the first build (wire.md section 6). The set is open on the
        /// wire (clients ignore kinds they do not know); the store accepts only what is listed
        /// here, so a new kind is one line in this file.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum EventKind {
            $(#[doc = concat!("`", $s, "`")] $var,)*
            /// `signal.<name>`: an incident opened.
            Signal(IncidentKind),
        }

        impl EventKind {
            /// Every kind without a payload, then one `Signal` per incident kind.
            pub fn all() -> Vec<EventKind> {
                let mut v = vec![$(EventKind::$var),*];
                v.extend(IncidentKind::ALL.iter().map(|k| EventKind::Signal(*k)));
                v
            }

            /// The wire and storage form.
            pub fn as_str(self) -> &'static str {
                match self {
                    $(EventKind::$var => $s,)*
                    EventKind::Signal(k) => k.signal_str(),
                }
            }

            /// Parses the wire and storage form.
            pub fn parse(s: &str) -> Result<EventKind, ParseError> {
                match s {
                    $($s => Ok(EventKind::$var),)*
                    other => match other.strip_prefix("signal.") {
                        Some(name) => IncidentKind::parse(name)
                            .map(EventKind::Signal)
                            .map_err(|_| ParseError::new("event kind", other)),
                        None => Err(ParseError::new("event kind", other)),
                    },
                }
            }
        }

        impl fmt::Display for EventKind {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromStr for EventKind {
            type Err = ParseError;
            fn from_str(s: &str) -> Result<EventKind, ParseError> {
                EventKind::parse(s)
            }
        }

        impl Serialize for EventKind {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for EventKind {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let s = std::borrow::Cow::<str>::deserialize(d)?;
                EventKind::parse(&s).map_err(serde::de::Error::custom)
            }
        }
    };
}

event_kinds!(
    HerddStarted => "herdd.started", ConfigLoaded => "config.loaded",
    PlanRegistered => "plan.registered", PlanImported => "plan.imported",
    ItemCreated => "item.created", ItemChanged => "item.changed",
    ItemMilestone => "item.milestone", ItemState => "item.state", ItemReport => "item.report",
    ItemVerdict => "item.verdict", MessagePosted => "message.posted",
    SessionStarted => "session.started", SessionBound => "session.bound",
    SessionIdChanged => "session.id_changed", SessionNested => "session.nested",
    SessionChanged => "session.changed",
    SessionFinished => "session.finished", SessionEnded => "session.ended",
    SessionStatus => "session.status", SignalClosed => "signal.closed",
    CmdDecided => "cmd.decided", CmdApproved => "cmd.approved", CmdStarted => "cmd.started",
    CmdFinished => "cmd.finished", PolicyLoosened => "policy.loosened",
    PolicyTightened => "policy.tightened", GrantCreated => "grant.created",
    GrantEnded => "grant.ended", RuleFired => "rule.fired", RuleSkipped => "rule.skipped",
    NoticeRaised => "notice.raised", FileWritten => "file.written",
    SpoolRejected => "spool.rejected", HerdrConnected => "herdr.connected",
    HerdrLost => "herdr.lost", ForgeOk => "forge.ok", ForgeFailed => "forge.failed",
    // What the judge said about a worker that rests without progress (profile.md section 6).
    SessionJudged => "session.judged",
    // The owner took a session over, and handed it back (wire.md section 8).
    SessionTakenOver => "session.taken_over", SessionHandedBack => "session.handed_back",
    // herd adopted an agent it did not start: the row has a role now (wire.md section 8).
    SessionAdopted => "session.adopted",
    // One wake of the supervisor and what it decided (profile.md section 6).
    SupervisorDecided => "supervisor.decided",
    // A decision card herd pushed to the owner's phone, and the answer that came back from
    // it. herd no longer has `[phone]` and writes neither; the kinds stay so a log that has
    // them still reads (wire.md section 6).
    PhonePushed => "phone.pushed", PhoneActed => "phone.acted",
    // What herd put on a Linear agent session, and a stop read from one (data.md section 10b).
    LinearPosted => "linear.posted", LinearStopAsked => "linear.stop_asked",
    // A status line herd posted on an issue the intake took (data.md section 10c).
    IntakePosted => "intake.posted",
    // A lane's switch opened at its time, by its schedule or a later start, and an opening
    // that did not happen (profile.md section 3, "Schedules").
    LaneOpened => "lane.opened", LaneSkipped => "lane.skipped",
    // Not in wire.md's table: the event of a fact refresh whose snapshot changed
    // (data.md R1).
    FactChanged => "fact.changed",
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transition_table_is_the_one_of_data_md() {
        use ItemState::*;
        let allowed: &[(ItemState, ItemState)] = &[
            (Todo, Running),
            (Running, Draft),
            (Running, Blocked),
            (Draft, Blocked),
            (Running, Ready),
            (Draft, Ready),
            (Ready, Draft),
            (Closed, Todo),
            (Done, Todo),
            (Todo, Done),
            (Running, Done),
            (Draft, Done),
            (Blocked, Done),
            (Ready, Done),
            (Todo, Closed),
            (Running, Closed),
            (Draft, Closed),
            (Blocked, Closed),
            (Ready, Closed),
        ];
        for from in ItemState::ALL {
            for to in ItemState::ALL {
                let expect = allowed.contains(&(*from, *to));
                assert_eq!(from.may_go(*to, None), expect, "{from} -> {to}");
            }
        }
        assert!(Blocked.may_go(Running, Some(Running)));
        assert!(!Blocked.may_go(Draft, Some(Running)));
    }

    #[test]
    fn a_breaker_or_a_lit_force_stops_every_merge_and_an_unknown_hold_does_too() {
        for (source, stops) in [
            ("breaker", true),
            ("band", true),
            ("force", true),
            ("budget", false),
            ("takeover", false),
            ("hard_stop", true),
            ("move", false),
            ("a-source-from-a-newer-herd", true),
        ] {
            assert_eq!(HoldSource::stored_stops_merge(source), stops, "{source}");
        }
    }
}
