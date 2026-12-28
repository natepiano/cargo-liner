//! The report of `measure`. The tests run only the scenarios that have no wait.

#[path = "support/folder.rs"]
mod folder;
#[path = "support/measurement.rs"]
mod measurement;
mod support;
#[path = "support/tree.rs"]
mod tree;

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::process::Child;
use std::process::Command;
use std::process::Stdio;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use measurement::REPORT_JSON;
use measurement::assert_complete;
use measurement::assert_usage;
use measurement::list;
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
const MEASURE: &str = "measure";
const OUT: &str = "--out";
const POLL_INTERVAL: Duration = Duration::from_millis(1);
const PROGRAM: &str = env!("CARGO_BIN_EXE_cargo-courier");
const REPORT_TABLE: &str = "report.md";
const RUNS: &str = "--runs";
const SEND_DIRECT_CLAUDE: &str = "send-direct-claude";
const SOCKET_TEST_LIMIT: Duration = Duration::from_secs(30);
const STARTUP: &str = "startup";
const TEST_CLOCK: &str = "COURIER_TEST_CLOCK";
const TMP: &str = "/tmp";

/// The folders that the variables of the caller name, and the folder of its report.
struct Caller {
    folder: TempDir,
    report: TempDir,
}

impl Caller {
    fn new() -> io::Result<Self> {
        let caller = Self {
            folder: folder::temporary()?,
            report: folder::temporary()?,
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
        let words = [MEASURE, scenario, OUT, &out];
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
        measurement::report(scenario, self.report.path(), &output)
    }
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

/// The shell keeps its process ID across `exec`. Send it a path that fits that ID.
#[test]
fn the_socket_path_fits_at_the_limit_and_one_more_byte_stops_the_command() -> io::Result<()> {
    // The parent and the process ID share the space left after /c, -0, the suffix and zero.
    let available = if cfg!(target_os = "macos") { 48 } else { 52 };
    for extra in [0, 1] {
        let root = TempDir::new_in(TMP)?;
        let report = folder::temporary()?;
        let out = report.path().join("out");
        let mut child = Command::new("/bin/sh")
            .env_clear()
            .env(TEST_CLOCK, MEASURE)
            .args([
                "-ec",
                r#"read -r TMPDIR; export TMPDIR; exec "$@""#,
                MEASURE,
            ])
            .arg(PROGRAM)
            .args([MEASURE, SEND_DIRECT_CLAUDE, OUT])
            .arg(&out)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let limit = available - child.id().to_string().len();
        let bytes = limit + extra;
        let padding = "a".repeat(bytes - root.path().as_os_str().len() - 1);
        let temporary = root.path().join(padding);
        let setup = fs::create_dir(&temporary).and_then(|()| {
            let mut input = child
                .stdin
                .take()
                .ok_or_else(|| io::Error::other("no input pipe"))?;
            writeln!(input, "{}", temporary.display())
        });
        // Close the pipe even if the setup failed.
        drop(child.stdin.take());
        // If the request socket no longer fits, the sender cannot wake the recipient.
        let start = Instant::now();
        while child.try_wait()?.is_none() {
            if start.elapsed() >= SOCKET_TEST_LIMIT {
                child.kill()?;
                child.wait()?;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "measure did not finish at the socket path limit",
                ));
            }
            thread::sleep(POLL_INTERVAL);
        }
        let output = child.wait_with_output()?;
        setup?;
        if extra == 0 {
            measurement::report(SEND_DIRECT_CLAUDE, &out, &output)?;
            continue;
        }
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_eq!(output.stdout, b"");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            format!(
                "cargo-courier measure: `TMPDIR`: `{}` has {bytes} bytes. The limit is {limit} \
                 bytes. Set `TMPDIR` to a shorter folder.\n",
                temporary.display()
            )
        );
        assert!(!out.try_exists()?);
        assert_eq!(names(&temporary)?, [""; 0]);
    }
    Ok(())
}

/// Read the names while the runtime folder exists. The caller waits even if the read fails.
fn names_during_startup(child: &mut Child, temporary: &Path) -> io::Result<Vec<String>> {
    let runtime = temporary.join(format!("c{}-0", child.id()));
    loop {
        if runtime.is_dir() {
            let during = names(Path::new(TMP))?;
            if runtime.is_dir() {
                return Ok(during);
            }
        }
        if let Some(status) = child.try_wait()? {
            return Err(io::Error::other(format!(
                "measure ended with {status} before the test could read {TMP} while {} existed",
                runtime.display()
            )));
        }
        thread::yield_now();
    }
}

#[test]
fn a_live_measurement_keeps_its_runtime_folder_in_tmpdir() -> io::Result<()> {
    let temporary = TempDir::new_in(TMP)?;
    let out = folder::temporary()?;
    let before = names(Path::new(TMP))?;
    let mut child = Command::new(PROGRAM)
        .env_clear()
        .env(TEST_CLOCK, MEASURE)
        .env("TMPDIR", temporary.path())
        .args([MEASURE, STARTUP, RUNS, "4", OUT])
        .arg(out.path())
        .spawn()?;
    let pid = child.id();
    let during = names_during_startup(&mut child, temporary.path());
    let status = child.wait()?;
    let during = during?;
    assert!(status.success(), "{status}");
    let short = format!("c{pid}-");
    let long = format!("courier-{pid}-");
    for name in during {
        if name.starts_with(&short) || name.starts_with(&long) {
            assert!(before.contains(&name), "measure created {TMP}/{name}");
        }
    }
    Ok(())
}

#[test]
fn startup_writes_a_report_with_each_field() -> io::Result<()> {
    let caller = Caller::new()?;
    let report = caller.measure(STARTUP, &[RUNS, "2"])?;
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
    for text in [STARTUP, "cold start", "warm start"] {
        assert!(table.contains(text), "{text}: {table}");
    }
    Ok(())
}

#[test]
fn a_scenario_changes_no_file_of_the_caller() -> io::Result<()> {
    let caller = Caller::new()?;
    let before = caller.tree()?;
    caller.measure(STARTUP, &[])?;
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
    let empty = folder::temporary()?;
    let used = folder::temporary()?;
    for name in ["other", "work"] {
        let folder = used.path().join(name);
        fs::create_dir(&folder)?;
        fs::write(folder.join(KNOWN), name)?;
    }
    for (scenario, out) in [(STARTUP, &used), ("other", &empty)] {
        let before = tree::below(out.path())?;
        let path = out.path().to_string_lossy();
        let output = courier(&[MEASURE, scenario, OUT, &path], b"")?;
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

#[cfg(debug_assertions)]
#[test]
fn a_measurement_refuses_a_still_clock_before_it_writes_a_file() -> io::Result<()> {
    let out = folder::temporary()?;
    let folder = out.path().canonicalize()?;
    let record = folder.join("record");
    let path = folder.to_string_lossy();
    let file = record.to_string_lossy();
    let scenario = [MEASURE, STARTUP, OUT, &path];
    let helper = [MEASURE, "child", &file, "--", "/bin/sh", "-c", "exit 0"];
    for words in [scenario.as_slice(), helper.as_slice()] {
        for clock in ["still", "still-no-flush"] {
            let output = courier_with(words, b"", &[(TEST_CLOCK, Path::new(clock))])?;
            assert_eq!(output.status.code(), Some(2), "{output:?}");
            assert_eq!(
                String::from_utf8_lossy(&output.stderr),
                "cargo-courier measure: remove COURIER_TEST_CLOCK before you measure with the \
                 machine clock\n",
                "{output:?}"
            );
            assert_eq!(names(out.path())?, Vec::<String>::new());
        }
    }
    Ok(())
}
