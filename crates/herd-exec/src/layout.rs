//! Where herd puts the panes it starts: the owner's layout (after v1's
//! `place()`).
//!
//! - One tab per plan in herd's workspace, labelled with the plan's title (else its id);
//!   sessions with no plan (ad hoc items, PR sessions) share an "Ad hoc" tab the same way.
//! - The plan's planner, when herd started it, is the first pane of the plan's first tab:
//!   top-left, since every split keeps the split pane first (left or top).
//! - Workers and reviewers split into their plan's tab, by size, not by count: herd splits
//!   the largest pane of its own there whose two halves both stay at least `[layout]
//!   min_cols` x `min_rows`, side by side when it is wide and stacked when it is tall
//!   ([`split_for`]); `max_panes_per_tab` above 0 caps the panes of a tab as well. The
//!   planner keeps its share: it is split only while it is alone in its tab.
//! - When no split fits, an overflow tab "<Plan> · 2" (· 3, …) is opened right after the
//!   plan's last tab.
//! - The desk and routines keep a tab each in their own workspaces (`[roles.desk]` and
//!   `[roles.routine] workspace`), as before.
//! - Panes are named "<Plan> · planner" and "PR <key> · <ticket> · #<pr>" ([`pane_label`]).
//! - When a pane leaves a tab, the rest share the room evenly again ([`even_ratios`]).
//!
//! Everything here is pure. The executor reads herdr and the store, builds the [`World`] of
//! what herd owns now (only workspaces, tabs and panes herd created in this herdr lifetime,
//! the a8 rule), and carries out the [`Placement`]. `herd layout tidy` uses [`arrange`] to
//! regroup what is open already.

use std::cmp::Reverse;

use herd_profile::files::LayoutCfg;
use herd_protocol::Role;
use herdr_client::{LayoutNode, PaneLayoutRect, SplitDirection};

/// The label of the tab group of sessions with no plan.
pub const ADHOC_LABEL: &str = "Ad hoc";

/// The workspace label herd uses when the role names none.
pub const DEFAULT_WORKSPACE: &str = "herd";

/// The tab group of a session: its plan, or the ad hoc group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    /// The plan id; `""` for sessions with no plan.
    pub key: String,
    /// The label of the group's first tab: the plan's title, else its id; "Ad hoc".
    pub label: String,
}

impl Group {
    /// The group of a session of `plan` (with its title, when the plan has one). No plan, or
    /// the store's `adhoc` plan, is the ad hoc group.
    pub fn of(plan: Option<&str>, title: Option<&str>) -> Group {
        match plan {
            Some(p) if !p.is_empty() && p != herd_store::ADHOC_PLAN => Group {
                key: p.to_string(),
                label: title
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .unwrap_or(p)
                    .to_string(),
            },
            _ => Group {
                key: String::new(),
                label: ADHOC_LABEL.to_string(),
            },
        }
    }

    /// The label of the group's tab number `n`: the group's label for the first, "<label> ·
    /// n" for an overflow tab.
    pub fn tab_label(&self, n: u32) -> String {
        if n <= 1 {
            self.label.clone()
        } else {
            format!("{} · {n}", self.label)
        }
    }
}

/// `[layout]`: the smallest pane and the cap of panes per tab (0: none).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rules {
    /// The fewest columns a pane may be left with.
    pub min_cols: u32,
    /// The fewest rows a pane may be left with.
    pub min_rows: u32,
    /// At most this many panes in a tab; 0 = no cap.
    pub max_panes: u32,
}

impl Default for Rules {
    fn default() -> Self {
        Rules::from(&LayoutCfg::default())
    }
}

impl From<&LayoutCfg> for Rules {
    fn from(c: &LayoutCfg) -> Self {
        Rules {
            min_cols: c.min_cols,
            min_rows: c.min_rows,
            max_panes: c.max_panes_per_tab,
        }
    }
}

/// One pane of a tab, as herdr lays it out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabPane {
    /// herdr's pane id.
    pub pane: String,
    /// Its rectangle in the tab, in cells.
    pub rect: PaneLayoutRect,
    /// herd's own pane, holding the agent herd started there: the only kind herd splits.
    pub own: bool,
    /// The pane of the planner of the tab's plan.
    pub planner: bool,
}

/// A pane is wide when it has at least this many columns per row: a cell is about twice as
/// tall as it is wide, so 2.2 columns per row looks a little wider than square (v1's rule).
const WIDE: f64 = 2.2;

/// How a pane of this size is split: side by side ([`SplitDirection::Right`]) when it is
/// wide, stacked ([`SplitDirection::Down`]) when it is tall, the other way when that one
/// leaves a half under the minimum, and None when neither split leaves both halves at least
/// `min_cols` x `min_rows`.
pub fn split_for(r: &PaneLayoutRect, rules: &Rules) -> Option<SplitDirection> {
    let side = r.width / 2 >= rules.min_cols && r.height >= rules.min_rows;
    let stack = r.height / 2 >= rules.min_rows && r.width >= rules.min_cols;
    let wide = f64::from(r.width) >= WIDE * f64::from(r.height);
    match (wide, side, stack) {
        (true, true, _) | (false, true, false) => Some(SplitDirection::Right),
        (_, _, true) => Some(SplitDirection::Down),
        _ => None,
    }
}

/// Where a new pane goes in this tab: the pane to split and how, or None when the tab is
/// full (at `max_panes_per_tab`, or no split leaves every pane at the minimum size). herd
/// splits only its own panes, the largest first (the top-left one of equal panes); the
/// planner keeps its share and is split only while it is alone in the tab.
pub fn split_target(panes: &[TabPane], rules: &Rules) -> Option<(String, SplitDirection)> {
    if rules.max_panes > 0 && panes.len() >= rules.max_panes as usize {
        return None;
    }
    let mut cands: Vec<&TabPane> = panes.iter().filter(|p| p.own && !p.planner).collect();
    cands.sort_by_key(|p| {
        (
            Reverse(u64::from(p.rect.width) * u64::from(p.rect.height)),
            p.rect.y,
            p.rect.x,
        )
    });
    if let Some(hit) = cands
        .iter()
        .find_map(|p| split_for(&p.rect, rules).map(|d| (p.pane.clone(), d)))
    {
        return Some(hit);
    }
    match panes {
        [p] if p.own && p.planner => split_for(&p.rect, rules).map(|d| (p.pane.clone(), d)),
        _ => None,
    }
}

/// The two rectangles a split at herdr's default ratio (0.5) makes of `r`: the split pane
/// keeps the first (left or top), the new pane gets the second. As herdr and the fake round.
pub fn halves(r: &PaneLayoutRect, d: &SplitDirection) -> (PaneLayoutRect, PaneLayoutRect) {
    if *d == SplitDirection::Down {
        let top = (f64::from(r.height) * 0.5).round() as u32;
        (
            PaneLayoutRect { height: top, ..*r },
            PaneLayoutRect {
                y: r.y + top,
                height: r.height.saturating_sub(top),
                ..*r
            },
        )
    } else {
        let left = (f64::from(r.width) * 0.5).round() as u32;
        (
            PaneLayoutRect { width: left, ..*r },
            PaneLayoutRect {
                x: r.x + left,
                width: r.width.saturating_sub(left),
                ..*r
            },
        )
    }
}

/// What the start path asks: where one new session goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaceRequest {
    /// The role.
    pub role: Role,
    /// The tab group (planner, worker, reviewer); None for a tab of its own (the desk,
    /// routines).
    pub group: Option<Group>,
    /// The session is the plan's planner: the first pane of the plan's first tab.
    pub planner: bool,
    /// The agent name (the tab label of a session with no group).
    pub name: String,
    /// `[roles.*].workspace`; None: [`DEFAULT_WORKSPACE`].
    pub workspace: Option<String>,
    /// `[layout]`.
    pub rules: Rules,
}

/// What herd owns in herdr now: the workspaces herd created in this herdr lifetime that
/// still hold a pane of herd's, in herdr's order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct World {
    /// herd's workspaces.
    pub workspaces: Vec<OwnWorkspace>,
}

/// One of herd's workspaces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnWorkspace {
    /// herdr's id.
    pub id: String,
    /// Its label.
    pub label: String,
    /// The tabs herd created in it in this herdr lifetime that still hold a pane of herd's.
    pub tabs: Vec<OwnTab>,
}

/// One of herd's tabs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnTab {
    /// herdr's id.
    pub id: String,
    /// Its position in the workspace, from 0.
    pub position: usize,
    /// The group key it was made for ([`Group::key`]); None for a tab of its own.
    pub group: Option<String>,
    /// Its number in the group: 1 for the first tab, 2 and up for overflow tabs.
    pub n: u32,
    /// Every pane in it, herd's and any other.
    pub panes: Vec<TabPane>,
}

/// Where a tab herd just made goes in its workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TabAt {
    /// Right after this tab.
    After(String),
    /// Right before this tab.
    Before(String),
}

/// The answer of [`place`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Placement {
    /// A new workspace; the session runs in its root pane, in its first tab, which gets
    /// `tab_label`.
    NewWorkspace {
        /// The workspace's label.
        label: String,
        /// The label of its first tab.
        tab_label: String,
        /// The tab's number in the group.
        n: u32,
    },
    /// A new tab in one of herd's workspaces.
    NewTab {
        /// The workspace.
        workspace_id: String,
        /// The tab's label.
        tab_label: String,
        /// The tab's number in the group.
        n: u32,
        /// Where it goes; None: where herdr puts it.
        at: Option<TabAt>,
        /// The group's other tabs, numbered again (tab id, new number): the planner's tab
        /// comes first.
        renumber: Vec<(String, u32)>,
    },
    /// A split of one of herd's panes in one of herd's tabs.
    Split {
        /// The workspace.
        workspace_id: String,
        /// The tab.
        tab_id: String,
        /// The pane to split.
        pane_id: String,
        /// How.
        direction: SplitDirection,
    },
}

/// Where `req` goes in `world`, by the rules of this module.
pub fn place(req: &PlaceRequest, world: &World) -> Placement {
    let label = req
        .workspace
        .clone()
        .unwrap_or_else(|| DEFAULT_WORKSPACE.to_string());
    let ws = world.workspaces.iter().find(|w| w.label == label);
    let Some(group) = &req.group else {
        return match ws {
            Some(w) => Placement::NewTab {
                workspace_id: w.id.clone(),
                tab_label: req.name.clone(),
                n: 1,
                at: None,
                renumber: Vec::new(),
            },
            None => Placement::NewWorkspace {
                label,
                tab_label: req.name.clone(),
                n: 1,
            },
        };
    };
    let Some(w) = ws else {
        return Placement::NewWorkspace {
            label,
            tab_label: group.tab_label(1),
            n: 1,
        };
    };
    let mut tabs: Vec<&OwnTab> = w
        .tabs
        .iter()
        .filter(|t| t.group.as_deref() == Some(group.key.as_str()))
        .collect();
    tabs.sort_by_key(|t| (t.n, t.position));
    let Some(first) = tabs.first() else {
        return Placement::NewTab {
            workspace_id: w.id.clone(),
            tab_label: group.tab_label(1),
            n: 1,
            at: None,
            renumber: Vec::new(),
        };
    };
    if req.planner {
        // A split never puts the new pane top-left: the planner gets a tab of its own before
        // the plan's tabs, which move up one number.
        return Placement::NewTab {
            workspace_id: w.id.clone(),
            tab_label: group.tab_label(1),
            n: 1,
            at: Some(TabAt::Before(first.id.clone())),
            renumber: tabs
                .iter()
                .enumerate()
                .map(|(i, t)| (t.id.clone(), i as u32 + 2))
                .collect(),
        };
    }
    for t in &tabs {
        if let Some((pane_id, direction)) = split_target(&t.panes, &req.rules) {
            return Placement::Split {
                workspace_id: w.id.clone(),
                tab_id: t.id.clone(),
                pane_id,
                direction,
            };
        }
    }
    let n = tabs.iter().map(|t| t.n).max().unwrap_or(1) + 1;
    let last = tabs
        .iter()
        .max_by_key(|t| t.position)
        .map(|t| t.id.clone())
        .unwrap_or_else(|| first.id.clone());
    Placement::NewTab {
        workspace_id: w.id.clone(),
        tab_label: group.tab_label(n),
        n,
        at: Some(TabAt::After(last)),
        renumber: Vec::new(),
    }
}

/// The `insert_index` of `tab.move` that puts the tab at `from` right after (or right
/// before) the tab at `to`, in a workspace's tab list; None when it is there already.
/// herdr inserts in front of the position counted before the move (`TabMoveParams`).
pub fn move_index(from: usize, to: usize, after: bool) -> Option<u64> {
    let (already, insert) = if after {
        (from == to + 1, to + 1)
    } else {
        (from + 1 == to, to)
    };
    (!already && from != to).then_some(insert as u64)
}

/// The name herd gives a pane in herdr (`pane.rename`), so the Floor and herdr show it:
/// "<Plan> · planner" for a planner; "PR <key> · <ticket> · #<pr>" for a worker of an item,
/// without the parts herd does not know, and with " · review" after a reviewer's; else the
/// agent name.
pub fn pane_label(
    role: Role,
    plan_label: Option<&str>,
    item_key: Option<&str>,
    ticket: Option<&str>,
    pr: Option<i64>,
    name: &str,
) -> String {
    fn some(s: Option<&str>) -> Option<&str> {
        s.map(str::trim).filter(|s| !s.is_empty())
    }
    match role {
        Role::Planner => match some(plan_label) {
            Some(p) => format!("{p} · planner"),
            None => name.to_string(),
        },
        Role::Worker | Role::Reviewer if some(item_key).is_some() || pr.is_some() => {
            let mut parts = Vec::new();
            if let Some(k) = some(item_key) {
                parts.push(format!("PR {k}"));
            }
            if let Some(t) = some(ticket) {
                parts.push(t.to_string());
            }
            if let Some(n) = pr {
                parts.push(format!("#{n}"));
            }
            if role == Role::Reviewer {
                parts.push("review".to_string());
            }
            parts.join(" · ")
        }
        _ => name.to_string(),
    }
}

/// How many panes side by side (`Right`) or one above the other (`Down`) a layout node
/// needs.
fn span(node: &LayoutNode, along: &SplitDirection) -> u32 {
    match node {
        LayoutNode::Split {
            direction,
            first,
            second,
            ..
        } => {
            let (a, b) = (span(first, along), span(second, along));
            if direction == along {
                a + b
            } else {
                a.max(b)
            }
        }
        _ => 1,
    }
}

/// The split ratios that share a tab's room evenly again, as (herdr's split path, ratio)
/// for every split whose ratio is off by more than 0.02: each split gives its first side
/// the share of columns (side by side) or rows (stacked) that its panes need, so panes next
/// to each other get the same size. A split whose first side is the planner's pane alone
/// keeps the planner at half. Ratios stay within herdr's 0.1 to 0.9.
pub fn even_ratios(root: &LayoutNode, planner: Option<&str>) -> Vec<(Vec<bool>, f64)> {
    let mut out = Vec::new();
    walk_ratios(root, planner, &mut Vec::new(), &mut out);
    out
}

fn walk_ratios(
    node: &LayoutNode,
    planner: Option<&str>,
    path: &mut Vec<bool>,
    out: &mut Vec<(Vec<bool>, f64)>,
) {
    let LayoutNode::Split {
        direction,
        ratio,
        first,
        second,
    } = node
    else {
        return;
    };
    let planner_first = matches!(
        first.as_ref(),
        LayoutNode::Pane(p) if p.pane_id.is_some() && p.pane_id.as_deref() == planner
    );
    let want = if planner_first {
        0.5
    } else {
        let (a, b) = (
            f64::from(span(first, direction)),
            f64::from(span(second, direction)),
        );
        (a / (a + b)).clamp(0.1, 0.9)
    };
    if (want - ratio).abs() > 0.02 {
        out.push((path.clone(), want));
    }
    path.push(false);
    walk_ratios(first, planner, path, out);
    path.pop();
    path.push(true);
    walk_ratios(second, planner, path, out);
    path.pop();
}

/// One pane `herd layout tidy` groups: herd's pane, and whether it is its plan's planner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    /// herdr's pane id.
    pub pane: String,
    /// The plan's planner (it goes first, top-left).
    pub planner: bool,
}

/// One pane of an arrangement: the pane, and the pane it splits and how (None for the
/// first pane of its tab).
pub type Step = (String, Option<(String, SplitDirection)>);

/// How `herd layout tidy` lays out one group's panes in tabs of size `area`: the planner
/// first, then each pane by the start path's own rule ([`split_target`]) into the first tab
/// with room, else a new overflow tab. Returns the tabs in order, each with its panes in the
/// order they go in.
pub fn arrange(members: &[Member], area: PaneLayoutRect, rules: &Rules) -> Vec<Vec<Step>> {
    let mut order: Vec<&Member> = members.iter().filter(|m| m.planner).collect();
    order.extend(members.iter().filter(|m| !m.planner));
    let mut tabs: Vec<Vec<TabPane>> = Vec::new();
    let mut out: Vec<Vec<Step>> = Vec::new();
    for m in order {
        let mut placed = false;
        for (i, t) in tabs.iter_mut().enumerate() {
            let Some((target, d)) = split_target(t, rules) else {
                continue;
            };
            let Some(at) = t.iter().position(|p| p.pane == target) else {
                continue;
            };
            let (a, b) = halves(&t[at].rect, &d);
            t[at].rect = a;
            t.push(TabPane {
                pane: m.pane.clone(),
                rect: b,
                own: true,
                planner: m.planner,
            });
            out[i].push((m.pane.clone(), Some((target, d))));
            placed = true;
            break;
        }
        if !placed {
            tabs.push(vec![TabPane {
                pane: m.pane.clone(),
                rect: area,
                own: true,
                planner: m.planner,
            }]);
            out.push(vec![(m.pane.clone(), None)]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use herdr_client::LayoutPane;

    fn rect(x: u32, y: u32, w: u32, h: u32) -> PaneLayoutRect {
        PaneLayoutRect {
            x,
            y,
            width: w,
            height: h,
        }
    }

    fn pane(id: &str, r: PaneLayoutRect, planner: bool) -> TabPane {
        TabPane {
            pane: id.into(),
            rect: r,
            own: true,
            planner,
        }
    }

    const AREA: PaneLayoutRect = PaneLayoutRect {
        x: 0,
        y: 0,
        width: 200,
        height: 50,
    };

    fn rules() -> Rules {
        Rules::default()
    }

    fn req(group: Option<Group>, planner: bool) -> PlaceRequest {
        PlaceRequest {
            role: if planner { Role::Planner } else { Role::Worker },
            group,
            planner,
            name: "demo-3b".into(),
            workspace: None,
            rules: rules(),
        }
    }

    fn plan() -> Group {
        Group::of(Some("demo"), Some("Demo plan"))
    }

    fn world(tabs: Vec<OwnTab>) -> World {
        World {
            workspaces: vec![OwnWorkspace {
                id: "w1".into(),
                label: "herd".into(),
                tabs,
            }],
        }
    }

    fn tab(id: &str, position: usize, group: &str, n: u32, panes: Vec<TabPane>) -> OwnTab {
        OwnTab {
            id: id.into(),
            position,
            group: Some(group.into()),
            n,
            panes,
        }
    }

    #[test]
    fn groups_are_plans_by_title_else_id_and_no_plan_is_ad_hoc() {
        assert_eq!(plan().label, "Demo plan");
        assert_eq!(Group::of(Some("demo"), Some("  ")).label, "demo");
        assert_eq!(Group::of(Some("demo"), None).label, "demo");
        for g in [Group::of(None, None), Group::of(Some("adhoc"), Some("x"))] {
            assert_eq!(g.key, "");
            assert_eq!(g.label, "Ad hoc");
        }
        assert_eq!(plan().tab_label(1), "Demo plan");
        assert_eq!(plan().tab_label(2), "Demo plan · 2");
        assert_eq!(Group::of(None, None).tab_label(3), "Ad hoc · 3");
    }

    #[test]
    fn a_wide_pane_splits_side_by_side_and_a_tall_one_stacked() {
        let r = rules();
        assert_eq!(
            split_for(&rect(0, 0, 200, 50), &r),
            Some(SplitDirection::Right)
        );
        assert_eq!(
            split_for(&rect(0, 0, 100, 50), &r),
            Some(SplitDirection::Down)
        );
        // Wide but too narrow to halve: stacked instead.
        assert_eq!(
            split_for(&rect(0, 0, 170, 50), &r),
            Some(SplitDirection::Down)
        );
        // Neither half fits.
        assert_eq!(split_for(&rect(0, 0, 100, 25), &r), None);
        assert_eq!(split_for(&rect(0, 0, 179, 39), &r), None);
        // Tall but too short to halve: side by side instead (narrow minimum columns).
        let narrow = Rules {
            min_cols: 10,
            ..rules()
        };
        assert_eq!(
            split_for(&rect(0, 0, 60, 39), &narrow),
            Some(SplitDirection::Right)
        );
        assert_eq!(
            split_for(&rect(0, 0, 60, 50), &narrow),
            Some(SplitDirection::Down)
        );
    }

    #[test]
    fn the_largest_own_pane_is_split_and_never_a_pane_herd_did_not_start() {
        let mut theirs = pane("w1:p9", rect(0, 0, 200, 50), false);
        theirs.own = false;
        assert_eq!(split_target(&[theirs.clone()], &rules()), None);
        let panes = vec![
            theirs,
            pane("w1:p2", rect(0, 0, 100, 25), false),
            pane("w1:p3", rect(100, 0, 100, 50), false),
        ];
        assert_eq!(
            split_target(&panes, &rules()),
            Some(("w1:p3".into(), SplitDirection::Down))
        );
    }

    #[test]
    fn the_planner_is_split_only_while_it_is_alone() {
        let alone = vec![pane("w1:p1", AREA, true)];
        assert_eq!(
            split_target(&alone, &rules()),
            Some(("w1:p1".into(), SplitDirection::Right))
        );
        // planner | worker: the worker is split, never the planner.
        let two = vec![
            pane("w1:p1", rect(0, 0, 100, 50), true),
            pane("w1:p2", rect(100, 0, 100, 50), false),
        ];
        assert_eq!(
            split_target(&two, &rules()),
            Some(("w1:p2".into(), SplitDirection::Down))
        );
        // planner | two stacked workers: the workers are at the minimum, the planner keeps
        // its half: the tab is full.
        let three = vec![
            pane("w1:p1", rect(0, 0, 100, 50), true),
            pane("w1:p2", rect(100, 0, 100, 25), false),
            pane("w1:p3", rect(100, 25, 100, 25), false),
        ];
        assert_eq!(split_target(&three, &rules()), None);
    }

    #[test]
    fn the_cap_stops_splits_before_the_size_does() {
        let mut r = rules();
        r.max_panes = 2;
        let two = vec![
            pane("w1:p1", rect(0, 0, 100, 50), false),
            pane("w1:p2", rect(100, 0, 100, 50), false),
        ];
        assert_eq!(split_target(&two, &r), None);
        r.max_panes = 0;
        assert!(split_target(&two, &r).is_some());
    }

    #[test]
    fn a_plan_with_no_tab_gets_one_and_no_workspace_a_workspace() {
        assert_eq!(
            place(&req(Some(plan()), true), &World::default()),
            Placement::NewWorkspace {
                label: "herd".into(),
                tab_label: "Demo plan".into(),
                n: 1
            }
        );
        assert_eq!(
            place(&req(Some(plan()), false), &world(vec![])),
            Placement::NewTab {
                workspace_id: "w1".into(),
                tab_label: "Demo plan".into(),
                n: 1,
                at: None,
                renumber: vec![]
            }
        );
        // The ad hoc group.
        assert_eq!(
            place(&req(Some(Group::of(None, None)), false), &world(vec![])),
            Placement::NewTab {
                workspace_id: "w1".into(),
                tab_label: "Ad hoc".into(),
                n: 1,
                at: None,
                renumber: vec![]
            }
        );
    }

    #[test]
    fn a_worker_splits_into_its_plans_tab_until_no_split_fits_then_overflows_after_it() {
        let w = world(vec![
            tab("w1:t1", 0, "demo", 1, vec![pane("w1:p1", AREA, true)]),
            tab("w1:t2", 1, "other", 1, vec![pane("w1:p5", AREA, false)]),
        ]);
        assert_eq!(
            place(&req(Some(plan()), false), &w),
            Placement::Split {
                workspace_id: "w1".into(),
                tab_id: "w1:t1".into(),
                pane_id: "w1:p1".into(),
                direction: SplitDirection::Right
            }
        );
        let full = world(vec![
            tab(
                "w1:t1",
                0,
                "demo",
                1,
                vec![
                    pane("w1:p1", rect(0, 0, 100, 50), true),
                    pane("w1:p2", rect(100, 0, 100, 25), false),
                    pane("w1:p3", rect(100, 25, 100, 25), false),
                ],
            ),
            tab("w1:t2", 1, "other", 1, vec![pane("w1:p5", AREA, false)]),
        ]);
        assert_eq!(
            place(&req(Some(plan()), false), &full),
            Placement::NewTab {
                workspace_id: "w1".into(),
                tab_label: "Demo plan · 2".into(),
                n: 2,
                at: Some(TabAt::After("w1:t1".into())),
                renumber: vec![]
            }
        );
        // With an overflow tab that has room, the worker goes there.
        let mut over = full.clone();
        over.workspaces[0]
            .tabs
            .push(tab("w1:t3", 2, "demo", 2, vec![pane("w1:p4", AREA, false)]));
        assert_eq!(
            place(&req(Some(plan()), false), &over),
            Placement::Split {
                workspace_id: "w1".into(),
                tab_id: "w1:t3".into(),
                pane_id: "w1:p4".into(),
                direction: SplitDirection::Right
            }
        );
    }

    #[test]
    fn the_planner_takes_a_first_tab_before_its_plans_tabs() {
        let w = world(vec![
            tab("w1:t1", 0, "other", 1, vec![pane("w1:p5", AREA, false)]),
            tab("w1:t2", 1, "demo", 1, vec![pane("w1:p2", AREA, false)]),
            tab("w1:t3", 2, "demo", 2, vec![pane("w1:p3", AREA, false)]),
        ]);
        assert_eq!(
            place(&req(Some(plan()), true), &w),
            Placement::NewTab {
                workspace_id: "w1".into(),
                tab_label: "Demo plan".into(),
                n: 1,
                at: Some(TabAt::Before("w1:t2".into())),
                renumber: vec![("w1:t2".into(), 2), ("w1:t3".into(), 3)]
            }
        );
    }

    #[test]
    fn the_desk_and_routines_keep_a_tab_each_in_their_own_workspace() {
        let mut r = req(None, false);
        r.role = Role::Desk;
        r.workspace = Some("Desk".into());
        r.name = "desk".into();
        assert_eq!(
            place(&r, &world(vec![])),
            Placement::NewWorkspace {
                label: "Desk".into(),
                tab_label: "desk".into(),
                n: 1
            }
        );
        r.workspace = Some("herd".into());
        assert_eq!(
            place(&r, &world(vec![])),
            Placement::NewTab {
                workspace_id: "w1".into(),
                tab_label: "desk".into(),
                n: 1,
                at: None,
                renumber: vec![]
            }
        );
    }

    #[test]
    fn tab_move_indexes_follow_herdrs_insert_rule() {
        // [a, b, N]: N after a is index 1; N before a is index 0.
        assert_eq!(move_index(2, 0, true), Some(1));
        assert_eq!(move_index(2, 0, false), Some(0));
        // Already in place.
        assert_eq!(move_index(1, 0, true), None);
        assert_eq!(move_index(0, 1, false), None);
        // [N, a, b]: N after b: insert in front of position 3 (the end).
        assert_eq!(move_index(0, 2, true), Some(3));
    }

    #[test]
    fn panes_are_named_by_plan_item_ticket_and_pr() {
        let l = |role, key, ticket, pr| pane_label(role, Some("chk"), key, ticket, pr, "chk-14a");
        assert_eq!(l(Role::Planner, None, None, None), "chk · planner");
        assert_eq!(
            l(Role::Worker, Some("3b"), Some("ACME-7514"), Some(1201)),
            "PR 3b · ACME-7514 · #1201"
        );
        assert_eq!(l(Role::Worker, Some("3b"), None, None), "PR 3b");
        assert_eq!(
            l(Role::Worker, Some("3b"), Some(" "), Some(7)),
            "PR 3b · #7"
        );
        assert_eq!(
            l(Role::Reviewer, Some("3b"), None, Some(7)),
            "PR 3b · #7 · review"
        );
        assert_eq!(l(Role::Worker, None, None, None), "chk-14a");
        assert_eq!(
            pane_label(Role::Desk, None, None, None, None, "desk"),
            "desk"
        );
    }

    fn leaf(id: &str) -> LayoutNode {
        LayoutNode::Pane(LayoutPane {
            pane_id: Some(id.into()),
            ..LayoutPane::default()
        })
    }

    fn split(d: SplitDirection, ratio: f64, a: LayoutNode, b: LayoutNode) -> LayoutNode {
        LayoutNode::Split {
            direction: d,
            ratio,
            first: Box::new(a),
            second: Box::new(b),
        }
    }

    #[test]
    fn rebalance_shares_the_room_evenly_and_keeps_the_planner_at_half() {
        use SplitDirection::{Down, Right};
        // a | (b | c) at 0.5/0.5: a gets a third.
        let t = split(
            Right,
            0.5,
            leaf("a"),
            split(Right, 0.5, leaf("b"), leaf("c")),
        );
        let r = even_ratios(&t, None);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].0, Vec::<bool>::new());
        assert!((r[0].1 - 1.0 / 3.0).abs() < 1e-9);
        // The planner first keeps half.
        assert!(even_ratios(&t, Some("a")).is_empty());
        // (a / b) | c, stacked on the left: one column each side.
        let t = split(
            Right,
            0.3,
            split(Down, 0.8, leaf("a"), leaf("b")),
            leaf("c"),
        );
        let r = even_ratios(&t, None);
        assert_eq!(r, vec![(vec![], 0.5), (vec![false], 0.5)]);
    }

    #[test]
    fn tidy_arranges_the_planner_first_then_splits_then_overflows() {
        let m = |p: &str, planner| Member {
            pane: p.into(),
            planner,
        };
        let members = vec![
            m("w1:p4", false),
            m("w1:p1", true),
            m("w1:p5", false),
            m("w1:p6", false),
            m("w1:p7", false),
        ];
        let tabs = arrange(&members, AREA, &rules());
        use SplitDirection::{Down, Right};
        assert_eq!(
            tabs,
            vec![
                vec![
                    ("w1:p1".to_string(), None),
                    ("w1:p4".to_string(), Some(("w1:p1".to_string(), Right))),
                    ("w1:p5".to_string(), Some(("w1:p4".to_string(), Down))),
                ],
                vec![
                    ("w1:p6".to_string(), None),
                    ("w1:p7".to_string(), Some(("w1:p6".to_string(), Right))),
                ],
            ]
        );
    }
}
