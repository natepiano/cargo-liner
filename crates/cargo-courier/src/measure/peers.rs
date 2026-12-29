//! The fixtures of the tests that the scenarios also use.

#[path = "../../tests/support/claude_peers.rs"]
mod claude_peers;
#[path = "../../tests/support/claude_recording.rs"]
mod claude_recording;
#[path = "../../tests/support/codex_server.rs"]
mod codex_server;
#[path = "../../tests/support/live_process.rs"]
mod live_process;
#[path = "../../tests/support/machine.rs"]
mod machine;
#[path = "../../tests/support/request.rs"]
mod request;
#[path = "../../tests/support/running_command.rs"]
mod running_command;

use std::io;

pub(super) use claude_peers::ClaudePeers;
pub(super) use claude_peers::Scene;
pub(super) use claude_recording::Recording;
pub(super) use codex_server::Behavior;
pub(super) use codex_server::CodexServer;
pub(super) use codex_server::QUEUE_ADD;
pub(super) use codex_server::append_input;
pub(super) use live_process::poll;
pub(super) use machine::BUILDER;
pub(super) use machine::Folders;
pub(super) use machine::Machine;
use machine::SYSTEMCTL;
use machine::SYSTEMD_RUN;
pub(super) use machine::THERE;
pub(super) use request::Request;
pub(super) use request::checksum;
pub(super) use request::reply;
pub(super) use running_command::output_during;

#[cfg(all(debug_assertions, not(test)))]
use crate::budget::TestClock;
use crate::constants::MEASURE_FILE;

#[cfg(all(debug_assertions, not(test)))]
pub(super) fn testing() -> bool { matches!(TestClock::selected(), TestClock::Measure) }

/// Makes each timer program of `machine` run `script` before its usual answer. The program also
/// adds a line to the count file of the command that starts it, as a command of the program does.
/// So the lines give the number of processes.
pub(super) fn add_timer_programs(machine: &Machine, script: &str) -> io::Result<()> {
    #[cfg(all(debug_assertions, not(test)))]
    let check = if testing() {
        "[ \"$COURIER_TEST_CLOCK\" = still-no-flush ] || exit 1\n"
    } else {
        ""
    };
    #[cfg(any(test, not(debug_assertions)))]
    let check = "";
    for name in [SYSTEMCTL, SYSTEMD_RUN] {
        let answers = machine::answers(name, "");
        machine.add_program(
            name,
            &format!("{check}echo \"$$ 0\" >> \"${MEASURE_FILE}\"\n{script}{answers}"),
        )?;
    }
    Ok(())
}
