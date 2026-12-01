//! `autonomy-window`: the exact-window autonomy read
//! (`GET …/telemetry/autonomy/window`) for the bound project. The window is
//! the half-open interval `[start, end)`. Read-only; `--json` prints the
//! complete reply, which is the export an audit keeps.
use super::*;

/// The three latency blocks of the reply, in the order the summary prints them.
const LATENCIES: [(&str, &str); 3] = [
    ("ready_to_done", "Ready to Done"),
    ("created_to_done", "Created to Done"),
    ("first_claim_to_done", "First claim to Done"),
];

#[derive(Args)]
pub(crate) struct AutonomyWindowArgs {
    /// Start of the window, included: an RFC 3339 time (2026-11-01T00:00:00Z) or epoch milliseconds.
    #[arg(long, value_name = "TIME")]
    start: String,
    /// End of the window, excluded: an RFC 3339 time or epoch milliseconds. Must not be in the future.
    #[arg(long, value_name = "TIME")]
    end: String,
}

/// Reads the window from the service; an unparseable time is refused before any request.
pub(crate) async fn run(
    cli: &Cli,
    context: &ContextData,
    args: &AutonomyWindowArgs,
) -> std::result::Result<Value, Failure> {
    let query = window_query(args).map_err(Failure::invalid)?;
    let path = operator::project_path(context, "telemetry/autonomy/window");
    operator::get(cli, context, &path, &query).await
}

/// The read's `start_ms` and `end_ms` for `args`.
fn window_query(args: &AutonomyWindowArgs) -> Result<Vec<(&'static str, String)>> {
    let time = |name: &str, text: &str| {
        coordinator_core::parse_timestamp(text).ok_or_else(|| {
            anyhow!("--{name} must be an RFC 3339 time such as 2026-11-01T00:00:00Z or epoch milliseconds, not {text:?}")
        })
    };
    let start = time("start", &args.start)?;
    let end = time("end", &args.end)?;
    Ok(vec![
        ("start_ms", start.to_string()),
        ("end_ms", end.to_string()),
    ])
}

/// Prints the summary of the reply.
pub(crate) fn print_summary(value: &Value) {
    for line in summary_lines(value) {
        println!("{line}");
    }
}

/// The summary: schema, bounds, completions and each latency's median and p90.
fn summary_lines(value: &Value) -> Vec<String> {
    let data = value.get("data").unwrap_or(value);
    let window = data.get("window").unwrap_or(&Value::Null);
    let completed = data.pointer("/value/completed").unwrap_or(&Value::Null);
    let latency = data.pointer("/value/latency").unwrap_or(&Value::Null);
    let mut lines = vec![
        format!("Schema: {}", field(data, "schema")),
        format!(
            "Window: {} to {} ({})",
            field(window, "start"),
            field(window, "end"),
            field(window, "bounds")
        ),
        format!(
            "Completions: {} ({} human-origin, {} completed externally)",
            field(completed, "count"),
            field(completed.get("by_origin").unwrap_or(&Value::Null), "human"),
            field(completed, "completed_externally")
        ),
    ];
    for (name, label) in LATENCIES {
        let Some(block) = latency.get(name) else {
            lines.push(format!("{label}: -"));
            continue;
        };
        let mut line = format!("{label}: all {}", figures(block.get("all")));
        line.push_str(&format!(
            "; human-origin {}",
            figures(block.get("human_origin"))
        ));
        for left_out in ["without_opened_at", "without_claim"] {
            if let Some(count) = block.get(left_out) {
                line.push_str(&format!("; {left_out} {}", scalar(count)));
            }
        }
        lines.push(line);
    }
    lines
}

/// `n=3 median 10s p90 20s` of one latency figure.
fn figures(latency: Option<&Value>) -> String {
    let latency = latency.unwrap_or(&Value::Null);
    let seconds = |name: &str| match latency.get(name).and_then(Value::as_f64) {
        Some(seconds) => format!("{seconds}s"),
        None => "-".to_owned(),
    };
    format!(
        "n={} median {} p90 {}",
        field(latency, "count"),
        seconds("median_seconds"),
        seconds("p90_seconds")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(start: &str, end: &str) -> AutonomyWindowArgs {
        AutonomyWindowArgs {
            start: start.into(),
            end: end.into(),
        }
    }

    #[test]
    fn times_are_rfc_3339_or_epoch_milliseconds() {
        let query = window_query(&args("2026-11-01T00:00:00Z", "1794096000000")).unwrap();
        assert_eq!(
            query,
            [
                ("start_ms", "1793491200000".to_owned()),
                ("end_ms", "1794096000000".to_owned())
            ]
        );
        // An offset is honoured and the milliseconds survive.
        let query = window_query(&args("2026-11-01T02:00:00.250+02:00", "0")).unwrap();
        assert_eq!(query[0].1, "1793491200250");
        assert_eq!(query[1].1, "0");
    }

    #[test]
    fn an_unparseable_time_is_named() {
        for (start, end, flag) in [
            ("yesterday", "1", "--start"),
            ("1", "2026-13-01T00:00:00Z", "--end"),
            ("1", "", "--end"),
            ("-5", "1", "--start"),
            ("2026-11-01", "1", "--start"),
            ("99999999999999999999", "1", "--start"),
        ] {
            let error = window_query(&args(start, end)).unwrap_err().to_string();
            assert!(error.starts_with(flag), "{error}");
        }
    }

    fn reply() -> Value {
        let block = |all: Value, human: Value| json!({"all": all, "human_origin": human});
        let figures = |n: i64, median: f64, p90: f64| json!({"count": n, "median_seconds": median, "p90_seconds": p90, "max_seconds": p90});
        let empty =
            json!({"count": 0, "median_seconds": null, "p90_seconds": null, "max_seconds": null});
        let mut ready = block(figures(3, 10.0, 30.5), figures(2, 12.0, 30.5));
        ready["without_opened_at"] = json!(1);
        let mut claim = block(empty.clone(), empty);
        claim["without_claim"] = json!(2);
        json!({"data": {
            "schema": "autonomy-window-v2",
            "window": {"start": "2026-11-01T00:00:00.000Z", "end": "2026-11-08T00:00:00.000Z",
                       "bounds": "start inclusive, end exclusive"},
            "value": {"completed": {"count": 4, "by_origin": {"human": 3, "agent": 1, "service": 0},
                                    "completed_externally": 2},
                      "latency": {"judged": "ready_to_done", "ready_to_done": ready,
                                  "created_to_done": block(figures(4, 20.0, 40.0), figures(3, 21.0, 40.0)),
                                  "first_claim_to_done": claim}}
        }})
    }

    #[test]
    fn the_summary_names_the_bounds_and_each_latency() {
        assert_eq!(
            summary_lines(&reply()),
            [
                "Schema: autonomy-window-v2",
                "Window: 2026-11-01T00:00:00.000Z to 2026-11-08T00:00:00.000Z (start inclusive, end exclusive)",
                "Completions: 4 (3 human-origin, 2 completed externally)",
                "Ready to Done: all n=3 median 10s p90 30.5s; human-origin n=2 median 12s p90 30.5s; without_opened_at 1",
                "Created to Done: all n=4 median 20s p90 40s; human-origin n=3 median 21s p90 40s",
                "First claim to Done: all n=0 median - p90 -; human-origin n=0 median - p90 -; without_claim 2",
            ]
        );
    }

    #[test]
    fn a_reply_without_the_new_blocks_still_summarizes() {
        let lines = summary_lines(&json!({"data": {"schema": "autonomy-window-v1"}}));
        assert_eq!(lines[0], "Schema: autonomy-window-v1");
        assert_eq!(lines[3], "Ready to Done: -");
    }
}
