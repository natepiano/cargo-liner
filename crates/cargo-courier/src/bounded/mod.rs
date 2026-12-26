//! Reads with a fixed limit that debit the `Budget` of an attempt.

mod capped_read;
mod constants;
pub(crate) mod file_tail;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod file_tail_tests;
#[cfg(test)]
pub(crate) mod fixture;
mod frame;
pub(crate) mod json_shape;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod json_shape_tests;

pub(crate) use self::capped_read::CountedReadError;
pub(crate) use self::capped_read::CountedReader;
pub(crate) use self::capped_read::ReadError;
pub(crate) use self::capped_read::count_read;
pub(crate) use self::capped_read::counted_reads;
pub(crate) use self::capped_read::read_capped;
pub(crate) use self::capped_read::read_start;
pub(crate) use self::frame::check_length;
