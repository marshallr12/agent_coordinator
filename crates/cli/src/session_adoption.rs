//! Protected local session diagnostics, migration, MCP adoption, and closing.
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use coordinator_client::{HttpMethod, SessionAuth};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    Cli, ContextData, Failure, client_failure, config, default_workstation, parse_orientation,
    persist_and_send, require_success, required_session, state, validate_segment, validate_state,
};

#[derive(Subcommand)]
pub enum SessionCommand {
    /// Check local state paths, readability, lock-file access, and exclusive locking.
    Diagnose,
    /// Copy one quiescent session into the selected protected state directory.
    Migrate(MigrateArgs),
    /// Import the exact MCP session from protected environment variables. Makes no remote writes.
    /// Stop MCP writes and resolve their pending retries before adoption; serialize both transports afterward.
    AdoptMcp(AdoptArgs),
    /// Close this harness's own session at the service so its proof stops working.
    /// The service refuses while the session holds an active attempt, a live or
    /// uncertain job, or a held reservation. A closed session cannot be reopened.
    /// Marks the saved session closed; complete a lost response with `retry` or by
    /// repeating the command. `connect` then registers a fresh session.
    Close(CloseArgs),
}

#[derive(Args)]
pub struct CloseArgs {
    /// Close even if this session is the designated reviewer of a queued or claimed
    /// review, which will then need a human. Never overrides held work.
    #[arg(long)]
    force: bool,
    /// Skip the confirmation prompt; required when not on a terminal.
    #[arg(long)]
    yes: bool,
}

#[derive(Args)]
pub struct MigrateArgs {
    /// Existing protected state directory containing the session to copy.
    #[arg(long)]
    from_state_dir: PathBuf,
    /// Confirm all processes using the source session have stopped writing.
    #[arg(long, required = true)]
    session_writes_quiescent: bool,
}

#[derive(Args)]
pub struct AdoptArgs {
    /// Confirm MCP writes are stopped and all their pending requests are resolved.
    #[arg(long, required = true)]
    mcp_writes_quiescent: bool,
    /// Expected workstation identity; defaults to this machine's HOSTNAME or COMPUTERNAME.
    #[arg(long)]
    workstation: Option<String>,
}

struct Import {
    session: SessionAuth,
    token_digest: String,
}

fn read_import(
    context: &ContextData,
    get: impl Fn(&str) -> Option<String>,
) -> Result<Import, Failure> {
    let required = |name: &str| {
        get(name).filter(|v| !v.trim().is_empty()).ok_or_else(|| {
            Failure::invalid(format!(
                "{name} must be supplied in the protected environment"
            ))
        })
    };
    config::validate_mcp_url(&required("AGENT_COORDINATOR_MCP_URL")?, &context.origin)
        .map_err(Failure::invalid)?;
    if required("AGENT_COORDINATOR_MCP_PROJECT_ID")? != context.binding.project_id {
        return Err(Failure::invalid(
            "The MCP project does not match the repository binding.",
        ));
    }
    let token = required("AGENT_COORDINATOR_MCP_TOKEN")?;
    let token_digest = hex::encode(Sha256::digest(token.as_bytes()));
    if token_digest != context.credential_digest {
        return Err(Failure::invalid(
            "The native and MCP credentials differ; select the same protected credential.",
        ));
    }
    let id = required("AGENT_COORDINATOR_MCP_SESSION_ID")?;
    // Do not include untrusted environment values (including a misplaced proof) in diagnostics.
    validate_segment("session_id", &id)
        .map_err(|_| Failure::invalid("The MCP session ID is invalid."))?;
    Ok(Import {
        session: SessionAuth {
            id,
            proof: required("AGENT_COORDINATOR_MCP_SESSION_PROOF")?,
        },
        token_digest,
    })
}

fn verify_remote(
    remote: &Value,
    import: &Import,
    workstation: &str,
) -> Result<(String, Vec<String>), Failure> {
    if remote["session_id"].as_str() != Some(import.session.id.as_str())
        || !remote.get("closed_at").is_some_and(Value::is_null)
        || remote["workstation_id"].as_str() != Some(workstation)
    {
        return Err(Failure::invalid(
            "The MCP session is closed or its session/workstation identity does not match.",
        ));
    }
    let harness = remote["harness"]
        .as_str()
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| Failure::invalid("The remote session has no harness identity."))?;
    let capabilities: Vec<String> = serde_json::from_value(remote["capabilities"].clone())
        .map_err(|_| Failure::invalid("The remote session capabilities are invalid."))?;
    Ok((harness.to_owned(), capabilities))
}

fn verify_existing(
    existing: &state::SessionState,
    incoming: &state::SessionState,
) -> Result<(), Failure> {
    if existing.pending.is_some() {
        return Err(Failure::invalid(
            "Resolve the local session's pending mutation with retry before adoption.",
        ));
    }
    if existing.session.id != incoming.session.id
        || existing.session.proof != incoming.session.proof
        || existing.workstation_id != incoming.workstation_id
        || existing.harness != incoming.harness
        || existing.capabilities != incoming.capabilities
        || existing.subagent != incoming.subagent
    {
        return Err(Failure::invalid(
            "This local session name already belongs to a different identity; choose an unused name.",
        ));
    }
    Ok(())
}

pub async fn run(
    cli: &Cli,
    context: &ContextData,
    command: &SessionCommand,
) -> Result<Value, Failure> {
    match command {
        SessionCommand::Diagnose => diagnose_local(cli),
        SessionCommand::Migrate(args) => migrate(cli, context, args),
        SessionCommand::AdoptMcp(args) => adopt_mcp(cli, context, args).await,
        SessionCommand::Close(args) => close(cli, context, args).await,
    }
}

/// Closes the saved session at the service through the durable mutation
/// journal, then marks it closed locally, and returns the service response.
/// Never registers a session: a name without saved state is an error. The
/// service refuses, without closing, a session that holds work or (without
/// `--force`) is a designated reviewer; a closed session cannot be reopened,
/// so the caller confirms first.
async fn close(cli: &Cli, context: &ContextData, args: &CloseArgs) -> Result<Value, Failure> {
    let (_lock, path, mut saved) = load_for_close(cli, context)?;
    let stdin = std::io::stdin();
    let terminal = stdin.is_terminal();
    confirm_close(
        &saved.session.id,
        args,
        terminal,
        &mut stdin.lock(),
        &mut std::io::stderr(),
    )?;
    let close_path = close_path(&saved.session.id);
    let body = if args.force {
        json!({"force": true})
    } else {
        json!({})
    };
    let response = persist_and_send(
        context,
        &path,
        &mut saved,
        HttpMethod::Post,
        &close_path,
        body,
        true,
    )
    .await?;
    let body = require_success(response)?;
    mark_closed(&path, &mut saved)?;
    Ok(body)
}

/// Asks for confirmation before closing `session_id`, which can never be
/// reopened: `--yes` skips it, a terminal is asked, and anything else must
/// pass `--yes`.
fn confirm_close(
    session_id: &str,
    args: &CloseArgs,
    terminal: bool,
    input: &mut impl BufRead,
    prompt: &mut impl Write,
) -> Result<(), Failure> {
    if args.yes {
        return Ok(());
    }
    if !terminal {
        return Err(Failure::local(
            2,
            "confirmation_required",
            "A closed session cannot be reopened; pass --yes to close it without a terminal prompt.",
            false,
        ));
    }
    let asked = write!(
        prompt,
        "Close session {session_id}? It cannot be reopened; `connect` registers a fresh one. [y/N] "
    )
    .and_then(|()| prompt.flush());
    let mut answer = String::new();
    let read = asked.and_then(|()| input.read_line(&mut answer));
    if read.is_ok() && matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        return Ok(());
    }
    Err(Failure::local(
        2,
        "confirmation_declined",
        "The session was not closed.",
        false,
    ))
}

/// Loads and locks the saved session to close, including one already marked
/// closed, so repeating `session close` asks the service again.
fn load_for_close(
    cli: &Cli,
    context: &ContextData,
) -> Result<(state::SessionLock, PathBuf, state::SessionState), Failure> {
    let local_session = required_session(cli)?;
    let path = state::path_for(
        cli.state_dir.as_deref(),
        &context.origin,
        &context.binding.project_id,
        local_session,
    )
    .map_err(Failure::invalid)?;
    let lock = state::lock(&path).map_err(Failure::state_access)?;
    let missing = format!("no local state exists for session {local_session}; nothing to close");
    let saved = state::load(&path)
        .map_err(Failure::invalid)?
        .ok_or_else(|| Failure::local(2, "local_session_missing", missing, false))?;
    validate_state(context, local_session, &saved)?;
    Ok((lock, path, saved))
}

/// The service path that closes the session `session_id`.
fn close_path(session_id: &str) -> String {
    format!("/api/v1/sessions/{session_id}/close")
}

/// Whether `pending` is the request that closes `saved`'s own session.
pub(crate) fn closes_own_session(
    saved: &state::SessionState,
    pending: &state::PendingMutation,
) -> bool {
    pending.method == HttpMethod::Post && pending.path == close_path(&saved.session.id)
}

/// Records in the saved state that the service closed this session.
pub(crate) fn mark_closed(path: &Path, saved: &mut state::SessionState) -> Result<(), Failure> {
    saved.closed = true;
    state::save(path, saved).map_err(Failure::invalid)
}

pub fn diagnose_local(cli: &Cli) -> Result<Value, Failure> {
    let local_session = required_session(cli)?;
    let (_, binding) = config::binding(cli.repo_config.as_deref()).map_err(Failure::invalid)?;
    let origin =
        coordinator_client::normalize_origin(&binding.service_url, cli.allow_insecure_loopback)
            .map_err(crate::client_failure)?;
    let path = state::path_for_diagnosis(
        cli.state_dir.as_deref(),
        &origin,
        &binding.project_id,
        local_session,
    )
    .map_err(Failure::invalid)?;
    Ok(json!({"data": state::diagnose(&path)}))
}

fn migrate(cli: &Cli, context: &ContextData, args: &MigrateArgs) -> Result<Value, Failure> {
    if !args.session_writes_quiescent {
        return Err(Failure::invalid(
            "Confirm that all source-session writes are quiescent before migration.",
        ));
    }
    let local_session = required_session(cli)?;
    let source_path = state::path_for_directory(
        &args.from_state_dir,
        &context.origin,
        &context.binding.project_id,
        local_session,
    )
    .map_err(Failure::invalid)?;
    let destination_path = state::path_for(
        cli.state_dir.as_deref(),
        &context.origin,
        &context.binding.project_id,
        local_session,
    )
    .map_err(Failure::invalid)?;
    if source_path == destination_path {
        return Err(Failure::invalid(
            "source and destination session state paths are the same",
        ));
    }

    let _source_lock = state::lock(&source_path).map_err(Failure::state_access)?;
    let source = state::load(&source_path)
        .map_err(Failure::invalid)?
        .ok_or_else(|| Failure::invalid("the source session state does not exist"))?;
    validate_state(context, local_session, &source)?;
    if source.pending.is_some() {
        return Err(Failure::invalid(
            "Resolve the source session's pending mutation with retry before migration.",
        ));
    }

    let _destination_lock = state::lock(&destination_path).map_err(Failure::state_access)?;
    if state::load(&destination_path)
        .map_err(Failure::invalid)?
        .is_some()
    {
        return Err(Failure::invalid(
            "destination session state already exists; no file was overwritten",
        ));
    }
    state::save(&destination_path, &source).map_err(Failure::invalid)?;
    Ok(json!({
        "data": {
            "migrated": true,
            "local_session": local_session,
            "source_state_path": source_path,
            "destination_state_path": destination_path,
            "source_preserved": true,
            "destination_overwritten": false,
            "authority_renewed": false,
            "remote_writes": false,
            "next_action": "Use the destination --state-dir consistently and run `session diagnose` before resuming writes."
        }
    }))
}

async fn adopt_mcp(cli: &Cli, context: &ContextData, args: &AdoptArgs) -> Result<Value, Failure> {
    if !args.mcp_writes_quiescent {
        return Err(Failure::invalid(
            "Confirm that MCP writes are quiescent before adopting their session.",
        ));
    }
    let local_session = required_session(cli)?;
    let import = read_import(context, |name| std::env::var(name).ok())?;
    let workstation = args.workstation.clone().unwrap_or_else(default_workstation);
    if workstation.trim().is_empty()
        || (args.workstation.is_none() && workstation == "unknown-workstation")
    {
        return Err(Failure::invalid(
            "Supply --workstation with the existing MCP session's workstation identity.",
        ));
    }
    let path = state::path_for(
        cli.state_dir.as_deref(),
        &context.origin,
        &context.binding.project_id,
        local_session,
    )
    .map_err(Failure::invalid)?;
    let _lock = state::lock(&path).map_err(Failure::state_access)?;
    let existing = state::load(&path).map_err(Failure::invalid)?;
    if let Some(saved) = &existing {
        validate_state(context, local_session, saved)?;
        if saved.pending.is_some() {
            return Err(Failure::invalid(
                "Resolve the local session's pending mutation with retry before adoption.",
            ));
        }
    }
    // Both requests are reads. The service authenticates the proof and credential
    // together; a receipt must never be interpreted as renewed task ownership.
    let remote = require_success(
        context
            .client
            .get(
                &format!("/api/v1/sessions/{}", import.session.id),
                Some(&import.session),
            )
            .await
            .map_err(client_failure)?,
    )?;
    let (harness, capabilities) = verify_remote(&remote["data"], &import, &workstation)?;
    let orientation = require_success(
        context
            .client
            .get(
                &format!(
                    "/api/v1/projects/{}/orientation",
                    context.binding.project_id
                ),
                Some(&import.session),
            )
            .await
            .map_err(client_failure)?,
    )?;
    let mut incoming = state::SessionState::new(
        context.origin.clone(),
        context.binding.project_id.clone(),
        local_session.to_owned(),
        import.token_digest,
        import.session,
        workstation,
        harness,
        capabilities,
    );
    incoming.subagent = serde_json::from_value(remote["data"]["subagent"].clone())
        .map_err(|_| Failure::invalid("The remote subagent identity is invalid."))?;
    incoming.orientation = Some(parse_orientation(&orientation).ok_or_else(|| {
        Failure::invalid(
            "The service returned invalid project orientation; no session state was saved.",
        )
    })?);
    let already_adopted = existing.is_some();
    if let Some(saved) = existing {
        verify_existing(&saved, &incoming)?;
        // An identical retry must not erase orientation acknowledgements or touch
        // durable state, even if a process was interrupted after the initial save.
    } else {
        state::save(&path, &incoming).map_err(Failure::invalid)?;
    }
    Ok(
        json!({"data": {"adopted": true, "already_adopted": already_adopted,
        "service_origin": context.origin, "project_id": context.binding.project_id,
        "local_session": local_session, "session_id": incoming.session.id,
        "authority_renewed": false, "remote_writes": false,
        "orientation": orientation["data"],
        "next_action": "Inspect current task ownership and lease before native work; serialize MCP and CLI writes."}}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use coordinator_client::{CoordinatorClient, HttpMethod};

    #[test]
    fn adoption_requires_explicit_quiescence_and_has_no_secret_arguments() {
        assert!(Cli::try_parse_from(["agent-coordinator", "session", "adopt-mcp"]).is_err());
        assert!(
            Cli::try_parse_from([
                "agent-coordinator",
                "--session",
                "local",
                "session",
                "adopt-mcp",
                "--mcp-writes-quiescent"
            ])
            .is_ok()
        );
        for option in ["--token", "--proof", "--session-proof"] {
            assert!(
                Cli::try_parse_from([
                    "agent-coordinator",
                    "session",
                    "adopt-mcp",
                    "--mcp-writes-quiescent",
                    option,
                    "fixture-secret"
                ])
                .is_err()
            );
        }
    }

    #[test]
    fn diagnostic_and_migration_commands_require_explicit_session_state() {
        assert!(
            Cli::try_parse_from([
                "agent-coordinator",
                "--session",
                "local",
                "session",
                "diagnose"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "agent-coordinator",
                "--session",
                "local",
                "session",
                "migrate",
                "--from-state-dir",
                "/private/source"
            ])
            .is_err()
        );
    }
    fn context() -> ContextData {
        ContextData {
            binding_path: "binding.toml".into(),
            binding: config::RepositoryBinding {
                service_url: "https://example.test".into(),
                project_id: "project".into(),
                project_name: None,
            },
            origin: "https://example.test".into(),
            client: CoordinatorClient::new("https://example.test", "fixture-token", false).unwrap(),
            credential_digest: hex::encode(Sha256::digest(b"fixture-token")),
        }
    }
    fn values() -> std::collections::BTreeMap<&'static str, String> {
        [
            ("AGENT_COORDINATOR_MCP_URL", "https://example.test/mcp"),
            ("AGENT_COORDINATOR_MCP_PROJECT_ID", "project"),
            ("AGENT_COORDINATOR_MCP_TOKEN", "fixture-token"),
            ("AGENT_COORDINATOR_MCP_SESSION_ID", "session-id"),
            ("AGENT_COORDINATOR_MCP_SESSION_PROOF", "fixture-proof"),
        ]
        .map(|(k, v)| (k, v.into()))
        .into()
    }
    #[test]
    fn import_rejects_missing_or_mismatched_binding_and_credentials_without_disclosure() {
        let context = context();
        for key in values().keys() {
            let mut env = values();
            env.remove(key);
            assert!(read_import(&context, |name| env.get(name).cloned()).is_err());
        }
        for key in [
            "AGENT_COORDINATOR_MCP_URL",
            "AGENT_COORDINATOR_MCP_PROJECT_ID",
            "AGENT_COORDINATOR_MCP_TOKEN",
            "AGENT_COORDINATOR_MCP_SESSION_ID",
        ] {
            let mut env = values();
            env.insert(key, "misplaced/secret".into());
            let failure = read_import(&context, |name| env.get(name).cloned())
                .err()
                .unwrap();
            assert!(!failure.output.to_string().contains("misplaced/secret"));
        }
    }
    #[test]
    fn remote_identity_and_existing_state_are_exact_and_pending_state_is_never_replaced() {
        let context = context();
        let env = values();
        let import = read_import(&context, |name| env.get(name).cloned())
            .ok()
            .unwrap();
        let remote = json!({"session_id":"session-id", "closed_at":null,"workstation_id":"machine","harness":"mcp","capabilities":["code"]});
        assert!(verify_remote(&remote, &import, "other-machine").is_err());
        let mut closed = remote.clone();
        closed["closed_at"] = json!("yesterday");
        assert!(verify_remote(&closed, &import, "machine").is_err());
        let (harness, capabilities) = verify_remote(&remote, &import, "machine").ok().unwrap();
        let incoming = state::SessionState::new(
            context.origin,
            "project".into(),
            "local".into(),
            import.token_digest,
            import.session,
            "machine".into(),
            harness,
            capabilities,
        );
        assert!(verify_existing(&incoming, &incoming).is_ok());
        let mut existing = incoming.clone();
        existing.session.proof = "other-proof".into();
        assert!(verify_existing(&existing, &incoming).is_err());
        let mut existing = incoming.clone();
        existing.pending = Some(state::PendingMutation {
            key: "saved".into(),
            method: HttpMethod::Post,
            path: "/api/v1/claims".into(),
            body: json!({}),
            include_session_id: true,
        });
        assert!(verify_existing(&existing, &incoming).is_err());
    }

    #[test]
    fn migration_copies_quiescent_state_without_removing_or_overwriting() {
        let source = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let context = context();
        let source_path = state::path_for_directory(
            source.path(),
            &context.origin,
            &context.binding.project_id,
            "local",
        )
        .unwrap();
        let saved = state::SessionState::new(
            context.origin.clone(),
            context.binding.project_id.clone(),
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
        state::save(&source_path, &saved).unwrap();

        let cli = Cli::try_parse_from([
            "agent-coordinator",
            "--session",
            "local",
            "--state-dir",
            destination.path().to_str().unwrap(),
            "session",
            "migrate",
            "--from-state-dir",
            source.path().to_str().unwrap(),
            "--session-writes-quiescent",
        ])
        .unwrap();
        let crate::Command::Session {
            command: SessionCommand::Migrate(args),
        } = &cli.command
        else {
            panic!("migration command was not parsed")
        };
        let result = migrate(&cli, &context, args).unwrap();
        let destination_path = state::path_for(
            cli.state_dir.as_deref(),
            &context.origin,
            &context.binding.project_id,
            "local",
        )
        .unwrap();
        assert!(source_path.is_file());
        assert!(destination_path.is_file());
        assert_eq!(result["data"]["source_preserved"], true);
        assert!(migrate(&cli, &context, args).is_err());
        assert!(source_path.is_file());
        assert!(destination_path.is_file());
    }

    mod close {
        use super::*;
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};
        use std::sync::atomic::{AtomicU16, Ordering};
        use std::sync::{Arc, Mutex};

        /// One request as the fake service received it.
        #[derive(Clone, Debug)]
        struct Seen {
            method: String,
            path: String,
            session: String,
            proof: String,
            key: String,
            body: Value,
        }

        /// A saved session `local` in a temporary state directory, bound to a
        /// loopback fake service that records every request it receives.
        struct Fixture {
            directory: tempfile::TempDir,
            context: ContextData,
            seen: Arc<Mutex<Vec<Seen>>>,
            /// A status the fake answers the next request with, once; 0 for none.
            fail_next: Arc<AtomicU16>,
        }

        /// Reads one HTTP request's head and body from `stream`.
        fn read_request(stream: &mut TcpStream) -> (String, Vec<u8>) {
            let (mut raw, mut chunk) = (Vec::new(), [0u8; 4096]);
            loop {
                let n = stream.read(&mut chunk).unwrap();
                assert!(n > 0, "request ended before its headers");
                raw.extend_from_slice(&chunk[..n]);
                if let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&raw[..end]).into_owned();
                    let mut body = raw[end + 4..].to_vec();
                    let length = header(&head, "content-length").parse().unwrap_or(0);
                    while body.len() < length {
                        let n = stream.read(&mut chunk).unwrap();
                        assert!(n > 0, "request ended before its body");
                        body.extend_from_slice(&chunk[..n]);
                    }
                    return (head, body);
                }
            }
        }

        /// The value of header `name` in a request head, or empty.
        fn header(head: &str, name: &str) -> String {
            head.lines()
                .filter_map(|line| line.split_once(": "))
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.to_owned())
                .unwrap_or_default()
        }

        /// Parses one request into what the fake service records.
        fn record(head: &str, body: &[u8]) -> Seen {
            let mut request = head.lines().next().unwrap().split(' ');
            Seen {
                method: request.next().unwrap().into(),
                path: request.next().unwrap().into(),
                session: header(head, "x-coordinator-session"),
                proof: header(head, "x-coordinator-session-proof"),
                key: header(head, "idempotency-key"),
                body: serde_json::from_slice(body).unwrap_or(Value::Null),
            }
        }

        /// The fake service's answer: the status in `fail_next` once when it
        /// is non-zero, a close receipt for a session close, a registration
        /// receipt for a session registration, and 404 otherwise.
        fn answer(request: &Seen, fail_next: &AtomicU16) -> (u16, Value) {
            let id = request.path.strip_prefix("/api/v1/sessions/");
            let id = id.and_then(|rest| rest.strip_suffix("/close"));
            let post = request.method == "POST";
            match (fail_next.swap(0, Ordering::SeqCst), id) {
                (0, Some(id)) if post => {
                    (200, json!({"data":{"id":id,"session_id":id,"closed":true}}))
                }
                (0, None) if post && request.path == "/api/v1/sessions" => (
                    201,
                    json!({"data":{"session_id":request.body["session_id"]}}),
                ),
                (0, _) => (404, error("not_found")),
                (409, _) => (409, refusal()),
                (status, _) => (status, error("refused")),
            }
        }

        /// The service's refusal to close a session that holds work.
        fn refusal() -> Value {
            let mut value = error("session_close_blocked");
            value["error"]["message"] = json!("This session holds work: active attempt a1.");
            value
        }

        /// A service error envelope with `code`.
        fn error(code: &str) -> Value {
            json!({"error":{"code":code,"message":"refused","details":{},
                "next_actions":[],"retryable":false}})
        }

        /// Records one request and writes the fake service's answer.
        fn serve(mut stream: TcpStream, seen: &Mutex<Vec<Seen>>, fail_next: &AtomicU16) {
            let (head, body) = read_request(&mut stream);
            let request = record(&head, &body);
            let (status, mut value) = answer(&request, fail_next);
            seen.lock().unwrap().push(request);
            value["request_id"] = json!("request");
            value["server_time"] = json!("2026-01-01T00:00:00.000Z");
            let payload = value.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
        }

        /// Starts the fake service and saves session `local` (id `session-id`).
        fn fixture() -> Fixture {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let origin = format!("http://{}", listener.local_addr().unwrap());
            let (seen, fail_next) = (Arc::default(), Arc::new(AtomicU16::new(0)));
            let (thread_seen, thread_fail): (Arc<Mutex<Vec<Seen>>>, _) =
                (Arc::clone(&seen), Arc::clone(&fail_next));
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    serve(stream, &thread_seen, &thread_fail);
                }
            });
            let mut context = super::context();
            context.binding.service_url = origin.clone();
            context.origin = origin.clone();
            context.client = CoordinatorClient::new(&origin, "fixture-token", true).unwrap();
            let fixture = Fixture {
                directory: tempfile::tempdir().unwrap(),
                context,
                seen,
                fail_next,
            };
            fixture.save(&fixture.saved());
            fixture
        }

        impl Fixture {
            /// The saved session the fixture starts with.
            fn saved(&self) -> state::SessionState {
                state::SessionState::new(
                    self.context.origin.clone(),
                    "project".into(),
                    "local".into(),
                    self.context.credential_digest.clone(),
                    SessionAuth {
                        id: "session-id".into(),
                        proof: "fixture-proof".into(),
                    },
                    "machine".into(),
                    "harness".into(),
                    vec!["code".into()],
                )
            }

            /// The state file path of session `local`.
            fn path(&self) -> PathBuf {
                state::path_for(
                    Some(self.directory.path()),
                    &self.context.origin,
                    "project",
                    "local",
                )
                .unwrap()
            }

            /// Writes `saved` as session `local`'s state.
            fn save(&self, saved: &state::SessionState) {
                state::save(&self.path(), saved).unwrap();
            }

            /// Reads session `local`'s saved state.
            fn load(&self) -> Option<state::SessionState> {
                state::load(&self.path()).unwrap()
            }

            /// Parses a command line for session `local` in this state directory.
            fn cli(&self, extra: &[&str]) -> Cli {
                let directory = self.directory.path().to_str().unwrap();
                let base = ["agent-coordinator", "--session", "local", "--state-dir"];
                let arguments = base
                    .into_iter()
                    .chain([directory])
                    .chain(extra.iter().copied());
                Cli::try_parse_from(arguments).unwrap()
            }

            /// Runs `session close --yes` for session `local`.
            async fn close(&self) -> Result<Value, Failure> {
                self.close_with(false, true).await
            }

            /// Runs `session close` for session `local` with the given flags.
            async fn close_with(&self, force: bool, yes: bool) -> Result<Value, Failure> {
                let cli = self.cli(&["session", "close"]);
                let command = SessionCommand::Close(CloseArgs { force, yes });
                run(&cli, &self.context, &command).await
            }

            /// The requests the fake service has received.
            fn seen(&self) -> Vec<Seen> {
                self.seen.lock().unwrap().clone()
            }
        }

        /// `session close` parses and accepts no token or proof argument.
        #[test]
        fn close_parses_without_secret_arguments() {
            let base = [
                "agent-coordinator",
                "--session",
                "local",
                "session",
                "close",
            ];
            assert!(Cli::try_parse_from(base).is_ok());
            for option in ["--token", "--proof", "--session-proof"] {
                let arguments = base.into_iter().chain([option, "fixture-secret"]);
                assert!(Cli::try_parse_from(arguments).is_err(), "{option}");
            }
        }

        /// `session close` posts its own session's close with the session
        /// headers, returns the service response, and marks the state closed.
        #[tokio::test]
        async fn close_posts_the_own_session_close_with_its_proof_and_marks_it_closed() {
            let f = fixture();
            let value = f.close().await.unwrap();
            assert_eq!(
                value["data"],
                json!({"id":"session-id","session_id":"session-id","closed":true})
            );
            assert_eq!(value["request_id"], "request");
            assert!(!value.to_string().contains("fixture-proof"));
            assert!(!value.to_string().contains("fixture-token"));
            let seen = f.seen();
            assert_eq!(seen.len(), 1, "close must not register a fresh session");
            let request = &seen[0];
            assert_eq!(
                (request.method.as_str(), request.path.as_str()),
                ("POST", "/api/v1/sessions/session-id/close")
            );
            assert_eq!(
                (request.session.as_str(), request.proof.as_str()),
                ("session-id", "fixture-proof")
            );
            assert!(!request.key.is_empty());
            assert_eq!(request.body, json!({}));
            let saved = f.load().unwrap();
            assert!(saved.closed);
            assert!(saved.pending.is_none());
            assert_eq!(saved.session.id, "session-id");
        }

        /// `session close` takes `--force` and `--yes`, both off by default.
        #[test]
        fn close_parses_force_and_yes() {
            let base = [
                "agent-coordinator",
                "--session",
                "local",
                "session",
                "close",
            ];
            let flags = |extra: &[&'static str]| {
                let cli = Cli::try_parse_from(base.into_iter().chain(extra.iter().copied()));
                match cli.unwrap().command {
                    crate::Command::Session {
                        command: SessionCommand::Close(args),
                    } => (args.force, args.yes),
                    _ => unreachable!("parsed as session close"),
                }
            };
            assert_eq!(flags(&[]), (false, false));
            assert_eq!(flags(&["--force", "--yes"]), (true, true));
            assert_eq!(flags(&["--yes"]), (false, true));
        }

        /// Without a terminal and without `--yes`, nothing is sent or changed.
        #[tokio::test]
        async fn close_without_a_terminal_requires_yes() {
            let f = fixture();
            let failure = f.close_with(false, false).await.unwrap_err();
            assert_eq!(failure.exit, 2);
            assert_eq!(failure.output["error"]["code"], "confirmation_required");
            assert!(f.seen().is_empty(), "an unconfirmed close must not be sent");
            let saved = f.load().unwrap();
            assert!(!saved.closed && saved.pending.is_none());
        }

        /// A terminal is asked; only y or yes confirms, anything else declines.
        #[test]
        fn close_confirmation_on_a_terminal_needs_an_explicit_yes() {
            let args = CloseArgs {
                force: false,
                yes: false,
            };
            for (answer, confirmed) in [
                ("y\n", true),
                ("YES\n", true),
                ("n\n", false),
                ("\n", false),
                ("", false),
                ("yep\n", false),
            ] {
                let mut prompt = Vec::new();
                let result = confirm_close(
                    "session-id",
                    &args,
                    true,
                    &mut answer.as_bytes(),
                    &mut prompt,
                );
                assert_eq!(result.is_ok(), confirmed, "{answer:?}");
                if !confirmed {
                    let failure = result.unwrap_err();
                    assert_eq!(failure.output["error"]["code"], "confirmation_declined");
                }
                let prompt = String::from_utf8(prompt).unwrap();
                assert!(prompt.contains("session-id") && prompt.contains("cannot be reopened"));
            }
            let mut prompt = Vec::new();
            let yes = CloseArgs {
                force: false,
                yes: true,
            };
            assert!(
                confirm_close("session-id", &yes, true, &mut "".as_bytes(), &mut prompt).is_ok()
            );
            assert!(prompt.is_empty(), "--yes must not prompt");
        }

        /// `--force` is sent to the service and only then.
        #[tokio::test]
        async fn close_sends_force_only_when_asked() {
            let f = fixture();
            f.close_with(true, true).await.unwrap();
            f.close_with(false, true).await.unwrap();
            let seen = f.seen();
            assert_eq!(seen[0].body, json!({"force": true}));
            assert_eq!(seen[1].body, json!({}));
        }

        /// A refusal for held work or a designated review closes nothing: the
        /// saved session stays open, with no pending request to replay, and
        /// the service's code and message reach the caller.
        #[tokio::test]
        async fn a_refused_close_names_what_blocks_it_and_keeps_the_session_open() {
            let f = fixture();
            f.fail_next.store(409, Ordering::SeqCst);
            let failure = f.close().await.unwrap_err();
            assert_eq!(failure.output["error"]["code"], "session_close_blocked");
            assert!(
                failure.output["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("active attempt a1")
            );
            let saved = f.load().unwrap();
            assert!(!saved.closed);
            assert!(saved.pending.is_none());
            assert_eq!(f.seen().len(), 1);
            // The refusal does not replace the session, so closing later still works.
            assert_eq!(f.close().await.unwrap()["data"]["closed"], true);
            assert!(f.load().unwrap().closed);
        }

        /// A closed session refuses a proof-presenting write without a
        /// request, and `session close` still asks the service again.
        #[tokio::test]
        async fn a_closed_session_refuses_proof_commands_locally_but_closes_again() {
            let f = fixture();
            f.close().await.unwrap();
            let cli = f.cli(&["retry"]);
            let path = "/api/v1/projects/project/claims";
            let failure = crate::mutate(&cli, &f.context, path, json!({}), true)
                .await
                .unwrap_err();
            assert_eq!(failure.exit, 3);
            assert_eq!(failure.output["error"]["code"], "session_closed");
            assert_eq!(
                f.seen().len(),
                1,
                "a closed session must not reach the service"
            );
            let value = f.close().await.unwrap();
            assert_eq!(value["data"]["closed"], true);
            let seen = f.seen();
            assert_eq!(seen.len(), 2);
            assert_eq!(seen[1].path, "/api/v1/sessions/session-id/close");
            assert!(f.load().unwrap().closed);
        }

        /// A repeated close whose response is lost leaves a closed session
        /// with a pending close, which `retry` replays with the same key.
        #[tokio::test]
        async fn retry_replays_a_lost_repeat_close_of_a_closed_session() {
            let f = fixture();
            f.close().await.unwrap();
            f.fail_next.store(503, Ordering::SeqCst);
            assert_eq!(f.close().await.unwrap_err().exit, 7);
            let saved = f.load().unwrap();
            assert!(saved.closed && saved.pending.is_some());
            let value = crate::retry(&f.cli(&["retry"]), &f.context).await.unwrap();
            assert_eq!(value["data"]["closed"], true);
            let seen = f.seen();
            assert_eq!(seen.len(), 3);
            assert_eq!(seen[1].key, seen[2].key);
            assert_ne!(seen[0].key, seen[1].key);
            let saved = f.load().unwrap();
            assert!(saved.closed && saved.pending.is_none());
        }

        /// A close whose response is lost completes, under the same key,
        /// through `retry` or by repeating `session close`.
        #[tokio::test]
        async fn a_lost_close_response_completes_through_retry_or_a_repeat() {
            for finish_with_retry in [true, false] {
                let f = fixture();
                f.fail_next.store(503, Ordering::SeqCst);
                let failure = f.close().await.unwrap_err();
                assert_eq!(failure.exit, 7);
                let saved = f.load().unwrap();
                assert!(!saved.closed);
                assert!(saved.pending.is_some());
                let value = if finish_with_retry {
                    crate::retry(&f.cli(&["retry"]), &f.context).await.unwrap()
                } else {
                    f.close().await.unwrap()
                };
                assert_eq!(value["data"]["closed"], true);
                let seen = f.seen();
                assert_eq!(seen.len(), 2);
                assert_eq!(seen[0].key, seen[1].key, "retry={finish_with_retry}");
                assert_eq!(seen[1].path, "/api/v1/sessions/session-id/close");
                let saved = f.load().unwrap();
                assert!(saved.closed, "retry={finish_with_retry}");
                assert!(saved.pending.is_none());
            }
        }

        /// A name without saved state fails with a distinct code and never
        /// registers or contacts the service.
        #[tokio::test]
        async fn close_without_saved_state_fails_without_contacting_the_service() {
            let f = fixture();
            std::fs::remove_file(f.path()).unwrap();
            let failure = f.close().await.unwrap_err();
            assert_eq!(failure.exit, 2);
            assert_eq!(failure.output["error"]["code"], "local_session_missing");
            assert!(f.seen().is_empty());
            assert!(f.load().is_none(), "close must not register a session");
        }

        /// A close the service refuses leaves the saved session unmarked.
        #[tokio::test]
        async fn a_refused_close_keeps_the_session_open_locally() {
            let f = fixture();
            f.fail_next.store(401, Ordering::SeqCst);
            let failure = f.close().await.unwrap_err();
            assert_eq!(failure.exit, 3);
            let saved = f.load().unwrap();
            assert!(!saved.closed);
            assert!(saved.pending.is_none());
        }

        /// Replacing a session closed by `session close` registers a fresh
        /// session and clears the marker, as `connect` does.
        #[tokio::test]
        async fn replacing_a_closed_session_registers_a_fresh_open_one() {
            let f = fixture();
            f.close().await.unwrap();
            let mut saved = f.load().unwrap();
            let closed_id = crate::replace_closed_session(&f.context, &f.path(), &mut saved)
                .await
                .unwrap();
            assert_eq!(closed_id, "session-id");
            let saved = f.load().unwrap();
            assert!(!saved.closed, "a fresh session must not inherit the marker");
            assert_ne!(saved.session.id, "session-id");
            let registration = f.seen().last().cloned().unwrap();
            assert_eq!(registration.path, "/api/v1/sessions");
            assert_eq!(registration.body["session_id"], saved.session.id.as_str());
        }
    }
}
