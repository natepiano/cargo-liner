//! Share the result type across test modules.

use std::error::Error;

/// A fixture result with its original error.
pub(crate) type TestResult<T> = Result<T, Box<dyn Error>>;
