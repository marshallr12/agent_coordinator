//! The report of declared input paths that do not exist at a target's tip.
//! The service has no repository tree read, so a mistyped path in a check's
//! `inputs` (which would compare equal to a missing path in
//! [`crate::exempt`]) can only be noticed here, from the mirror. Each cycle,
//! after the targets are watched, every watched target's declared inputs are
//! looked up at its tip X; the absent ones are posted when the (target,
//! roster revision, X, absent set) differs from this process's last post. The
//! report is advisory: the Required checks dialog warns from it, and nothing
//! about an exemption or a landing depends on it.
use crate::checks::ChecksSource;
use crate::git;
use crate::integrate::Integrator;
use crate::roster::declared_inputs;
use crate::service::{InputObservation, MissingInputs, Queue, ServiceRoster, Target};
use crate::watch::Watched;
use anyhow::Result;
use std::path::Path;

impl<C: ChecksSource> Integrator<C> {
    /// Posts the absent declared inputs of every watched target whose
    /// observation changed. A target that cannot be read is logged and
    /// skipped; a failure to reach the service aborts the cycle.
    pub(crate) async fn observe_inputs(
        &mut self,
        project: &str,
        queue: &Queue,
        watched: &Watched,
    ) -> Result<()> {
        if declared_checks(&queue.roster).is_empty() {
            return Ok(());
        }
        for target in queue.all_targets() {
            let Some(x) = watched.tip(&target.key()) else {
                continue;
            };
            let observation = match self.absent_inputs(&target, &x, &queue.roster) {
                Ok(observation) => observation,
                Err(error) => {
                    eprintln!(
                        "agentc-integrator: {project}: input paths of {}: {error:#}",
                        target.key()
                    );
                    continue;
                }
            };
            let fingerprint = serde_json::to_string(&observation.checks)?
                + &format!("@{}@{}", observation.roster_revision, observation.x);
            if self.state.input_post(&target.key()) == Some(fingerprint.as_str()) {
                continue;
            }
            match self
                .service
                .record_input_observation(project, &observation)
                .await?
            {
                Ok(_) => self.state.record_input_post(&target.key(), fingerprint),
                Err(refusal) => eprintln!(
                    "agentc-integrator: {project}: input observation of {} refused ({})",
                    target.key(),
                    refusal.code
                ),
            }
        }
        Ok(())
    }

    /// The declared input paths of each roster check that are absent at `x`.
    fn absent_inputs(
        &self,
        target: &Target,
        x: &str,
        roster: &ServiceRoster,
    ) -> Result<InputObservation> {
        let mirror = git::mirror_dir(&self.config.state_dir, &target.repository_url);
        let checks = declared_checks(roster)
            .into_iter()
            .map(|(identity, inputs)| {
                Ok(MissingInputs {
                    missing: absent_at(&mirror, x, &inputs)?,
                    identity,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(InputObservation {
            repository_url: target.repository_url.clone(),
            target_branch: target.target_branch.clone(),
            x: x.to_owned(),
            roster_revision: roster.revision,
            checks,
        })
    }
}

/// The roster's checks that declare valid input paths, with those paths.
fn declared_checks(roster: &ServiceRoster) -> Vec<(String, Vec<String>)> {
    let identities = roster
        .required_checks
        .iter()
        .filter_map(|check| check["identity"].as_str());
    identities
        .filter_map(|identity| {
            let inputs = declared_inputs(roster, identity);
            (!inputs.is_empty()).then(|| (identity.to_owned(), inputs))
        })
        .collect()
}

/// The paths of `inputs` that have no blob at `x`. A revision the mirror
/// cannot read is an error, never "absent".
fn absent_at(mirror: &Path, x: &str, inputs: &[String]) -> Result<Vec<String>> {
    git::text(mirror, ["rev-parse", "--verify", &format!("{x}^{{tree}}")])?;
    let mut absent = Vec::new();
    for path in inputs {
        if git::blob_at(mirror, x, path)?.is_none() {
            absent.push(path.clone());
        }
    }
    Ok(absent)
}
