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
mod git {
    mod child;
    mod spawn_lock;

    mod constants {
        use std::time::Duration;

        include!("../../src/git/constants/child.rs");
    }

    #[path = "../../tests/support/fixtures/command_deadline.rs"]
    pub(super) mod fixture_commands;

    use fixture_commands::with_spawn_lock;
}
