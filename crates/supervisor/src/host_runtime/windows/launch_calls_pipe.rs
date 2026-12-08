//! The supervisor's launch-calls pipe (step 8c), which takes a runner's
//! forward of a launch's coordinator call ([`launch_calls::Forward`]) and
//! answers it.
//!
//! The supervisor's account owns the pipe ([`Pipe::control`]) and only the
//! two runner accounts are served ([`Callers`]); every other account is
//! refused and nothing is written to it. The account Windows reports for
//! the client fixes the role it may speak for: a forward naming the other
//! role is refused before the [`Answerer`] sees it
//! ([`launch_calls::respond`]).
//!
//! Each connection carries one forward line and gets one answer line. The
//! server then waits up to [`LEAVE_PATIENCE`] for the runner to read the
//! answer and leave, discarding anything more it sends, and ends the
//! connection, so one runner cannot hold the pipe's one instance from the
//! other for long. A client that sends no complete line within
//! [`LINE_PATIENCE`] gets no answer; a line longer than
//! [`launch_calls::MAX_LINE`] is refused unparsed, after [`Session`] has
//! buffered it (up to its own limit). No call is made on a guess. A call
//! whose answering panics is answered `coordinator_unavailable`, and the
//! server goes on to the next connection ([`launch_calls::respond`]).
use super::pipe::{Accepted, Line, Pipe, Received, Session};
use crate::service::coordinator::launch_calls::{self, Answerer, Callers};
use anyhow::{Context, Result};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HANDLE;

/// How long a connected runner may take to send its whole forward line.
pub const LINE_PATIENCE: Duration = Duration::from_secs(5);
/// How long one wait for the rest of a line lasts before the server looks
/// whether it should stop.
const TICK: Duration = Duration::from_millis(250);
/// How long the server waits, after its answer, for the runner to read it
/// and leave.
pub const LEAVE_PATIENCE: Duration = Duration::from_secs(5);
/// The most bytes one read takes from a runner that writes after its
/// forward; they are discarded.
const DISCARD_BYTES: usize = 8192;

/// The supervisor's side of the launch-calls pipe.
pub struct LaunchCallsServer {
    pipe: Pipe,
    callers: Callers,
    answerer: Arc<dyn Answerer>,
}

impl LaunchCallsServer {
    /// Serves the pipe `name`, owned by the supervisor's account
    /// `supervisor` (SID text), to the runner accounts of `callers`,
    /// answering through `answerer`; `wake` interrupts waits.
    pub fn new(
        name: &str,
        supervisor: &str,
        callers: Callers,
        answerer: Arc<dyn Answerer>,
        wake: Option<HANDLE>,
    ) -> Result<Self> {
        let pipe = Pipe::control(name, supervisor, &callers.accounts(), wake)
            .with_context(|| format!("create the launch-calls pipe {name}"))?;
        Ok(Self {
            pipe,
            callers,
            answerer,
        })
    }

    /// Waits up to `patience` for a runner and answers its one forward,
    /// unless `stop` says to stop first. A refused client is reported and
    /// nothing is written to it.
    pub fn serve_one(&mut self, patience: Duration, stop: &dyn Fn() -> bool) -> Result<()> {
        let served = (&self.callers, self.answerer.as_ref());
        match self.pipe.accept(patience)? {
            Accepted::Client(mut session) => answer_one(served, &mut session, stop),
            Accepted::Refused(refusal) => {
                eprintln!("agentc-supervisor: launch-calls pipe: {refusal}");
                Ok(())
            }
            Accepted::Idle => Ok(()),
        }
    }
}

/// Reads one forward line from `session`, writes its answer and waits for
/// the client to leave. A client that leaves, stays silent past
/// [`LINE_PATIENCE`] or sends too long a line gets no call made for it.
fn answer_one(
    (callers, answerer): (&Callers, &dyn Answerer),
    session: &mut Session<'_>,
    stop: &dyn Fn() -> bool,
) -> Result<()> {
    let caller = callers.role_of(&session.client().account);
    let Some(line) = read_forward(session, stop)? else {
        return Ok(());
    };
    let answer = launch_calls::respond(answerer, caller, &line);
    let mut text = answer.to_json().to_string();
    text.push('\n');
    session.write_all(text.as_bytes())?;
    await_leaving(session)
}

/// Waits up to [`LEAVE_PATIENCE`] for the client to leave, discarding
/// whatever else it sends: disconnecting a pipe discards what the client
/// has not read yet, so the answer must be read before the session ends.
fn await_leaving(session: &mut Session<'_>) -> Result<()> {
    let deadline = Instant::now() + LEAVE_PATIENCE;
    while Instant::now() < deadline {
        if session.read(DISCARD_BYTES, TICK)? == Received::Closed {
            break;
        }
    }
    Ok(())
}

/// The client's first line, or `None` when it left, stayed silent past
/// [`LINE_PATIENCE`] or the server is stopping.
fn read_forward(session: &mut Session<'_>, stop: &dyn Fn() -> bool) -> Result<Option<Vec<u8>>> {
    let deadline = Instant::now() + LINE_PATIENCE;
    while !stop() && Instant::now() < deadline {
        match session.read_line(TICK)? {
            Line::Request(line) => return Ok(Some(line)),
            Line::Idle => continue,
            Line::Closed => break,
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::super::pipe_client::Client;
    use super::super::token;
    use super::*;
    use crate::service::coordinator::launch_calls::{Answer, Forward};
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    /// An answerer that answers every call with its launch, counting them.
    #[derive(Default)]
    struct Echo(AtomicU32);

    impl Answerer for Echo {
        fn answer(&self, forward: &Forward) -> Answer {
            self.0.fetch_add(1, Ordering::SeqCst);
            Answer::Data(json!(forward.launch))
        }
    }

    /// This process's account.
    fn me() -> String {
        token::current_user_sid().unwrap()
    }

    /// A pipe name no other test or run uses.
    fn unique() -> String {
        format!("agentc-test-launch-calls-{}", uuid::Uuid::new_v4().simple())
    }

    /// Serves the pipe `name` to `callers` on a thread until `done` is set.
    fn serving(
        name: &str,
        callers: Callers,
        answerer: Arc<dyn Answerer>,
        done: Arc<AtomicBool>,
    ) -> std::thread::JoinHandle<()> {
        let mut server = LaunchCallsServer::new(name, &me(), callers, answerer, None).unwrap();
        std::thread::spawn(move || {
            let stop = || done.load(Ordering::SeqCst);
            while !stop() {
                server.serve_one(Duration::from_millis(100), &stop).unwrap();
            }
        })
    }

    /// Asks the pipe `name` with `request` on a connection of its own.
    fn ask(name: &str, request: &Value) -> Result<Value> {
        Client::connect(name, &me())?.ask(request)
    }

    /// A forward of a task read from launch `l1` in `role`.
    fn task_from(role: &str) -> Value {
        json!({"launch": "l1", "role": role, "request": {"op": "task"}})
    }

    #[test]
    fn a_runner_is_answered_once_per_connection_for_its_own_role_only() {
        let (name, done) = (unique(), Arc::new(AtomicBool::new(false)));
        let echo = Arc::new(Echo::default());
        let callers = Callers::new(&me(), Some("S-1-5-80-1-2-3-4-5")).unwrap();
        let server = serving(&name, callers, echo.clone(), done.clone());
        let answered = ask(&name, &task_from("implementer")).unwrap();
        assert_eq!(answered, json!({"ok": true, "data": "l1"}));
        let other_role = ask(&name, &task_from("reviewer")).unwrap();
        assert_eq!(other_role["error"], "wrong_role", "{other_role}");
        let malformed = ask(&name, &json!({"launch": "l1"})).unwrap();
        assert_eq!(malformed["error"], "bad_request", "{malformed}");
        assert_eq!(echo.0.load(Ordering::SeqCst), 1);
        done.store(true, Ordering::SeqCst);
        server.join().unwrap();
    }

    #[test]
    fn an_account_that_is_neither_runner_is_refused_even_when_it_owns_the_pipe() {
        let (name, done) = (unique(), Arc::new(AtomicBool::new(false)));
        let echo = Arc::new(Echo::default());
        let runners = Callers::new("S-1-5-80-1-2-3-4-5", Some("S-1-5-80-1-2-3-4-6")).unwrap();
        let server = serving(&name, runners, echo.clone(), done.clone());
        assert!(
            ask(&name, &task_from("implementer")).is_err(),
            "the owner is no runner"
        );
        assert_eq!(echo.0.load(Ordering::SeqCst), 0);
        done.store(true, Ordering::SeqCst);
        server.join().unwrap();
    }

    /// An answerer whose first answer panics and whose later answers are
    /// each call's launch.
    #[derive(Default)]
    struct PanicsOnce(AtomicBool);

    impl Answerer for PanicsOnce {
        fn answer(&self, forward: &Forward) -> Answer {
            if !self.0.swap(true, Ordering::SeqCst) {
                panic!("the first answer panics");
            }
            Answer::Data(json!(forward.launch))
        }
    }

    #[test]
    fn a_call_whose_answer_panics_is_refused_and_the_pipe_answers_the_next() {
        let (name, done) = (unique(), Arc::new(AtomicBool::new(false)));
        let callers = Callers::new(&me(), None).unwrap();
        let answerer = Arc::new(PanicsOnce::default());
        let server = serving(&name, callers, answerer, done.clone());
        let refused = ask(&name, &task_from("implementer")).unwrap();
        assert_eq!(refused["error"], "coordinator_unavailable", "{refused}");
        let answered = ask(&name, &task_from("implementer")).unwrap();
        assert_eq!(answered, json!({"ok": true, "data": "l1"}));
        done.store(true, Ordering::SeqCst);
        server.join().unwrap();
    }

    #[test]
    fn windows_takes_a_pipe_name_in_another_case_for_the_same_pipe() {
        let name = unique();
        let callers = || Callers::new("S-1-5-80-1-2-3-4-5", None).unwrap();
        let server = |name: &str| {
            let echo = Arc::new(Echo::default());
            LaunchCallsServer::new(name, &me(), callers(), echo, None)
        };
        let _first = server(&name).unwrap();
        assert!(server(&format!("{name}-other")).is_ok(), "another name");
        assert!(server(&name.to_uppercase()).is_err(), "the same name");
    }

    /// An answerer whose every answer's data is this many bytes of text.
    struct Sized(usize);

    impl Answerer for Sized {
        fn answer(&self, _forward: &Forward) -> Answer {
            Answer::Data(json!("x".repeat(self.0)))
        }
    }

    /// Sends `request` on the pipe `name` and reads the answer line only
    /// after `pause`, as a busy runner might.
    fn ask_slowly(name: &str, request: &Value, pause: Duration) -> Result<Value> {
        use std::io::{BufRead, BufReader, Write};
        use std::os::windows::fs::OpenOptionsExt;
        let path = crate::service::pipe_policy::pipe_path(name)?;
        let mut options = std::fs::OpenOptions::new();
        options.access_mode(crate::service::pipe_policy::CLIENT_ACCESS);
        let mut pipe = options.open(path)?;
        pipe.write_all(format!("{request}\n").as_bytes())?;
        std::thread::sleep(pause);
        let mut answer = Vec::new();
        BufReader::new(pipe).read_until(b'\n', &mut answer)?;
        Ok(serde_json::from_slice(&answer)?)
    }

    #[test]
    fn a_runner_that_reads_slowly_still_gets_the_whole_answer() {
        // One answer fits the pipe's buffer, so writing it ends before the
        // runner reads; the other is many times larger.
        for size in [16 * 1024, 1024 * 1024] {
            let (name, done) = (unique(), Arc::new(AtomicBool::new(false)));
            let callers = Callers::new(&me(), None).unwrap();
            let server = serving(&name, callers, Arc::new(Sized(size)), done.clone());
            let pause = Duration::from_millis(500);
            let answer = ask_slowly(&name, &task_from("implementer"), pause);
            let length = answer.map(|a| a["data"].as_str().map_or(0, str::len));
            assert_eq!(length.ok(), Some(size), "{size} bytes");
            done.store(true, Ordering::SeqCst);
            server.join().unwrap();
        }
    }
}
