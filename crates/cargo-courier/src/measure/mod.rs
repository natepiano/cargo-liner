//! The `measure` command, which runs the other commands on private machines and reports what they
//! use.

mod attempt;
mod child;
mod claim;
mod claude_scenarios;
mod codex_scenarios;
mod constants;
mod disk_use;
mod limits;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
mod microseconds;
mod peers;
mod report;
mod request;
mod scenarios;
mod step;
mod storage_scenarios;
mod timer_calls;
mod usage;
mod workspace;

#[cfg(all(debug_assertions, not(test)))]
use std::process::ExitCode;

#[cfg(any(test, not(debug_assertions)))]
pub(crate) use request::run;
pub(crate) use usage::write_count;

#[cfg(target_os = "linux")]
use self::linux as platform;
#[cfg(target_os = "macos")]
use self::macos as platform;
#[cfg(all(debug_assertions, not(test)))]
use crate::budget::TestClock;
#[cfg(all(debug_assertions, not(test)))]
use crate::cli::arguments::Arguments;

/// Refuse a still clock before a scenario creates its workspace.
#[cfg(all(debug_assertions, not(test)))]
pub(crate) fn run(arguments: Arguments) -> ExitCode {
    if matches!(
        TestClock::selected(),
        TestClock::Still | TestClock::StillWithoutFlush
    ) {
        return arguments
            .usage_error("remove COURIER_TEST_CLOCK before you measure with the machine clock");
    }
    request::run(arguments)
}

// Slow file calls must not make more work due in tests.
#[cfg(all(debug_assertions, not(test)))]
fn test_settings(text: &str) -> &str { if peers::testing() { text } else { "" } }

#[cfg(any(test, not(debug_assertions)))]
const fn test_settings(_: &str) -> &'static str { "" }
