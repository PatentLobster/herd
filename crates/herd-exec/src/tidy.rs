//! `herd layout tidy` (`layout.tidy`, the owner's or a `local` shell's): herd's own live panes
//! regrouped once into the layout of [`crate::layout`], for what herd opened before that
//! layout (a tab per start) or what drifted from it since.
//!
//! - The panes tidy moves: those of live planners, workers and reviewers herd started and
//!   bound, holding herd's agent now ([`Herds::rows`]). The desk, routines, shells and every
//!   pane herd did not start stay where they are, and so does every tab herd did not make.
//! - Within each workspace that holds such panes, one plan's panes (or the ad hoc group's)
//!   are laid out by [`layout::arrange`]: the planner first, top-left, then the start path's
//!   splits by size, then overflow tabs "<Plan> · 2" right after. A pane never changes
//!   workspace: herdr gives a pane moved to another workspace a new id.
//! - A group already in that shape, in tabs herd made in this herdd run and herdr lifetime,
//!   stays; any other is built again: its first pane goes to a new tab with `pane.move`
//!   (destination `new_tab` in its workspace), the others into that tab next to the pane the
//!   arrangement names (destination `tab`). A tab whose last pane leaves closes in herdr by
//!   itself, so the tabs herd made for each start before go away once they are empty.
//! - Panes get their names ([`layout::pane_label`]); the tabs of a group that stayed get
//!   their labels and even shares ([`panes::rebalance`]).
//! - Each move and rename follows [`still_own`] on the pane moved and on the pane it goes next
//!   to, answered within `gate::FRESH`.
//! - Without `apply` herd sends herdr nothing but the listing `session.snapshot`: the answer
//!   is the plan.

use std::collections::{HashMap, HashSet};

use herd_protocol::act::Refusal;
use herd_protocol::{ErrorCode, Role};
use herd_store::model::Session;
use herdr_client::{PaneLayoutRect, PaneMoveDestination, PaneMoveParams};
use serde_json::{json, Value};

use crate::layout::{self, Group, Member, TabAt};
use crate::panes::{self, herds, label_of, place_tab, still_own};
use crate::ExecHandle;

/// The tab size herd assumes when herdr lists no layout for a tab (the fake's).
const AREA: PaneLayoutRect = PaneLayoutRect {
    x: 0,
    y: 0,
    width: 200,
    height: 50,
};

fn refuse(code: ErrorCode, reason: &str, message: impl Into<String>) -> Refusal {
    Refusal {
        code,
        reason: reason.to_string(),
        message: message.into(),
        stored: false,
    }
}

/// One pane tidy groups.
struct Pane {
    pane: String,
    row: Session,
    role: Role,
    group: Group,
    workspace: String,
    tab: String,
    tab_label: String,
    /// Where it is now: tab position, row, column.
    at: (usize, u32, u32),
    label: String,
    current_label: Option<String>,
}

/// Runs `layout.tidy`: the plan, and with `apply` the moves and renames.
pub(crate) async fn run(h: &ExecHandle, apply: bool) -> Result<Value, Refusal> {
    let deps = &h.inner.deps;
    if deps.herdr.readonly() {
        return Err(refuse(
            ErrorCode::Refused,
            "herdr_readonly",
            "another herd instance acts on this herdr: tidy changes nothing here",
        ));
    }
    let Some(client) = deps.herdr.client() else {
        return Err(refuse(
            ErrorCode::Unavailable,
            "herdr_unavailable",
            "herdr is not connected",
        ));
    };
    if !deps.herdr.settled() {
        return Err(refuse(
            ErrorCode::Precondition,
            "herdr_not_settled",
            "herdr connected moments ago: run it again in a few seconds",
        ));
    }
    let rules = deps
        .profile
        .borrow()
        .profile
        .as_ref()
        .map(|p| layout::Rules::from(&p.layout))
        .unwrap_or_default();
    // No start places a pane while tidy reads and moves.
    let _place = h.inner.place_lock.lock().await;
    let herds = herds(h, &client).await.map_err(|e| {
        refuse(
            ErrorCode::Unavailable,
            "herdr_error",
            format!("session.snapshot: {e}"),
        )
    })?;
    let since = herds.since;
    let mut members: Vec<Pane> = Vec::new();
    for (pane, row) in &herds.rows {
        let Some(role) = row.role.as_deref().and_then(|r| Role::parse(r).ok()) else {
            continue;
        };
        let Some(group) = herds.group(role, row.plan_id.as_deref()) else {
            continue;
        };
        let Some(info) = herds.pane(pane) else {
            continue;
        };
        let tabs = herds.tabs_of(&info.workspace_id);
        let position = tabs
            .iter()
            .position(|t| t.tab_id == info.tab_id)
            .unwrap_or(usize::MAX);
        let rect = herds
            .layout(&info.tab_id)
            .and_then(|l| l.panes.iter().find(|p| &p.pane_id == pane))
            .map(|p| p.rect)
            .unwrap_or_default();
        members.push(Pane {
            pane: pane.clone(),
            row: row.clone(),
            role,
            group,
            workspace: info.workspace_id.clone(),
            tab: info.tab_id.clone(),
            tab_label: tabs
                .get(position)
                .map(|t| t.label.clone())
                .unwrap_or_default(),
            at: (position, rect.y, rect.x),
            label: label_of(h, row, &herds.titles).await,
            current_label: info.label.clone(),
        });
    }
    members.sort_by(|a, b| a.at.cmp(&b.at).then_with(|| a.pane.cmp(&b.pane)));
    let by_pane: HashMap<&str, &Pane> = members.iter().map(|m| (m.pane.as_str(), m)).collect();
    let notes = h.tab_notes(since);
    let (mut moves, mut moved, mut renames, mut renamed) = (0usize, 0usize, 0usize, 0usize);
    let mut closed: Vec<String> = Vec::new();
    let mut closes: Vec<String> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut out_ws = Vec::new();
    for w in &herds.snap.workspaces.items {
        let ws = w.workspace_id.as_str();
        let mine: Vec<&Pane> = members.iter().filter(|m| m.workspace == ws).collect();
        if mine.is_empty() {
            continue;
        }
        let area = herds.layout(&mine[0].tab).map(|l| l.area).unwrap_or(AREA);
        let mut keys: Vec<&str> = Vec::new();
        for m in &mine {
            if !keys.contains(&m.group.key.as_str()) {
                keys.push(m.group.key.as_str());
            }
        }
        let mut rebuilt: HashSet<&str> = HashSet::new();
        let mut out_groups = Vec::new();
        for key in keys {
            let gm: Vec<&Pane> = mine
                .iter()
                .copied()
                .filter(|m| m.group.key == key)
                .collect();
            let group = gm[0].group.clone();
            let arrangement = layout::arrange(
                &gm.iter()
                    .map(|m| Member {
                        pane: m.pane.clone(),
                        planner: m.role == Role::Planner && !key.is_empty(),
                    })
                    .collect::<Vec<_>>(),
                area,
                &rules,
            );
            // The group's tabs herd made, by number.
            let mut own: Vec<(u32, &herdr_client::TabInfo)> = herds
                .tabs_of(ws)
                .into_iter()
                .filter_map(|t| {
                    notes
                        .get(&t.tab_id)
                        .filter(|n| n.workspace == ws && n.group.as_deref() == Some(key))
                        .map(|n| (n.n, t))
                })
                .collect();
            own.sort_by_key(|(n, _)| *n);
            let in_place = own.len() == arrangement.len()
                && own
                    .iter()
                    .zip(&arrangement)
                    .enumerate()
                    .all(|(i, ((n, t), want))| {
                        let Some(l) = herds.layout(&t.tab_id) else {
                            return false;
                        };
                        let mut have: Vec<&str> =
                            l.panes.iter().map(|p| p.pane_id.as_str()).collect();
                        let mut need: Vec<&str> = want.iter().map(|(p, _)| p.as_str()).collect();
                        have.sort_unstable();
                        need.sort_unstable();
                        let top_left = l.panes.iter().any(|p| {
                            p.pane_id == want[0].0 && p.rect.x == l.area.x && p.rect.y == l.area.y
                        });
                        *n == i as u32 + 1 && have == need && top_left
                    });
            if !in_place {
                rebuilt.insert(key);
                moves += gm.len();
            }
            let tabs_json: Vec<Value> = arrangement
                .iter()
                .enumerate()
                .map(|(i, tab)| {
                    json!({
                        "label": group.tab_label(i as u32 + 1),
                        "panes": tab.iter().map(|(p, split)| {
                            let m = by_pane[p.as_str()];
                            json!({
                                "pane": p,
                                "session": m.row.id,
                                "name": m.row.name,
                                "role": m.role.as_str(),
                                "label": m.label,
                                "from": m.tab_label,
                                "split": split.as_ref().map(|(t, d)| {
                                    json!({ "pane": t, "direction": d.as_str() })
                                }),
                            })
                        }).collect::<Vec<_>>(),
                    })
                })
                .collect();
            out_groups.push(json!({
                "plan": (!key.is_empty()).then_some(key),
                "label": group.label,
                "in_place": in_place,
                "tabs": tabs_json,
            }));
            if !apply {
                continue;
            }
            if in_place {
                for (i, (_, t)) in own.iter().enumerate() {
                    let want = group.tab_label(i as u32 + 1);
                    if t.label != want {
                        let _ = client.tab_rename(&t.tab_id, &want).await;
                    }
                    panes::rebalance(h, &client, &t.tab_id).await;
                }
                continue;
            }
            // Built again: each tab's first pane to a new tab, the rest into it.
            let mut made: Vec<String> = Vec::new();
            for (i, tab) in arrangement.iter().enumerate() {
                let n = i as u32 + 1;
                let mut into: Option<String> = None;
                for (pane, split) in tab {
                    let m = by_pane[pane.as_str()];
                    if let Err(why) = still_own(h, &client, &m.row, None).await {
                        errors.push(format!("{pane} not moved: {why}"));
                        if split.is_none() {
                            break;
                        }
                        continue;
                    }
                    let dest = match (split, &into) {
                        (None, _) => PaneMoveDestination::NewTab {
                            workspace_id: Some(ws.to_string()),
                            label: Some(group.tab_label(n)),
                        },
                        (Some((target, d)), Some(t)) => {
                            let next_to = by_pane[target.as_str()];
                            if let Err(why) = still_own(h, &client, &next_to.row, Some(t)).await {
                                errors.push(format!("{pane} not moved next to {target}: {why}"));
                                continue;
                            }
                            PaneMoveDestination::Tab {
                                tab_id: t.clone(),
                                target_pane_id: Some(target.clone()),
                                split: d.clone(),
                                ratio: None,
                            }
                        }
                        (Some(_), None) => {
                            errors.push(format!("{pane} not moved: its tab was not made"));
                            continue;
                        }
                    };
                    let r = client
                        .pane_move(&PaneMoveParams {
                            pane_id: pane.clone(),
                            destination: dest,
                            focus: false,
                        })
                        .await;
                    match r {
                        Ok(r) if r.changed => {
                            moved += 1;
                            if let Some(c) = &r.closed_tab_id {
                                h.forget_tab(c);
                                closed.push(c.clone());
                            }
                            if !r.pane.pane_id.is_empty() && r.pane.pane_id != *pane {
                                errors.push(format!(
                                    "herdr gave pane {pane} the id {} when it moved",
                                    r.pane.pane_id
                                ));
                            }
                            if split.is_none() {
                                let t = r
                                    .created_tab
                                    .as_ref()
                                    .map(|t| t.tab_id.clone())
                                    .unwrap_or_else(|| r.pane.tab_id.clone());
                                h.note_own_tab(&t, since, ws, Some(key.to_string()), n);
                                if let Some(prev) = made.last() {
                                    place_tab(&client, ws, &t, &TabAt::After(prev.clone())).await;
                                }
                                made.push(t.clone());
                                into = Some(t);
                            }
                        }
                        Ok(r) => {
                            errors.push(format!(
                                "herdr did not move {pane} ({})",
                                r.reason.map(|x| x.to_string()).unwrap_or_default()
                            ));
                            if split.is_none() {
                                break;
                            }
                        }
                        Err(e) => {
                            errors.push(format!("pane.move {pane}: {e}"));
                            if split.is_none() {
                                break;
                            }
                        }
                    }
                }
            }
        }
        // Tabs whose every pane moves to a group's new tabs close as they empty.
        for t in herds.tabs_of(ws) {
            let Some(l) = herds.layout(&t.tab_id) else {
                continue;
            };
            let empties = !l.panes.is_empty()
                && l.panes.iter().all(|p| {
                    by_pane
                        .get(p.pane_id.as_str())
                        .is_some_and(|m| rebuilt.contains(m.group.key.as_str()))
                });
            if empties {
                closes.push(t.label.clone());
            }
        }
        let left: Vec<&str> = herds
            .snap
            .panes
            .items
            .iter()
            .filter(|p| p.workspace_id == ws && !by_pane.contains_key(p.pane_id.as_str()))
            .map(|p| p.pane_id.as_str())
            .collect();
        out_ws.push(json!({
            "workspace": ws,
            "label": w.label,
            "groups": out_groups,
            "left_alone": left,
        }));
    }
    // Names last: a pane keeps its name when it moves.
    for m in &members {
        if m.current_label.as_deref() == Some(m.label.as_str()) {
            continue;
        }
        renames += 1;
        if !apply {
            continue;
        }
        match still_own(h, &client, &m.row, None).await {
            Ok(_) => match client.pane_rename(&m.pane, Some(&m.label)).await {
                Ok(_) => renamed += 1,
                Err(e) => errors.push(format!("pane.rename {}: {e}", m.pane)),
            },
            Err(why) => errors.push(format!("{} not renamed: {why}", m.pane)),
        }
    }
    Ok(json!({
        "applied": apply,
        "workspaces": out_ws,
        "moves": moves,
        "moved": moved,
        "renames": renames,
        "renamed": renamed,
        "closes": closes,
        "closed": closed,
        "errors": errors,
    }))
}
