//! Project and select approved decision work.

mod evidence;
mod selection;

pub(super) use self::selection::DecisionLoop;
pub(super) use self::selection::DecisionProjection;
pub(super) use self::selection::DecisionSelection;
pub(super) use self::selection::DecisionWork;
pub(super) use self::selection::QueuedEditPaths;
pub(super) use self::selection::RenumberAfterClose;
