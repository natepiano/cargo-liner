//! Shared contrast checks, and `StdinEchoExecutable` for process census tests.

#[cfg(any(test, feature = "contrast-test"))]
pub(crate) mod contrast;
#[cfg(feature = "census-test")]
mod stdin_echo_executable;

#[cfg(feature = "census-test")]
pub use stdin_echo_executable::StdinEchoExecutable;
