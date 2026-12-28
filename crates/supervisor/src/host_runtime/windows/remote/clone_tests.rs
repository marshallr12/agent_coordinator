//! Waiting for a clone's process that is slow, and for one that is stuck:
//! real processes, answered as the runner answers.
use super::super::clones::{CloneSettings, Clones};
use super::super::launch_clone::Origin;
use super::super::launcher::LaunchSpec;
use super::tests::{Fixed, launch};
use super::*;
use std::path::{Path, PathBuf};

/// The commit every clone here is made at.
fn commit() -> String {
    "c".repeat(40)
}

/// A runner that has only its clones.
struct Cloner(Clones);

impl Cloner {
    /// Clones made by a script of `lines`, each a command.
    fn running(dir: &Path, lines: &[String]) -> Self {
        let script = dir.join("clone.cmd");
        std::fs::write(&script, lines.join("\r\n")).unwrap();
        let origin = Origin {
            url: "https://example.invalid/r.git".into(),
            name: "n".into(),
            email: "e@example.invalid".into(),
        };
        let settings = CloneSettings {
            origin,
            git_dir: None,
            mirror: PathBuf::from("m.git"),
            tools: None,
        };
        Self(Clones::run_by(Some(settings), &script))
    }
}

impl Link for Cloner {
    fn ask(&mut self, request: &Value) -> Result<Value> {
        let id = request["launch"].as_str().unwrap_or("").to_owned();
        let mut answer = match request["op"].as_str() {
            Some("clone") => {
                let at: At = serde_json::from_value(request["at"].clone())?;
                self.0.start(&id, &at, Path::new("x"))?;
                json!({})
            }
            Some("cloned") => self.0.poll(&id)?.answer(),
            Some("cleanup") => {
                self.0.forget(&id);
                json!({})
            }
            _ => json!({}),
        };
        answer["ok"] = json!(true);
        Ok(answer)
    }
}

/// [`Fixed`]'s plan, each launch in a clone.
struct Cloning;

impl Planner for Cloning {
    fn plan(&self, launch: &Launch) -> Result<(LaunchSpec, Command)> {
        Fixed.plan(launch)
    }

    fn clone_at(&self, _launch: &Launch) -> Result<Option<At>> {
        Ok(Some(At::Base {
            branch: "main".into(),
            revision: commit(),
        }))
    }
}

/// The command that says `what`.
fn say(what: &str) -> String {
    format!("@echo {what}")
}

/// The command that waits about `seconds`.
fn pause(seconds: u32) -> String {
    format!("@ping -n {} 127.0.0.1 > nul", seconds + 1)
}

/// How a launch's preparation ends when its clone's process runs `lines`
/// and each part may take `limit`, and how long that took.
fn prepared(lines: &[String], limit: Duration) -> (Result<StartIntent>, Duration) {
    let dir = tempfile::tempdir().unwrap();
    let patience = Patience {
        check_stall: limit,
        git: limit,
    };
    let cloner = Cloner::running(dir.path(), lines);
    let mut host = RemoteHost::new(Cloning, cloner).waiting(patience);
    let began = Instant::now();
    let ended = host.prepare(&launch());
    (ended, began.elapsed())
}

/// The refusal of a preparation whose clone does `lines` and is then stuck.
fn stuck_after(lines: &[String]) -> String {
    let lines = [lines, &[pause(60)]].concat();
    let (ended, took) = prepared(&lines, Duration::from_secs(3));
    assert!(took < Duration::from_secs(30), "{took:?}");
    format!("{:#}", ended.unwrap_err())
}

#[test]
fn a_check_slower_than_the_limit_is_waited_for_while_it_advances() {
    let limit = Duration::from_secs(6);
    let checked = (1..=5).flat_map(|n| [say(&format!("progress tools {n}")), pause(2)]);
    let mut lines: Vec<String> = checked.collect();
    lines.extend([say("progress git 5"), pause(1), say(&commit())]);
    let (ended, took) = prepared(&lines, limit);
    ended.unwrap();
    assert!(took > limit, "too fast to show anything: {took:?}");
}

#[test]
fn a_stuck_clone_is_given_up_and_the_part_it_was_in_is_named() {
    let check = say("progress tools 7");
    let refused = stuck_after(std::slice::from_ref(&check));
    assert!(
        refused.contains("check of the pinned tools did not advance"),
        "{refused}"
    );
    assert!(refused.contains("after 7 steps"), "{refused}");
    let refused = stuck_after(&[check, say("progress git 7")]);
    assert!(
        refused.contains("its Git was not done after 3 s"),
        "{refused}"
    );
}
