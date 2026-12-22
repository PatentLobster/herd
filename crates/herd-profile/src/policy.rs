//! Levels and the one pure `decide()` (profile.md section 3, wire.md section 8).
//!
//! `decide()` is used by enforcement (through `herd_exec::decide_for`, the one builder of
//! its input), by `herd policy show` and by tests. It does no I/O and reads no clock: every
//! fact it needs is in [`DecideInput`].

use herd_protocol::{
    ActorKind, ApprovedBy, Channel, CommandClass, CommandKind, GuardMode, Level, Light, Role,
};
use serde_json::{json, Value};

use crate::files::{DispatchCfg, LaneCfg, LaneItem, PolicyToml, Usd};

/// The level list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LevelSet {
    /// `off`, `observe`, `suggest`, `click`, `auto` (the one in use).
    Five,
    /// The plan's three: `off`, `suggest`, `auto`.
    Three,
}

/// The level list in use.
pub const LEVEL_SET: LevelSet = LevelSet::Five;

/// The kinds whose compiled default is `click` with five levels.
pub const CLICK_DEFAULT_KINDS: &[CommandKind] = &[
    CommandKind::SessionStart,
    CommandKind::SessionClose,
    CommandKind::PrSessionStart,
    CommandKind::SessionWake,
    CommandKind::PrMerge,
];

/// Whether `level` exists in `set`.
pub fn level_in(set: LevelSet, level: Level) -> bool {
    match set {
        LevelSet::Five => true,
        LevelSet::Three => matches!(level, Level::Off | Level::Suggest | Level::Auto),
    }
}

/// Whether `level` exists in this build's level set ([`LEVEL_SET`]).
pub fn level_allowed(level: Level) -> bool {
    level_in(LEVEL_SET, level)
}

/// Kinds with a level: every act kind except `rule.exec` (its rule's acknowledgement is the
/// consent) and the owner's own `pane.focus`, `pane.move`, `pane.swap`, `pane.resize`,
/// `pane.reply`, `pane.answer`.
fn leveled(kind: CommandKind) -> bool {
    kind.class() == CommandClass::Act
        && !matches!(
            kind,
            CommandKind::RuleExec
                | CommandKind::PaneFocus
                | CommandKind::PaneMove
                | CommandKind::PaneSwap
                | CommandKind::PaneResize
                | CommandKind::PaneReply
                | CommandKind::PaneAnswer
        )
}

/// [`compiled_default`] for a given level set.
pub fn compiled_default_in(set: LevelSet, kind: CommandKind) -> Option<Level> {
    if !leveled(kind) {
        return None;
    }
    Some(match (set, kind) {
        (_, CommandKind::Merge) => Level::Off,
        (LevelSet::Five, k) if CLICK_DEFAULT_KINDS.contains(&k) => Level::Click,
        _ => Level::Suggest,
    })
}

/// The compiled default level of a kind; `None` for kinds without a level.
///
/// With [`LevelSet::Five`] the [`CLICK_DEFAULT_KINDS`] start at `click`, also before
/// the first acknowledgement (`pr.merge` among them); every other act kind at `suggest`;
/// `merge` at `off`.
pub fn compiled_default(kind: CommandKind) -> Option<Level> {
    compiled_default_in(LEVEL_SET, kind)
}

/// [`compiled_max`] for a given level set.
pub fn compiled_max_in(set: LevelSet, kind: CommandKind) -> Option<Level> {
    if !leveled(kind) {
        return None;
    }
    Some(match (set, kind) {
        // I8: the irreversible kind never above `click` (with three levels: `suggest`).
        (LevelSet::Five, CommandKind::Merge) => Level::Click,
        (LevelSet::Three, CommandKind::Merge) => Level::Suggest,
        _ => Level::Auto,
    })
}

/// The compiled maximum level of a kind (wire.md section 8); `None` for kinds without one.
pub fn compiled_max(kind: CommandKind) -> Option<Level> {
    compiled_max_in(LEVEL_SET, kind)
}

/// Who asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caller {
    /// The derived actor kind (I3).
    pub actor: ActorKind,
    /// The derived channel.
    pub channel: Channel,
    /// The calling session's role, for actor `session`.
    pub role: Option<Role>,
}

impl Caller {
    /// The owner on the web channel: the request is itself the click.
    pub fn owner_web(&self) -> bool {
        self.actor == ActorKind::Owner && self.channel == Channel::Web
    }
}

/// What the command acts on, as far as `decide()` needs it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Subject<'a> {
    /// The plan, for grants.
    pub plan: Option<&'a str>,
    /// `owner/name`, for grants, `[deny]` and the public-repository cap.
    pub repo: Option<&'a str>,
    /// Whether `repo` is public; `None` = not known (treated as public: fail closed).
    pub repo_public: Option<bool>,
    /// The act types into a pane whose harness version has no composer pattern.
    pub typing_without_composer: bool,
    /// The act points an agent at review comments (`pr_session.start` with task
    /// `comments`): the public-repository cap of step 4 applies as for `nudge.comments`.
    pub comments: bool,
    /// The command's item as the lanes see it; `None`: it names no item, so no lane applies
    /// and it is Lit.
    pub item: Option<LaneItem<'a>>,
    /// The live switches (lane grants). A switch reaches a command through its item's lane,
    /// never by plan or repository, so it is no [`GrantView`].
    pub switches: &'a [SwitchView],
    /// `dispatch.next` for an item no merge herd watched led to: the last of its dependencies
    /// did not become `done` because herd saw its pull request merge, or the item changed
    /// after that, or it depends on nothing. Also for an item herd already has an answer
    /// about: the owner dismissed an earlier `dispatch.next` of it, one ran, or one was
    /// refused for good. Capped at `click` in step 4.
    pub bare: bool,
    /// The guard on the session the act names, as `session.take_over` or `session.guard`
    /// set it; `None` when it is free or the act names no session.
    pub guard: Option<GuardMode>,
    /// The session is held by herd itself, because herdr restored it outside herd's flags
    /// (profile.md section 5, "Sandbox"): a `session.restart` that types nothing passes the
    /// hold, since it starts the session again with them. Nothing else does.
    pub restart_hold: bool,
    /// The act types into a pane.
    pub typing: bool,
    /// For a start of new work (`session.start` or `dispatch.next` of a `todo` item) while
    /// the policy has `[backpressure]`: how many pull requests and items wait for the owner.
    /// [`WAITING_UNREAD`] when herd could not read them. `None` for any other command.
    pub waiting: Option<u32>,
    /// `pr.merge`: why a hard stop may be in play on the pull request at the head it would
    /// merge (a file it changes matches `[hard_stops].paths`, or herd can't rule that out);
    /// `None` when none is. Capped at `click` in step 4.
    pub hard_stop: Option<&'a str>,
    /// `pr.merge`: the owner holds a session of the item (a hold of source `takeover`), and
    /// why; `None` when nobody does. Capped at `click` in step 4, so herd never merges under
    /// the owner's hands by itself.
    pub taken_over: Option<&'a str>,
    /// For a start of new work (`session.start` or `dispatch.next` of a `todo` item) whose
    /// lane has a `[budget]`: what the lane's sessions spent today, as herd's ledger last
    /// counted it. `None` for any other command.
    pub spent: Option<Spent<'a>>,
    /// For a start of new work (`session.start` or `dispatch.next` of a `todo` item, in a lane
    /// or not) while `[budget]` has a `total`: what herd counted today across everything, as
    /// its ledger last counted it. `None` for any other command.
    pub spent_total: Option<Spent<'a>>,
    /// For a `pr.merge` herd filed about an item of a lane while `[grades]` sets an `audit`:
    /// how many of the lane's items are done, 0 when herd could not count them (fail closed).
    /// `None` for any other command.
    pub done_in_lane: Option<u32>,
}

/// [`Subject::spent`] and [`Subject::spent_total`]: what a lane's sessions, or everything herd
/// counts, spent today.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spent<'a> {
    /// Millionths of a US dollar.
    Usd(u64),
    /// herd could not read it, and why: it counts as over the budget (fail closed).
    Unread(&'a str),
}

/// [`Subject::waiting`] when herd could not read what waits for the owner: it counts as at
/// every threshold, so a start that backpressure would hold waits (fail closed).
pub const WAITING_UNREAD: u32 = u32::MAX;

/// A live grant, as `decide()` sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrantView {
    /// The kinds it raises; an empty list raises none.
    pub kinds: Vec<CommandKind>,
    /// The level it raises them to.
    pub level: Level,
    /// Only for this plan, when set.
    pub plan: Option<String>,
    /// Only for this repository, when set.
    pub repo: Option<String>,
}

impl GrantView {
    fn matches(&self, kind: CommandKind, s: &Subject<'_>) -> bool {
        self.kinds.contains(&kind)
            && self.plan.as_deref().is_none_or(|p| s.plan == Some(p))
            && self.repo.as_deref().is_none_or(|r| s.repo == Some(r))
    }

    fn to_json(&self) -> Value {
        json!({
            "kinds": self.kinds.iter().map(|k| k.as_str()).collect::<Vec<_>>(),
            "level": self.level.as_str(),
            "plan": self.plan,
            "repo": self.repo,
        })
    }
}

/// A live lane grant (a switch), as `decide()` sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwitchView {
    /// The grant's id, for the trace.
    pub id: String,
    /// The lane it switches.
    pub lane: String,
    /// The light it switches the lane to.
    pub light: Light,
    /// The kinds it raises; each only as far as the lane's table for `light` holds it.
    pub kinds: Vec<CommandKind>,
    /// The most it raises a kind to.
    pub level: Level,
}

impl SwitchView {
    /// The level this switch gives `kind` in `lane`: the level of the lane's acknowledged
    /// table for the switch's light, at most the switch's own. `None`: it does not name the
    /// kind, or the table no longer holds it.
    pub fn raises(&self, lane: &LaneCfg, kind: CommandKind) -> Option<Level> {
        if self.lane != lane.name || !self.kinds.contains(&kind) {
            return None;
        }
        lane.table(self.light)
            .get(&kind)
            .map(|l| (*l).min(self.level))
    }
}

/// Where an item stands with the lanes, whatever the kind: its lane, that lane's light now
/// and why. What the board shows per item, and what step 3 starts from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Standing<'a> {
    /// The item's lane: the first in file order that matches it. `None`: in no lane.
    pub lane: Option<&'a LaneCfg>,
    /// The switch that sets the light: the darkest live one of the lane. `None`: Lit.
    pub switch: Option<&'a SwitchView>,
    /// Whether the item is forced Lit; then `switch` is `None`.
    pub forced: bool,
    /// The holds that force it Lit. Empty for an item that is forced Lit only because its
    /// holds could not be read.
    pub holds: &'a [herd_protocol::types::Hold],
    /// Why the item is outside its lane's band and stays Lit ([`LaneCfg::outside_band`]);
    /// then `switch` is `None`.
    pub outside: Option<String>,
}

impl Standing<'_> {
    /// `lit`, `dim` or `dark`.
    pub fn light(&self) -> &'static str {
        self.switch.map(|w| w.light.as_str()).unwrap_or("lit")
    }
}

/// The [`Standing`] of an item under the acknowledged policy and the live switches.
pub fn standing<'a>(
    policy: &'a PolicyToml,
    item: &LaneItem<'a>,
    switches: &'a [SwitchView],
) -> Standing<'a> {
    let lane = policy.lane_of(item);
    let forced = item.forced_lit();
    let outside = match (lane, forced) {
        (Some(l), false) => l.outside_band(item, &policy.band_labels),
        _ => None,
    };
    let switch = match (lane, forced, &outside) {
        (Some(l), false, None) => switches
            .iter()
            .filter(|w| w.lane == l.name)
            .max_by_key(|w| w.light),
        _ => None,
    };
    Standing {
        lane,
        switch,
        forced,
        holds: item.holds,
        outside,
    }
}

/// What the lane layer says of an item whose holds could not be read: it counts as forced
/// Lit, so no switch reaches it.
pub const HOLDS_UNREAD: &str = "herd could not read the item's holds, so it stays Lit";

/// Step 3 for lanes: the switch of the item's lane raises `level`, under the rules of every
/// grant (only from `suggest` or higher). Returns the trace layer, which names the lane, the
/// light and the grant, or lists the holds of an item that is forced Lit. Its `level` is the
/// level after the layer; when the switch did not raise it, `gives` holds what the switch
/// gives the kind.
fn lane_step(
    policy: &PolicyToml,
    subject: &Subject<'_>,
    kind: CommandKind,
    after_file: Level,
    level: &mut Level,
) -> Value {
    let Some(item) = subject.item else {
        return json!({"layer": "lane", "lane": null, "light": "lit",
                      "why": "the command names no item"});
    };
    let st = standing(policy, &item, subject.switches);
    let Some(lane) = st.lane else {
        // In no lane the item is Lit anyway. One forced Lit lists its holds all the same, so
        // the trace says what holds it (a breaker that tripped as it left its lane).
        let mut v = json!({"layer": "lane", "lane": null, "light": "lit",
                           "why": "the item is in no lane"});
        if !st.holds.is_empty() {
            v["holds"] = json!(st.holds);
        }
        return v;
    };
    if st.forced {
        // Forced Lit: the layer lists every hold. One that could not be read has none to
        // list and says so instead.
        return match st.holds.is_empty() {
            false => json!({"layer": "lane", "lane": lane.name, "light": "lit",
                            "holds": st.holds}),
            true => json!({"layer": "lane", "lane": lane.name, "light": "lit",
                           "why": HOLDS_UNREAD}),
        };
    }
    if let Some(why) = &st.outside {
        return json!({"layer": "lane", "lane": lane.name, "light": "lit", "band": why});
    }
    let Some(shown) = st.switch else {
        return json!({"layer": "lane", "lane": lane.name, "light": "lit"});
    };
    // Of the lane's live switches, the one that gives this kind the most.
    let best = subject
        .switches
        .iter()
        .filter_map(|w| w.raises(lane, kind).map(|l| (l, w)))
        .max_by_key(|(l, w)| (*l, w.light));
    match best {
        None => json!({"layer": "lane", "lane": lane.name, "light": shown.light.as_str(),
                       "grant": shown.id, "none": true}),
        Some((_, w)) if after_file < Level::Suggest => {
            json!({"layer": "lane", "lane": lane.name, "light": w.light.as_str(),
                   "grant": w.id, "ignored": format!("the file sets {after_file}")})
        }
        Some((l, w)) if l > *level => {
            *level = l;
            json!({"layer": "lane", "lane": lane.name, "light": w.light.as_str(),
                   "grant": w.id, "level": l.as_str()})
        }
        // Another grant gave as much or more: the level stands, and `gives` says what this
        // switch would have given, so the trace does not credit it with the level.
        Some((l, w)) => {
            json!({"layer": "lane", "lane": lane.name, "light": w.light.as_str(),
                   "grant": w.id, "gives": l.as_str(), "level": level.as_str()})
        }
    }
}

/// Everything `decide()` reads.
#[derive(Clone, Copy, Debug)]
pub struct DecideInput<'a> {
    /// The command kind.
    pub kind: CommandKind,
    /// Who asks.
    pub caller: Caller,
    /// What it acts on.
    pub subject: Subject<'a>,
    /// The acknowledged `policy.toml`; `None` when no profile was acknowledged (P5, I13):
    /// then no grant applies either.
    pub policy: Option<&'a PolicyToml>,
    /// `[review].public_auto` of the acknowledged profile.
    pub public_auto: bool,
    /// Live grants.
    pub grants: &'a [GrantView],
    /// herd is paused (I5).
    pub paused: bool,
    /// Commands of this kind already counted for the subject session (`[caps]`); `None` =
    /// not counted.
    pub cap_used: Option<u32>,
}

/// What becomes of the command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecidedAs {
    /// Not made or refused: `level_off`, `no_composer`, `deny_list`, `cap`.
    Refused(&'static str),
    /// Stored `observed`: "herd would have suggested this".
    Observed,
    /// Stored `suggested` (level `suggest` or `click`, or paused).
    Suggested,
    /// Runs.
    Approved,
}

/// The answer of `decide()`.
#[derive(Clone, Debug, PartialEq)]
pub struct Decision {
    /// What becomes of the command.
    pub as_: DecidedAs,
    /// The effective level; `None` for kinds without a level.
    pub level: Option<Level>,
    /// One entry per layer, as wire.md's `policy.show` example.
    pub trace: Value,
    /// The refusal reason, or `paused`.
    pub reason: Option<String>,
}

/// What the act check answers (`ExecutorPort::check`): the facts it established and the
/// decision.
#[derive(Clone, Debug, PartialEq)]
pub struct ActCheck {
    /// The facts, resolved before the decision.
    pub facts: herd_protocol::act::ActFacts,
    /// The decision.
    pub decision: Decision,
}

/// The public-repository cap of step 4 applies to this kind.
fn public_capped(kind: CommandKind) -> bool {
    kind == CommandKind::NudgeComments
}

/// A planner's `herd spawn` runs at `auto`. Any other
/// caller of `session.start` stops at `click`: a `local` caller (any process without a
/// managed pane, so also a worker that left its pane context, and a command rule's own
/// `herd` call), herdd itself and the owner on the socket. The owner's own web request is
/// the click and is not capped. A `local` caller is not capped either when the acknowledged
/// policy sets `[local] start = "auto"` ([`local_start_uncapped`]).
fn start_capped(kind: CommandKind, caller: &Caller, policy: Option<&PolicyToml>) -> bool {
    if kind != CommandKind::SessionStart || caller.owner_web() {
        return false;
    }
    let planner = caller.actor == ActorKind::Session && caller.role == Some(Role::Planner);
    !planner && !local_start_uncapped(kind, caller, policy)
}

/// The acknowledged policy lifts the `click` cap on a `local` caller's `session.start`
/// (`[local] start = "auto"`). Only actor `local`: a session of any role, a rule and herdd
/// keep the cap. Without an acknowledged profile nothing is lifted.
fn local_start_uncapped(kind: CommandKind, caller: &Caller, policy: Option<&PolicyToml>) -> bool {
    kind == CommandKind::SessionStart
        && caller.actor == ActorKind::Local
        && policy.is_some_and(|p| p.local.start == Level::Auto)
}

/// Why backpressure holds a start in `lane`, whose light is `light`: the trace's `why`, and
/// the reason on a card whose level fell for it.
fn backpressure_why(waiting: u32, at: u32, lane: &str, light: Light) -> String {
    match waiting {
        WAITING_UNREAD => format!(
            "backpressure: herd could not read what waits for you, so a start in lane {lane} \
             ({light}) waits for you"
        ),
        n => format!(
            "backpressure: {n} wait for you, at least the {at} [backpressure] sets, so a start \
             in lane {lane} ({light}) waits for you until fewer do"
        ),
    }
}

/// Why the audit of `[grades]` holds herd's own merge in `lane` at `click`.
fn audit_why(lane: &str, done: u32, audit: u32) -> String {
    format!(
        "audit: {done} of lane {lane}'s items are done, fewer than the {audit} [grades] audit \
         asks, so herd's merges there wait for your click"
    )
}

/// The trace layer of a held session (step 4).
fn held_layer() -> Value {
    json!({"layer": "guard", "mode": "held", "refused": "held",
           "why": "the owner took this session over: herd types nothing into it and acts on \
                   it for nobody else until the owner hands it back"})
}

/// The pure decision of profile.md section 3, steps 1 to 7. For a command about an item of
/// a lane in shadow that is not dark, the trace ends with a `shadow` layer: what the dark
/// light would have given it, when that differs. It changes nothing else.
pub fn decide(input: &DecideInput<'_>) -> Decision {
    let mut d = decide_lit(input);
    if let Some(layer) = shadow_layer(input, &d) {
        if let Value::Array(layers) = &mut d.trace {
            layers.push(layer);
        }
    }
    d
}

/// The `shadow` layer of a decision `d` (profile.md section 3, "Lanes"): the decision as if
/// the item's lane were switched dark, by a switch of every kind of its dark table, in place
/// of the lane's own switches. Only for a lane with `shadow` that is not dark now, and not
/// for the owner's own request on the board; `None` when dark would decide the same.
fn shadow_layer(input: &DecideInput<'_>, d: &Decision) -> Option<Value> {
    if input.caller.owner_web() || d.level.is_none() {
        return None;
    }
    let (p, item) = (input.policy?, input.subject.item?);
    let lane = p.lane_of(&item).filter(|l| l.shadow)?;
    let mine = |w: &&SwitchView| w.lane == lane.name;
    if input
        .subject
        .switches
        .iter()
        .filter(mine)
        .any(|w| w.light == Light::Dark)
    {
        return None;
    }
    let mut switches: Vec<SwitchView> = input
        .subject
        .switches
        .iter()
        .filter(|w| !mine(w))
        .cloned()
        .collect();
    switches.push(SwitchView {
        id: "shadow".into(),
        lane: lane.name.clone(),
        light: Light::Dark,
        kinds: lane.dark.keys().copied().collect(),
        level: Level::Auto,
    });
    let dark = decide_lit(&DecideInput {
        subject: Subject {
            switches: &switches,
            ..input.subject
        },
        ..*input
    });
    if dark.level == d.level && dark.as_ == d.as_ {
        return None;
    }
    Some(
        json!({"layer": "shadow", "lane": lane.name, "light": "dark",
                "level": dark.level.map(Level::as_str),
                "run": dark.as_ == DecidedAs::Approved}),
    )
}

/// [`decide`] without the shadow layer.
fn decide_lit(input: &DecideInput<'_>) -> Decision {
    let kind = input.kind;
    let mut trace: Vec<Value> = Vec::new();
    let owner_web = input.caller.owner_web();
    let is_act = kind.class() == CommandClass::Act;

    // A session the owner took over is held: herd types nothing into it, whoever asks, and
    // acts on it for nobody but the owner on the web. A session herd holds itself, because
    // herdr restored it outside herd's flags, lets one act through: the restart that starts
    // it again with them, which closes its pane without typing.
    let restart = input.subject.guard == Some(GuardMode::Held)
        && input.subject.restart_hold
        && kind == CommandKind::SessionRestart
        && !input.subject.typing;
    let held = is_act
        && input.subject.guard == Some(GuardMode::Held)
        && !restart
        && (input.subject.typing || (!owner_web && leveled(kind)));

    // Step 1: the compiled default.
    let Some(compiled) = compiled_default(kind) else {
        trace.push(json!({"layer": "compiled", "none": true}));
        if held {
            trace.push(held_layer());
            trace.push(json!({"layer": "pause", "paused": input.paused}));
            return Decision {
                as_: DecidedAs::Refused("held"),
                level: None,
                trace: Value::Array(trace),
                reason: Some("held".into()),
            };
        }
        // A kind without a level: runs, except that pause stops every act (I5).
        let paused = is_act && input.paused;
        trace.push(json!({"layer": "pause", "paused": input.paused}));
        return Decision {
            as_: if paused {
                DecidedAs::Suggested
            } else {
                DecidedAs::Approved
            },
            level: None,
            trace: Value::Array(trace),
            reason: paused.then(|| "paused".to_string()),
        };
    };
    trace.push(json!({"layer": "compiled", "level": compiled.as_str()}));
    let mut level = compiled;

    // Step 2: the acknowledged policy.toml.
    match input.policy {
        None => trace.push(json!({"layer": "profile", "none": true, "acknowledged": false})),
        Some(p) => match p.levels.get(&kind) {
            Some(l) => {
                level = *l;
                trace.push(json!({"layer": "profile", "level": l.as_str(),
                                  "file": "policy.toml", "acknowledged": true}));
            }
            None => trace.push(json!({"layer": "profile", "none": true,
                                      "file": "policy.toml", "acknowledged": true})),
        },
    }
    let after_file = level;

    // Step 3: live grants raise, only with an acknowledged profile and only from `suggest`
    // or higher: `off` and `observe` in the file always win over a grant.
    let matching: Vec<&GrantView> = input
        .grants
        .iter()
        .filter(|g| g.matches(kind, &input.subject))
        .collect();
    if matching.is_empty() {
        trace.push(json!({"layer": "grants", "none": true}));
    } else if input.policy.is_none() {
        trace.push(json!({"layer": "grants", "ignored": "no acknowledged profile"}));
    } else if after_file < Level::Suggest {
        trace.push(json!({"layer": "grants", "ignored": format!("the file sets {after_file}")}));
    } else {
        let best = matching.iter().max_by_key(|g| g.level).copied();
        if let Some(g) = best {
            if g.level > level {
                level = g.level;
            }
            trace.push(json!({"layer": "grants", "level": level.as_str(), "grant": g.to_json()}));
        }
    }
    // Step 3 for lanes: a lane grant matches when the command's item is in that lane and is
    // not forced Lit. Without a `[[lane]]` there is no such layer: herd knows no lane.
    if let Some(p) = input.policy.filter(|p| !p.lane.is_empty()) {
        trace.push(lane_step(p, &input.subject, kind, after_file, &mut level));
    }

    // Step 4: compiled maximum, compiled caps, composer.
    let mut refused: Option<&'static str> = None;
    if let Some(max) = compiled_max(kind) {
        if level > max {
            level = max;
            trace.push(json!({"layer": "max", "level": max.as_str()}));
        }
    }
    if (public_capped(kind) || input.subject.comments)
        && !input.public_auto
        && input.subject.repo.is_some()
        && input.subject.repo_public != Some(false)
        && level > Level::Click
    {
        level = Level::Click;
        trace.push(json!({"layer": "cap", "level": "click",
                          "why": "public repository: comment nudges stay at click"}));
    }
    if start_capped(kind, &input.caller, input.policy) && level > Level::Click {
        level = Level::Click;
        trace.push(json!({"layer": "cap", "level": "click",
                          "why": "session.start runs at auto only for a planner session"}));
    } else if local_start_uncapped(kind, &input.caller, input.policy) && level > Level::Click {
        trace.push(json!({"layer": "local", "level": level.as_str(),
                          "why": "[local] start = \"auto\": a local caller's session.start is not capped"}));
    }
    // `dispatch.next` has two ceilings of its own, and each that applies gets its line, so
    // lifting one never hides the other. Neither holds the owner's own request on the board.
    if kind == CommandKind::DispatchNext && !owner_web && level > Level::Click {
        // herd starts an item by itself only when the acknowledged `[dispatch]` table sets
        // `max_workers` to 1 or more. With no table, an empty one, or only
        // `max_workers_per_plan`, there is no bound on how many workers it would start, so
        // every `dispatch.next` waits for the owner's click.
        let table = input.policy.and_then(|p| p.dispatch);
        if !table.is_some_and(DispatchCfg::starts) {
            level = Level::Click;
            let why = match table {
                None => {
                    "policy.toml has no [dispatch] table: herd starts an item by itself only \
                     when [dispatch] sets max_workers to 1 or more"
                }
                Some(_) => {
                    "[dispatch] sets no max_workers: herd files a card for each item that \
                     becomes ready, and starts one by itself only when max_workers is 1 or more"
                }
            };
            trace.push(json!({"layer": "cap", "level": "click", "why": why}));
        }
        // herd starts by itself only what a merge it watched led to. An item that waits for
        // nothing, or that was made ready by a change to the item or its dependencies or by
        // a dependency that became done some other way (each of which any caller that may
        // write an item or a plan note can make), waits for the owner's click. So does an
        // item herd already has an answer about, however it became ready again.
        if input.subject.bare {
            level = Level::Click;
            trace.push(json!({"layer": "cap", "level": "click",
                              "why": "dispatch.next runs at auto only when herd saw the pull \
                                      request of an item the item depends on merge, the item \
                                      did not change after that, and no earlier dispatch.next \
                                      of the item was dismissed by the owner, ran, or was \
                                      refused for anything but its level, the item not being \
                                      ready or something the item lacked"}));
        }
    }
    // Review backpressure: while as many pull requests and items wait for the owner as
    // `[backpressure]` sets, a start of new work in a dim or dark lane waits as a suggestion.
    // A Lit lane, an item in no lane or forced Lit, and the owner's own request on the board
    // are not held.
    if let (Some(n), Some(p), Some(item)) =
        (input.subject.waiting, input.policy, input.subject.item)
    {
        let start = matches!(kind, CommandKind::SessionStart | CommandKind::DispatchNext);
        if let Some(bp) = p.backpressure.filter(|b| start && b.on(n)) {
            let st = standing(p, &item, input.subject.switches);
            if let (Some(w), Some(lane), false) = (st.switch, st.lane, owner_web) {
                if level > Level::Suggest {
                    level = Level::Suggest;
                    trace.push(json!({"layer": "cap", "level": "suggest",
                                      "waiting": (n != WAITING_UNREAD).then_some(n),
                                      "backpressure": bp.waiting,
                                      "why": backpressure_why(n, bp.waiting, &lane.name, w.light)}));
                }
            }
        }
    }
    // A lane's budget: once the lane's sessions spent the day's `[budget]`, a start of new
    // work in it waits as a suggestion until local midnight, whatever the lane's light. The
    // owner's own request on the board is not held, and nothing already running is touched.
    if let (Some(spent), Some(p), Some(item), false) = (
        input.subject.spent,
        input.policy,
        input.subject.item,
        owner_web,
    ) {
        let start = matches!(kind, CommandKind::SessionStart | CommandKind::DispatchNext);
        let lane = p.lane_of(&item).filter(|_| start);
        let budget = lane.and_then(|l| Some((l, p.budget.as_ref()?.lane(&l.name)?)));
        if let Some((lane, budget)) = budget.filter(|_| level > Level::Suggest) {
            let why = match spent {
                Spent::Usd(m) if m >= budget.micros() => Some(format!(
                    "budget: lane {} spent {} today, at least its {budget} [budget], so a start \
                     there waits for you until midnight",
                    lane.name,
                    Usd(m)
                )),
                Spent::Unread(why) => Some(format!(
                    "budget: {why}, so a start in lane {} waits for you",
                    lane.name
                )),
                Spent::Usd(_) => None,
            };
            if let Some(why) = why {
                level = Level::Suggest;
                let spent = match spent {
                    Spent::Usd(m) => Some(Usd(m).dollars()),
                    Spent::Unread(_) => None,
                };
                trace.push(
                    json!({"layer": "cap", "level": "suggest", "lane": lane.name,
                                  "budget_usd": budget.dollars(), "spent_usd": spent,
                                  "why": why}),
                );
            }
        }
    }
    // The day's total: once everything herd counts spent the day's `[budget] total`, a start
    // of new work waits as a suggestion until local midnight, in a lane or not. As for a
    // lane, the owner's own request on the board is not held, and nothing running is touched.
    if let (Some(spent), Some(p), false) = (input.subject.spent_total, input.policy, owner_web) {
        let start = matches!(kind, CommandKind::SessionStart | CommandKind::DispatchNext);
        let total = p.budget.as_ref().and_then(|b| b.total).filter(|_| start);
        if let Some(total) = total.filter(|_| level > Level::Suggest) {
            let why = match spent {
                Spent::Usd(m) if m >= total.micros() => Some(format!(
                    "budget: herd counted {} today, at least the {total} total [budget], so a \
                     start waits for you until midnight",
                    Usd(m)
                )),
                Spent::Unread(why) => Some(format!("budget: {why}, so a start waits for you")),
                Spent::Usd(_) => None,
            };
            if let Some(why) = why {
                level = Level::Suggest;
                let spent = match spent {
                    Spent::Usd(m) => Some(Usd(m).dollars()),
                    Spent::Unread(_) => None,
                };
                trace.push(json!({"layer": "cap", "level": "suggest", "total": true,
                                  "budget_usd": total.dollars(), "spent_usd": spent,
                                  "why": why}));
            }
        }
    }
    // `pr.merge` has four ceilings of its own, each with its line. None holds the owner's
    // own request on the board.
    if kind == CommandKind::PrMerge && !owner_web && level > Level::Click {
        // herd merges by itself only what it filed itself once the item's ready gate passed;
        // anyone else's request is a card for the owner.
        if input.caller.actor != ActorKind::Herdd {
            level = Level::Click;
            trace.push(json!({"layer": "cap", "level": "click",
                              "why": "pr.merge runs at auto only when herd files it itself, \
                                      after the item's ready gate passed"}));
        }
        // A hard stop in play: a file the pull request changes at that head matches
        // `[hard_stops].paths`, or herd can't rule it out.
        if let Some(why) = input.subject.hard_stop {
            level = Level::Click;
            trace.push(json!({"layer": "cap", "level": "click", "hard_stop": why,
                              "why": "a hard stop is in play: pr.merge waits for the owner's \
                                      click"}));
        }
        // The owner took a session of the item over: herd merges nothing under the owner's
        // hands. The owner's own click still merges.
        if let Some(why) = input.subject.taken_over {
            level = Level::Click;
            trace.push(json!({"layer": "cap", "level": "click", "taken_over": why,
                              "why": "the owner took a session of the item over: pr.merge \
                                      waits for the owner's click"}));
        }
        // The audit of `[grades]`: the owner sees each merge herd would make in a lane until
        // that many of the lane's items are done.
        let audited = match (input.policy, input.subject.item, input.subject.done_in_lane) {
            (Some(p), Some(item), Some(done)) => p
                .grades
                .zip(p.lane_of(&item))
                .filter(|(g, _)| done < g.audit)
                .map(|(g, lane)| (g.audit, lane, done)),
            _ => None,
        };
        if let Some((audit, lane, done)) = audited {
            level = Level::Click;
            trace.push(json!({"layer": "cap", "level": "click", "lane": lane.name,
                              "done": done, "audit": audit,
                              "why": audit_why(&lane.name, done, audit)}));
        }
    }
    // A guarded session: herd asks first. Every act on it waits for the owner's click,
    // whoever filed it; the owner's own request on the web is that click.
    if input.subject.guard == Some(GuardMode::Guarded) && !owner_web && level > Level::Click {
        level = Level::Click;
        trace.push(
            json!({"layer": "guard", "mode": "guarded", "level": "click",
                          "why": "the owner guards this session: herd asks before it acts \
                                  on it"}),
        );
    }
    if input.subject.typing_without_composer {
        refused = Some("no_composer");
        trace.push(json!({"layer": "composer", "refused": "no_composer"}));
    }
    if held {
        refused = Some("held");
        trace.push(held_layer());
    } else if restart {
        trace.push(
            json!({"layer": "guard", "mode": "held", "by": "herdd", "passes": true,
                          "why": "herdr restored this session outside herd's flags: herd \
                                  holds it, and only session.restart, which starts it again \
                                  with them, goes through"}),
        );
    }

    // Step 5: [deny] and [caps] of the acknowledged policy.
    if let Some(p) = input.policy {
        if let Some(repo) = input.subject.repo {
            if p.deny.repos.iter().any(|r| r == repo) {
                let granted = input
                    .grants
                    .iter()
                    .any(|g| g.repo.as_deref() == Some(repo) && g.matches(kind, &input.subject));
                if granted {
                    trace.push(json!({"layer": "deny", "repo": repo, "granted": true}));
                } else {
                    refused.get_or_insert("deny_list");
                    trace.push(json!({"layer": "deny", "refused": "deny_list", "repo": repo}));
                }
            }
        }
        if let (Some(cap), Some(used)) = (p.caps.get(&kind), input.cap_used) {
            if used >= cap.per_session {
                refused.get_or_insert("cap");
                trace.push(json!({"layer": "caps", "refused": "cap", "used": used,
                                  "per_session": cap.per_session}));
            }
        }
    }

    // Step 6: the owner's own request on the web channel is the click.
    let mut as_ = match (refused, level) {
        (Some(r), _) => DecidedAs::Refused(r),
        (None, Level::Off) => DecidedAs::Refused("level_off"),
        (None, _) if owner_web => DecidedAs::Approved,
        (None, Level::Observe) => DecidedAs::Observed,
        (None, Level::Suggest | Level::Click) => DecidedAs::Suggested,
        (None, Level::Auto) => DecidedAs::Approved,
    };
    if owner_web {
        trace.push(json!({"layer": "owner", "run": as_ == DecidedAs::Approved}));
    }
    let mut reason = match as_ {
        DecidedAs::Refused(r) => Some(r.to_string()),
        _ => None,
    };

    // Step 7: pause: an act this would run is stored suggested, whoever asked.
    trace.push(json!({"layer": "pause", "paused": input.paused}));
    if input.paused && as_ == DecidedAs::Approved {
        as_ = DecidedAs::Suggested;
        reason = Some("paused".into());
    }

    Decision {
        as_,
        level: Some(level),
        trace: Value::Array(trace),
        reason,
    }
}

// ------------------------------------------------------ right before herd acts

/// What a stored command carries into the decision right before herd acts
/// ([`at_intent`]). All of it is read from the command's row, none of it worked out.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stored<'a> {
    /// Who let the command run (`commands.approved_by`); `None` when the row does not say.
    pub approved_by: Option<ApprovedBy>,
    /// The level of the decision that let it run (`commands.level`).
    pub level: Option<Level>,
    /// The trace of that decision (`commands.trace`).
    pub trace: Option<&'a Value>,
}

/// What the decision right before herd acts does with a stored command.
#[derive(Clone, Debug, PartialEq)]
pub enum AtIntent {
    /// It runs.
    Go,
    /// It goes back to waiting for the owner (`suggested`).
    Back {
        /// Why, for the card and the event.
        reason: String,
        /// The level it has now, to store with the command; `None` keeps what is stored.
        level: Option<Level>,
        /// The trace of this decision, to store with the command; `None` keeps what is
        /// stored. Its last layer is `sent_back`.
        trace: Option<Value>,
    },
    /// It ends `refused` with this reason.
    Refuse(String),
}

/// How the reason of every command that [`at_intent`] sends back because of its level
/// begins. The board reads it to say on the card why the command waits.
pub const LEVEL_FELL: &str = "its level fell";

/// The reason of a command with a level that waits `approved` with no record of who
/// approved it (one from before `commands.approved_by`): it counts as herd's own.
pub const NO_APPROVER: &str = "herd has no record of who approved this, so it waits for you";

/// The decision right before herd acts (profile.md section 3), for every kind and every
/// path that acts: `d` is what `decide()` says now for the command as its submitter sent
/// it, `stored` what the command's row says of the decision that let it run.
///
/// - Refused, or at `observe`: it ends `refused`, as at any decision point.
/// - `decide()` lets it run now (level `auto`, the owner's own request on the board, a kind
///   without a level): it runs.
/// - At `click`, it runs only when the owner approved it: the owner's click is the owner's
///   own decision, and a command the owner approved keeps running at `click`. A command herd
///   approved by itself at `auto` was never clicked, so it goes back to waiting for the click,
///   as a card at the level it has now. A row that names no approver counts as herd's.
/// - At `suggest`, it goes back to waiting, whoever approved it.
/// - While paused it goes back with reason `paused` and keeps its stored level, as the
///   store's own pause check leaves it.
///
/// The trace that comes back is `d`'s with one more layer, `sent_back`: the level then and
/// now, who had approved it, and why it fell.
pub fn at_intent(kind: CommandKind, stored: &Stored<'_>, d: &Decision) -> AtIntent {
    match d.as_ {
        DecidedAs::Refused(r) => return AtIntent::Refuse(r.into()),
        DecidedAs::Observed => return AtIntent::Refuse("level_observe".into()),
        DecidedAs::Approved => return AtIntent::Go,
        DecidedAs::Suggested => {}
    }
    if d.reason.as_deref() == Some("paused") {
        return AtIntent::Back {
            reason: "paused".into(),
            level: None,
            trace: None,
        };
    }
    let now = d.level.unwrap_or(Level::Suggest);
    if now >= Level::Click && stored.approved_by == Some(ApprovedBy::Owner) {
        return AtIntent::Go;
    }
    let reason = match stored.level {
        Some(was) if was > now => {
            let causes = fell_because(kind, stored.trace, &d.trace, was);
            let mut text = format!("{LEVEL_FELL} from {was} to {now} before herd acted");
            if !causes.is_empty() {
                text.push_str(": ");
                text.push_str(&causes.join("; "));
            }
            text
        }
        _ => NO_APPROVER.to_string(),
    };
    let mut trace = match &d.trace {
        Value::Array(layers) => layers.clone(),
        _ => Vec::new(),
    };
    trace.push(json!({
        "layer": "sent_back",
        "level": now.as_str(),
        "from": stored.level.map(Level::as_str),
        "approved_by": stored.approved_by.map(ApprovedBy::as_str),
        "why": reason,
    }));
    AtIntent::Back {
        reason,
        level: Some(now),
        trace: Some(Value::Array(trace)),
    }
}

fn layers_of<'a>(trace: Option<&'a Value>, name: &str) -> Vec<&'a Value> {
    trace
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|l| l["layer"] == name)
        .collect()
}

fn first_layer<'a>(trace: Option<&'a Value>, name: &str) -> Option<&'a Value> {
    layers_of(trace, name).first().copied()
}

fn level_in_layer(layer: &Value, key: &str) -> Option<Level> {
    layer[key].as_str().and_then(|l| Level::parse(l).ok())
}

/// The level a trace starts from before any grant: the file's, else the compiled default.
fn file_level(trace: Option<&Value>) -> Option<Level> {
    ["profile", "compiled"].iter().find_map(|name| {
        layers_of(trace, name)
            .first()
            .and_then(|l| level_in_layer(l, "level"))
    })
}

/// What made a level fall, read from two traces of `decide()` for one command: `then`, of
/// the decision that let it run at `was`, and `now`. Each line names a layer that gave more
/// then than it gives now, so nothing here is a guess: where the traces do not show a
/// cause, the list is empty and the reason only names the two levels.
fn fell_because(kind: CommandKind, then: Option<&Value>, now: &Value, was: Level) -> Vec<String> {
    let now = Some(now);
    let mut out: Vec<String> = Vec::new();
    // The acknowledgement of policy.toml that an act at `auto` relies on (section 9).
    if !layers_of(now, "ack_check").is_empty() {
        out.push(
            "herd could not match the approved policy.toml to an approval of yours on the board"
                .into(),
        );
    }
    // Step 2: the file.
    let approved = |t: Option<&Value>| {
        layers_of(t, "profile")
            .first()
            .map(|l| l["acknowledged"] != false)
    };
    let (file_then, file_now) = (file_level(then), file_level(now));
    if approved(then) == Some(true) && approved(now) == Some(false) {
        out.push("no approved profile is loaded any more".into());
    } else if let (Some(a), Some(b)) = (file_then, file_now) {
        if b < a {
            out.push(format!("policy.toml gives {kind} level {b} now"));
        }
    }
    // Step 3: a grant of an away window raised it then, and none gives as much now.
    if let Some(g) = first_layer(then, "grants").filter(|g| g.get("grant").is_some()) {
        let gave = level_in_layer(g, "level");
        let gives = first_layer(now, "grants")
            .filter(|g| g.get("grant").is_some())
            .and_then(|g| level_in_layer(g, "level"));
        let raised = gave.is_some() && gave > file_then;
        if raised && gives < gave {
            out.push(match gives {
                None => "the away window that raised it has ended".into(),
                Some(l) => format!("the away window raises it only to {l} now"),
            });
        }
    }
    // Step 3 for lanes: the switch of the item's lane gave it a level then.
    let given = |l: &Value| {
        l.get("grant")?;
        level_in_layer(l, "gives").or_else(|| level_in_layer(l, "level"))
    };
    let lane_then = first_layer(then, "lane").and_then(|l| given(l).map(|g| (l, g)));
    if let Some((before, gave)) = lane_then {
        let name = before["lane"].as_str().unwrap_or_default();
        let after = first_layer(now, "lane");
        let gives = after.and_then(given);
        if gives < Some(gave) {
            out.push(match after {
                None => format!("policy.toml has no lane {name} any more"),
                Some(l) if l["lane"].as_str() != Some(name) => {
                    format!("its item is not in lane {name} any more")
                }
                Some(l) if l.get("holds").is_some() || l["why"].as_str() == Some(HOLDS_UNREAD) => {
                    "its item was forced Lit".into()
                }
                Some(l) if l.get("band").is_some() => l["band"]
                    .as_str()
                    .unwrap_or("its item is outside the band of its lane")
                    .to_string(),
                Some(l) if l.get("grant").is_none() => {
                    format!("the switch of lane {name} has ended")
                }
                Some(_) => match gives {
                    Some(l) => format!("the switch of lane {name} raises it only to {l} now"),
                    None => format!("the switch of lane {name} does not raise it any more"),
                },
            });
        }
    }
    // Step 4: a ceiling that did not hold then.
    let whys = |t: Option<&Value>, name: &str| -> Vec<String> {
        layers_of(t, name)
            .iter()
            .filter(|l| level_in_layer(l, "level").is_some_and(|l| l < was))
            .map(|l| match l["why"].as_str() {
                Some(why) => why.to_string(),
                None => format!(
                    "{kind} never runs above {}",
                    l["level"].as_str().unwrap_or("click")
                ),
            })
            .collect()
    };
    for name in ["max", "cap"] {
        let before = whys(then, name);
        for why in whys(now, name) {
            if !before.contains(&why) {
                out.push(why);
            }
        }
    }
    out
}
