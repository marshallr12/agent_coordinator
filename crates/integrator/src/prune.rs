//! Pruning of result branches. R is pushed to `<result_branch_prefix><id>` so
//! the required checks run on it; nothing reads the branch afterwards (checks
//! and receipts are found by commit). Once R is contained in the target tip
//! the branch has served its purpose and is deleted. The same pass sweeps
//! branches earlier runs left behind, so a crash between publishing and
//! deleting leaves nothing permanent. A branch whose commit is not contained
//! (failed checks, superseded, withdrawn, or still in flight) holds the only
//! reference to its commits and is never deleted here.
use crate::checks::ChecksSource;
use crate::git;
use crate::integrate::Integrator;
use crate::service::Target;

impl<C: ChecksSource> Integrator<C> {
    /// Deletes every result branch of `target`'s repository whose commit is
    /// an ancestor of the freshly observed, settled tip `x` (already fetched
    /// into the mirror). Each deletion carries an expected-OID lease and is
    /// confirmed by reading the remote again. Failures are logged and never
    /// hold the target: the next pass tries again. Returns the pruned refs.
    pub(crate) fn prune_result_branches(
        &self,
        target: &Target,
        x: &str,
        targets: &[Target],
    ) -> Vec<String> {
        let prefix = &self.config.result_branch_prefix;
        // An empty or non-directory prefix could match the target itself or
        // unrelated branches; nothing is pruned then.
        if !self.config.prune_result_branches || !prefix.ends_with('/') {
            return Vec::new();
        }
        let url = &target.repository_url;
        let mirror = git::mirror_dir(&self.config.state_dir, url);
        let full_prefix = format!("refs/heads/{prefix}");
        let refs = match git::remote_refs_under(&mirror, url, &full_prefix) {
            Ok(refs) => refs,
            Err(error) => {
                eprintln!("agentc-integrator: result branches of {url} not listed: {error:#}");
                return Vec::new();
            }
        };
        let is_target = |name: &str| {
            let same = |t: &&Target| t.repository_url == *url;
            let branch = |t: &Target| format!("refs/heads/{}", t.target_branch) == name;
            targets.iter().filter(same).any(branch)
        };
        let mut pruned = Vec::new();
        for (sha, name) in refs.iter().filter(|(_, name)| !is_target(name)) {
            match prune_one(&mirror, url, (sha, name), x) {
                Ok(true) => {
                    eprintln!("agentc-integrator: pruned landed result branch {name} at {sha}");
                    pruned.push(name.clone());
                }
                Ok(false) => {}
                Err(error) => {
                    eprintln!("agentc-integrator: result branch {name} not pruned: {error:#}");
                }
            }
        }
        pruned
    }
}

/// Deletes `name` (at `sha`) when `sha` is contained in `x`; false when it
/// is not, or when its commit cannot be examined.
fn prune_one(
    mirror: &std::path::Path,
    url: &str,
    (sha, name): (&str, &str),
    x: &str,
) -> anyhow::Result<bool> {
    if !git::has_commit(mirror, sha)? {
        git::fetch(mirror, &[name.to_owned()])?;
        if !git::has_commit(mirror, sha)? {
            return Ok(false);
        }
    }
    if !git::is_ancestor(mirror, sha, x)? {
        return Ok(false);
    }
    git::delete_with_lease(mirror, url, name, sha)?;
    Ok(true)
}
