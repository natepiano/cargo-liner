use std::error::Error;
use std::fs;
use std::io;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use nix::errno::Errno;
use nix::sys::signal::kill;
use nix::sys::wait::WaitPidFlag;
use nix::sys::wait::waitpid;
use nix::unistd::Pid;

use crate::test_process;
use crate::test_process::TestProcess;

const INPUT_SIZE: usize = 1024 * 1024;
const CLEANUP_LIMIT: Duration = Duration::from_secs(2);
const WAIT_FOR_DESCENDANT: &str = "sleep 5 & echo $! > pid; wait";

fn descendant_pid(directory: &Path) -> Result<Pid, Box<dyn Error>> {
    let path = directory.join("pid");
    let start = Instant::now();
    loop {
        match fs::read_to_string(&path) {
            Ok(text) if text.ends_with('\n') => return Ok(Pid::from_raw(text.trim().parse()?)),
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
            _ => {},
        }
        assert!(start.elapsed() < Duration::from_secs(1), "Missing PID");
        thread::yield_now();
    }
}

fn assert_stopped(pid: Pid) -> io::Result<()> {
    let start = Instant::now();
    while kill(pid, None) != Err(Errno::ESRCH) {
        // A dead descendant can keep its PID until its new parent reaps it.
        let state =
            test_process::output(Command::new("ps").args(["-o", "stat=", "-p", &pid.to_string()]))?;
        if state.status.success() && state.stdout.trim_ascii_start().starts_with(b"Z") {
            return Ok(());
        }
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "PID {pid} still runs"
        );
    }
    Ok(())
}

#[test]
fn timeout_names_the_program_and_stops_the_group() -> Result<(), Box<dyn Error>> {
    let directory = test_process::private_directory("cargo-style-timeout-");
    let mut command = Command::new("/bin/sh");
    command
        .current_dir(directory.path())
        .args(["-c", WAIT_FOR_DESCENDANT]);
    let start = Instant::now();
    let Err(error) = test_process::output_within(&mut command, Duration::from_millis(150)) else {
        return Err("The command exceeded its limit without an error".into());
    };
    assert!(start.elapsed() < CLEANUP_LIMIT);
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(error.to_string().contains("/bin/sh"), "{error}");
    assert_stopped(descendant_pid(directory.path())?)?;
    Ok(())
}

#[test]
fn a_descendant_with_open_output_cannot_delay_collection() -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let result = test_process::output(
        Command::new("sh").args(["-c", "sleep 5 & echo $!; printf done >&2"]),
    )?;
    assert!(start.elapsed() < CLEANUP_LIMIT);
    assert!(result.status.success());
    assert_eq!(result.stderr, b"done");
    let pid = std::str::from_utf8(&result.stdout)?.trim().parse()?;
    assert_stopped(Pid::from_raw(pid))?;
    Ok(())
}

#[test]
fn large_input_reaches_both_output_streams() -> io::Result<()> {
    let input = vec![b'x'; INPUT_SIZE];
    let child = TestProcess::start(Command::new("sh").args(["-c", "tee /dev/stderr"]))?;
    let result = child.output_with_input(&input)?;
    assert!(result.status.success());
    assert!(result.stdout == input);
    assert!(result.stderr == input);
    Ok(())
}

#[test]
fn early_exit_preserves_the_result_with_unread_input() -> io::Result<()> {
    let mut child = TestProcess::start(Command::new("sh").args(["-c", "printf early; exit 7"]))?;
    let start = Instant::now();
    while !child.has_exited()? {
        assert!(start.elapsed() < CLEANUP_LIMIT, "The child did not end");
        thread::yield_now();
    }
    let result = child.output_with_input(&vec![b'x'; INPUT_SIZE])?;
    assert_eq!(result.status.code(), Some(7));
    assert_eq!(result.stdout, b"early");
    Ok(())
}

#[test]
fn two_children_keep_separate_output_when_collected_in_reverse() -> io::Result<()> {
    let first = TestProcess::start(&mut Command::new("cat"))?;
    let second = TestProcess::start(&mut Command::new("cat"))?;
    assert_ne!(first.id(), second.id());
    assert_eq!(second.output_with_input(b"second")?.stdout, b"second");
    assert_eq!(first.output_with_input(b"first")?.stdout, b"first");
    Ok(())
}

#[test]
fn drop_stops_the_group_and_reaps_the_child() -> Result<(), Box<dyn Error>> {
    let directory = test_process::private_directory("cargo-style-drop-");
    let mut command = Command::new("sh");
    command
        .current_dir(directory.path())
        .args(["-c", WAIT_FOR_DESCENDANT]);
    let child = TestProcess::start(&mut command)?;
    let leader = Pid::from_raw(child.id().try_into()?);
    let descendant = descendant_pid(directory.path())?;
    let start = Instant::now();
    drop(child);
    assert!(start.elapsed() < CLEANUP_LIMIT);
    assert_eq!(
        waitpid(leader, Some(WaitPidFlag::WNOHANG)),
        Err(Errno::ECHILD)
    );
    assert_stopped(descendant)?;
    Ok(())
}

#[test]
fn private_directory_restricts_access_and_removes_contents_on_drop() -> io::Result<()> {
    let directory = test_process::private_directory("cargo-style-private-");
    let path = directory.path().to_owned();
    assert_eq!(
        path.parent(),
        Some(std::env::temp_dir().canonicalize()?.as_path())
    );
    assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o7777, 0o700);
    fs::write(path.join("child"), b"private")?;
    drop(directory);
    assert!(matches!(fs::metadata(path), Err(error) if error.kind() == io::ErrorKind::NotFound));
    Ok(())
}
