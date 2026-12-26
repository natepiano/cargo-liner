use std::error::Error;

use cargo_metadata::PackageName;

use super::Refusal;
use super::parse;
use crate::call::Attachment;
use crate::call::Build;
use crate::call::BuildTarget;
use crate::call::Call;
use crate::call::CallContext;
use crate::call::Check;
use crate::call::Command;
use crate::call::Doc;
use crate::call::Example;
use crate::call::ExampleName;
use crate::call::Examples;
use crate::call::FailureMode;
use crate::call::FeatureName;
use crate::call::Features;
use crate::call::Final;
use crate::call::GpuTests;
use crate::call::HelpTopic;
use crate::call::Lint;
use crate::call::LintMode;
use crate::call::ListItem;
use crate::call::ListItemChoice;
use crate::call::ListableStep;
use crate::call::OneOrMore;
use crate::call::Package;
use crate::call::PackageList;
use crate::call::Profile;
use crate::call::ProgramName;
use crate::call::QueryTree;
use crate::call::Request;
use crate::call::SavedFinalQuery;
use crate::call::SavedResults;
use crate::call::Scope;
use crate::call::SessionFolderChoice;
use crate::call::System;
use crate::call::TargetName;
use crate::call::Test;
use crate::call::TestName;
use crate::call::TestScope;
use crate::call::TreeWord;
use crate::call::TwoOrMore;
use crate::call::WaitingRunNumber;
use crate::constants::FLAG_GPU_TESTS;
use crate::constants::FLAG_RUN_IGNORED;
use crate::constants::FLAG_TEST;

fn members() -> Vec<PackageName> {
    vec![PackageName::new("a".into()), PackageName::new("b".into())]
}

pub(crate) fn package(name: &str) -> Result<Package, Refusal> {
    Ok(Package::new(name, &members())?)
}

fn parsed(line: &str) -> Result<Call, Refusal> {
    let words: Vec<_> = line.split_whitespace().collect();
    parsed_words(&words)
}

fn parsed_words(words: &[&str]) -> Result<Call, Refusal> {
    parse(words, |_| Ok(()), |()| Ok(members()))
}

pub(crate) fn command(line: &str) -> Result<Command, Box<dyn Error>> {
    let Request::One(step) = parsed(line)?.request else {
        return Err(line.into());
    };
    Ok(step)
}

const fn expected_call(request: Request) -> Call {
    Call {
        context: CallContext {
            session:  SessionFolderChoice::ByRule,
            item:     ListItemChoice::ByRule,
            replaces: Vec::new(),
        },
        request,
    }
}

fn check_calls(cases: impl IntoIterator<Item = (&'static str, Request)>) -> Result<(), Refusal> {
    for (line, request) in cases {
        assert_eq!(parsed(line)?, expected_call(request), "{line}");
    }
    Ok(())
}

fn feature(name: &str) -> Result<Features, Refusal> {
    Ok(Features::Named(OneOrMore::new(
        FeatureName::try_from(name)?,
        vec![],
    )))
}

fn two_features(first: &str, second: &str) -> Result<Features, Refusal> {
    Ok(Features::Named(OneOrMore::new(
        FeatureName::try_from(first)?,
        vec![FeatureName::try_from(second)?],
    )))
}

fn build() -> Result<Build, Refusal> {
    Ok(Build {
        scope:      Scope::Package(package("a")?),
        target:     BuildTarget::All,
        profile:    Profile::Debug,
        features:   Features::Default,
        attachment: Attachment::ByRule,
        system:     System::Any,
    })
}

const fn all(scope: TestScope, gpu_tests: GpuTests, saved_results: SavedResults) -> Test {
    Test::All {
        scope,
        features: Features::Default,
        gpu_tests,
        saved_results,
    }
}

fn pair() -> Result<TestScope, Refusal> {
    let packages = TwoOrMore::new(package("a")?, package("b")?, vec![]);
    PackageList::new(packages)
        .map(TestScope::Packages)
        .map_err(|package| Refusal::RepeatedPackage(package.as_ref().into()))
}

#[test]
fn package_list_reports_the_first_repeat() {
    let names = TwoOrMore::new("a", "b", vec!["b", "a"]);
    assert_eq!(PackageList::new(names), Err("b"));
}

fn test_commands() -> Result<(), Refusal> {
    let scope = || package("a").map(TestScope::Package);
    let gpu_tests = GpuTests::WithTheOthers;
    let saved_results = SavedResults::ByRule;
    let cases = [
        ("test", all(TestScope::Workspace, gpu_tests, saved_results)),
        (
            "test --env NAME --fetch target/shots",
            all(TestScope::Workspace, gpu_tests, saved_results),
        ),
        ("test a", all(scope()?, gpu_tests, saved_results)),
        ("test a,b", all(pair()?, gpu_tests, saved_results)),
        (
            "test a --test t",
            Test::IntegrationTarget {
                scope: Scope::Package(package("a")?),
                target: TargetName::try_from("t")?,
                features: Features::Default,
                gpu_tests,
                saved_results,
            },
        ),
        (
            "test a --filter x --filter y::z",
            Test::Names {
                scope: scope()?,
                names: OneOrMore::new(TestName::try_from("x")?, vec![TestName::try_from("y::z")?]),
                features: Features::Default,
                gpu_tests,
                saved_results,
            },
        ),
        (
            "test a --run-ignored only",
            Test::Ignored {
                scope: scope()?,
                names: vec![],
                features: Features::Default,
                gpu_tests,
                saved_results,
            },
        ),
        (
            "test a --run-ignored only --filter x",
            Test::Ignored {
                scope: scope()?,
                names: vec![TestName::try_from("x")?],
                features: Features::Default,
                gpu_tests,
                saved_results,
            },
        ),
        (
            "test a --gpu-tests only",
            all(scope()?, GpuTests::Only, saved_results),
        ),
        (
            "test a --gpu-tests none",
            all(scope()?, GpuTests::None, saved_results),
        ),
        (
            "test a --no-cache",
            all(scope()?, gpu_tests, SavedResults::Ignore),
        ),
    ];
    check_calls(
        cases
            .into_iter()
            .map(|(line, test)| (line, Request::One(Command::Test(test)))),
    )
}

fn build_commands() -> Result<(), Refusal> {
    let cases = [
        ("build a", build()?),
        ("build a --features ,", build()?),
        (
            "build a --features --x",
            Build {
                features: feature("a/--x")?,
                ..build()?
            },
        ),
        (
            "build a --bin b",
            Build {
                target: BuildTarget::Program(ProgramName::try_from("b")?),
                ..build()?
            },
        ),
        (
            "build a --bin b --release",
            Build {
                target: BuildTarget::Program(ProgramName::try_from("b")?),
                profile: Profile::Release,
                ..build()?
            },
        ),
        (
            "build a --example e",
            Build {
                target: BuildTarget::Example(ExampleName::try_from("e")?),
                ..build()?
            },
        ),
        (
            "build a --release",
            Build {
                profile: Profile::Release,
                ..build()?
            },
        ),
        (
            "build a --features x",
            Build {
                features: feature("a/x")?,
                ..build()?
            },
        ),
        (
            "build a --attached",
            Build {
                attachment: Attachment::Attached,
                ..build()?
            },
        ),
        (
            "build a --linux-only",
            Build {
                system: System::LinuxOnly,
                ..build()?
            },
        ),
    ];
    check_calls(
        cases
            .into_iter()
            .map(|(line, build)| (line, Request::One(Command::Build(build)))),
    )
}

const fn check(scope: Scope, features: Features, failure_mode: FailureMode) -> Command {
    Command::Check(Check {
        scope,
        features,
        failure_mode,
    })
}

const fn lint(scope: Scope, mode: LintMode, saved_results: SavedResults) -> Lint {
    Lint {
        scope,
        mode,
        saved_results,
    }
}

const fn query(tree: QueryTree, gpu_tests: GpuTests) -> Request {
    Request::SavedFinalQuery(SavedFinalQuery { tree, gpu_tests })
}

fn saved_queries() -> Result<(), Refusal> {
    let gpu_tests = GpuTests::WithTheOthers;
    check_calls([
        (
            "final --saved",
            query(QueryTree::CleanTreeOfTheWorktree, gpu_tests),
        ),
        (
            "final --saved --tree HEAD",
            query(QueryTree::Named(TreeWord::try_from("HEAD")?), gpu_tests),
        ),
        (
            "final --saved --tree --mac",
            query(QueryTree::Named(TreeWord::try_from("--mac")?), gpu_tests),
        ),
        (
            "final --saved --gpu-tests none",
            query(QueryTree::CleanTreeOfTheWorktree, GpuTests::None),
        ),
        (
            "final --saved --gpu-tests only",
            query(QueryTree::CleanTreeOfTheWorktree, GpuTests::Only),
        ),
    ])
}

#[test]
fn each_command_form_makes_its_call() -> Result<(), Refusal> {
    let scope = || package("a").map(Scope::Package);
    let gpu_tests = GpuTests::WithTheOthers;
    let saved_results = SavedResults::ByRule;
    let repair = LintMode::RepairAndJudge;
    let example = |name: &str| -> Result<Command, Refusal> {
        Ok(Command::Example(Example {
            scope:     scope()?,
            selection: Examples::One(ExampleName::try_from(name)?),
        }))
    };
    let run = |scope, gpu_tests| Command::Final(Final { scope, gpu_tests });
    let cases = [
        (
            "check",
            check(Scope::Workspace, Features::Default, FailureMode::Stop),
        ),
        (
            "check a",
            check(scope()?, Features::Default, FailureMode::Stop),
        ),
        (
            "check a --keep-going --features x",
            check(scope()?, feature("a/x")?, FailureMode::KeepGoing),
        ),
        (
            "check --features x --keep-going",
            check(Scope::Workspace, feature("x")?, FailureMode::KeepGoing),
        ),
        (
            "lint",
            Command::Lint(lint(Scope::Workspace, repair, saved_results)),
        ),
        (
            "lint a --check",
            Command::Lint(lint(scope()?, LintMode::JudgeOnly, saved_results)),
        ),
        (
            "lint --no-cache",
            Command::Lint(lint(Scope::Workspace, repair, SavedResults::Ignore)),
        ),
        (
            "doc a --features x",
            Command::Doc(Doc {
                scope:    scope()?,
                features: feature("a/x")?,
            }),
        ),
        (
            "doc a --features x,y",
            Command::Doc(Doc {
                scope:    scope()?,
                features: two_features("a/x", "a/y")?,
            }),
        ),
        (
            "example",
            Command::Example(Example {
                scope:     Scope::Workspace,
                selection: Examples::All,
            }),
        ),
        ("example a --name n", example("n")?),
        ("example a --name one", example("one")?),
        ("final", run(Scope::Workspace, gpu_tests)),
        ("final a", run(scope()?, gpu_tests)),
        (
            "final --gpu-tests none",
            run(Scope::Workspace, GpuTests::None),
        ),
        ("final a --gpu-tests none", run(scope()?, GpuTests::None)),
    ];
    check_calls(
        cases
            .into_iter()
            .map(|(line, command)| (line, Request::One(command))),
    )?;
    build_commands()?;
    test_commands()?;
    saved_queries()
}

#[test]
fn both_list_forms_make_the_same_steps() -> Result<(), Refusal> {
    let tests = |name, gpu_tests| -> Result<_, Refusal> {
        Ok(ListableStep::Test(all(
            TestScope::Package(package(name)?),
            gpu_tests,
            SavedResults::ByRule,
        )))
    };
    let doc = |features| -> Result<_, Refusal> {
        Ok(ListableStep::Doc(Doc {
            scope: Scope::Package(package("a")?),
            features,
        }))
    };
    let gpu_tests = GpuTests::WithTheOthers;
    let cases = [
        (
            "test,lint a",
            "test a + lint a",
            tests("a", gpu_tests)?,
            ListableStep::Lint(lint(
                Scope::Package(package("a")?),
                LintMode::RepairAndJudge,
                SavedResults::ByRule,
            )),
        ),
        (
            "test,doc a --gpu-tests only",
            "test a --gpu-tests only + doc a",
            tests("a", GpuTests::Only)?,
            doc(Features::Default)?,
        ),
    ];
    for (comma, plus, first, second) in cases {
        assert_eq!(parsed(comma)?, parsed(plus)?, "{comma}");
        check_calls([(comma, Request::Steps(TwoOrMore::new(first, second, vec![])))])?;
    }
    check_calls([
        (
            "test a + test b",
            Request::Steps(TwoOrMore::new(
                tests("a", gpu_tests)?,
                tests("b", gpu_tests)?,
                vec![],
            )),
        ),
        (
            "doc a --features + + test b",
            Request::Steps(TwoOrMore::new(
                doc(feature("a/+")?)?,
                tests("b", gpu_tests)?,
                vec![],
            )),
        ),
    ])
}

#[test]
fn features_follow_the_scope() -> Result<(), Refusal> {
    let single = || package("a").map(TestScope::Package);
    let cases = [
        (
            &["test", "--features", "x,b/x"][..],
            TestScope::Workspace,
            two_features("x", "b/x")?,
        ),
        (
            &["test", "a", "--features", "x,b/x"],
            single()?,
            two_features("a/x", "b/x")?,
        ),
        (
            &["test", "a,b", "--features", "a/x,b/x"],
            pair()?,
            two_features("a/x", "b/x")?,
        ),
        (
            &["test", "a,b", "--features", "a/x, b/y"],
            pair()?,
            two_features("a/x", "b/y")?,
        ),
        (
            &["test", "a,b", "--features", "a/x , b/y"],
            pair()?,
            two_features("a/x", "b/y")?,
        ),
        (
            &["test", "a,b", "--features", "a/x,"],
            pair()?,
            feature("a/x")?,
        ),
        (
            &["test", "a,b", "--features", " "],
            pair()?,
            Features::Default,
        ),
        (
            &["test", "a", "--features", ",x,,y"],
            single()?,
            two_features("a/x", "a/y")?,
        ),
        (
            &["test", "--features", ",x,,y"],
            TestScope::Workspace,
            two_features("x", "y")?,
        ),
    ];
    for (words, scope, features) in cases {
        let test = Test::All {
            scope,
            features,
            gpu_tests: GpuTests::WithTheOthers,
            saved_results: SavedResults::ByRule,
        };
        let expected = expected_call(Request::One(Command::Test(test)));
        assert_eq!(parsed_words(words)?, expected, "{words:?}");
    }
    Ok(())
}

#[test]
fn context_words_work_in_their_positions() -> Result<(), Refusal> {
    let expected = Call {
        context: CallContext {
            session:  SessionFolderChoice::Folder("run".into()),
            item:     ListItemChoice::Named(ListItem::try_from("L12")?),
            replaces: Vec::new(),
        },
        request: Request::One(check(
            Scope::Package(package("a")?),
            Features::Default,
            FailureMode::Stop,
        )),
    };
    for line in [
        "--item L12 --session-dir run check a",
        "--session-dir run check --item L12 a",
        "--session-dir run check a --item L12",
    ] {
        assert_eq!(parsed(line)?, expected, "{line}");
    }
    Ok(())
}

#[test]
fn replace_names_each_waiting_run() -> Result<(), Refusal> {
    const FIRST: &str = "20261225T082204-1464073-96dd";
    const SECOND: &str = "20261225T095100-7-00a0";
    let runs = |numbers: &[&str]| {
        numbers
            .iter()
            .map(|number| WaitingRunNumber::try_from(*number))
            .collect::<Result<Vec<_>, _>>()
    };
    for (line, plain, numbers) in [
        ("--replace FIRST check a", "check a", &[FIRST][..]),
        ("check --replace FIRST a", "check a", &[FIRST]),
        ("check a --replace FIRST@staff-7", "check a", &[FIRST]),
        ("check a --replace FIRST@", "check a", &[FIRST]),
        (
            "--replace FIRST check a --replace SECOND --replace FIRST",
            "check a",
            &[FIRST, SECOND, FIRST],
        ),
        (
            "check a + --replace FIRST test b --replace SECOND + doc",
            "check a + test b + doc",
            &[FIRST, SECOND],
        ),
        ("test,lint --replace FIRST a", "test,lint a", &[FIRST]),
        (
            "--replace FIRST --session-dir run check --item L12",
            "--session-dir run check --item L12",
            &[FIRST],
        ),
        ("final a --replace FIRST", "final a", &[FIRST]),
        // A help command does not read `--replace`.
        ("help test --replace x", "help test", &[]),
        ("--replace x --help", "--help", &[]),
        // `--replace` after `--tree` is the value of `--tree`.
        (
            "final --saved --tree --replace",
            "final --saved --tree --replace",
            &[],
        ),
    ] {
        let line = line.replace("FIRST", FIRST).replace("SECOND", SECOND);
        let mut expected = parsed(plain)?;
        expected.context.replaces = runs(numbers)?;
        assert_eq!(parsed(&line)?, expected, "{line}");
    }
    // The usage comes before the check of the run number.
    for line in ["--replace x", "--replace x help", "help bogus --replace x"] {
        assert!(matches!(parsed(line), Err(Refusal::Usage)), "{line}");
    }
    Ok(())
}

#[test]
fn empty_words() -> Result<(), Refusal> {
    assert_eq!(parsed_words(&["test", ""])?, parsed("test")?);
    assert_eq!(parsed_words(&["test", "", "a"])?, parsed("test a")?);
    assert!(matches!(
        parsed_words(&["test", "a", ""]),
        Err(Refusal::Help(HelpTopic::Test))
    ));
    for (words, refusal) in [
        (&["test", "--env", ""][..], Refusal::Variable(String::new())),
        (&["test", "--fetch", ""], Refusal::Fetch),
        (&["test", FLAG_GPU_TESTS, ""], Refusal::Gpu),
        (&["test", FLAG_TEST], Refusal::Help(HelpTopic::Test)),
        (&["test", FLAG_TEST, ""], Refusal::Help(HelpTopic::Test)),
        (&["test", FLAG_RUN_IGNORED, ""], Refusal::Ignored),
    ] {
        assert_eq!(
            parsed_words(words).map_err(|error| error.to_string()),
            Err(refusal.to_string()),
            "{words:?}"
        );
    }
    for flag in ["--features", "--filter"] {
        assert!(
            matches!(
                parsed_words(&["test", flag]),
                Err(Refusal::Help(HelpTopic::Test))
            ),
            "{flag}"
        );
        assert!(
            matches!(parsed_words(&["test", flag, ""]), Err(Refusal::Usage)),
            "{flag}"
        );
    }
    Ok(())
}
