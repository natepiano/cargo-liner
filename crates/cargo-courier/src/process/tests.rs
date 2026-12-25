use std::env;
use std::fs;
use std::os::unix;
use std::os::unix::net::UnixStream;
use std::process;
use std::process::Command;
use std::process::Stdio;

use rustix::process::WaitId;
use rustix::process::WaitIdOptions;
use rustix::process::waitid;

use super::Liveness;
use super::Pid;
use super::ProcessError;
use super::ProcessStart;
use super::executable;
use super::liveness;
use super::parent;
use super::peer;
use super::process_start;
use crate::bounded::fixture;

fn own_pid() -> Pid { Pid::from(process::id()) }

#[test]
fn the_record_of_a_process_is_stable_and_correct() {
    let mut budget = fixture::budget(1_048_576);
    let pid = own_pid();
    let start = process_start(pid, &mut budget).unwrap();
    assert_eq!(process_start(pid, &mut budget).unwrap(), start);
    assert_eq!(liveness(pid, &start, &mut budget).unwrap(), Liveness::Alive);
    assert_eq!(
        parent(pid, &mut budget).unwrap(),
        Pid::from(unix::process::parent_id())
    );
    assert_eq!(
        fs::canonicalize(executable(pid).unwrap()).unwrap(),
        fs::canonicalize(env::current_exe().unwrap()).unwrap()
    );
}

#[test]
fn another_start_is_another_process() {
    let mut budget = fixture::budget(1_048_576);
    let other = ProcessStart("another start".to_owned());
    assert_eq!(
        liveness(own_pid(), &other, &mut budget).unwrap(),
        Liveness::Replaced
    );
}

#[test]
fn a_process_of_another_user_is_another_process() {
    let mut budget = fixture::budget(1_048_576);
    let start = ProcessStart("another start".to_owned());
    // PID 1 belongs to the system. Linux gives its record, and macOS refuses it.
    assert_eq!(
        liveness(Pid(1), &start, &mut budget).unwrap(),
        Liveness::Replaced
    );
}

#[test]
fn a_used_budget_proves_nothing_about_a_process() {
    let mut full = fixture::budget(1_048_576);
    let start = process_start(own_pid(), &mut full).unwrap();
    assert!(full.reads.used() > 0);

    let mut empty = fixture::budget(0);
    for result in [
        liveness(own_pid(), &start, &mut empty).map(drop),
        parent(own_pid(), &mut empty).map(drop),
    ] {
        assert!(
            matches!(result, Err(ProcessError::Budget { .. })),
            "{result:?}"
        );
    }
}

#[test]
fn an_exited_child_is_gone() {
    let mut budget = fixture::budget(1_048_576);
    // `cat` runs until its input closes.
    let mut child = Command::new("cat").stdin(Stdio::piped()).spawn().unwrap();
    let pid = Pid::from(child.id());
    let start = process_start(pid, &mut budget).unwrap();
    assert_eq!(liveness(pid, &start, &mut budget).unwrap(), Liveness::Alive);
    assert_eq!(parent(pid, &mut budget).unwrap(), own_pid());

    drop(child.stdin.take());
    // The child exited, and this process did not collect its status yet.
    waitid(
        WaitId::Pid(rustix::process::Pid::from_child(&child)),
        WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
    )
    .unwrap();
    assert_eq!(liveness(pid, &start, &mut budget).unwrap(), Liveness::Gone);

    child.wait().unwrap();
    assert_eq!(liveness(pid, &start, &mut budget).unwrap(), Liveness::Gone);
    assert!(matches!(executable(pid), Err(ProcessError::Gone(gone)) if gone == pid));
}

#[test]
fn the_peer_of_a_socket_pair_is_this_process() {
    let (socket, _other) = UnixStream::pair().unwrap();
    assert_eq!(peer(&socket).unwrap(), own_pid());
}

#[cfg(target_os = "macos")]
#[test]
fn the_start_is_the_text_of_ps() {
    let mut budget = fixture::budget(1_048_576);
    let output = Command::new("ps")
        .args(["-o", "lstart=", "-p", &process::id().to_string()])
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        process_start(own_pid(), &mut budget).unwrap(),
        ProcessStart(text.trim().to_owned())
    );
}
