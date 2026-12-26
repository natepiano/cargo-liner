use super::Refusal;
use super::verb::Verb;
use crate::call::Attachment;
use crate::call::GpuTests;
use crate::call::SavedResults;
use crate::call::System;
use crate::constants::FLAG_BIN;
use crate::constants::FLAG_EXAMPLE;
use crate::constants::FLAG_FEATURES;
use crate::constants::FLAG_GPU_TESTS;
use crate::constants::FLAG_NO_CACHE;
use crate::constants::FLAG_RUN_IGNORED;
use crate::constants::FLAG_SAVED;
use crate::constants::FLAG_TARGET;
use crate::constants::FLAG_TEST;

pub(super) struct Routed<'a> {
    pub(super) words:         Vec<&'a str>,
    pub(super) saved_results: SavedResults,
    pub(super) attachment:    Attachment,
    pub(super) system:        System,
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
    pub(super) gpu_tests: GpuTests,
    pub(super) operation: Operation,
}

#[derive(Clone, Copy)]
enum FlagValue<'a> {
    Absent,
    Given(&'a str),
}

pub(super) fn takes_value(word: &str) -> bool {
    matches!(
        word,
        "--tree"
            | FLAG_TEST
            | "--name"
            | FLAG_RUN_IGNORED
            | FLAG_FEATURES
            | "--filter"
            | FLAG_GPU_TESTS
            | FLAG_BIN
            | FLAG_EXAMPLE
            | FLAG_TARGET
            | "--env"
            | "--fetch"
            | "--mac"
            | "--local"
            | "--box-type"
            | "--region"
            | "--outside-daily-limit"
    )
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

fn gpu_test_selection(
    flag: &str,
    value: FlagValue<'_>,
    current: GpuTests,
) -> Result<GpuTests, Refusal> {
    match (current, flag, value) {
        (GpuTests::WithTheOthers, FLAG_GPU_TESTS, FlagValue::Given("only")) => Ok(GpuTests::Only),
        (GpuTests::WithTheOthers, FLAG_GPU_TESTS, FlagValue::Given("none")) => Ok(GpuTests::None),
        _ => Err(Refusal::Gpu),
    }
}

pub(super) fn gpu_options(words: &[&str]) -> Result<StepMode, Refusal> {
    let (&verb, args) = words.split_first().ok_or(Refusal::Usage)?;
    let verb = Verb::try_from(verb);
    let mut gpu_tests = GpuTests::WithTheOthers;
    let mut operation = Operation::Run;
    let mut iter = args.iter().copied();
    while let Some(word) = iter.next() {
        let value = if takes_value(word) {
            iter.next().map_or(FlagValue::Absent, FlagValue::Given)
        } else {
            FlagValue::Absent
        };
        if matches!(verb, Ok(Verb::Final)) && word == FLAG_SAVED {
            operation = Operation::SavedFinalQuery;
        }
        if word == FLAG_GPU_TESTS
            || word
                .strip_prefix(FLAG_GPU_TESTS)
                .is_some_and(|suffix| suffix.starts_with('='))
        {
            if !matches!(verb, Ok(Verb::Test | Verb::Final)) {
                return Err(Refusal::GpuScope);
            }
            gpu_tests = gpu_test_selection(word, value, gpu_tests)?;
        }
    }
    Ok(StepMode {
        gpu_tests,
        operation,
    })
}

pub(super) fn route<'a>(
    verb: Verb,
    args: &[&'a str],
    operation: Operation,
) -> Result<Routed<'a>, Refusal> {
    let mut command = Routed {
        words:         Vec::with_capacity(args.len()),
        saved_results: SavedResults::ByRule,
        attachment:    Attachment::ByRule,
        system:        System::Any,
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
            "--mac" | "--local" | FLAG_TARGET | "--env" | "--fetch" | "--outside-daily-limit" => {
                validate_route_flag(
                    word,
                    iter.next().map_or(FlagValue::Absent, FlagValue::Given),
                    &mut fetched,
                )?;
            },
            "--attached" | "--linux-only" if verb != Verb::Build => {
                return Err(Refusal::BuildFlag(word.into()));
            },
            "--attached" => command.attachment = Attachment::Attached,
            "--linux-only" => command.system = System::LinuxOnly,
            FLAG_NO_CACHE => command.saved_results = SavedResults::Ignore,
            FLAG_GPU_TESTS => {
                let _ = iter.next();
            },
            _ => command.words.push(word),
        }
    }
    Ok(command)
}
