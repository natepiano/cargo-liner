#![expect(
    dead_code,
    reason = "Each root compiles unused fixture methods and Git child helpers."
)]

use std::path::Path;
use std::path::PathBuf;

#[cfg(debug_assertions)]
use serde_json::Value;

#[cfg(debug_assertions)]
#[track_caller]
pub(crate) fn assert_passes(record: &Value, expected: &[&str]) {
    assert_eq!(
        record["passes"].as_array().map(Vec::len),
        Some(expected.len()),
        "{record}"
    );
    for (index, reason) in expected.iter().enumerate() {
        let pass = &record["passes"][index];
        assert_eq!(pass["reason"], *reason, "{record}");
        assert!(pass["ms"].is_u64(), "{record}");
    }
}

pub(crate) fn bash_baseline(root: &Path) -> std::io::Result<PathBuf> {
    let id = std::fs::read_to_string(root.join(".git/cargo-berth-worktree-id"))?;
    Ok(root
        .join(".git/cargo-berth/main-worktree")
        .join(format!("bash-{}.json", id.trim())))
}

#[expect(unused_imports, reason = "Each root uses only some fixture exports.")]
pub(crate) mod fixtures;

#[path = "../../src/git"]
pub(crate) mod git {
    mod child;
    mod spawn_lock;
    mod timing;

    mod constants {
        use std::time::Duration;

        include!("../../src/git/constants/child.rs");
    }

    #[path = "../../tests/support/fixtures/command_deadline.rs"]
    mod fixture_commands;
    #[path = "../../tests/support/fixtures/spawn_observation.rs"]
    mod spawn_observation;
    #[path = "../../tests/support/fixtures/test_process_group.rs"]
    mod test_process_group;

    use std::io;
    use std::process::Child;
    use std::process::Output;
    use std::time::Duration;

    pub(crate) use fixture_commands::ChildDeadlineExt;
    pub(crate) use fixture_commands::CommandDeadlineExt;
    pub(crate) use fixture_commands::command_output;
    pub(crate) use spawn_observation::with_spawn_lock;
    pub(crate) use test_process_group::TestProcessGroup;

    use crate::fixtures::FixtureCommand;

    /// Capture a fixture whose full setup needs a caller-selected deadline.
    ///
    /// # Errors
    /// Returns a spawn error, a named timeout, or a pipe error.
    pub(crate) fn fixture_output_with_deadline(
        command: &mut FixtureCommand,
        deadline: Duration,
    ) -> io::Result<Output> {
        child::command_output(command.command_mut(), deadline)
    }

    impl TestProcessGroup {
        /// Access the owned child to supply a hook payload or inspect readiness.
        pub(crate) const fn child_mut(&mut self) -> &mut Child { self.process.child_mut() }

        /// Collect output after the test continues its shim, ending remaining descendants.
        ///
        /// # Errors
        /// Returns a named timeout or an I/O error when the child or its pipes fail.
        pub(crate) fn wait_with_output(self) -> io::Result<Output> { self.output_with_input(&[]) }
    }
}
