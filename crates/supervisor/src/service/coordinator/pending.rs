//! A request the coordinator CLI saved and never saw answered.
//!
//! The CLI writes a change to its session's file before it sends it, and
//! forgets it once the service has answered. A run that is ended at its
//! limit, or whose answer is lost, therefore leaves its request there, and
//! the CLI refuses every other change of that session with exit 2
//! until `retry` has sent the saved one again under its own key. A release
//! after the next start says something else than the one that was cut off, so
//! without that step it could never get through.
use super::{Api, Cli, CliOutput, CoordinatorWork, session};
use crate::run_loop::lease::Lease;
use crate::run_loop::{Launch, unanswered};
use crate::service::interrupt::Limit;
use anyhow::Result;
use serde_json::json;

/// Runs `args`, a change made in `session`, through `cli` within `limit`,
/// sending an earlier request that is in the way first
/// ([`unanswered::change`]). `note` is told what sending that one came to.
pub(super) fn change(
    cli: &impl Cli,
    limit: &Limit,
    session: &str,
    args: &[String],
    input: &[u8],
    note: impl FnOnce(bool, Option<i32>) -> Result<()>,
) -> Result<CliOutput> {
    let run = || cli.run_within(limit, session, args, input);
    let retry = || cli.run_within(limit, session, &["retry".to_owned()], b"");
    unanswered::change(|output: &CliOutput| output.code, run, retry, note)
}

impl<A: Api, C: Cli> CoordinatorWork<A, C> {
    /// Makes a change about `launch`'s attempt ([`change`]) and records
    /// when an earlier request had to be sent first.
    pub(super) fn change(
        &self,
        limit: &Limit,
        launch: &Launch,
        lease: &Lease,
        args: &[String],
        input: &[u8],
    ) -> Result<CliOutput> {
        let note = |ok: bool, exit: Option<i32>| {
            let fields = json!({"ok": ok, "exit": exit});
            self.record("settle_pending", launch, lease, fields)
        };
        change(&self.cli, limit, &session(launch), args, input, note)
    }
}
