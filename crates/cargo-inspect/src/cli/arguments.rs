use std::collections::HashSet;

use super::Refusal;
use super::routing;
use super::routing::Operation;
use super::routing::Routed;
use super::routing::StepMode;
use crate::call::Attachment;
use crate::call::BuildTarget;
use crate::call::ExampleName;
use crate::call::Examples;
use crate::call::FailureMode;
use crate::call::FeatureName;
use crate::call::Features;
use crate::call::GpuTests;
use crate::call::HelpTopic;
use crate::call::LintMode;
use crate::call::OneOrMore;
use crate::call::Profile;
use crate::call::ProgramName;
use crate::call::QueryTree;
use crate::call::SavedFinalQuery;
use crate::call::SavedResults;
use crate::call::System;
use crate::call::TargetName;
use crate::call::TestName;
use crate::call::TreeWord;
use crate::call::TwoOrMore;

pub(super) fn topic(verb: &str) -> Result<HelpTopic, Refusal> {
    match verb {
        "check" => Ok(HelpTopic::Check),
        "build" => Ok(HelpTopic::Build),
        "test" => Ok(HelpTopic::Test),
        "lint" => Ok(HelpTopic::Lint),
        "doc" => Ok(HelpTopic::Doc),
        "example" => Ok(HelpTopic::Example),
        "final" => Ok(HelpTopic::Final),
        "example-test" => Ok(HelpTopic::ExampleTest),
        "help" => Ok(HelpTopic::Help),
        _ => Err(Refusal::Usage),
    }
}

pub(super) enum Packages<'a> {
    Workspace,
    One(&'a str),
    Several(TwoOrMore<&'a str>),
}

pub(super) struct PendingStep<'a> {
    pub(super) packages: Packages<'a>,
    pub(super) action:   Action,
}

pub(super) enum Action {
    Check(FailureMode, Features),
    Build(BuildTarget, Profile, Features, Attachment, System),
    Test(Selection, Features, GpuTests, SavedResults),
    Lint(LintMode, SavedResults),
    Doc(Features),
    Example(Examples),
    Final(GpuTests),
    Query(SavedFinalQuery),
}

pub(super) enum Selection {
    All,
    Integration(TargetName),
    Names(OneOrMore<TestName>),
    Ignored(Vec<TestName>),
}

#[derive(Clone, Copy)]
enum TestSet {
    Regular,
    Ignored,
}

#[derive(Clone, Copy)]
enum PackageWord<'a> {
    Workspace,
    Named(&'a str),
}
enum RequestedFeatures<'a> {
    Default,
    Named(&'a str),
}
#[derive(Clone, Copy)]
enum Flag<'a> {
    Switch(&'a str),
    Value(&'a str, &'a str),
}
impl<'a> Flag<'a> {
    const fn word(self) -> &'a str {
        match self {
            Self::Switch(word) | Self::Value(word, _) => word,
        }
    }
}
struct CommandWords<'a> {
    package:  PackageWord<'a>,
    flags:    Vec<Flag<'a>>,
    tests:    TestSet,
    targets:  Vec<TargetName>,
    examples: Examples,
    tree:     QueryTree,
}

pub(super) fn step<'a>(words: &[&'a str], mode: StepMode) -> Result<PendingStep<'a>, Refusal> {
    let (&verb, args) = words.split_first().ok_or(Refusal::Usage)?;
    let help = topic(verb)?;
    let routed = routing::route(verb, args, mode.operation)?;
    let command = command_words(help, &routed.words)?;
    let packages = package_names(verb, command.package)?;
    if !command.targets.is_empty() {
        if matches!(packages, Packages::Several(_)) {
            return Err(Refusal::TargetPackages);
        }
        if matches!(command.tests, TestSet::Ignored) {
            return Err(Refusal::Ignored);
        }
    }
    if routed.saved == SavedResults::Ignore && !matches!(verb, "test" | "lint") {
        return Err(Refusal::Unexpected("--no-cache".into()));
    }
    let action = verb_action(verb, &packages, command, &routed, mode)?;
    Ok(PendingStep { packages, action })
}

fn command_words<'a>(help: HelpTopic, words: &[&'a str]) -> Result<CommandWords<'a>, Refusal> {
    let mut command = CommandWords {
        package:  PackageWord::Workspace,
        flags:    Vec::new(),
        tests:    TestSet::Regular,
        targets:  Vec::new(),
        examples: Examples::All,
        tree:     QueryTree::CleanTreeOfTheWorktree,
    };
    let mut iter = words.iter().copied();
    while let Some(word) = iter.next() {
        match word {
            "--saved" if help == HelpTopic::Final => {},
            "--saved" => return Err(Refusal::Usage),
            "--gpu-tests" => {
                iter.next().ok_or(Refusal::Help(help))?;
            },
            "--tree" => {
                if help != HelpTopic::Final {
                    return Err(Refusal::Usage);
                }
                let tree = TreeWord::try_from(iter.next().ok_or(Refusal::Usage)?)?;
                if command.tree != QueryTree::CleanTreeOfTheWorktree {
                    return Err(Refusal::Unexpected(word.into()));
                }
                command.tree = QueryTree::Named(tree);
            },
            "--run-ignored" => {
                if help != HelpTopic::Test || iter.next() != Some("only") {
                    return Err(Refusal::Ignored);
                }
                command.tests = TestSet::Ignored;
            },
            "--test" if help == HelpTopic::Test => {
                let name = TargetName::try_from(iter.next().ok_or(Refusal::Help(help))?)
                    .map_err(|_| Refusal::Help(help))?;
                command.targets.push(name);
            },
            "--name" if help == HelpTopic::Example => {
                let name = ExampleName::try_from(iter.next().ok_or(Refusal::Help(help))?)
                    .map_err(|_| Refusal::Help(help))?;
                if command.examples != Examples::All {
                    return Err(Refusal::Unexpected(word.into()));
                }
                command.examples = Examples::One(name);
            },
            "--workspace" | "--test" | "--name" => return Err(Refusal::Help(help)),
            _ if routing::takes_value(word) => command
                .flags
                .push(Flag::Value(word, iter.next().ok_or(Refusal::Help(help))?)),
            _ if word.starts_with("--") => command.flags.push(Flag::Switch(word)),
            _ if matches!(command.package, PackageWord::Workspace) => {
                if !word.is_empty() {
                    command.package = PackageWord::Named(word);
                }
            },
            _ => return Err(Refusal::Help(help)),
        }
    }
    Ok(command)
}

fn package_names<'a>(verb: &str, package: PackageWord<'a>) -> Result<Packages<'a>, Refusal> {
    let PackageWord::Named(word) = package else {
        return Ok(Packages::Workspace);
    };
    if verb != "test" {
        return Ok(Packages::One(word));
    }
    let Some((first, rest)) = word.split_once(',') else {
        return Ok(Packages::One(word));
    };
    if first.is_empty() || rest.split(',').any(str::is_empty) {
        return Err(Refusal::EmptyPackage);
    }
    if word.contains(char::is_whitespace) {
        return Err(Refusal::PackageSpace);
    }
    let mut seen = HashSet::new();
    for name in word.split(',') {
        if !seen.insert(name) {
            return Err(Refusal::RepeatedPackage(name.into()));
        }
    }
    let mut names = rest.split(',');
    let second = names.next().ok_or(Refusal::EmptyPackage)?;
    Ok(Packages::Several(TwoOrMore::new(
        first,
        second,
        names.collect(),
    )))
}

fn features(packages: &Packages<'_>, value: &str) -> Result<Features, Refusal> {
    // The shell permits one trailing comma. Spaces around a comma do not form a name.
    if matches!(packages, Packages::Several(_))
        && value
            .trim_end()
            .split_terminator(',')
            .any(|field| field.trim().is_empty())
    {
        return Err(Refusal::FeatureScope);
    }
    let mut names = value
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .map(|name| -> Result<FeatureName, Refusal> {
            let feature = FeatureName::try_from(name)?;
            match packages {
                Packages::One(package) if !name.contains('/') => {
                    Ok(FeatureName::qualified(package, &feature))
                },
                Packages::Several(_) if !name.contains('/') => Err(Refusal::FeatureScope),
                _ => Ok(feature),
            }
        });
    let Some(first) = names.next() else {
        return Ok(Features::Default);
    };
    Ok(Features::Named(OneOrMore::new(
        first?,
        names.collect::<Result<_, _>>()?,
    )))
}

fn selection(
    flags: &[Flag<'_>],
    tests: TestSet,
    mut targets: Vec<TargetName>,
) -> Result<Selection, Refusal> {
    if let Some(target) = targets.pop() {
        if !targets.is_empty() || !flags.is_empty() {
            return Err(Refusal::Usage);
        }
        return Ok(Selection::Integration(target));
    }
    let mut names = Vec::new();
    for &flag in flags {
        let Flag::Value("--filter", value) = flag else {
            return Err(Refusal::Usage);
        };
        names.push(TestName::try_from(value)?);
    }
    match tests {
        TestSet::Ignored => Ok(Selection::Ignored(names)),
        TestSet::Regular => {
            let mut iter = names.into_iter();
            Ok(iter.next().map_or(Selection::All, |first| {
                Selection::Names(OneOrMore::new(first, iter.collect()))
            }))
        },
    }
}

fn build(flags: &[Flag<'_>], features: Features, routed: &Routed<'_>) -> Result<Action, Refusal> {
    let mut target = BuildTarget::All;
    let mut profile = Profile::Debug;
    for &flag in flags {
        match flag {
            Flag::Switch("--release") => profile = Profile::Release,
            Flag::Value("--bin", value) if target == BuildTarget::All => {
                target = BuildTarget::Program(ProgramName::try_from(value)?);
            },
            Flag::Value("--example", value) if target == BuildTarget::All => {
                target = BuildTarget::Example(ExampleName::try_from(value)?);
            },
            _ => return Err(Refusal::Usage),
        }
    }
    Ok(Action::Build(
        target,
        profile,
        features,
        routed.attachment,
        routed.system,
    ))
}

fn verb_action(
    verb: &str,
    packages: &Packages<'_>,
    command: CommandWords<'_>,
    routed: &Routed<'_>,
    mode: StepMode,
) -> Result<Action, Refusal> {
    let mut requested = RequestedFeatures::Default;
    let mut flags = Vec::new();
    for flag in command.flags {
        if let Flag::Value("--features", value) = flag
            && matches!(verb, "test" | "check" | "doc" | "build")
        {
            if matches!(requested, RequestedFeatures::Named(_)) {
                return Err(if verb == "build" {
                    Refusal::Unexpected(flag.word().into())
                } else {
                    Refusal::Usage
                });
            }
            if value.is_empty() || (verb != "build" && value.starts_with("--")) {
                return Err(Refusal::Usage);
            }
            requested = RequestedFeatures::Named(value);
        } else {
            flags.push(flag);
        }
    }
    let features = match requested {
        RequestedFeatures::Default => Features::Default,
        RequestedFeatures::Named(value) => features(packages, value)?,
    };
    let action = match (verb, flags.as_slice()) {
        ("check", rest)
            if rest
                .iter()
                .all(|f| matches!(f, Flag::Switch("--keep-going"))) =>
        {
            Action::Check(
                if rest.is_empty() {
                    FailureMode::Stop
                } else {
                    FailureMode::KeepGoing
                },
                features,
            )
        },
        ("lint", []) => Action::Lint(LintMode::RepairAndJudge, routed.saved),
        ("lint", [Flag::Switch("--check")]) => Action::Lint(LintMode::JudgeOnly, routed.saved),
        ("doc", []) => Action::Doc(features),
        ("build", rest) => build(rest, features, routed)?,
        ("test", rest) => Action::Test(
            selection(rest, command.tests, command.targets)?,
            features,
            mode.gpu,
            routed.saved,
        ),
        ("example", []) => Action::Example(command.examples),
        ("example", [flag, ..]) => return Err(Refusal::Unexpected(flag.word().into())),
        ("final", []) => final_action(mode, command.package, command.tree)?,
        ("final", _) => return Err(Refusal::Help(HelpTopic::Final)),
        _ => return Err(Refusal::Usage),
    };
    Ok(action)
}

fn final_action(
    mode: StepMode,
    package: PackageWord<'_>,
    tree: QueryTree,
) -> Result<Action, Refusal> {
    match (mode.operation, package) {
        (Operation::SavedFinalQuery, PackageWord::Named(package)) => {
            Err(Refusal::Unexpected(package.into()))
        },
        (Operation::SavedFinalQuery, PackageWord::Workspace) => {
            Ok(Action::Query(SavedFinalQuery {
                tree,
                gpu: mode.gpu,
            }))
        },
        (Operation::Run, _) if tree == QueryTree::CleanTreeOfTheWorktree => {
            Ok(Action::Final(mode.gpu))
        },
        (Operation::Run, _) => Err(Refusal::Help(HelpTopic::Final)),
    }
}
