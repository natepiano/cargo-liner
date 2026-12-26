use super::Refusal;
use super::routing;
use super::routing::Operation;
use super::routing::Routed;
use super::routing::StepMode;
use super::verb::Verb;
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
use crate::call::PackageList;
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
use crate::constants::FLAG_BIN;
use crate::constants::FLAG_CHECK;
use crate::constants::FLAG_EXAMPLE;
use crate::constants::FLAG_FEATURES;
use crate::constants::FLAG_FILTER;
use crate::constants::FLAG_GPU_TESTS;
use crate::constants::FLAG_KEEP_GOING;
use crate::constants::FLAG_NAME;
use crate::constants::FLAG_NO_CACHE;
use crate::constants::FLAG_RELEASE;
use crate::constants::FLAG_RUN_IGNORED;
use crate::constants::FLAG_SAVED;
use crate::constants::FLAG_TEST;
use crate::constants::FLAG_TREE;
use crate::constants::FLAG_WORKSPACE;

pub(super) struct PendingStep<'a> {
    pub(super) packages: Packages<'a>,
    pub(super) action:   Action,
}

pub(super) enum Packages<'a> {
    Workspace,
    One(&'a str),
    Several(PackageList<&'a str>),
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
    let verb = Verb::try_from(verb)?;
    let routed = routing::route(verb, args, mode.operation)?;
    let command = command_words(verb, &routed.words)?;
    let packages = package_names(verb, command.package)?;
    if !command.targets.is_empty() {
        if matches!(packages, Packages::Several(_)) {
            return Err(Refusal::TargetPackages);
        }
        if matches!(command.tests, TestSet::Ignored) {
            return Err(Refusal::Ignored);
        }
    }
    if routed.saved_results == SavedResults::Ignore && !matches!(verb, Verb::Test | Verb::Lint) {
        return Err(Refusal::Unexpected(FLAG_NO_CACHE.into()));
    }
    let action = verb_action(verb, &packages, command, &routed, mode)?;
    Ok(PendingStep { packages, action })
}

fn command_words<'a>(verb: Verb, words: &[&'a str]) -> Result<CommandWords<'a>, Refusal> {
    let help = HelpTopic::from(verb);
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
            FLAG_SAVED if verb == Verb::Final => {},
            FLAG_SAVED => return Err(Refusal::Usage),
            FLAG_GPU_TESTS => {
                iter.next().ok_or(Refusal::Help(help))?;
            },
            FLAG_TREE => {
                if verb != Verb::Final {
                    return Err(Refusal::Usage);
                }
                let tree = TreeWord::try_from(iter.next().ok_or(Refusal::Usage)?)?;
                if command.tree != QueryTree::CleanTreeOfTheWorktree {
                    return Err(Refusal::Unexpected(word.into()));
                }
                command.tree = QueryTree::Named(tree);
            },
            FLAG_RUN_IGNORED => {
                if verb != Verb::Test || iter.next() != Some("only") {
                    return Err(Refusal::Ignored);
                }
                command.tests = TestSet::Ignored;
            },
            FLAG_TEST if verb == Verb::Test => {
                let name = TargetName::try_from(iter.next().ok_or(Refusal::Help(help))?)
                    .map_err(|_| Refusal::Help(help))?;
                command.targets.push(name);
            },
            FLAG_NAME if verb == Verb::Example => {
                let name = ExampleName::try_from(iter.next().ok_or(Refusal::Help(help))?)
                    .map_err(|_| Refusal::Help(help))?;
                if command.examples != Examples::All {
                    return Err(Refusal::Unexpected(word.into()));
                }
                command.examples = Examples::One(name);
            },
            FLAG_WORKSPACE | FLAG_TEST | FLAG_NAME => return Err(Refusal::Help(help)),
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

fn package_names(verb: Verb, package: PackageWord<'_>) -> Result<Packages<'_>, Refusal> {
    let PackageWord::Named(word) = package else {
        return Ok(Packages::Workspace);
    };
    if verb != Verb::Test {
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
    let mut names = rest.split(',');
    let second = names.next().ok_or(Refusal::EmptyPackage)?;
    PackageList::new(TwoOrMore::new(first, second, names.collect()))
        .map(Packages::Several)
        .map_err(|name| Refusal::RepeatedPackage(name.into()))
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
            if matches!(packages, Packages::Several(_)) && !name.contains('/') {
                return Err(Refusal::FeatureScope);
            }
            Ok(feature)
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
        let Flag::Value(FLAG_FILTER, value) = flag else {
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
            Flag::Switch(FLAG_RELEASE) => profile = Profile::Release,
            Flag::Value(FLAG_BIN, value) if target == BuildTarget::All => {
                target = BuildTarget::Program(ProgramName::try_from(value)?);
            },
            Flag::Value(FLAG_EXAMPLE, value) if target == BuildTarget::All => {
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
    verb: Verb,
    packages: &Packages<'_>,
    command: CommandWords<'_>,
    routed: &Routed<'_>,
    mode: StepMode,
) -> Result<Action, Refusal> {
    let mut requested = RequestedFeatures::Default;
    let mut flags = Vec::new();
    for flag in command.flags {
        if let Flag::Value(FLAG_FEATURES, value) = flag
            && matches!(verb, Verb::Test | Verb::Check | Verb::Doc | Verb::Build)
        {
            if matches!(requested, RequestedFeatures::Named(_)) {
                return Err(if verb == Verb::Build {
                    Refusal::Unexpected(flag.word().into())
                } else {
                    Refusal::Usage
                });
            }
            if value.is_empty() || (verb != Verb::Build && value.starts_with("--")) {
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
        (Verb::Check, rest)
            if rest
                .iter()
                .all(|f| matches!(f, Flag::Switch(FLAG_KEEP_GOING))) =>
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
        (Verb::Lint, []) => Action::Lint(LintMode::RepairAndJudge, routed.saved_results),
        (Verb::Lint, [Flag::Switch(FLAG_CHECK)]) => {
            Action::Lint(LintMode::JudgeOnly, routed.saved_results)
        },
        (Verb::Doc, []) => Action::Doc(features),
        (Verb::Build, rest) => build(rest, features, routed)?,
        (Verb::Test, rest) => Action::Test(
            selection(rest, command.tests, command.targets)?,
            features,
            mode.gpu_tests,
            routed.saved_results,
        ),
        (Verb::Example, []) => Action::Example(command.examples),
        (Verb::Example, [flag, ..]) => return Err(Refusal::Unexpected(flag.word().into())),
        (Verb::Final, []) => final_action(mode, command.package, command.tree)?,
        (Verb::Final, _) => return Err(Refusal::Help(HelpTopic::Final)),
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
                gpu_tests: mode.gpu_tests,
            }))
        },
        (Operation::Run, _) if tree == QueryTree::CleanTreeOfTheWorktree => {
            Ok(Action::Final(mode.gpu_tests))
        },
        (Operation::Run, _) => Err(Refusal::Help(HelpTopic::Final)),
    }
}
