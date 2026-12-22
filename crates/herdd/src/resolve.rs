//! Session references (cli.md section 1): a session is named by its herd session id, its
//! herdr agent name, or its pane id. herdd turns each into a session id before a kind runs,
//! in one place.
//!
//! - An id names its row, whatever the row is: the kind's own checks refuse an unmanaged or
//!   restored row (`not_allowed`), as before. The one exception is theirs too: `pane.focus`
//!   from the owner may focus such a row's pane.
//! - A pane herd did not start is never a session reference, for anyone: the owner names it
//!   with `pane.focus {pane}`, which does not pass through here.
//! - A name resolves only to a row herd started and bound itself ([`View::bound_by_herd`]:
//!   a role, and a binding that is not restored), `live` or `lost`. The owner's agent with
//!   the name of herd's worker has an unmanaged row and never resolves.
//! - A pane resolves only to a `live` row herd bound whose binding is current (the rule of
//!   `gate::binding_current`): herdr settled outside its reconnect grace, or the row bound
//!   in the herdr lifetime that answers (since the connection, or to a terminal herdr has
//!   listed since). herdr reuses pane ids after a restart, so within the grace a row bound
//!   before the connection may hold an id of an earlier lifetime; a row bound before a herdd
//!   restart with the same herdr resolves as soon as herdr lists its terminal again. The
//!   executor still confirms the agent in the pane (`gate::same_agent`) before it acts.
//!
//! Anything else is `not_found`; two rows for one reference are `precondition`
//! (`ambiguous`).

use std::collections::BTreeSet;
use std::sync::Arc;

use herd_protocol::{ids, ErrorBody, ErrorCode, Ms, SessionState};
use herd_store::model::{Session, SessionFilter};
use herd_store::View;

fn not_found(r: &str) -> ErrorBody {
    ErrorBody::new(
        ErrorCode::NotFound,
        format!("no session herd started is named {r} or runs in pane {r}"),
    )
    .detail("session", r)
}

fn one(r: &str, found: Vec<Session>) -> Option<Result<String, ErrorBody>> {
    match found.len() {
        0 => None,
        1 => Some(Ok(found[0].id.clone())),
        _ => Some(Err(ErrorBody::new(
            ErrorCode::Precondition,
            format!(
                "{r} names {} sessions; name one by its id: {}",
                found.len(),
                found
                    .iter()
                    .map(|s| s.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )
        .detail("reason", "ambiguous")
        .detail("session", r))),
    }
}

/// The herdr connection as the resolver needs it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Lifetime {
    /// When the current herdr connection began; None while herdr is not connected.
    pub(crate) since: Option<Ms>,
    /// herdr is connected outside its reconnect grace.
    pub(crate) settled: bool,
    /// The terminal ids herdr has listed since herdd connected.
    pub(crate) terminals: Arc<BTreeSet<String>>,
}

impl Lifetime {
    /// The row is bound in the herdr lifetime that answers: since herdd connected, or to a
    /// terminal herdr has listed since (herdr never gives a terminal id out again).
    pub(crate) fn bound_in(&self, s: &Session) -> bool {
        let Some(since) = self.since else {
            return false;
        };
        s.bound_at.is_some_and(|b| b >= since)
            || s.terminal_id
                .as_ref()
                .is_some_and(|t| self.terminals.contains(t))
    }
}

/// The session id `r` names, with herdr's connection as `herdr` says.
pub(crate) fn session_ref(view: &View<'_>, r: &str, herdr: &Lifetime) -> Result<String, ErrorBody> {
    let Lifetime { since, settled, .. } = *herdr;
    let store = |e: herd_store::Error| crate::wire::store_error(e);
    if ids::session_id(r).is_ok() {
        return match view.session(r).map_err(store)? {
            Some(s) => Ok(s.id),
            None => Err(
                ErrorBody::new(ErrorCode::NotFound, format!("no session {r}")).detail("session", r),
            ),
        };
    }
    let rows = view
        .sessions(&SessionFilter {
            states: vec![SessionState::Live, SessionState::Lost],
            ..SessionFilter::default()
        })
        .map_err(store)?;
    let mut by_name = Vec::new();
    let mut by_pane = Vec::new();
    for s in rows {
        if s.role.is_none() || !view.bound_by_herd(&s.id).map_err(store)? {
            continue;
        }
        if s.name.as_deref() == Some(r) {
            by_name.push(s);
        } else if s.state == SessionState::Live
            && s.pane_id.as_deref() == Some(r)
            && since.is_some()
            && (settled || herdr.bound_in(&s))
        {
            by_pane.push(s);
        }
    }
    if let Some(r2) = one(r, by_name) {
        return r2;
    }
    one(r, by_pane).unwrap_or_else(|| Err(not_found(r)))
}

#[cfg(test)]
mod tests {
    use super::{session_ref, Lifetime};
    use herd_protocol::{ErrorCode, Role};
    use herd_store::model::{NewSession, Origin, SessionEnd};
    use herd_store::{OpenOptions, Store};

    /// herd's worker `demo-a` live in `w1:p1` (bound at `bound`), an unmanaged agent of the
    /// owner's named `mine` in `w1:p2`, a restored planner `demo-planner` in `w1:p3`.
    fn store() -> (Store, tempfile_dir::Dir, String, String, String) {
        let dir = herd_testkit::test_dir();
        let (store, _) = Store::open(OpenOptions::new(
            dir.path().join("herd.db"),
            "7f3a9c21",
            "example",
        ))
        .unwrap();
        let ids = store
            .write(Origin::herdd(), |tx| {
                let mut w = NewSession::new("claude", Some(Role::Worker));
                w.name = Some("demo-a".into());
                let w = tx.create_session(w)?;
                tx.bind_session(&w.id, "t1", "w1:p1", false)?;
                let mut u = NewSession::new("claude", None);
                u.name = Some("mine".into());
                let u = tx.create_session(u)?;
                tx.bind_session(&u.id, "t2", "w1:p2", false)?;
                let mut p = NewSession::new("claude", Some(Role::Planner));
                p.name = Some("demo-planner".into());
                let p = tx.create_session(p)?;
                tx.bind_session(&p.id, "t3", "w1:p3", false)?;
                tx.end_session(&p.id, SessionEnd::Lost, "test")?;
                tx.bind_session(&p.id, "t4", "w1:p3", true)?;
                Ok::<_, herd_store::Error>((w.id, u.id, p.id))
            })
            .wait()
            .unwrap();
        (store, Box::new(dir), ids.0, ids.1, ids.2)
    }

    mod tempfile_dir {
        pub type Dir = Box<dyn std::any::Any + Send>;
    }

    fn resolve(store: &Store, r: &str, since: Option<i64>) -> Result<String, ErrorCode> {
        resolve_settled(store, r, since, false)
    }

    fn resolve_settled(
        store: &Store,
        r: &str,
        since: Option<i64>,
        settled: bool,
    ) -> Result<String, ErrorCode> {
        let r = r.to_string();
        store
            .read(move |v| {
                Ok::<_, herd_store::Error>(session_ref(
                    v,
                    &r,
                    &Lifetime {
                        since,
                        settled,
                        ..Lifetime::default()
                    },
                ))
            })
            .wait()
            .unwrap()
            .map_err(|e| e.code)
    }

    #[test]
    fn an_id_a_name_and_a_pane_of_herds_own_row_resolve() {
        let (store, _dir, w, u, p) = store();
        assert_eq!(resolve(&store, &w, None), Ok(w.clone()));
        // An id names its row whatever it is: the kind's own check refuses it.
        assert_eq!(resolve(&store, &u, None), Ok(u.clone()));
        assert_eq!(resolve(&store, &p, None), Ok(p.clone()));
        assert_eq!(resolve(&store, "demo-a", None), Ok(w.clone()));
        assert_eq!(resolve(&store, "w1:p1", Some(0)), Ok(w.clone()));
        // Within the reconnect grace a pane resolves only to a row bound in the herdr
        // lifetime that answers.
        assert_eq!(
            resolve(&store, "w1:p1", Some(i64::MAX)),
            Err(ErrorCode::NotFound)
        );
        assert_eq!(resolve(&store, "w1:p1", None), Err(ErrorCode::NotFound));
        // After a herdd restart with the same herdr (the row bound before this connection),
        // the pane resolves once herdr is settled outside the grace; never while herdr is
        // not connected.
        assert_eq!(
            resolve_settled(&store, "w1:p1", Some(i64::MAX), true),
            Ok(w.clone())
        );
        assert_eq!(
            resolve_settled(&store, "w1:p1", None, true),
            Err(ErrorCode::NotFound)
        );
        // The owner's and the restored panes stay out, settled or not.
        assert_eq!(
            resolve_settled(&store, "w1:p2", Some(i64::MAX), true),
            Err(ErrorCode::NotFound)
        );
        assert_eq!(
            resolve_settled(&store, "w1:p3", Some(i64::MAX), true),
            Err(ErrorCode::NotFound)
        );
    }

    #[test]
    fn a_pane_resolves_within_the_grace_once_herdr_lists_the_rows_terminal() {
        let (store, _dir, w, ..) = store();
        let with = |terminals: &[&str]| {
            let lifetime = Lifetime {
                since: Some(i64::MAX),
                settled: false,
                terminals: std::sync::Arc::new(terminals.iter().map(|t| t.to_string()).collect()),
            };
            store
                .read(move |v| Ok::<_, herd_store::Error>(session_ref(v, "w1:p1", &lifetime)))
                .wait()
                .unwrap()
                .map_err(|e| e.code)
        };
        // After a herdd restart, within the grace: the row was bound before this connection.
        // herdr lists its terminal: the same terminal in the same herdr, so the pane resolves.
        assert_eq!(with(&["t1"]), Ok(w));
        // herdr lists only other terminals (a herdr restart gave the pane a new one): it does
        // not.
        assert_eq!(with(&["t9"]), Err(ErrorCode::NotFound));
        // The owner's pane never resolves, whatever herdr lists.
        let lifetime = Lifetime {
            since: Some(i64::MAX),
            settled: true,
            terminals: std::sync::Arc::new(["t2".to_string()].into_iter().collect()),
        };
        let owners = store
            .read(move |v| Ok::<_, herd_store::Error>(session_ref(v, "w1:p2", &lifetime)))
            .wait()
            .unwrap()
            .map_err(|e| e.code);
        assert_eq!(owners, Err(ErrorCode::NotFound));
    }

    #[test]
    fn unmanaged_and_restored_rows_never_resolve_by_name_or_pane() {
        let (store, _dir, ..) = store();
        // The owner's agent `mine`, and its pane.
        assert_eq!(resolve(&store, "mine", Some(0)), Err(ErrorCode::NotFound));
        assert_eq!(resolve(&store, "w1:p2", Some(0)), Err(ErrorCode::NotFound));
        // herd's planner row, re-bound to an agent herd did not start.
        assert_eq!(
            resolve(&store, "demo-planner", Some(0)),
            Err(ErrorCode::NotFound)
        );
        assert_eq!(resolve(&store, "w1:p3", Some(0)), Err(ErrorCode::NotFound));
        assert_eq!(
            resolve(&store, "s_00000000000000000000000000", None),
            Err(ErrorCode::NotFound)
        );
    }

    #[test]
    fn two_rows_with_one_name_are_ambiguous() {
        let (store, _dir, w, ..) = store();
        // herd's worker lost, and a second row of herd's with the same name, live.
        store
            .write(Origin::herdd(), move |tx| {
                tx.end_session(&w, SessionEnd::Lost, "test")?;
                let mut x = NewSession::new("claude", Some(Role::Worker));
                x.name = Some("demo-a".into());
                let x = tx.create_session(x)?;
                tx.bind_session(&x.id, "t9", "w1:p9", false).map(drop)
            })
            .wait()
            .unwrap();
        assert_eq!(
            resolve(&store, "demo-a", Some(0)),
            Err(ErrorCode::Precondition)
        );
    }
}
