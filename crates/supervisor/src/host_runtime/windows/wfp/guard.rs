//! The runner's own check of the launch network policy (step 8e). The
//! installer puts the policy into the filter engine; a runner told to ask
//! for it reads it back before it prepares a launch and again before it
//! starts one, and does neither unless the whole policy is there. Whatever
//! goes wrong, the policy removed, damaged, unreadable or the engine not
//! answering, is a refusal: no failure lets a launch begin without it.
use super::Engine;
use super::policy::{Policy, State};
use crate::windows_installer::network_policy::Spec;

/// The policy a runner asks for, if it asks for one.
#[derive(Debug, Default)]
pub struct Guard(Option<Policy>);

/// The launch network policy is not in the filter engine as it was
/// installed. The text says what was found.
#[derive(Debug)]
pub struct PolicyNotInPlace(pub String);

impl std::fmt::Display for PolicyNotInPlace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "network_policy_not_in_place: the launch network policy is not in place ({}); the \
             runner prepares and starts \
             nothing without it; run `windows-host install` to put it back",
            self.0
        )
    }
}

impl std::error::Error for PolicyNotInPlace {}

impl Guard {
    /// A guard that asks for the policy `spec`; `None` asks for none, as
    /// in development and in tests.
    pub fn new(spec: Option<Spec>) -> Self {
        Self(spec.map(Policy::of))
    }

    /// Refuses unless the engine holds the whole policy now. Each call
    /// opens a session of its own, so a filter engine that was restarted
    /// is read as it is.
    pub fn check(&self) -> Result<(), PolicyNotInPlace> {
        let Some(policy) = &self.0 else {
            return Ok(());
        };
        let state = Engine::open(false).and_then(|engine| policy.state(&engine));
        let found = match state {
            Ok(State::Present) => return Ok(()),
            Ok(State::Absent) => "the filter engine holds none of it".to_owned(),
            Ok(State::Damaged(faults)) => faults.join("; "),
            Err(error) => format!("it could not be read: {error:#}"),
        };
        Err(PolicyNotInPlace(found))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_guard_that_asks_for_no_policy_refuses_nothing() {
        assert!(Guard::new(None).check().is_ok());
        assert!(Guard::default().check().is_ok());
    }

    /// Reads the engine and changes nothing: the keys are new, so the
    /// engine holds nothing under them.
    #[test]
    fn a_policy_the_engine_does_not_hold_is_refused() {
        use crate::windows_installer::network_policy::Keys;
        let spec = Spec::new(Keys::fresh(), &["S-1-5-80-1-2".to_owned()]).unwrap();
        let refused = Guard::new(Some(spec)).check().unwrap_err();
        assert!(refused.0.contains("holds none of it"), "{refused}");
    }

    #[test]
    fn the_refusal_says_what_was_found_and_what_to_run() {
        let text = PolicyNotInPlace("no connect v4 filter".into()).to_string();
        assert!(text.contains("no connect v4 filter") && text.contains("windows-host install"));
    }
}
