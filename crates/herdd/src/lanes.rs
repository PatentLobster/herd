//! What herd shows about lanes (profile.md section 3, "Lanes"): each item's lane and light
//! and why, and the lanes of `policy.show`. It reads the rows `decide()` is given (the
//! acknowledged `policy.toml`, the live switches, the holds of the items forced Lit) and asks
//! herd-profile where an item stands, so the board never works a light out on its own.

use std::collections::BTreeMap;

use herd_profile::files::{LaneCfg, LaneItem, PolicyToml};
use herd_profile::paths::LanePr;
use herd_profile::policy::{standing, SwitchView};
use herd_profile::ActiveProfile;
use herd_protocol::format_ms;
use herd_protocol::types::Hold;
use herd_protocol::{HoldSource, Light};
use herd_store::model::{Actor, Item};
use serde_json::{json, Map, Value};

/// An item as the lanes see it, with the holds that force it Lit and its pull request as
/// the forge last read it.
fn lane_item<'a>(item: &'a Item, holds: &'a [Hold], pr: Option<&'a LanePr>) -> LaneItem<'a> {
    LaneItem {
        plan: &item.plan_id,
        repo: item.repo.as_deref(),
        done_rule: item.done_rule,
        holds,
        holds_unread: false,
        pr,
    }
}

/// The subject of an item's pull request in the facts, `pr:owner/name#n`, with its name.
fn pr_subject(item: &Item) -> Option<(String, String)> {
    let name = format!("{}#{}", item.repo.as_deref()?, item.pr_number?);
    Some((format!("pr:{name}"), name))
}

/// Why an item with these holds is forced Lit, as one sentence: the reason of its one hold,
/// or how many hold it. The holds themselves are listed beside it.
pub(crate) fn held_why(holds: &[Hold]) -> String {
    match holds {
        [one] => format!("forced Lit: {}", one.reason),
        many => format!("forced Lit: {} holds", many.len()),
    }
}

/// Keeps a move between lanes from turning a light down (profile.md section 3, "Lanes").
/// An item's lane follows what its row says now, and a worker, a planner and a plan note
/// may all change an item's repository. Only the owner turns a light down, so when a write
/// that is not the owner's own on the board lands an item in a lane it was not in, the item
/// is forced Lit: the lane's switch does not reach it until the owner clears that.
#[derive(Clone, Debug, Default)]
pub(crate) struct MoveGuard {
    /// The acknowledged policy, when it has a lane.
    policy: Option<PolicyToml>,
}

impl MoveGuard {
    /// The guard of the profile as it is now. Without a lane in the acknowledged
    /// `policy.toml` it holds nothing: herd knows no lane.
    pub(crate) fn of(profile: &ActiveProfile) -> MoveGuard {
        MoveGuard {
            policy: profile
                .policy
                .as_ref()
                .filter(|p| profile.acked && !p.lane.is_empty())
                .cloned(),
        }
    }

    /// The lane a change of `before` into `after` lands the item in, when it was not in
    /// that lane, with the reason the item is forced Lit for. It reads no pull request, so a
    /// lane that matches on paths takes neither: an item's files are what such a lane is
    /// for, whoever recorded its pull request, and the hard stops guard them.
    pub(crate) fn entered(&self, before: &Item, after: &Item) -> Option<Entered> {
        let (from, to) = self
            .policy
            .as_ref()?
            .lane_entered(&lane_item(before, &[], None), &lane_item(after, &[], None))?;
        // Of what a lane matches on, only an item's repository changes after it is made.
        let reason = match from {
            Some(from) => format!(
                "moved from lane {} into lane {} when its repository changed",
                from.name, to.name
            ),
            None => format!("moved into lane {} when its repository changed", to.name),
        };
        Some(Entered {
            lane: to.name.clone(),
            reason,
        })
    }

    /// Call in the transaction of a write that changed `before` into `after`, unless it is
    /// the owner's own on the board. `by` is the caller whose change it is. Returns the
    /// reason the item is forced Lit for, when it entered a lane.
    ///
    /// The hold is herd's own (source `move`). It stands beside whatever else holds the
    /// item, and no `lit.force` replaces it: a clear filed for another hold (one a session
    /// made before it moved the item, say) never lifts the hold of a move it did not name.
    /// A later move replaces it with the reason of that move.
    pub(crate) fn keep_lit(
        &self,
        tx: &mut herd_store::Tx<'_>,
        by: &Actor,
        before: &Item,
        after: &Item,
    ) -> herd_store::Result<Option<String>> {
        let Some(entered) = self.entered(before, after) else {
            return Ok(None);
        };
        tx.hold_lit(&after.id, HoldSource::Move, by, &entered.reason)?;
        Ok(Some(entered.reason))
    }
}

/// A move into a lane ([`MoveGuard::entered`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entered {
    /// The lane the item is in now.
    pub(crate) lane: String,
    /// Why the item is forced Lit.
    pub(crate) reason: String,
}

/// The lane facts of one read.
pub(crate) struct Lanes {
    /// The acknowledged policy, when it has a lane.
    policy: Option<PolicyToml>,
    /// The live switches, each with its end.
    switches: Vec<SwitchView>,
    ends: BTreeMap<String, i64>,
    /// Item id to the holds that force it Lit, oldest first.
    holds: BTreeMap<String, Vec<Hold>>,
    /// The forge's pull requests by subject, while there is a lane.
    prs: BTreeMap<String, LanePr>,
}

impl Lanes {
    /// Reads the switches and the holds. Without a lane in the acknowledged
    /// `policy.toml` no switch is read: herd knows no lane.
    pub(crate) fn read(
        profile: &ActiveProfile,
        v: &herd_store::View<'_>,
        now: i64,
    ) -> herd_store::Result<Lanes> {
        let policy = profile
            .policy
            .as_ref()
            .filter(|p| profile.acked && !p.lane.is_empty())
            .cloned();
        let mut switches = Vec::new();
        let mut ends = BTreeMap::new();
        if policy.is_some() {
            for g in v.live_grants(now)? {
                let Some((lane, light)) = g.switch() else {
                    continue;
                };
                ends.insert(g.id.clone(), g.expires_at);
                switches.push(SwitchView {
                    id: g.id.clone(),
                    lane: lane.to_string(),
                    light,
                    kinds: g.kind_list(),
                    level: g.level_value(),
                });
            }
        }
        let mut holds: BTreeMap<String, Vec<Hold>> = BTreeMap::new();
        for h in v.lit_holds_all()? {
            holds.entry(h.item_id.clone()).or_default().push(h.wire());
        }
        let mut prs = BTreeMap::new();
        if policy.is_some() {
            for f in v.facts(herd_protocol::FactSource::Forge)? {
                let name = f.subject.strip_prefix("pr:").unwrap_or(&f.subject);
                let pr = LanePr::from_snapshot(name, &f.snapshot.to_value());
                prs.insert(f.subject.clone(), pr);
            }
        }
        Ok(Lanes {
            policy,
            switches,
            ends,
            holds,
            prs,
        })
    }

    /// The name of the lane an item is in, whatever its light: the lane its spend counts
    /// against (`[budget]`). `None` while there is no lane or the item is in none.
    pub(crate) fn name_of(&self, item: &Item) -> Option<String> {
        let policy = self.policy.as_ref()?;
        let holds = self.holds.get(&item.id).map(Vec::as_slice).unwrap_or(&[]);
        let pr = pr_subject(item).and_then(|(s, _)| self.prs.get(&s));
        policy
            .lane_of(&lane_item(item, holds, pr))
            .map(|l| l.name.clone())
    }

    /// The item's lane and its light while a switch sets it dim or dark; `None` while it is
    /// Lit, forced Lit, outside its lane's band or in no lane.
    pub(crate) fn switched(&self, item: &Item) -> Option<(String, Light)> {
        let policy = self.policy.as_ref()?;
        let holds = self.holds.get(&item.id).map(Vec::as_slice).unwrap_or(&[]);
        let pr = pr_subject(item).and_then(|(s, _)| self.prs.get(&s));
        let st = standing(policy, &lane_item(item, holds, pr), &self.switches);
        Some((st.lane?.name.clone(), st.switch?.light))
    }

    /// As [`Lanes::switched`], with `pr` as the item's pull request in place of the one the
    /// forge last read: where a switch reached the item before a read changed its files.
    pub(crate) fn switched_with(
        &self,
        item: &Item,
        pr: Option<&LanePr>,
    ) -> Option<(String, Light)> {
        let policy = self.policy.as_ref()?;
        let holds = self.holds.get(&item.id).map(Vec::as_slice).unwrap_or(&[]);
        let st = standing(policy, &lane_item(item, holds, pr), &self.switches);
        Some((st.lane?.name.clone(), st.switch?.light))
    }

    /// The lane with this name, while there is a lane.
    pub(crate) fn lane_named(&self, name: &str) -> Option<&LaneCfg> {
        self.policy.as_ref()?.lane_named(name)
    }

    fn until(&self, switch: &SwitchView) -> Option<String> {
        self.ends.get(&switch.id).copied().map(format_ms)
    }

    /// An item's `lane` on the wire: its lane, its light and why, and while it is forced Lit
    /// the list of its holds. `None` while there is no lane and the item is not forced Lit
    /// (then the item reads as it always did).
    pub(crate) fn of(&self, item: &Item) -> Option<Value> {
        let holds = self.holds.get(&item.id).map(Vec::as_slice).unwrap_or(&[]);
        let Some(policy) = &self.policy else {
            // No lane: only a forced Lit is worth showing, since the owner alone clears it.
            return (!holds.is_empty()).then(
                || json!({"name": null, "light": "lit", "holds": holds, "why": held_why(holds)}),
            );
        };
        let pr = pr_subject(item).and_then(|(s, _)| self.prs.get(&s));
        let st = standing(policy, &lane_item(item, holds, pr), &self.switches);
        let mut out = Map::new();
        out.insert("name".into(), json!(st.lane.map(|l| l.name.as_str())));
        out.insert("light".into(), json!(st.light()));
        let why = match (st.lane, st.forced, st.switch) {
            (_, true, _) => {
                out.insert("holds".into(), json!(st.holds));
                held_why(st.holds)
            }
            (None, _, _) => "in no lane, so always Lit".to_string(),
            (Some(_), _, None) if st.outside.is_some() => st.outside.clone().unwrap_or_default(),
            (Some(lane), _, None) => format!("lane {} is Lit: no switch is on", lane.name),
            (Some(lane), _, Some(w)) => {
                out.insert("grant".into(), json!(w.id));
                let until = self.until(w);
                out.insert("until".into(), json!(until));
                format!(
                    "lane {} is {} until {}",
                    lane.name,
                    w.light,
                    until.unwrap_or_default()
                )
            }
        };
        out.insert("why".into(), json!(why));
        Some(Value::Object(out))
    }

    /// `policy.show`'s `lanes`: every lane in file order with its match, its tables and its
    /// light now. `None` while there is no lane.
    pub(crate) fn list(&self) -> Option<Value> {
        let policy = self.policy.as_ref()?;
        Some(Value::Array(
            policy.lane.iter().map(|l| self.lane(l)).collect(),
        ))
    }

    fn lane(&self, lane: &LaneCfg) -> Value {
        let table = |t: &BTreeMap<herd_protocol::CommandKind, herd_protocol::Level>| {
            t.iter()
                .map(|(k, l)| (k.as_str().to_string(), json!(l.as_str())))
                .collect::<Map<String, Value>>()
        };
        let mut m = Map::new();
        for (k, v) in [
            ("repo", &lane.match_.repo),
            ("plan", &lane.match_.plan),
            ("kind", &lane.match_.kind),
        ] {
            if let Some(v) = v {
                m.insert(k.into(), json!(v));
            }
        }
        if let Some(paths) = &lane.match_.paths {
            m.insert("paths".into(), json!(paths));
        }
        // The lane's light: its darkest live switch.
        let switch = self
            .switches
            .iter()
            .filter(|w| w.lane == lane.name)
            .max_by_key(|w| w.light);
        let mut out = json!({
            "name": lane.name,
            "match": m,
            "dim": table(&lane.dim),
            "dark": table(&lane.dark),
            "max_hours": lane.max_hours,
            "light": switch.map(|w| w.light.as_str()).unwrap_or("lit"),
            "grant": switch.map(|w| w.id.as_str()),
            "until": switch.and_then(|w| self.until(w)),
        });
        for (what, n) in lane.bands() {
            out[format!("max_{what}")] = json!(n);
        }
        if !lane.sandbox {
            out["sandbox"] = json!(false);
        }
        out
    }
}

/// The board's `backpressure` (wire.md section 7): the `[backpressure]` number of the
/// acknowledged `policy.toml`, whether the review queue has reached it, and the queue, each
/// entry `{item, pr, why}`. `None` while the policy sets none.
pub(crate) fn backpressure(
    profile: &ActiveProfile,
    v: &herd_store::View<'_>,
) -> herd_store::Result<Option<Value>> {
    let Some(bp) = profile
        .policy
        .as_ref()
        .filter(|_| profile.acked)
        .and_then(|p| p.backpressure)
    else {
        return Ok(None);
    };
    let queue = v.waiting_for_owner()?;
    Ok(Some(json!({
        "waiting": bp.waiting,
        "on": bp.on(queue.len() as u32),
        "queue": queue,
    })))
}
