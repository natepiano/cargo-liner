//! Scenarios of the timers. Two of them use the real service manager of the user.

use std::env;
use std::fmt::Debug;
use std::fs;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::ExitStatus;
use std::thread;
use std::time::Duration;

use rustix::process;
use rustix::process::Signal;

use super::constants::EXIT_RETRY;
use super::constants::INSTANCE_MARK;
use super::constants::LOAD_STATE_PREFIX;
use super::constants::QUESTION_UNITS;
use super::constants::SERVICE_SUFFIX;
use super::constants::SHOW_COMMAND;
use super::constants::STOP_COMMAND;
use super::constants::SYSTEMCTL;
use super::constants::TIMER_SUFFIX;
use super::constants::UNIT_ABSENT_STATUS;
use super::constants::UNIT_ID_PREFIX;
use super::constants::UNIT_LOADED;
use super::constants::UNIT_NAME_BYTES;
use super::constants::UNIT_NOT_FOUND;
use super::constants::USER_MANAGER;
use super::constants::WAKE_UNIT_PREFIX;
use super::pass_tests;
use super::pass_tests::Machine;
use super::repair_tests;
use super::repair_tests::OTHER_MACHINE;
use super::repair_tests::OWNERS;
use super::timer;
use super::timer::TimerError;
use super::timer::Timers;
use super::timer::UnitState;
use super::timer::WakeRequest;
use crate::budget::Deadline;
use crate::budget::tests;
use crate::config::Settings;
use crate::config::TimerPlace;
use crate::identity::MailboxId;
use crate::identity::MessageId;
use crate::mailbox::delivery_tests;
use crate::mailbox::fixture;
use crate::mailbox::fixture::MAILBOX;
use crate::mailbox::fixture::STARTS;
use crate::message::Timestamp;
use crate::process::Liveness;
use crate::process::Pid;
use crate::process::ProcessStart;
use crate::process::liveness;
use crate::process::process_start;

/// The time of a file can be behind the clock by this.
const CLOCK_STEP: Duration = Duration::from_millis(10);
/// The file in which a script writes the ID of its child.
const CHILD_FILE: &str = "child";
/// The bytes that a pipe holds. A program that writes more waits for a read.
const PIPE_BYTES: usize = 64 * 1_024;
/// A service of the real service manager waits this long before each new start.
const RETRY_DELAY: Duration = Duration::from_secs(1);
/// The time of a program in a script that does not end by itself.
const SHORT_TIME: Duration = Duration::from_secs(1);
const UNIT: &str = "unit";

/// A timer that ends with its test, and its service too.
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

    /// Starts the timer of a service with the options `service`.
    fn start(&self, at: Timestamp, service: &[String], command: &[&str]) {
        self.timers
            .start(&self.unit, at, service, command, &deadline())
            .unwrap();
    }

    fn stop(&self) { self.timers.retire(&self.unit, &deadline()).unwrap(); }

    fn timer(&self) -> String { format!("{}{TIMER_SUFFIX}", self.unit) }

    /// The unit that the timer starts.
    fn service(&self) -> String { format!("{}{SERVICE_SUFFIX}", self.unit) }

    /// The value of a property of the timer in the service manager.
    fn property(&self, name: &str) -> String { show(name, &self.timer()) }

    /// Waits until the service manager knows neither the timer nor its service.
    fn wait_until_absent(&self) {
        for unit in [self.timer(), self.service()] {
            wait_until(|| is_absent(&unit));
        }
    }
}

impl Drop for TestTimer {
    fn drop(&mut self) {
        // The service can wait for its next start when its timer is gone.
        let _ = Command::new(SYSTEMCTL)
            .args([USER_MANAGER, STOP_COMMAND, &self.timer(), &self.service()])
            .output();
    }
}

/// The template unit of one test, which goes away with the test.
struct TestTemplate {
    file:  PathBuf,
    /// The service manager makes this slice for the template and does not remove it.
    slice: String,
}

impl TestTemplate {
    /// A template `<name>@.service` that gives `%i` to `script`.
    fn new(name: &str, script: &Path) -> Self {
        let runtime = env::var_os("XDG_RUNTIME_DIR").unwrap();
        let folder = Path::new(&runtime).join("systemd/user");
        fs::create_dir_all(&folder).unwrap();
        let template = Self {
            file:  folder.join(format!("{name}@{SERVICE_SUFFIX}")),
            slice: format!("app-{}.slice", name.replace('-', r"\x2d")),
        };
        let script = script.display();
        let unit = format!("[Service]\nType=oneshot\nExecStart=/bin/sh {script} %i\n");
        fs::write(&template.file, unit).unwrap();
        assert!(read_units_again().unwrap().success());
        template
    }
}

impl Drop for TestTemplate {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.file);
        let _ = read_units_again();
        let _ = Command::new(SYSTEMCTL)
            .args([USER_MANAGER, STOP_COMMAND, &self.slice])
            .output();
    }
}

/// The service manager reads the files of its units again.
fn read_units_again() -> io::Result<ExitStatus> {
    Command::new(SYSTEMCTL)
        .args([USER_MANAGER, "daemon-reload"])
        .status()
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
    fn in_folder(folder: &Path, started: &impl Debug) -> Self {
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

/// Waits until `is_done` gives true.
fn wait_until(is_done: impl Fn() -> bool) {
    let deadline = deadline();
    while !is_done() {
        deadline.remaining().unwrap();
        thread::sleep(EXIT_RETRY);
    }
}

/// Whether the service manager does not know `unit`.
fn is_absent(unit: &str) -> bool { show("LoadState", unit) == UNIT_NOT_FOUND }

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
    let started = timers.start(UNIT, Timestamp::now(), &[], &["true"], &deadline);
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
        format!("sleep 60 &\necho $! > \"${{0%/*}}/{CHILD_FILE}\"\necho no manager >&2\nexit 1");
    let (timers, programs) = fixture::scripted(&script);
    let started = timers.start(UNIT, Timestamp::now(), &[], &["true"], &deadline());
    let child = ScriptChild::in_folder(programs.path(), &started);
    assert!(
        matches!(&started, Err(TimerError::Refused { text, .. }) if text == "no manager"),
        "{started:?}"
    );
    assert_eq!(child.liveness(), Liveness::Alive);
}

#[test]
fn a_child_that_keeps_the_output_does_not_hide_the_state() {
    let (timers, programs) = fixture::scripted(STARTS);
    // The script ends well, and its child keeps the output.
    let state_with = |text: &str| {
        let script = format!(
            "#!/bin/sh\nsleep 60 &\necho $! > \"${{0%/*}}/{CHILD_FILE}\"\n\
             echo Id={UNIT}\nprintf '{text}'\n"
        );
        fs::write(programs.path().join(SYSTEMCTL), script).unwrap();
        let state = timers.state(UNIT, &mut tests::ample());
        let child = ScriptChild::in_folder(programs.path(), &state);
        assert_eq!(child.liveness(), Liveness::Alive);
        state
    };
    let loaded = state_with("LoadState=loaded");
    assert!(matches!(loaded, Ok(UnitState::Loaded)), "{loaded:?}");
    let absent = state_with("LoadState=not-found");
    assert!(matches!(absent, Ok(UnitState::Absent)), "{absent:?}");
    // No text and a part of the text do not show that the timer is absent.
    for text in ["", "LoadState=not-fo"] {
        let unknown = state_with(text);
        assert!(
            matches!(&unknown, Err(TimerError::UnexpectedState { state, .. }) if state == text),
            "{unknown:?}"
        );
    }
}

#[test]
fn a_question_ends_at_its_deadline() {
    let (timers, programs) = fixture::scripted(STARTS);
    // The answer is complete, but the program does not end.
    let script = format!(
        "#!/bin/sh\nif [ \"$2\" = {SHOW_COMMAND} ]; then\necho {UNIT_ID_PREFIX}{UNIT}\n\
         echo {LOAD_STATE_PREFIX}{UNIT_LOADED}\nexec sleep 60\nfi\n"
    );
    fs::write(programs.path().join(SYSTEMCTL), script).unwrap();
    // The first start of a new script can be slow, so it is not in the short time.
    timers.retire(UNIT, &deadline()).unwrap();
    let mut budget = tests::ample();
    budget.deadline = Deadline::after(SHORT_TIME);
    let state = timers.state(UNIT, &mut budget);
    assert!(matches!(state, Err(TimerError::Deadline(_))), "{state:?}");
}

#[test]
fn an_answer_that_is_larger_than_a_pipe_is_complete() {
    let (timers, programs) = fixture::scripted(STARTS);
    // The first answer has 256 names with their properties, so it is larger than the pipe.
    let width = UNIT_NAME_BYTES - TIMER_SUFFIX.len();
    let units: Vec<_> = (0..PIPE_BYTES.div_ceil(UNIT_NAME_BYTES))
        .map(|number| format!("{number:0width$}{TIMER_SUFFIX}"))
        .collect();
    let units: Vec<_> = units.iter().map(String::as_str).collect();
    let (first, last) = (units[0], units[units.len() - 1]);
    fixture::forget_unit(programs.path(), last);
    let states = timers.states(&units, &mut tests::ample()).unwrap();
    // The last unit is in a second question.
    assert!(units.len() > QUESTION_UNITS);
    assert_eq!(
        fixture::calls(programs.path()).len(),
        units.len().div_ceil(QUESTION_UNITS)
    );
    assert_eq!(states.of(first).unwrap(), UnitState::Loaded);
    assert_eq!(states.of(last).unwrap(), UnitState::Absent);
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
fn a_unit_with_an_unexpected_state_is_an_error() {
    let (timers, programs) = fixture::scripted(STARTS);
    let script = format!("#!/bin/sh\necho Id={UNIT}\necho LoadState=masked\n");
    fs::write(programs.path().join(SYSTEMCTL), script).unwrap();
    let result = timers.state(UNIT, &mut tests::ample());
    assert!(
        matches!(
            &result,
            Err(TimerError::UnexpectedState { unit, state })
                if unit == UNIT && state == "LoadState=masked"
        ),
        "{result:?}"
    );
}

#[test]
fn the_name_in_the_answer_decides_the_state_of_a_unit() {
    let (timers, programs) = fixture::scripted(STARTS);
    let answer = |text: &str| {
        let script = format!("#!/bin/sh\nprintf '{text}'\n");
        fs::write(programs.path().join(SYSTEMCTL), script).unwrap();
        timers
            .states(&["first", "second"], &mut tests::ample())
            .unwrap()
    };
    let states = answer(r"Id=second\nLoadState=not-found\n\nId=first\nLoadState=loaded\n");
    assert_eq!(states.of("first").unwrap(), UnitState::Loaded);
    assert_eq!(states.of("second").unwrap(), UnitState::Absent);

    let states = answer(r"Id=first\nLoadState=loaded\n\nId=first\nLoadState=not-found\n");
    for name in ["first", "second"] {
        let state = states.of(name);
        assert!(
            matches!(&state, Err(TimerError::NoSingleState(unit)) if unit == name),
            "{state:?}"
        );
    }
}

#[test]
fn a_service_with_one_retry_has_no_steps() {
    assert_eq!(
        timer::failure_properties(&[RETRY_DELAY], "unit"),
        [
            "--property=OnFailure=unit",
            "--property=Restart=on-failure",
            "--property=RestartMode=direct",
            "--property=StartLimitIntervalSec=infinity",
            "--property=StartLimitBurst=2",
            "--property=RestartSec=1",
        ]
    );
}

/// A wake of one mailbox and one version on the machine of `settings`.
fn request(settings: &Settings) -> WakeRequest {
    let mailbox = MailboxId::try_from(MAILBOX).unwrap();
    WakeRequest::new(&mailbox, 7, delivery_tests::due(), settings).unwrap()
}

#[test]
fn a_wake_has_the_machine_of_its_mailbox_in_its_name() {
    let machine = Machine::new();
    let mut scene = machine.mailbox();
    for owner in OWNERS {
        let settings = &mut scene.settings;
        repair_tests::set_machine(settings, owner);
        let request = request(settings);
        let armed = machine
            .timers
            .arm(&request, settings, &mut tests::ample())
            .unwrap();
        let unit = format!("{WAKE_UNIT_PREFIX}{owner}-{MAILBOX}-7");
        assert_eq!([request.starting_wake().unit, armed.unit], [&*unit; 2]);
        let calls = machine.calls();
        let start = calls.last().unwrap();
        assert!(start.contains(&format!(" --unit={unit} ")), "{start}");
    }
}

#[test]
fn a_timer_whose_service_has_a_too_long_name_does_not_start() {
    let (timers, programs) = fixture::scripted(STARTS);
    let longest = "a".repeat(UNIT_NAME_BYTES - SERVICE_SUFFIX.len());
    let start = |unit: &str| timers.start(unit, Timestamp::now(), &[], &["true"], &deadline());
    start(&longest).unwrap();
    let refused = start(&format!("{longest}a"));
    assert!(
        matches!(refused, Err(TimerError::NameTooLong(_))),
        "{refused:?}"
    );
    assert_eq!(pass_tests::starts(&fixture::calls(programs.path())), 1);
}

#[test]
fn a_wake_with_no_failure_action_does_not_start() {
    let machine = Machine::new();
    let mut scene = machine.mailbox();
    let absent = timer::failure_unit(&request(&scene.settings)).unwrap();
    fixture::forget_unit(machine.programs.path(), &absent);
    let arm = |settings: &Settings| {
        machine
            .timers
            .arm(&request(settings), settings, &mut tests::ample())
    };
    let result = arm(&scene.settings);
    assert!(
        matches!(&result, Err(TimerError::NoFailureAction(unit)) if *unit == absent),
        "{result:?}"
    );

    repair_tests::set_machine(&mut scene.settings, &"a".repeat(UNIT_NAME_BYTES));
    let result = arm(&scene.settings);
    assert!(
        matches!(result, Err(TimerError::NameTooLong(_))),
        "{result:?}"
    );
    assert_eq!(pass_tests::starts(&machine.calls()), 0);
}

#[test]
#[ignore = "it starts timers of the user on this machine"]
fn real_timer_starts_and_stops() {
    let later = TestTimer::new();
    let at = Timestamp::now().plus(Duration::from_hours(1));
    later.start(at, &[], &["true"]);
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
    soon.start(Timestamp::now(), &[], &["touch", file.to_str().unwrap()]);
    wait_until(|| file.exists());
    soon.wait_until_absent();
}

/// The service of a real timer fails at each start, and the second wait is longer than the first.
/// Then its failure action runs one time.
#[test]
#[ignore = "it starts timers of the user on this machine"]
fn real_timer_failure_reaches_repair() {
    let folder = fixture::folder();
    let file = |name: &str| folder.path().join(name);
    let (service, starts) = (file("service"), file("starts"));
    let (repair, repairs) = (file("repair"), file("repairs"));
    // Each start leaves one file with the name of its process.
    fs::create_dir(&starts).unwrap();
    let fails = format!(": > '{}'/$$\nexit 1\n", starts.display());
    fs::write(&service, fails).unwrap();
    let records = format!("echo \"$1\" >> '{}'\n", repairs.display());
    fs::write(&repair, records).unwrap();

    let test = TestTimer::new();
    let name = format!("{}-repair", test.unit);
    let instance = format!("{OTHER_MACHINE}{INSTANCE_MARK}{MAILBOX}{INSTANCE_MARK}7");
    let failure_unit = format!("{name}@{instance}{SERVICE_SUFFIX}");
    let state = || {
        test.timers
            .state(&failure_unit, &mut tests::ample())
            .unwrap()
    };
    assert_eq!(state(), UnitState::Absent);
    let template = TestTemplate::new(&name, &repair);
    assert_eq!(state(), UnitState::Loaded);

    let delays = [RETRY_DELAY, RETRY_DELAY * 2];
    test.start(
        Timestamp::now(),
        &timer::failure_properties(&delays, &failure_unit),
        &["/bin/sh", service.to_str().unwrap()],
    );
    wait_until(|| repairs.exists());
    test.wait_until_absent();
    let slice = template.slice.clone();
    assert_eq!(show("ActiveState", &slice), "active");
    drop(template);
    wait_until(|| is_absent(&failure_unit));
    assert_eq!(show("ActiveState", &slice), "inactive");

    assert_eq!(
        fs::read_to_string(repairs).unwrap(),
        format!("{instance}\n")
    );
    let mut times: Vec<_> = fs::read_dir(starts)
        .unwrap()
        .map(|start| start.unwrap().metadata().unwrap().modified().unwrap())
        .collect();
    times.sort_unstable();
    assert_eq!(times.len(), delays.len() + 1);
    let waits: Vec<_> = times
        .windows(2)
        .map(|pair| pair[1].duration_since(pair[0]).unwrap())
        .collect();
    for (waited, delay) in waits.iter().zip(delays) {
        assert!(*waited + CLOCK_STEP >= delay, "{waits:?}");
    }
    assert!(waits[1] > waits[0], "{waits:?}");
}
