//! The `measure` command, which runs the other commands on private machines and reports what they
//! use.

mod attempt;
mod child;
mod claim;
mod claude_scenarios;
mod constants;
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
mod usage;
mod workspace;

pub(crate) use request::run;
pub(crate) use usage::write_count;

#[cfg(target_os = "linux")]
use self::linux as platform;
#[cfg(target_os = "macos")]
use self::macos as platform;
