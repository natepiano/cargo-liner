use super::Refusal;
use crate::call::Attachment;
use crate::call::GpuTests;
use crate::call::SavedResults;
use crate::call::System;

pub(super) fn takes_value(word: &str) -> bool {
    matches!(
        word,
        "--tree"
            | "--test"
            | "--name"
            | "--run-ignored"
            | "--features"
            | "--filter"
            | "--gpu-tests"
            | "--bin"
            | "--example"
            | "--target"
            | "--env"
            | "--fetch"
            | "--mac"
            | "--local"
            | "--box-type"
            | "--region"
            | "--outside-daily-limit"
    )
}

enum Fetch {
    Absent,
    Given,
}

#[derive(Clone, Copy)]
pub(super) enum Operation {
    Run,
    SavedFinalQuery,
}

#[derive(Clone, Copy)]
pub(super) struct StepMode {
    pub(super) gpu:       GpuTests,
    pub(super) operation: Operation,
}

pub(super) struct Routed<'a> {
    pub(super) words:      Vec<&'a str>,
    pub(super) saved:      SavedResults,
    pub(super) attachment: Attachment,
    pub(super) system:     System,
}

#[derive(Clone, Copy)]
enum FlagValue<'a> {
    Absent,
    Given(&'a str),
}

fn validate_route_flag(
    flag: &str,
    value: FlagValue<'_>,
    fetched: &mut Fetch,
) -> Result<(), Refusal> {
    let FlagValue::Given(value) = value else {
        return Err(match flag {
            "--env" => Refusal::Variable(String::new()),
            "--fetch" if matches!(fetched, Fetch::Given) => Refusal::RepeatedFetch,
            "--fetch" => Refusal::Fetch,
            "--outside-daily-limit" => Refusal::DailyLimit,
            _ => Refusal::Machine(flag.into()),
        });
    };
    match flag {
        "--env" => {
            if value.is_empty()
                || value.starts_with(|c: char| c.is_ascii_digit())
                || !value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return Err(Refusal::Variable(value.into()));
            }
        },
        "--fetch" if matches!(fetched, Fetch::Given) => return Err(Refusal::RepeatedFetch),
        "--fetch" if value.is_empty() || value.starts_with("--") => return Err(Refusal::Fetch),
        "--fetch" => *fetched = Fetch::Given,
        "--outside-daily-limit" if value.trim().is_empty() || value.starts_with("--") => {
            return Err(Refusal::DailyLimit);
        },
        "--outside-daily-limit" => {},
        _ => return Err(Refusal::Machine(flag.into())),
    }
    Ok(())
}

fn gpu_mode(
    verb: &str,
    flag: &str,
    value: FlagValue<'_>,
    current: GpuTests,
) -> Result<GpuTests, Refusal> {
    if !matches!(verb, "test" | "final") {
        return Err(Refusal::GpuScope);
    }
    match (current, flag, value) {
        (GpuTests::WithTheOthers, "--gpu-tests", FlagValue::Given("only")) => Ok(GpuTests::Only),
        (GpuTests::WithTheOthers, "--gpu-tests", FlagValue::Given("none")) => Ok(GpuTests::None),
        _ => Err(Refusal::Gpu),
    }
}

pub(super) fn gpu_options(words: &[&str]) -> Result<StepMode, Refusal> {
    let (&verb, args) = words.split_first().ok_or(Refusal::Usage)?;
    let mut mode = GpuTests::WithTheOthers;
    let mut operation = Operation::Run;
    let mut iter = args.iter().copied();
    while let Some(word) = iter.next() {
        let value = if takes_value(word) {
            iter.next().map_or(FlagValue::Absent, FlagValue::Given)
        } else {
            FlagValue::Absent
        };
        if verb == "final" && word == "--saved" {
            operation = Operation::SavedFinalQuery;
        }
        if word == "--gpu-tests" || word.starts_with("--gpu-tests=") {
            mode = gpu_mode(verb, word, value, mode)?;
        }
    }
    Ok(StepMode {
        gpu: mode,
        operation,
    })
}

pub(super) fn route<'a>(
    verb: &str,
    args: &[&'a str],
    operation: Operation,
) -> Result<Routed<'a>, Refusal> {
    let mut command = Routed {
        words:      Vec::with_capacity(args.len()),
        saved:      SavedResults::ByRule,
        attachment: Attachment::ByRule,
        system:     System::Any,
    };
    if matches!(operation, Operation::SavedFinalQuery) {
        command.words.extend_from_slice(args);
        return Ok(command);
    }
    let mut fetched = Fetch::Absent;
    let mut iter = args.iter().copied();
    // A routing flag can occupy the value position of a command flag.
    while let Some(word) = iter.next() {
        match word {
            "--mac" | "--local" | "--target" | "--env" | "--fetch" | "--outside-daily-limit" => {
                validate_route_flag(
                    word,
                    iter.next().map_or(FlagValue::Absent, FlagValue::Given),
                    &mut fetched,
                )?;
            },
            "--attached" | "--linux-only" if verb != "build" => {
                return Err(Refusal::BuildFlag(word.into()));
            },
            "--attached" => command.attachment = Attachment::Attached,
            "--linux-only" => command.system = System::LinuxOnly,
            "--no-cache" => command.saved = SavedResults::Ignore,
            "--gpu-tests" => {
                let _ = iter.next();
            },
            _ => command.words.push(word),
        }
    }
    Ok(command)
}
