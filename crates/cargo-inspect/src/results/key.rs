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
use super::tree;
use super::tree::Tree;
use crate::call::Features;
use crate::call::GpuTests;
use crate::call::Lint;
use crate::call::LintMode;
use crate::call::SavedResults;
use crate::call::Scope;
use crate::call::Test;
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
    Lint(LintKey),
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
    pub(super) verdict:    VerdictKey,
    pub(super) content:    TreeContentKey,
    pub(super) build:      BuildIdentity,
    pub(super) saved:      SavedResults,
    pub(super) membership: Membership,
    pub(super) tools:      LintVersions,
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
    pub(super) tools:         LintVersions,
    pub(super) policy:        EnvironmentPolicy,
    pub(super) forwarded:     Environment,
    pub(super) gpu:           GpuTestSelection,
    pub(super) checkout:      Checkout,
    pub(super) outputs:       OutputFolders,
}

#[derive(Clone, Copy)]
pub(super) enum Step<'a> {
    Test(&'a Test),
    Lint(&'a Lint),
}

pub(super) fn keys(
    tree: &Tree,
    step: Step<'_>,
    workspace: &WorkspaceFacts,
    inputs: &KeyInputs,
) -> StepKeys {
    let words = Words::from(step);
    let mut base = tree.source(workspace, &words.packages);
    base.add("rustc", &inputs.rustc);
    words.common(&mut base, inputs);
    for (name, value) in &tree.env {
        if (name.starts_with("RUST")
            || name.starts_with("CARGO_")
            || name == "NEXTEST_CARGO_PROFILE")
            && name != "CARGO_MAKEFLAGS"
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
    let (content, verdict, membership) = match words.command {
        CommandWords::Test(..) => {
            inputs.test_variables(&mut base, &tree.env);
            for name in words.filters {
                base.add("filter", name);
            }
            let (content, parts) = finish(base);
            (
                content,
                VerdictKey::Test(TestKey(parts.finish())),
                Membership::Valid,
            )
        },
        CommandWords::Lint(scope) => {
            let (content, mut parts) = finish(base);
            let verdict = match &inputs.tools {
                LintVersions::Known(versions) => {
                    versions.add(&mut parts);
                    VerdictKey::Lint(LintKey(parts.finish()))
                },
                LintVersions::Unknown(_) => VerdictKey::UnknownTools,
            };
            let membership = match scope {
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
            };
            (content, verdict, membership)
        },
    };
    StepKeys {
        verdict,
        content,
        build,
        saved: words.saved,
        tools: inputs.tools.clone(),
        membership,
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
            Self::Test(TestKey(hash)) | Self::Lint(LintKey(hash)) => hash.fmt(f),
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
    Test(&'a Features, GpuTests),
    Lint(&'a Scope),
}
struct Words<'a> {
    packages: Vec<&'a str>,
    command:  CommandWords<'a>,
    kind:     &'static str,
    target:   &'a str,
    saved:    SavedResults,
    filters:  BTreeSet<&'a str>,
}

impl<'a> From<Step<'a>> for Words<'a> {
    fn from(step: Step<'a>) -> Self {
        let mut filters = BTreeSet::new();
        let (kind, scope, features, gpu, saved, target) = match step {
            Step::Lint(Lint { scope, mode, saved }) => {
                return Self {
                    packages: Vec::new(),
                    command: CommandWords::Lint(scope),
                    kind: match mode {
                        LintMode::JudgeOnly => "judge",
                        LintMode::RepairAndJudge => "repair",
                    },
                    target: "",
                    saved: *saved,
                    filters,
                };
            },
            Step::Test(Test::All {
                scope,
                features,
                gpu,
                saved,
            }) => ("test", scope.packages(), features, gpu, saved, ""),
            Step::Test(Test::Names {
                scope,
                names,
                features,
                gpu,
                saved,
            }) => {
                filters.extend(names.iter().map(AsRef::as_ref));
                ("test", scope.packages(), features, gpu, saved, "")
            },
            Step::Test(Test::Ignored {
                scope,
                names,
                features,
                gpu,
                saved,
            }) => {
                filters.extend(names.iter().map(AsRef::as_ref));
                ("ignored", scope.packages(), features, gpu, saved, "")
            },
            Step::Test(Test::IntegrationTarget {
                scope,
                target,
                features,
                gpu,
                saved,
            }) => {
                let names = match scope {
                    Scope::Workspace => Vec::new(),
                    Scope::Package(p) => vec![p.as_ref()],
                };
                ("integration", names, features, gpu, saved, target.as_ref())
            },
        };
        Self {
            packages: scope,
            command: CommandWords::Test(features, *gpu),
            kind,
            target,
            saved: *saved,
            filters,
        }
    }
}

impl Words<'_> {
    fn common(&self, parts: &mut Parts, inputs: &KeyInputs) {
        parts.add("step", self.kind);
        for name in &self.packages {
            parts.add("package", name);
        }
        let CommandWords::Test(features, gpu) = self.command else {
            return;
        };
        parts.add("target", self.target);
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
