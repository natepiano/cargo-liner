//! The calls of the timer programs of a machine, and the passes that they must start.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::Output;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use super::attempt;
use super::attempt::Attempt;
use super::constants::TIMER_CALLS;
use super::constants::TIMER_INTERVAL;
use super::constants::WAKE;
use super::peers;
use super::peers::Machine;
use super::step::StepError;

/// The calls of the timer programs of a machine.
pub(super) struct TimerCalls {
    path: PathBuf,
    /// The bytes of the calls that `next` gave.
    read: usize,
}

impl TimerCalls {
    /// The words of each call after the last `next`.
    pub(super) fn next(&mut self) -> io::Result<Vec<Vec<String>>> {
        let text = fs::read_to_string(&self.path)?;
        // The last line can be incomplete.
        let end = text.rfind('\n').map_or(self.read, |end| end + 1);
        let new = text.get(self.read..end).unwrap_or_default();
        self.read = end;
        Ok(new
            .lines()
            .map(|line| line.split(' ').map(str::to_owned).collect())
            .collect())
    }
}

/// A pass that a timer program must start.
struct TimedWake {
    at:    Instant,
    words: Vec<String>,
}

impl TimedWake {
    /// The pass of a call with these `words`. A call for a later day or for another command gives
    /// none.
    fn of_call(words: &[String]) -> Option<Self> {
        let delay = words
            .iter()
            .find_map(|word| word.strip_prefix("--on-active=")?.strip_suffix('s'))?;
        let delay = Duration::try_from_secs_f64(delay.parse().ok()?).ok()?;
        let command = words.iter().position(|word| word == WAKE[0])?;
        Some(Self {
            at:    Instant::now() + delay,
            words: words[command..].to_vec(),
        })
    }

    fn run(&self, attempt: &Attempt) -> io::Result<Output> {
        let words: Vec<_> = self.words.iter().map(String::as_str).collect();
        attempt.command(WAKE[0], &words).output()
    }
}

/// Makes the timer programs of `machine` record their words from now on.
pub(super) fn record_calls(machine: &Machine) -> io::Result<TimerCalls> {
    let path = machine.root().join(TIMER_CALLS);
    fs::write(&path, "")?;
    // The fixture sets HOME to the root of this machine.
    peers::add_timer_programs(
        machine,
        &format!("echo \"$*\" >> \"$HOME/{TIMER_CALLS}\"\n"),
    )?;
    Ok(TimerCalls { path, read: 0 })
}

/// Does the work of the service manager until all mail is `delivered`: it starts each pass of
/// `calls` at its time.
pub(super) fn run_timers(
    attempt: &Attempt,
    mut calls: TimerCalls,
    delivered: &AtomicBool,
) -> Result<(), StepError> {
    thread::scope(|scope| {
        let mut waiting = Vec::new();
        let mut started = Vec::new();
        while !delivered.load(Ordering::Relaxed) {
            waiting.extend(
                calls
                    .next()?
                    .iter()
                    .filter_map(|call| TimedWake::of_call(call)),
            );
            let now = Instant::now();
            let (due, later): (Vec<_>, Vec<_>) =
                waiting.into_iter().partition(|wake| wake.at <= now);
            waiting = later;
            for wake in due {
                started.push(scope.spawn(move || wake.run(attempt)));
            }
            thread::sleep(TIMER_INTERVAL);
        }
        started
            .into_iter()
            .try_for_each(|thread| attempt::joined(WAKE[0], thread))
    })
}
