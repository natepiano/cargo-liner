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

struct CommandWords<'a> {
    package:  &'a str,
    flags:    Vec<(&'a str, &'a str)>,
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
        package:  "",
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
                .push((word, iter.next().ok_or(Refusal::Help(help))?)),
            _ if word.starts_with("--") => command.flags.push((word, "")),
            _ if command.package.is_empty() => command.package = word,
            _ => return Err(Refusal::Help(help)),
        }
    }
    Ok(command)
}

fn package_names<'a>(verb: &str, word: &'a str) -> Result<Packages<'a>, Refusal> {
    if word.is_empty() {
        return Ok(Packages::Workspace);
    }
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
    flags: &[(&str, &str)],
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
    for &(flag, value) in flags {
        if flag != "--filter" {
            return Err(Refusal::Usage);
        }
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

fn build(
    flags: &[(&str, &str)],
    features: Features,
    routed: &Routed<'_>,
) -> Result<Action, Refusal> {
    let mut target = BuildTarget::All;
    let mut profile = Profile::Debug;
    for &(flag, value) in flags {
        match flag {
            "--release" => profile = Profile::Release,
            "--bin" if target == BuildTarget::All => {
                target = BuildTarget::Program(ProgramName::try_from(value)?);
            },
            "--example" if target == BuildTarget::All => {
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
    let mut requested = "";
    let mut flags = Vec::new();
    for (word, value) in command.flags {
        if word == "--features" && matches!(verb, "test" | "check" | "doc" | "build") {
            if !requested.is_empty() && verb == "build" {
                return Err(Refusal::Unexpected(word.into()));
            }
            if value.is_empty()
                || (verb != "build" && value.starts_with("--"))
                || !requested.is_empty()
            {
                return Err(Refusal::Usage);
            }
            requested = value;
        } else {
            flags.push((word, value));
        }
    }
    let features = features(packages, requested)?;
    let action = match (verb, flags.as_slice()) {
        ("check", rest) if rest.iter().all(|f| f.0 == "--keep-going") => Action::Check(
            if rest.is_empty() {
                FailureMode::Stop
            } else {
                FailureMode::KeepGoing
            },
            features,
        ),
        ("lint", []) => Action::Lint(LintMode::RepairAndJudge, routed.saved),
        ("lint", [("--check", _)]) => Action::Lint(LintMode::JudgeOnly, routed.saved),
        ("doc", []) => Action::Doc(features),
        ("build", rest) => build(rest, features, routed)?,
        ("test", rest) => Action::Test(
            selection(rest, command.tests, command.targets)?,
            features,
            mode.gpu,
            routed.saved,
        ),
        ("example", []) => Action::Example(command.examples),
        ("example", [(flag, _), ..]) => return Err(Refusal::Unexpected((*flag).into())),
        ("final", []) => final_action(mode, command.package, command.tree)?,
        ("final", _) => return Err(Refusal::Help(HelpTopic::Final)),
        _ => return Err(Refusal::Usage),
    };
    Ok(action)
}

fn final_action(mode: StepMode, package: &str, tree: QueryTree) -> Result<Action, Refusal> {
    match mode.operation {
        Operation::SavedFinalQuery if !package.is_empty() => {
            Err(Refusal::Unexpected(package.into()))
        },
        Operation::SavedFinalQuery => Ok(Action::Query(SavedFinalQuery {
            tree,
            gpu: mode.gpu,
        })),
        Operation::Run if tree == QueryTree::CleanTreeOfTheWorktree => Ok(Action::Final(mode.gpu)),
        Operation::Run => Err(Refusal::Help(HelpTopic::Final)),
    }
}
