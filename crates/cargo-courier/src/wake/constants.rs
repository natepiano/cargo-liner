//! The programs, the names and the limits of the timers.

use std::time::Duration;

// child process
/// The part of an error text that a `TimerError` keeps.
pub(super) const ERROR_TEXT_BYTES: u64 = 1_024;
/// The wait between two looks at a child process.
pub(super) const EXIT_RETRY: Duration = Duration::from_millis(1);

// command line
/// The option of `cargo-courier wake` that names the mailbox.
pub(super) const MAILBOX_OPTION: &str = "--mailbox";
/// The option of `cargo-courier wake` that gives the version of the schedule.
pub(super) const SCHEDULE_VERSION_OPTION: &str = "--version";
pub(super) const WAKE_COMMAND: &str = "wake";

// service manager
/// A pass that is due sooner has a delay in place of a calendar time.
pub(super) const CALENDAR_MARGIN: Duration = Duration::from_secs(10);
pub(super) const PATH_VARIABLE: &str = "PATH";
/// The delay of a pass that is due.
pub(super) const SHORTEST_DELAY: Duration = Duration::from_millis(1);
pub(super) const STOP_COMMAND: &str = "stop";
pub(super) const SYSTEMCTL: &str = "systemctl";
pub(super) const SYSTEMD_RUN: &str = "systemd-run";
/// A timer can start one minute late without this property.
pub(super) const TIMER_ACCURACY: &str = "--timer-property=AccuracySec=1ms";
pub(super) const TIMER_SUFFIX: &str = ".timer";
/// The exit status of `systemctl stop` for a unit that does not exist.
pub(super) const UNIT_ABSENT_STATUS: i32 = 5;
/// The service manager forgets a unit that failed.
pub(super) const UNIT_COLLECTION: &str = "--collect";
/// The service manager of the user, not of the system.
pub(super) const USER_MANAGER: &str = "--user";
pub(super) const WAKE_UNIT_PREFIX: &str = "cargo-courier-wake-";
