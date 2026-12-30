//! Engine-owned harness hook protocols.
//!
//! Every harness hook event the engine answers reads one raw JSON payload from
//! standard input, binds this process to the repository and harness session that
//! payload names, and publishes the response object the harness expects. The
//! pieces that are the same for every event live here; each verb's module holds
//! only the response fields and decisions that belong to its own event.

mod bash_observation;
mod constants;
mod context_notice;
pub(crate) mod post_tool_use;
pub(crate) mod pre_tool_use;
mod process_binding;
mod quiet_answer;
pub(crate) mod session_start;
mod state_digest;
mod told_record;

pub(crate) use bash_observation::BashWriteComparison;
pub(crate) use bash_observation::PriorBaseline;
pub(crate) use bash_observation::compare_bash_writes;
pub(crate) use bash_observation::mark_hooked;
pub(crate) use bash_observation::refresh_baseline;
pub(crate) use bash_observation::remove_baseline_paths;
pub(crate) use told_record::UntoldDetail;
pub(crate) use told_record::repository_lines;
pub(crate) use told_record::retain_untold_files;
pub(crate) use told_record::tell_repository_once;
