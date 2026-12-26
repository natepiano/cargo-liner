use std::collections::BTreeSet;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use uuid::Uuid;

use super::Environment;
use super::hash::Hash;
use super::hash::Parts;
use super::tools::LintVersions;
use super::tools::Versions;
use super::tree;
use super::tree::Tree;
use super::tree::UnknownPackage;
use super::tree::WatchScope;
use crate::call::Features;
use crate::call::GpuTests;
use crate::call::Lint;
use crate::call::LintMode;
use crate::call::Scope;
use crate::call::Test;
use crate::constants::SETTINGS;
use crate::workspace::WorkspaceFacts;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TestKey(Hash);
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LintKey(Hash);
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TreeContentKey(Hash);
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct BuildKey(Hash);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum VerdictKey {
    Test(TestKey),
    Lint(LintKey, Versions),
    UnknownTools,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BuildIdentity {
    Known(BuildKey),
    NotSinglePackage,
    InvalidFolders,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StepKeys {
    pub(super) verdict: VerdictKey,
    pub(super) content: TreeContentKey,
    pub(super) build:   BuildIdentity,
}

#[derive(Debug, Clone)]
pub(super) enum OutputFolders {
    Unknown,
    Checked(AbsoluteFolders),
}

#[derive(Debug, Clone)]
pub(super) struct AbsoluteFolders {
    target: PathBuf,
    build:  PathBuf,
}

pub(super) enum BuildFolder {
    Target,
    Named(PathBuf),
}

impl OutputFolders {
    pub(super) fn new(workspace: PathBuf, target: PathBuf, build: BuildFolder) -> Self {
        let build = match build {
            BuildFolder::Target => target.clone(),
            BuildFolder::Named(path) => path,
        };
        let folders = [workspace, target, build];
        if folders.iter().all(|path| path.is_absolute()) {
            let [_, target, build] = folders.map(|path| tree::resolved(&path));
            Self::Checked(AbsoluteFolders { target, build })
        } else {
            Self::Unknown
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct EnvironmentPolicy {
    pub(super) names:    Vec<String>,
    pub(super) prefixes: Vec<String>,
    pub(super) fixed:    Environment,
}

#[derive(Debug, Clone)]
pub(super) struct GpuTestSelection {
    pub(super) filter:  String,
    pub(super) targets: Vec<String>,
}

#[derive(Debug, Clone)]
pub(super) enum Checkout {
    Unused,
    Pinned(String),
    Unpinned(Uuid),
}

#[derive(Debug, Clone)]
pub(super) struct KeyInputs {
    pub(super) rustc:         String,
    pub(super) lint_settings: Hash,
    pub(super) program:       Hash,
    pub(super) policy:        EnvironmentPolicy,
    pub(super) forwarded:     Environment,
    pub(super) gpu:           GpuTestSelection,
    pub(super) checkout:      Checkout,
    pub(super) outputs:       OutputFolders,
}

#[derive(Clone, Copy)]
pub(super) enum Step<'a> {
    Test(&'a Test),
    Lint(&'a Lint, &'a LintVersions),
}

impl Step<'_> {
    pub(super) fn scope(self, workspace: &WorkspaceFacts) -> Result<WatchScope, UnknownPackage> {
        WatchScope::new(workspace, &Words::from(self).packages)
    }
}

pub(super) fn keys(
    tree: &Tree,
    step: Step<'_>,
    scope: &WatchScope,
    inputs: &KeyInputs,
) -> StepKeys {
    let words = Words::from(step);
    let mut base = tree.source(scope);
    base.add("rustc", &inputs.rustc);
    words.common(&mut base, inputs);
    for (name, value) in &tree.env {
        if (name.starts_with("RUST")
            || name.starts_with("CARGO_")
            || name == "NEXTEST_CARGO_PROFILE")
            && name != "CARGO_MAKEFLAGS"
            && name != SETTINGS
        {
            base.add("variable", name);
            base.add("value", value);
        }
    }
    let build = match (&inputs.outputs, words.packages.as_slice()) {
        (OutputFolders::Checked(outputs), [_]) => {
            let mut build = base.clone();
            build.add("program", inputs.program.to_string());
            build.add("target-dir", outputs.target.as_os_str().as_bytes());
            build.add("build-dir", outputs.build.as_os_str().as_bytes());
            BuildIdentity::Known(BuildKey(build.finish()))
        },
        (OutputFolders::Unknown, [_]) => BuildIdentity::InvalidFolders,
        _ => BuildIdentity::NotSinglePackage,
    };
    for (name, value) in &tree.env {
        if name.starts_with("NEXTEST_") && name != "NEXTEST_CARGO_PROFILE" {
            base.add("variable", name);
            base.add("value", value);
        }
    }
    let finish = |mut parts: Parts| {
        let content = TreeContentKey(parts.clone().finish());
        parts.add("program", inputs.program.to_string());
        parts.add("lint-settings", inputs.lint_settings.to_string());
        (content, parts)
    };
    let (content, verdict) = match words.command {
        CommandWords::Test(..) => {
            inputs.test_variables(&mut base, &tree.env);
            for name in words.filters {
                base.add("filter", name);
            }
            let (content, parts) = finish(base);
            (content, VerdictKey::Test(TestKey(parts.finish())))
        },
        CommandWords::Lint(_, tools) => {
            let (content, mut parts) = finish(base);
            let verdict = match tools {
                LintVersions::Known(versions) => {
                    versions.add(&mut parts);
                    VerdictKey::Lint(LintKey(parts.finish()), versions.clone())
                },
                LintVersions::Unknown(_) => VerdictKey::UnknownTools,
            };
            (content, verdict)
        },
    };
    StepKeys {
        verdict,
        content,
        build,
    }
}

pub(super) fn membership(scope: &Scope, workspace: &WorkspaceFacts) -> Membership {
    match scope {
        Scope::Package(package)
            if !workspace
                .metadata()
                .workspace_packages()
                .iter()
                .any(|p| p.name.as_str() == package.as_ref()) =>
        {
            Membership::Unknown(package.as_ref().into())
        },
        _ => Membership::Valid,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Membership {
    Valid,
    Unknown(String),
}

impl Display for VerdictKey {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Test(TestKey(hash)) | Self::Lint(LintKey(hash), _) => hash.fmt(f),
            Self::UnknownTools => f.write_str("unknown"),
        }
    }
}

impl KeyInputs {
    fn test_variables(&self, parts: &mut Parts, env: &Environment) {
        let mut variables: Environment = env
            .iter()
            .filter(|(name, _)| {
                self.policy.names.contains(name)
                    || self
                        .policy
                        .prefixes
                        .iter()
                        .any(|prefix| name.starts_with(prefix))
            })
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        variables.extend(self.forwarded.clone());
        variables.extend(self.policy.fixed.clone());
        for (key, value) in variables {
            parts.add("result-variable", key);
            parts.add("value", value);
        }
    }
}

enum CommandWords<'a> {
    Test(TestKind<'a>, &'a Features, GpuTests),
    Lint(LintMode, &'a LintVersions),
}
enum TestKind<'a> {
    Test,
    Ignored,
    Integration(&'a str),
}

struct Words<'a> {
    packages: Vec<&'a str>,
    command:  CommandWords<'a>,
    filters:  BTreeSet<&'a str>,
}

impl<'a> From<Step<'a>> for Words<'a> {
    fn from(step: Step<'a>) -> Self {
        let mut filters = BTreeSet::new();
        let (kind, scope, features, gpu) = match step {
            Step::Lint(
                Lint {
                    scope: _,
                    mode,
                    saved: _,
                },
                tools,
            ) => {
                return Self {
                    packages: Vec::new(),
                    command: CommandWords::Lint(*mode, tools),
                    filters,
                };
            },
            Step::Test(Test::All {
                scope,
                features,
                gpu,
                saved: _,
            }) => (TestKind::Test, scope.packages(), features, gpu),
            Step::Test(Test::Names {
                scope,
                names,
                features,
                gpu,
                saved: _,
            }) => {
                filters.extend(names.iter().map(AsRef::as_ref));
                (TestKind::Test, scope.packages(), features, gpu)
            },
            Step::Test(Test::Ignored {
                scope,
                names,
                features,
                gpu,
                saved: _,
            }) => {
                filters.extend(names.iter().map(AsRef::as_ref));
                (TestKind::Ignored, scope.packages(), features, gpu)
            },
            Step::Test(Test::IntegrationTarget {
                scope,
                target,
                features,
                gpu,
                saved: _,
            }) => {
                let names = match scope {
                    Scope::Workspace => Vec::new(),
                    Scope::Package(p) => vec![p.as_ref()],
                };
                (TestKind::Integration(target.as_ref()), names, features, gpu)
            },
        };
        Self {
            packages: scope,
            command: CommandWords::Test(kind, features, *gpu),
            filters,
        }
    }
}

impl Words<'_> {
    fn common(&self, parts: &mut Parts, inputs: &KeyInputs) {
        parts.add(
            "step",
            match self.command {
                CommandWords::Test(TestKind::Test, ..) => "test",
                CommandWords::Test(TestKind::Ignored, ..) => "ignored",
                CommandWords::Test(TestKind::Integration(_), ..) => "integration",
                CommandWords::Lint(LintMode::JudgeOnly, _) => "judge",
                CommandWords::Lint(LintMode::RepairAndJudge, _) => "repair",
            },
        );
        for name in &self.packages {
            parts.add("package", name);
        }
        let CommandWords::Test(ref kind, features, gpu) = self.command else {
            return;
        };
        if let TestKind::Integration(target) = kind {
            parts.add("target", *target);
        }
        if let Features::Named(names) = features {
            for feature in names.iter() {
                parts.add("feature", feature.as_ref());
            }
        }
        parts.add("gpu-mode", gpu_mode(gpu));
        parts.add("gpu-filter", &inputs.gpu.filter);
        for target in &inputs.gpu.targets {
            parts.add("gpu-target", target);
        }
        match &inputs.checkout {
            Checkout::Unused => (),
            Checkout::Pinned(id) => parts.add("checkout", id),
            Checkout::Unpinned(id) => parts.add("unpinned", id.as_bytes()),
        }
    }
}
const fn gpu_mode(gpu: GpuTests) -> &'static str {
    match gpu {
        GpuTests::WithTheOthers => "all",
        GpuTests::Only => "only",
        GpuTests::None => "none",
    }
}
