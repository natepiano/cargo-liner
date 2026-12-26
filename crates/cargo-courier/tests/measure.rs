//! The report of `measure`. The tests run only the scenarios that have no wait.

#[path = "support/folder.rs"]
mod folder;
mod support;
#[path = "support/tree.rs"]
mod tree;

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;
use std::path::PathBuf;

use serde_json::Value;
use support::courier;
use support::courier_with;
use tempfile::TempDir;
use tree::Tree;

/// The files of a caller that has its own mail, each with its content.
const CALLER_FILES: [(&str, &str); 6] = [
    ("config/send.conf", "courier.timer.machine=caller\n"),
    ("home/.claude/projects/project/known.jsonl", "{}\n"),
    ("home/.claude/sessions/known.json", "{}"),
    ("run/cargo-courier/known", "known"),
    ("staff.json", r#"{ "schema": 2, "rows": [] }"#),
    (
        "state/cargo-courier/mailboxes/staff-s00000000001/pending/known.json",
        "{}",
    ),
];
/// Each case of the scenario `limits`.
const LIMIT_CASES: [&str; 7] = [
    "exhausted",
    "http-length",
    "json-values",
    "native-request",
    "receipt-allowance",
    "receive-allowance",
    "restart",
];
const REPORT_JSON: &str = "report.json";
const REPORT_TABLE: &str = "report.md";

/// The folders that the variables of the caller name, and the folder of its report.
struct Caller {
    folder: TempDir,
    report: TempDir,
}

impl Caller {
    fn new() -> io::Result<Self> {
        let caller = Self {
            folder: folder::in_memory()?,
            report: folder::in_memory()?,
        };
        for (name, content) in CALLER_FILES {
            let path = caller.path(name);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(path, content)?;
        }
        Ok(caller)
    }

    fn path(&self, name: &str) -> PathBuf { self.folder.path().join(name) }

    /// Each file and folder of the caller.
    fn tree(&self) -> io::Result<Tree> { tree::below(self.folder.path()) }

    /// Runs `scenario` with `options` and gives its report.
    fn measure(&self, scenario: &str, options: &[&str]) -> io::Result<Value> {
        let out = self.report.path().to_string_lossy();
        let words = ["measure", scenario, "--out", &out];
        let variables = [
            ("CONF_DIR", self.path("config")),
            ("HOME", self.path("home")),
            ("STAFF_FILE", self.path("staff.json")),
            ("XDG_RUNTIME_DIR", self.path("run")),
            ("XDG_STATE_HOME", self.path("state")),
        ];
        let output = courier_with(
            &[&words[..], options].concat(),
            b"",
            &variables
                .each_ref()
                .map(|(name, path)| (*name, path.as_path())),
        )?;
        let report = fs::read(self.report.path().join(REPORT_JSON))
            .map_err(|error| io::Error::other(format!("{error}: {output:?}")))?;
        let report: Value = serde_json::from_slice(&report)?;
        assert!(output.status.success(), "{output:?}: {report}");
        assert_eq!(report["scenario"], scenario, "{report}");
        Ok(report)
    }
}

/// The values of the field `name`, which must not be empty.
fn list<'value>(value: &'value Value, name: &str) -> io::Result<&'value [Value]> {
    value[name]
        .as_array()
        .filter(|values| !values.is_empty())
        .map(Vec::as_slice)
        .ok_or_else(|| io::Error::other(format!("no list `{name}`: {value}")))
}

/// The field `name` of each entry of `list`.
fn names_of(list: &Value) -> Vec<&str> {
    let entries = list.as_array().into_iter().flatten();
    entries.filter_map(|entry| entry["name"].as_str()).collect()
}

/// The names of the entries of `folder`, in their order.
fn names(folder: &Path) -> io::Result<Vec<String>> {
    let mut names = fs::read_dir(folder)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort_unstable();
    Ok(names)
}

/// Requires each field of the usage of one process or of one run.
fn assert_usage(usage: &Value) {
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

fn assert_complete(count: &Value) {
    assert_eq!(count["state"], "complete", "{count}");
    assert!(count["value"].is_u64(), "{count}");
}

#[test]
fn startup_writes_a_report_with_each_field() -> io::Result<()> {
    let caller = Caller::new()?;
    let report = caller.measure("startup", &["--runs", "2"])?;
    let runs = list(&report, "runs")?;
    assert_eq!(runs.len(), 2, "{report}");
    for run in runs {
        for field in ["elapsed_microseconds", "allocated_bytes"] {
            assert!(run[field].is_u64(), "{field}: {run}");
        }
        assert_usage(&run["sum"]);
        for child in list(run, "children")? {
            assert!(child["name"].is_string(), "{child}");
            assert!(child["helper_peak_bytes"].is_u64(), "{child}");
            assert_usage(child);
        }
        // A system without the cold start states its absence.
        let starts = [&run["children"], &run["missing"]].map(names_of);
        assert!(starts[0].contains(&"warm start"), "{run}");
        let cold = starts.concat();
        let cold = cold.iter().filter(|name| **name == "cold start");
        assert_eq!(cold.count(), 1, "{run}");
    }
    // The private folders of the runs are gone.
    let out = caller.report.path();
    assert_eq!(names(out)?, [REPORT_JSON, REPORT_TABLE]);
    let table = fs::read_to_string(out.join(REPORT_TABLE))?;
    for text in ["startup", "cold start", "warm start"] {
        assert!(table.contains(text), "{text}: {table}");
    }
    Ok(())
}

#[test]
fn a_scenario_changes_no_file_of_the_caller() -> io::Result<()> {
    let caller = Caller::new()?;
    let before = caller.tree()?;
    caller.measure("startup", &[])?;
    assert_eq!(caller.tree()?, before);
    Ok(())
}

#[test]
fn each_limit_stops_its_command() -> io::Result<()> {
    let caller = Caller::new()?;
    let before = caller.tree()?;
    let report = caller.measure("limits", &[])?;
    let results: BTreeMap<_, _> = list(&report, "cases")?
        .iter()
        .map(|case| (case["name"].as_str(), case["result"].as_str()))
        .collect();
    let passed = LIMIT_CASES.map(|case| (Some(case), Some("passed")));
    assert_eq!(results, BTreeMap::from(passed), "{report}");
    // These cases send, store and deliver messages, and the caller has mail too.
    assert_eq!(caller.tree()?, before);
    Ok(())
}

/// The processes that each command of the only run of `report` started.
fn started_processes(report: &Value) -> io::Result<Vec<(&str, u64)>> {
    let [run] = list(report, "runs")? else {
        return Err(io::Error::other(format!("not one run: {report}")));
    };
    list(run, "children")?
        .iter()
        .map(|child| {
            let count = &child["started_processes"];
            assert_complete(count);
            child["name"].as_str().zip(count["value"].as_u64())
        })
        .collect::<Option<_>>()
        .ok_or_else(|| io::Error::other(report.to_string()))
}

#[test]
fn each_wake_for_an_absent_recipient_starts_the_same_programs() -> io::Result<()> {
    let report = Caller::new()?.measure("wake-not-live", &[])?;
    let started = started_processes(&report)?;
    let [
        ("send", _),
        ("the first wake", first),
        ("the second wake", second),
    ] = started[..]
    else {
        return Err(io::Error::other(format!("{started:?}")));
    };
    // Each pass starts the timer of the next one.
    assert_ne!(first, 0);
    assert_eq!(first, second);
    Ok(())
}

#[test]
fn restore_starts_no_timer_for_a_paused_recipient() -> io::Result<()> {
    let report = Caller::new()?.measure("restore-paused", &[])?;
    // `send` asks for the failure unit and starts the timer. The one process of `restore` asks for
    // the states of the timers.
    assert_eq!(started_processes(&report)?, [("send", 2), ("restore", 1)]);
    Ok(())
}

#[test]
fn an_unknown_scenario_or_a_used_folder_is_refused() -> io::Result<()> {
    const KNOWN: &str = "known";
    let empty = folder::in_memory()?;
    let used = folder::in_memory()?;
    for name in ["other", "work"] {
        let folder = used.path().join(name);
        fs::create_dir(&folder)?;
        fs::write(folder.join(KNOWN), name)?;
    }
    for (scenario, out) in [("startup", &used), ("other", &empty)] {
        let before = tree::below(out.path())?;
        let path = out.path().to_string_lossy();
        let output = courier(&["measure", scenario, "--out", &path], b"")?;
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_eq!(output.stdout, b"", "{output:?}");
        // The command reads no settings of its caller, so no fault of them comes first.
        assert!(
            output.stderr.starts_with(b"cargo-courier measure: "),
            "{output:?}"
        );
        // The refusal keeps each file of the folder.
        assert_eq!(tree::below(out.path())?, before);
    }
    Ok(())
}
