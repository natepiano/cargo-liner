mod error;
mod hash;
mod key;
mod saved;
mod tests;
mod tools;
mod tree;

use std::collections::BTreeMap;

type Environment = BTreeMap<String, String>;
