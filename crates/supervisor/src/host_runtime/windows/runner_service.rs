//! The role runner as a Windows service.
//!
//! The service starts, in this order: it validates its settings, makes its
//! state directory, reads back the preshutdown time limit its installer
//! set and logs it, creates the
//! secured pipe, opens the runner and judges every journaled launch
//! ([`crate::service::startup`]), and only then reports running. Nothing
//! before the pipe exists is served, and a failure at any step stops the
//! service; there is no mode without the access list or the identity check.
//!
//! One thread does everything after that. It waits for a client on the
//! pipe, serves the admitted client one request line at a time, and between
//! waits steps the service's ending ([`crate::service::drain`]). A stop or
//! preshutdown request, which the control handler only records, therefore
//! reaches the launches within one [`TICK`]: new `prepare`, `hold_file` and
//! `start` requests are refused at once, launches are asked to stop, what
//! remains is terminated at the deadline, and the service reports stopped
//! only after every launch it held is journaled as ended. At preshutdown it
//! also goes on serving a client that is still connected, until that leaves
//! or the drain's deadline: the supervisor has yet to see its launch end
//! and release its attempt. No request may
//! hold the thread longer than that either: a wait a client asks for is cut
//! to [`MAX_WAIT_MS`] whatever the service is doing ([`admitted`]), and the
//! client asks again.
//!
//! When a client leaves, what it had prepared and not started is removed
//! ([`Runner::remove_unstarted`]): nobody else knows of it.
use super::clones::{CloneSettings, Clones};
use super::egress_admission::{BrokerRoute, EgressRoute};
use super::launch_coordinator_pipe::Route;
use super::pipe::{Accepted, Line, Pipe, Session};
use super::runner::{Request, Runner, answer};
use super::scm::{self, Host};
use super::wfp::guard::Guard;
use super::{reader, sddl, token};
use crate::service::drain::Drain;
use crate::service::lifecycle::{Clock, Lifecycle, Monotonic, Phase, Report, Signal};
use crate::service::settings::ServiceSettings;
use crate::service::startup;
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

#[cfg(test)]
mod left_tests;

/// How often the worker looks at the service's life while it waits.
pub const TICK: Duration = Duration::from_millis(250);
/// The longest a wait a client asks for may hold the serving thread. The
/// service has one thread, so a longer wait would keep a stop recorded
/// meanwhile from being acted on. The client sees the launch still running
/// and asks again.
pub const MAX_WAIT_MS: u64 = 250;
/// How long Windows may wait for the service to report that it started.
const START_HINT: Duration = Duration::from_secs(30);

/// Runs the runner as the service `settings.name`. From a console this
/// fails at once saying it must be started by the service manager.
pub fn run(settings: ServiceSettings, clones: Option<CloneSettings>) -> Result<()> {
    let name = settings.name.clone();
    scm::dispatch(&name, move |host| serve(&settings, clones.clone(), host))
}

/// The service's whole life; it returns whether it stopped with no launch
/// left unconfirmed.
fn serve(settings: &ServiceSettings, clones: Option<CloneSettings>, host: &Host) -> Result<bool> {
    host.starting(1, START_HINT)?;
    settings.validate()?;
    let runner_sid = token::current_user_sid()?;
    ensure_state_directory(&settings.state_dir, &runner_sid)?;
    let mut log = Log::open(&settings.state_dir);
    match open(settings, host, &runner_sid, &mut log) {
        Ok((pipe, runner)) => {
            let runner = runner.with_clones(Clones::new(clones)?);
            Ok(Hub::new(settings, host, runner, log).work(pipe))
        }
        Err(error) => {
            log.line(&format!("the service could not start: {error:#}"));
            Err(error)
        }
    }
}

/// What the service needs before it may report running: the pipe and the
/// runner, with the journal judged.
fn open(
    settings: &ServiceSettings,
    host: &Host,
    runner_sid: &str,
    log: &mut Log,
) -> Result<(Pipe, Runner)> {
    log.line(&preshutdown_line(settings));
    host.starting(2, START_HINT)?;
    let wake = Some(host.wake());
    let pipe = Pipe::create(&settings.pipe_name, runner_sid, &settings.client_sid, wake)
        .context("the pipe is not served")?;
    let mut runner = Runner::new(&settings.state_dir)?
        .serving(settings.serves)
        .with_egress(egress_route(settings)?)
        .with_publication(publication_route(settings)?)
        .with_launch_calls(Some(launch_calls_route(settings)?))
        .with_network_policy(Guard::new(settings.launch_policy()?));
    let settled = startup::settle(&mut runner)?;
    for line in settled.lines() {
        log.line(&line);
    }
    Ok((pipe, runner))
}

/// The supervisor's launch-calls pipe the settings name, which the
/// launches' coordinator pipes forward to; the client account, the
/// supervisor's, must own it.
fn launch_calls_route(settings: &ServiceSettings) -> Result<Route> {
    Route::new(&settings.launch_calls_pipe, &settings.client_sid)
}

/// The egress broker the settings name, which every launch must then be
/// admitted by; `None` when they name none.
fn egress_route(settings: &ServiceSettings) -> Result<Option<EgressRoute>> {
    let named = settings.egress()?;
    named
        .map(|(pipe, broker)| EgressRoute::new(pipe, broker))
        .transpose()
}

/// The publication broker the settings name, which every implementer
/// launch must then be admitted by; `None` when they name none.
fn publication_route(settings: &ServiceSettings) -> Result<Option<BrokerRoute>> {
    let named = settings.publication()?;
    named
        .map(|(pipe, broker)| BrokerRoute::publication(pipe, broker))
        .transpose()
}

/// What the service logs about its preshutdown time limit. The installer
/// sets the limit; the service's account may not change its own service's
/// configuration, so the service only reads the limit back and says
/// whether it is short of `preshutdown_timeout_seconds`. Nothing here stops
/// the service.
fn preshutdown_line(settings: &ServiceSettings) -> String {
    let wanted = Duration::from_secs(settings.preshutdown_timeout_seconds);
    match scm::preshutdown_timeout(&settings.name) {
        Ok(limit) if limit >= wanted => format!("preshutdown time limit is {limit:?}"),
        Ok(limit) => format!(
            "preshutdown time limit is {limit:?}, less than preshutdown_timeout_seconds \
             ({wanted:?}); the installer must set it"
        ),
        Err(error) => format!("preshutdown time limit could not be read: {error:#}"),
    }
}

/// Makes the state directory with an access list for the runner's account,
/// the system and administrators only. A directory that already exists is
/// used as found: its access list is its installer's.
fn ensure_state_directory(directory: &Path, owner: &str) -> Result<()> {
    if directory.exists() {
        return Ok(());
    }
    if let Some(parent) = directory.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    reader::create_directory(directory, &sddl::state_directory(owner)?)
}

/// The service's log: standard error, which a service has nowhere to show,
/// and `service.log` in the state directory when it can be opened.
struct Log(Option<std::fs::File>);

impl Log {
    fn open(state: &Path) -> Self {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(state.join("service.log"));
        Self(file.ok())
    }

    fn line(&mut self, text: &str) {
        let line = format!("{} {text}", chrono::Utc::now().to_rfc3339());
        eprintln!("agentc-supervisor windows-service: {line}");
        if let Some(file) = self.0.as_mut() {
            let _ = writeln!(file, "{line}");
        }
    }
}

/// What the one serving thread works with once the service is running.
struct Hub<'a> {
    host: &'a Host,
    life: Lifecycle<Monotonic>,
    drain: Drain,
    runner: Runner,
    log: Log,
    interval: Duration,
    last_report: Option<Instant>,
}

impl<'a> Hub<'a> {
    fn new(settings: &ServiceSettings, host: &'a Host, runner: Runner, log: Log) -> Self {
        let limits = settings.limits();
        Self {
            host,
            life: Lifecycle::new(Monotonic::new(), limits),
            drain: Drain::new(),
            runner,
            log,
            interval: limits.status_interval,
            last_report: None,
        }
    }

    /// Serves until the service has stopped; true when it stopped with
    /// nothing unconfirmed.
    fn work(mut self, mut pipe: Pipe) -> bool {
        if let Err(error) = self.host.report(&Report::Running) {
            self.log
                .line(&format!("could not report running: {error:#}"));
        }
        self.log.line("running");
        while !self.tick() {
            match pipe.accept(TICK) {
                Ok(Accepted::Idle) => {}
                Ok(Accepted::Refused(refusal)) => {
                    self.log.line(&format!("a client was refused: {refusal}"));
                }
                Ok(Accepted::Client(mut session)) => {
                    let (account, process) = {
                        let client = session.client();
                        (client.account.clone(), client.process)
                    };
                    self.log
                        .line(&format!("serving {account} (process {process})"));
                    self.serve_client(&mut session);
                    self.log.line("the client is gone");
                    self.remove_unstarted();
                }
                Err(error) => {
                    self.log.line(&format!("the pipe failed: {error:#}"));
                    std::thread::sleep(TICK);
                }
            }
        }
        let quiescent = matches!(self.life.phase(), Phase::Stopped { quiescent: true });
        self.log.line(if quiescent {
            "stopped: every launch is confirmed ended"
        } else {
            "stopped with launches whose end Windows did not confirm"
        });
        quiescent
    }

    /// Removes what the client that just left had prepared and not started.
    /// A service that is itself to end leaves that to its next start, which
    /// reclaims every launch that ended.
    fn remove_unstarted(&mut self) {
        if self.host.signal().ending() {
            return;
        }
        for line in self.runner.remove_unstarted() {
            self.log.line(&line);
        }
    }

    /// Steps the service's life: takes in a recorded request, moves the
    /// ending along and reports to Windows. True once the service stopped.
    fn tick(&mut self) -> bool {
        self.host.reset_wake();
        let signal = self.host.signal();
        let step = self.drain.step(&mut self.life, signal, &mut self.runner);
        for problem in &step.problems {
            self.log.line(problem);
        }
        match step.report {
            Report::Running => {}
            Report::Stopped { .. } => return true,
            Report::Stopping { .. } => {
                let due = self
                    .last_report
                    .is_none_or(|at| at.elapsed() >= self.interval);
                if due {
                    self.last_report = Some(Instant::now());
                    if let Err(error) = self.host.report(&step.report) {
                        self.log
                            .line(&format!("could not report progress: {error:#}"));
                    }
                }
            }
        }
        false
    }

    /// Serves one admitted client until it leaves or the service stops,
    /// which at preshutdown waits for it.
    fn serve_client(&mut self, session: &mut Session<'_>) {
        self.drain.attend(true);
        self.answer_client(session);
        self.drain.attend(false);
    }

    /// Answers the client's requests until it leaves or the service stops.
    fn answer_client(&mut self, session: &mut Session<'_>) {
        loop {
            if self.tick() {
                return;
            }
            match session.read_line(TICK) {
                Ok(Line::Idle) => {}
                Ok(Line::Closed) => return,
                Ok(Line::Request(bytes)) => {
                    let mut reply = self.respond(&bytes).to_string();
                    reply.push('\n');
                    if let Err(error) = session.write_all(reply.as_bytes()) {
                        self.log
                            .line(&format!("the answer was not delivered: {error:#}"));
                        return;
                    }
                }
                Err(error) => {
                    self.log.line(&format!("the client was dropped: {error:#}"));
                    return;
                }
            }
        }
    }

    /// The answer to one request line.
    fn respond(&mut self, line: &[u8]) -> Value {
        let signal = self.host.signal();
        let request =
            admitted(&mut self.life, signal, line).and_then(|request| removable(signal, request));
        answer(request.and_then(|request| self.runner.handle(request)))
    }
}

/// `request`, unless it removes a launch at preshutdown. Removing a build
/// tree takes as long as it takes, and this one thread could then neither
/// report nor end in the time Windows gives. The launch's end is journaled,
/// so the next start removes it.
fn removable(signal: &Signal, request: Request) -> Result<Request> {
    let removes = matches!(request, Request::Cleanup { .. } | Request::Reclaim { .. });
    ensure!(
        !(removes && signal.preshutdown_requested()),
        "Windows is shutting down: the launch is removed after the next start"
    );
    Ok(request)
}

/// The request in `line` as the service will carry it out, or why it will
/// not. A request that begins a launch is refused once the service is
/// ending. Every wait is cut to [`MAX_WAIT_MS`], running or ending, so the
/// serving thread is back at the service's life within one tick.
pub fn admitted<C: Clock>(
    life: &mut Lifecycle<C>,
    signal: &Signal,
    line: &[u8],
) -> Result<Request> {
    let parsed = serde_json::from_slice::<Request>(line);
    let mut request = parsed.context("the request is not one the runner knows")?;
    life.admit(signal, request.kind())?;
    request.limit_wait(MAX_WAIT_MS);
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::super::pipe_client::Client;
    use super::*;
    use crate::service::lifecycle::Request as Ending;
    use serde_json::json;
    use std::sync::mpsc::{Receiver, channel};

    /// A runner service in a thread, reached at a pipe of its own.
    struct Service {
        host: &'static Host,
        pipe: String,
        account: String,
        ended: Receiver<bool>,
        _state: tempfile::TempDir,
    }

    impl Service {
        /// The service with a preshutdown drain of `grace` seconds.
        fn running(grace: u64) -> Self {
            let state = tempfile::tempdir().unwrap();
            let account = token::current_user_sid().unwrap();
            let host = Host::unheard();
            let pipe = format!("agentc-test-hub-{}", uuid::Uuid::new_v4().simple());
            let settings = ServiceSettings {
                preshutdown_grace_seconds: grace,
                ..ServiceSettings::default()
            };
            let served = Pipe::create(&pipe, &account, &account, Some(host.wake())).unwrap();
            let directory = state.path().to_owned();
            let (tell, ended) = channel();
            std::thread::spawn(move || {
                let runner = Runner::new(&directory).unwrap();
                let hub = Hub::new(&settings, host, runner, Log(None));
                let _ = tell.send(hub.work(served));
            });
            Self {
                host,
                pipe,
                account,
                ended,
                _state: state,
            }
        }

        /// A client the service has answered once.
        fn client(&self) -> Client {
            let mut client = Client::connect(&self.pipe, &self.account).unwrap();
            Self::asked(&mut client);
            client
        }

        /// Asks a request every runner answers.
        fn asked(client: &mut Client) {
            let answer = client.ask(&json!({"op": "recover"})).unwrap();
            assert_eq!(answer["ok"], true, "{answer}");
        }

        /// Whether the service ended within `patience`, in quiescence.
        fn ended_within(&self, patience: Duration) -> bool {
            self.ended.recv_timeout(patience).is_ok_and(|quiet| {
                assert!(quiet);
                true
            })
        }
    }

    const SHORT: Duration = Duration::from_secs(2);
    const LONG: Duration = Duration::from_secs(10);

    #[test]
    fn at_preshutdown_a_connected_client_is_answered_until_it_leaves() {
        let service = Service::running(60);
        let mut client = service.client();
        service.host.signal().request(Ending::Preshutdown);
        assert!(!service.ended_within(SHORT), "it left its client behind");
        Service::asked(&mut client);
        drop(client);
        assert!(service.ended_within(LONG), "it outlived its client");
    }

    #[test]
    fn at_preshutdown_a_launch_is_not_removed_but_left_to_the_next_start() {
        let service = Service::running(60);
        let mut client = service.client();
        let mut removal = || {
            let request = json!({"op": "cleanup", "launch": "l1", "remove_directories": true});
            client.ask(&request).unwrap().to_string()
        };
        let before = removal();
        assert!(!before.contains("after the next start"), "{before}");
        service.host.signal().request(Ending::Preshutdown);
        let during = removal();
        assert!(during.contains("after the next start"), "{during}");
    }

    #[test]
    fn a_client_that_hangs_or_is_absent_does_not_keep_the_service_from_stopping() {
        let service = Service::running(4);
        let hung = service.client();
        service.host.signal().request(Ending::Preshutdown);
        assert!(!service.ended_within(SHORT));
        assert!(service.ended_within(LONG), "a hung client holds it");
        drop(hung);
        let alone = Service::running(60);
        alone.host.signal().request(Ending::Preshutdown);
        assert!(alone.ended_within(LONG), "it waited for nobody");
    }

    #[test]
    fn an_ordinary_stop_does_not_wait_for_a_connected_client() {
        let service = Service::running(60);
        let _client = service.client();
        service.host.signal().request(Ending::Stop);
        assert!(service.ended_within(LONG));
    }
}
