mod build;
mod command;
mod features;
mod lint;
mod nextest;
#[cfg(test)]
mod tests;

pub(crate) use build::build;
pub(crate) use build::example;
pub(crate) use command::CargoCommand;
pub(crate) use command::CommandError;
pub(crate) use command::DevFeatureUse;
pub(crate) use command::EnvironmentChange;
pub(crate) use command::TestOptions;
pub(crate) use command::check;
pub(crate) use command::doc;
pub(crate) use lint::LintPlan;
pub(crate) use lint::WorkingTree;
pub(crate) use nextest::final_step;
pub(crate) use nextest::test;

use crate::workspace::DevTable;
use crate::workspace::WorkspaceFacts;
