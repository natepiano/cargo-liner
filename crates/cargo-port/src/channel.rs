//! Crate-wide channel seam.
//!
//! Re-exports `crossbeam-channel` under stable names so the render loop
//! can `Select` over heterogeneous receivers (input, background, CI
//! fetch, clean, example, CPU samples) and block until one is ready —
//! see `crate::tui::terminal`.
//!
//! Every channel that reaches the render-loop `Select` flows through
//! this module: swap a site's `use std::sync::mpsc::X` for
//! `use crate::channel::X` (the type names are identical) and
//! `mpsc::channel()` for [`unbounded`].
//!
//! The lint supervisor and trigger channels in `src/lint/runtime/supervisor.rs`
//! and the watcher's notify, disk-done and git-done channels in `src/watcher/`
//! never reach the render loop. They deliberately stay on `std::sync::mpsc`.
//! Modules that also use this module import `StdSender`, `StdReceiver` or both
//! as needed. The std types show that these channels are not `Select` sources.

pub(crate) use crossbeam_channel::Receiver;
pub(crate) use crossbeam_channel::RecvTimeoutError;
pub(crate) use crossbeam_channel::Select;
pub(crate) use crossbeam_channel::SendError;
pub(crate) use crossbeam_channel::Sender;
pub(crate) use crossbeam_channel::TryRecvError;
pub(crate) use crossbeam_channel::unbounded;
