# Repository engineering requirements

Read README.md and book/src/docs/implementation-status.md first. book/src/PLAN.md
and the contract documents in book/src/docs define the intended release;
implemented features are listed separately. Do not describe planned endpoints
as working.

Use Rust/Axum/SQLite and embedded vanilla JavaScript/CSS. Keep credentials outside
the repository and never print tokens, proofs, passwords, request headers, or SQL
bind values. Do not enable remote execution by the service.

For concurrent implementation, assign disjoint files and separate Git worktrees.
Use a separate Cargo target directory inside each worktree; concurrent builds
from different source trees must not share compiled crate metadata.
Integrate one reviewed commit at a time. Preserve other worktrees and uncommitted
changes. Use smaller subagents for bounded tasks when appropriate.

Every database mutation must obtain the SQLite writer lock before checking the
current clock, credential/session validity, generation, task ownership, and policy.
Record the effect, idempotency receipt, and event in that same transaction. Never
hold a transaction across network or process work. A retry must reuse its saved
request and key; a receipt must not imply renewed ownership. Protect native
client state against simultaneous processes and interrupted writes.

Run cargo fmt, workspace Clippy with warnings denied, and meaningful workspace
tests. For service/client changes, build the workspace and run scripts/smoke.py.
For UI changes, run node --check web/app.js and verify the running page in a
browser. For deploy/agentc changes, run `python3 -I` on each
deploy/agentc/*-test.py (none needs root); CI runs them all in *Deploy script
tests*. For documentation changes, build with the pinned mdBook version and run
the documentation link/package checks documented in the book. Edit canonical
chapters in book/src. Keep historical records consistent with verified behavior;
record current task progress, blockers, and completion in the service.

Linux validation is the default release-blocking verification for coordinator
integrations. Native Windows client coverage remains valuable and is retained in
CI, but it is not a default release-blocking required check. A project may opt
into a native Windows check when its change or release specifically needs that
assurance; its live required-check roster is authoritative for the integration.

Human changes reach `main` only as fast-forwards to commits whose required
checks are already green. Run `python3 scripts/ship.py` from a clean,
committed branch: it pushes HEAD to `ac/human/<branch>`, waits for
*Coordination checks* and *Documentation checks* to succeed on that exact
commit, then fast-forwards `main` and confirms the remote tip. Only the `push`
runs that its own push registers on `ac/human/<branch>` count; runs of the same
commit on other branches or events, or registered before the push, are ignored.
If `ac/human/<branch>` already points at the commit, its existing push runs are
judged instead. The Actions wait
has a monotonic 1,800-second overall deadline, including each `gh` query and
polling delay; `--checks-timeout SECONDS` accepts a positive, finite override.
Each query is capped at 300 seconds within that overall budget. Required
workflows must still appear within 300 seconds. Completed success
observed after a deadline cannot authorize publication. It never
force-pushes; if `main` moved, rebase and ship again.
