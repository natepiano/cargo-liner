// The unit-test build compiles `child.rs` through this file. The integration tests compile
// `child.rs` directly, so these tests do not register there.
include!("child.rs");

mod tests {
    use std::error::Error;
    use std::io;
    use std::io::ErrorKind;
    use std::io::Read as _;
    use std::path::Path;
    use std::process::Child;
    use std::process::Command;
    use std::process::ExitStatus;
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::sync::mpsc::RecvTimeoutError;
    use std::thread;
    use std::time::Duration;
    use std::time::Instant;

    use rustix::process;
    use rustix::process::Pid;
    use rustix::process::Signal;
    use rustix::process::WaitId;
    use rustix::process::WaitIdOptions;
    use serde_json::json;
    use serde_json::to_value;

    use super::CHILD_EXIT;
    use super::ChildDeadline;
    use super::ChildProcess;
    use super::DRAINS_AFTER_CLEANUP;
    use super::DrainScheduling;
    use super::NEXT_DRAIN;
    use super::timing::FinishedGit;
    use super::timing::GitWork;
    use super::with_spawn_lock;
    use crate::git::constants::GIT_CAT_FILE_COMMAND;
    use crate::git::constants::GIT_COMMAND_DEADLINE;
    use crate::git::constants::GIT_CONFIG_COMMAND;
    use crate::git::constants::GIT_LOG_COMMAND;
    use crate::git::constants::GIT_MERGE_TREE_COMMAND;
    use crate::git::constants::GIT_UPDATE_REF_COMMAND;
    use crate::git::protocol::LineExchange;

    type ExitWait = fn(&mut Child, Duration) -> io::Result<ExitStatus>;

    /// The wait that the platform selects, then the wait without a process descriptor.
    const EXIT_WAITS: [ExitWait; 2] = [
        |child, duration| super::wait_for_exit(child, "test child", duration),
        |child, duration| {
            let deadline = ChildDeadline::new("test child", CHILD_EXIT, duration);
            super::wait_with_checks(child, &deadline)
        },
    ];
    /// A wait that is still open after this time has lost its deadline.
    const KILL_LIMIT: Duration = Duration::from_secs(5);
    const STOPPED_CHILD_DEADLINE: Duration = Duration::from_millis(50);

    fn spawn_script(script: &str) -> io::Result<ChildProcess> {
        spawn_script_in(Path::new("."), script)
    }

    fn spawn_script_in(directory: &Path, script: &str) -> io::Result<ChildProcess> {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", script])
            .current_dir(directory)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        with_spawn_lock(|| ChildProcess::spawn(&mut command))?
    }

    /// Kill the child if `wait` does not return, so that a fault fails the test and does not
    /// hang it. The drop of `ChildProcess` ends and reaps a child that is still there.
    fn with_kill_limit<T>(
        process: &mut ChildProcess,
        wait: impl FnOnce(&mut Child) -> io::Result<T>,
    ) -> io::Result<T> {
        let group = process.child.id();
        let (finished, receiver) = mpsc::channel::<()>();
        let guard = thread::spawn(move || {
            if matches!(
                receiver.recv_timeout(KILL_LIMIT),
                Err(RecvTimeoutError::Timeout)
            ) {
                super::signal_group(group, Signal::KILL);
            }
        });
        let result = wait(&mut process.child);
        drop(finished);
        let _ = guard.join();
        result
    }

    /// Return when the child is stopped. Use it inside `with_kill_limit`.
    fn wait_until_stopped(child: &Child) -> io::Result<()> {
        let status = process::waitid(
            WaitId::Pid(Pid::from_child(child)),
            WaitIdOptions::STOPPED | WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
        )?
        .ok_or_else(|| io::Error::other("the child must have a status"))?;
        if status.stopped() {
            Ok(())
        } else {
            Err(io::Error::other("the child must stop before the wait"))
        }
    }

    /// Give `wait_with_descriptor` a descriptor that never becomes readable, because its writer
    /// stays open.
    #[cfg(target_os = "linux")]
    fn wait_with_delayed_notification(
        child: &mut Child,
        deadline: &ChildDeadline,
    ) -> io::Result<ExitStatus> {
        let (reader, writer) = io::pipe()?;
        let result = super::wait_with_descriptor(child, &reader.into(), deadline);
        drop(writer);
        result
    }

    /// Only Linux has `wait_with_descriptor`. The other systems use `wait_with_checks`.
    #[cfg(not(target_os = "linux"))]
    fn wait_with_delayed_notification(
        child: &mut Child,
        deadline: &ChildDeadline,
    ) -> io::Result<ExitStatus> {
        super::wait_with_checks(child, deadline)
    }

    #[derive(Clone, Copy)]
    enum OutputWorkload {
        ClosedDescendant,
        BufferedStreams,
        ContinuousStdout,
    }

    #[test]
    fn a_late_child_can_remove_its_lock_file() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let lock = directory.path().join("main.lock");
        let mut command = Command::new("/bin/sh");
        command
            .args([
                "-c",
                "trap 'rm -f \"$1\"; exit 1' TERM; : > \"$1\"; echo locked; while :; do sleep 0.01; done",
                "lock",
            ])
            .arg(&lock)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = with_spawn_lock(|| ChildProcess::spawn(&mut command))??;
        let mut ready = [0; 7];
        child
            .child_mut()
            .stdout
            .as_mut()
            .ok_or("the child must have an output pipe")?
            .read_exact(&mut ready)?;
        assert!(lock.exists());

        let Err(error) = child.wait(Duration::ZERO) else {
            return Err("a running child must keep its deadline".into());
        };

        assert_eq!(error.kind(), ErrorKind::TimedOut);
        assert!(!lock.exists());
        Ok(())
    }

    #[test]
    fn the_longest_git_process_wins_in_either_order() -> Result<(), Box<dyn Error>> {
        let processes = [
            (GIT_CONFIG_COMMAND, 1),
            (GIT_LOG_COMMAND, 2),
            (GIT_MERGE_TREE_COMMAND, 3),
        ];
        let mut reverse = processes;
        reverse.reverse();
        for order in [processes, reverse] {
            let mut finished_git = FinishedGit::EMPTY;
            assert_eq!(
                to_value(&finished_git)?,
                json!({"git_ms": 0, "slowest_git": null})
            );
            for (operation, lifetime) in order {
                finished_git.record(
                    operation,
                    Duration::from_millis(lifetime),
                    GitWork::Lifetime,
                );
            }
            assert_eq!(
                to_value(&finished_git)?,
                json!({"git_ms": 6, "slowest_git": {"operation": GIT_MERGE_TREE_COMMAND, "ms": 3}})
            );
            finished_git.record("--version", Duration::from_millis(4), GitWork::Lifetime);
            assert_eq!(
                to_value(finished_git)?["slowest_git"]["operation"],
                "version"
            );
        }
        Ok(())
    }

    #[test]
    fn idle_time_counts_only_toward_total_git_time() -> Result<(), Box<dyn Error>> {
        let requests = GitWork::Requests(Duration::from_millis(3));
        let committing = GitWork::InRequest {
            total: Duration::from_millis(1),
            start: Duration::from_millis(18),
        };
        for (operation, work) in [
            (GIT_CAT_FILE_COMMAND, requests),
            (GIT_MERGE_TREE_COMMAND, requests),
            (GIT_UPDATE_REF_COMMAND, committing),
        ] {
            let mut finished = FinishedGit::EMPTY;
            // The process stays open for 20 ms. Its two requests take 3 ms in total.
            finished.record(operation, Duration::from_millis(20), work);
            assert_eq!(
                to_value(&finished)?["slowest_git"],
                json!({"operation": operation, "ms": 3})
            );
            finished.record(GIT_LOG_COMMAND, Duration::from_millis(4), GitWork::Lifetime);
            assert_eq!(
                to_value(finished)?,
                json!({"git_ms": 24, "slowest_git": {"operation": GIT_LOG_COMMAND, "ms": 4}})
            );
        }
        Ok(())
    }

    #[test]
    fn a_child_counts_both_requests_without_the_idle_interval() -> Result<(), Box<dyn Error>> {
        let mut command = Command::new("cat");
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = with_spawn_lock(|| ChildProcess::spawn(&mut command))??;
        child.start_requests();
        let input = child.child_mut().stdin.take().ok_or("missing stdin")?;
        let output = child.child_mut().stdout.take().ok_or("missing stdout")?;
        let pipes = LineExchange::new(input, output)?;
        assert_eq!(child.exchange(&pipes, "first", KILL_LIMIT)?, "first\n");
        let GitWork::Requests(first) = child.work else {
            return Err("the child did not finish its first request".into());
        };
        assert!(first > Duration::ZERO);
        let idle_start = Instant::now();
        thread::sleep(Duration::from_millis(2));
        let idle = idle_start.elapsed();
        assert_eq!(child.exchange(&pipes, "second", KILL_LIMIT)?, "second\n");
        drop(pipes);
        assert!(child.wait(KILL_LIMIT)?.success());
        let lifetime = child.started.elapsed();
        let work = child.work.elapsed(lifetime);
        assert!(first < work && work < lifetime);
        assert!(work + idle <= lifetime);
        Ok(())
    }

    #[test]
    fn git_timeout_omits_arguments() {
        let mut command = Command::new(super::GIT_BINARY);
        command
            .current_dir("/repo")
            .arg(super::GIT_NO_OPTIONAL_LOCKS_ARG);
        command
            .arg(format!("{}/private", super::GIT_DIR_PREFIX))
            .args(["log", "A..B", "--", "private"]);
        let description = super::description(&command);
        let deadline = ChildDeadline::new(&description, CHILD_EXIT, Duration::ZERO);
        let error = super::process_error(&description, deadline.timeout());
        assert_eq!(
            error.to_string(),
            "Cannot run git log at /repo: deadline exceeded while waiting for child exit"
        );
    }

    #[test]
    fn exited_child_output_ignores_descendants_that_closed_their_pipes()
    -> Result<(), Box<dyn Error>> {
        for (capture_stdout, capture_stderr, workload) in [
            (true, true, OutputWorkload::ClosedDescendant),
            (true, false, OutputWorkload::ClosedDescendant),
            (false, true, OutputWorkload::ClosedDescendant),
            (false, false, OutputWorkload::ClosedDescendant),
            (true, true, OutputWorkload::BufferedStreams),
            (true, true, OutputWorkload::ContinuousStdout),
        ] {
            let mut command = Command::new("/bin/sh");
            let script = match workload {
                OutputWorkload::ClosedDescendant => {
                    // Close both pipes before the subshell forks the background child.
                    "(exec >/dev/null 2>&1 || exit 1; sleep 30 &) || exit 1; printf stdout; printf stderr >&2"
                },
                OutputWorkload::BufferedStreams => {
                    "head -c 131072 /dev/zero >&2; head -c 131072 /dev/zero"
                },
                OutputWorkload::ContinuousStdout => {
                    "head -c 1 /dev/zero; cat /dev/zero & writer=$!; head -c 262144 /dev/zero >&2; kill \"$writer\"; wait \"$writer\" 2>/dev/null; exit 0"
                },
            };
            command
                .args(["-c", script])
                .stdin(Stdio::null())
                .stdout(if capture_stdout {
                    Stdio::piped()
                } else {
                    Stdio::null()
                })
                .stderr(if capture_stderr {
                    Stdio::piped()
                } else {
                    Stdio::null()
                });
            let child = with_spawn_lock(|| ChildProcess::spawn(&mut command))??;
            let output = child.output(Vec::new(), GIT_COMMAND_DEADLINE, |_| {})?;
            assert!(output.status.success());
            match workload {
                OutputWorkload::BufferedStreams => {
                    assert_eq!(output.stdout, vec![0; 131_072]);
                    assert_eq!(output.stderr, vec![0; 131_072]);
                    continue;
                },
                OutputWorkload::ContinuousStdout => {
                    assert_ne!(output.stdout, [] as [u8; 0]);
                    assert!(output.stdout.iter().all(|byte| *byte == 0));
                    assert_eq!(output.stderr, vec![0; 262_144]);
                    continue;
                },
                OutputWorkload::ClosedDescendant => {},
            }
            if capture_stdout {
                assert_eq!(output.stdout, b"stdout");
            } else {
                assert_eq!(output.stdout, [] as [u8; 0]);
            }
            if capture_stderr {
                assert_eq!(output.stderr, b"stderr");
            } else {
                assert_eq!(output.stderr, [] as [u8; 0]);
            }
        }
        Ok(())
    }

    #[test]
    fn exited_child_output_survives_a_delayed_drain() -> Result<(), Box<dyn Error>> {
        let (continued, paused) = mpsc::channel();
        NEXT_DRAIN.set(DrainScheduling::Paused(paused));
        DRAINS_AFTER_CLEANUP.set(vec![continued]);
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "printf stdout; printf stderr >&2"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = with_spawn_lock(|| ChildProcess::spawn(&mut command))??;
        // The drain cannot report until group cleanup. The former implementation
        // reaches its EOF timeout first; ordinary scheduling cannot release the gate.
        let output = child.output(Vec::new(), GIT_COMMAND_DEADLINE, |_| {})?;
        assert!(output.status.success());
        assert_eq!(output.stdout, b"stdout");
        assert_eq!(output.stderr, b"stderr");
        Ok(())
    }

    /// Job control puts the background reader in its own group, which the group stop cannot reach.
    /// The reader holds both output pipes until the test closes its input.
    #[test]
    fn a_writer_outside_the_group_cannot_hold_the_command_past_its_deadline()
    -> Result<(), Box<dyn Error>> {
        for stop_before_the_read in [false, true] {
            let mut command = Command::new("bash");
            command
                .args(["-c", "set -m; cat <&0 & exit 0"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = with_spawn_lock(|| ChildProcess::spawn(&mut command))??;
            let held_open = child.child_mut().stdin.take();
            assert!(child.wait(GIT_COMMAND_DEADLINE)?.success());

            let result = child.output(Vec::new(), Duration::from_millis(50), |child| {
                if stop_before_the_read {
                    child.stop();
                }
            });

            let Err(error) = result else {
                return Err("a held pipe must end at the deadline".into());
            };
            assert_eq!(error.kind(), ErrorKind::TimedOut);
            assert!(error.to_string().contains(super::OUTPUT_END), "{error}");
            drop(held_open);
        }
        Ok(())
    }

    #[test]
    fn a_stopped_child_keeps_its_deadline() -> Result<(), Box<dyn Error>> {
        for wait in EXIT_WAITS {
            let mut child = spawn_script("kill -STOP $$; exit 7")?;
            let result = with_kill_limit(&mut child, |child| {
                wait_until_stopped(child)?;
                wait(child, STOPPED_CHILD_DEADLINE)
            });

            let Err(error) = result else {
                return Err("a stopped child must keep its deadline".into());
            };
            assert_eq!(error.kind(), ErrorKind::TimedOut, "{error}");
            assert!(error.to_string().contains(CHILD_EXIT), "{error}");
        }
        Ok(())
    }

    #[test]
    fn a_stopped_child_handles_the_termination_signal() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let handled = directory.path().join("handled");
        let mut child = spawn_script_in(
            directory.path(),
            "trap ': > handled; exit 1' TERM; kill -STOP $$; exit 7",
        )?;
        with_kill_limit(&mut child, |child| wait_until_stopped(child))?;
        assert!(!handled.exists());

        // `TERMINATION_DEADLINE` can end before a loaded system runs the trap.
        child.terminate(KILL_LIMIT);

        assert!(
            handled.exists(),
            "the stopped child did not handle the termination signal"
        );
        Ok(())
    }

    #[test]
    fn a_child_that_ends_during_the_wait_gives_its_status() -> Result<(), Box<dyn Error>> {
        for wait in EXIT_WAITS {
            let mut child = spawn_script("sleep 0.02; exit 7")?;
            let status = with_kill_limit(&mut child, |child| wait(child, GIT_COMMAND_DEADLINE))?;
            assert_eq!(status.code(), Some(7));
        }
        Ok(())
    }

    #[test]
    fn child_exit_deadline_checks_the_process_when_its_notification_is_delayed()
    -> Result<(), Box<dyn Error>> {
        for exited in [true, false] {
            let mut command = Command::new("/bin/sh");
            command
                .args(["-c", if exited { "exit 7" } else { "read value" }])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let mut child = with_spawn_lock(|| ChildProcess::spawn(&mut command))??;
            if exited {
                let pid = Pid::from_raw(i32::try_from(child.child.id())?)
                    .ok_or("child identifier must be positive")?;
                let status = process::waitid(
                    WaitId::Pid(pid),
                    WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
                )?
                .ok_or("the child must have an exit status")?;
                assert_eq!(status.exit_status(), Some(7));
            }
            let deadline = ChildDeadline::new(child.command(), CHILD_EXIT, Duration::ZERO);
            let result = wait_with_delayed_notification(&mut child.child, &deadline);
            if exited {
                assert_eq!(result?.code(), Some(7));
            } else {
                let Err(error) = result else {
                    return Err("a running child must keep its deadline".into());
                };
                assert_eq!(error.kind(), ErrorKind::TimedOut);
                assert!(error.to_string().contains(CHILD_EXIT));
            }
        }
        Ok(())
    }
}
