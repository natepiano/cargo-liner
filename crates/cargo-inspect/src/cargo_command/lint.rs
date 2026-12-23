use std::num::NonZeroUsize;
use std::path::Path;
use std::path::PathBuf;

use super::CargoCommand;
use super::EnvironmentChange;
use super::WorkspaceFacts;
use crate::call::Lint;
use crate::call::LintMode;
use crate::call::Package;
use crate::call::Scope;
use crate::constants::CARGO;
use crate::constants::TAPLO;

pub(crate) struct WorkingTree<'a> {
    pub(super) git_root:        &'a Path,
    pub(super) tracked_toml:    &'a [&'a str],
    pub(super) changed_members: &'a [Package],
}

#[derive(Debug, PartialEq, Eq)]
enum FormatScope {
    All,
    ChangedAnd(String),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct LintPlan {
    root:  PathBuf,
    mode:  LintMode,
    scope: FormatScope,
}

impl LintPlan {
    pub(super) fn new(step: &Lint, facts: &WorkspaceFacts) -> Self {
        let scope = match &step.scope {
            Scope::Workspace => FormatScope::All,
            Scope::Package(name) => FormatScope::ChangedAnd(name.as_ref().into()),
        };
        Self {
            root: facts.metadata().workspace_root.as_std_path().into(),
            mode: step.mode,
            scope,
        }
    }

    pub(crate) fn mend(&self) -> CargoCommand {
        let mut mend =
            CargoCommand::in_folder(CARGO, &self.root, &["mend", "--all-targets", "--workspace"]);
        if self.mode == LintMode::RepairAndJudge {
            mend.args.push("--fix".into());
        }
        mend.args.push("--fail-on-warn".into());
        mend.env.push(EnvironmentChange::Set(
            "RUSTC_WRAPPER".into(),
            String::new(),
        ));
        mend
    }

    pub(crate) fn judge(&self, tree: &WorkingTree<'_>) -> Vec<CargoCommand> {
        let mut commands = vec![self.format_command(tree)];
        if !tree.tracked_toml.is_empty() {
            let mut taplo =
                CargoCommand::in_folder(TAPLO, tree.git_root, &["fmt", "--check", "--"]);
            taplo
                .args
                .extend(tree.tracked_toml.iter().map(|path| literal(path)));
            commands.push(taplo);
        }
        commands.push(self.judgment());
        commands
    }

    pub(crate) fn repair(
        &self,
        tree: &WorkingTree<'_>,
        clippy_fix_jobs: NonZeroUsize,
    ) -> Vec<CargoCommand> {
        if self.mode == LintMode::JudgeOnly {
            return Vec::new();
        }
        let mut fix = CargoCommand::in_folder(CARGO, &self.root, &["clippy"]);
        fix.private_jobs(clippy_fix_jobs);
        fix.add(&["--fix", "--allow-dirty", "--allow-staged", "--allow-no-vcs"]);
        self.clippy_scope(&mut fix);
        vec![fix, self.format_command(tree), self.judgment()]
    }

    fn format_command(&self, tree: &WorkingTree<'_>) -> CargoCommand {
        let mut fmt = CargoCommand::in_folder(CARGO, &self.root, &["+nightly", "fmt"]);
        match (self.mode, &self.scope) {
            (LintMode::JudgeOnly, _) => fmt.add(&["--all", "--check"]),
            (LintMode::RepairAndJudge, FormatScope::All) => fmt.add(&["--all"]),
            (LintMode::RepairAndJudge, FormatScope::ChangedAnd(package)) => {
                fmt.add(&["-p", package]);
                for member in tree.changed_members {
                    let name = member.as_ref();
                    if name != package {
                        fmt.add(&["-p", name]);
                    }
                }
            },
        }
        fmt
    }

    fn clippy_scope(&self, command: &mut CargoCommand) {
        command.add(&["--workspace", "--all-targets", "--all-features"]);
        if self.mode == LintMode::RepairAndJudge {
            command.args.push("--keep-going".into());
        }
        command.add(&["--", "-D", "warnings"]);
    }

    fn judgment(&self) -> CargoCommand {
        let mut command = CargoCommand::in_folder(CARGO, &self.root, &["clippy"]);
        self.clippy_scope(&mut command);
        command
    }
}

fn literal(path: &str) -> String {
    let mut pattern = String::new();
    for c in path.chars() {
        if matches!(c, '[' | ']' | '*' | '?') {
            pattern.extend(['[', c, ']']);
        } else {
            pattern.push(c);
        }
    }
    pattern
}
