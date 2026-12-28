#![expect(
    dead_code,
    reason = "Each integration target uses part of the fixture and Git APIs."
)]
#![expect(
    unused_imports,
    reason = "Each integration target uses part of the fixture exports."
)]

pub(crate) mod fixtures;

#[path = "../../src/git"]
pub(crate) mod git {
    mod child;
    mod spawn_lock;

    mod constants {
        use std::time::Duration;

        include!("../../src/git/constants/child.rs");
    }

    #[path = "../../tests/support/fixtures/command_deadline.rs"]
    mod fixture_commands;

    pub(crate) use fixture_commands::ChildDeadlineExt;
    pub(crate) use fixture_commands::CommandDeadlineExt;
    pub(crate) use fixture_commands::SpawnContention;
    pub(crate) use fixture_commands::TestProcessGroup;
    pub(crate) use fixture_commands::command_output;
    pub(crate) use fixture_commands::fixture_output_with_deadline;
    pub(crate) use fixture_commands::observe_spawn_contention;
    pub(crate) use fixture_commands::with_spawn_lock;
}
