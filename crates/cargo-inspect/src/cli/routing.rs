use super::Refusal;
use super::verb::Verb;
use crate::call::Attachment;
use crate::call::GpuTests;
use crate::call::SavedResults;
use crate::call::System;
use crate::constants::FLAG_ATTACHED;
use crate::constants::FLAG_BIN;
use crate::constants::FLAG_ENV;
use crate::constants::FLAG_EXAMPLE;
use crate::constants::FLAG_FEATURES;
use crate::constants::FLAG_FETCH;
use crate::constants::FLAG_FILTER;
use crate::constants::FLAG_GPU_TESTS;
use crate::constants::FLAG_LINUX_ONLY;
use crate::constants::FLAG_LOCAL;
use crate::constants::FLAG_MAC;
use crate::constants::FLAG_NAME;
use crate::constants::FLAG_NO_CACHE;
use crate::constants::FLAG_OUTSIDE_DAILY_LIMIT;
use crate::constants::FLAG_RUN_IGNORED;
use crate::constants::FLAG_SAVED;
use crate::constants::FLAG_TARGET;
use crate::constants::FLAG_TEST;
use crate::constants::FLAG_TREE;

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
        FLAG_TREE
            | FLAG_TEST
            | FLAG_NAME
            | FLAG_RUN_IGNORED
            | FLAG_FEATURES
            | FLAG_FILTER
            | FLAG_GPU_TESTS
            | FLAG_BIN
            | FLAG_EXAMPLE
            | FLAG_TARGET
            | FLAG_ENV
            | FLAG_FETCH
            | FLAG_MAC
            | FLAG_LOCAL
            | "--box-type"
            | "--region"
            | FLAG_OUTSIDE_DAILY_LIMIT
    )
}

fn validate_route_flag(
    flag: &str,
    value: FlagValue<'_>,
    fetched: &mut Fetch,
) -> Result<(), Refusal> {
    let FlagValue::Given(value) = value else {
        return Err(match flag {
            FLAG_ENV => Refusal::Variable(String::new()),
            FLAG_FETCH if matches!(fetched, Fetch::Given) => Refusal::RepeatedFetch,
            FLAG_FETCH => Refusal::Fetch,
            FLAG_OUTSIDE_DAILY_LIMIT => Refusal::DailyLimit,
            _ => Refusal::Machine(flag.into()),
        });
    };
    match flag {
        FLAG_ENV => {
            if value.is_empty()
                || value.starts_with(|c: char| c.is_ascii_digit())
                || !value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return Err(Refusal::Variable(value.into()));
            }
        },
        FLAG_FETCH if matches!(fetched, Fetch::Given) => return Err(Refusal::RepeatedFetch),
        FLAG_FETCH if value.is_empty() || value.starts_with("--") => return Err(Refusal::Fetch),
        FLAG_FETCH => *fetched = Fetch::Given,
        FLAG_OUTSIDE_DAILY_LIMIT if value.trim().is_empty() || value.starts_with("--") => {
            return Err(Refusal::DailyLimit);
        },
        FLAG_OUTSIDE_DAILY_LIMIT => {},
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
            FLAG_MAC
            | FLAG_LOCAL
            | FLAG_TARGET
            | FLAG_ENV
            | FLAG_FETCH
            | FLAG_OUTSIDE_DAILY_LIMIT => {
                validate_route_flag(
                    word,
                    iter.next().map_or(FlagValue::Absent, FlagValue::Given),
                    &mut fetched,
                )?;
            },
            FLAG_ATTACHED | FLAG_LINUX_ONLY if verb != Verb::Build => {
                return Err(Refusal::BuildFlag(word.into()));
            },
            FLAG_ATTACHED => command.attachment = Attachment::Attached,
            FLAG_LINUX_ONLY => command.system = System::LinuxOnly,
            FLAG_NO_CACHE => command.saved_results = SavedResults::Ignore,
            FLAG_GPU_TESTS => {
                let _ = iter.next();
            },
            _ => command.words.push(word),
        }
    }
    Ok(command)
}
