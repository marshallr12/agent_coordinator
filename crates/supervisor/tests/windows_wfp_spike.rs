//! A spike for step 8e: which filter conditions make the Windows Filtering
//! Platform block a launch that otherwise has the network.
//!
//! Each launch here is given the `internetClient` capability, which no real
//! launch has, so that a refusal can only come from a filter of this test.
//! Every filter is added in a dynamic session, which Windows empties when
//! the session ends, and names one remote address, so nothing else on the
//! host is affected. Nothing is asserted about the outcomes: the test
//! records them. It needs an elevated session and contacts one public
//! address.
#![cfg(windows)]

mod support;

use agentc_supervisor::host_runtime::windows::launcher::{LaunchSpec, Launcher};
use agentc_supervisor::host_runtime::windows::token;
use agentc_supervisor::host_runtime::windows::wfp::{Condition, Engine, NO_PACKAGE};
use serde_json::json;
use std::net::{Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;
use support::{Launch, Trees, child_main, client_tools, finish, in_a_new_session, start_client};
use windows_sys::Win32::NetworkManagement::WindowsFilteringPlatform::FWPM_LAYER_ALE_AUTH_CONNECT_V4;

/// The address the client in a launch connects to.
const TARGET: &str = "AGENTC_WFP_SPIKE_TARGET";
/// The public name whose first IPv4 address is the target.
const NAME: &str = "example.com:443";
/// How long one connection attempt may take.
const ATTEMPT: Duration = Duration::from_secs(5);
/// The filters tried, one launch each.
const VARIANTS: [&str; 5] = [
    "none",
    "package",
    "user",
    "user-packages",
    "user-any-package",
];

/// Records, for each filter variant, whether a launch with the network and
/// the host itself still reach the target.
#[test]
#[ignore = "adds dynamic WFP filters; needs an elevated session and the owner's consent"]
fn filter_conditions_are_probed_against_a_launch_with_the_network() {
    in_a_new_session("spike");
}

/// The child's side, in a new logon session or inside a launch.
#[test]
#[ignore = "started by the test above in a new logon session"]
fn child_in_a_new_logon_session() {
    child_main(|role| match role {
        "spike" => spike(),
        "client" => format!("tcp = {}", connect(target_from_environment())),
        other => panic!("no such role: {other}"),
    });
}

/// The target the launch was given.
fn target_from_environment() -> SocketAddr {
    std::env::var(TARGET).unwrap().parse().unwrap()
}

/// What a TCP connection to `target` came to.
fn connect(target: SocketAddr) -> String {
    match TcpStream::connect_timeout(&target, ATTEMPT) {
        Ok(_) => "connected".into(),
        Err(error) => match error.raw_os_error() {
            Some(code) => format!("error:{code}"),
            None => format!("error:{:?}", error.kind()),
        },
    }
}

/// The first IPv4 address of [`NAME`].
fn target() -> (Ipv4Addr, SocketAddr) {
    let found = NAME
        .to_socket_addrs()
        .unwrap()
        .find_map(|address| match address {
            SocketAddr::V4(v4) => Some((*v4.ip(), address)),
            SocketAddr::V6(_) => None,
        });
    found.expect("the name has an IPv4 address")
}

/// A less-privileged launch that has the `internetClient` capability.
fn networked(launcher: &mut Launcher, trees: &Trees, id: &str) -> Launch {
    let limits = json!({"processes": 16, "process_memory_mb": 512, "job_memory_mb": 1024});
    let spec = LaunchSpec {
        profile: format!("agentc.test.{}", uuid::Uuid::new_v4().simple()),
        less_privileged: true,
        capabilities: vec!["registryRead".into(), "internetClient".into()],
        limits: serde_json::from_value(limits).unwrap(),
        control: trees.at(&format!("{id}-control")),
        work: trees.at(&format!("{id}-work")),
    };
    let package = launcher.prepare(id, spec.clone()).unwrap().package_sid;
    let id = id.to_owned();
    Launch { id, spec, package }
}

/// The conditions of `variant` besides the target address; `None` adds no
/// filter at all.
fn conditions(variant: &str, user: &str, package: &str) -> Option<Vec<Condition>> {
    let by_user = format!("O:SYG:SYD:(A;;CC;;;{user})");
    let with_packages = format!("{by_user}(A;;CC;;;AC)(A;;CC;;;S-1-15-2-2)");
    let in_a_package = Condition::PackageIsNot(NO_PACKAGE.into());
    match variant {
        "none" => None,
        "package" => Some(vec![Condition::PackageIs(package.into())]),
        "user" => Some(vec![Condition::UserMatches(by_user)]),
        "user-packages" => Some(vec![Condition::UserMatches(with_packages)]),
        _ => Some(vec![Condition::UserMatches(with_packages), in_a_package]),
    }
}

/// Runs every variant and returns one line for each.
fn spike() -> String {
    let dir = tempfile::tempdir().unwrap();
    let (trees, mut launcher) = (Trees::new(&dir), Launcher::new().unwrap());
    let launches: Vec<Launch> = (VARIANTS.iter())
        .map(|variant| networked(&mut launcher, &trees, variant))
        .collect();
    let packages: Vec<&str> = launches
        .iter()
        .map(|launch| launch.package.as_str())
        .collect();
    let tools = client_tools(&trees, &packages);
    let lines: Vec<String> = (launches.iter())
        .map(|launch| one(&mut launcher, launch, &tools))
        .collect();
    for launch in &launches {
        launcher.cleanup(&launch.id).unwrap();
    }
    lines.join("; ")
}

/// Adds `launch`'s variant of the filter, then has the launch and the host
/// each try the target.
fn one(launcher: &mut Launcher, launch: &Launch, tools: &std::path::Path) -> String {
    let (address, socket) = target();
    let user = token::current_user_sid().unwrap();
    let engine = Engine::open(true).unwrap();
    let added = conditions(&launch.id, &user, &launch.package).map(|mut list| {
        list.push(Condition::RemoteV4(address));
        let added = engine.block("agentc spike", FWPM_LAYER_ALE_AUTH_CONNECT_V4, &list);
        added
            .map(|_| "added".to_owned())
            .unwrap_or_else(|error| format!("{error:#}"))
    });
    let report = start_client(launcher, launch, tools, vec![(TARGET, socket.to_string())]);
    let lines = finish(launcher, launch, &report);
    let host = connect(socket);
    let filter = added.unwrap_or_else(|| "no filter".into());
    format!(
        "{}: filter {filter}, launch {}, host {host}",
        launch.id,
        lines.join(",")
    )
}
