//! A launch's coordinator pipe (step 8c): the one way a launch reaches the
//! coordinator, since no launch holds a coordinator token.
//!
//! A launch whose `prepare` asks for one gets the pipe [`pipe_name`] with
//! [`INSTANCES`] instances, each served by its own thread, and is told the
//! pipe's path in [`VARIABLE`]. An instance admits only a token of the
//! runner's account that carries the launch's own package
//! ([`Pipe::package_instances`]): another launch's package, a candidate's
//! and a token without a package are refused and written nothing.
//!
//! An admitted launch writes one request line at a time
//! ([`launch_calls::Request`]) and reads one answer line
//! ([`launch_calls::Answer`]) for each. A line that is no request is
//! answered `bad_request` here and goes no further. Any other is passed to
//! the supervisor's launch-calls pipe ([`super::launch_calls_pipe`]) as a
//! [`Forward`] whose launch and role are the runner's own records of the
//! launch ([`Caller`]), never anything the launch wrote, on a connection of
//! its own that is closed once the answer is read; the supervisor's answer
//! goes back to the launch as it came. A supervisor that cannot be reached,
//! whose pipe another account owns, that answers with something other than
//! an answer, or that does not answer within [`ANSWER_PATIENCE`] is
//! answered `coordinator_unavailable` here, as is every call of a runner
//! configured with no supervisor. A launch that sends no whole line within
//! [`LINE_PATIENCE`] is disconnected.
//!
//! The threads end with the launch: [`Server::stop`] wakes them, gives up a
//! forward still waiting and joins them, after which the pipe's name is
//! gone. A pipe belongs to the runner process that serves it and
//! ends with that process, so an earlier runner's launch has none.
use super::broker;
use super::candidate_pipe::Stop;
use super::pipe::{Accepted, Line, Pipe, Session};
use super::pipe_client::Client;
use crate::service::coordinator::launch_calls::{Answer, Forward, Refusal, Request, Role};
use crate::service::pipe_policy::{checked_sid, pipe_path};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{ERROR_PIPE_BUSY, HANDLE};
use windows_sys::Win32::System::IO::CancelSynchronousIo;

/// The variable a launch is told its coordinator pipe's full path in.
pub const VARIABLE: &str = "AGENTC_COORDINATOR_PIPE";
/// How many calls of one launch are served at once.
pub const INSTANCES: u32 = 2;
/// How long one wait for a client, a line or an answer lasts before the
/// thread looks whether it is asked to stop.
const TICK: Duration = Duration::from_millis(250);
/// How long an admitted launch may take to send a whole line, after it
/// connected or after its last answer.
pub const LINE_PATIENCE: Duration = Duration::from_secs(10);
/// The longest one forward may take: reaching the supervisor's pipe,
/// sending the forward and reading the answer, which may wait for a read
/// over HTTPS or a run of the coordinator CLI.
pub const ANSWER_PATIENCE: Duration = Duration::from_secs(120);
/// One wait for the supervisor pipe's one instance while another runner's
/// forward holds it; such a wait cannot be cancelled, so it is kept short
/// and repeated until [`ANSWER_PATIENCE`] runs out.
const BUSY_SLICE: Duration = Duration::from_millis(250);
/// How long a forward that is given up is cancelled for before its thread
/// is left to end by itself.
const CANCEL_PATIENCE: Duration = Duration::from_millis(250);

/// The name of `launch`'s coordinator pipe below `\\.\pipe\`.
pub fn pipe_name(launch: &str) -> String {
    format!("agentc-coordinator-{launch}")
}

/// The launch a coordinator pipe serves, as the runner's own records name
/// it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    launch: String,
    role: Role,
}

impl Caller {
    /// The launch `launch`, which the runner journaled in `role`.
    pub fn new(launch: &str, role: broker::Role) -> Self {
        let role = match role {
            broker::Role::Implementer => Role::Implementer,
            broker::Role::Reviewer => Role::Reviewer,
        };
        Self {
            launch: launch.to_owned(),
            role,
        }
    }

    /// The forward of `request`, naming this launch and its role.
    fn forward(&self, request: Request) -> Forward {
        Forward {
            launch: self.launch.clone(),
            role: self.role,
            request,
        }
    }
}

/// Passes a launch's forward on and brings back the answer.
trait Forwarder: Send + Sync {
    /// The answer to `forward`, or an error when there is none, including
    /// when `stop` says the launch is ending before it came.
    fn forward(&self, forward: &Forward, stop: &dyn Fn() -> bool) -> Result<Value>;
}

/// The supervisor's launch-calls pipe as a runner reaches it.
#[derive(Debug, Clone)]
pub struct Route {
    pipe: String,
    supervisor: String,
    patience: Duration,
}

impl Route {
    /// The pipe `pipe` below `\\.\pipe\`, which is used only when the
    /// account `supervisor` (SID text) owns it; each forward may take
    /// [`ANSWER_PATIENCE`].
    pub fn new(pipe: &str, supervisor: &str) -> Result<Self> {
        pipe_path(pipe)?;
        Ok(Self {
            pipe: pipe.to_owned(),
            supervisor: checked_sid(supervisor)?.to_owned(),
            patience: ANSWER_PATIENCE,
        })
    }

    /// This route, giving each forward `patience` instead.
    #[cfg(test)]
    fn within(self, patience: Duration) -> Self {
        Self { patience, ..self }
    }
}

impl Forwarder for Route {
    /// Asks the supervisor on a thread of its own and waits for it in
    /// [`TICK`]s, up to the route's patience or until `stop` says to stop;
    /// a forward given up then is cancelled.
    fn forward(&self, forward: &Forward, stop: &dyn Fn() -> bool) -> Result<Value> {
        let request = serde_json::to_value(forward)?;
        let deadline = Instant::now() + self.patience;
        let (sender, receiver) = mpsc::channel();
        let worker = Worker::ask(self, request, deadline, sender);
        await_answer(&receiver, &worker, deadline, stop)
    }
}

/// The forwarder of a runner configured with no supervisor.
struct Unrouted;

impl Forwarder for Unrouted {
    /// Has no answer for any forward.
    fn forward(&self, _forward: &Forward, _stop: &dyn Fn() -> bool) -> Result<Value> {
        bail!("this runner forwards coordinator calls to no supervisor")
    }
}

/// A thread asking the supervisor, and the flag that tells it to give up.
struct Worker {
    thread: JoinHandle<()>,
    given_up: Arc<AtomicBool>,
}

impl Worker {
    /// Starts a thread that sends `request` to `route`'s supervisor, trying
    /// until `deadline`, and sends what came of it on `sender`.
    fn ask(
        route: &Route,
        request: Value,
        deadline: Instant,
        sender: Sender<Result<Value>>,
    ) -> Self {
        let (pipe, owner) = (route.pipe.clone(), route.supervisor.clone());
        let given_up = Arc::new(AtomicBool::new(false));
        let flag = given_up.clone();
        let thread = std::thread::spawn(move || {
            let asked = ask_supervisor((&pipe, &owner), &request, deadline, &flag);
            let _ = sender.send(asked);
        });
        Self { thread, given_up }
    }

    /// Tells the thread to give up and cancels its blocking pipe I/O
    /// until it ends or [`CANCEL_PATIENCE`] passes; a thread still running
    /// then ends by itself once the supervisor answers or goes.
    fn give_up(&self) {
        self.given_up.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + CANCEL_PATIENCE;
        while !self.thread.is_finished() && Instant::now() < deadline {
            // SAFETY: the handle is the worker thread's own and outlives the
            // call; cancelling I/O it is not doing has no effect.
            unsafe { CancelSynchronousIo(self.thread.as_raw_handle()) };
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// The worker's answer, once it comes before `deadline` and before `stop`
/// says to stop; otherwise the worker is given up and this is an error.
fn await_answer(
    receiver: &Receiver<Result<Value>>,
    worker: &Worker,
    deadline: Instant,
    stop: &dyn Fn() -> bool,
) -> Result<Value> {
    while !stop() && Instant::now() < deadline {
        match receiver.recv_timeout(TICK) {
            Ok(answer) => return answer,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => bail!("the forward ended unheard"),
        }
    }
    worker.give_up();
    bail!("the supervisor did not answer in time, or the launch is ending")
}

/// Sends `request` on a new connection to the pipe `pipe`, which `owner`
/// must own, and reads one answer. A forward given up before its
/// connection is made is never sent. The connection closes when this
/// returns, as the supervisor's pipe expects once its answer is read.
fn ask_supervisor(
    (pipe, owner): (&str, &str),
    request: &Value,
    deadline: Instant,
    given_up: &AtomicBool,
) -> Result<Value> {
    let mut client = reach(pipe, owner, deadline, given_up)?;
    still_wanted(given_up)?;
    client.ask(request)
}

/// A connection to the pipe `pipe`, owned by `owner`. While every instance
/// is busy it is tried again until `deadline`; any other failure ends the
/// try at once, and a forward given up is not tried again.
fn reach(pipe: &str, owner: &str, deadline: Instant, given_up: &AtomicBool) -> Result<Client> {
    loop {
        still_wanted(given_up)?;
        match Client::connect_within(pipe, owner, BUSY_SLICE) {
            Err(error) if busy(&error) && Instant::now() < deadline => {}
            reached => return reached,
        }
    }
}

/// An error once the forward is given up, so nothing more is done for it.
fn still_wanted(given_up: &AtomicBool) -> Result<()> {
    if given_up.load(Ordering::SeqCst) {
        bail!("the forward was given up");
    }
    Ok(())
}

/// Whether `error` says every instance of the pipe is serving a client.
fn busy(error: &anyhow::Error) -> bool {
    os_error(error) == i32::try_from(ERROR_PIPE_BUSY).ok()
}

/// The Windows error code in `error`'s chain, if there is one.
fn os_error(error: &anyhow::Error) -> Option<i32> {
    let io = |cause: &(dyn std::error::Error + 'static)| {
        cause.downcast_ref::<std::io::Error>()?.raw_os_error()
    };
    error.chain().find_map(io)
}

/// The answer line, newline included, for the line `line` the launch
/// `caller` wrote: `bad_request` for a line that is no request, which is
/// not forwarded; otherwise the answer `forwarder` brings back.
fn answer_line(
    line: &[u8],
    caller: &Caller,
    forwarder: &dyn Forwarder,
    stop: &dyn Fn() -> bool,
) -> Vec<u8> {
    let answer = match Request::parse(line) {
        Ok(request) => forwarded(&caller.forward(request), forwarder, stop),
        Err(refusal) => Answer::refused(refusal).to_json(),
    };
    let mut bytes = answer.to_string().into_bytes();
    bytes.push(b'\n');
    bytes
}

/// The answer `forwarder` brings back for `forward`, or
/// `coordinator_unavailable` when it brings back none or something that is
/// no answer. The log names the launch and the Windows error, never the
/// request, the answer or a path.
fn forwarded(forward: &Forward, forwarder: &dyn Forwarder, stop: &dyn Fn() -> bool) -> Value {
    let unavailable = || Answer::refused(Refusal::CoordinatorUnavailable).to_json();
    let launch = &forward.launch;
    match forwarder.forward(forward, stop) {
        Ok(answer) if is_answer(&answer) => answer,
        Ok(_) => {
            eprintln!("agentc-supervisor: coordinator pipe of launch {launch}: not an answer");
            unavailable()
        }
        Err(error) => {
            let code = os_error(&error);
            eprintln!(
                "agentc-supervisor: coordinator pipe of launch {launch}: no answer ({code:?})"
            );
            unavailable()
        }
    }
}

/// Whether `value` has an answer's shape: an object whose `ok` is true or
/// false.
fn is_answer(value: &Value) -> bool {
    value.get("ok").is_some_and(Value::is_boolean)
}

/// One launch's coordinator pipe being served.
pub struct Server {
    stop: Arc<Stop>,
    threads: Vec<JoinHandle<()>>,
}

impl Server {
    /// Creates `caller`'s coordinator pipe for the account `runner` and the
    /// launch's `package` and starts a thread per instance, forwarding on
    /// `route`, or answering every call `coordinator_unavailable` without
    /// one. A pipe that cannot be made as specified is not made, and no
    /// thread starts.
    pub fn start(
        caller: Caller,
        (runner, package): (&str, &str),
        route: Option<&Route>,
    ) -> Result<Self> {
        let name = pipe_name(&caller.launch);
        let forwarder: Arc<dyn Forwarder> = match route {
            Some(route) => Arc::new(route.clone()),
            None => Arc::new(Unrouted),
        };
        let make = |wake| {
            Pipe::package_instances(&name, runner, package, INSTANCES, Some(wake))
                .with_context(|| format!("create the coordinator pipe {name}"))
        };
        Self::with_pipes(make, caller, forwarder)
    }

    /// `caller`'s coordinator pipe made for `account` alone, with no
    /// package and no supervisor, for tests that run no launch.
    #[cfg(test)]
    pub(super) fn for_account(caller: Caller, account: &str) -> Result<Self> {
        let name = pipe_name(&caller.launch);
        let make = |wake| Ok(vec![Pipe::create(&name, account, account, Some(wake))?]);
        Self::with_pipes(make, caller, Arc::new(Unrouted))
    }

    /// Serves the pipes `make` creates, given the event that wakes their
    /// waits, a thread each, for `caller` through `forwarder`.
    fn with_pipes(
        make: impl FnOnce(HANDLE) -> Result<Vec<Pipe>>,
        caller: Caller,
        forwarder: Arc<dyn Forwarder>,
    ) -> Result<Self> {
        let stop = Arc::new(Stop::new()?);
        let pipes = make(stop.wake())?;
        let caller = Arc::new(caller);
        let serving = |pipe| {
            let (stop, caller, forwarder) = (stop.clone(), caller.clone(), forwarder.clone());
            std::thread::spawn(move || serve(pipe, &caller, forwarder.as_ref(), &stop))
        };
        let threads = pipes.into_iter().map(serving).collect();
        Ok(Self { stop, threads })
    }

    /// Ends the threads: a forward still waiting is given up unanswered and
    /// every instance of the pipe closes. Returns once all threads ended,
    /// so the pipe's name is gone.
    pub fn stop(self) {
        if let Err(error) = self.stop.ask() {
            eprintln!("agentc-supervisor: coordinator pipe: {error:#}");
        }
        for thread in self.threads {
            let _ = thread.join();
        }
    }
}

/// Serves one instance until the launch ends. A client that is refused, or
/// an exchange that fails, is reported and never ends the thread.
fn serve(mut pipe: Pipe, caller: &Caller, forwarder: &dyn Forwarder, stop: &Stop) {
    let stopping = || stop.asked();
    while !stop.asked() {
        let served = match pipe.accept(TICK) {
            Ok(Accepted::Client(session)) => exchange(session, caller, forwarder, &stopping),
            Ok(Accepted::Refused(refusal)) => Err(refusal.into()),
            Ok(Accepted::Idle) => Ok(()),
            Err(error) => {
                std::thread::sleep(TICK);
                Err(error)
            }
        };
        if let Err(error) = served {
            let launch = &caller.launch;
            eprintln!("agentc-supervisor: coordinator pipe of launch {launch}: {error:#}");
        }
    }
}

/// Answers each line the client sends until it leaves, stays silent past
/// [`LINE_PATIENCE`] or the launch ends; an answer made while the launch
/// ends is not written. Each answer is written through the session's
/// writing direction, which the wake event ends: a launch that leaves its
/// answers unread cannot hold [`Server::stop`] for the write's patience.
/// The session's end disconnects the client.
fn exchange(
    mut session: Session<'_>,
    caller: &Caller,
    forwarder: &dyn Forwarder,
    stop: &dyn Fn() -> bool,
) -> Result<()> {
    while let Some(line) = next_line(&mut session, stop)? {
        let answer = answer_line(&line, caller, forwarder, stop);
        if stop() {
            break;
        }
        session.split().1.write_all(&answer)?;
    }
    Ok(())
}

/// The client's next line, or `None` when it left, stayed silent past
/// [`LINE_PATIENCE`] or the launch is ending.
fn next_line(session: &mut Session<'_>, stop: &dyn Fn() -> bool) -> Result<Option<Vec<u8>>> {
    let deadline = Instant::now() + LINE_PATIENCE;
    while !stop() && Instant::now() < deadline {
        match session.read_line(TICK)? {
            Line::Request(line) => return Ok(Some(line)),
            Line::Idle => {}
            Line::Closed => break,
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests;
