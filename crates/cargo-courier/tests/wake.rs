//! The `wake` command. The settings of the machine name no route, so both routes are off.

#[path = "support/folder.rs"]
mod folder;
#[path = "support/machine.rs"]
mod machine;
#[path = "support/mark_names.rs"]
mod mark_names;
#[path = "support/recorders.rs"]
mod recorders;
#[path = "support/request.rs"]
mod request;
#[path = "support/request_replies.rs"]
mod request_replies;
#[path = "support/short_folder.rs"]
mod short_folder;
#[path = "support/staff_record.rs"]
mod staff_record;
mod support;
#[path = "support/temporary_machine.rs"]
mod temporary_machine;

use std::array;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::path::PathBuf;
use std::process::Output;
use std::process::Stdio;
use std::thread;
use std::time::SystemTime;

use machine::BUILDER;
use machine::HERE;
use machine::Machine;
use machine::SYSTEMCTL;
use machine::SYSTEMD_RUN;
use machine::THERE;
use mark_names::DIRECT_FAILURES;
use mark_names::MACHINE_FAILURES;
use mark_names::SESSION_RECORDS;
use request::Request;
use request::time;
use serde_json::Value;
use serde_json::json;
use staff_record::OWNER_DUTY;
use staff_record::change_staff;
use staff_record::set_duties;
use support::courier;
use temporary_machine::TemporaryMachine;

const INDEX: &str = "index.json";
const LOCK: &str = ".lock";
/// The mailbox of planner.
const PLANNER: &str = "staff-s00000000004";
/// A time that is over, for a deadline.
const PAST: &str = "2026-01-01T00:00:00Z";
const PROGRAM: &str = env!("CARGO_BIN_EXE_cargo-courier");
/// The mailbox of reader, who can get the alert duty.
const READER: &str = "staff-s00000000007";
const QUIET_MINUTES: u64 = 20_000;
const SCHEDULE: &str = "schedule.json";
const WAKE: [&str; 3] = ["wake", "--mailbox", BUILDER];

/// The machine of builder. It records each call of the service manager and starts no timer.
fn machine() -> io::Result<TemporaryMachine> {
    let machine = TemporaryMachine::new(THERE, PROGRAM)?;
    // A slow disk must not make a wake due or a request too old.
    fs::write(
        machine.settings().join("send.conf"),
        format!(
            "courier.timer.machine={THERE}\n\
                 courier.repair.interval_seconds=1000000\n\
                 producer_batch_minutes={QUIET_MINUTES}\n\
                 session_batch_minutes={QUIET_MINUTES}\n\
                 courier.clock.skew_seconds=1000000\n"
        ),
    )?;
    for program in [SYSTEMCTL, SYSTEMD_RUN] {
        machine.add_recorder(program, "")?;
    }
    Ok(machine)
}

// Admission takes the quiet period from the sender. A pass takes it from the local settings.
fn mail(body: &str) -> Request { Request::new(body).with("/quiet/minutes", json!(QUIET_MINUTES)) }

fn urgent(body: &str) -> Request { mail(body).with("/message/priority", json!("urgent")) }

fn assert_done(output: &Output) {
    assert!(output.status.success(), "{output:?}");
}

/// The content of a file in the mailbox of builder.
fn stored(machine: &Machine, file: &str) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(
        machine.mailbox(BUILDER).join(file),
    )?)?)
}

/// Writes a file in the mailbox of builder.
fn store(machine: &Machine, file: &str, content: &Value) -> io::Result<()> {
    fs::write(machine.mailbox(BUILDER).join(file), content.to_string())
}

/// Takes the wake out of the schedule of builder.
fn forget_wake(machine: &Machine) -> io::Result<()> {
    let mut schedule = stored(machine, SCHEDULE)?;
    schedule["wake"] = Value::Null;
    store(machine, SCHEDULE, &schedule)
}

/// Leaves a staff record without builder.
fn forget_staff(machine: &Machine) -> io::Result<()> {
    let staff = machine.staff_file();
    fs::remove_file(&staff)?;
    fs::write(&staff, r#"{ "schema": 2, "rows": [] }"#)
}

/// The text of each message in the mailbox `mailbox`.
fn texts(machine: &Machine, mailbox: &str) -> io::Result<Vec<String>> {
    machine
        .pending(mailbox)?
        .into_iter()
        .map(|path| {
            let message: Value = serde_json::from_slice(&fs::read(path)?)?;
            Ok(message["body"].as_str().unwrap_or_default().to_owned())
        })
        .collect()
}

/// Leaves a staff record that no command can read.
fn damage_staff(machine: &Machine) -> io::Result<()> {
    let staff = machine.staff_file();
    fs::remove_file(&staff)?;
    fs::write(&staff, "{")
}

/// Leaves an index that the recovery of a pass refuses.
fn damage_index(machine: &Machine) -> io::Result<()> { store(machine, INDEX, &json!({})) }

/// The service manager refuses only the next timer.
fn refuse_next_timer(machine: &Machine) -> io::Result<()> {
    let refused = machine.root().join("refused");
    let refused = refused.display();
    machine.add_recorder(
        SYSTEMD_RUN,
        &format!("if [ ! -e '{refused}' ]; then : > '{refused}'; exit 1; fi"),
    )
}

/// The message files of builder with their content.
fn messages(machine: &Machine) -> io::Result<BTreeMap<PathBuf, Vec<u8>>> {
    machine
        .pending(BUILDER)?
        .into_iter()
        .map(|path| Ok((path.clone(), fs::read(path)?)))
        .collect()
}

/// Each of `requests` waits in the index in this order, and no delivery has it.
fn assert_waiting(machine: &Machine, requests: &[Request]) -> io::Result<()> {
    let index = stored(machine, INDEX)?;
    let waiting: Vec<_> = index["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| (entry["id"].clone(), entry["state"].clone()))
        .collect();
    let sent: Vec<_> = requests
        .iter()
        .map(|request| (json!(request.id()), json!("pending")))
        .collect();
    assert_eq!(waiting, sent, "{index}");
    Ok(())
}

/// The file of the repair request of builder.
fn repair_request(machine: &Machine) -> PathBuf {
    let name = format!("{THERE}-{BUILDER}.json");
    machine.state().join("cargo-courier/repairs").join(name)
}

/// The repair request of builder after a pass that no timer started and that fails.
fn failed_wake(machine: &Machine) -> io::Result<Value> {
    let output = machine.run(&WAKE, b"")?;
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    Ok(serde_json::from_slice(&fs::read(repair_request(machine))?)?)
}

/// The file with the last failure of a `restore` for all mailboxes.
fn failure_file(machine: &Machine) -> PathBuf {
    machine.state().join("cargo-courier/restore-failure.json")
}

/// Runs `restore` with `options`, which fails and asks for the units with the name `unit`.
fn assert_restore_fails(machine: &Machine, options: &[&str], unit: &str) -> io::Result<()> {
    let output = machine.run(&[&["restore"][..], options].concat(), b"")?;
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let calls = machine.calls(SYSTEMCTL)?;
    let units = format!(" {unit}.timer {unit}.service");
    assert!(
        calls
            .lines()
            .last()
            .is_some_and(|call| call.ends_with(&units)),
        "{calls}"
    );
    Ok(())
}

/// The version in the unit name of `wake`. A pass that keeps a wake changes its stored version, and
/// the name stays.
fn unit_version(wake: &Value) -> &str {
    wake["unit"]
        .as_str()
        .and_then(|unit| unit.rsplit('-').next())
        .unwrap_or_default()
}

/// The stored wake, after proof that its time comes later and that its timer runs.
fn armed_wake(machine: &Machine) -> io::Result<Value> {
    let wake = stored(machine, SCHEDULE)?["wake"].take();
    let armed_for = wake["armed_for"].as_str().unwrap_or_default();
    assert!(armed_for > time(SystemTime::now()).as_str(), "{wake}");

    let unit = wake["unit"].as_str().unwrap_or_default();
    let option = format!(" --unit={unit} ");
    let command = format!(
        " cargo-courier wake --mailbox {BUILDER} --version {}",
        unit_version(&wake)
    );
    let starts = machine.calls(SYSTEMD_RUN)?;
    let started = starts
        .lines()
        .filter(|line| line.contains(&option) && line.ends_with(&command));
    assert_eq!(started.count(), 1, "{wake}: {starts}");
    let calls = machine.calls(SYSTEMCTL)?;
    assert!(!calls.contains(&format!(" stop {unit}.timer\n")), "{calls}");
    Ok(wake)
}

#[test]
fn a_wake_of_an_empty_mailbox_starts_no_timer() -> io::Result<()> {
    // No folder of the `PATH` has a program here, so the command needs none.
    assert_done(&courier(&WAKE, b"")?);

    let machine = machine()?;
    fs::create_dir_all(machine.mailbox(BUILDER))?;
    assert_done(&machine.run(&WAKE, b"")?);
    // The command makes no files for a mailbox that has none.
    assert_eq!(fs::read_dir(machine.mailbox(BUILDER))?.count(), 0);
    for program in [SYSTEMCTL, SYSTEMD_RUN] {
        assert_eq!(machine.calls(program)?, "", "{program}");
    }

    // Here the mailbox has its files and no work.
    mail("text").assert_reply(&machine, "kept")?;
    for path in machine.pending(BUILDER)? {
        fs::remove_file(path)?;
    }
    let mut index = stored(&machine, INDEX)?;
    index["entries"] = json!([]);
    store(&machine, INDEX, &index)?;
    let mut schedule = stored(&machine, SCHEDULE)?;
    schedule["wake"] = Value::Null;
    schedule["batch_start"] = Value::Null;
    schedule["deadlines"] = json!({});
    schedule["counts"]["routine"] = json!({ "messages": 0, "bytes": 0 });
    schedule["counts"]["allocated_bytes"] = json!(0);
    store(&machine, SCHEDULE, &schedule)?;
    let calls =
        || -> io::Result<_> { Ok((machine.calls(SYSTEMCTL)?, machine.calls(SYSTEMD_RUN)?)) };
    let before = calls()?;
    assert_done(&machine.run(&WAKE, b"")?);
    assert_eq!(calls()?, before);
    assert_eq!(stored(&machine, SCHEDULE)?, schedule);
    Ok(())
}

#[test]
fn two_wakes_at_one_time_leave_an_index_and_a_schedule_that_agree() -> io::Result<()> {
    let machine = machine()?;
    let requests = [mail("first"), urgent("second")];
    let [first, second] = &requests;
    first.assert_reply(&machine, "kept")?;
    let schedule = machine.mailbox(BUILDER).join(SCHEDULE);
    let before = fs::read(&schedule)?;
    second.assert_reply(&machine, "kept")?;
    // A writer that stops between its two files leaves the new index with the old schedule. Both
    // processes find work, so both can change the files.
    fs::write(&schedule, before)?;
    let versions = || -> io::Result<_> {
        Ok((
            stored(&machine, INDEX)?["version"].take(),
            stored(&machine, SCHEDULE)?["index_version"].take(),
        ))
    };
    let (index_version, schedule_version) = versions()?;
    assert_ne!(index_version, schedule_version);

    // Limit: nothing proves that the two processes overlap. The second one can start after the end
    // of the first one.
    let outputs = thread::scope(|scope| {
        let tasks: [_; 2] = array::from_fn(|_| scope.spawn(|| machine.run(&WAKE, b"")));
        tasks
            .into_iter()
            .map(|task| {
                task.join()
                    .unwrap_or_else(|_| Err(io::Error::other("a thread stopped")))
            })
            .collect::<io::Result<Vec<_>>>()
    })?;
    for output in &outputs {
        assert_done(output);
    }
    let (index_version, schedule_version) = versions()?;
    assert!(index_version.is_u64(), "{index_version}");
    assert_eq!(index_version, schedule_version);
    assert_waiting(&machine, &requests)?;
    armed_wake(&machine)?;
    Ok(())
}

#[test]
fn a_wake_with_both_routes_off_keeps_each_message() -> io::Result<()> {
    let machine = machine()?;
    let requests = [mail("first"), urgent("second"), mail("third")];
    for request in &requests {
        request.assert_reply(&machine, "kept")?;
    }
    let sent = messages(&machine)?;
    assert_eq!(sent.len(), requests.len());

    // The urgent message is due, so the pass uses the wake of `receive` and needs a new one.
    assert_done(&machine.run(&WAKE, b"")?);
    assert_eq!(messages(&machine)?, sent);
    assert_waiting(&machine, &requests)?;
    let wake = armed_wake(&machine)?;

    // The new wake covers the same work, so a timer with an old version changes nothing.
    assert_done(&machine.run(&[&WAKE[..], &["--version", "1"]].concat(), b"")?);
    assert_eq!(messages(&machine)?, sent);
    assert_waiting(&machine, &requests)?;
    let kept = armed_wake(&machine)?;
    assert_eq!(
        (&kept["unit"], &kept["armed_for"]),
        (&wake["unit"], &wake["armed_for"])
    );
    Ok(())
}

#[test]
fn a_wake_before_the_time_of_its_timer_starts_a_new_one() -> io::Result<()> {
    let machine = machine()?;
    mail("text").assert_reply(&machine, "kept")?;
    let used = armed_wake(&machine)?;

    let version = ["--version", unit_version(&used)];
    assert_done(&machine.run(&[&WAKE[..], &version].concat(), b"")?);
    let next = armed_wake(&machine)?;
    assert_ne!(next["unit"], used["unit"]);
    assert_eq!(next["armed_for"], used["armed_for"]);
    Ok(())
}

#[test]
fn a_wake_that_cannot_read_the_staff_record_fails_and_keeps_each_deadline() -> io::Result<()> {
    let machine = machine()?;
    // The urgent message is due, so a pass that continues changes the schedule.
    for request in [mail("first"), urgent("second")] {
        request.assert_reply(&machine, "kept")?;
    }
    let state = || -> io::Result<_> {
        Ok((
            stored(&machine, SCHEDULE)?,
            messages(&machine)?,
            machine.calls(SYSTEMD_RUN)?,
        ))
    };
    let before = state()?;
    let earlier_calls = machine.calls(SYSTEMCTL)?;
    let staff = machine.staff_file();
    let members = fs::read(&staff)?;
    damage_staff(&machine)?;

    let output = machine.run(&WAKE, b"")?;
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        stderr.contains(
            "the recipient cannot be read: the staff index cannot be built: the staff record: "
        ),
        "{stderr}"
    );
    assert_eq!(state()?, before);
    // The command asks only for the timer, which covers the work and stays.
    let calls = machine.calls(SYSTEMCTL)?;
    let new_calls = calls.strip_prefix(&earlier_calls).unwrap_or(&calls);
    let timer = before.0["wake"]["unit"].as_str().unwrap_or_default();
    let question = format!("--user show --property=Id --property=LoadState {timer}.timer\n");
    assert_eq!(new_calls, question);
    let request: Value = serde_json::from_slice(&fs::read(repair_request(&machine))?)?;
    assert_eq!(
        (&request["owner"], &request["mailbox"], &request["version"]),
        (&json!(THERE), &json!(BUILDER), &Value::Null)
    );
    assert_eq!(request["alert"], "none");
    let error = request["error"].as_str().unwrap_or_default();
    assert!(
        !error.is_empty() && stderr.contains(error),
        "{request}: {stderr}"
    );

    fs::remove_file(&staff)?;
    fs::write(&staff, members)?;
    assert_done(&machine.run(&WAKE, b"")?);
    assert!(!repair_request(&machine).exists());
    Ok(())
}

#[test]
fn a_wake_for_an_unknown_recipient_keeps_the_mail_and_is_no_failure() -> io::Result<()> {
    let machine = machine()?;
    let requests = [mail("first"), urgent("second")];
    for request in &requests {
        request.assert_reply(&machine, "kept")?;
    }
    let sent = messages(&machine)?;
    let staff = machine.staff_file();
    let members = fs::read(&staff)?;
    forget_staff(&machine)?;

    assert_done(&machine.run(&WAKE, b"")?);
    assert_eq!(messages(&machine)?, sent);
    assert_waiting(&machine, &requests)?;
    armed_wake(&machine)?;
    assert!(!repair_request(&machine).exists());
    let delay = || -> io::Result<Value> { Ok(stored(&machine, SCHEDULE)?["delay"].take()) };
    assert_eq!(delay()?["kind"], "delayed");
    assert_eq!(delay()?["cause"], "the recipient is not live");

    // The route is off, so nobody expects a delivery to the member that is there again.
    fs::remove_file(&staff)?;
    fs::write(&staff, members)?;
    assert_done(&machine.run(&WAKE, b"")?);
    assert_eq!(delay()?["kind"], "not_delayed");
    Ok(())
}

#[test]
fn a_notice_goes_to_a_sender_of_this_machine_and_to_the_holder_of_the_alert_duty() -> io::Result<()>
{
    let unreachable = "did not get a notice: the sender is on the machine `laptop`.";
    for sender_machine in [THERE, HERE] {
        let is_here = sender_machine == THERE;
        let machine = machine()?;
        machine.add_recorder("ssh", "")?;
        set_duties(&machine, &[("reader", &[OWNER_DUTY])])?;
        let body = "a text for the recipient only";
        let route = json!({ "address": "staff:s00000000004", "machine": sender_machine });
        let request = mail(body).with("/message/reply_route", route);
        request.assert_reply(&machine, "kept")?;

        // Nothing proves the end of a delivery whose claim is damaged.
        let delivery = Request::new("").id();
        let mut index = stored(&machine, INDEX)?;
        index["entries"][0]["state"] = json!("claimed");
        index["entries"][0]["delivery"] = json!(delivery);
        store(&machine, INDEX, &index)?;
        let claim = format!("delivery/{delivery}.json");
        fs::write(machine.mailbox(BUILDER).join(claim), "{")?;

        for _ in 0..2 {
            assert_done(&machine.run(&WAKE, b"")?);
            let [notices, alerts] = [texts(&machine, PLANNER)?, texts(&machine, READER)?];
            assert_eq!((notices.len(), alerts.len()), (usize::from(is_here), 1));
            for text in notices.iter().chain(&alerts) {
                let line = format!("Delivery of message {} from tester ", request.id());
                assert!(text.starts_with(&line) && !text.contains(body), "{text}");
            }
            assert_eq!(alerts[0].contains(unreachable), !is_here, "{alerts:?}");
        }

        // The alert was sent before, and only the notice to the sender is open.
        fs::remove_dir_all(machine.mailbox(READER))?;
        if is_here {
            fs::remove_dir_all(machine.mailbox(PLANNER))?;
        }
        let mut schedule = stored(&machine, SCHEDULE)?;
        schedule["notices"][0]["state"] = json!({ "alert_sent": [] });
        schedule["deadlines"]["notice"] = json!(PAST);
        store(&machine, SCHEDULE, &schedule)?;
        let output = machine.run(&WAKE, b"")?;
        assert_done(&output);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let lines = stderr.lines().filter(|line| line.contains(unreachable));
        assert_eq!(lines.count(), usize::from(!is_here), "{stderr}");
        let [notices, alerts] = [texts(&machine, PLANNER)?, texts(&machine, READER)?];
        assert_eq!((notices.len(), alerts.len()), (usize::from(is_here), 0));
        assert_eq!(stored(&machine, SCHEDULE)?["notices"][0]["state"], "sent");
        assert_eq!(machine.calls("ssh")?, "");
    }
    Ok(())
}

#[test]
fn a_damaged_receipt_page_gives_one_alert_and_no_failure() -> io::Result<()> {
    // The mailbox also works after the row of builder is gone.
    let changes: [fn(&mut Value); 2] = [
        |_| (),
        |staff| {
            if let Some(rows) = staff["rows"].as_array_mut() {
                rows.retain(|row| row["name"] != "builder");
            }
        },
    ];
    for change in changes {
        let machine = machine()?;
        mail("text").assert_reply(&machine, "kept")?;
        change_staff(&machine, change)?;
        let page = machine.mailbox(BUILDER).join("receipts/routine/000.json");
        fs::write(&page, "{")?;
        let make_due = |deadline: &str| -> io::Result<()> {
            let mut schedule = stored(&machine, SCHEDULE)?;
            schedule["deadlines"][deadline] = json!(PAST);
            store(&machine, SCHEDULE, &schedule)
        };
        let wake = || -> io::Result<String> {
            let output = machine.run(&WAKE, b"")?;
            assert_done(&output);
            assert!(!repair_request(&machine).exists());
            Ok(String::from_utf8_lossy(&output.stderr).into_owned())
        };

        make_due("cleanup")?;
        let stderr = wake()?;
        let error = format!(
            "the receipt page `{}` cannot be read: EOF while parsing an object",
            page.display()
        );
        assert!(stderr.contains(&error), "{stderr}");

        // Nobody has the alert duty, so the notice waits and the command does not fail.
        let stderr = wake()?;
        let error = "the holder of the alert duty is not known";
        assert!(stderr.contains(error), "{stderr}");
        assert_eq!(stored(&machine, SCHEDULE)?["notices"][0]["state"], "open");

        set_duties(&machine, &[("reader", &[OWNER_DUTY])])?;
        make_due("notice")?;
        for _ in 0..3 {
            wake()?;
            let alerts = texts(&machine, READER)?;
            assert_eq!(alerts.len(), 1, "{alerts:?}");
            let text = format!("The receipt page {} of mailbox {BUILDER} ", page.display());
            assert!(alerts[0].starts_with(&text), "{alerts:?}");
        }
        assert_eq!(fs::read_to_string(&page)?, "{");
    }
    Ok(())
}

#[test]
fn a_cleanup_keeps_only_the_failure_marks_of_listed_recipients() -> io::Result<()> {
    let machine = machine()?;
    mail("text").assert_reply(&machine, "kept")?;
    let state = machine.state().join("cargo-courier");
    let [marks, machine_marks] = [DIRECT_FAILURES, MACHINE_FAILURES].map(|name| state.join(name));
    fs::create_dir_all(&marks)?;
    fs::create_dir_all(&machine_marks)?;
    let machine_mark = machine_marks.join(format!("{SESSION_RECORDS}.sent"));
    fs::write(&machine_mark, "")?;
    // Builder and its current conversation are in the staff record.
    let listed = [
        "session-00000000-0000-4000-8000-000000000001.sent".to_owned(),
        format!("{BUILDER}.sent"),
    ];
    let unlisted = [
        "session-00000000-0000-4000-8000-000000000099.sent".to_owned(),
        "staff-s00000000099.sent".to_owned(),
    ];
    for name in listed.iter().chain(&unlisted) {
        fs::write(marks.join(name), "")?;
    }
    let mut schedule = stored(&machine, SCHEDULE)?;
    schedule["deadlines"]["cleanup"] = json!(PAST);
    store(&machine, SCHEDULE, &schedule)?;

    assert_done(&machine.run(&WAKE, b"")?);
    let left: BTreeSet<_> = fs::read_dir(&marks)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<io::Result<_>>()?;
    assert_eq!(left, BTreeSet::from(listed));
    assert!(machine_mark.exists());
    Ok(())
}

#[test]
fn a_failed_wake_without_a_version_leaves_one_timer() -> io::Result<()> {
    // The failure is before the pass, in its recovery, or at the start of its timer.
    let failures: [fn(&Machine) -> io::Result<()>; 3] =
        [damage_staff, damage_index, refuse_next_timer];
    for fail in failures {
        let machine = machine()?;
        mail("text").assert_reply(&machine, "kept")?;
        forget_wake(&machine)?;
        fail(&machine)?;
        assert_eq!(failed_wake(&machine)?["alert"], "none");
        armed_wake(&machine)?;
    }
    Ok(())
}

#[test]
fn a_failed_wake_opens_the_alert_only_when_no_timer_starts() -> io::Result<()> {
    let only_repair_wakes = "case \"$*\" in *-repair-wake-*) exit 0;; esac\nexit 1";
    for (script, alert) in [(only_repair_wakes, "none"), ("exit 1", "open")] {
        let machine = machine()?;
        mail("text").assert_reply(&machine, "kept")?;
        forget_wake(&machine)?;
        machine.add_recorder(SYSTEMD_RUN, script)?;
        assert_eq!(failed_wake(&machine)?["alert"], alert);
        assert_eq!(stored(&machine, SCHEDULE)?["wake"], Value::Null);
        let starts = machine.calls(SYSTEMD_RUN)?;
        let unit = format!(" --unit=cargo-courier-repair-wake-{THERE}-{BUILDER}-");
        assert_eq!(starts.matches(&unit).count(), 1, "{starts}");
    }
    Ok(())
}

#[test]
fn a_lost_schedule_is_an_error_until_it_is_there_again() -> io::Result<()> {
    let machine = machine()?;
    mail("text").assert_reply(&machine, "kept")?;
    let sent = messages(&machine)?;
    let schedule = stored(&machine, SCHEDULE)?;
    fs::remove_file(machine.mailbox(BUILDER).join(SCHEDULE))?;
    let first = failed_wake(&machine)?;
    assert_eq!(
        first["error"],
        "the index holds mail and the schedule does not exist"
    );
    assert_eq!(failed_wake(&machine)?["opened"], first["opened"]);
    let output = machine.run(&["restore"], b"")?;
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert_eq!(messages(&machine)?, sent);

    store(&machine, SCHEDULE, &schedule)?;
    assert_done(&machine.run(&WAKE, b"")?);
    assert!(!repair_request(&machine).exists());
    Ok(())
}

#[test]
fn a_repair_opens_one_request_and_arms_one_wake() -> io::Result<()> {
    let machine = machine()?;
    mail("text").assert_reply(&machine, "kept")?;
    let used = armed_wake(&machine)?;
    let version = unit_version(&used);
    let instance = format!("{THERE}:{BUILDER}:{version}");
    assert_done(&machine.run(&["repair", "--instance", &instance], b"")?);
    let next = armed_wake(&machine)?;
    assert_ne!(next["unit"], used["unit"]);
    let stored = fs::read(repair_request(&machine))?;
    let request: Value = serde_json::from_slice(&stored)?;
    assert_eq!(request["version"].to_string(), version);
    assert_eq!(
        (&request["error"], &request["alert"]),
        (&Value::Null, &json!("open"))
    );

    // The same repair with its other options finds the new wake.
    let words = [
        "repair",
        "--owner",
        THERE,
        "--mailbox",
        BUILDER,
        "--version",
        version,
    ];
    assert_done(&machine.run(&words, b"")?);
    assert_eq!(armed_wake(&machine)?, next);
    assert_eq!(fs::read(repair_request(&machine))?, stored);
    Ok(())
}

#[test]
fn a_repair_stores_its_request_with_a_real_flush() -> io::Result<()> {
    let machine = machine()?;
    mail("text").assert_reply(&machine, "kept")?;
    let used = armed_wake(&machine)?;
    let version = unit_version(&used);
    let instance = format!("{THERE}:{BUILDER}:{version}");
    let repair = ["repair", "--instance", &instance];
    assert_done(&machine.run(&repair, b"")?);

    let path = repair_request(&machine);
    let mut request: Value = serde_json::from_slice(&fs::read(&path)?)?;
    request["alert"] = json!("none");
    fs::write(&path, request.to_string())?;

    let mut command = machine.command(&repair);
    // Keep the clock still while the program flushes the request and its folder.
    #[cfg(debug_assertions)]
    command.env("COURIER_TEST_CLOCK", "still");
    let output = command.stdin(Stdio::null()).output()?;
    assert_done(&output);
    request["alert"] = json!("open");
    let stored: Value = serde_json::from_slice(&fs::read(&path)?)?;
    assert_eq!(stored, request);
    assert_eq!(fs::read_dir(path.with_file_name("tmp"))?.count(), 0);
    Ok(())
}

#[test]
fn a_restore_of_one_mailbox_prints_its_result() -> io::Result<()> {
    let machine = machine()?;
    mail("text").assert_reply(&machine, "kept")?;
    let restore = |result: &str| -> io::Result<()> {
        let output = machine.run(&["restore", "--mailbox", BUILDER], b"")?;
        assert_done(&output);
        assert_eq!(String::from_utf8_lossy(&output.stdout), result);
        Ok(())
    };
    restore("verified\n")?;
    forget_wake(&machine)?;
    restore("armed\n")?;
    let wake = armed_wake(&machine)?;
    restore("verified\n")?;

    let output = machine.run(&["restore"], b"")?;
    assert_done(&output);
    assert_eq!(output.stdout, b"");
    assert_eq!(armed_wake(&machine)?, wake);
    Ok(())
}

#[test]
fn the_second_failed_restore_in_sequence_opens_one_alert() -> io::Result<()> {
    let machine = machine()?;
    mail("text").assert_reply(&machine, "kept")?;
    let failure = failure_file(&machine);
    let read_failure =
        || -> io::Result<Value> { Ok(serde_json::from_slice(&fs::read(&failure)?)?) };
    let unit = format!("cargo-courier-restore-again-{THERE}");
    let schedule = stored(&machine, SCHEDULE)?;
    for alerts in [&["none", "open", "open"][..], &["none", "open"]] {
        store(&machine, SCHEDULE, &json!({}))?;
        for alert in alerts {
            assert_restore_fails(&machine, &[], &unit)?;
            assert_eq!(read_failure()?["alert"], *alert, "{alerts:?}");
        }
        // The program that tells the user about the alert stores this.
        let mut sent = read_failure()?;
        sent["alert"] = json!("sent");
        fs::write(&failure, sent.to_string())?;
        assert_restore_fails(&machine, &[], &unit)?;
        assert_eq!(read_failure()?, sent);
        // A call for one mailbox is not in the sequence.
        let options = ["--mailbox", BUILDER];
        assert_restore_fails(&machine, &options, &format!("{unit}-{BUILDER}"))?;
        assert_eq!(read_failure()?, sent);
        assert!(!repair_request(&machine).exists());

        store(&machine, SCHEDULE, &schedule)?;
        assert_done(&machine.run(&["restore"], b"")?);
        assert!(!failure.exists());
    }
    Ok(())
}

#[test]
fn an_open_alert_with_no_timer_program_stays_open_and_gives_one_line() -> io::Result<()> {
    let machine = machine()?;
    mail("text").assert_reply(&machine, "kept")?;
    let version = unit_version(&armed_wake(&machine)?).to_owned();
    fs::remove_file(machine.root().join("bin").join(SYSTEMCTL))?;
    let assert_lines = |words: &[&str], count: usize| -> io::Result<()> {
        let output = machine.run(words, b"")?;
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        let line = "no timer program is available, so the alert stays open";
        let lines = stderr.lines().filter(|found| found.contains(line));
        assert_eq!(lines.count(), count, "{words:?}: {stderr}");
        Ok(())
    };
    let read = |file: &Path| -> io::Result<Value> { Ok(serde_json::from_slice(&fs::read(file)?)?) };
    let mark_sent = |file: &Path| -> io::Result<()> {
        let mut sent = read(file)?;
        sent["alert"] = json!("sent");
        fs::write(file, sent.to_string())
    };

    let request = repair_request(&machine);
    let instance = format!("{THERE}:{BUILDER}:{version}");
    let repair = ["repair", "--instance", &instance];
    assert_lines(&repair, 1)?;
    assert_eq!(read(&request)?["alert"], "open");
    mark_sent(&request)?;
    assert_lines(&repair, 0)?;

    // The second failure opens the alert. A call for one mailbox sends no alert.
    let failure = failure_file(&machine);
    for (alert, count) in [("none", 0), ("open", 1)] {
        assert_lines(&["restore"], count)?;
        assert_eq!(read(&failure)?["alert"], alert);
    }
    assert_lines(&["restore", "--mailbox", BUILDER], 0)?;
    assert_eq!(read(&failure)?["alert"], "open");
    mark_sent(&failure)?;
    assert_lines(&["restore"], 0)?;
    Ok(())
}

#[test]
fn a_good_restore_removes_a_link_in_the_place_of_its_failure_file() -> io::Result<()> {
    let machine = machine()?;
    mail("text").assert_reply(&machine, "kept")?;
    let failure = failure_file(&machine);
    let target = machine.root().join("target.json");
    let content = json!({
        "opened": "2026-02-28T10:00:00Z",
        "error": "error",
        "alert": "open",
    })
    .to_string();
    fs::write(&target, &content)?;
    symlink(&target, &failure)?;
    assert_done(&machine.run(&["restore"], b"")?);
    assert!(!failure.is_symlink());
    assert_eq!(fs::read_to_string(&target)?, content);

    // The target of this link does not exist.
    fs::remove_file(&target)?;
    symlink(&target, &failure)?;
    assert_done(&machine.run(&["restore"], b"")?);
    assert!(!failure.is_symlink());
    Ok(())
}

#[test]
fn an_error_line_has_the_program_the_command_and_each_cause() -> io::Result<()> {
    let machine = machine()?;
    mail("text").assert_reply(&machine, "kept")?;
    forget_wake(&machine)?;
    // No process can lock a folder.
    let lock = machine.mailbox(BUILDER).join(LOCK);
    fs::remove_file(&lock)?;
    fs::create_dir(&lock)?;
    let cause = fs::read(&lock)
        .err()
        .map_or_default(|error| error.to_string());

    let output = machine.run(&["restore"], b"")?;
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let line = format!("cargo-courier restore: {BUILDER}: the lock cannot be used: {cause}");
    assert_eq!(
        stderr.lines().filter(|found| *found == line).count(),
        1,
        "{stderr}"
    );
    Ok(())
}

#[test]
fn options_that_name_no_repair_and_no_restore_are_refused() -> io::Result<()> {
    let instance = format!("{THERE}:{BUILDER}:1");
    let cases = [
        &["repair"][..],
        &["repair", "--mailbox", BUILDER],
        &["repair", "--instance", THERE],
        &["repair", "--instance", &instance, "--mailbox", BUILDER],
        &["restore", BUILDER],
        &["restore", "--mailbox", "builder"],
    ];
    for words in cases {
        let output = courier(words, b"")?;
        assert_eq!(output.status.code(), Some(2), "{words:?}: {output:?}");
    }
    Ok(())
}
