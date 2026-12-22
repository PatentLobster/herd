//! Who may submit which kind for which subject: the one home of the rights rules of wire.md
//! section 8 ("who may submit") and data.md section 4 ("who may write an item").
//!
//! Pure: the caller's facts are resolved first (its role, whether the subject is its own
//! item, whether it plans the subject's plan) by the crate that reads the store. herd-exec
//! asks for the act kinds, herdd for the record kinds.

use herd_protocol::{ActorKind, CommandKind, Role};

/// The caller, as far as rights need it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Who {
    /// The derived actor kind.
    pub actor: ActorKind,
    /// The calling session's role (actor `session`; `None` for an unmanaged row).
    pub role: Option<Role>,
    /// The subject item is the calling session's own item.
    pub own_item: bool,
    /// The calling session is the planner of the subject's plan.
    pub plans_it: bool,
}

/// The kinds the supervisor may file on shift (profile.md section 6): start the ready item
/// herd would start, stop a session, hold an item Lit, restart a session, and nudge a worker
/// to carry on or about its failed CI. None of them loosens anything and each is bound by the
/// owner's level for its kind. A hold and a stop can be undone from the board. Never a merge,
/// an approval, a level, a lane, a light switched on, a record, or text of its own in a pane:
/// a nudge types the profile's template.
pub const SUPERVISOR_KINDS: [CommandKind; 6] = [
    CommandKind::DispatchNext,
    CommandKind::SessionClose,
    CommandKind::LitForce,
    CommandKind::SessionRestart,
    CommandKind::NudgeContinue,
    CommandKind::NudgeCi,
];

/// May `who` submit `kind` for its subject? Owner-confirmed records (data.md section 4) are
/// a separate rule: this answers only whether the caller may send the kind at all.
pub fn may(kind: CommandKind, who: &Who) -> bool {
    use CommandKind as K;
    match who.actor {
        ActorKind::Owner | ActorKind::Herdd => true,
        // wire.md section 8: a rule starts role routine (the act check refuses any other
        // role) and runs its own command (`rule.exec`); `pr_session.start` is the profile's
        // own one-shot example (profile.md section 6), so a rule may file it too. Nothing
        // else.
        ActorKind::Rule => matches!(kind, K::SessionStart | K::PrSessionStart | K::RuleExec),
        // profile.md section 6, "The supervisor": on call it files nothing; on shift it files
        // the few kinds of [`SUPERVISOR_KINDS`], through the same level checks as anyone.
        ActorKind::Supervisor => SUPERVISOR_KINDS.contains(&kind),
        // wire.md section 8: `pane.reply` and `pane.answer` are the owner's on the web only,
        // as are moving, swapping and resizing panes; `session.wake` and the
        // nudges are herdd's and the owner's. So is `dispatch.next`: it starts a worker at
        // its own level, without the `click` ceiling a `local` caller's `session.start` has.
        // `review.start` likewise starts a reviewer at its own level; a shell asks with
        // `pr_session.start`. `item.close` is the owner's bookkeeping: on the web or from the
        // owner's shell. `close.done` and `worktree.remove` are herd's own clean-up, and the
        // owner's.
        ActorKind::Local => !matches!(
            kind,
            K::DispatchNext
                | K::ReviewStart
                | K::CloseDone
                | K::WorktreeRemove
                | K::ItemReopen
                | K::PaneReply
                | K::PaneAnswer
                | K::PaneMove
                | K::PaneSwap
                | K::PaneResize
                | K::SessionWake
                | K::NudgeCi
                | K::NudgeConflict
                | K::NudgeComments
                | K::NudgeContinue
                | K::NudgeReport
                | K::MessagePost
                | K::RuleExec
        ),
        ActorKind::Session => {
            let worker_own = who.role == Some(Role::Worker) && who.own_item;
            let reviewer_own = who.role == Some(Role::Reviewer) && who.own_item;
            let planner = who.role == Some(Role::Planner) && who.plans_it;
            match kind {
                K::SessionStart | K::SessionClose | K::PrSessionStart => planner,
                K::ItemCreate | K::ItemReopen => planner,
                // data.md section 4: only the owner closes an item, never a session.
                K::ItemClose => false,
                K::ItemSet => worker_own || planner,
                K::ItemMilestone => worker_own,
                K::ItemReport => worker_own || reviewer_own,
                K::ItemVerdict => reviewer_own || planner,
                K::PlanRegister | K::SessionFinish | K::PolicyPause | K::PolicyResume => true,
                // Inside its own plan only: herdd checks the target's plan.
                K::MessagePost => who.role.is_some(),
                _ => false,
            }
        }
    }
}

/// The plan of an item id (`plan/key`), or `None` for a malformed id.
pub fn plan_of_item(item: &str) -> Option<&str> {
    herd_protocol::ids::item_id(item).ok().map(|(plan, _)| plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(role: Role, own_item: bool, plans_it: bool) -> Who {
        Who {
            actor: ActorKind::Session,
            role: Some(role),
            own_item,
            plans_it,
        }
    }

    #[test]
    fn the_table_of_data_md_section_4() {
        use CommandKind as K;
        let worker = session(Role::Worker, true, false);
        let other_worker = session(Role::Worker, false, false);
        let planner = session(Role::Planner, false, true);
        let foreign_planner = session(Role::Planner, false, false);
        let reviewer = session(Role::Reviewer, true, false);
        // The item's worker: item.set, milestones and reports, for its own item only.
        for k in [K::ItemSet, K::ItemMilestone, K::ItemReport] {
            assert!(may(k, &worker), "{k}");
            assert!(!may(k, &other_worker), "{k}");
        }
        assert!(!may(K::ItemCreate, &worker));
        assert!(!may(K::SessionStart, &worker));
        assert!(!may(K::SessionClose, &worker));
        // The planner: create, set, reopen, verdict; no milestones or reports.
        for k in [K::ItemCreate, K::ItemSet, K::ItemReopen, K::ItemVerdict] {
            assert!(may(k, &planner), "{k}");
            assert!(!may(k, &foreign_planner), "{k}");
        }
        assert!(!may(K::ItemMilestone, &planner));
        assert!(!may(K::ItemReport, &planner));
        assert!(may(K::SessionStart, &planner) && may(K::SessionClose, &planner));
        assert!(!may(K::SessionStart, &foreign_planner));
        // A reviewer: verdict and report for its item only.
        assert!(may(K::ItemVerdict, &reviewer) && may(K::ItemReport, &reviewer));
        assert!(!may(K::ItemSet, &reviewer) && !may(K::ItemMilestone, &reviewer));
        // A verdict, from nobody else: a reviewer started for another item, a worker of
        // another item (or of this one), a planner of another plan.
        let other_reviewer = session(Role::Reviewer, false, false);
        for who in [&other_reviewer, &other_worker, &worker, &foreign_planner] {
            assert!(!may(K::ItemVerdict, who), "{who:?}");
        }
        // An unmanaged session (no role) may write nothing.
        let unmanaged = Who {
            actor: ActorKind::Session,
            role: None,
            own_item: true,
            plans_it: true,
        };
        assert!(!may(K::ItemSet, &unmanaged) && !may(K::SessionStart, &unmanaged));
        // local: create, set, report, milestones and close; not reopen.
        let local = Who {
            actor: ActorKind::Local,
            role: None,
            own_item: false,
            plans_it: false,
        };
        for k in [
            K::ItemCreate,
            K::ItemSet,
            K::ItemReport,
            K::ItemMilestone,
            K::ItemClose,
        ] {
            assert!(may(k, &local), "{k}");
        }
        assert!(!may(K::ItemReopen, &local));
        // Closing an item is the owner's alone: on the web or from a shell. No session of any
        // role or subject sends it, not even the plan's planner or the item's own worker.
        for role in [
            Role::Planner,
            Role::Worker,
            Role::Reviewer,
            Role::Desk,
            Role::Routine,
        ] {
            for (own, plans) in [(false, false), (true, true)] {
                assert!(!may(K::ItemClose, &session(role, own, plans)), "{role:?}");
            }
        }
        // The owner's own acts on a pane, and herdd's typing kinds, are not local's.
        for k in [
            K::PaneReply,
            K::PaneAnswer,
            K::SessionWake,
            K::NudgeContinue,
        ] {
            assert!(!may(k, &local), "{k}");
            assert!(!may(k, &worker), "{k}");
        }
        assert!(may(K::PaneFocus, &local) && may(K::SessionRestart, &local));
        // `dispatch.next` is herdd's and the owner's alone: from anyone else it would be a
        // start without the `click` ceiling of `session.start`.
        let herdd = Who {
            actor: ActorKind::Herdd,
            ..local
        };
        assert!(may(K::DispatchNext, &herdd));
        for who in [&local, &planner, &foreign_planner, &worker, &reviewer] {
            assert!(!may(K::DispatchNext, who), "{who:?}");
        }
        // herd's own clean-up after a merge is herdd's and the owner's: a session closes no
        // other session that way, and nothing but them removes a worktree.
        for k in [K::CloseDone, K::WorktreeRemove] {
            assert!(may(k, &herdd), "{k}");
            for who in [&local, &planner, &worker, &reviewer, &unmanaged] {
                assert!(!may(k, who), "{k} {who:?}");
            }
        }
        // So is `review.start`: anyone else starts a reviewer with `pr_session.start`, at
        // that kind's level.
        assert!(may(K::ReviewStart, &herdd));
        for who in [&local, &planner, &foreign_planner, &worker, &reviewer] {
            assert!(!may(K::ReviewStart, who), "{who:?}");
        }
        assert!(!may(K::PaneFocus, &worker) && !may(K::SessionRestart, &planner));
        // No session sends `pane.focus` at all, whatever its role or subject (the owner's
        // focus of a pane herd did not start is the owner's and `local`'s only).
        for role in [
            Role::Planner,
            Role::Worker,
            Role::Reviewer,
            Role::Desk,
            Role::Routine,
        ] {
            for (own, plans) in [(false, false), (true, true)] {
                assert!(!may(K::PaneFocus, &session(role, own, plans)), "{role:?}");
            }
        }
        assert!(!may(K::PaneFocus, &unmanaged));
        // Moving, swapping and resizing panes: the owner's alone. Not `local`, not a
        // session of any role or subject, not one with no role, not a rule.
        let rule = Who {
            actor: ActorKind::Rule,
            ..local
        };
        let owner = Who {
            actor: ActorKind::Owner,
            ..local
        };
        for k in [K::PaneMove, K::PaneSwap, K::PaneResize] {
            assert!(may(k, &owner), "{k}");
            assert!(!may(k, &local), "{k}");
            assert!(!may(k, &rule), "{k}");
            assert!(!may(k, &unmanaged), "{k}");
            for role in [
                Role::Planner,
                Role::Worker,
                Role::Reviewer,
                Role::Desk,
                Role::Routine,
            ] {
                for (own, plans) in [(false, false), (true, true)] {
                    assert!(!may(k, &session(role, own, plans)), "{k} {role:?}");
                }
            }
        }
        // A managed session may post a message (inside its plan, checked by herdd).
        assert!(may(K::MessagePost, &worker) && !may(K::MessagePost, &unmanaged));
        // A rule starts routines (the act check holds it to role routine), files PR sessions
        // and runs its own command; nothing else.
        assert!(may(K::SessionStart, &rule) && may(K::RuleExec, &rule));
        assert!(may(K::PrSessionStart, &rule));
        assert!(!may(K::DispatchNext, &rule) && !may(K::ReviewStart, &rule));
        for k in [
            K::ItemSet,
            K::SessionClose,
            K::PaneFocus,
            K::PaneReply,
            K::SessionWake,
            K::NudgeCi,
            K::MessagePost,
            K::ItemCreate,
        ] {
            assert!(!may(k, &rule), "{k}");
        }
        assert!(!may(K::RuleExec, &local) && !may(K::RuleExec, &worker));
        // The supervisor: its six kinds and nothing else. Never a merge, a level, a lane,
        // a light switched on, an approval of any kind, a record, a pane.
        let supervisor = Who {
            actor: ActorKind::Supervisor,
            ..local
        };
        for k in SUPERVISOR_KINDS {
            assert!(may(k, &supervisor), "{k}");
        }
        for k in CommandKind::ALL {
            assert_eq!(may(*k, &supervisor), SUPERVISOR_KINDS.contains(k), "{k}");
        }
        for k in [
            K::PrMerge,
            K::Merge,
            K::Ack,
            K::GrantCreate,
            K::PolicyResume,
            K::LaneSwitch,
            K::LitClear,
            K::SupervisorMode,
            K::SessionStart,
            K::PaneReply,
            K::ItemSet,
            K::SessionWake,
            K::NudgeComments,
            K::PrSessionStart,
        ] {
            assert!(!may(k, &supervisor), "{k}");
        }
    }

    #[test]
    fn plan_of_an_item_id() {
        assert_eq!(plan_of_item("demo/3b"), Some("demo"));
        assert_eq!(plan_of_item("nope"), None);
    }
}
