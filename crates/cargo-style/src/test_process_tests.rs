use std::error::Error;
use std::fs;
use std::fs::File;
use std::io;
use std::io::ErrorKind;
use std::io::Read as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use nix::errno::Errno;
use nix::libc::O_NONBLOCK;
use nix::sys::wait::WaitPidFlag;
use nix::sys::wait::waitpid;
use nix::unistd::Pid;

use crate::test_process;
use crate::test_process::POLL_INTERVAL;
use crate::test_process::TestProcess;

const INPUT_SIZE: usize = 1024 * 1024;
const CLEANUP_LIMIT: Duration = Duration::from_secs(2);

enum FifoRead {
    Byte(u8),
    Pending,
    NoWriter,
}

fn read_event(events: &mut File) -> io::Result<FifoRead> {
    let mut byte = [0];
    loop {
        match events.read(&mut byte) {
            Ok(0) => return Ok(FifoRead::NoWriter),
            Ok(_) => return Ok(FifoRead::Byte(byte[0])),
            Err(error) if error.kind() == ErrorKind::Interrupted => {},
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                return Ok(FifoRead::Pending);
            },
            Err(error) => return Err(error),
        }
    }
}

fn start_group(directory: &Path, leader_action: &str) -> io::Result<(TestProcess, File)> {
    let path = directory.join("events");
    let result = test_process::output(Command::new("mkfifo").arg(&path))?;
    assert!(result.status.success(), "mkfifo failed: {result:?}");

    let mut events = File::options()
        .read(true)
        .custom_flags(O_NONBLOCK)
        .open(&path)?;
    // The leader writes s after the fork. Only a surviving descendant writes x.
    let script =
        format!(r#"exec 3>"$1"; (sleep 30; printf x >&3) & printf s >&3; {leader_action}"#);
    let mut child = TestProcess::start(
        Command::new("/bin/sh")
            .current_dir(directory)
            .args(["-c", &script, "sh"])
            .arg(&path),
    )?;
    let event = loop {
        // Before the first writer opens the FIFO, a read also returns zero.
        let event = read_event(&mut events)?;
        if matches!(event, FifoRead::Byte(_)) {
            break event;
        }
        if child.has_exited()? {
            // The leader could have written s between the read and the exit check.
            break read_event(&mut events)?;
        }
        thread::sleep(POLL_INTERVAL);
    };
    let FifoRead::Byte(ready) = event else {
        let result = child.wait_with_output()?;
        return Err(io::Error::other(format!(
            "The leader exited before it wrote s ({}): {}",
            result.status,
            String::from_utf8_lossy(&result.stderr)
        )));
    };
    assert_eq!(ready, b's');
    Ok((child, events))
}

fn assert_group_stopped(mut events: File, action: &str) -> io::Result<()> {
    // EOF requires every writer to close its copy of the FIFO.
    let event = loop {
        match read_event(&mut events)? {
            FifoRead::Pending => thread::sleep(POLL_INTERVAL),
            event => break event,
        }
    };
    assert!(
        matches!(event, FifoRead::NoWriter),
        "The descendant survived. {action} should have stopped the group."
    );
    Ok(())
}

#[test]
fn output_within_uses_the_supplied_limit() -> Result<(), Box<dyn Error>> {
    let mut command = Command::new("sleep");
    command.arg("30");
    let Err(error) = test_process::output_within(&mut command, Duration::from_millis(150)) else {
        return Err("sleep finished without a timeout".into());
    };
    assert_eq!(error.kind(), ErrorKind::TimedOut);
    let message = error.to_string();
    assert!(message.contains("sleep"), "{message}");
    assert!(message.contains("150ms"), "{message}");
    Ok(())
}

#[test]
fn timeout_names_the_program_and_stops_the_group() -> Result<(), Box<dyn Error>> {
    let directory = test_process::private_directory("cargo-style-timeout-");
    let (child, events) = start_group(directory.path(), "wait")?;
    let result = child.collect(Duration::from_millis(150));
    assert_group_stopped(events, "The timeout")?;
    let Err(error) = result else {
        return Err("The command exceeded its limit without an error".into());
    };
    assert_eq!(error.kind(), ErrorKind::TimedOut);
    assert!(error.to_string().contains("/bin/sh"), "{error}");
    Ok(())
}

#[test]
fn a_descendant_with_open_output_cannot_delay_collection() -> Result<(), Box<dyn Error>> {
    let directory = test_process::private_directory("cargo-style-collection-");
    let (child, events) = start_group(directory.path(), "printf out; printf done >&2")?;
    let result = child.wait_with_output();
    assert_group_stopped(events, "Output collection")?;
    let result = result?;
    assert!(result.status.success());
    assert_eq!(result.stdout, b"out");
    assert_eq!(result.stderr, b"done");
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
    let (child, events) = start_group(directory.path(), "wait")?;
    let leader = Pid::from_raw(child.id().try_into()?);
    drop(child);
    assert_eq!(
        waitpid(leader, Some(WaitPidFlag::WNOHANG)),
        Err(Errno::ECHILD)
    );
    assert_group_stopped(events, "Drop")?;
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
    assert!(matches!(fs::metadata(path), Err(error) if error.kind() == ErrorKind::NotFound));
    Ok(())
}
