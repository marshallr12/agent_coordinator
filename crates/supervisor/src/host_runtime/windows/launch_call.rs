//! An implementer launch's own coordinator calls (phase 8, step 8d): the
//! `windows-launch-call` subcommand, which the launch's contract names.
//!
//! A launch holds no coordinator credential. It asks the host on its
//! coordinator pipe ([`super::launch_coordinator_pipe`]) to read its task
//! or to record a checkpoint of its attempt, and the host decides
//! ([`crate::service::coordinator::launch_calls`]). This is the client for
//! those two calls; the hand-in ([`super::launch_submit`]) makes the
//! third.
use super::launch_submit::ask;
use anyhow::{Result, bail};
use serde_json::{Value, json};

/// One call a launch makes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    /// Read the launch's task.
    Task,
    /// Record a checkpoint of the launch's attempt saying `summary`.
    Checkpoint { summary: String },
}

impl Call {
    /// The call named `op` on the command line, with its `summary`.
    pub fn named(op: &str, summary: Option<&str>) -> Result<Self> {
        match (op, summary) {
            ("task", None) => Ok(Self::Task),
            ("checkpoint", Some(summary)) => Ok(Self::Checkpoint {
                summary: summary.to_owned(),
            }),
            ("checkpoint", None) => bail!("a checkpoint needs --summary"),
            ("task", Some(_)) => bail!("task takes no --summary"),
            _ => bail!("the calls are `task` and `checkpoint`, not {op:?}"),
        }
    }

    /// The request line the host reads.
    fn request(&self) -> Value {
        match self {
            Self::Task => json!({"op": "task"}),
            Self::Checkpoint { summary } => json!({"op": "checkpoint", "summary": summary}),
        }
    }

    /// What to print for the host's `answer`: the task as indented JSON
    /// or that the checkpoint is recorded; a refusal is an error that
    /// names its code.
    fn outcome(&self, answer: &Value) -> Result<String> {
        if answer["ok"] != true {
            let code = answer["error"].as_str().unwrap_or("no_answer");
            let message = answer["message"]
                .as_str()
                .unwrap_or("the host gave no reason");
            bail!("the host refused ({code}): {message}");
        }
        Ok(match self {
            Self::Task => serde_json::to_string_pretty(&answer["data"])?,
            Self::Checkpoint { .. } => "checkpoint recorded".to_owned(),
        })
    }
}

/// Makes `call` on the launch's coordinator pipe and returns what to
/// print.
pub fn run(call: &Call) -> Result<String> {
    call.outcome(&ask(&call.request())?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_two_calls_are_named_and_ask_the_hosts_two_operations() {
        assert_eq!(
            Call::named("task", None).unwrap().request(),
            json!({"op": "task"})
        );
        let saved = Call::named("checkpoint", Some("halfway")).unwrap();
        assert_eq!(
            saved.request(),
            json!({"op": "checkpoint", "summary": "halfway"})
        );
        for (op, summary) in [("checkpoint", None), ("task", Some("x")), ("submit", None)] {
            assert!(
                Call::named(op, summary).is_err(),
                "{op} {summary:?} was taken"
            );
        }
    }

    #[test]
    fn an_answer_prints_the_task_or_the_refusals_code() {
        let task = Call::Task
            .outcome(&json!({"ok": true, "data": {"id": "t1"}}))
            .unwrap();
        assert!(task.contains("\"id\": \"t1\""), "{task}");
        let saved = Call::Checkpoint {
            summary: "s".into(),
        };
        assert_eq!(
            saved.outcome(&json!({"ok": true, "data": {}})).unwrap(),
            "checkpoint recorded"
        );
        let refused = json!({"ok": false, "error": "read_only", "message": "no"});
        let error = saved.outcome(&refused).unwrap_err().to_string();
        assert!(error.contains("(read_only): no"), "{error}");
    }
}
