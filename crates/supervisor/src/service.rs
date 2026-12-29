//! The life of a long-running service, without any operating system in it.
//!
//! [`lifecycle`] models running, a stop or preshutdown request, the end of
//! admission, a drain to a monotonic deadline, termination and the
//! quiescence check a service passes before it says it has stopped.
//! [`drain`] carries the launches a service holds through that ending,
//! [`control`] is what the control handler does with a control code,
//! [`startup`] judges what an earlier run journaled, and [`pipe_policy`]
//! decides which client a service's named pipe may serve. [`settings`] holds
//! the runner service's configuration and [`broker_settings`] the brokers',
//! and [`quiet`] keeps a failure that repeats from filling the service's
//! log. [`interrupt`] gives up a long step when the service is to end, and
//! [`stop_reports`] keeps telling the system so. [`coordinator`] is the supervisor service's work from a
//! coordinator project; it runs the coordinator CLI as a child process,
//! which, with the Git that [`interrupt`] can end, is the only
//! operating-system call here.
//!
//! The rest calls no operating system, so it is tested the same way
//! everywhere. The Windows Service Control Manager binding, the named pipe
//! and the runner service (`host_runtime::windows`) only feed it facts and
//! carry out what it decides.
pub mod authority;
pub mod broker_settings;
pub mod build_probe;
pub mod caps;
pub mod control;
pub mod coordinator;
pub mod drain;
pub mod harness_settings;
pub mod interrupt;
pub mod lifecycle;
pub mod pipe_policy;
pub mod probe;
pub mod quiet;
pub mod settings;
pub mod stand_in;
pub mod startup;
pub mod stop_reports;
pub mod supervisor;
pub mod tool_probe;
mod tree;
