use std::collections::HashSet;

use cargo_metadata::Package as CargoPackage;
use cargo_metadata::TargetKind;

use super::CargoCommand;
use super::CommandError;
use super::DevFeatureUse;
use super::DevTable;
use super::EnvironmentChange;
use super::TestOptions;
use super::WorkspaceFacts;
use super::command;
use super::features::FeatureScope;
use super::features::FeatureSelection;
use crate::call::FailureMode;
use crate::call::Features;
use crate::call::Final;
use crate::call::GpuTests;
use crate::call::Package;
use crate::call::Test;
use crate::constants::FLAG_BENCH;
use crate::constants::FLAG_BIN;
use crate::constants::FLAG_BINS;
use crate::constants::FLAG_FILTER_EXPRESSION;
use crate::constants::FLAG_LIB;
use crate::constants::FLAG_MANIFEST_PATH;
use crate::constants::FLAG_MESSAGE_FORMAT_JSON_RENDER_DIAGNOSTICS;
use crate::constants::FLAG_NO_FAIL_FAST;
use crate::constants::FLAG_NO_TESTS_WARN;
use crate::constants::FLAG_PACKAGE;
use crate::constants::FLAG_RELEASE;
use crate::constants::FLAG_RUN_IGNORED;
use crate::constants::FLAG_TARGET;
use crate::constants::FLAG_TEST;
use crate::constants::FLAG_TESTS;
use crate::constants::FLAG_WORKSPACE;

fn has_library(package: &CargoPackage) -> bool {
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

fn enabled<'a>(package: &'a CargoPackage, names: &'a [String]) -> HashSet<&'a str> {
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
    facts: &'a WorkspaceFacts,
    members: &[&'a CargoPackage],
    selected: &Package,
    names: &[String],
) -> Result<Vec<Vec<&'a str>>, CommandError> {
    let package = facts.member(selected)?;
    let enabled = enabled(package, names);
    let shared: HashSet<_> = members
        .iter()
        .filter(|p| p.name != package.name)
        .flat_map(|p| &p.targets)
        .map(|t| (t.kind.first(), t.name.as_str()))
        .collect();
    let mut flags = Vec::new();
    if has_library(package) {
        flags.push(vec![FLAG_LIB]);
    }
    let library = flags.len();
    for target in &package.targets {
        let kind = target.kind.first();
        let flag = match kind {
            Some(TargetKind::Bin) => FLAG_BIN,
            Some(TargetKind::Test) if target.test => FLAG_TEST,
            Some(TargetKind::Bench) if target.test => FLAG_BENCH,
            _ => continue,
        };
        if shared.contains(&(kind, target.name.as_str()))
            || target
                .required_features
                .iter()
                .any(|f| !enabled.contains(f.as_str()))
        {
            flags.truncate(library);
            flags.extend([vec![FLAG_BINS], vec![FLAG_TESTS]]);
            break;
        }
        flags.push(vec![flag, target.name.as_str()]);
    }
    if flags.is_empty() {
        flags.extend([vec![FLAG_BINS], vec![FLAG_TESTS]]);
    }
    Ok(flags)
}

fn add_targets(
    command: &mut CargoCommand,
    facts: &WorkspaceFacts,
    packages: &[&Package],
    names: &[String],
) -> Result<(), CommandError> {
    let members = facts.metadata().workspace_packages();
    if packages.is_empty() {
        if members.iter().any(|p| has_library(p)) {
            command.args.push(FLAG_LIB.into());
        }
        command.add(&[FLAG_BINS, FLAG_TESTS]);
    } else {
        let mut flags = Vec::new();
        for package in packages {
            flags.extend(package_targets(facts, &members, package, names)?);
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
    packages: &[&Package],
    tests: &[&str],
    gpu_tests: GpuTests,
    inputs: &TestOptions<'_>,
) {
    let mut parts = Vec::new();
    match packages {
        [] => {},
        [name] => parts.push(format!("package({})", name.as_ref())),
        many => parts.push(format!(
            "({})",
            many.iter()
                .map(|name| format!("package(={})", name.as_ref()))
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
    match gpu_tests {
        GpuTests::WithTheOthers => {},
        GpuTests::Only => parts.push(format!("({})", inputs.gpu_filter)),
        GpuTests::None => parts.push(format!("not ({})", inputs.gpu_filter)),
    }
    if !parts.is_empty() {
        command.add(&[FLAG_FILTER_EXPRESSION, &parts.join(" & ")]);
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
                    FLAG_RELEASE,
                    FLAG_MANIFEST_PATH,
                    manifest.as_str(),
                    FLAG_PACKAGE,
                    build.package(),
                    FLAG_TARGET,
                    build.target(),
                    FLAG_MESSAGE_FORMAT_JSON_RENDER_DIAGNOSTICS,
                ],
            );
            command
                .env
                .push(EnvironmentChange::Artifact(build.env().as_ref().to_owned()));
            command
        })
        .collect()
}

pub(crate) fn test(
    step: &Test,
    facts: &WorkspaceFacts,
    dev: &DevTable,
    inputs: &TestOptions<'_>,
) -> Result<Vec<CargoCommand>, CommandError> {
    let mut command = CargoCommand::cargo(
        facts,
        &["nextest", "run", FLAG_NO_FAIL_FAST, FLAG_WORKSPACE],
    );
    let (packages, tests, requested, gpu_tests) = match step {
        Test::All {
            scope,
            features,
            gpu_tests,
            ..
        } => (scope.packages(), Vec::new(), features, *gpu_tests),
        Test::IntegrationTarget {
            scope,
            target,
            features,
            gpu_tests,
            ..
        } => {
            command.add(&[FLAG_TEST, target.as_ref()]);
            (scope.packages(), Vec::new(), features, *gpu_tests)
        },
        Test::Names {
            scope,
            names,
            features,
            gpu_tests,
            ..
        } => (
            scope.packages(),
            names.iter().map(AsRef::as_ref).collect(),
            features,
            *gpu_tests,
        ),
        Test::Ignored {
            scope,
            names,
            features,
            gpu_tests,
            ..
        } => (
            scope.packages(),
            names.iter().map(AsRef::as_ref).collect(),
            features,
            *gpu_tests,
        ),
    };
    let scope = match packages.as_slice() {
        [single] => FeatureScope::Package(single.name()),
        _ => FeatureScope::Unchanged,
    };
    let names = FeatureSelection::new(scope, requested, Vec::new(), &dev.features);
    if !matches!(step, Test::IntegrationTarget { .. }) {
        add_targets(&mut command, facts, &packages, names.with_dev())?;
    }
    add_filter(&mut command, &packages, &tests, gpu_tests, inputs);
    command.features(match inputs.dev_features {
        DevFeatureUse::CommandAndTargets => names.with_dev(),
        DevFeatureUse::TargetsOnly => names.without_dev(),
    });
    match step {
        Test::All { .. } => command.args.push(FLAG_NO_TESTS_WARN.into()),
        Test::Ignored { .. } => command.add(&[FLAG_RUN_IGNORED, "only"]),
        _ => {},
    }
    let mut commands = prebuilds(facts, dev, inputs);
    commands.push(command);
    Ok(commands)
}

pub(crate) fn final_step(
    step: &Final,
    facts: &WorkspaceFacts,
    dev: &DevTable,
    inputs: &TestOptions<'_>,
) -> Vec<CargoCommand> {
    let names = FeatureSelection::new(
        FeatureScope::Unchanged,
        &Features::Default,
        Vec::new(),
        &dev.features,
    );
    let mut commands = vec![command::check_with_features(
        facts,
        FailureMode::Stop,
        names.with_dev(),
    )];
    commands.extend(prebuilds(facts, dev, inputs));
    let mut command = CargoCommand::cargo(facts, &["nextest", "run", FLAG_WORKSPACE, FLAG_TESTS]);
    let packages = step.scope.packages();
    add_filter(&mut command, &packages, &[], step.gpu_tests, inputs);
    command.features(names.with_dev());
    if step.gpu_tests != GpuTests::WithTheOthers {
        command.args.push(FLAG_NO_TESTS_WARN.into());
    }
    commands.push(command);
    commands
}
