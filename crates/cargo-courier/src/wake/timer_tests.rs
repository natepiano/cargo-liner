//! Scenarios of the timers. One of them uses the real service manager of the user.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::Duration;

use rustix::process;
use rustix::process::Signal;

use super::constants::EXIT_RETRY;
use super::constants::STOP_COMMAND;
use super::constants::SYSTEMCTL;
use super::constants::TIMER_SUFFIX;
use super::constants::UNIT_ABSENT_STATUS;
use super::constants::USER_MANAGER;
use super::timer;
use super::timer::TimerError;
use super::timer::Timers;
use crate::budget::Deadline;
use crate::budget::tests;
use crate::config::TimerPlace;
use crate::identity::MessageId;
use crate::mailbox::fixture;
use crate::mailbox::fixture::STARTS;
use crate::message::Timestamp;
use crate::process::Liveness;
use crate::process::Pid;
use crate::process::ProcessStart;
use crate::process::liveness;
use crate::process::process_start;

/// The file in which a script writes the ID of its child.
const CHILD_FILE: &str = "child";
/// The unit that a timer starts.
const SERVICE_SUFFIX: &str = ".service";

/// The time of a program in a script that does not end by itself.
const SHORT_TIME: Duration = Duration::from_secs(1);
const UNIT: &str = "unit";

/// A timer that ends with its test.
struct TestTimer {
    timers: Timers,
    unit:   String,
}

impl TestTimer {
    fn new() -> Self {
        Self {
            timers: Timers::from_path(TimerPlace::ThisMachine).unwrap(),
            unit:   format!("cargo-courier-test-{}", MessageId::new()),
        }
    }

    fn start(&self, at: Timestamp, command: &[&str]) {
        self.timers
            .start(&self.unit, at, command, &deadline())
            .unwrap();
    }

    fn stop(&self) { self.timers.retire(&self.unit, &deadline()).unwrap(); }

    fn timer(&self) -> String { format!("{}{TIMER_SUFFIX}", self.unit) }

    /// The value of a property of the timer in the service manager.
    fn property(&self, name: &str) -> String { show(name, &self.timer()) }

    /// Waits until the service manager knows neither the timer nor its service.
    fn wait_until_absent(&self) {
        let deadline = deadline();
        for suffix in [TIMER_SUFFIX, SERVICE_SUFFIX] {
            let unit = format!("{}{suffix}", self.unit);
            while show("LoadState", &unit) != "not-found" {
                deadline.remaining().unwrap();
                thread::sleep(EXIT_RETRY);
            }
        }
    }
}

impl Drop for TestTimer {
    fn drop(&mut self) { let _ = self.timers.retire(&self.unit, &deadline()); }
}

/// The child of a script, which ends with its test.
struct ScriptChild {
    pid:   process::Pid,
    /// It makes sure that the fixture stops no other process.
    start: ProcessStart,
}

impl ScriptChild {
    /// The child of the script in `folder`. It must run. A panic shows `started`, the result of
    /// the script.
    fn in_folder(folder: &Path, started: &Result<(), TimerError>) -> Self {
        let child = folder.join(CHILD_FILE);
        assert!(child.exists(), "no child: {started:?}");
        let text = fs::read_to_string(child).unwrap();
        let pid = process::Pid::from_raw(text.trim().parse().unwrap()).unwrap();
        Self {
            start: process_start(courier_pid(pid), &mut tests::ample()).unwrap(),
            pid,
        }
    }

    fn liveness(&self) -> Liveness {
        liveness(courier_pid(self.pid), &self.start, &mut tests::ample()).unwrap()
    }
}

impl Drop for ScriptChild {
    fn drop(&mut self) {
        if self.liveness() == Liveness::Alive {
            let _ = process::kill_process(self.pid, Signal::KILL);
        }
    }
}

/// The form of `pid` that the crate uses.
fn courier_pid(pid: process::Pid) -> Pid { Pid::from(pid.as_raw_pid().unsigned_abs()) }

fn deadline() -> Deadline { Deadline::after(Duration::from_secs(10)) }

/// The value of the property `name` of `unit`.
fn show(name: &str, unit: &str) -> String {
    let output = Command::new(SYSTEMCTL)
        .args([USER_MANAGER, "show", "--value", "--property", name, unit])
        .output()
        .unwrap();
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
fn a_program_that_does_not_end_leaves_time_to_retire_its_timer() {
    let (timers, programs) = fixture::scripted("exec sleep 5");
    // The first start of a new script can be slow, so it is not in the short time.
    timers.retire(UNIT, &deadline()).unwrap();
    let deadline = Deadline::after(SHORT_TIME);
    let started = timers.start(UNIT, Timestamp::now(), &["true"], &deadline);
    assert!(
        matches!(started, Err(TimerError::Deadline(_))),
        "{started:?}"
    );
    timers.retire(UNIT, &deadline).unwrap();
    let calls = fixture::calls(programs.path());
    let stop = format!("{SYSTEMCTL} {USER_MANAGER} {STOP_COMMAND} {UNIT}{TIMER_SUFFIX}");
    assert_eq!(calls.last(), Some(&stop));
}

#[test]
fn a_child_that_keeps_the_error_output_does_not_delay_the_refusal() {
    // The script fails, and its child keeps the error output.
    let script =
        format!("sleep 5 &\necho $! > \"${{0%/*}}/{CHILD_FILE}\"\necho no manager >&2\nexit 1");
    let (timers, programs) = fixture::scripted(&script);
    let started = timers.start(UNIT, Timestamp::now(), &["true"], &deadline());
    let child = ScriptChild::in_folder(programs.path(), &started);
    assert!(
        matches!(&started, Err(TimerError::Refused { text, .. }) if text == "no manager"),
        "{started:?}"
    );
    assert_eq!(child.liveness(), Liveness::Alive);
}

#[test]
fn a_timer_that_does_not_exist_is_stopped() {
    let (timers, programs) = fixture::scripted(STARTS);
    let stop_with = |status: i32| {
        let script = format!("#!/bin/sh\nexit {status}\n");
        fs::write(programs.path().join(SYSTEMCTL), script).unwrap();
        timers.retire(UNIT, &deadline())
    };
    stop_with(UNIT_ABSENT_STATUS).unwrap();
    let refused = stop_with(1);
    assert!(
        matches!(refused, Err(TimerError::Refused { .. })),
        "{refused:?}"
    );
}

#[test]
#[ignore = "it starts timers of the user on this machine"]
fn real_timer_starts_and_stops() {
    let later = TestTimer::new();
    let at = Timestamp::now().plus(Duration::from_hours(1));
    later.start(at, &["true"]);
    assert_eq!(later.property("ActiveState"), "active");
    let calendar = later.property("TimersCalendar");
    assert!(calendar.contains(&timer::calendar(at)), "{calendar}");
    assert_eq!(later.property("AccuracyUSec"), "1ms");
    later.stop();
    later.wait_until_absent();
    // A stop of a timer that does not exist succeeds.
    later.stop();
    let refused = Command::new(SYSTEMCTL)
        .args([USER_MANAGER, STOP_COMMAND, &later.timer()])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(UNIT_ABSENT_STATUS));

    let folder = fixture::folder();
    let file = folder.path().join("started");
    let soon = TestTimer::new();
    soon.start(Timestamp::now(), &["touch", file.to_str().unwrap()]);
    let deadline = deadline();
    while !file.exists() {
        deadline.remaining().unwrap();
        thread::sleep(EXIT_RETRY);
    }
    soon.wait_until_absent();
}
