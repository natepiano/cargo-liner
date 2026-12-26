// cargo library target kinds
/// The Cargo target kinds of a library that source code can name.
pub(super) const CARGO_LIBRARY_TARGET_KINDS: [&str; 4] =
    [CARGO_TARGET_KIND_LIB, "rlib", "dylib", "proc-macro"];

// `CARGO_TARGET_KIND_BENCH` through `CARGO_TARGET_KIND_TEST` identify Cargo target kinds.
pub(crate) const CARGO_TARGET_KIND_BENCH: &str = "bench";
pub(crate) const CARGO_TARGET_KIND_BIN: &str = "bin";
pub(crate) const CARGO_TARGET_KIND_EXAMPLE: &str = "example";
pub(crate) const CARGO_TARGET_KIND_LIB: &str = "lib";
#[cfg(test)]
pub(crate) const CARGO_TARGET_KIND_MAIN: &str = "main";
pub(crate) const CARGO_TARGET_KIND_TEST: &str = "test";
