//! The probe mode's answerer of launch coordinator calls (step 8c).
//!
//! In probe mode the supervisor holds no coordinator credential and claims
//! no attempt, yet its launch-calls pipe answers the round's launches, so
//! that the whole route (a launch's own coordinator pipe, its runner's
//! forward and the supervisor's pipe) is shown on the installed host. The
//! round holds each launch here from its `prepare` until it is ended
//! ([`ProbeCalls::hold`], [`ProbeCalls::forget`]). A call is refused as the
//! judge refuses one ([`launch_calls::gate`]): a launch not held, a role
//! that is not the launch's, a reviewer's checkpoint. Any other is
//! answered at once, without a coordinator: a task read with a fixed probe
//! task naming the launch, a checkpoint with a fixed acknowledgement.
use crate::service::coordinator::launch_calls::{
    self, Answer, Answerer, Forward, Refusal, Request, Role,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// What the round holds for one launch: its role and its task's name.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Held {
    role: Role,
    task: String,
}

/// The probe round's launches, by launch id, and the answerer of their
/// calls.
#[derive(Debug, Default)]
pub struct ProbeCalls {
    held: Mutex<BTreeMap<String, Held>>,
}

impl ProbeCalls {
    /// Holds `launch` in `role`, working on the probe task `task`, so its
    /// calls are answered.
    pub fn hold(&self, launch: &str, role: Role, task: &str) {
        let held = Held {
            role,
            task: task.to_owned(),
        };
        self.held().insert(launch.to_owned(), held);
    }

    /// Forgets `launch`, so its calls are refused `not_held` from now on.
    pub fn forget(&self, launch: &str) {
        self.held().remove(launch);
    }

    /// The record, even if a thread panicked while holding it: each change
    /// to it is a single insert or remove.
    fn held(&self) -> MutexGuard<'_, BTreeMap<String, Held>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Answerer for ProbeCalls {
    /// Refuses in [`launch_calls::gate`]'s order; otherwise answers the
    /// task read with the probe task and the checkpoint with an
    /// acknowledgement. A checkpoint summary the judge would refuse is
    /// refused here too.
    fn answer(&self, forward: &Forward) -> Answer {
        let held = self.held().get(&forward.launch).cloned();
        if let Some(refusal) = launch_calls::gate(held.as_ref().map(|h| h.role), forward) {
            return Answer::refused(refusal);
        }
        let Some(held) = held else {
            return Answer::refused(Refusal::NotHeld);
        };
        match &forward.request {
            Request::Task {} => Answer::Data(json!({"probe": true, "launch": forward.launch,
                                                   "role": held.role, "task": held.task})),
            Request::Checkpoint { summary } if launch_calls::summary_fits(summary) => {
                Answer::Data(json!({"probe": true, "checkpointed": forward.launch}))
            }
            Request::Checkpoint { .. } => Answer::refused(Refusal::BadRequest),
            // A probe launch has no clone and publishes nothing.
            Request::Submit { .. } => Answer::refused(Refusal::NoCandidate),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A forward of `request` from `launch` in `role`.
    fn forward(launch: &str, role: Role, request: Request) -> Forward {
        Forward {
            launch: launch.into(),
            role,
            request,
        }
    }

    /// A checkpoint saying `summary`.
    fn checkpoint(summary: &str) -> Request {
        Request::Checkpoint {
            summary: summary.into(),
        }
    }

    /// Calls holding `i1` as an implementer and `r1` as a reviewer.
    fn holding() -> ProbeCalls {
        let calls = ProbeCalls::default();
        calls.hold("i1", Role::Implementer, "probe-impl-1");
        calls.hold("r1", Role::Reviewer, "probe-rev-1");
        calls
    }

    #[test]
    fn a_held_launch_reads_a_probe_task_naming_it_and_an_implementer_checkpoints() {
        let calls = holding();
        let task = calls.answer(&forward("r1", Role::Reviewer, Request::Task {}));
        let wanted =
            json!({"probe": true, "launch": "r1", "role": "reviewer", "task": "probe-rev-1"});
        assert_eq!(task, Answer::Data(wanted));
        let saved = calls.answer(&forward("i1", Role::Implementer, checkpoint("done")));
        assert_eq!(
            saved,
            Answer::Data(json!({"probe": true, "checkpointed": "i1"}))
        );
    }

    #[test]
    fn the_judges_refusals_hold_in_its_order() {
        let calls = holding();
        let refusal = |launch, role, request| calls.answer(&forward(launch, role, request));
        let refused = |answer: Answer| answer.refusal();
        let unknown = refusal("x", Role::Reviewer, checkpoint("s"));
        assert_eq!(refused(unknown), Some(Refusal::NotHeld));
        let other_role = refusal("i1", Role::Reviewer, checkpoint("s"));
        assert_eq!(refused(other_role), Some(Refusal::WrongRole));
        let reviewer_change = refusal("r1", Role::Reviewer, checkpoint("s"));
        assert_eq!(refused(reviewer_change), Some(Refusal::ReadOnly));
        let empty = refusal("i1", Role::Implementer, checkpoint(""));
        assert_eq!(refused(empty), Some(Refusal::BadRequest));
    }

    #[test]
    fn a_forgotten_launch_is_refused_not_held() {
        let calls = holding();
        calls.forget("i1");
        let answer = calls.answer(&forward("i1", Role::Implementer, Request::Task {}));
        assert_eq!(answer.refusal(), Some(Refusal::NotHeld));
        let other = calls.answer(&forward("r1", Role::Reviewer, Request::Task {}));
        assert_eq!(other.refusal(), None, "only i1 is forgotten");
    }
}
