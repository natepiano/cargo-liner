//! The report of one call of `measure`.

use std::fs;
use std::io;
use std::path::Path;
use std::process::Output;

use serde_json::Value;

pub(crate) const REPORT_JSON: &str = "report.json";

/// The report of `scenario` in the folder `out`, after a call that ended with `output`.
pub(crate) fn report(scenario: &str, out: &Path, output: &Output) -> io::Result<Value> {
    let report = fs::read(out.join(REPORT_JSON))
        .map_err(|error| io::Error::other(format!("{error}: {output:?}")))?;
    let report: Value = serde_json::from_slice(&report)?;
    assert!(output.status.success(), "{output:?}: {report}");
    assert_eq!(report["scenario"], scenario, "{report}");
    Ok(report)
}

/// The values of the field `name`, which must not be empty.
pub(crate) fn list<'value>(value: &'value Value, name: &str) -> io::Result<&'value [Value]> {
    value[name]
        .as_array()
        .filter(|values| !values.is_empty())
        .map(Vec::as_slice)
        .ok_or_else(|| io::Error::other(format!("no list `{name}`: {value}")))
}

/// Requires each field of the usage of one process or of one run.
pub(crate) fn assert_usage(usage: &Value) {
    for field in ["user_cpu_microseconds", "system_cpu_microseconds"] {
        assert!(usage[field].is_u64(), "{field}: {usage}");
    }
    assert_ne!(
        usage["peak_resident_bytes"].as_u64().unwrap_or_default(),
        0,
        "{usage}"
    );
    for field in ["counted_read_bytes", "started_processes"] {
        assert_complete(&usage[field]);
    }
    for field in ["read_bytes", "written_bytes"] {
        let count = &usage[field];
        if cfg!(target_os = "macos") {
            assert_eq!(count["state"], "incomplete", "{field}: {usage}");
            assert!(count["reason"].is_string(), "{field}: {usage}");
        } else {
            assert_complete(count);
        }
    }
}

pub(crate) fn assert_complete(count: &Value) {
    assert_eq!(count["state"], "complete", "{count}");
    assert!(count["value"].is_u64(), "{count}");
}
