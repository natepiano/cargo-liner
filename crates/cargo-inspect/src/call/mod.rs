mod collections;
mod values;

use std::path::PathBuf;

pub(crate) use collections::OneOrMore;
pub(crate) use collections::TwoOrMore;
pub(crate) use values::ExampleName;
pub(crate) use values::FeatureName;
pub(crate) use values::ListItem;
pub(crate) use values::Package;
pub(crate) use values::PackageList;
pub(crate) use values::ProgramName;
pub(crate) use values::TargetName;
pub(crate) use values::TestName;
pub(crate) use values::TreeWord;
pub(crate) use values::WaitingRunNumber;
#[cfg(test)]
pub(crate) use values::qualified_feature;

#[derive(Debug)]
pub(crate) enum ValueError {
    UnknownPackage(String),
    TestName,
    Item,
    RunNumber(String),
    EmptyTree,
    Feature,
    EmptyName,
    FlagAsName,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SessionFolderChoice {
    ByRule,
    Folder(PathBuf),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ListItemChoice {
    ByRule,
    Named(ListItem),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Request {
    One(Command),
    Steps(TwoOrMore<ListableStep>),
    SavedFinalQuery(SavedFinalQuery),
    Help(HelpTopic),
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum HelpTopic {
    Usage,
    Check,
    Test,
    Lint,
    Doc,
    Example,
    Build,
    Final,
    ExampleTest,
    Help,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ListableStep {
    Check(Check),
    Test(Test),
    Lint(Lint),
    Doc(Doc),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Command {
    Check(Check),
    Build(Build),
    Test(Test),
    Lint(Lint),
    Doc(Doc),
    Example(Example),
    Final(Final),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SavedFinalQuery {
    pub(crate) tree:      QueryTree,
    pub(crate) gpu_tests: GpuTests,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    Workspace,
    Package(Package),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TestScope {
    Workspace,
    Package(Package),
    Packages(PackageList<Package>),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Check {
    pub(crate) scope:        Scope,
    pub(crate) features:     Features,
    pub(crate) failure_mode: FailureMode,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum FailureMode {
    Stop,
    KeepGoing,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Features {
    Default,
    Named(OneOrMore<FeatureName>),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Build {
    pub(crate) scope:      Scope,
    pub(crate) target:     BuildTarget,
    pub(crate) profile:    Profile,
    pub(crate) features:   Features,
    pub(crate) attachment: Attachment,
    pub(crate) system:     System,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum Profile {
    Debug,
    Release,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum Attachment {
    ByRule,
    Attached,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum System {
    Any,
    LinuxOnly,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BuildTarget {
    All,
    Program(ProgramName),
    Example(ExampleName),
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum GpuTests {
    WithTheOthers,
    Only,
    None,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum SavedResults {
    ByRule,
    Ignore,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Lint {
    pub(crate) scope:         Scope,
    pub(crate) mode:          LintMode,
    pub(crate) saved_results: SavedResults,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum LintMode {
    JudgeOnly,
    RepairAndJudge,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Doc {
    pub(crate) scope:    Scope,
    pub(crate) features: Features,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Example {
    pub(crate) scope:     Scope,
    pub(crate) selection: Examples,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Examples {
    All,
    One(ExampleName),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Final {
    pub(crate) scope:     Scope,
    pub(crate) gpu_tests: GpuTests,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum QueryTree {
    CleanTreeOfTheWorktree,
    Named(TreeWord),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Test {
    All {
        scope:         TestScope,
        features:      Features,
        gpu_tests:     GpuTests,
        saved_results: SavedResults,
    },
    IntegrationTarget {
        scope:         Scope,
        target:        TargetName,
        features:      Features,
        gpu_tests:     GpuTests,
        saved_results: SavedResults,
    },
    Names {
        scope:         TestScope,
        names:         OneOrMore<TestName>,
        features:      Features,
        gpu_tests:     GpuTests,
        saved_results: SavedResults,
    },
    Ignored {
        scope:         TestScope,
        names:         Vec<TestName>,
        features:      Features,
        gpu_tests:     GpuTests,
        saved_results: SavedResults,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CallContext {
    pub(crate) session:  SessionFolderChoice,
    pub(crate) item:     ListItemChoice,
    /// The runs whose place this call takes in the queue.
    pub(crate) replaces: Vec<WaitingRunNumber>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Call {
    pub(crate) context: CallContext,
    pub(crate) request: Request,
}

#[cfg(test)]
impl Scope {
    pub(crate) fn packages(&self) -> Vec<&Package> {
        match self {
            Self::Workspace => Vec::new(),
            Self::Package(package) => vec![package],
        }
    }
}

#[cfg(test)]
impl TestScope {
    pub(crate) fn packages(&self) -> Vec<&Package> {
        match self {
            Self::Workspace => Vec::new(),
            Self::Package(name) => vec![name],
            Self::Packages(names) => names.iter().collect(),
        }
    }
}
