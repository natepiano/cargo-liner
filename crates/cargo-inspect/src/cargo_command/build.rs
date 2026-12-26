use std::path::Path;

use cargo_metadata::Package;
use cargo_metadata::Target;

use super::CargoCommand;
use super::CommandError;
use super::DevTable;
use super::WorkspaceFacts;
use super::features::FeatureScope;
use super::features::FeatureSelection;
use crate::call;
use crate::call::Build;
use crate::call::BuildTarget;
use crate::call::Example;
use crate::call::Examples;
use crate::call::Features;
use crate::call::Profile;
use crate::call::Scope;
use crate::constants::FLAG_BIN;
use crate::constants::FLAG_DENY;
use crate::constants::FLAG_EXAMPLE;
use crate::constants::FLAG_EXAMPLES;
use crate::constants::FLAG_PACKAGE;
use crate::constants::FLAG_RELEASE;
use crate::constants::FLAG_WORKSPACE;

fn selection(scope: &Scope) -> String {
    match scope {
        Scope::Workspace => "workspace".into(),
        Scope::Package(package) => format!("package {}", package.as_ref()),
    }
}

fn targets<'a>(
    facts: &'a WorkspaceFacts,
    scope: &'a Scope,
) -> impl Iterator<Item = (&'a Package, &'a Target)> {
    facts
        .metadata()
        .workspace_packages()
        .into_iter()
        .filter(move |package| match scope {
            Scope::Workspace => true,
            Scope::Package(selected) => package.name.as_str() == selected.as_ref(),
        })
        .flat_map(|package| package.targets.iter().map(move |target| (package, target)))
}

fn required_features(package: &Package, target: &Target) -> Vec<String> {
    target
        .required_features
        .iter()
        .filter(|name| !name.is_empty())
        .map(|name| call::qualified_feature(&package.name, name))
        .collect()
}

pub(super) fn build(
    step: &Build,
    facts: &WorkspaceFacts,
    dev: &DevTable,
) -> Result<CargoCommand, CommandError> {
    let mut command = CargoCommand::cargo(facts, &["build", FLAG_WORKSPACE]);
    let profile = match step.profile {
        Profile::Debug => "debug",
        Profile::Release => "release",
    };
    let folder = Path::new(profile);
    let mut required = Vec::new();
    for (package, target) in targets(facts, &step.scope) {
        let name = &target.name;
        let path = match &step.target {
            BuildTarget::All if target.is_bin() => folder.join(name),
            BuildTarget::Program(program) if target.is_bin() && program.as_ref() == name => {
                folder.join(name)
            },
            BuildTarget::Example(example) if target.is_example() && example.as_ref() == name => {
                required.extend(required_features(package, target));
                folder.join("examples").join(name)
            },
            _ => continue,
        };
        command.add(&[
            if target.is_example() {
                FLAG_EXAMPLE
            } else {
                FLAG_BIN
            },
            name,
        ]);
        command.binaries.push(path);
    }
    if command.binaries.is_empty() {
        let what = match &step.target {
            BuildTarget::All => "binary; name an example with --example <name>".into(),
            BuildTarget::Program(name) => format!("bin {}", name.as_ref()),
            BuildTarget::Example(name) => format!("example {}", name.as_ref()),
        };
        return Err(CommandError::Build {
            scope:  selection(&step.scope),
            target: what,
        });
    }
    if step.profile == Profile::Release {
        command.args.push(FLAG_RELEASE.into());
    }
    let names = FeatureSelection::new(
        FeatureScope::from(&step.scope),
        &step.features,
        required,
        &dev.features,
    );
    command.features(match step.profile {
        Profile::Debug => names.with_dev(),
        Profile::Release => names.without_dev(),
    });
    Ok(command)
}

pub(super) fn example(
    step: &Example,
    facts: &WorkspaceFacts,
    dev: &DevTable,
) -> Result<CargoCommand, CommandError> {
    let mut command = CargoCommand::cargo(facts, &["clippy"]);
    match &step.selection {
        Examples::All => match &step.scope {
            Scope::Workspace => command.add(&[FLAG_EXAMPLES, FLAG_WORKSPACE]),
            Scope::Package(package) => {
                command.add(&[FLAG_EXAMPLES, FLAG_PACKAGE, package.as_ref()]);
            },
        },
        Examples::One(name) => {
            let name = name.as_ref();
            let (package, target) = targets(facts, &step.scope)
                .find(|(_, target)| target.is_example() && target.name == name)
                .ok_or_else(|| CommandError::Example {
                    name:  name.into(),
                    scope: selection(&step.scope),
                })?;
            command.add(&[FLAG_WORKSPACE, FLAG_EXAMPLE, name]);
            let names = FeatureSelection::new(
                FeatureScope::Unchanged,
                &Features::Default,
                required_features(package, target),
                &dev.features,
            );
            command.features(names.without_dev());
        },
    }
    command.add(&["--", FLAG_DENY, "warnings"]);
    Ok(command)
}
