use std::env;
use std::fs;
#[cfg(target_os = "linux")]
use std::io::Read;
#[cfg(target_os = "linux")]
use std::iter;
#[cfg(target_os = "linux")]
use std::ops::ControlFlow;
use std::os::unix;
#[cfg(target_os = "linux")]
use std::os::unix::fs::symlink;
use std::os::unix::net::UnixStream;
use std::process;
#[cfg(target_os = "linux")]
use std::process::Child;
use std::process::Command;
use std::process::Stdio;

use rustix::process::WaitId;
use rustix::process::WaitIdOptions;
use rustix::process::waitid;
#[cfg(target_os = "linux")]
use tempfile::TempDir;

use super::Liveness;
use super::Pid;
use super::ProcessError;
use super::ProcessStart;
#[cfg(target_os = "linux")]
use super::arguments;
#[cfg(target_os = "linux")]
use super::constants::ENVIRONMENT_CHUNK_BYTES;
use super::executable;
use super::liveness;
#[cfg(target_os = "linux")]
use super::named;
use super::parent;
use super::peer;
use super::process_start;
use super::require_own;
#[cfg(target_os = "linux")]
use super::visit_environment;
use crate::bounded::fixture;

#[cfg(target_os = "linux")]
const WORDS: [&str; 5] = ["-c", "echo; read -r line", "first", "", "last"];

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
    assert!(matches!(
        require_own(Pid(1)),
        Err(ProcessError::OtherUser(Pid(1)))
    ));
    require_own(own_pid()).unwrap();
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

#[cfg(target_os = "linux")]
fn ready_shell(command: &mut Command) -> Child {
    let mut child = command
        .args(WORDS)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // The shell can write only after the kernel sets the arguments and the environment.
    let mut ready = [0];
    child
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut ready)
        .unwrap();
    assert_eq!(ready, *b"\n");
    child
}

#[cfg(target_os = "linux")]
#[test]
fn a_program_is_found_by_its_name_with_its_arguments_and_variables() {
    let folder = TempDir::new().unwrap();
    // The system keeps only 15 bytes of the name.
    let name = format!("scan{}", process::id());
    let program = folder.path().join(&name);
    symlink("/bin/sh", &program).unwrap();
    let mut child = ready_shell(
        Command::new(&program)
            .env_clear()
            // This variable is larger than one part of the read, and it comes first.
            .env("LARGE", "x".repeat(2 * ENVIRONMENT_CHUNK_BYTES))
            .env("WANTED", "value"),
    );
    let pid = Pid::from(child.id());
    let budget = &mut fixture::budget(1_048_576);

    assert_eq!(named(&name, budget).unwrap(), [pid]);
    assert_eq!(named(&name[1..], budget).unwrap(), []);
    let found = arguments(pid, budget).unwrap();
    // The text ends with a zero byte, so its last part is empty.
    let expected = WORDS.into_iter().chain([""]).map(str::as_bytes);
    assert!(found[1..].iter().eq(expected), "{found:?}");
    let mut wanted = Vec::new();
    visit_environment(pid, budget, |variable| {
        if variable.starts_with(b"WANTED=") {
            wanted = variable.to_vec();
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    })
    .unwrap();
    assert_eq!(wanted, b"WANTED=value");

    drop(child.stdin.take());
    waitid(
        WaitId::Pid(rustix::process::Pid::from_child(&child)),
        WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
    )
    .unwrap();
    assert!(matches!(arguments(pid, budget), Err(ProcessError::Gone(gone)) if gone == pid));
    assert!(matches!(
        visit_environment(pid, budget, |_| ControlFlow::Continue(())),
        Err(ProcessError::Gone(gone)) if gone == pid
    ));

    child.wait().unwrap();
    assert_eq!(named(&name, budget).unwrap(), []);
    assert!(matches!(arguments(pid, budget), Err(ProcessError::Gone(_))));
}

#[cfg(target_os = "linux")]
#[test]
fn a_live_process_with_an_empty_environment_still_has_arguments() {
    let mut child = ready_shell(Command::new("/bin/sh").env_clear());
    let pid = Pid::from(child.id());
    let budget = &mut fixture::budget(1_048_576);
    let mut visits = 0;
    let result = visit_environment(pid, budget, |_| {
        visits += 1;
        ControlFlow::Continue(())
    });
    assert!(matches!(result, Err(ProcessError::Empty(empty)) if empty == pid));
    assert_eq!(visits, 0);
    let found = arguments(pid, budget).unwrap();
    let expected = iter::once("/bin/sh")
        .chain(WORDS)
        .chain([""])
        .map(str::as_bytes);
    assert!(found.iter().eq(expected), "{found:?}");
    child.wait().unwrap();
}
