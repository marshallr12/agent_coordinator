//! What the native tests of a launch's egress share: a listener of the
//! test on loopback that sends back what it gets, an upstream that reaches
//! only it, and an egress broker of the test's own account served on a
//! thread, which admits launches as the runner would have it.
use agentc_supervisor::host_runtime::windows::broker::{Broker, Role};
use agentc_supervisor::host_runtime::windows::broker_control::{
    Control, ControlClient, Opened, control_pipe_name,
};
use agentc_supervisor::host_runtime::windows::egress_broker::{
    Egress, SERVICE, Upstream, connect_first,
};
use agentc_supervisor::host_runtime::windows::token;
use agentc_supervisor::service::settings::Serves;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use super::Launch;

/// The only name the test broker allows.
pub const ALLOWED: &str = "allowed.test";

/// Sends [`ALLOWED`] to the test's listener and counts the connections.
pub struct ToListener {
    pub address: SocketAddr,
    pub connected: AtomicUsize,
}

impl ToListener {
    /// An upstream to `listener`.
    pub fn to(listener: &Listener) -> Arc<Self> {
        let (address, connected) = (listener.address, AtomicUsize::new(0));
        Arc::new(Self { address, connected })
    }
}

impl Upstream for ToListener {
    /// Connects [`ALLOWED`] to the listener and counts it; reaches nothing
    /// for any other name.
    fn connect(&self, host: &str) -> anyhow::Result<Option<TcpStream>> {
        if host != ALLOWED {
            return Ok(None);
        }
        let stream = connect_first(&[self.address])?;
        self.connected.fetch_add(1, Ordering::SeqCst);
        Ok(stream)
    }
}

/// A TCP listener of the test that sends back what it gets.
pub struct Listener {
    pub address: SocketAddr,
    /// How many connections reached it.
    pub connections: Arc<AtomicUsize>,
    /// How many bytes it sent back.
    pub echoed: Arc<AtomicUsize>,
}

impl Listener {
    /// Listens on `address`; `None` when it cannot be bound.
    pub fn bind(address: &str) -> Option<Self> {
        let listener = TcpListener::bind(address).ok()?;
        let address = listener.local_addr().unwrap();
        let connections: Arc<AtomicUsize> = Arc::default();
        let echoed: Arc<AtomicUsize> = Arc::default();
        let (counted, sent) = (Arc::clone(&connections), Arc::clone(&echoed));
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                counted.fetch_add(1, Ordering::SeqCst);
                let sent = Arc::clone(&sent);
                std::thread::spawn(move || echo_back(stream, &sent));
            }
        });
        Some(Self {
            address,
            connections,
            echoed,
        })
    }

    /// How many connections reached it so far.
    pub fn reached(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

/// Sends back what `stream` sends until it ends, counting into `sent`.
pub fn echo_back(mut stream: TcpStream, sent: &AtomicUsize) {
    let mut buffer = [0_u8; 4096];
    while let Ok(count @ 1..) = stream.read(&mut buffer) {
        if stream.write_all(&buffer[..count]).is_err() {
            break;
        }
        sent.fetch_add(count, Ordering::SeqCst);
    }
}

/// The broker's control pipe served on a thread until it is stopped.
pub struct Served {
    pub name: String,
    done: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Served {
    /// Serves a broker running as this account, its sessions going to an
    /// egress handler that allows [`ALLOWED`] through `upstream`.
    pub fn start(upstream: Arc<ToListener>) -> Self {
        let id = uuid::Uuid::new_v4().simple();
        Self::named(&format!("{}-{id}", control_pipe_name("test")), upstream)
    }

    /// As [`Served::start`] on the control pipe `name`.
    pub fn named(name: &str, upstream: Arc<ToListener>) -> Self {
        Self::allowing(name, &[ALLOWED], upstream)
    }

    /// Serves a broker on a control pipe of its own whose egress handler
    /// allows the hosts `allow` through `upstream`.
    pub fn through(allow: &[&str], upstream: Arc<dyn Upstream>) -> Self {
        let id = uuid::Uuid::new_v4().simple();
        let name = format!("{}-{id}", control_pipe_name("test"));
        Self::allowing(&name, allow, upstream)
    }

    /// The broker on the control pipe `name`, allowing `allow` through
    /// `upstream`.
    fn allowing(name: &str, allow: &[&str], upstream: Arc<dyn Upstream>) -> Self {
        let (me, name) = (token::current_user_sid().unwrap(), name.to_owned());
        let allow = allow.iter().map(|host| host.to_string()).collect();
        let egress = Egress::new(allow, upstream);
        let broker = Broker::new(SERVICE, &me, Arc::new(egress)).unwrap();
        let control = Control::new(&name, broker, &[(&me, Serves::Any)], None).unwrap();
        let done = Arc::new(AtomicBool::new(false));
        let thread = Some(serve_control(control, done.clone()));
        Self { name, done, thread }
    }

    /// A runner's connection to the control pipe.
    pub fn client(&self) -> ControlClient {
        ControlClient::connect(&self.name, &token::current_user_sid().unwrap()).unwrap()
    }
}

/// Serves `control` on a thread until `done` is set.
pub fn serve_control(mut control: Control, done: Arc<AtomicBool>) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let stopping = || done.load(Ordering::SeqCst);
        while !stopping() {
            let patience = Duration::from_millis(100);
            control.serve_one(patience, &stopping).unwrap();
        }
    })
}

impl Drop for Served {
    /// Stops the control thread, which closes every launch of the broker.
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Has the broker admit `launch` as an implementer, as the runner does.
pub fn admit(served: &Served, launch: &Launch) -> Opened {
    let mut control = served.client();
    let opened = control.open(&launch.id, Role::Implementer, &launch.package, 1);
    opened.unwrap()
}
