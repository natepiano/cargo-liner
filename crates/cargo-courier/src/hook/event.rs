//! Route the hook event to the conversation owner.

use std::env;
use std::io;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::process::ExitCode;
use std::process::Stdio;

use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::Value;

use super::agent;
use super::constants::GENERATED_PREFIXES;
use super::prompt;
use super::prompt::QuietTime;
use super::worker;
use super::worker::ContextEvent;
use crate::cli::arguments::Arguments;
use crate::cli::output;
use crate::config::SettingFault;
use crate::config::Settings;
use crate::constants::FAILURE_STATUS;
use crate::constants::NATIVE_ID_LABEL;
use crate::constants::PROGRAM;
use crate::constants::WAIT;
use crate::identity::Family;
use crate::identity::NativeId;
use crate::mailbox::Mailbox;
use crate::notice;
use crate::outcome;
use crate::outcome::Problem;
use crate::routing::Staff;
use crate::routing::StaffMatch;
use crate::routing::StaffRow;
use crate::wait::constants::SIGNAL_END;

pub(super) type LoadSettings = fn() -> Result<Settings, SettingFault>;

#[derive(Deserialize)]
struct HookInput {
    session_id:      String,
    hook_event_name: EventName,
    #[serde(default)]
    source:          StartSource,
    prompt:          Option<String>,
    agent_id:        Option<IgnoredAny>,
}

#[derive(Deserialize)]
enum EventName {
    SessionStart,
    UserPromptSubmit,
    PostToolUse,
    PostToolUseFailure,
    Stop,
    Interrupt,
    StopFailure,
}

#[derive(Deserialize)]
#[serde(try_from = "HookInput")]
enum HookEvent {
    Helper,
    Main {
        session_id: String,
        event:      Event,
    },
}

enum Event {
    SessionStart(StartSource),
    UserPromptSubmit(String),
    PostToolUse,
    PostToolUseFailure,
    Stop,
    Aborted,
}

impl TryFrom<HookInput> for HookEvent {
    type Error = &'static str;

    fn try_from(input: HookInput) -> Result<Self, Self::Error> {
        if input.agent_id.is_some() {
            return Ok(Self::Helper);
        }
        let event = match input.hook_event_name {
            EventName::SessionStart => Event::SessionStart(input.source),
            EventName::UserPromptSubmit => {
                Event::UserPromptSubmit(input.prompt.ok_or("missing prompt")?)
            },
            EventName::PostToolUse => Event::PostToolUse,
            EventName::PostToolUseFailure => Event::PostToolUseFailure,
            EventName::Stop => Event::Stop,
            EventName::Interrupt | EventName::StopFailure => Event::Aborted,
        };
        Ok(Self::Main {
            session_id: input.session_id,
            event,
        })
    }
}

#[derive(Default, Deserialize)]
#[serde(from = "Value")]
enum StartSource {
    Startup,
    Resume,
    Clear,
    #[default]
    Other,
}

impl From<Value> for StartSource {
    fn from(value: Value) -> Self {
        match value {
            Value::String(source) if source == "startup" => Self::Startup,
            Value::String(source) if source == "resume" => Self::Resume,
            Value::String(source) if source == "clear" => Self::Clear,
            _ => Self::Other,
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
enum PromptOrigin {
    Waiter,
    Program,
    User,
}

impl From<&str> for PromptOrigin {
    fn from(prompt: &str) -> Self {
        let prompt = prompt.trim_start();
        if prompt.contains(SIGNAL_END) {
            Self::Waiter
        } else if GENERATED_PREFIXES
            .iter()
            .any(|prefix| prompt.starts_with(prefix))
            || prompt.lines().any(|line| line.starts_with(NATIVE_ID_LABEL))
        {
            Self::Program
        } else {
            Self::User
        }
    }
}

pub(super) fn report(error: &Problem) {
    output::error(outcome::one_line(&format!("{PROGRAM} hook: {error}")));
}

pub(crate) fn run(args: &Arguments, load: LoadSettings) -> ExitCode {
    match start(args, load) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            report(&error);
            ExitCode::from(FAILURE_STATUS)
        },
    }
}

pub(super) fn load_settings(
    load: LoadSettings,
    conversation: &NativeId,
) -> Result<Settings, Problem> {
    load().map_err(|fault| {
        notice::settings(&fault, Ok(conversation.clone()));
        Problem::refuse(fault)
    })
}

fn start(args: &Arguments, load: LoadSettings) -> Result<(), Problem> {
    args.read(&[])?.no_words()?;
    let mut input = Vec::new();
    io::stdin()
        .lock()
        .read_to_end(&mut input)
        .map_err(|error| outcome::failed("read hook event from stdin", error))?;
    let input: HookEvent = serde_json::from_slice(&input)
        .map_err(|error| Problem::Refused(format!("invalid hook JSON: {error}")))?;
    let HookEvent::Main { session_id, event } = input else {
        return Ok(());
    };
    let parent =
        rustix::process::getppid().ok_or_else(|| Problem::refuse("missing parent process"))?;
    let (family, pid) = agent::caller(parent.as_raw_nonzero().get())?;
    let conversation = NativeId::new(family, &session_id).map_err(Problem::refuse)?;
    match event {
        Event::PostToolUse => return worker::tool(&conversation, ContextEvent::PostToolUse, load),
        Event::PostToolUseFailure => {
            return worker::tool(&conversation, ContextEvent::PostToolUseFailure, load);
        },
        Event::Aborted | Event::Stop => {
            let normal = matches!(event, Event::Stop);
            let staff = Staff::load()?;
            let StaffMatch::Unique(row) = staff.conversation(&conversation)? else {
                if normal {
                    let _ = load_settings(load, &conversation);
                }
                return Ok(());
            };
            if normal && row.is_worker() {
                let settings = load_settings(load, &conversation);
                return worker::stop(&staff, row, conversation, settings);
            }
            let update = end_turn(row, normal && family == Family::Claude);
            if !normal {
                return update;
            }
            if let Err(error) = update {
                report(&error);
            }
            let settings = load_settings(load, &conversation);
            return start_waiter(row, family, pid, &event, settings);
        },
        _ => {},
    }
    let settings = load_settings(load, &conversation);
    // Codex submits the first prompt immediately. Two resets can signal the same mail twice.
    if family == Family::Codex
        && matches!(
            event,
            Event::SessionStart(StartSource::Startup | StartSource::Resume | StartSource::Clear)
        )
    {
        return Ok(());
    }
    let staff = Staff::load()?;
    let StaffMatch::Unique(row) = staff.conversation(&conversation)? else {
        return Ok(());
    };
    if row.is_worker() {
        return match event {
            Event::UserPromptSubmit(_) => worker::prompt(row, pid, settings),
            _ => Ok(()),
        };
    }
    start_waiter(row, family, pid, &event, settings)
}

fn end_turn(row: &StaffRow, permit_second: bool) -> Result<(), Problem> {
    let _guard = Mailbox::open(&row.id)?.end_turn()?;
    if row.is_worker() {
        return Ok(());
    }
    prompt::stop(&row.id.to_string(), permit_second)
}

fn start_waiter(
    row: &StaffRow,
    family: Family,
    pid: i32,
    event: &Event,
    settings: Result<Settings, Problem>,
) -> Result<(), Problem> {
    let id = row.id.to_string();
    if matches!(event, Event::UserPromptSubmit(_))
        && let Err(error) = Mailbox::open(&row.id)
            .and_then(|mailbox| mailbox.begin_turn(pid).map_err(Problem::from))
    {
        report(&error);
    }
    let program =
        env::current_exe().map_err(|error| outcome::failed("find the program path", error))?;
    let mut waiter = Command::new(&program);
    waiter.args([WAIT, &family.to_string(), &id]);
    let update = match event {
        Event::SessionStart(_) => prompt::reset(&id, QuietTime::Keep),
        Event::PostToolUse | Event::PostToolUseFailure | Event::Aborted => return Ok(()),
        Event::UserPromptSubmit(text) => match PromptOrigin::from(text.as_str()) {
            PromptOrigin::Waiter => Ok(()),
            PromptOrigin::Program => prompt::reset(&id, QuietTime::Keep),
            PromptOrigin::User => {
                let quiet = settings.as_ref().map_or(QuietTime::Keep, |settings| {
                    QuietTime::Start(row.delay_ms(settings))
                });
                prompt::reset(&id, quiet)
            },
        },
        Event::Stop => Ok(()),
    };
    if let Err(error) = update {
        report(&error);
    }
    if family == Family::Claude {
        if let Err(error) = settings {
            report(&error);
        }
        let error = waiter.arg(pid.to_string()).exec();
        return outcome::at("start Claude waiter", &program, Err(error)).map_err(Into::into);
    }
    let limit = settings?.signal_seconds.saturating_mul(1_000);
    let retry_delay = limit.saturating_mul(2);
    waiter.args([pid.to_string(), limit.to_string(), retry_delay.to_string()]);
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

#[cfg(test)]
mod tests {
    use super::PromptOrigin;
    use crate::constants::NATIVE_ID_LABEL;
    use crate::wait::constants::SIGNAL_END;

    #[test]
    fn prompt_origin_distinguishes_waiter_signals_programs_and_users() {
        let codex = format!("Test\n{NATIVE_ID_LABEL} session:5798\nShown sender: relay\nSent: now");
        let claude = format!(
            "<cross-session-message from=\"uds:/run/relay\" from-name=\"relay/mercury\" \
             from-mode=\"prompting\">\nURGENT: {codex}\n</cross-session-message>"
        );
        let reminder = format!("<system-reminder>1 message waits {SIGNAL_END}</system-reminder>");
        let question = format!("Explain {NATIVE_ID_LABEL} please");
        for (text, expected) in [
            (claude.as_str(), PromptOrigin::Program),
            (codex.as_str(), PromptOrigin::Program),
            ("  \n\t<cross-session-message>", PromptOrigin::Program),
            ("<task-notification>", PromptOrigin::Program),
            ("<system-reminder>", PromptOrigin::Program),
            ("<agent-message>", PromptOrigin::Program),
            ("<teammate-message>", PromptOrigin::Program),
            (
                "Another Claude session sent a message",
                PromptOrigin::Program,
            ),
            ("[Cross-session delivery notice]", PromptOrigin::Program),
            ("[SYSTEM NOTIFICATION]", PromptOrigin::Program),
            (question.as_str(), PromptOrigin::User),
            (reminder.as_str(), PromptOrigin::Waiter),
        ] {
            assert_eq!(PromptOrigin::from(text), expected, "{text}");
        }
    }
}
