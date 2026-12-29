//! Read the hook event and start the waiter for its conversation.

use std::env;
use std::io;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::process::ExitCode;
use std::process::Stdio;

use serde::Deserialize;

use super::agent;
use super::prompt;
use super::prompt::QuietTime;
use crate::cli::arguments::Arguments;
use crate::cli::output;
use crate::config::Settings;
use crate::constants::FAILURE_STATUS;
use crate::constants::PROGRAM;
use crate::constants::WAIT;
use crate::identity::Family;
use crate::identity::NativeId;
use crate::outcome;
use crate::outcome::Problem;
use crate::routing::Staff;
use crate::routing::StaffMatch;
use crate::wait::constants::SIGNAL_END;

#[derive(Deserialize)]
struct HookEvent {
    session_id: String,
    #[serde(flatten)]
    event:      Event,
}

#[derive(Deserialize)]
#[serde(tag = "hook_event_name")]
enum Event {
    SessionStart,
    UserPromptSubmit { prompt: String },
    Stop,
}

pub(super) fn report(error: &Problem) {
    output::error(outcome::one_line(&format!("{PROGRAM} hook: {error}")));
}

pub(crate) fn run(args: &Arguments, settings: Result<Settings, Problem>) -> ExitCode {
    match start(args, settings) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            report(&error);
            ExitCode::from(FAILURE_STATUS)
        },
    }
}

fn start(args: &Arguments, settings: Result<Settings, Problem>) -> Result<(), Problem> {
    args.read(&[])?.no_words()?;
    let mut input = Vec::new();
    io::stdin()
        .lock()
        .read_to_end(&mut input)
        .map_err(|error| outcome::failed("read hook event from stdin", error))?;
    let input: HookEvent = serde_json::from_slice(&input)
        .map_err(|error| Problem::Refused(format!("invalid hook JSON: {error}")))?;
    let parent =
        rustix::process::getppid().ok_or_else(|| Problem::refuse("missing parent process"))?;
    let (family, pid) = agent::caller(parent.as_raw_nonzero().get())?;
    let conversation = NativeId::new(family, &input.session_id).map_err(Problem::refuse)?;
    let staff = Staff::load()?;
    let StaffMatch::Unique(row) = staff.member(&conversation)? else {
        return Ok(());
    };
    let id = row.id.to_string();
    let program =
        env::current_exe().map_err(|error| outcome::failed("find the program path", error))?;
    let mut waiter = Command::new(&program);
    waiter.args([WAIT, &family.to_string(), &id]);
    let reset = match input.event {
        Event::SessionStart => prompt::reset(&id, QuietTime::Keep),
        Event::UserPromptSubmit { prompt } if !prompt.contains(SIGNAL_END) => {
            // A settings fault still permits the reset. Each agent reports the fault below.
            let quiet = settings.as_ref().map_or(QuietTime::Keep, |settings| {
                QuietTime::Start(row.delay_ms(settings))
            });
            prompt::reset(&id, quiet)
        },
        Event::Stop | Event::UserPromptSubmit { .. } => Ok(()),
    };
    if let Err(error) = reset {
        report(&error);
    }
    if family == Family::Claude {
        if let Err(error) = settings {
            report(&error);
        }
        let error = waiter.arg(pid.to_string()).exec();
        return outcome::at("start Claude waiter", &program, Err(error)).map_err(Into::into);
    }
    let seconds = settings?.signal_seconds;
    waiter.args([input.session_id, pid.to_string(), seconds.to_string()]);
    // The hook exits immediately. The waiter follows the agent in its own group.
    let child = waiter
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    drop(outcome::at("start Codex waiter", &program, child)?);
    Ok(())
}
