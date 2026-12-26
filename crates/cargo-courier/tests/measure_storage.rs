//! The storage scenarios of `measure`. No test runs `mailbox-full`, `receipts-day` and
//! `traffic-day`, because each of them needs hundreds of commands.

#[path = "support/folder.rs"]
mod folder;
#[path = "support/measurement.rs"]
mod measurement;
mod support;

use std::io;

use serde_json::Value;

/// Runs `scenario` one time. Requires the usage of each command and of each group, and gives the
/// run.
fn measure(scenario: &str) -> io::Result<Value> {
    let out = folder::in_memory()?;
    let path = out.path().to_string_lossy();
    let words = ["measure", scenario, "--out", &path, "--runs", "1"];
    let output = support::courier(&words, b"")?;
    let mut report = measurement::report(scenario, out.path(), &output)?;
    let run = report["runs"][0].take();
    for field in ["elapsed_microseconds", "allocated_bytes"] {
        assert!(run[field].is_u64(), "{field}: {run}");
    }
    for child in measurement::list(&run, "children")? {
        // A signal stops one command of `cleanup`, so that one has no own count.
        if child["name"] != "a cleanup with a stop" {
            measurement::assert_usage(child);
            assert_eq!(child["status"], "exit status: 0", "{child}");
        }
    }
    for group in run["groups"].as_array().into_iter().flatten() {
        assert!(group["commands"].as_u64() > Some(1), "{group}");
        for field in ["longest_microseconds", "largest_cpu_microseconds"] {
            assert!(group[field].is_u64(), "{field}: {group}");
        }
        measurement::assert_usage(&group["sum"]);
    }
    Ok(run)
}

/// The number in `field` of the entry `name` of `list`.
fn number(run: &Value, list: &str, name: &str, field: &str) -> io::Result<u64> {
    measurement::list(run, list)?
        .iter()
        .find(|entry| entry["name"] == name)
        .and_then(|entry| entry[field].as_u64())
        .ok_or_else(|| io::Error::other(format!("no `{field}` of `{name}`: {run}")))
}

#[test]
fn a_cleanup_after_a_stop_removes_each_expired_file() -> io::Result<()> {
    let run = measure("cleanup")?;
    for area in ["index.json", "schedule.json"] {
        assert_ne!(number(&run, "storage", area, "length_bytes")?, 0, "{area}");
    }
    let facts = |name| number(&run, "facts", name, "value");
    assert_eq!(facts("expired files before each cleanup")?, 69);
    // One call looks at 64 entries, and the signal comes after their removal.
    assert_eq!(facts("expired files after the stop")?, 5);
    assert_eq!(facts("expired files after the first call")?, 5);
    assert_eq!(number(&run, "storage", "tmp", "files")?, 0);
    Ok(())
}

#[test]
fn a_wake_gives_the_size_of_its_batch() -> io::Result<()> {
    measure("wake-empty")?;
    let run = measure("wake-batch")?;
    for (name, bytes) in [
        ("bytes of the notice with a full batch", 16_384),
        ("bytes of the notice with 32 KiB", 30_720),
    ] {
        assert!(number(&run, "facts", name, "value")? > bytes, "{run}");
    }
    assert_eq!(number(&run, "storage", "pending", "files")?, 0);
    Ok(())
}

#[test]
fn an_urgent_message_ends_before_the_last_routine_batch() -> io::Result<()> {
    let run = measure("batches-20")?;
    let end = |name| number(&run, "facts", name, "value");
    let urgent = end("microseconds from the first `wake` to the end of the urgent message")?;
    let last = end("microseconds from the first `wake` to the end of the last one")?;
    assert!(urgent < last, "{urgent} {last}");
    Ok(())
}

#[test]
fn a_restore_asks_about_many_units_in_one_call() -> io::Result<()> {
    measure("repair")?;
    let run = measure("restore-130")?;
    let facts = |name| number(&run, "facts", name, "value");
    assert_eq!(facts("mailboxes")?, 130);
    // The restore checks 64 mailboxes in one group.
    assert_eq!(facts("calls of the timer programs")?, 3);
    assert!(facts("units in all calls")? >= 130, "{run}");
    Ok(())
}
