use crate::call::HelpTopic;
use crate::call::ValueError;
use crate::constants::PREFIX;
use crate::workspace::WorkspaceError;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Refusal {
    #[error(transparent)]
    Workspace(#[from] WorkspaceError),
    #[error("{}", HelpTopic::Usage.text())]
    Usage,
    #[error("{}", .0.text())]
    Help(HelpTopic),
    #[error("{PREFIX} example-test is removed: examples carry no tests (user, 2026-10-04).")]
    ExampleTest,
    #[error(
        "{PREFIX} {0} refused: You may not ask for a machine; only a producer can authorize a named machine."
    )]
    Machine(String),
    #[error("{PREFIX} --gpu-tests applies only to test and final.")]
    GpuScope,
    #[error("{PREFIX} use --gpu-tests only or --gpu-tests none once.")]
    Gpu,
    #[error("{PREFIX} {0} is a build flag: verify.sh build <package> {0}.")]
    BuildFlag(String),
    #[error("{PREFIX} Use --item L<number> to name the List item.")]
    Item,
    #[error(
        "{PREFIX} --replace {0} is not a run number. Use the number in the start message of the run, for example 20261225T082204-1464073-96dd. A run with no start message has no number"
    )]
    RunNumber(String),
    #[error("{PREFIX} --replace needs a run. A saved result query starts no run.")]
    ReplaceWithoutRun,
    #[error("{PREFIX} use test [<package>[,<package>...]] --run-ignored only, without --test.")]
    Ignored,
    #[error("{PREFIX} the package list contains an empty name.")]
    EmptyPackage,
    #[error("{PREFIX} use commas without spaces between package names.")]
    PackageSpace,
    #[error("{PREFIX} repeated package: {0}")]
    RepeatedPackage(String),
    #[error("{PREFIX} --test accepts only one package.")]
    TargetPackages,
    #[error("{PREFIX} use --features package/feature for several packages.")]
    FeatureScope,
    #[error(
        "{PREFIX} a verb list accepts only test, lint, doc and one optional package. Use commas between verbs."
    )]
    VerbList,
    #[error("{PREFIX} repeated verb: {0}")]
    RepeatedVerb(String),
    #[error("{PREFIX} a step list requires a step on each side of +.")]
    EmptyStep,
    #[error("{PREFIX} a step list accepts only check, test, lint, and doc ({0}).")]
    Step(String),
    #[error("{PREFIX} --env {0}: not a variable name.")]
    Variable(String),
    #[error("{PREFIX} --fetch is given twice; name one folder.")]
    RepeatedFetch,
    #[error(
        "{PREFIX} --fetch needs a folder relative to the repository root, such as target/shots."
    )]
    Fetch,
    #[error("{PREFIX} --outside-daily-limit needs a value.")]
    DailyLimit,
    #[error("{PREFIX} unexpected argument: {0}")]
    Unexpected(String),
    #[error("{PREFIX} package {0} not found in workspace")]
    UnknownPackage(String),
}

impl From<ValueError> for Refusal {
    fn from(error: ValueError) -> Self {
        match error {
            ValueError::UnknownPackage(name) => Self::UnknownPackage(name),
            ValueError::Item => Self::Item,
            ValueError::RunNumber(word) if word.is_empty() => Self::RunNumber("(nothing)".into()),
            ValueError::RunNumber(word) => Self::RunNumber(word),
            ValueError::TestName
            | ValueError::EmptyTree
            | ValueError::Feature
            | ValueError::EmptyName
            | ValueError::FlagAsName => Self::Usage,
        }
    }
}
