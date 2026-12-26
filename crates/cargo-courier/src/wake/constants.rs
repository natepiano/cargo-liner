//! The programs, the names and the limits of the timers.

use std::time::Duration;

use crate::bounded::json_shape::ShapeLimits;
use crate::cli::arguments::OptionForm;

// child process
/// The part of an error text that a `TimerError` or a repair request keeps.
pub(super) const ERROR_TEXT_BYTES: usize = 1_024;
/// The wait between two looks at a child process.
pub(super) const EXIT_RETRY: Duration = Duration::from_millis(1);
/// The start of a timer or a question about a unit gets this part of the remaining time, as a
/// divisor. The rest stays for the cleanup after a program that did not end.
pub(super) const START_TIME_DIVISOR: u32 = 2;

// command line
/// The option of `cargo-courier repair` that has the text of `%i` in a template unit.
pub(super) const INSTANCE_OPTION: &str = "--instance";
/// The option that names the mailbox.
pub(crate) const MAILBOX_OPTION: &str = "--mailbox";
/// The option of `cargo-courier repair` that names the machine of the mailbox.
pub(super) const OWNER_OPTION: &str = "--owner";
pub(super) const REPAIR_COMMAND: &str = "repair";
pub(super) const REPAIR_OPTIONS: [(&str, OptionForm); 4] = [
    (INSTANCE_OPTION, OptionForm::Value),
    (MAILBOX_OPTION, OptionForm::Value),
    (OWNER_OPTION, OptionForm::Value),
    (SCHEDULE_VERSION_OPTION, OptionForm::Value),
];
pub(super) const RESTORE_COMMAND: &str = "restore";
pub(super) const RESTORE_OPTIONS: [(&str, OptionForm); 1] = [(MAILBOX_OPTION, OptionForm::Value)];
/// The option that gives the version of the schedule.
pub(crate) const SCHEDULE_VERSION_OPTION: &str = "--version";
pub(super) const WAKE_COMMAND: &str = "wake";
pub(super) const WAKE_OPTIONS: [(&str, OptionForm); 2] = [
    (MAILBOX_OPTION, OptionForm::Value),
    (SCHEDULE_VERSION_OPTION, OptionForm::Value),
];

// notices
/// A notice gives a shorter time in seconds, and a longer one in full minutes.
pub(super) const NOTICE_SECONDS_LIMIT: u64 = 120;

// pass
/// The wait for a writer that has a reservation and no message yet.
pub(super) const RESERVATION_WAIT: Duration = Duration::from_secs(1);

// repair and restore
/// The mark between the parts of an instance of the repair template. No part has it.
pub(super) const INSTANCE_MARK: char = ':';
/// The folder of the repair requests in the state root.
pub(super) const REPAIRS_FOLDER: &str = "repairs";
/// The start of the name of the timer that runs `cargo-courier restore` again after a failure.
pub(super) const RESTORE_AGAIN_PREFIX: &str = "cargo-courier-restore-again-";
/// The file in the state root with the last failure of a `cargo-courier restore` for all mailboxes.
pub(super) const RESTORE_FAILURE_FILE: &str = "restore-failure.json";
/// The file in the state root with the position of `cargo-courier restore`.
pub(super) const RESTORE_FILE: &str = "restore.json";
/// The time for the checks of one `cargo-courier restore`. The service manager stops the command
/// after 150 seconds. At most two steps come after the checks: the store of the position or the
/// removal of an old failure, and the store of the failure. Each has at most the time of one
/// attempt, 40 seconds by default. With 45 seconds or more they can end too late.
pub(super) const RESTORE_TIME: Duration = Duration::from_mins(1);
pub(super) const STATE_FILE_SUFFIX: &str = ".json";
/// The limits of a repair request, of the last failure of `restore` and of its position. JSON can
/// write one byte of the error text as six.
pub(super) const STATE_LIMITS: ShapeLimits = ShapeLimits {
    bytes:  16_384,
    depth:  2,
    values: 16,
};

// service manager
/// A pass that is due sooner has a delay in place of a calendar time, and a new repair wake is
/// never due sooner.
pub(super) const CALENDAR_MARGIN: Duration = Duration::from_secs(10);
/// The question for the property `LoadState` of a unit, and the start of its line in the answer.
pub(super) const LOAD_STATE_OPTION: &str = "--property=LoadState";
pub(super) const LOAD_STATE_PREFIX: &str = "LoadState=";
/// The service manager starts a service with this property again after each failure.
pub(super) const NO_START_LIMIT: &str = "--property=StartLimitIntervalSec=0";
/// The property with the unit that starts when the service fails for the last time.
pub(super) const ON_FAILURE: &str = "--property=OnFailure=";
pub(super) const PATH_VARIABLE: &str = "PATH";
/// The largest number of units in one question. `courier.wake.cleanup_entries` has no limit, but
/// the arguments of a process have one.
pub(super) const QUESTION_UNITS: usize = 256;
/// The start of the name of an instance of the template that starts `cargo-courier repair`.
pub(super) const REPAIR_UNIT_PREFIX: &str = "cargo-courier-repair@";
/// The start of the name of a timer that starts `cargo-courier repair` again.
pub(super) const REPAIR_WAKE_PREFIX: &str = "cargo-courier-repair-wake-";
/// The properties that start a failed service again.
pub(super) const RESTART: &str = "--property=Restart=on-failure";
/// The first wait before a restart.
pub(super) const RESTART_FIRST: &str = "--property=RestartSec=";
/// The wait before each restart after the steps.
pub(super) const RESTART_LAST: &str = "--property=RestartMaxDelaySec=";
/// A restart in this mode does not start the unit of `OnFailure`.
pub(super) const RESTART_MODE: &str = "--property=RestartMode=direct";
/// The number of steps from the first wait to the last one.
pub(super) const RESTART_STEPS: &str = "--property=RestartSteps=";
pub(super) const SERVICE_SUFFIX: &str = ".service";
/// The delay of a pass that is due.
pub(super) const SHORTEST_DELAY: Duration = Duration::from_millis(1);
pub(super) const SHOW_COMMAND: &str = "show";
/// The number of starts of the service, with the first one.
pub(super) const START_LIMIT: &str = "--property=StartLimitBurst=";
/// The limit counts each start of the service.
pub(super) const START_LIMIT_INTERVAL: &str = "--property=StartLimitIntervalSec=infinity";
pub(super) const STOP_COMMAND: &str = "stop";
pub(crate) const SYSTEMCTL: &str = "systemctl";
pub(crate) const SYSTEMD_RUN: &str = "systemd-run";
/// A timer can start one minute late without this property.
pub(super) const TIMER_ACCURACY: &str = "--timer-property=AccuracySec=1ms";
pub(super) const TIMER_SUFFIX: &str = ".timer";
/// The exit status of `systemctl stop` for a unit that does not exist.
pub(super) const UNIT_ABSENT_STATUS: i32 = 5;
/// The mark between the answers for two units.
pub(super) const UNIT_ANSWER_MARK: &str = "\n\n";
/// The service manager forgets a unit that failed.
pub(super) const UNIT_COLLECTION: &str = "--collect";
/// The question for the name of a unit, and the start of its line in the answer.
pub(super) const UNIT_ID_OPTION: &str = "--property=Id";
pub(super) const UNIT_ID_PREFIX: &str = "Id=";
/// The answer for a unit that the service manager knows.
pub(super) const UNIT_LOADED: &str = "loaded";
/// The longest name of a unit with its suffix.
pub(crate) const UNIT_NAME_BYTES: usize = 255;
/// The answer for a unit that the service manager does not know.
pub(super) const UNIT_NOT_FOUND: &str = "not-found";
/// The largest answer for one unit: its longest name, its state and the names of the two
/// properties.
pub(super) const UNIT_STATE_BYTES: usize = 512;
/// The service manager of the user, not of the system.
pub(super) const USER_MANAGER: &str = "--user";
pub(super) const WAKE_UNIT_PREFIX: &str = "cargo-courier-wake-";

// slots
pub(super) const ROUTINE_SLOT: &str = "routine";
pub(super) const SLOT_SUFFIX: &str = ".lock";
/// The folder of the slots in the state root.
pub(super) const SLOTS_FOLDER: &str = "slots";
pub(super) const URGENT_SLOT: &str = "urgent";
/// The largest number of mailboxes that wait for a slot.
pub(super) const WAITING_ENTRIES: usize = 64;
/// The largest share of one mailbox in the waiting list.
pub(super) const WAITING_ENTRY_BYTES: usize = 128;
pub(super) const WAITING_ENTRY_VALUES: usize = 3;
pub(super) const WAITING_FILE: &str = "waiting.json";
