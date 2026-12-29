//! The storage scenarios of `measure`. No test runs `mailbox-full`, `receipts-day` and
//! `traffic-day`, because each of them needs hundreds of commands.

#[path = "support/folder.rs"]
mod folder;
#[path = "support/measurement.rs"]
mod measurement;
#[path = "support/short_folder.rs"]
mod short_folder;
#[path = "support/single_run.rs"]
mod single_run;
mod support;

use std::io;

use serde_json::Value;

/// Runs `scenario` one time. Requires the usage of each command and of each group, and gives the
/// run.
fn measure(scenario: &str) -> io::Result<Value> {
    // A signal stops one cleanup command before it writes its count.
    let run = single_run::measure(scenario, |child| child["name"] != "a cleanup with a stop")?;
    for group in run["groups"].as_array().into_iter().flatten() {
        assert!(group["commands"].as_u64() > Some(1), "{group}");
        for field in ["longest_microseconds", "largest_cpu_microseconds"] {
            assert!(group[field].is_u64(), "{field}: {group}");
        }
        measurement::assert_usage(&group["sum"]);
    }
    Ok(run)
}

#[test]
fn a_cleanup_after_a_stop_removes_each_expired_file() -> io::Result<()> {
    let run = measure("cleanup")?;
    for area in ["index.json", "schedule.json"] {
        assert_ne!(
            single_run::number(&run, "storage", area, "length_bytes")?,
            0,
            "{area}"
        );
    }
    assert_eq!(
        single_run::fact(&run, "expired files before each cleanup")?,
        69
    );
    // One call looks at 64 entries, and the signal comes after their removal.
    assert_eq!(single_run::fact(&run, "expired files after the stop")?, 5);
    assert_eq!(
        single_run::fact(&run, "expired files after the first call")?,
        5
    );
    assert_eq!(single_run::number(&run, "storage", "tmp", "files")?, 0);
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
        assert!(single_run::fact(&run, name)? > bytes, "{run}");
    }
    assert_eq!(single_run::number(&run, "storage", "pending", "files")?, 0);
    Ok(())
}

#[test]
fn the_batch_report_gives_the_urgent_and_last_routine_times() -> io::Result<()> {
    let run = measure("batches-20")?;
    for name in [
        "microseconds from the first `wake` to the end of the urgent message",
        "microseconds from the first `wake` to the end of the last one",
    ] {
        single_run::fact(&run, name)?;
    }
    Ok(())
}

#[test]
fn a_restore_asks_about_many_units_in_one_call() -> io::Result<()> {
    measure("repair")?;
    let run = measure("restore-130")?;
    assert_eq!(single_run::fact(&run, "mailboxes")?, 130);
    // The restore checks 64 mailboxes in one group.
    assert_eq!(single_run::fact(&run, "calls of the timer programs")?, 3);
    assert!(
        single_run::fact(&run, "units in all calls")? >= 130,
        "{run}"
    );
    Ok(())
}
