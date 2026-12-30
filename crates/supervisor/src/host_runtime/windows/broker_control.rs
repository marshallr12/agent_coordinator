//! A broker's control pipe (phase 6, step 6b): how the runner tells a
//! broker service which launches to serve.
//!
//! The broker's account owns the pipe ([`Pipe::control`]) and only the
//! runners' accounts are served, each with the roles it may open
//! ([`Serves`]). A runner opens the pipe through [`pipe_client::Client`],
//! which refuses a pipe any other account owns, so a pipe somebody else
//! made first under the broker's name is never told about a launch. One
//! request line gets one answer line, as on the runner's own pipe.
//!
//! An `open` names the launch, its role, its package and the generation it
//! asks for; the launch's account is the account Windows says the control
//! client runs as, never a field of the request. So a runner can only have
//! launches of its own account served, and only of a role that account
//! serves (`role_allowed`). A `close` ends the launch's grant, its
//! sessions and its pipe ([`Broker::close_unless`]). A session that does
//! not end holds up the other requests, but never a stop of the service.
use super::broker::{Broker, Grant, Role, pipe_name};
use super::pipe::{Accepted, Line, Pipe, Session};
use super::pipe_client;
use crate::service::settings::Serves;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use windows_sys::Win32::Foundation::HANDLE;

/// How long the control server waits for the next request line of a
/// connected runner before it looks whether it should stop.
const LINE_PATIENCE: Duration = Duration::from_millis(500);

/// The name of the control pipe of the broker `service`, below `\\.\pipe\`.
pub fn control_pipe_name(service: &str) -> String {
    format!("agentc-{service}-control")
}

/// One request on a control pipe.
#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    /// Serve `launch` on a pipe of its own.
    Open {
        launch: String,
        role: Role,
        package: String,
        generation: u64,
        /// The task the launch works on; absent for a launch with none.
        #[serde(default)]
        task: Option<String>,
        /// Digests of the credentials the launch must never carry; none by
        /// default.
        #[serde(default)]
        known_digests: Vec<String>,
    },
    /// Stop serving `launch`.
    Close { launch: String },
}

/// A broker served through its control pipe.
pub struct Control {
    pipe: Pipe,
    broker: Broker,
    /// Each runner account the pipe serves, as SID text, with the launches
    /// it may open.
    served: Vec<(String, Serves)>,
}

/// The runner a control session serves: the account Windows reported for
/// it and the roles that account may open, `None` when it serves none.
struct Caller<'a> {
    account: &'a str,
    serves: Option<Serves>,
    /// Whether the service was asked to stop: nothing is waited for then.
    stop: &'a dyn Fn() -> bool,
}

impl Control {
    /// Serves `broker`'s control pipe `name` to the runners' accounts of
    /// `served` (SID text), each allowed to open launches of the roles its
    /// [`Serves`] admits; `wake` interrupts waits.
    pub fn new(
        name: &str,
        broker: Broker,
        served: &[(&str, Serves)],
        wake: Option<HANDLE>,
    ) -> Result<Self> {
        let accounts: Vec<&str> = served.iter().map(|(sid, _)| *sid).collect();
        let pipe = Pipe::control(name, broker.owner(), &accounts, wake)
            .with_context(|| format!("create the control pipe {name}"))?;
        let served = served.iter().map(|(sid, s)| (sid.to_string(), *s));
        let served = served.collect();
        Ok(Self {
            pipe,
            broker,
            served,
        })
    }

    /// The broker this pipe controls.
    pub fn broker(&mut self) -> &mut Broker {
        &mut self.broker
    }

    /// Waits up to `patience` for a runner and answers its requests until it
    /// leaves or `stop` says to. A refused client is reported and nothing
    /// is written to it.
    pub fn serve_one(&mut self, patience: Duration, stop: &dyn Fn() -> bool) -> Result<()> {
        match self.pipe.accept(patience)? {
            Accepted::Client(mut session) => {
                answer_all(&mut self.broker, &self.served, &mut session, stop)
            }
            Accepted::Refused(refusal) => {
                eprintln!("agentc-supervisor: broker control pipe: {refusal}");
                Ok(())
            }
            Accepted::Idle => Ok(()),
        }
    }
}

/// The roles `account` may open, by the entry of `served` that names it
/// (SID text compared case-insensitively); `None` when none does.
fn serves_of(served: &[(String, Serves)], account: &str) -> Option<Serves> {
    let entry = served
        .iter()
        .find(|(sid, _)| sid.eq_ignore_ascii_case(account));
    entry.map(|(_, serves)| *serves)
}

/// Refuses an `open` of a `role` launch by the runner account `account`
/// unless `serves`, the roles that account may open, admits it. An account
/// that serves no role is refused every launch.
fn role_allowed(account: &str, serves: Option<Serves>, role: Role) -> Result<()> {
    let name = match role {
        Role::Implementer => "implementer",
        Role::Reviewer => "reviewer",
    };
    if !serves.is_some_and(|serves| serves.admits(Some(name))) {
        bail!("the runner account {account} may not open a {name} launch");
    }
    Ok(())
}

/// Answers one runner's request lines until it leaves or `stop` says to.
fn answer_all(
    broker: &mut Broker,
    served: &[(String, Serves)],
    session: &mut Session<'_>,
    stop: &dyn Fn() -> bool,
) -> Result<()> {
    let account = session.client().account.clone();
    let caller = Caller {
        account: &account,
        serves: serves_of(served, &account),
        stop,
    };
    while !stop() {
        let line = match session.read_line(LINE_PATIENCE)? {
            Line::Request(line) => line,
            Line::Idle => continue,
            Line::Closed => break,
        };
        let mut answer = respond(broker, &caller, &line).to_string();
        answer.push('\n');
        session.write_all(answer.as_bytes())?;
    }
    Ok(())
}

/// The answer to one request line of the runner `caller`: `ok` true with
/// the outcome, or `ok` false with the error.
fn respond(broker: &mut Broker, caller: &Caller<'_>, line: &[u8]) -> Value {
    let outcome = serde_json::from_slice(line)
        .context("the request is not one a control pipe takes")
        .and_then(|request| carry_out(broker, caller, request));
    match outcome {
        Ok(mut answer) => {
            answer["ok"] = json!(true);
            answer
        }
        Err(error) => json!({"ok": false, "error": format!("{error:#}")}),
    }
}

/// Carries out one parsed request for the runner `caller`. An `open` of a
/// role the caller's account does not serve, and an `open` or `close` of a
/// launch another runner's account holds, are refused before the broker
/// sees them.
fn carry_out(broker: &mut Broker, caller: &Caller<'_>, request: Request) -> Result<Value> {
    match request {
        Request::Open {
            launch,
            role,
            package,
            generation,
            task,
            known_digests,
        } => {
            role_allowed(caller.account, caller.serves, role)?;
            held_by_caller(broker.account_of(&launch), caller.account, &launch)?;
            let grant = Grant::new(&launch, role, caller.account, &package, generation)?;
            let grant = completed(grant, task.as_deref(), known_digests)?;
            open(broker, grant, caller.stop)
        }
        Request::Close { launch } => {
            held_by_caller(broker.account_of(&launch), caller.account, &launch)?;
            let closed = broker.close_unless(&launch, caller.stop)?;
            Ok(json!({"closed": closed}))
        }
    }
}

/// Refuses a request about `launch` from the runner account `caller` when
/// the launch is open for another account, `holder`: one runner may not
/// end or replace the grant of another's launch. A launch that is not open
/// (`None`) is anyone's to open.
fn held_by_caller(holder: Option<String>, caller: &str, launch: &str) -> Result<()> {
    match holder {
        Some(holder) if !holder.eq_ignore_ascii_case(caller) => {
            bail!("launch {launch} is open for the runner account {holder}, not {caller}")
        }
        _ => Ok(()),
    }
}

/// `grant` with its `task`, when it has one, and `known_digests`.
fn completed(mut grant: Grant, task: Option<&str>, known_digests: Vec<String>) -> Result<Grant> {
    if let Some(task) = task {
        grant = grant.with_task(task)?;
    }
    grant.with_known_digests(known_digests)
}

/// Opens `grant` unless `stop` ends the wait for an earlier opening, and
/// answers with the launch's pipe and generation.
fn open(broker: &mut Broker, grant: Grant, stop: &dyn Fn() -> bool) -> Result<Value> {
    let pipe = pipe_name(broker.service(), grant.launch());
    let granted = broker.open_unless(grant, stop)?;
    Ok(json!({"pipe": pipe, "generation": granted.generation()}))
}

/// What a broker answered to an `open`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opened {
    /// The launch's pipe, below `\\.\pipe\`.
    pub pipe: String,
    /// The generation the broker gave the launch.
    pub generation: u64,
}

/// Everything an `open` names about a launch.
#[derive(Debug, Clone, Copy)]
pub struct Admission<'a> {
    /// The launch's id.
    pub launch: &'a str,
    /// The side of the review the launch works on.
    pub role: Role,
    /// The launch's AppContainer package SID.
    pub package: &'a str,
    /// The least generation the launch is to have.
    pub generation: u64,
    /// The task the launch works on, if any.
    pub task: Option<&'a str>,
    /// Digests of the credentials the launch must never carry.
    pub known_digests: &'a [String],
}

/// The runner's side of a control pipe.
pub struct ControlClient {
    client: pipe_client::Client,
}

impl From<pipe_client::Client> for ControlClient {
    /// A control client over `client`, whose pipe's owner was verified.
    fn from(client: pipe_client::Client) -> Self {
        Self { client }
    }
}

impl ControlClient {
    /// Connects to the control pipe `name` and verifies that the broker's
    /// account `broker` (SID text) owns it.
    pub fn connect(name: &str, broker: &str) -> Result<Self> {
        let client = pipe_client::Client::connect(name, broker)?;
        Ok(Self { client })
    }

    /// As [`ControlClient::connect`], waiting at most `busy` for the pipe's
    /// one instance when another client holds it.
    pub fn connect_within(name: &str, broker: &str, busy: Duration) -> Result<Self> {
        let client = pipe_client::Client::connect_within(name, broker, busy)?;
        Ok(Self { client })
    }

    /// Asks the broker to serve `launch`, which works as `role` and carries
    /// `package`, at a generation of at least `generation`.
    pub fn open(
        &mut self,
        launch: &str,
        role: Role,
        package: &str,
        generation: u64,
    ) -> Result<Opened> {
        self.open_for(launch, role, package, generation, None)
    }

    /// As [`ControlClient::open`], for a launch working on `task` when one
    /// is named.
    pub fn open_for(
        &mut self,
        launch: &str,
        role: Role,
        package: &str,
        generation: u64,
        task: Option<&str>,
    ) -> Result<Opened> {
        let request = Admission {
            launch,
            role,
            package,
            generation,
            task,
            known_digests: &[],
        };
        self.admit(&request)
    }

    /// Asks the broker to serve the launch `admission` describes.
    pub fn admit(&mut self, admission: &Admission<'_>) -> Result<Opened> {
        let mut request = json!({"op": "open", "launch": admission.launch,
            "role": admission.role, "package": admission.package,
            "generation": admission.generation});
        // Only what the launch has, so a broker of step 6c still parses it.
        if let Some(task) = admission.task {
            request["task"] = json!(task);
        }
        if !admission.known_digests.is_empty() {
            request["known_digests"] = json!(admission.known_digests);
        }
        let answer = self.ask(&request)?;
        let pipe = answer["pipe"].as_str().context("the broker named no pipe");
        let generation = answer["generation"].as_u64();
        let generation = generation.context("the broker gave no generation")?;
        let pipe = pipe?.to_owned();
        Ok(Opened { pipe, generation })
    }

    /// Asks the broker to stop serving `launch`; false when it served none.
    pub fn close(&mut self, launch: &str) -> Result<bool> {
        let answer = self.ask(&json!({"op": "close", "launch": launch}))?;
        answer["closed"]
            .as_bool()
            .context("the broker did not say whether it closed")
    }

    /// One exchange; a refusal by the broker is an error with its reason.
    fn ask(&mut self, request: &Value) -> Result<Value> {
        let answer = self.client.ask(request)?;
        if answer["ok"] != json!(true) {
            let why = answer["error"].as_str().unwrap_or("no reason given");
            bail!("the broker refused: {why}");
        }
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::super::broker::Halt;
    use super::super::broker::Handler;
    use super::super::token;
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    const PACKAGE: &str = "S-1-15-2-1-2-3-4-5-6-7";
    /// A package no launch of these tests holds, so only the request's
    /// own fields can be why it is refused.
    const FREE_PACKAGE: &str = "S-1-15-2-9-9-9";

    /// A handler nobody reaches: no token in these tests carries a package.
    struct Unused;

    impl Handler for Unused {
        /// Refuses: no test token carries a package, so none is admitted.
        fn serve(&self, _: &Grant, _: &mut Session<'_>, _: &Halt) -> Result<()> {
            bail!("no launch reaches this broker")
        }
    }

    /// This process's account.
    fn me() -> String {
        token::current_user_sid().unwrap()
    }

    /// A control pipe name no other test or run uses.
    fn unique() -> String {
        format!("agentc-test-control-{}", uuid::Uuid::new_v4().simple())
    }

    /// Serves the control pipe `name` of a test broker on a thread until
    /// `done` is set; the thread hands back the broker's launches.
    fn serving(name: &str, done: Arc<AtomicBool>) -> std::thread::JoinHandle<Vec<String>> {
        let broker = Broker::new("ctltest", &me(), Arc::new(Unused)).unwrap();
        let control = Control::new(name, broker, &[(&me(), Serves::Any)], None).unwrap();
        serve_until(control, done)
    }

    #[test]
    fn the_runner_opens_and_closes_launches_through_the_control_pipe() {
        let (name, done) = (unique(), Arc::new(AtomicBool::new(false)));
        let server = serving(&name, done.clone());
        let mut client = ControlClient::connect(&name, &me()).unwrap();
        let opened = client.open("l1", Role::Reviewer, PACKAGE, 4).unwrap();
        let expected = Opened {
            pipe: pipe_name("ctltest", "l1"),
            generation: 4,
        };
        assert_eq!(opened, expected);
        let again = client.open("l1", Role::Reviewer, PACKAGE, 1).unwrap();
        assert_eq!(again.generation, 5, "opened again");
        client
            .open("l2", Role::Implementer, "S-1-15-2-9", 1)
            .unwrap();
        assert!(client.close("l1").unwrap());
        assert!(!client.close("l1").unwrap(), "closed twice");
        drop(client);
        done.store(true, Ordering::SeqCst);
        assert_eq!(server.join().unwrap(), ["l2"]);
    }

    #[test]
    fn a_request_the_broker_refuses_comes_back_as_an_error_with_its_reason() {
        let (name, done) = (unique(), Arc::new(AtomicBool::new(false)));
        let server = serving(&name, done.clone());
        let mut client = ControlClient::connect(&name, &me()).unwrap();
        let forged = client.open("l", Role::Reviewer, "S-1-15-2)(A;;GA;;;WD", 1);
        assert!(forged.unwrap_err().to_string().contains("not SID text"));
        client.open("l", Role::Reviewer, PACKAGE, 1).unwrap();
        let taken = client.open("m", Role::Reviewer, PACKAGE, 1).unwrap_err();
        assert!(taken.to_string().contains("another launch's"), "{taken:#}");
        let answer = client
            .client
            .ask(&json!({"op": "open", "launch": "x"}))
            .unwrap();
        assert_eq!(answer["ok"], false, "{answer}");
        let account = client.client.ask(&json!({"op": "open", "launch": "x",
            "role": "reviewer", "package": FREE_PACKAGE, "generation": 1, "account": "S-1-5-18"}));
        assert_eq!(
            account.unwrap()["ok"],
            false,
            "an account field is not taken"
        );
        drop(client);
        done.store(true, Ordering::SeqCst);
        assert_eq!(server.join().unwrap(), ["l"]);
    }

    #[test]
    fn a_control_pipe_the_broker_does_not_own_is_never_used() {
        let (name, done) = (unique(), Arc::new(AtomicBool::new(false)));
        let server = serving(&name, done.clone());
        let stranger = "S-1-5-80-1-2-3-4-5";
        let refused = ControlClient::connect(&name, stranger).err().unwrap();
        assert!(
            refused.to_string().contains("not by the serving account"),
            "{refused:#}"
        );
        assert!(ControlClient::connect(&unique(), &me()).is_err(), "no pipe");
        done.store(true, Ordering::SeqCst);
        assert!(server.join().unwrap().is_empty());
    }

    const IMPLEMENTER: &str = "S-1-5-80-1-1-1-1-1";
    const REVIEWER: &str = "S-1-5-80-2-2-2-2-2";

    #[test]
    fn a_runner_account_opens_only_launches_of_the_roles_it_serves() {
        let roles = [Role::Implementer, Role::Reviewer];
        for role in roles {
            role_allowed(IMPLEMENTER, Some(Serves::Any), role).unwrap();
        }
        role_allowed(IMPLEMENTER, Some(Serves::Implementer), Role::Implementer).unwrap();
        role_allowed(REVIEWER, Some(Serves::Reviewer), Role::Reviewer).unwrap();
        let refusals = [
            (
                IMPLEMENTER,
                Some(Serves::Implementer),
                Role::Reviewer,
                "reviewer",
            ),
            (
                REVIEWER,
                Some(Serves::Reviewer),
                Role::Implementer,
                "implementer",
            ),
            (REVIEWER, None, Role::Reviewer, "reviewer"),
        ];
        for (account, serves, role, name) in refusals {
            let refused = role_allowed(account, serves, role).unwrap_err().to_string();
            assert!(refused.contains(account), "{refused}");
            assert!(refused.contains(name), "{refused}");
        }
    }

    #[test]
    fn a_runner_may_not_end_or_replace_another_runners_launch() {
        held_by_caller(None, REVIEWER, "l1").unwrap();
        held_by_caller(Some(REVIEWER.into()), REVIEWER, "l1").unwrap();
        let lower = REVIEWER.to_ascii_lowercase();
        held_by_caller(Some(lower), REVIEWER, "l1").unwrap();
        let refused = held_by_caller(Some(IMPLEMENTER.into()), REVIEWER, "l1").unwrap_err();
        let refused = refused.to_string();
        assert!(
            refused.contains(IMPLEMENTER) && refused.contains("l1"),
            "{refused}"
        );
    }

    #[test]
    fn a_runner_account_is_found_by_its_sid_and_an_unlisted_one_serves_nothing() {
        let served = [
            (IMPLEMENTER.to_owned(), Serves::Implementer),
            (REVIEWER.to_owned(), Serves::Reviewer),
        ];
        assert_eq!(serves_of(&served, IMPLEMENTER), Some(Serves::Implementer));
        assert_eq!(serves_of(&served, REVIEWER), Some(Serves::Reviewer));
        let lower = REVIEWER.to_ascii_lowercase();
        assert_eq!(serves_of(&served, &lower), Some(Serves::Reviewer));
        assert_eq!(serves_of(&served, "S-1-5-80-3-3-3-3-3"), None);
        assert_eq!(serves_of(&[], IMPLEMENTER), None);
    }

    #[test]
    fn a_runner_of_one_role_is_refused_the_other_through_the_pipe() {
        let (name, done) = (unique(), Arc::new(AtomicBool::new(false)));
        let broker = Broker::new("ctltest", &me(), Arc::new(Unused)).unwrap();
        let account = me();
        let served = [(account.as_str(), Serves::Reviewer)];
        let control = Control::new(&name, broker, &served, None).unwrap();
        let server = serve_until(control, done.clone());
        let mut client = ControlClient::connect(&name, &me()).unwrap();
        let refused = client.open("i", Role::Implementer, PACKAGE, 1).unwrap_err();
        assert!(
            refused.to_string().contains("implementer launch"),
            "{refused:#}"
        );
        client.open("r", Role::Reviewer, PACKAGE, 1).unwrap();
        drop(client);
        done.store(true, Ordering::SeqCst);
        assert_eq!(server.join().unwrap(), ["r"]);
    }

    /// Serves `control` on a thread until `done` is set; the thread hands
    /// back the broker's launches.
    fn serve_until(
        mut control: Control,
        done: Arc<AtomicBool>,
    ) -> std::thread::JoinHandle<Vec<String>> {
        std::thread::spawn(move || {
            let stop = || done.load(Ordering::SeqCst);
            while !stop() {
                control
                    .serve_one(Duration::from_millis(100), &stop)
                    .unwrap();
            }
            control.broker().launches()
        })
    }

    #[test]
    fn a_launch_another_runner_account_holds_is_neither_closed_nor_replaced_through_the_pipe() {
        let (name, done) = (unique(), Arc::new(AtomicBool::new(false)));
        let broker = Broker::new("ctltest", &me(), Arc::new(Unused)).unwrap();
        let mut control = Control::new(&name, broker, &[(&me(), Serves::Any)], None).unwrap();
        // The test runs as one account, so the other runner's launch is
        // opened on the broker directly, as its control session would.
        let held = Grant::new("held", Role::Implementer, IMPLEMENTER, PACKAGE, 1).unwrap();
        control.broker().open(held).unwrap();
        let server = serve_until(control, done.clone());
        let mut client = ControlClient::connect(&name, &me()).unwrap();
        let closed = client.close("held").unwrap_err().to_string();
        assert!(closed.contains(IMPLEMENTER), "{closed}");
        let replaced = client.open("held", Role::Implementer, FREE_PACKAGE, 2);
        assert!(replaced.unwrap_err().to_string().contains(IMPLEMENTER));
        drop(client);
        done.store(true, Ordering::SeqCst);
        assert_eq!(server.join().unwrap(), ["held"]);
    }

    /// Waits up to a minute for `ready`; whether it was.
    fn within_a_minute(ready: &dyn Fn() -> bool) -> bool {
        let began = std::time::Instant::now();
        while !ready() && began.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(20));
        }
        ready()
    }

    #[test]
    fn a_stop_is_seen_while_a_close_waits_for_a_session_that_does_not_end() {
        let (name, done) = (unique(), Arc::new(AtomicBool::new(false)));
        let broker = Broker::new("ctltest", &me(), Arc::new(Unused)).unwrap();
        let mut control = Control::new(&name, broker, &[(&me(), Serves::Any)], None).unwrap();
        let (go, halt) = control.broker().open_stuck("l");
        let server = serve_until(control, done.clone());
        let asked = std::thread::spawn(move || {
            let mut client = ControlClient::connect(&name, &me()).unwrap();
            client.close("l").unwrap_err().to_string()
        });
        // The close asks the session to end and then waits for it.
        let closing = within_a_minute(&|| halt.asked());
        done.store(true, Ordering::SeqCst);
        let seen = within_a_minute(&|| asked.is_finished());
        // Before the assertions, so that a failure ends the threads too.
        drop(go);
        assert!(closing, "the close never came");
        assert!(seen, "the stop waited for the close");
        assert!(asked.join().unwrap().contains("has not ended"));
        assert_eq!(server.join().unwrap(), ["l"], "left to the broker's end");
    }

    #[test]
    fn the_control_pipe_name_carries_the_service() {
        assert_eq!(control_pipe_name("egress"), "agentc-egress-control");
    }
}
