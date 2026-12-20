//! Keep the first occurrence of each path in a footprint.

use std::collections::HashSet;

#[derive(Default)]
pub(super) struct FootprintPaths {
    pub(super) paths: Vec<String>,
    seen:             HashSet<String>,
}

impl FootprintPaths {
    pub(super) fn add(&mut self, path: &str) {
        if self.seen.insert(path.to_owned()) {
            self.paths.push(path.to_owned());
        }
    }
}
