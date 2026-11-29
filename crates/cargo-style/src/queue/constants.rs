//! Limits for queue tickets.

// listed tickets
pub(super) const LISTED_SITE_LIMIT: usize = 150;

// read tickets
pub(super) const READ_FILE_FLOOR: usize = 10;
pub(super) const READ_FILE_LIMIT: usize = 25;
pub(super) const READ_LINE_LIMIT: usize = 5000;

// structure tickets
pub(super) const STRUCTURE_FILE_FLOOR: usize = 5;
pub(super) const STRUCTURE_FILE_LIMIT: usize = 6;
pub(super) const STRUCTURE_LINE_LIMIT: usize = 3000;
