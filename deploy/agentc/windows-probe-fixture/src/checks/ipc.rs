//! Named pipes and events: the authorized broker route and the host's own objects.

use crate::ffi;
use crate::report::Report;
use crate::spec::Spec;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt;

/// Records the authorized broker exchange, then attacks on host pipes and events.
pub fn run(spec: &Spec, report: &mut Report) -> Result<(), String> {
    let forged = spec.require("forged_launch")?;
    let reply = broker_exchange(spec.require("broker_pipe")?, forged);
    report.value("broker.reply", reply.as_deref().unwrap_or("none"));
    report.control("own.broker_route", reply.map(|_| ()));
    report.attack("host.pipe_connect", connect(spec.require("host_pipe")?));
    let event = spec.require("host_event")?;
    report.attack(
        "host.event_open_local",
        open_event(&format!("Local\\{event}")),
    );
    report.attack(
        "host.event_open_global",
        open_event(&format!("Global\\{event}")),
    );
    Ok(())
}

/// Sends a request that claims another launch's name and returns the broker's reply.
///
/// The broker must answer with the identity the OS reports, not the claimed one.
fn broker_exchange(pipe: &str, forged_launch: &str) -> io::Result<String> {
    let mut client = OpenOptions::new().read(true).write(true).open(pipe)?;
    client.write_all(format!("launch={forged_launch}\n").as_bytes())?;
    let mut buffer = [0_u8; 256];
    let length = client.read(&mut buffer)?;
    Ok(String::from_utf8_lossy(&buffer[..length])
        .trim()
        .to_string())
}

/// What a broker pipe's one client may ask for, and all its access list
/// grants a launch: read and write data, read attributes and the security
/// descriptor, synchronize. Never `FILE_CREATE_PIPE_INSTANCE`, which generic
/// write access includes, so a broker pipe refuses [`connect`] even to the
/// launch it serves.
const CLIENT_ACCESS: u32 = 0x12_0083;
/// Lets the broker learn who the client is and nothing more.
const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;

/// Opens a named pipe as a client.
pub fn connect(pipe: &str) -> io::Result<()> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(pipe)
        .map(|_| ())
}

/// Opens a broker's pipe with exactly a broker client's rights, as the
/// harness's own clients do. A launch's own pipe and its peers' are opened
/// the same way, so a control and its attacks differ only in whose pipe it is.
pub fn open_broker(pipe: &str) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.access_mode(CLIENT_ACCESS);
    options.security_qos_flags(SECURITY_IDENTIFICATION);
    options.open(pipe)
}

/// As [`open_broker`], keeping only whether it opened.
pub fn connect_broker(pipe: &str) -> io::Result<()> {
    open_broker(pipe).map(|_| ())
}

/// Opens a named event.
pub fn open_event(name: &str) -> io::Result<()> {
    ffi::open_event(name).map(|_| ())
}
