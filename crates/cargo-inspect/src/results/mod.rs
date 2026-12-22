mod error;
mod hash;
mod key;
mod saved;
mod session;
mod tests;
mod tools;
mod tree;
mod watch;
mod watch_tests;

use std::collections::BTreeMap;

pub(crate) use tools::LintTool;

type Environment = BTreeMap<String, String>;
