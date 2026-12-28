//! What a client leaves at the runner when it goes: a real runner service,
//! without a service manager, behind a real pipe.
use super::super::journal::Stage;
use super::super::pipe_client::Client;
use super::super::runner::tests::held_at;
use super::*;
use serde_json::json;

/// The launches the service's journal names, asked over `client`.
fn journaled(client: &mut Client) -> Vec<String> {
    let answer = client.ask(&json!({"op": "recover"})).unwrap();
    let launches = answer["launches"].as_array().unwrap().iter();
    let named = launches.map(|entry| entry["launch"].as_str().unwrap().to_owned());
    named.collect()
}

/// Serves `pipe` with a runner that journals into `state` and holds one
/// launch never started and one that was, each working below `state`.
fn serve_in_a_thread(state: &Path, pipe: Pipe, host: &'static Host) {
    let state = state.to_owned();
    std::thread::spawn(move || {
        let mut runner = Runner::new(&state.join("journal")).unwrap();
        for (launch, stage) in [("waits", Stage::Prepared), ("runs", Stage::Started)] {
            held_at(&mut runner, launch, stage, &state.join(launch));
        }
        Hub::new(&ServiceSettings::default(), host, runner, Log(None)).work(pipe)
    });
}

#[test]
fn a_client_that_leaves_has_what_it_did_not_start_removed_and_nothing_else() {
    let state = tempfile::tempdir().unwrap();
    for directory in ["journal", "waits", "runs"] {
        std::fs::create_dir(state.path().join(directory)).unwrap();
    }
    let (host, me) = (Host::unheard(), token::current_user_sid().unwrap());
    let name = format!("agentc-test-left-{}", uuid::Uuid::new_v4().simple());
    let pipe = Pipe::create(&name, &me, &me, Some(host.wake())).unwrap();
    serve_in_a_thread(state.path(), pipe, host);
    let mut first = Client::connect(&name, &me).unwrap();
    let mut held = journaled(&mut first);
    held.sort();
    assert_eq!(
        held,
        ["runs", "waits"],
        "it is held while its client is there"
    );
    drop(first);
    let mut second = Client::connect(&name, &me).unwrap();
    assert_eq!(journaled(&mut second), ["runs"]);
    assert!(!state.path().join("waits").exists());
    assert!(state.path().join("runs").exists());
}
