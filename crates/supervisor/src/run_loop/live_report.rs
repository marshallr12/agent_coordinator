//! The live side of [`super::report`]: sends cost-row batches with the
//! implementer's coordinator credential, which any write credential of an
//! agent principal may use to report. A failed pass is not retried for
//! [`RETRY_AFTER_MS`], so a coordinator that is down costs one request per
//! interval, not one per poll.
use super::report::{self, Delivery, Summary};
use crate::config::Config;
use crate::profile::Role;
use coordinator_client::CoordinatorClient;
use serde_json::Value;
use std::collections::HashMap;

/// How long after a pass that left rows unsent the next one waits.
pub(super) const RETRY_AFTER_MS: i64 = 10 * 60 * 1000;

/// How long after the caps were reported they are reported again, so a
/// coordinator restored from an older backup learns them again.
pub(super) const CAPS_EVERY_MS: i64 = 60 * 60 * 1000;

/// This host's name as the coordinator records it (the kernel's hostname,
/// which is what `e2e-canary.py` reports too).
pub(super) fn host_name() -> String {
    let name = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    match name.trim() {
        "" => "unknown".into(),
        name => name.chars().take(253).collect(),
    }
}

/// How the coordinator's answer to a batch is acted on: stored on a 200; a
/// 400 or 422 refuses the rows themselves; a 404 coded `project_not_found`
/// says the rows' project does not exist; a 401 or 403 means this credential
/// cannot report, which every project shares; anything else (including any
/// other 404, which an older coordinator without the route also answers) is
/// retried.
fn delivery(status: u16, body: &Value) -> Delivery {
    let data = &body["data"];
    let code = body["error"]["code"].as_str().unwrap_or("unknown");
    match status {
        200 => Delivery::Stored(
            data["accepted"].as_u64().unwrap_or(0),
            data["duplicates"].as_u64().unwrap_or(0),
        ),
        400 | 422 => Delivery::Rejected(format!("HTTP {status} {code}")),
        401 | 403 => Delivery::Retry {
            stop: true,
            reason: format!("HTTP {status} {code}"),
        },
        404 if code == "project_not_found" => Delivery::MissingProject(format!(
            "HTTP {status} {code}: the coordinator has no project {}",
            body["error"]["details"]["project_id"]
                .as_str()
                .unwrap_or("with this id")
        )),
        404 => Delivery::Retry {
            stop: false,
            reason: format!("HTTP {status} {code}"),
        },
        _ => Delivery::Retry {
            stop: true,
            reason: format!("HTTP {status} {code}"),
        },
    }
}

/// Sends every unsent ledger row; `default_project` is the project of rows
/// that name none. Never fails: what could not be sent stays unsent.
pub(super) fn pass(
    config: &Config,
    runtime: &tokio::runtime::Runtime,
    client: &CoordinatorClient,
    default_project: &str,
) -> Summary {
    let mut send = |project: &str, body: &Value, key: &str| {
        let path = format!("/api/v1/projects/{project}/telemetry/cost-rows");
        match runtime.block_on(client.mutate(&path, body, key, None)) {
            Ok(response) => delivery(response.status, &response.body),
            Err(error) => Delivery::Retry {
                stop: true,
                reason: error.to_string(),
            },
        }
    };
    report::flush(config, &host_name(), Some(default_project), &mut send)
}

/// The body of a caps report: this host's daily caps per role.
fn caps_body(config: &Config, host: &str) -> Value {
    serde_json::json!({
        "host": host,
        "impl_daily_usd": config.health.cap(Role::Implementer),
        "rev_daily_usd": config.health.cap(Role::Reviewer),
    })
}

/// The Idempotency-Keys of the caps reports. The coordinator remembers a key
/// (with the session and the body it came with) and replays or refuses it
/// afterwards, so a key derived from the caps alone would be refused with a
/// 409 under every later session and after the 30-day replay window, and a
/// replay would never refresh `reported_at`. A key therefore belongs to one
/// report: it is reused only to retry that report after a delivery that may
/// or may not have arrived, and is dropped once the report is stored.
pub(super) struct CapsReports {
    /// Tells this process's keys from those of earlier processes.
    nonce: String,
    /// How many keys this process has minted.
    minted: u64,
    /// Per project, the report not yet known to be stored: its body and key.
    unsettled: HashMap<String, (Value, String)>,
}

/// What one delivery of a caps report came to.
enum Sent {
    /// The coordinator stored the report.
    Stored,
    /// The coordinator refused the key (a 409 whose code says the key was used
    /// before or its receipt is gone): the report itself was not stored.
    DeadKey,
    /// Anything else; the report may or may not have arrived.
    Failed(String),
}

impl CapsReports {
    pub(super) fn new() -> Self {
        Self {
            nonce: uuid::Uuid::new_v4().simple().to_string(),
            minted: 0,
            unsettled: HashMap::new(),
        }
    }

    fn mint(&mut self) -> String {
        self.minted += 1;
        format!("caps-{}-{}", self.nonce, self.minted)
    }

    /// The key to send `body` for `project` with: the one of the unsettled
    /// report of the same body, else a new one.
    fn key(&mut self, project: &str, body: &Value, fresh: bool) -> String {
        if !fresh
            && let Some((was, key)) = self.unsettled.get(project)
            && was == body
        {
            return key.clone();
        }
        let key = self.mint();
        self.unsettled
            .insert(project.to_string(), (body.clone(), key.clone()));
        key
    }

    /// Reports `body` for `project` through `send(key)`: once under the key of
    /// the report's unsettled earlier attempt (or a new one), and once more
    /// under a new key if the coordinator refused that key. Returns whether
    /// the report was stored; a failure is described on stderr.
    fn report(&mut self, project: &str, body: &Value, send: &mut dyn FnMut(&str) -> Sent) -> bool {
        let mut fresh = false;
        for _ in 0..2 {
            let key = self.key(project, body, fresh);
            match send(&key) {
                Sent::Stored => {
                    self.unsettled.remove(project);
                    return true;
                }
                Sent::DeadKey if !fresh => fresh = true,
                Sent::DeadKey => break,
                Sent::Failed(reason) => {
                    eprintln!("agentc-supervisor run: report caps: {reason}");
                    return false;
                }
            }
        }
        // The key is dead, so the next attempt must not reuse it.
        self.unsettled.remove(project);
        eprintln!("agentc-supervisor run: report caps: HTTP 409 with a new key");
        false
    }
}

/// How the coordinator's answer to a caps report is acted on.
fn caps_outcome(status: u16, body: &Value) -> Sent {
    let code = body["error"]["code"].as_str().unwrap_or("unknown");
    match status {
        200 => Sent::Stored,
        409 if matches!(
            code,
            "idempotency_conflict"
                | "idempotency_receipt_expired"
                | "request_from_previous_restore"
        ) =>
        {
            Sent::DeadKey
        }
        _ => Sent::Failed(format!("HTTP {status} {code}")),
    }
}

/// Tells the coordinator the daily caps this host enforces, once per project.
/// Returns false when any report failed, so the caller tries again later. A
/// coordinator that predates the route answers 404 and counts as a failure.
pub(super) fn caps_pass(
    config: &Config,
    runtime: &tokio::runtime::Runtime,
    client: &CoordinatorClient,
    reports: &mut CapsReports,
    projects: &[&str],
) -> bool {
    let body = caps_body(config, &host_name());
    let mut sent = true;
    for project in projects {
        let path = format!("/api/v1/projects/{project}/telemetry/caps");
        let mut send = |key: &str| match runtime.block_on(client.mutate(&path, &body, key, None)) {
            Ok(response) => caps_outcome(response.status, &response.body),
            Err(error) => Sent::Failed(error.to_string()),
        };
        sent &= reports.report(project, &body, &mut send);
    }
    sent
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn caps_report_both_roles() {
        let mut config = Config::default();
        config.health.implementer_daily_usd = 12.5;
        config.health.reviewer_daily_usd = 0.0;
        let body = caps_body(&config, "h");
        assert_eq!(body["host"], "h");
        assert_eq!(body["impl_daily_usd"], 12.5);
        assert_eq!(body["rev_daily_usd"], 0.0);
    }

    /// A stand-in coordinator for the caps route: remembers the keys it has
    /// stored (as its receipts do, whatever the later body or session) and
    /// answers a key it knows with 409, as `Mutation::begin` does once the
    /// session or the receipt window differs.
    #[derive(Default)]
    struct Coordinator {
        known: Vec<String>,
        reported: u32,
        seen: Vec<String>,
    }

    impl Coordinator {
        fn send(&mut self, key: &str) -> Sent {
            self.seen.push(key.to_string());
            if self.known.iter().any(|k| k == key) {
                return caps_outcome(409, &json!({"error": {"code": "idempotency_conflict"}}));
            }
            self.known.push(key.to_string());
            self.reported += 1;
            caps_outcome(200, &json!({"data": {}}))
        }
    }

    /// The server's own 409 for a caps key stored more than 30 days ago (the
    /// file the server's telemetry test checks against its real answer) is a
    /// dead key: one resend under a new key, which the server then stores.
    #[test]
    fn the_servers_expired_key_answer_is_a_dead_key_resent_once() {
        let body: Value = serde_json::from_str(include_str!(
            "../../../server/tests/fixtures/caps/idempotency_receipt_expired.json"
        ))
        .unwrap();
        assert!(matches!(caps_outcome(409, &body), Sent::DeadKey));

        let caps = json!({"host": "h", "impl_daily_usd": 1.0, "rev_daily_usd": 2.0});
        let mut reports = CapsReports::new();
        let mut keys = Vec::new();
        let mut send = |key: &str| {
            keys.push(key.to_string());
            if keys.len() == 1 {
                caps_outcome(409, &body)
            } else {
                Sent::Stored
            }
        };
        assert!(reports.report("p", &caps, &mut send));
        assert_eq!(keys.len(), 2);
        assert_ne!(keys[0], keys[1]);
    }

    #[test]
    fn every_successful_report_gets_its_own_key_so_reported_at_refreshes() {
        let body = json!({"host": "h", "impl_daily_usd": 1.0, "rev_daily_usd": 2.0});
        let mut coordinator = Coordinator::default();
        let mut reports = CapsReports::new();
        for _ in 0..3 {
            assert!(reports.report("p", &body, &mut |k| coordinator.send(k)));
        }
        // Three stored reports (each one updates host_caps.reported_at), not
        // one stored and two replays of its receipt.
        assert_eq!(coordinator.reported, 3);
        coordinator.seen.sort();
        coordinator.seen.dedup();
        assert_eq!(coordinator.seen.len(), 3);
    }

    #[test]
    fn a_new_process_does_not_reuse_the_keys_of_an_old_one() {
        let body = json!({"host": "h", "impl_daily_usd": 1.0, "rev_daily_usd": 2.0});
        let mut coordinator = Coordinator::default();
        // The old supervisor's receipt for these very caps, made under the
        // old derivation (or whose receipt the coordinator has compacted).
        coordinator.known.push(format!("caps-{}", "0".repeat(40)));
        for _ in 0..2 {
            let mut restarted = CapsReports::new();
            assert!(restarted.report("p", &body, &mut |k| coordinator.send(k)));
        }
        assert_eq!(coordinator.reported, 2);
    }

    #[test]
    fn a_retry_of_an_undelivered_report_reuses_its_key() {
        let body = json!({"host": "h", "impl_daily_usd": 1.0, "rev_daily_usd": 2.0});
        let mut reports = CapsReports::new();
        let mut keys = Vec::new();
        let mut lost = |key: &str| {
            keys.push(key.to_string());
            Sent::Failed("timeout".into())
        };
        assert!(!reports.report("p", &body, &mut lost));
        assert!(!reports.report("p", &body, &mut lost));
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0], keys[1]);
        // Other caps are another report: another key.
        let other = json!({"host": "h", "impl_daily_usd": 3.0, "rev_daily_usd": 2.0});
        let mut coordinator = Coordinator::default();
        assert!(reports.report("p", &other, &mut |k| coordinator.send(k)));
        assert_ne!(coordinator.seen[0], keys[0]);
        // Once stored, the next report does not reuse that key.
        assert!(reports.report("p", &other, &mut |k| coordinator.send(k)));
        assert_ne!(coordinator.seen[0], coordinator.seen[1]);
    }

    #[test]
    fn a_dead_key_is_replaced_once_not_retried_forever() {
        let body = json!({"host": "h", "impl_daily_usd": 1.0, "rev_daily_usd": 2.0});
        for code in ["idempotency_conflict", "idempotency_receipt_expired"] {
            // A coordinator that refuses the first key and takes the second.
            let mut reports = CapsReports::new();
            let mut keys = Vec::new();
            let mut send = |key: &str| {
                keys.push(key.to_string());
                if keys.len() == 1 {
                    caps_outcome(409, &json!({"error": {"code": code}}))
                } else {
                    Sent::Stored
                }
            };
            assert!(reports.report("p", &body, &mut send));
            assert_eq!(keys.len(), 2);
            assert_ne!(keys[0], keys[1]);

            // One that refuses every key: one resend, then a failure, and the
            // next pass starts from a new key rather than the dead one.
            let keys = std::cell::RefCell::new(Vec::new());
            let mut refuse = |key: &str| {
                keys.borrow_mut().push(key.to_string());
                caps_outcome(409, &json!({"error": {"code": code}}))
            };
            assert!(!reports.report("p", &body, &mut refuse));
            assert_eq!(keys.borrow().len(), 2);
            assert!(!reports.report("p", &body, &mut refuse));
            let mut keys = keys.into_inner();
            assert_eq!(keys.len(), 4);
            keys.sort();
            keys.dedup();
            assert_eq!(keys.len(), 4);
        }
        // Other 409s and other failures are not resent.
        let mut reports = CapsReports::new();
        let mut calls = 0;
        let mut other = |_: &str| {
            calls += 1;
            caps_outcome(409, &json!({"error": {"code": "stale_revision"}}))
        };
        assert!(!reports.report("p", &body, &mut other));
        assert_eq!(calls, 1);
    }

    #[test]
    fn answers_map_to_deliveries() {
        let stored = json!({"data": {"accepted": 2, "duplicates": 1}});
        assert_eq!(delivery(200, &stored), Delivery::Stored(2, 1));
        let refused = json!({"error": {"code": "invalid_request"}});
        assert!(matches!(delivery(400, &refused), Delivery::Rejected(_)));
        let missing = json!({"error": {"code": "record_not_found"}});
        assert!(matches!(
            delivery(404, &missing),
            Delivery::Retry { stop: false, .. }
        ));
        // An older coordinator's 404 may not even be a JSON error.
        assert!(matches!(
            delivery(404, &json!(null)),
            Delivery::Retry { stop: false, .. }
        ));
        let gone = json!({"error": {"code": "project_not_found",
            "details": {"project_id": "p1"}}});
        match delivery(404, &gone) {
            Delivery::MissingProject(reason) => assert!(reason.contains("p1"), "{reason}"),
            other => panic!("{other:?}"),
        }
        for status in [401, 403, 409, 429, 500, 502] {
            assert!(matches!(
                delivery(status, &json!({})),
                Delivery::Retry { stop: true, .. }
            ));
        }
    }
}
