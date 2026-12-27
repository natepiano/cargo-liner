//! Checks for scenarios that run once.

use std::io;

use serde_json::Value;

use super::folder;
use super::measurement;
use super::support;

/// Runs the scenario once and checks the report of each command that completed.
pub(super) fn measure(scenario: &str, completed: impl Fn(&Value) -> bool) -> io::Result<Value> {
    let out = folder::temporary()?;
    let path = out.path().to_string_lossy();
    let words = ["measure", scenario, "--out", &path, "--runs", "1"];
    let output = support::courier(&words, b"")?;
    let mut report = measurement::report(scenario, out.path(), &output)?;
    assert_eq!(measurement::list(&report, "runs")?.len(), 1, "{report}");
    let run = report["runs"][0].take();
    for field in ["elapsed_microseconds", "allocated_bytes"] {
        assert!(run[field].is_u64(), "{field}: {run}");
    }
    for child in measurement::list(&run, "children")? {
        if !completed(child) {
            continue;
        }
        assert!(child["name"].is_string(), "{child}");
        assert_eq!(child["status"], "exit status: 0", "{child}");
        for field in [
            "started_microseconds",
            "ended_microseconds",
            "helper_peak_bytes",
        ] {
            assert!(child[field].is_u64(), "{field}: {child}");
        }
        measurement::assert_usage(child);
    }
    Ok(run)
}

/// The number in `field` of the entry `name` of `list`.
pub(super) fn number(run: &Value, list: &str, name: &str, field: &str) -> io::Result<u64> {
    measurement::list(run, list)?
        .iter()
        .find(|entry| entry["name"] == name)
        .and_then(|entry| entry[field].as_u64())
        .ok_or_else(|| io::Error::other(format!("no `{field}` of `{name}`: {run}")))
}

/// The value of one named result.
pub(super) fn fact(run: &Value, name: &str) -> io::Result<u64> {
    number(run, "facts", name, "value")
}
