//! Per-launch cost (autonomy plan §2.3 Cost, audit item 15). Once a launch
//! has ended, the loop reads its harness events (`$RUN/events.jsonl`),
//! appends the tokens and dollars it used to the root-owned ledger
//! `<state_dir>/costs.jsonl` against its task, session and attempt, and
//! adds the figure to the attempt's handoff summary. Claude reports its own
//! dollar cost; Codex usage is priced with the `[shadow]` price table. The
//! same events reveal a 429, which marks the vendor exhausted. A Claude
//! launch killed before its `result` event is costed from the usage of its
//! `assistant` events, priced by the model they report, and its row is
//! marked `usd_estimated` (with a `usd_unpriced_reason` when it has no
//! dollars). A reviewer launch's cost is recorded the same way
//! ([`settle_review`]), once per session.
use super::record::LaunchRecord;
use super::review_cost::ReviewLaunch;
use super::{Driver, Launch, health, select, usage};
use crate::config::Config;
use crate::estimate;
use crate::profile::Role;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Tokens and dollars one launch used.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    /// Input tokens not served from the prompt cache.
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    /// USD, when the harness reported it or the model is priced.
    pub usd: Option<f64>,
    /// The launch wrote no `result` event: the figures sum its `assistant`
    /// events and the dollars come from the price table.
    pub estimated: bool,
}

/// What a launch's event stream shows.
#[derive(Debug, Default, PartialEq)]
pub struct Digest {
    pub usage: Usage,
    /// A rate limit (429) ended the launch; holds the reset time (ms since
    /// the epoch) when the harness named one.
    pub exhausted: Option<Option<i64>>,
    /// The model the harness reported on the `assistant` events a launch
    /// without a `result` was summed from; `None` otherwise.
    pub model: Option<String>,
}

/// Reads every JSON event line: Claude's final `result` (dollars and
/// tokens, else the sum of its `assistant` messages), Codex's
/// `turn.completed` usage, and rate-limit failures.
pub fn digest(events: &[u8]) -> Digest {
    let mut digest = Digest::default();
    let mut assistant = Assistant::default();
    let mut finished = false;
    let text = String::from_utf8_lossy(events);
    for event in text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
    {
        finished |= event["type"] == "result";
        claude_result(&event, &mut digest.usage);
        assistant.add(&event);
        codex_turn(&event, &mut digest.usage);
        if let Some(reset) = rate_limited(&event) {
            digest.exhausted = Some(reset.or(digest.exhausted.flatten()));
        }
    }
    if !finished && digest.usage == Usage::default() {
        digest.model = assistant.model();
        digest.usage = assistant.total();
    }
    digest
}

/// The usage of Claude's `assistant` events, kept per message: Claude
/// writes one event per content block of a message, each repeating the
/// message's usage, so a message counts once, by its last report.
#[derive(Default)]
struct Assistant {
    messages: Vec<(Option<String>, Usage)>,
    /// The model of the last `assistant` event that named a real one.
    model: Option<String>,
}

impl Assistant {
    fn add(&mut self, event: &Value) {
        if event["type"] != "assistant" || !event["message"]["usage"].is_object() {
            return;
        }
        let message = &event["message"];
        let id = message["id"].as_str().map(str::to_owned);
        // Claude marks messages it wrote itself with a `<synthetic>` model.
        if let Some(model) = message["model"].as_str().filter(|m| !m.starts_with('<')) {
            self.model = Some(model.to_owned());
        }
        let u = &message["usage"];
        let usage = Usage {
            input_tokens: tokens(u, "input_tokens") + tokens(u, "cache_creation_input_tokens"),
            cached_input_tokens: tokens(u, "cache_read_input_tokens"),
            output_tokens: tokens(u, "output_tokens"),
            ..Usage::default()
        };
        match self
            .messages
            .iter_mut()
            .find(|(seen, _)| id.is_some() && *seen == id)
        {
            Some((_, last)) => *last = usage,
            None => self.messages.push((id, usage)),
        }
    }

    /// The model the events reported, if any.
    fn model(&self) -> Option<String> {
        self.model.clone()
    }

    /// The per-turn usage summed, marked estimated; zero when no assistant
    /// event reported usage.
    fn total(self) -> Usage {
        let mut total = Usage::default();
        for (_, usage) in &self.messages {
            total.input_tokens += usage.input_tokens;
            total.cached_input_tokens += usage.cached_input_tokens;
            total.output_tokens += usage.output_tokens;
        }
        total.estimated = !self.messages.is_empty();
        total
    }
}

/// The `n` field of `usage` as a token count.
fn tokens(usage: &Value, n: &str) -> u64 {
    usage[n].as_u64().unwrap_or(0)
}

/// Claude's `result` event replaces the usage: it totals the whole session.
fn claude_result(event: &Value, usage: &mut Usage) {
    if event["type"] != "result" {
        return;
    }
    let u = &event["usage"];
    *usage = Usage {
        input_tokens: tokens(u, "input_tokens") + tokens(u, "cache_creation_input_tokens"),
        cached_input_tokens: tokens(u, "cache_read_input_tokens"),
        output_tokens: tokens(u, "output_tokens"),
        usd: event["total_cost_usd"]
            .as_f64()
            .filter(|usd| usd.is_finite() && *usd >= 0.0),
        estimated: false,
    };
}

/// Codex reports each turn's usage; cached tokens are part of its input.
fn codex_turn(event: &Value, usage: &mut Usage) {
    if event["type"] != "turn.completed" {
        return;
    }
    let u = &event["usage"];
    let cached = tokens(u, "cached_input_tokens");
    usage.input_tokens += tokens(u, "input_tokens").saturating_sub(cached);
    usage.cached_input_tokens += cached;
    usage.output_tokens += tokens(u, "output_tokens");
}

/// `Some(reset)` when `event` reports a rate limit that ended the turn:
/// Claude's rejected `rate_limit_event` or failed `result`, or a Codex
/// `error` / `turn.failed`. Tool output is never inspected.
fn rate_limited(event: &Value) -> Option<Option<i64>> {
    let kind = event["type"].as_str()?;
    if kind == "rate_limit_event" {
        let info = &event["rate_limit_info"];
        let rejected = info["status"] == "rejected";
        return rejected.then(|| info["resetsAt"].as_i64().map(|s| s * 1000));
    }
    let (status, text) = match kind {
        "result" if event["is_error"] == true => (&event["api_error_status"], &event["result"]),
        "error" => (&event["status"], &event["message"]),
        "turn.failed" => (&event["error"]["status"], &event["error"]["message"]),
        _ => return None,
    };
    let text = text.as_str().unwrap_or("");
    (status == 429 || limit_phrase(text)).then(|| reset_suffix(text))
}

/// Whether an error message names a rate or usage limit in words; a bare
/// "429" (a line number, a token count) is not enough.
fn limit_phrase(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let phrases = [
        "rate limit",
        "rate_limit",
        "usage limit",
        "too many requests",
    ];
    phrases.iter().any(|phrase| lower.contains(phrase))
}

/// The epoch seconds after `|` in Claude's "usage limit reached|<epoch>".
fn reset_suffix(text: &str) -> Option<i64> {
    let (_, digits) = text.rsplit_once('|')?;
    let digits: String = digits.chars().take_while(char::is_ascii_digit).collect();
    digits.parse::<i64>().ok().map(|s| s * 1000)
}

/// The root-owned ledger, `<state_dir>/costs.jsonl`.
pub fn ledger(config: &Config) -> PathBuf {
    config.state_dir.join("costs.jsonl")
}

/// Settles a finished launch: marks its vendor exhausted on a 429, records
/// its cost in the ledger, and returns the sentence its handoff carries,
/// which is empty when the ledger has the launch already. `None` when the
/// cost is still open: the output may be read later, or the ledger could not
/// be written. A part of the output would leave the cost too low for good.
pub fn settle(
    driver: &impl Driver,
    config: &Config,
    launch: &Launch,
    record: &LaunchRecord,
) -> Option<String> {
    let session = launch.session_id;
    if recorded(config, Role::Implementer, &session.to_string()) {
        return Some(String::new());
    }
    let events = match driver.final_events(launch) {
        Ok(events) => events.filter(|bytes| !bytes.is_empty()),
        Err(error) => {
            eprintln!(
                "agentc-supervisor run: the cost of launch {session} is not recorded yet, and the \
                 launch is kept: {error:#}"
            );
            return None;
        }
    };
    let now = driver.now_ms();
    let costed = match &events {
        Some(events) => costed(config, launch, events, now),
        None => {
            eprintln!(
                "agentc-supervisor run: launch {session} left no output, so its cost is not known"
            );
            Costed::unknown()
        }
    };
    if let Err(error) = append(config, &entry(config, launch, record, &costed, now)) {
        eprintln!("agentc-supervisor run: record cost: {error:#}");
        return None;
    }
    Some(note(&costed.usage))
}

/// What the launch's `events` say it cost; a 429 or a usage window among
/// them is taken note of.
fn costed(config: &Config, launch: &Launch, events: &[u8], now: i64) -> Costed {
    let digest = digest(events);
    if config.health.selection.mode != select::Mode::Off {
        usage::record_events(
            config,
            Role::Implementer,
            launch.vendor.harness,
            events,
            now,
        );
    }
    if let Some(reset) = digest.exhausted {
        let minutes = i64::try_from(config.health.exhausted_minutes).unwrap_or(i64::MAX);
        let until = reset.unwrap_or(now.saturating_add(minutes.saturating_mul(60_000)));
        health::mark_exhausted(config, launch.vendor.harness, until);
    }
    let costed = priced(
        digest.usage,
        config,
        &launch.vendor.model,
        digest.model.as_deref(),
    );
    if let Some(reason) = &costed.reason {
        eprintln!("agentc-supervisor run: cost left unpriced: {reason}");
    }
    costed
}

/// Records a finished reviewer launch's cost in the ledger against its task
/// and session, unless the ledger already holds that session's reviewer row.
/// Returns whether the ledger now holds it.
pub fn settle_review(config: &Config, launch: &ReviewLaunch, events: &[u8], now: i64) -> bool {
    if review_settled(config, launch) {
        return true;
    }
    let digest = digest(events);
    if config.health.reviewer_selection.mode != select::Mode::Off {
        let (role, harness) = (Role::Reviewer, launch.vendor.harness);
        usage::record_events(config, role, harness, events, now);
        if let Some(reset) = digest.exhausted {
            let minutes = i64::try_from(config.health.exhausted_minutes).unwrap_or(i64::MAX);
            let until = reset.unwrap_or(now.saturating_add(minutes.saturating_mul(60_000)));
            health::mark_exhausted_for(config, role, harness, until);
        }
    }
    let costed = priced(
        digest.usage,
        config,
        &launch.vendor.model,
        digest.model.as_deref(),
    );
    if let Some(reason) = &costed.reason {
        eprintln!("agentc-supervisor run: review cost left unpriced: {reason}");
    }
    let usage = &costed.usage;
    let line = json!({
        "at_ms": now, "role": Role::Reviewer.slug(), "project": launch.project,
        "task": launch.task, "session": launch.session,
        "attempt": launch.attempt, "harness": health::name(launch.vendor.harness),
        "model": launch.vendor.model, "input_tokens": usage.input_tokens,
        "cached_input_tokens": usage.cached_input_tokens,
        "output_tokens": usage.output_tokens, "usd": usage.usd,
    });
    let line = selected(line, launch.choice.as_ref());
    let line = estimated(canary(config, line), &costed);
    let appended = append(config, &line);
    if let Err(error) = &appended {
        eprintln!("agentc-supervisor run: record review cost: {error:#}");
    }
    appended.is_ok()
}

/// Whether the ledger holds the reviewer launch's cost.
pub fn review_settled(config: &Config, launch: &ReviewLaunch) -> bool {
    recorded(config, Role::Reviewer, &launch.session.to_string())
}

/// Whether the ledger holds a row of `role` for `session`.
fn recorded(config: &Config, role: Role, session: &str) -> bool {
    let text = std::fs::read_to_string(ledger(config)).unwrap_or_default();
    let mut lines = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok());
    lines.any(|e| e["role"] == role.slug() && e["session"] == session)
}

/// A launch's usage with the dollars it was priced at.
struct Costed {
    usage: Usage,
    /// The price-table entry that priced an estimated row, when it is not
    /// the launch's configured model.
    priced_as: Option<String>,
    /// Why an estimated row has no dollars.
    reason: Option<String>,
}

impl Costed {
    /// The cost of a launch that left no output: no tokens and no dollars.
    fn unknown() -> Self {
        Self {
            usage: Usage::default(),
            priced_as: None,
            reason: None,
        }
    }
}

/// `usage` with dollars from the price table when the harness gave none.
/// An estimated row is priced by the model its events `reported` (the
/// configured model may be `default`, which names no real model), then by
/// the `configured` one, then by a `default` entry of `[shadow.prices]`; if
/// none has a price the row says why.
fn priced(mut usage: Usage, config: &Config, configured: &str, reported: Option<&str>) -> Costed {
    let mut costed = Costed::unknown();
    if usage.usd.is_none() {
        let table = config.shadow.price_table();
        let candidates: Vec<&str> = reported
            .into_iter()
            .chain([configured])
            .chain(usage.estimated.then_some("default"))
            .collect();
        let found = candidates
            .iter()
            .find_map(|model| price_of(&table, model).map(|price| (*model, price)));
        if let Some((model, price)) = found {
            let dollars = usage.input_tokens as f64 * price.input
                + usage.cached_input_tokens as f64 * price.cached_input
                + usage.output_tokens as f64 * price.output;
            usage.usd = Some(estimate::cents(dollars / 1_000_000.0));
            if usage.estimated && model != configured {
                costed.priced_as = Some(model.to_owned());
            }
        } else if usage.estimated {
            let reported =
                reported.map_or("no model reported".into(), |m| format!("reported {m:?}"));
            costed.reason = Some(format!(
                "no price for {reported}, configured {configured:?} or a \"default\" entry in [shadow.prices]"
            ));
        }
    }
    costed.usage = usage;
    costed
}

/// The price of `model`: its own entry, else the longest entry it extends
/// with a dated suffix (`claude-haiku-4-5-20251001` uses `claude-haiku-4-5`).
fn price_of(table: &BTreeMap<String, estimate::Price>, model: &str) -> Option<estimate::Price> {
    table.get(model).copied().or_else(|| {
        table
            .iter()
            .filter(|(key, _)| {
                model
                    .strip_prefix(key.as_str())
                    .is_some_and(|rest| rest.starts_with('-'))
            })
            .max_by_key(|(key, _)| key.len())
            .map(|(_, price)| *price)
    })
}

/// One ledger line for the launch.
fn entry(
    config: &Config,
    launch: &Launch,
    record: &LaunchRecord,
    costed: &Costed,
    now: i64,
) -> Value {
    let usage = &costed.usage;
    let line = json!({
        "at_ms": now, "role": Role::Implementer.slug(), "project": launch.project,
        "task": launch.suggestion.task, "session": launch.session_id,
        "attempt": record.attempt, "harness": health::name(launch.vendor.harness),
        "model": launch.vendor.model, "input_tokens": usage.input_tokens,
        "cached_input_tokens": usage.cached_input_tokens,
        "output_tokens": usage.output_tokens, "usd": usage.usd,
    });
    let line = selected(line, launch.choice.as_ref());
    estimated(canary(config, line), costed)
}

/// `line` with the `selection` that chose the vendor (the deciding rule and
/// the readings it saw), when a selection did.
fn selected(mut line: Value, choice: Option<&select::Choice>) -> Value {
    if let Some(choice) = choice {
        line["selection"] = json!({"rule": choice.rule, "readings": choice.readings});
    }
    line
}

/// `line` with `canary: true` when its `project` is the
/// `[run.canary_binding]` one, so per-task cost figures can leave the
/// pipeline probe out. (A canary task in a shared project is told apart by
/// its id in the end-to-end canary's results file.)
fn canary(config: &Config, mut line: Value) -> Value {
    let project = line["project"].as_str();
    if project.is_some()
        && project
            == config
                .run
                .canary_binding
                .as_ref()
                .map(|c| c.project_id.as_str())
    {
        line["canary"] = json!(true);
    }
    line
}

/// `line` with `usd_estimated: true` when the usage was summed from
/// `assistant` events, plus the `priced_model` that priced it when that was
/// not the configured model, or the `usd_unpriced_reason` when it has no
/// dollars; rows costed from a `result` carry none of these fields.
fn estimated(mut line: Value, costed: &Costed) -> Value {
    if costed.usage.estimated {
        line["usd_estimated"] = json!(true);
        if let Some(model) = &costed.priced_as {
            line["priced_model"] = json!(model);
        }
        if let Some(reason) = &costed.reason {
            line["usd_unpriced_reason"] = json!(reason);
        }
    }
    line
}

/// Appends `line` to the ledger (mode 0600, created on first use).
fn append(config: &Config, line: &Value) -> Result<()> {
    use std::io::Write;
    std::fs::create_dir_all(&config.state_dir)?;
    let mut options = std::fs::OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(ledger(config))?;
    Ok(writeln!(file, "{line}")?)
}

/// The handoff's cost sentence.
fn note(usage: &Usage) -> String {
    let usd = usage
        .usd
        .map_or("unpriced".into(), |usd| format!("${usd:.2}"));
    let estimate = if usage.estimated { ", estimated" } else { "" };
    format!(
        "Cost: {usd} ({} input, {} cached, {} output tokens{estimate}).",
        usage.input_tokens, usage.cached_input_tokens, usage.output_tokens
    )
}

/// Dollars `role` spent since `since` (ms since the epoch), from the ledger.
pub fn spent_since(config: &Config, role: Role, since: i64) -> f64 {
    let text = std::fs::read_to_string(ledger(config)).unwrap_or_default();
    let lines = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok());
    lines
        .filter(|e| e["role"] == role.slug() && e["at_ms"].as_i64().is_some_and(|at| at >= since))
        .filter_map(|e| e["usd"].as_f64())
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The events as JSON lines.
    fn lines(events: &[Value]) -> Vec<u8> {
        let text: Vec<String> = events.iter().map(Value::to_string).collect();
        text.join("\n").into_bytes()
    }

    #[test]
    fn codex_turns_add_up_and_cached_tokens_leave_the_input() {
        let turn = json!({"type": "turn.completed",
            "usage": {"input_tokens": 100, "cached_input_tokens": 60, "output_tokens": 7}});
        let digest = digest(&lines(&[turn.clone(), turn]));
        let usage = Usage {
            input_tokens: 80,
            cached_input_tokens: 120,
            output_tokens: 14,
            usd: None,
            estimated: false,
        };
        assert_eq!(
            digest,
            Digest {
                usage,
                exhausted: None,
                model: None,
            }
        );
    }

    #[test]
    fn codex_and_claude_rate_limits_are_recognised() {
        let failed = json!({"type": "turn.failed", "error": {"message": "429 Too Many Requests"}});
        assert_eq!(digest(&lines(&[failed])).exhausted, Some(None));
        let error = json!({"type": "error", "message": "You've hit your usage limit."});
        assert_eq!(digest(&lines(&[error])).exhausted, Some(None));
        let api = json!({"type": "result", "is_error": true, "api_error_status": 429});
        assert_eq!(digest(&lines(&[api])).exhausted, Some(None));
        let limit = json!({"type": "result", "is_error": true,
            "result": "Claude AI usage limit reached|1700000000"});
        assert_eq!(
            digest(&lines(&[limit])).exhausted,
            Some(Some(1_700_000_000_000))
        );
    }

    #[test]
    fn tool_output_and_token_counts_never_look_like_a_429() {
        let tool = json!({"type": "user", "message": {"content": "HTTP 429 rate limit"}});
        let allowed = json!({"type": "rate_limit_event",
            "rate_limit_info": {"status": "allowed", "resetsAt": 1}});
        let ok = json!({"type": "result", "is_error": false, "total_cost_usd": 0.5,
            "usage": {"input_tokens": 1429}});
        let digest = digest(&lines(&[tool, allowed, ok]));
        assert_eq!((digest.exhausted, digest.usage.usd), (None, Some(0.5)));
    }

    #[test]
    fn a_negative_reported_cost_is_ignored() {
        let result = json!({"type": "result", "total_cost_usd": -3.0});
        assert_eq!(digest(&lines(&[result])).usage.usd, None);
    }

    #[test]
    fn an_unrelated_error_mentioning_429_marks_nothing() {
        let error = json!({"type": "error", "message": "parse error at line 429"});
        let failed = json!({"type": "turn.failed", "error": {"message": "exit 1 after 429 ms"}});
        assert_eq!(digest(&lines(&[error, failed])).exhausted, None);
        let status = json!({"type": "turn.failed", "error": {"status": 429, "message": "x"}});
        assert_eq!(digest(&lines(&[status])).exhausted, Some(None));
    }

    #[test]
    fn unreported_dollars_come_from_the_price_table() {
        let usage = Usage {
            input_tokens: 1_000_000,
            cached_input_tokens: 0,
            output_tokens: 0,
            usd: None,
            estimated: false,
        };
        let config = Config::default();
        assert_eq!(
            priced(usage.clone(), &config, "claude-opus-5-5", None)
                .usage
                .usd,
            Some(4.0)
        );
        assert_eq!(priced(usage, &config, "unknown", None).usage.usd, None);
    }

    /// A Claude `assistant` event of message `id` reporting `output` tokens.
    fn assistant(id: &str, output: u64) -> Value {
        json!({"type": "assistant", "message": {"id": id, "usage": {
            "input_tokens": 10, "cache_creation_input_tokens": 5,
            "cache_read_input_tokens": 100, "output_tokens": output}}})
    }

    #[test]
    fn a_launch_without_a_result_is_summed_from_its_assistant_events() {
        let events = [
            assistant("m1", 3),
            assistant("m1", 7),
            assistant("m2", 1_000_000),
            json!({"type": "user", "message": {"content": "tool output"}}),
        ];
        let usage = digest(&lines(&events)).usage;
        assert_eq!(
            usage,
            Usage {
                input_tokens: 30,
                cached_input_tokens: 200,
                output_tokens: 1_000_007,
                usd: None,
                estimated: true,
            }
        );
        let config = Config::default();
        let priced = priced(usage, &config, "claude-opus-5-5", None).usage;
        assert_eq!(priced.usd, Some(20.0));
        assert!(note(&priced).ends_with("1000007 output tokens, estimated)."));
    }

    /// A killed launch's usage: 1M output tokens, estimated.
    fn killed_usage() -> Usage {
        Usage {
            output_tokens: 1_000_000,
            estimated: true,
            ..Usage::default()
        }
    }

    #[test]
    fn a_default_model_launch_is_priced_by_the_model_its_events_report() {
        let mut message = assistant("m1", 1_000_000);
        message["message"]["model"] = json!("claude-opus-5-5");
        let synthetic = json!({"type": "assistant", "message": {
            "id": "m2", "model": "<synthetic>", "usage": {"output_tokens": 0}}});
        let digest = digest(&lines(&[message, synthetic]));
        assert_eq!(digest.model.as_deref(), Some("claude-opus-5-5"));
        let config = Config::default();
        let costed = priced(digest.usage, &config, "default", digest.model.as_deref());
        assert_eq!(costed.usage.usd, Some(20.0));
        assert_eq!(costed.reason, None);
        let line = estimated(json!({"model": "default"}), &costed);
        assert_eq!(line["usd_estimated"], true);
        assert_eq!(line["priced_model"], "claude-opus-5-5");
        assert!(line.get("usd_unpriced_reason").is_none());
    }

    #[test]
    fn a_dated_model_id_uses_its_base_entry() {
        let config = Config::default();
        let costed = priced(
            killed_usage(),
            &config,
            "default",
            Some("claude-haiku-4-5-20251001"),
        );
        assert_eq!(costed.usage.usd, Some(5.0));
        let costed = priced(
            killed_usage(),
            &config,
            "default",
            Some("claude-haiku-4-50"),
        );
        assert_eq!(costed.usage.usd, None);
    }

    #[test]
    fn an_unreported_default_model_falls_back_to_the_default_price() {
        let mut config = Config::default();
        config.shadow.prices.insert(
            "default".into(),
            estimate::Price {
                input: 1.0,
                cached_input: 1.0,
                output: 3.0,
            },
        );
        let costed = priced(killed_usage(), &config, "default", None);
        assert_eq!(costed.usage.usd, Some(3.0));
        assert_eq!(costed.priced_as, None);
        // An unpriced reported model still falls through to it.
        let costed = priced(killed_usage(), &config, "default", Some("novel-model"));
        assert_eq!(costed.usage.usd, Some(3.0));
        assert_eq!(costed.priced_as, None);
        // A configured model with no price of its own is priced as `default`.
        let costed = priced(killed_usage(), &config, "novel-model", None);
        assert_eq!(costed.priced_as.as_deref(), Some("default"));
    }

    #[test]
    fn an_estimated_row_without_dollars_records_why() {
        let config = Config::default();
        let costed = priced(killed_usage(), &config, "default", Some("novel-model"));
        assert_eq!(costed.usage.usd, None);
        let reason = costed.reason.clone().expect("a reason");
        assert!(reason.contains("novel-model") && reason.contains("default"));
        let line = estimated(json!({}), &costed);
        assert_eq!(line["usd_estimated"], true);
        assert_eq!(line["usd_unpriced_reason"], json!(reason));
        // No `assistant` model at all is said too.
        let costed = priced(killed_usage(), &config, "default", None);
        assert!(
            costed
                .reason
                .is_some_and(|r| r.contains("no model reported"))
        );
        // A `result`-costed or non-estimated row carries no reason.
        let plain = Usage {
            estimated: false,
            ..killed_usage()
        };
        let costed = priced(plain, &config, "default", None);
        assert!(costed.reason.is_none());
        assert!(estimated(json!({}), &costed).get("usd_estimated").is_none());
    }

    #[test]
    fn a_result_event_wins_over_assistant_events() {
        let result = json!({"type": "result", "total_cost_usd": 2.0,
            "usage": {"input_tokens": 1, "output_tokens": 2}});
        let usage = digest(&lines(&[assistant("m1", 9), result])).usage;
        assert_eq!((usage.estimated, usage.usd), (false, Some(2.0)));
        assert_eq!((usage.input_tokens, usage.output_tokens), (1, 2));
    }

    #[test]
    fn events_with_no_assistant_usage_stay_zero_and_unestimated() {
        assert_eq!(digest(b"").usage, Usage::default());
        let user = json!({"type": "user", "message": {"content": "x"}});
        assert_eq!(digest(&lines(&[user])).usage, Usage::default());
    }
}
