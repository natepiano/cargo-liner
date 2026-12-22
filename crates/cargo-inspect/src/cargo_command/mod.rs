mod build;
mod command;
mod features;
mod lint;
mod nextest;
#[cfg(test)]
mod tests;

pub(crate) use command::CargoCommand;
pub(crate) use command::CommandError;
pub(crate) use command::CommandPlan;
pub(crate) use command::EnvironmentChange;
pub(crate) use command::Inputs;
pub(crate) use command::TestOptions;
pub(crate) use command::TestPlacement;
pub(crate) use lint::LintPlan;
pub(crate) use lint::WorkingTree;

use crate::call::Command;
use crate::workspace::DevTable;
use crate::workspace::WorkspaceFacts;

pub(crate) fn commands(
    command: &Command,
    facts: &WorkspaceFacts,
    dev: &DevTable,
    inputs: &Inputs<'_>,
) -> Result<CommandPlan, CommandError> {
    command::commands(command, facts, dev, inputs)
}
