//! The launch network policy against real AppContainer launches (step 8e).
//!
//! Each launch here is given the `internetClient` capability, which no real
//! launch has, so that a refusal can only come from a filter of this test.
//! Everything is added in a dynamic session, which Windows empties when the
//! session ends, and applies to this test's own launch packages or to one
//! remote address, so nothing else on the host is affected. The tests need
//! an elevated session and contact one public address; they are a
//! development check of the mechanism, not acceptance evidence.
#![cfg(windows)]

mod support;

use agentc_supervisor::host_runtime::windows::launcher::{LaunchSpec, Launcher};
use agentc_supervisor::host_runtime::windows::token;
use agentc_supervisor::host_runtime::windows::wfp::conditions::{Condition, NO_PACKAGE};
use agentc_supervisor::host_runtime::windows::wfp::policy::{Keys, Policy, State};
use agentc_supervisor::host_runtime::windows::wfp::security::Object;
use agentc_supervisor::host_runtime::windows::wfp::{Block, Engine};
use serde_json::json;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::time::Duration;
use support::{
    Launch, ROLE, Trees, child_main, client_tools, finish, in_a_new_session, outcome, start_client,
};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
use windows_sys::Win32::NetworkManagement::WindowsFilteringPlatform::FWPM_LAYER_ALE_AUTH_CONNECT_V4;
use windows_sys::Win32::Networking::WinSock::WSAStartup;
use windows_sys::Win32::Security::Authorization::ConvertStringSidToSidW;
use windows_sys::Win32::Security::{
    CreateRestrictedToken, DISABLE_MAX_PRIVILEGE, DuplicateTokenEx, RevertToSelf,
    SID_AND_ATTRIBUTES, SecurityImpersonation, TOKEN_ALL_ACCESS, TOKEN_ASSIGN_PRIMARY,
    TOKEN_DUPLICATE, TOKEN_QUERY, TokenImpersonation,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken, SetThreadToken};

/// The address the client in a launch connects to.
const TARGET: &str = "AGENTC_WFP_TEST_TARGET";
/// The public name whose first IPv4 address is the target.
const NAME: &str = "example.com:443";
/// How long one connection attempt may take.
const ATTEMPT: Duration = Duration::from_secs(5);
/// What Windows answers a blocked socket call with (`WSAEACCES`).
const REFUSED: &str = "error:10013";
/// The condition sets probed, one launch each.
const VARIANTS: [&str; 5] = [
    "none",
    "package",
    "user",
    "user-packages",
    "user-any-package",
];

/// The policy, narrowed to one launch, refuses that launch every connection
/// while another launch and the host still connect; it reads back as
/// present, as damaged once a filter is gone, and as absent once removed.
#[test]
#[ignore = "adds dynamic WFP filters; needs an elevated session and the owner's consent"]
fn the_policy_blocks_its_launch_and_reads_back_as_it_is() {
    in_a_new_session("policy");
}

/// Records, for each set of conditions, whether a launch with the network
/// and the host itself still reach the target. Only the two outcomes the
/// policy rests on are asserted.
#[test]
#[ignore = "adds dynamic WFP filters; needs an elevated session and the owner's consent"]
fn filter_conditions_are_probed_against_a_launch_with_the_network() {
    in_a_new_session("conditions");
}

/// Adds no filter. A launch with no capability, as the installed host's
/// are, cannot start Winsock at all; one that may read the registry, as a
/// candidate may, starts it and is refused a connection. So only the
/// second kind ever reaches the policy's filters.
#[test]
#[ignore = "starts launches in a new logon session; run with the tests above"]
fn winsock_starts_only_in_a_launch_that_may_read_the_registry() {
    in_a_new_session("winsock");
}

/// The child's side, in a new logon session or inside a launch.
#[test]
#[ignore = "started by the tests above in a new logon session"]
fn child_in_a_new_logon_session() {
    child_main(|role| match role {
        "policy" => policy(),
        "conditions" => probe_conditions(),
        "client" => client(),
        "winsock" => winsock(),
        "sockets" => sockets(),
        other => panic!("no such role: {other}"),
    });
}

// ---- Inside a launch ----

/// Tries the target and a listener of its own, one line each.
fn client() -> String {
    let target: SocketAddr = std::env::var(TARGET).unwrap().parse().unwrap();
    let listen = TcpListener::bind("0.0.0.0:0").map(|_| ());
    format!("tcp = {}\nlisten = {}", connect(target), said(listen))
}

/// What a TCP connection to `target` came to.
fn connect(target: SocketAddr) -> String {
    said(TcpStream::connect_timeout(&target, ATTEMPT).map(|_| ()))
}

/// `ok`, or the Windows error an attempt failed with.
fn said(attempt: std::io::Result<()>) -> String {
    match attempt {
        Ok(()) => "ok".into(),
        Err(error) => match error.raw_os_error() {
            Some(code) => format!("error:{code}"),
            None => format!("error:{:?}", error.kind()),
        },
    }
}

/// What starting Winsock gives, and only if it starts, a connection to
/// the target and a lookup of [`NAME`]'s host.
fn sockets() -> String {
    let mut data = [0u8; 1024];
    // SAFETY: the buffer is larger than WSADATA and lives through the call.
    let started = unsafe { WSAStartup(0x0202, data.as_mut_ptr().cast()) };
    if started != 0 {
        return format!("winsock = error:{started}");
    }
    let target: SocketAddr = std::env::var(TARGET).unwrap().parse().unwrap();
    let lookup = NAME.to_socket_addrs().map(|_| ());
    format!(
        "winsock = ok\ntcp = {}\ndns = {}",
        connect(target),
        said(lookup)
    )
}

// ---- The host's side, in the new logon session ----

/// The winsock role: see [`winsock_starts_only_in_a_launch_that_may_read_the_registry`].
fn winsock() -> String {
    let dir = tempfile::tempdir().unwrap();
    let (trees, mut launcher) = (Trees::new(&dir), Launcher::new().unwrap());
    let bare = launch_with(&mut launcher, &trees, "bare", &[]);
    let reader = launch_with(&mut launcher, &trees, "reader", &["registryRead"]);
    let tools = client_tools(&trees, &[&bare.package, &reader.package]);
    let mut seen = Vec::new();
    for launch in [&bare, &reader] {
        let variables = vec![
            (TARGET, target().1.to_string()),
            (ROLE, "sockets".to_owned()),
        ];
        let report = start_client(&mut launcher, launch, &tools, variables);
        seen.push(finish(&mut launcher, launch, &report));
        launcher.cleanup(&launch.id).unwrap();
    }
    assert_eq!(outcome(&seen[0], "winsock"), "error:10107", "{seen:?}");
    assert_eq!(outcome(&seen[1], "winsock"), "ok", "{seen:?}");
    assert_eq!(outcome(&seen[1], "tcp"), REFUSED, "{seen:?}");
    format!("no capability {:?}; registryRead {:?}", seen[0], seen[1])
}

/// The first IPv4 address of [`NAME`].
fn target() -> (Ipv4Addr, SocketAddr) {
    let mut addresses = NAME.to_socket_addrs().unwrap();
    let found = addresses.find_map(|address| match address {
        SocketAddr::V4(v4) => Some((*v4.ip(), address)),
        SocketAddr::V6(_) => None,
    });
    found.expect("the name has an IPv4 address")
}

/// A less-privileged launch that has the `internetClient` capability.
fn networked(launcher: &mut Launcher, trees: &Trees, id: &str) -> Launch {
    launch_with(launcher, trees, id, &["registryRead", "internetClient"])
}

/// A less-privileged launch that has `capabilities`.
fn launch_with(launcher: &mut Launcher, trees: &Trees, id: &str, capabilities: &[&str]) -> Launch {
    let limits = json!({"processes": 16, "process_memory_mb": 512, "job_memory_mb": 1024});
    let spec = LaunchSpec {
        profile: format!("agentc.test.{}", uuid::Uuid::new_v4().simple()),
        less_privileged: true,
        capabilities: capabilities.iter().map(|name| (*name).to_owned()).collect(),
        limits: serde_json::from_value(limits).unwrap(),
        control: trees.at(&format!("{id}-control")),
        work: trees.at(&format!("{id}-work")),
    };
    let package = launcher.prepare(id, spec.clone()).unwrap().package_sid;
    let id = id.to_owned();
    Launch { id, spec, package }
}

/// The launches `ids` and a tool directory all of them may read.
fn launches(
    launcher: &mut Launcher,
    trees: &Trees,
    ids: &[&str],
) -> (Vec<Launch>, std::path::PathBuf) {
    let made: Vec<Launch> = ids
        .iter()
        .map(|id| networked(launcher, trees, id))
        .collect();
    let packages: Vec<&str> = made.iter().map(|launch| launch.package.as_str()).collect();
    let tools = client_tools(trees, &packages);
    (made, tools)
}

/// Runs the client in `launch` and returns its lines.
fn attempt(launcher: &mut Launcher, launch: &Launch, tools: &Path) -> Vec<String> {
    let target = target().1.to_string();
    let report = start_client(launcher, launch, tools, vec![(TARGET, target)]);
    finish(launcher, launch, &report)
}

/// The policy role: see [`the_policy_blocks_its_launch_and_reads_back_as_it_is`].
fn policy() -> String {
    let dir = tempfile::tempdir().unwrap();
    let (trees, mut launcher) = (Trees::new(&dir), Launcher::new().unwrap());
    let (made, tools) = launches(&mut launcher, &trees, &["held", "free"]);
    let engine = Engine::open(true).unwrap();
    let accounts = [token::current_user_sid().unwrap()];
    let policy = Policy::new(Keys::fresh(), &accounts)
        .unwrap()
        .narrowed_to(&made[0].package);
    assert_eq!(policy.state(&engine).unwrap(), State::Absent);
    policy.apply(&engine).unwrap();
    assert_eq!(policy.state(&engine).unwrap(), State::Present);
    let held = attempt(&mut launcher, &made[0], &tools);
    let free = attempt(&mut launcher, &made[1], &tools);
    assert_eq!(
        (outcome(&held, "tcp"), outcome(&held, "listen")),
        (REFUSED, REFUSED)
    );
    assert_eq!(
        (outcome(&free, "tcp"), connect(target().1).as_str()),
        ("ok", "ok")
    );
    let read_back = reads_back(&policy, &engine);
    made.iter()
        .for_each(|launch| launcher.cleanup(&launch.id).unwrap());
    format!("held {held:?}; free {free:?}; {read_back}")
}

/// Applies the policy twice more around its removal and says what each
/// state read as.
fn reads_back(policy: &Policy, engine: &Engine) -> String {
    policy.apply(engine).unwrap();
    assert_eq!(policy.state(engine).unwrap(), State::Present);
    assert!(policy.remove(engine).unwrap());
    assert_eq!(policy.state(engine).unwrap(), State::Absent);
    assert!(!policy.remove(engine).unwrap());
    let other = policy.clone().narrowed_to(NO_PACKAGE);
    policy.apply(engine).unwrap();
    let damaged = other.state(engine).unwrap();
    assert!(matches!(damaged, State::Damaged(_)), "{damaged:?}");
    assert!(policy.remove(engine).unwrap());
    format!("another policy under the same keys reads {damaged:?}")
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

/// The conditions role: runs every variant and returns one line for each.
fn probe_conditions() -> String {
    let dir = tempfile::tempdir().unwrap();
    let (trees, mut launcher) = (Trees::new(&dir), Launcher::new().unwrap());
    let (made, tools) = launches(&mut launcher, &trees, &VARIANTS);
    let seen: Vec<(String, String)> = (made.iter())
        .map(|launch| one(&mut launcher, launch, &tools))
        .collect();
    made.iter()
        .for_each(|launch| launcher.cleanup(&launch.id).unwrap());
    let pair = |index: usize| (seen[index].0.as_str(), seen[index].1.as_str());
    assert_eq!(pair(0), ("ok", "ok"), "no filter: {seen:?}");
    assert_eq!(pair(4), (REFUSED, "ok"), "user and any package: {seen:?}");
    let lines = VARIANTS.iter().zip(&seen);
    let lines =
        lines.map(|(variant, (launch, host))| format!("{variant}: launch {launch}, host {host}"));
    lines.collect::<Vec<_>>().join("; ")
}

/// Adds `launch`'s variant of the filter, scoped to the target, then has
/// the launch and the host each try the target.
fn one(launcher: &mut Launcher, launch: &Launch, tools: &Path) -> (String, String) {
    let user = token::current_user_sid().unwrap();
    let engine = Engine::open(true).unwrap();
    if let Some(mut list) = conditions(&launch.id, &user, &launch.package) {
        list.push(Condition::RemoteV4(target().0));
        let (key, layer) = (
            uuid::Uuid::new_v4().as_u128(),
            FWPM_LAYER_ALE_AUTH_CONNECT_V4,
        );
        #[rustfmt::skip]
        let block = Block { key, name: "agentc test", layer, owner: None, conditions: &list, mark: &[], access: None };
        engine.add(&block).unwrap();
    }
    let lines = attempt(launcher, launch, tools);
    (outcome(&lines, "tcp").to_owned(), connect(target().1))
}

// ---- Who may read the policy ----

/// A package SID no launch has: a policy narrowed to it blocks nothing.
const NOBODY: &str = "S-1-15-2-1-2-3-4-5-6-7";

/// An account that is no administrator and that the policy names reads the
/// whole policy, as a runner does; once a filter's access list no longer
/// names it, the installer's reading says so and the account is refused the
/// filter. Blocks nothing: the policy is narrowed to a package nothing has.
#[test]
#[ignore = "adds dynamic WFP filters; needs an elevated session and the owner's consent"]
fn a_plain_account_the_policy_names_reads_it_until_an_access_list_drops_it() {
    let (engine, keys) = (Engine::open(true).unwrap(), Keys::fresh());
    let user = token::current_user_sid().unwrap();
    let policy = Policy::new(keys, std::slice::from_ref(&user)).unwrap();
    let policy = policy.narrowed_to(NOBODY);
    policy.apply(&engine).unwrap();
    eprintln!("{}", engine.access(Object::Filter, keys.filters).unwrap());
    assert_eq!(policy.audited(&engine).unwrap(), State::Present);
    let seen = as_a_plain_account(|| plain_reading(&policy));
    // A session that is not dynamic sees each filter as not persistent,
    // which it can only say of a filter it read.
    let all_read = seen.matches("not persistent").count() == 8 && !seen.contains("no ");
    assert!(all_read, "{seen}");
    engine
        .set_access(Object::Filter, keys.filters, "D:(A;;LO;;;S-1-5-18)")
        .unwrap();
    let audited = policy.audited(&engine).unwrap();
    let dropped = as_a_plain_account(|| plain_reading(&policy));
    assert!(policy.remove(&engine).unwrap());
    eprintln!("named: {seen}\naudited once dropped: {audited:?}\ndropped: {dropped}");
    let State::Damaged(faults) = audited else {
        panic!("the dropped account is not reported");
    };
    assert_eq!(
        faults,
        [format!("connect v4 filter: {user} may not read it")]
    );
    assert!(dropped.contains("0x00000005"), "{dropped}");
}

/// What this thread's account reads of `policy` in a session of its own
/// that is not dynamic, as a runner's is.
fn plain_reading(policy: &Policy) -> String {
    let state = Engine::open(false).and_then(|engine| policy.state(&engine));
    match state {
        Ok(state) => format!("{state:?}"),
        Err(error) => format!("{error:#}"),
    }
}

/// Runs `work` on this thread as this account without its administrators
/// group and without its privileges, as a service's virtual account is.
fn as_a_plain_account<T>(work: impl FnOnce() -> T) -> T {
    let token = plain_token();
    // SAFETY: the token is a live impersonation token; the thread goes
    // back to the process's token before it is closed.
    unsafe {
        assert_ne!(SetThreadToken(std::ptr::null(), token), 0);
        let done = work();
        assert_ne!(RevertToSelf(), 0);
        CloseHandle(token);
        done
    }
}

/// An impersonation token of this process's account with the
/// administrators group deny-only and every privilege it may lose removed.
fn plain_token() -> HANDLE {
    let admins: Vec<u16> = "S-1-5-32-544\0".encode_utf16().collect();
    let (mut sid, mut own, mut plain, mut thread) = (null(), null(), null(), null());
    // SAFETY: every pointer is to a live local; each handle is closed once.
    unsafe {
        assert_ne!(ConvertStringSidToSidW(admins.as_ptr(), &mut sid), 0);
        let access = TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY;
        assert_ne!(OpenProcessToken(GetCurrentProcess(), access, &mut own), 0);
        #[rustfmt::skip]
        let disabled = [SID_AND_ATTRIBUTES { Sid: sid, Attributes: 0 }];
        let (flags, none, no_sid) = (DISABLE_MAX_PRIVILEGE, std::ptr::null(), std::ptr::null());
        #[rustfmt::skip]
        let made = CreateRestrictedToken(own, flags, 1, disabled.as_ptr(), 0, none, 0, no_sid, &mut plain);
        assert_ne!(made, 0);
        let (level, kind) = (SecurityImpersonation, TokenImpersonation);
        #[rustfmt::skip]
        let copied = DuplicateTokenEx(plain, TOKEN_ALL_ACCESS, std::ptr::null(), level, kind, &mut thread);
        assert_ne!(copied, 0);
        CloseHandle(own);
        CloseHandle(plain);
        LocalFree(sid);
    }
    thread
}

/// A null handle or pointer to fill in.
fn null() -> *mut std::ffi::c_void {
    std::ptr::null_mut()
}
