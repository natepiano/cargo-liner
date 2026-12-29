//! Git operations that only the integration tests use.

mod history;
mod output;

pub use history::remove_loose_object;
