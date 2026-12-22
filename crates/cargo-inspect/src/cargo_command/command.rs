use std::num::NonZeroUsize;
use std::path::Path;
use std::path::PathBuf;

use super::LintPlan;
use super::build;
use super::features::FeatureScope;
use super::features::FeatureSelection;
use super::nextest;
use crate::call::Command;
use crate::call::FailureMode;
use crate::constants::CARGO;
use crate::constants::PREFIX;
use crate::workspace::DevTable;
use crate::workspace::Platform;
use crate::workspace::WorkspaceFacts;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DevFeatureUse {
    CommandAndTargets,
    TargetsOnly,
}

pub(crate) struct Inputs<'a> {
    pub(crate) tests:    TestOptions<'a>,
    pub(crate) doc_jobs: NonZeroUsize,
}

pub(crate) struct TestOptions<'a> {
    pub(crate) gpu_filter:   &'a str,
    pub(crate) platform:     Platform,
    pub(crate) dev_features: DevFeatureUse,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CommandPlan {
    Complete(Vec<CargoCommand>),
    Lint(LintPlan),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum EnvironmentChange {
    Set(String, String),
    Remove(String),
    Artifact(String),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CargoCommand {
    pub(super) program:  &'static str,
    pub(super) args:     Vec<String>,
    pub(super) env:      Vec<EnvironmentChange>,
    pub(super) folder:   PathBuf,
    pub(super) binaries: Vec<PathBuf>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum CommandError {
    #[error("{PREFIX} example {name} not found in {scope}")]
    Example { name: String, scope: String },
    #[error("{PREFIX} {scope} has no {target}")]
    Build { scope: String, target: String },
    #[error("{PREFIX} package {0} not found in workspace")]
    Package(String),
}

impl CargoCommand {
    pub(crate) fn line(&self) -> String {
        let mut words = vec!["+".to_owned()];
        if self
            .env
            .iter()
            .any(|item| !matches!(item, EnvironmentChange::Artifact(_)))
        {
            words.push("env".into());
            for item in &self.env {
                if let EnvironmentChange::Remove(name) = item {
                    words.extend(["-u".into(), name.clone()]);
                }
            }
            for item in &self.env {
                if let EnvironmentChange::Set(name, value) = item {
                    words.push(format!("{name}={value}"));
                }
            }
        }
        words.push(self.program.into());
        words.extend_from_slice(&self.args);
        let mut line = words.join(" ");
        line.push('\n');
        line
    }

    pub(super) fn cargo(facts: &WorkspaceFacts, words: &[&str]) -> Self {
        Self::in_folder(CARGO, facts.metadata().workspace_root.as_std_path(), words)
    }

    pub(super) fn in_folder(program: &'static str, folder: &Path, words: &[&str]) -> Self {
        Self {
            program,
            args: words.iter().copied().map(String::from).collect(),
            folder: folder.to_owned(),
            env: Vec::new(),
            binaries: Vec::new(),
        }
    }

    pub(super) fn add(&mut self, words: &[&str]) {
        self.args.extend(words.iter().copied().map(String::from));
    }
    pub(super) fn features(&mut self, names: &[String]) {
        if !names.is_empty() {
            self.add(&["--features", &names.join(",")]);
        }
    }

    pub(super) fn private_jobs(&mut self, jobs: NonZeroUsize) {
        self.add(&["--jobs", &jobs.to_string()]);
        self.env.extend(
            ["CARGO_MAKEFLAGS", "MAKEFLAGS", "MFLAGS"]
                .map(|key| EnvironmentChange::Remove(key.into())),
        );
    }
}

pub(super) fn check(facts: &WorkspaceFacts, mode: FailureMode, names: &[String]) -> CargoCommand {
    let mut command = CargoCommand::cargo(facts, &["check", "--workspace", "--all-targets"]);
    if mode == FailureMode::KeepGoing {
        command.args.push("--keep-going".into());
    }
    command.features(names);
    command
}

pub(super) fn commands(
    command: &Command,
    facts: &WorkspaceFacts,
    dev: &DevTable,
    inputs: &Inputs<'_>,
) -> Result<CommandPlan, CommandError> {
    let single = match command {
        Command::Check(step) => check(
            facts,
            step.failure,
            FeatureSelection::new(
                FeatureScope::from(&step.scope),
                &step.features,
                Vec::new(),
                &dev.features,
            )
            .with_dev(),
        ),
        Command::Build(step) => build::build(step, facts, dev)?,
        Command::Example(step) => build::example(step, facts, dev)?,
        Command::Lint(step) => return Ok(CommandPlan::Lint(LintPlan::new(step, facts))),
        Command::Doc(step) => {
            let mut doc = CargoCommand::cargo(facts, &["doc", "--no-deps"]);
            doc.private_jobs(inputs.doc_jobs);
            doc.env.push(EnvironmentChange::Set(
                "RUSTDOCFLAGS".into(),
                "-D warnings".into(),
            ));
            doc.args.push("--workspace".into());
            doc.features(
                FeatureSelection::new(
                    FeatureScope::from(&step.scope),
                    &step.features,
                    Vec::new(),
                    &dev.features,
                )
                .with_dev(),
            );
            doc
        },
        Command::Test(step) => {
            return nextest::test(step, facts, dev, &inputs.tests).map(CommandPlan::Complete);
        },
        Command::Final(step) => {
            return Ok(CommandPlan::Complete(nextest::final_step(
                step,
                facts,
                dev,
                &inputs.tests,
            )));
        },
    };
    Ok(CommandPlan::Complete(vec![single]))
}
