//! A request the coordinator CLI saved and never saw answered.
//!
//! The CLI writes a change to its session's file before it sends it, and
//! forgets it once the service has answered. A run that is ended at its
//! limit, or whose answer is lost, therefore leaves its request there, and
//! the CLI refuses every other change of that session with [`LOCAL_EXIT`]
//! until `retry` has sent the saved one again under its own key. A release
//! after the next start says something else than the one that was cut off, so
//! without that step it could never get through.
use super::{Api, Cli, CliOutput, CoordinatorWork, LOCAL_EXIT, LOST_EXIT, session};
use crate::run_loop::Launch;
use crate::run_loop::lease::Lease;
use crate::service::interrupt::Limit;
use anyhow::Result;
use serde_json::json;

impl<A: Api, C: Cli> CoordinatorWork<A, C> {
    /// Runs `args`, a change about `launch`'s attempt, within `limit`. When
    /// the CLI refuses it by itself, an earlier request of the session may be
    /// in the way: that one is sent first, then `args` once more.
    pub(super) fn change(
        &self,
        limit: &Limit,
        launch: &Launch,
        lease: &Lease,
        args: &[String],
        input: &[u8],
    ) -> Result<CliOutput> {
        let run = || (self.cli).run_within(limit, &session(launch), args, input);
        let first = run()?;
        if first.code != Some(LOCAL_EXIT) || !self.settle_pending(limit, launch, lease)? {
            return Ok(first);
        }
        run()
    }

    /// Sends the request that `launch`'s session still holds, and says
    /// whether another may follow. It may not when the CLI got no final
    /// answer, since it then still holds that request. Exit code
    /// [`LOCAL_EXIT`] says either that nothing was held or that the service
    /// refused the request for good; the session is free after both. What
    /// came of it is recorded.
    fn settle_pending(&self, limit: &Limit, launch: &Launch, lease: &Lease) -> Result<bool> {
        let retry = ["retry".to_owned()];
        let output = (self.cli).run_within(limit, &session(launch), &retry, b"")?;
        let settled = !matches!(output.code, None | Some(LOST_EXIT));
        let fields = json!({"ok": settled, "exit": output.code});
        self.record("settle_pending", launch, lease, fields)?;
        Ok(settled)
    }
}
