//! Thin agent lifecycle commands: `revise`, `unblock`, `cancel`, `unpark`, `archive`, `restore`
//! and `delete`. Each maps to one
//! service mutation and uses the shared durable mutation journal, so an interrupted
//! call is retried with the same idempotency key.

use crate::{ContextData, Failure, IdKind, mutate, mutate_method, resolve_id, validate_segment};
use clap::Args;
use coordinator_client::HttpMethod;
use serde_json::{Value, json};

/// Revise (reopen) a task's current submission with a reason code and evidence.
#[derive(Args)]
pub(crate) struct ReviseArgs {
    /// Task ID, or a unique prefix of at least 8 characters.
    #[arg(long)]
    task: String,
    /// The current submission ID, or a unique prefix of at least 8 characters.
    #[arg(long)]
    submission: String,
    /// conflict, check_failed, candidate_missing, requirements_changed or author_withdraw.
    #[arg(long)]
    reason_code: String,
    /// Human-readable reason recorded with the reopen.
    #[arg(long)]
    reason: String,
    /// Evidence for the reason code (required for conflict and check_failed).
    #[arg(long)]
    evidence: Option<String>,
}

/// Act on a task at an exact revision with a recorded rationale.
#[derive(Args)]
pub(crate) struct LifecycleArgs {
    /// Task ID, or a unique prefix of at least 8 characters.
    #[arg(long)]
    task: String,
    /// The task revision this action applies to.
    #[arg(long)]
    expected_revision: i64,
    #[arg(long)]
    reason: String,
}

/// Cancel a task, optionally naming the task that replaces it.
#[derive(Args)]
pub(crate) struct CancelArgs {
    #[command(flatten)]
    lifecycle: LifecycleArgs,
    /// Task that replaces the canceled one (e.g. a wrong-kind task); an ID or unique prefix.
    #[arg(long)]
    replacement: Option<String>,
}

/// Mark a task human-delivered, or clear the mark.
#[derive(Args)]
pub(crate) struct HumanDeliveryArgs {
    #[command(flatten)]
    lifecycle: LifecycleArgs,
    /// Clear the mark so supervisors may claim the task again (human only).
    #[arg(long)]
    clear: bool,
}

/// Release a task the revise limit parked, so agents may claim it again.
#[derive(Args)]
pub(crate) struct UnparkArgs {
    /// Task ID, or a unique prefix of at least 8 characters.
    #[arg(long)]
    task: String,
    #[arg(long)]
    reason: String,
}

/// POST `workflow/reopen` with the agent revise reason.
pub(crate) async fn revise(
    cli: &crate::Cli,
    context: &ContextData,
    args: &ReviseArgs,
) -> Result<Value, Failure> {
    let task = resolve_id(cli, context, IdKind::Task, &args.task).await?;
    let submission = resolve_id(cli, context, IdKind::Submission, &args.submission).await?;
    let path = task_path(context, &task, "workflow/reopen")?;
    let body = json!({"submission_id":submission,"reason":args.reason,
        "reason_code":args.reason_code,"evidence":args.evidence});
    mutate(cli, context, &path, body, true).await
}

/// POST `unblock` for a blocked task.
pub(crate) async fn unblock(
    cli: &crate::Cli,
    context: &ContextData,
    args: &LifecycleArgs,
) -> Result<Value, Failure> {
    let task = resolve_id(cli, context, IdKind::Task, &args.task).await?;
    let path = task_path(context, &task, "unblock")?;
    let body = json!({"expected_revision":args.expected_revision,"reason":args.reason});
    mutate(cli, context, &path, body, true).await
}

/// POST `cancel`, recording an optional replacement task.
pub(crate) async fn cancel(
    cli: &crate::Cli,
    context: &ContextData,
    args: &CancelArgs,
) -> Result<Value, Failure> {
    let task = resolve_id(cli, context, IdKind::Task, &args.lifecycle.task).await?;
    let path = task_path(context, &task, "cancel")?;
    let mut body = lifecycle_body(&args.lifecycle);
    if let Some(replacement) = &args.replacement {
        let replacement = resolve_id(cli, context, IdKind::Task, replacement).await?;
        validate_segment("replacement", &replacement).map_err(Failure::invalid)?;
        body["replacement_task_id"] = json!(replacement);
    }
    mutate(cli, context, &path, body, true).await
}

/// POST `human-delivery`, marking the task or (with `--clear`) clearing the mark.
pub(crate) async fn human_delivery(
    cli: &crate::Cli,
    context: &ContextData,
    args: &HumanDeliveryArgs,
) -> Result<Value, Failure> {
    let task = resolve_id(cli, context, IdKind::Task, &args.lifecycle.task).await?;
    let path = task_path(context, &task, "human-delivery")?;
    let mut body = lifecycle_body(&args.lifecycle);
    body["human_delivered"] = json!(!args.clear);
    mutate(cli, context, &path, body, true).await
}

/// POST `unpark`, releasing a parked task to agents (human only).
pub(crate) async fn unpark(
    cli: &crate::Cli,
    context: &ContextData,
    args: &UnparkArgs,
) -> Result<Value, Failure> {
    let task = resolve_id(cli, context, IdKind::Task, &args.task).await?;
    let path = task_path(context, &task, "unpark")?;
    mutate(cli, context, &path, json!({"reason":args.reason}), true).await
}

/// POST `archive`, hiding the task from the queue while keeping its records.
pub(crate) async fn archive(
    cli: &crate::Cli,
    context: &ContextData,
    args: &LifecycleArgs,
) -> Result<Value, Failure> {
    let task = resolve_id(cli, context, IdKind::Task, &args.task).await?;
    let path = task_path(context, &task, "archive")?;
    mutate(cli, context, &path, lifecycle_body(args), true).await
}

/// POST `restore`, returning an archived task to the queue.
pub(crate) async fn restore(
    cli: &crate::Cli,
    context: &ContextData,
    args: &LifecycleArgs,
) -> Result<Value, Failure> {
    let task = resolve_id(cli, context, IdKind::Task, &args.task).await?;
    let path = task_path(context, &task, "restore")?;
    mutate(cli, context, &path, lifecycle_body(args), true).await
}

/// DELETE the task itself; the service refuses tasks that have history.
pub(crate) async fn delete(
    cli: &crate::Cli,
    context: &ContextData,
    args: &LifecycleArgs,
) -> Result<Value, Failure> {
    let task = resolve_id(cli, context, IdKind::Task, &args.task).await?;
    let path = task_path(context, &task, "")?;
    mutate_method(
        cli,
        context,
        HttpMethod::Delete,
        &path,
        lifecycle_body(args),
        true,
    )
    .await
}

fn lifecycle_body(args: &LifecycleArgs) -> Value {
    json!({"expected_revision":args.expected_revision,"reason":args.reason})
}

/// One-line guidance for a lifecycle refusal code the service can return.
pub(crate) fn refusal_hint(code: &str) -> Option<&'static str> {
    Some(match code {
        "task_revision_changed" => {
            "the task changed; run `tasks show` and retry with its current revision"
        }
        "task_attempt_protected" => {
            "a live attempt owns the task; release or resolve the attempt first"
        }
        "task_workflow_protected" => {
            "review or integration work holds this task; `cancel` closes work that is only queued (its refusal says whether work is claimed, needs recovery or may be published), other actions need it resolved first"
        }
        "task_archived" => "the task is archived; run `restore` before any other action",
        "task_lifecycle_invalid" => "the task's lifecycle state does not permit this action",
        "task_history_protected" => {
            "the task has attempts, dependencies or workflow links and cannot be deleted; archive it instead"
        }
        "human_delivery_required" => {
            "a human delivers this task; claim it from an interactive CLI session or the manager, or leave it for its owner"
        }
        "task_not_parked" => {
            "the revise limit does not park this task now; run `tasks show` to see its preconditions"
        }
        "revert_author_conflict" => {
            "you contributed to the change this revert undoes, or share a launch with a contributor; an independent agent or a human must cancel or archive it"
        }
        _ => return None,
    })
}

/// Build `/api/v1/projects/{project}/tasks/{task}[/{action}]` after validating the id.
fn task_path(context: &ContextData, task: &str, action: &str) -> Result<String, Failure> {
    validate_segment("task", task).map_err(Failure::invalid)?;
    let mut path = format!(
        "/api/v1/projects/{}/tasks/{task}",
        context.binding.project_id
    );
    if !action.is_empty() {
        path.push('/');
        path.push_str(action);
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use crate::Cli;
    use clap::Parser;
    use serde_json::json;

    /// Parse a command line, reporting only whether clap accepted it.
    fn parses(args: &[&str]) -> bool {
        Cli::try_parse_from(std::iter::once("agent-coordinator").chain(args.iter().copied()))
            .is_ok()
    }

    #[test]
    fn revise_requires_task_submission_code_and_reason() {
        assert!(parses(&[
            "revise",
            "--task",
            "t",
            "--submission",
            "s",
            "--reason-code",
            "conflict",
            "--reason",
            "r",
            "--evidence",
            "CONFLICT a.rs"
        ]));
        assert!(!parses(&[
            "revise",
            "--task",
            "t",
            "--submission",
            "s",
            "--reason",
            "r"
        ]));
    }

    #[test]
    fn unpark_requires_a_task_and_a_reason() {
        assert!(parses(&[
            "unpark",
            "--task",
            "t",
            "--reason",
            "looked at it"
        ]));
        assert!(!parses(&["unpark", "--task", "t"]));
        assert!(!parses(&["unpark", "--reason", "r"]));
    }

    #[test]
    fn unblock_and_cancel_require_an_exact_revision() {
        assert!(parses(&[
            "unblock",
            "--task",
            "t",
            "--expected-revision",
            "3",
            "--reason",
            "resource exists"
        ]));
        assert!(parses(&[
            "cancel",
            "--task",
            "t",
            "--expected-revision",
            "3",
            "--reason",
            "wrong kind",
            "--replacement",
            "u"
        ]));
        assert!(!parses(&[
            "cancel",
            "--task",
            "t",
            "--reason",
            "wrong kind"
        ]));
    }

    #[test]
    fn archive_restore_delete_require_an_exact_revision_and_reason() {
        for action in ["archive", "restore", "delete"] {
            assert!(parses(&[
                action,
                "--task",
                "t",
                "--expected-revision",
                "3",
                "--reason",
                "cleanup"
            ]));
            assert!(!parses(&[action, "--task", "t", "--reason", "cleanup"]));
            assert!(!parses(&[
                action,
                "--task",
                "t",
                "--expected-revision",
                "3"
            ]));
            assert!(!parses(&[
                action,
                "--task",
                "t",
                "--expected-revision",
                "3",
                "--reason",
                "cleanup",
                "--replacement",
                "u"
            ]));
        }
    }

    #[test]
    fn task_commands_take_a_positional_id_or_id_but_not_both() {
        for command in [
            &["tasks", "show"][..],
            &["tasks", "history", "--kind", "events"][..],
            &["tasks", "edit", "--input", "-"][..],
        ] {
            let with = |extra: &[&str]| {
                let mut args = command.to_vec();
                args.extend_from_slice(extra);
                parses(&args)
            };
            assert!(with(&["e6685dbf"]), "{command:?}");
            assert!(with(&["--id", "e6685dbf"]), "{command:?}");
            assert!(!with(&["e6685dbf", "--id", "e6685dbf"]), "{command:?}");
            assert!(!with(&[]), "{command:?}");
        }
    }

    #[test]
    fn help_names_the_origin_rule() {
        use clap::CommandFactory;
        for action in ["cancel", "archive", "restore", "delete"] {
            let help = Cli::command()
                .find_subcommand_mut(action)
                .unwrap()
                .render_long_help()
                .to_string();
            for needle in ["origin", "`agent`", "`service`", "human"] {
                assert!(
                    help.contains(needle),
                    "{action} help lacks {needle}: {help}"
                );
            }
        }
    }

    #[test]
    fn every_lifecycle_refusal_code_has_a_hint() {
        for code in [
            "task_revision_changed",
            "task_attempt_protected",
            "task_workflow_protected",
            "task_archived",
            "task_lifecycle_invalid",
            "task_history_protected",
            "revert_author_conflict",
            "human_delivery_required",
        ] {
            assert!(super::refusal_hint(code).is_some(), "{code}");
        }
        assert!(super::refusal_hint("record_not_found").is_none());
    }

    #[test]
    fn task_summary_shows_the_origin() {
        let lines = crate::task_summary(&json!({"id":"t","title":"T","origin":"service",
            "lifecycle":"open","work_status":"ready","revision":4}));
        assert!(lines.contains(&"Origin: service".to_owned()), "{lines:?}");
    }

    #[test]
    fn task_summary_shows_the_human_delivery_mark() {
        let marked = crate::task_summary(&json!({"id":"t","title":"T","origin":"human",
            "lifecycle":"open","work_status":"ready","revision":4,"human_delivered":true}));
        assert!(
            marked.iter().any(|l| l.starts_with("Human-delivered")),
            "{marked:?}"
        );
        let plain = crate::task_summary(&json!({"id":"t","title":"T","origin":"human",
            "lifecycle":"open","work_status":"ready","revision":4,"human_delivered":false}));
        assert!(
            !plain.iter().any(|l| l.starts_with("Human-delivered")),
            "{plain:?}"
        );
    }

    /// Tests that drive the real commands and mutation journal against a loopback
    /// stand-in for the service, which answers an agent session as the service does.
    mod service {
        use crate::{Cli, ContextData, Failure, config, retry, state};
        use clap::Parser;
        use coordinator_client::{CoordinatorClient, SessionAuth};
        use serde_json::{Value, json};
        use sha2::{Digest, Sha256};
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Debug)]
        struct Seen {
            method: String,
            path: String,
            key: String,
            body: Value,
        }

        struct Fixture {
            _state: tempfile::TempDir,
            cli_args: Vec<String>,
            origin: String,
            seen: Arc<Mutex<Vec<Seen>>>,
            flaky: Arc<AtomicBool>,
        }

        const ORIGINS: [&str; 3] = ["agent", "service", "human"];
        const CASES: [&str; 8] = [
            "ok", "stale", "attempt", "workflow", "archived", "invalid", "history", "author",
        ];

        /// The UUID of the fixture's task with this origin and case: two leading
        /// digits pick the origin and the case, so the service can answer by id.
        fn task_id(origin: &str, case: &str) -> String {
            let origin = ORIGINS.iter().position(|o| *o == origin).unwrap() + 1;
            let case = CASES.iter().position(|c| *c == case).unwrap();
            format!("{origin}{case}000000-0000-4000-8000-000000000000")
        }

        fn candidate(id: &str, title: &str) -> Value {
            json!({"id":id,"title":title,"state":"open","archived":false})
        }

        /// The service's `id-lookup` answer: `aaaaaaaa` names one task, `bbbbbbbb`
        /// two, `cccccccc` ten of more, and anything else none.
        fn lookup(query: &str) -> (u16, Value) {
            let prefix = query.split("prefix=").nth(1).unwrap_or_default();
            if prefix.len() < 8 {
                return (
                    400,
                    json!({"error":{"code":"invalid_request","message":"prefix is too short"}}),
                );
            }
            let (matches, truncated) = match &prefix[..8] {
                "aaaaaaaa" => (vec![candidate(&task_id("agent", "ok"), "Only")], false),
                "bbbbbbbb" => (
                    vec![
                        candidate("bbbbbbbb-0000-4000-8000-000000000001", "First"),
                        candidate("bbbbbbbb-0000-4000-8000-000000000002", "Second"),
                    ],
                    false,
                ),
                "cccccccc" => (
                    (0..10)
                        .map(|n| candidate(&format!("cccccccc-0000-4000-8000-{n:012}"), "Many"))
                        .collect(),
                    true,
                ),
                _ => (Vec::new(), false),
            };
            (
                200,
                json!({"data":{"kind":"task","prefix":prefix,"matches":matches,"truncated":truncated}}),
            )
        }

        /// The service's answer for a task id built by `task_id`.
        fn answer(method: &str, path: &str) -> (u16, Value) {
            if let Some((_, query)) = path.split_once("/id-lookup?") {
                return lookup(query);
            }
            let id = path
                .rsplit('/')
                .find(|segment| segment.contains('-'))
                .unwrap_or_default();
            let digit = |at: usize| id.as_bytes().get(at).map_or(0, |d| usize::from(d - b'0'));
            let origin = ORIGINS[digit(0) - 1];
            let case = CASES[digit(1)];
            let action = match method {
                "DELETE" => "delete",
                _ => path.rsplit('/').next().unwrap_or_default(),
            };
            let error = |status: u16, code: &str, details: Value| {
                (
                    status,
                    json!({"error":{"code":code,"message":"refused","details":details,
                        "next_actions":[],"retryable":false}}),
                )
            };
            // An agent session on a human-origin task has no delegation here.
            if origin == "human" {
                return error(
                    403,
                    "forbidden",
                    json!({"required_actor":"human","gate":format!("task_{action}")}),
                );
            }
            match case {
                "stale" => error(409, "task_revision_changed", json!({})),
                "attempt" => error(409, "task_attempt_protected", json!({})),
                "workflow" => error(409, "task_workflow_protected", json!({})),
                "archived" => error(409, "task_archived", json!({})),
                "invalid" => error(409, "task_lifecycle_invalid", json!({})),
                "history" => error(409, "task_history_protected", json!({})),
                "author" => error(409, "revert_author_conflict", json!({})),
                _ => (
                    200,
                    json!({"data":{"id":id,"deleted":action == "delete",
                        "archived":action == "archive"}}),
                ),
            }
        }

        fn serve(mut stream: TcpStream, seen: &Mutex<Vec<Seen>>, flaky: &AtomicBool) {
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            let (head, mut body) = loop {
                let n = stream.read(&mut chunk).unwrap();
                raw.extend_from_slice(&chunk[..n]);
                if let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    break (
                        String::from_utf8_lossy(&raw[..end]).into_owned(),
                        raw[end + 4..].to_vec(),
                    );
                }
                assert!(n > 0, "request ended before its headers");
            };
            let mut lines = head.lines();
            let mut request = lines.next().unwrap().split(' ');
            let (method, path) = (request.next().unwrap(), request.next().unwrap());
            let header = |name: &str| {
                lines
                    .clone()
                    .filter_map(|line| line.split_once(": "))
                    .find(|(k, _)| k.eq_ignore_ascii_case(name))
                    .map(|(_, v)| v.to_owned())
                    .unwrap_or_default()
            };
            let length: usize = header("content-length").parse().unwrap_or(0);
            while body.len() < length {
                let n = stream.read(&mut chunk).unwrap();
                assert!(n > 0, "request ended before its body");
                body.extend_from_slice(&chunk[..n]);
            }
            seen.lock().unwrap().push(Seen {
                method: method.into(),
                path: path.into(),
                key: header("idempotency-key"),
                body: serde_json::from_slice(&body).unwrap_or(Value::Null),
            });
            let (status, value) =
                if !path.contains("/id-lookup?") && flaky.swap(false, Ordering::SeqCst) {
                    (
                        503,
                        json!({"error":{"code":"unavailable","message":"later"}}),
                    )
                } else {
                    answer(method, path)
                };
            let mut value = value;
            value["request_id"] = json!("request");
            value["server_time"] = json!("2026-01-01T00:00:00.000Z");
            let payload = value.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
        }

        fn fixture() -> (Fixture, ContextData) {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let origin = format!("http://{}", listener.local_addr().unwrap());
            let seen = Arc::new(Mutex::new(Vec::new()));
            let flaky = Arc::new(AtomicBool::new(false));
            let (thread_seen, thread_flaky) = (seen.clone(), flaky.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    serve(stream, &thread_seen, &thread_flaky);
                }
            });
            let directory = tempfile::tempdir().unwrap();
            let context = ContextData {
                binding_path: "binding.toml".into(),
                binding: config::RepositoryBinding {
                    service_url: origin.clone(),
                    project_id: "project".into(),
                    project_name: None,
                },
                origin: origin.clone(),
                client: CoordinatorClient::new(&origin, "fixture-token", true).unwrap(),
                credential_digest: hex::encode(Sha256::digest(b"fixture-token")),
            };
            let path =
                state::path_for(Some(directory.path()), &origin, "project", "local").unwrap();
            let saved = state::SessionState::new(
                origin.clone(),
                "project".into(),
                "local".into(),
                context.credential_digest.clone(),
                SessionAuth {
                    id: "session-id".into(),
                    proof: "fixture-proof".into(),
                },
                "machine".into(),
                "harness".into(),
                vec!["code".into()],
            );
            state::save(&path, &saved).unwrap();
            let cli_args = vec![
                "agent-coordinator".into(),
                "--session".into(),
                "local".into(),
                "--state-dir".into(),
                directory.path().to_str().unwrap().into(),
            ];
            (
                Fixture {
                    _state: directory,
                    cli_args,
                    origin,
                    seen,
                    flaky,
                },
                context,
            )
        }

        impl Fixture {
            fn cli(&self, extra: &[&str]) -> Cli {
                Cli::try_parse_from(
                    self.cli_args
                        .iter()
                        .map(String::as_str)
                        .chain(extra.iter().copied()),
                )
                .unwrap()
            }

            async fn act(
                &self,
                context: &ContextData,
                action: &str,
                task: &str,
            ) -> Result<Value, Failure> {
                let cli = self.cli(&[
                    action,
                    "--task",
                    task,
                    "--expected-revision",
                    "2",
                    "--reason",
                    "Cleaning up.",
                ]);
                match &cli.command {
                    crate::Command::Cancel(args) => super::super::cancel(&cli, context, args).await,
                    crate::Command::Archive(args) => {
                        super::super::archive(&cli, context, args).await
                    }
                    crate::Command::Restore(args) => {
                        super::super::restore(&cli, context, args).await
                    }
                    crate::Command::Delete(args) => super::super::delete(&cli, context, args).await,
                    _ => unreachable!(),
                }
            }
        }

        #[tokio::test]
        async fn agent_sessions_succeed_on_agent_and_service_tasks() {
            let (f, context) = fixture();
            for action in ["cancel", "archive", "restore", "delete"] {
                for origin in ["agent", "service"] {
                    let task = task_id(origin, "ok");
                    let value = f.act(&context, action, &task).await.unwrap();
                    assert_eq!(value["data"]["id"], task);
                    let seen = f.seen.lock().unwrap().last().cloned().unwrap();
                    let (method, path) = if action == "delete" {
                        ("DELETE", format!("/api/v1/projects/project/tasks/{task}"))
                    } else {
                        (
                            "POST",
                            format!("/api/v1/projects/project/tasks/{task}/{action}"),
                        )
                    };
                    assert_eq!((seen.method.as_str(), seen.path), (method, path));
                    assert_eq!(
                        seen.body,
                        json!({"expected_revision":2,"reason":"Cleaning up."})
                    );
                    assert!(!seen.key.is_empty());
                }
            }
            assert!(f.origin.starts_with("http://127.0.0.1:"));
        }

        #[tokio::test]
        async fn a_human_task_is_a_human_gate_for_every_action() {
            let (f, context) = fixture();
            for action in ["cancel", "archive", "restore", "delete"] {
                let failure = f
                    .act(&context, action, &task_id("human", "ok"))
                    .await
                    .unwrap_err();
                assert_eq!(failure.exit, 4, "{action}");
                let error = &failure.output["error"];
                assert_eq!(error["details"]["required_actor"], "human");
                assert_eq!(error["details"]["gate"], format!("task_{action}"));
            }
        }

        #[tokio::test]
        async fn each_refusal_code_surfaces_on_agent_and_service_tasks() {
            let (f, context) = fixture();
            for (case, code) in [
                ("stale", "task_revision_changed"),
                ("attempt", "task_attempt_protected"),
                ("workflow", "task_workflow_protected"),
                ("archived", "task_archived"),
                ("invalid", "task_lifecycle_invalid"),
                ("history", "task_history_protected"),
                ("author", "revert_author_conflict"),
            ] {
                for origin in ["agent", "service"] {
                    for action in ["cancel", "archive", "restore", "delete"] {
                        let failure = f
                            .act(&context, action, &task_id(origin, case))
                            .await
                            .unwrap_err();
                        assert_eq!(failure.exit, 5, "{action} {origin} {case}");
                        assert_eq!(failure.output["error"]["code"], code);
                        assert!(super::super::refusal_hint(code).is_some());
                    }
                }
            }
        }

        #[tokio::test]
        async fn retry_replays_a_failed_lifecycle_action_with_the_same_key() {
            let (f, context) = fixture();
            for action in ["archive", "restore", "delete"] {
                f.seen.lock().unwrap().clear();
                f.flaky.store(true, Ordering::SeqCst);
                let failure = f
                    .act(&context, action, &task_id("agent", "ok"))
                    .await
                    .unwrap_err();
                assert_eq!(failure.exit, 7, "{action}");
                let cli = f.cli(&["retry"]);
                let value = retry(&cli, &context).await.unwrap();
                assert_eq!(value["data"]["id"], task_id("agent", "ok"));
                let seen = f.seen.lock().unwrap().clone();
                assert_eq!(seen.len(), 2, "{action}");
                assert_eq!(seen[0].key, seen[1].key);
                assert_eq!(seen[0].method, seen[1].method);
                assert_eq!(seen[0].path, seen[1].path);
                assert_eq!(seen[0].body, seen[1].body);
                assert_eq!(seen[1].method == "DELETE", action == "delete");
            }
        }

        impl Fixture {
            fn lookups(&self) -> usize {
                self.seen
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|seen| seen.path.contains("/id-lookup?"))
                    .count()
            }

            async fn resolve(&self, context: &ContextData, given: &str) -> Result<String, Failure> {
                let cli = self.cli(&["compatibility"]);
                crate::resolve_id(&cli, context, crate::IdKind::Task, given).await
            }

            async fn show(&self, context: &ContextData, extra: &[&str]) -> Value {
                let mut args = vec!["tasks", "show"];
                args.extend_from_slice(extra);
                let cli = self.cli(&args);
                let crate::Command::Tasks {
                    command: crate::TasksCommand::Show(args),
                } = &cli.command
                else {
                    unreachable!()
                };
                crate::operator::task_show(&cli, context, args)
                    .await
                    .unwrap()
            }
        }

        #[tokio::test]
        async fn a_full_uuid_sends_no_lookup_and_a_prefix_resolves_to_it() {
            let (f, context) = fixture();
            let full = task_id("agent", "ok");
            assert_eq!(f.resolve(&context, &full).await.unwrap(), full);
            assert_eq!(
                f.seen.lock().unwrap().len(),
                0,
                "a full id needs no request"
            );
            assert_eq!(f.resolve(&context, "aaaaaaaa").await.unwrap(), full);
            assert_eq!(f.resolve(&context, "AAAAAAAA").await.unwrap(), full);
            assert_eq!(f.lookups(), 2);
            let seen = f.seen.lock().unwrap().first().cloned().unwrap();
            assert_eq!(seen.method, "GET");
            assert_eq!(
                seen.path,
                "/api/v1/projects/project/id-lookup?kind=task&prefix=aaaaaaaa"
            );
        }

        #[tokio::test]
        async fn an_unknown_prefix_is_not_found() {
            let (f, context) = fixture();
            let failure = f.resolve(&context, "dddddddd").await.unwrap_err();
            assert_eq!(failure.exit, 2);
            assert_eq!(failure.output["error"]["code"], "record_not_found");
        }

        #[tokio::test]
        async fn an_ambiguous_prefix_lists_each_candidate_and_says_when_truncated() {
            let (f, context) = fixture();
            let failure = f.resolve(&context, "bbbbbbbb").await.unwrap_err();
            let error = &failure.output["error"];
            assert_eq!(error["code"], "ambiguous_id");
            let message = error["message"].as_str().unwrap();
            for needle in [
                "bbbbbbbb-0000-4000-8000-000000000001",
                "First",
                "bbbbbbbb-0000-4000-8000-000000000002",
                "Second",
            ] {
                assert!(message.contains(needle), "{needle}: {message}");
            }
            assert!(!message.contains("more match"), "{message}");
            assert_eq!(error["details"]["candidates"].as_array().unwrap().len(), 2);

            let failure = f.resolve(&context, "cccccccc").await.unwrap_err();
            let error = &failure.output["error"];
            assert_eq!(error["code"], "ambiguous_id");
            let message = error["message"].as_str().unwrap();
            assert_eq!(message.matches("cccccccc-0000").count(), 10, "{message}");
            assert!(message.contains("only the first 10"), "{message}");
            assert_eq!(error["details"]["truncated"], true);
        }

        #[tokio::test]
        async fn a_refused_prefix_surfaces_the_services_400() {
            let (f, context) = fixture();
            let failure = f.resolve(&context, "abc").await.unwrap_err();
            assert_eq!(failure.exit, 2);
            assert_eq!(failure.output["error"]["code"], "invalid_request");
        }

        #[tokio::test]
        async fn a_prefix_mutation_journals_the_full_id_and_retry_looks_nothing_up() {
            let (f, context) = fixture();
            let full = task_id("agent", "ok");
            f.flaky.store(true, Ordering::SeqCst);
            let failure = f.act(&context, "archive", "aaaaaaaa").await.unwrap_err();
            assert_eq!(failure.exit, 7);
            assert_eq!(f.lookups(), 1);
            let cli = f.cli(&["retry"]);
            let value = retry(&cli, &context).await.unwrap();
            assert_eq!(value["data"]["id"], full);
            assert_eq!(f.lookups(), 1, "retry must not look the prefix up again");
            let seen = f.seen.lock().unwrap().clone();
            let posts: Vec<_> = seen.iter().filter(|s| s.method == "POST").collect();
            assert_eq!(posts.len(), 2);
            for post in posts {
                assert_eq!(
                    post.path,
                    format!("/api/v1/projects/project/tasks/{full}/archive")
                );
            }
        }

        #[tokio::test]
        async fn an_ambiguous_prefix_sends_no_mutation() {
            let (f, context) = fixture();
            let failure = f.act(&context, "cancel", "bbbbbbbb").await.unwrap_err();
            assert_eq!(failure.output["error"]["code"], "ambiguous_id");
            assert!(f.seen.lock().unwrap().iter().all(|s| s.method == "GET"));
            let cli = f.cli(&["retry"]);
            assert!(
                retry(&cli, &context).await.is_err(),
                "nothing was journaled"
            );
        }

        #[tokio::test]
        async fn tasks_show_reads_the_same_task_by_positional_prefix_or_id() {
            let (f, context) = fixture();
            let full = task_id("agent", "ok");
            let by_prefix = f.show(&context, &["aaaaaaaa"]).await;
            let by_flag = f.show(&context, &["--id", &full]).await;
            let by_full = f.show(&context, &[&full]).await;
            assert_eq!(by_prefix["data"], by_flag["data"]);
            assert_eq!(by_full["data"], by_flag["data"]);
            assert_eq!(f.lookups(), 1);
            let seen = f.seen.lock().unwrap().clone();
            let reads: Vec<_> = seen
                .iter()
                .filter(|s| !s.path.contains("id-lookup"))
                .collect();
            assert_eq!(reads.len(), 3);
            assert!(
                reads
                    .iter()
                    .all(|s| s.path == format!("/api/v1/projects/project/tasks/{full}"))
            );
        }
    }
}
