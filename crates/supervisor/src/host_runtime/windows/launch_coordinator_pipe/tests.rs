use super::super::launch_calls_pipe::LaunchCallsServer;
use super::super::token;
use super::*;
use crate::service::coordinator::launch_calls::{Answerer, Callers, MAX_LINE};
use crate::service::pipe_policy::CLIENT_ACCESS;
use serde_json::json;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::sync::Mutex;

/// This process's account.
fn me() -> String {
    token::current_user_sid().unwrap()
}

/// A pipe name no other test or run uses.
fn unique(kind: &str) -> String {
    format!(
        "agentc-test-coordinator-{kind}-{}",
        uuid::Uuid::new_v4().simple()
    )
}

/// A stop that is never asked.
fn never() -> bool {
    false
}

/// A forwarder that records each forward and answers it with `answer`, or
/// has no answer when that is `None`.
struct Recording {
    seen: Mutex<Vec<Forward>>,
    answer: Option<Value>,
}

impl Recording {
    /// A recorder answering `answer`.
    fn answering(answer: Option<Value>) -> Self {
        Self {
            seen: Mutex::default(),
            answer,
        }
    }

    /// Every forward so far.
    fn seen(&self) -> Vec<Forward> {
        self.seen.lock().unwrap().clone()
    }
}

impl Forwarder for Recording {
    fn forward(&self, forward: &Forward, _stop: &dyn Fn() -> bool) -> Result<Value> {
        self.seen.lock().unwrap().push(forward.clone());
        self.answer
            .clone()
            .context("the test's supervisor is not there")
    }
}

/// The answer `caller` gets for `line` through `forwarder`, as JSON; it
/// must be exactly one line.
fn reply(line: &[u8], caller: &Caller, forwarder: &dyn Forwarder) -> Value {
    let bytes = answer_line(line, caller, forwarder, &never);
    let newlines = bytes.iter().filter(|&&b| b == b'\n').count();
    assert!(bytes.ends_with(b"\n") && newlines == 1, "not one line");
    serde_json::from_slice(&bytes).unwrap()
}

#[test]
fn a_launch_s_pipe_is_named_after_it() {
    assert_eq!(pipe_name("l-1"), "agentc-coordinator-l-1");
}

#[test]
fn the_forward_names_the_launch_and_role_the_runner_records() {
    let recording = Recording::answering(Some(json!({"ok": true, "data": 1})));
    let implementer = Caller::new("impl-1", broker::Role::Implementer);
    reply(br#"{"op":"task"}"#, &implementer, &recording);
    let reviewer = Caller::new("rev-1", broker::Role::Reviewer);
    reply(
        br#"{"op":"checkpoint","summary":"s"}"#,
        &reviewer,
        &recording,
    );
    let claimed = br#"{"op":"task","launch":"impl-1","role":"implementer"}"#;
    let refused = reply(claimed, &reviewer, &recording);
    assert_eq!(refused["error"], "bad_request", "{refused}");
    let expected = [
        Forward {
            launch: "impl-1".into(),
            role: Role::Implementer,
            request: Request::Task {},
        },
        Forward {
            launch: "rev-1".into(),
            role: Role::Reviewer,
            request: Request::Checkpoint {
                summary: "s".into(),
            },
        },
    ];
    assert_eq!(recording.seen(), expected);
}

#[test]
fn a_line_that_is_no_request_is_answered_here_and_never_forwarded() {
    let recording = Recording::answering(Some(json!({"ok": true, "data": 1})));
    let caller = Caller::new("impl-1", broker::Role::Implementer);
    let long = [
        br#"{"op":"checkpoint","summary":""#.to_vec(),
        vec![b'a'; MAX_LINE],
    ]
    .concat();
    let lines: [&[u8]; 6] = [
        b"not json",
        br#"{"op":"submit"}"#,
        br#"{"op":"checkpoint"}"#,
        b"{}",
        b"",
        &long,
    ];
    for line in lines {
        let answer = reply(line, &caller, &recording);
        assert_eq!(answer["ok"], false, "{answer}");
        assert_eq!(answer["error"], "bad_request", "{answer}");
    }
    assert!(
        recording.seen().is_empty(),
        "a malformed line was forwarded"
    );
}

#[test]
fn the_supervisor_s_answer_goes_back_unchanged() {
    let caller = Caller::new("impl-1", broker::Role::Implementer);
    let answers = [
        json!({"ok": true, "data": {"task": {"id": "t-1", "title": "x\ny"}}}),
        json!({"ok": false, "error": "not_held", "message": "the host holds no attempt"}),
        json!({"ok": false, "error": "coordinator_refused", "message": "refused (stale)"}),
    ];
    for answer in answers {
        let recording = Recording::answering(Some(answer.clone()));
        let bytes = answer_line(br#"{"op":"task"}"#, &caller, &recording, &never);
        assert_eq!(bytes, format!("{answer}\n").into_bytes());
    }
}

#[test]
fn no_answer_or_something_that_is_no_answer_is_coordinator_unavailable() {
    let caller = Caller::new("impl-1", broker::Role::Implementer);
    let given = [
        None,
        Some(json!([1])),
        Some(json!({"ok": "yes"})),
        Some(json!({})),
    ];
    for answer in given {
        let recording = Recording::answering(answer.clone());
        let replied = reply(br#"{"op":"task"}"#, &caller, &recording);
        assert_eq!(replied["error"], "coordinator_unavailable", "{answer:?}");
        assert_eq!(recording.seen().len(), 1, "it was forwarded");
    }
    let unrouted = reply(br#"{"op":"task"}"#, &caller, &Unrouted);
    assert_eq!(unrouted["error"], "coordinator_unavailable");
}

#[test]
fn a_supervisor_that_is_not_there_is_coordinator_unavailable_at_once() {
    let route = Route::new(&unique("absent"), &me()).unwrap();
    let caller = Caller::new("impl-1", broker::Role::Implementer);
    let started = Instant::now();
    let replied = reply(br#"{"op":"task"}"#, &caller, &route);
    assert_eq!(replied["error"], "coordinator_unavailable", "{replied}");
    assert!(started.elapsed() < Duration::from_secs(5), "it waited");
}

#[test]
fn a_route_takes_only_a_plain_pipe_name_and_sid_text() {
    assert!(Route::new("agentc-supervisor-launch-calls", &me()).is_ok());
    assert!(Route::new(r"..\other", &me()).is_err());
    assert!(Route::new("agentc-supervisor-launch-calls", "Everyone").is_err());
}

#[test]
fn a_pipe_another_account_owns_is_never_sent_a_forward() {
    let name = unique("owner");
    let mut pipe = owned_pipe(&name);
    // The pipe is served while the forward is tried, and is told whether a
    // client got as far as being admitted with its bytes.
    let watched = std::thread::spawn(move || {
        let accepted = pipe.accept(Duration::from_secs(2)).unwrap();
        matches!(accepted, Accepted::Client(_))
    });
    let route = Route::new(&name, "S-1-5-21-111-222-333-1111").unwrap();
    let route = route.within(Duration::from_secs(1));
    let caller = Caller::new("impl-1", broker::Role::Implementer);
    let replied = reply(br#"{"op":"task"}"#, &caller, &route);
    assert_eq!(replied["error"], "coordinator_unavailable", "{replied}");
    let admitted = watched.join().unwrap();
    assert!(!admitted, "a forward reached a pipe of the wrong owner");
}

/// The pipe `name` as the supervisor makes its launch-calls pipe: this
/// account owns it, whatever the session's default owner, and is served.
fn owned_pipe(name: &str) -> Pipe {
    Pipe::control(name, &me(), &[&me()], None).unwrap()
}

/// Serves the pipe `name` to one client that is read from and never
/// answered, holding the session for `hold`.
fn silent_supervisor(name: &str, hold: Duration) -> std::thread::JoinHandle<bool> {
    let mut pipe = owned_pipe(name);
    std::thread::spawn(move || {
        let Accepted::Client(mut session) = pipe.accept(Duration::from_secs(10)).unwrap() else {
            return false;
        };
        let read = matches!(
            session.read_line(Duration::from_secs(5)),
            Ok(Line::Request(_))
        );
        std::thread::sleep(hold);
        read
    })
}

#[test]
fn a_supervisor_that_never_answers_is_given_up_at_the_patience() {
    let name = unique("silent");
    let server = silent_supervisor(&name, Duration::from_secs(3));
    let route = Route::new(&name, &me())
        .unwrap()
        .within(Duration::from_millis(500));
    let caller = Caller::new("impl-1", broker::Role::Implementer);
    let started = Instant::now();
    let replied = reply(br#"{"op":"task"}"#, &caller, &route);
    let took = started.elapsed();
    assert_eq!(replied["error"], "coordinator_unavailable", "{replied}");
    assert!(took < Duration::from_secs(2), "it waited {took:?}");
    assert!(server.join().unwrap(), "the forward was not sent");
}

#[test]
fn a_forward_is_given_up_once_the_launch_ends() {
    let name = unique("ending");
    let server = silent_supervisor(&name, Duration::from_secs(3));
    let route = Route::new(&name, &me()).unwrap();
    let forward = Caller::new("impl-1", broker::Role::Implementer).forward(Request::Task {});
    let started = Instant::now();
    let stop = || started.elapsed() > Duration::from_millis(300);
    let refused = route.forward(&forward, &stop);
    let took = started.elapsed();
    assert!(refused.is_err(), "the supervisor never answered");
    assert!(took < Duration::from_secs(2), "it waited {took:?}");
    assert!(server.join().unwrap(), "the forward was not sent");
}

/// An answerer that answers every call with its launch and role.
struct Echo;

impl Answerer for Echo {
    fn answer(&self, forward: &Forward) -> Answer {
        Answer::Data(json!({"launch": forward.launch, "role": forward.role}))
    }
}

/// Serves the supervisor's launch-calls pipe `name` to this account, as
/// the implementer runner's, until `done` is set.
fn supervisor(name: &str, done: Arc<AtomicBool>) -> std::thread::JoinHandle<()> {
    let callers = Callers::new(&me(), None).unwrap();
    let mut server = LaunchCallsServer::new(name, &me(), callers, Arc::new(Echo), None).unwrap();
    std::thread::spawn(move || {
        let stop = || done.load(Ordering::SeqCst);
        while !stop() {
            server.serve_one(Duration::from_millis(100), &stop).unwrap();
        }
    })
}

#[test]
fn the_supervisor_s_pipe_answers_each_forward_on_a_connection_closed_after_it() {
    let (name, done) = (unique("supervisor"), Arc::new(AtomicBool::new(false)));
    let served = supervisor(&name, done.clone());
    let route = Route::new(&name, &me()).unwrap();
    let implementer = Caller::new("impl-1", broker::Role::Implementer);
    let started = Instant::now();
    let answered = reply(br#"{"op":"task"}"#, &implementer, &route);
    let expected = json!({"ok": true, "data": {"launch": "impl-1", "role": "implementer"}});
    assert_eq!(answered, expected);
    // The supervisor's one instance waits for a client to leave after its
    // answer, so a second forward this soon shows the first one closed.
    let reviewer = Caller::new("rev-1", broker::Role::Reviewer);
    let refused = reply(br#"{"op":"task"}"#, &reviewer, &route);
    assert_eq!(refused["error"], "wrong_role", "{refused}");
    let took = started.elapsed();
    assert!(
        took < Duration::from_secs(4),
        "a connection was held: {took:?}"
    );
    done.store(true, Ordering::SeqCst);
    served.join().unwrap();
}

/// Opens the pipe `name` as a launch would.
fn open(name: &str) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.access_mode(CLIENT_ACCESS);
    options.open(pipe_path(name).unwrap())
}

#[test]
fn a_launch_is_answered_line_by_line_and_the_pipe_is_gone_once_stopped() {
    let (name, me) = (unique("served"), me());
    let make = |wake| Ok(vec![Pipe::create(&name, &me, &me, Some(wake))?]);
    let recording = Arc::new(Recording::answering(Some(json!({"ok": true, "data": 7}))));
    let caller = Caller::new("impl-1", broker::Role::Implementer);
    let server = Server::with_pipes(make, caller, recording.clone()).unwrap();
    let mut launch = open(&name).unwrap();
    launch.write_all(b"{\"op\":\"task\"}\nnot json\n").unwrap();
    let mut reader = BufReader::new(launch);
    let mut lines = [String::new(), String::new()];
    for line in &mut lines {
        reader.read_line(line).unwrap();
    }
    assert_eq!(lines[0], "{\"data\":7,\"ok\":true}\n");
    assert!(lines[1].contains("bad_request"), "{}", lines[1]);
    assert_eq!(recording.seen().len(), 1);
    drop(reader);
    let started = Instant::now();
    server.stop();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "stopping waited"
    );
    let gone = open(&name).unwrap_err();
    assert_eq!(gone.raw_os_error(), Some(2), "{gone}");
}

#[test]
fn the_runner_s_account_without_the_launch_s_package_is_written_nothing() {
    // The access list lets the runner's account connect; this process
    // carries no package, so admission refuses it. An admitted client
    // would be answered, since an unrouted pipe answers every call.
    let (launch_id, me) = (format!("adm-{}", uuid::Uuid::new_v4().simple()), me());
    let package = "S-1-15-2-1-2-3-4-5-6-7";
    let caller = Caller::new(&launch_id, broker::Role::Implementer);
    let server = Server::start(caller, (&me, package), None).unwrap();
    let mut launch = open(&pipe_name(&launch_id)).unwrap();
    let _ = launch.write_all(b"{\"op\":\"task\"}\n");
    let mut answer = Vec::new();
    let _ = launch.read_to_end(&mut answer);
    assert!(answer.is_empty(), "{}", String::from_utf8_lossy(&answer));
    server.stop();
}

/// An unrouted coordinator pipe `name` for implementer launch `impl-1`,
/// made for this account alone.
fn unrouted(name: &str) -> Server {
    let me = me();
    let make = |wake| Ok(vec![Pipe::create(name, &me, &me, Some(wake))?]);
    let caller = Caller::new("impl-1", broker::Role::Implementer);
    Server::with_pipes(make, caller, Arc::new(Unrouted)).unwrap()
}

/// How long stopping takes once a launch has written far more lines than
/// the pipe holds and never read an answer.
fn stop_after_a_flood() -> Duration {
    let name = unique("flood");
    let server = unrouted(&name);
    let mut launch = open(&name).unwrap();
    std::thread::spawn(move || {
        let _ = launch.write_all(&b"x\n".repeat(400_000));
        std::thread::sleep(Duration::from_secs(15));
    });
    std::thread::sleep(Duration::from_secs(1));
    let started = Instant::now();
    server.stop();
    started.elapsed()
}

/// How long stopping takes once a launch has read the answer to each of
/// its lines.
fn stop_after_reading() -> Duration {
    let name = unique("reading");
    let server = unrouted(&name);
    let mut launch = BufReader::new(open(&name).unwrap());
    for _ in 0..100 {
        launch.get_mut().write_all(b"x\n").unwrap();
        launch.read_line(&mut String::new()).unwrap();
    }
    let started = Instant::now();
    server.stop();
    started.elapsed()
}

#[test]
fn a_launch_that_never_reads_its_answers_does_not_hold_the_stop() {
    let read = stop_after_reading();
    assert!(read < Duration::from_secs(1), "stop was held {read:?}");
    let unread = stop_after_a_flood();
    assert!(unread < Duration::from_secs(1), "stop was held {unread:?}");
}

/// Serves the pipe `name` first to a client that holds its one instance
/// until `free_at` after `started`, then waits up to two seconds for
/// another client's request; whether one came.
fn held_supervisor(name: &str, started: Instant, free_at: Duration) -> JoinHandle<bool> {
    let mut pipe = owned_pipe(name);
    std::thread::spawn(move || {
        let held = pipe.accept(Duration::from_secs(2)).unwrap();
        assert!(matches!(held, Accepted::Client(_)), "the holder never came");
        std::thread::sleep((started + free_at).saturating_duration_since(Instant::now()));
        drop(held);
        let Ok(Accepted::Client(mut next)) = pipe.accept(Duration::from_secs(2)) else {
            return false;
        };
        matches!(next.read_line(Duration::from_secs(1)), Ok(Line::Request(_)))
    })
}

/// [`held_supervisor`] on the pipe `name` with its holder connected: the
/// supervisor's thread, and the holder to drop once the test is done.
fn busy_supervisor(
    name: &str,
    started: Instant,
    free_at: Duration,
) -> (JoinHandle<bool>, std::fs::File) {
    let server = held_supervisor(name, started, free_at);
    let mut holder = open(name).unwrap();
    holder.write_all(b"{\"op\":\"hold\"}\n").unwrap();
    (server, holder)
}

/// Whether the supervisor receives a forward made while another client
/// holds its pipe's one instance for 600 ms, when the launch ends at
/// `ends` (never when `None`).
fn received_while_busy(ends: Option<Duration>) -> bool {
    let (name, started) = (unique("busy"), Instant::now());
    let (server, holder) = busy_supervisor(&name, started, Duration::from_millis(600));
    let route = Route::new(&name, &me()).unwrap();
    let forward = Caller::new("impl-1", broker::Role::Implementer).forward(Request::Task {});
    let stop = || ends.is_some_and(|at| started.elapsed() > at);
    let _ = route.forward(&forward, &stop);
    drop(holder);
    server.join().unwrap()
}

/// Whether the supervisor receives a request asked while another client
/// holds its pipe's one instance for 600 ms, when the ask is given up at
/// `given_up_at` (never when `None`): late enough that the wait for the
/// instance during which it frees has already begun.
fn asked_while_busy(given_up_at: Option<Duration>) -> bool {
    let (name, started) = (unique("asked"), Instant::now());
    let (server, holder) = busy_supervisor(&name, started, Duration::from_millis(600));
    let given_up = Arc::new(AtomicBool::new(false));
    if let Some(at) = given_up_at {
        let flag = given_up.clone();
        std::thread::spawn(move || {
            std::thread::sleep(at.saturating_sub(started.elapsed()));
            flag.store(true, Ordering::SeqCst);
        });
    }
    let (owner, deadline) = (me(), started + Duration::from_secs(5));
    let _ = ask_supervisor((&name, &owner), &json!({}), deadline, &given_up);
    drop(holder);
    server.join().unwrap()
}

#[test]
fn an_ask_given_up_while_it_waits_for_the_busy_instance_is_never_sent() {
    assert!(asked_while_busy(None), "the request was not sent");
    let given_up = asked_while_busy(Some(Duration::from_millis(550)));
    assert!(!given_up, "a request given up was sent");
}

#[test]
fn an_ask_already_given_up_does_not_wait_for_a_busy_instance() {
    let (name, started) = (unique("waits"), Instant::now());
    let (server, holder) = busy_supervisor(&name, started, Duration::from_millis(1500));
    let (owner, deadline) = (me(), started + Duration::from_secs(5));
    let given_up = AtomicBool::new(true);
    let refused = ask_supervisor((&name, &owner), &json!({}), deadline, &given_up);
    let took = started.elapsed();
    assert!(refused.is_err(), "a request given up was answered");
    assert!(took < Duration::from_millis(1000), "it waited {took:?}");
    assert!(!server.join().unwrap(), "a request given up was sent");
    drop(holder);
}

#[test]
fn a_forward_given_up_while_the_supervisor_is_busy_is_never_sent() {
    assert!(received_while_busy(None), "the forward was not sent");
    let ended = received_while_busy(Some(Duration::from_millis(300)));
    assert!(!ended, "a forward given up was sent");
}
