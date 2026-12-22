use std::collections::HashSet;

use cargo_metadata::Package;
use cargo_metadata::TargetKind;

use super::CargoCommand;
use super::CommandError;
use super::DevTable;
use super::EnvironmentChange;
use super::TestOptions;
use super::TestPlacement;
use super::WorkspaceFacts;
use super::command;
use super::features::FeatureSelection;
use crate::call::FailureMode;
use crate::call::Features;
use crate::call::Final;
use crate::call::GpuTests;
use crate::call::Scope;
use crate::call::Test;
use crate::call::TestScope;

fn has_library(package: &Package) -> bool {
    package.targets.iter().any(|target| {
        matches!(
            target.kind.first(),
            Some(
                TargetKind::Lib
                    | TargetKind::RLib
                    | TargetKind::DyLib
                    | TargetKind::CDyLib
                    | TargetKind::StaticLib
                    | TargetKind::ProcMacro
            )
        )
    })
}

fn enabled<'a>(package: &'a Package, names: &'a [String]) -> HashSet<&'a str> {
    let prefix = format!("{}/", package.name);
    let mut pending: Vec<_> = package
        .features
        .get("default")
        .into_iter()
        .flatten()
        .map(String::as_str)
        .chain(names.iter().filter_map(|name| name.strip_prefix(&prefix)))
        .collect();
    let mut active = HashSet::new();
    while let Some(feature) = pending.pop() {
        if let Some(dependencies) = package.features.get(feature)
            && active.insert(feature)
        {
            pending.extend(dependencies.iter().map(String::as_str));
        }
    }
    active
}

fn package_targets<'a>(
    members: &[&'a Package],
    name: &str,
    names: &[String],
) -> Result<Vec<Vec<&'a str>>, CommandError> {
    let package = members
        .iter()
        .copied()
        .find(|p| p.name.as_str() == name)
        .ok_or_else(|| CommandError::Package(name.into()))?;
    let enabled = enabled(package, names);
    let shared: HashSet<_> = members
        .iter()
        .filter(|p| p.name.as_str() != name)
        .flat_map(|p| &p.targets)
        .map(|t| (t.kind.first(), t.name.as_str()))
        .collect();
    let mut flags = Vec::new();
    if has_library(package) {
        flags.push(vec!["--lib"]);
    }
    let library = flags.len();
    for target in &package.targets {
        let kind = target.kind.first();
        let flag = match kind {
            Some(TargetKind::Bin) => "--bin",
            Some(TargetKind::Test) if target.test => "--test",
            Some(TargetKind::Bench) if target.test => "--bench",
            _ => continue,
        };
        if shared.contains(&(kind, target.name.as_str()))
            || target
                .required_features
                .iter()
                .any(|f| !enabled.contains(f.as_str()))
        {
            flags.truncate(library);
            flags.extend([vec!["--bins"], vec!["--tests"]]);
            break;
        }
        flags.push(vec![flag, target.name.as_str()]);
    }
    if flags.is_empty() {
        flags.extend([vec!["--bins"], vec!["--tests"]]);
    }
    Ok(flags)
}

fn add_targets(
    command: &mut CargoCommand,
    facts: &WorkspaceFacts,
    packages: &[&str],
    names: &[String],
) -> Result<(), CommandError> {
    let members = facts.metadata().workspace_packages();
    if packages.is_empty() {
        if members.iter().any(|p| has_library(p)) {
            command.args.push("--lib".into());
        }
        command.add(&["--bins", "--tests"]);
    } else {
        let mut flags = Vec::new();
        for package in packages {
            flags.extend(package_targets(&members, package, names)?);
        }
        let mut seen = HashSet::new();
        for flag in &flags {
            if seen.insert(flag) {
                command.add(flag);
            }
        }
    }
    Ok(())
}

fn add_filter(
    command: &mut CargoCommand,
    packages: &[&str],
    tests: &[&str],
    gpu: GpuTests,
    inputs: &TestOptions<'_>,
) {
    let mut parts = Vec::new();
    match packages {
        [] => {},
        [name] => parts.push(format!("package({name})")),
        many => parts.push(format!(
            "({})",
            many.iter()
                .map(|name| format!("package(={name})"))
                .collect::<Vec<_>>()
                .join(" | ")
        )),
    }
    match tests {
        [] => {},
        [name] => parts.push(format!("test({name})")),
        many => parts.push(format!(
            "({})",
            many.iter()
                .map(|name| format!("test({name})"))
                .collect::<Vec<_>>()
                .join(" | ")
        )),
    }
    match gpu {
        GpuTests::WithTheOthers => {},
        GpuTests::Only => parts.push(format!("({})", inputs.gpu_filter)),
        GpuTests::None => parts.push(format!("not ({})", inputs.gpu_filter)),
    }
    if !parts.is_empty() {
        command.add(&["-E", &parts.join(" & ")]);
    }
}

fn prebuilds(
    facts: &WorkspaceFacts,
    dev: &DevTable,
    inputs: &TestOptions<'_>,
) -> Vec<CargoCommand> {
    let manifest = facts.metadata().workspace_root.join("Cargo.toml");
    dev.prebuilds
        .iter()
        .filter(|build| {
            build
                .platforms()
                .iter()
                .any(|platform| *platform == inputs.platform)
        })
        .map(|build| {
            let mut command = CargoCommand::cargo(
                facts,
                &[
                    "build",
                    "--release",
                    "--manifest-path",
                    manifest.as_str(),
                    "-p",
                    build.package(),
                    "--target",
                    build.target(),
                    "--message-format=json-render-diagnostics",
                ],
            );
            command
                .env
                .push(EnvironmentChange::Artifact(build.env().as_ref().to_owned()));
            command
        })
        .collect()
}

fn selected(scope: &TestScope) -> Vec<&str> {
    match scope {
        TestScope::Workspace => Vec::new(),
        TestScope::Package(name) => vec![name.as_ref()],
        TestScope::Packages(names) => names.iter().map(AsRef::as_ref).collect(),
    }
}

pub(super) fn test(
    step: &Test,
    facts: &WorkspaceFacts,
    dev: &DevTable,
    inputs: &TestOptions<'_>,
) -> Result<Vec<CargoCommand>, CommandError> {
    let mut command =
        CargoCommand::cargo(facts, &["nextest", "run", "--no-fail-fast", "--workspace"]);
    let (packages, tests, requested, gpu) = match step {
        Test::All {
            scope,
            features,
            gpu,
            ..
        } => (selected(scope), Vec::new(), features, *gpu),
        Test::IntegrationTarget {
            scope,
            target,
            features,
            gpu,
            ..
        } => {
            command.add(&["--test", target.as_ref()]);
            (single_package(scope), Vec::new(), features, *gpu)
        },
        Test::Names {
            scope,
            names,
            features,
            gpu,
            ..
        } => (
            selected(scope),
            names.iter().map(AsRef::as_ref).collect(),
            features,
            *gpu,
        ),
        Test::Ignored {
            scope,
            names,
            features,
            gpu,
            ..
        } => (
            selected(scope),
            names.iter().map(AsRef::as_ref).collect(),
            features,
            *gpu,
        ),
    };
    let package = match packages.as_slice() {
        [single] => *single,
        _ => "",
    };
    let names = FeatureSelection::new(package, requested, Vec::new(), &dev.features);
    if !matches!(step, Test::IntegrationTarget { .. }) {
        add_targets(&mut command, facts, &packages, names.with_dev())?;
    }
    add_filter(&mut command, &packages, &tests, gpu, inputs);
    command.features(match inputs.test_placement {
        TestPlacement::Normal => names.with_dev(),
        TestPlacement::HanaGpu => names.without_dev(),
    });
    match step {
        Test::All { .. } => command.args.push("--no-tests=warn".into()),
        Test::Ignored { .. } => command.add(&["--run-ignored", "only"]),
        _ => {},
    }
    let mut commands = prebuilds(facts, dev, inputs);
    commands.push(command);
    Ok(commands)
}

pub(super) fn final_step(
    step: &Final,
    facts: &WorkspaceFacts,
    dev: &DevTable,
    inputs: &TestOptions<'_>,
) -> Vec<CargoCommand> {
    let names = FeatureSelection::new("", &Features::Default, Vec::new(), &dev.features);
    let mut commands = vec![command::check(facts, FailureMode::Stop, names.with_dev())];
    commands.extend(prebuilds(facts, dev, inputs));
    let mut command = CargoCommand::cargo(facts, &["nextest", "run", "--workspace", "--tests"]);
    let packages = single_package(&step.scope);
    add_filter(&mut command, &packages, &[], step.gpu, inputs);
    command.features(names.with_dev());
    if step.gpu != GpuTests::WithTheOthers {
        command.args.push("--no-tests=warn".into());
    }
    commands.push(command);
    commands
}

fn single_package(scope: &Scope) -> Vec<&str> {
    match scope {
        Scope::Workspace => Vec::new(),
        Scope::Package(name) => vec![name.as_ref()],
    }
}
