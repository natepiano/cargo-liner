#[cfg(target_os = "linux")]
mod linux {
    use std::io;
    use std::io::ErrorKind;
    use std::io::Read;
    use std::mem::MaybeUninit;
    use std::os::fd::AsRawFd;
    use std::os::unix::process::ExitStatusExt;
    use std::process::Child;
    use std::process::ChildStderr;
    use std::process::ChildStdout;
    use std::process::Command;
    use std::process::ExitStatus;
    use std::process::Output;
    use std::process::Stdio;

    use libc::POLLIN;

    use super::DiskReadBytes;
    use crate::diagnostics::constants::CHILD_OUTPUT_CHUNK_BYTES;

    enum ChildState {
        Running,
        Reaped,
    }

    /// `ChildOwner` stops and reaps the child if output capture fails.
    struct ChildOwner {
        child: Child,
        state: ChildState,
    }

    impl Drop for ChildOwner {
        fn drop(&mut self) {
            if matches!(self.state, ChildState::Running) {
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
    }

    pub(super) fn capture(command: &mut Command) -> io::Result<(Output, DiskReadBytes)> {
        let mut owner = ChildOwner {
            child: command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?,
            state: ChildState::Running,
        };
        let stdout = owner
            .child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("Child stdout pipe is missing"))?;
        let stderr = owner
            .child
            .stderr
            .take()
            .ok_or_else(|| io::Error::other("Child stderr pipe is missing"))?;
        let (stdout, stderr) = read_pipes(stdout, stderr)?;
        let (status, read_bytes) = wait_with_read_bytes(&mut owner)?;
        Ok((
            Output {
                status,
                stdout,
                stderr,
            },
            read_bytes,
        ))
    }

    #[expect(
        unsafe_code,
        reason = "wait4 FFI returns read counters for this owned child"
    )]
    fn wait_with_read_bytes(owner: &mut ChildOwner) -> io::Result<(ExitStatus, DiskReadBytes)> {
        let pid = libc::pid_t::try_from(owner.child.id())
            .map_err(|error| io::Error::new(ErrorKind::InvalidInput, error))?;
        let mut raw_status = 0;
        let mut usage = MaybeUninit::<libc::rusage>::uninit();
        loop {
            // SAFETY: Both output pointers are writable. The owner retains the exact child PID.
            let result = unsafe { libc::wait4(pid, &raw mut raw_status, 0, usage.as_mut_ptr()) };
            if result >= 0 {
                owner.state = ChildState::Reaped;
                break;
            }
            let error = io::Error::last_os_error();
            if error.kind() != ErrorKind::Interrupted {
                return Err(error);
            }
        }
        // SAFETY: A successful wait4 call initializes the rusage output.
        let usage = unsafe { usage.assume_init() };
        let blocks = u64::try_from(usage.ru_inblock)
            .map_err(|error| io::Error::new(ErrorKind::InvalidData, error))?;
        Ok((
            ExitStatus::from_raw(raw_status),
            DiskReadBytes::Measured(blocks.saturating_mul(512)),
        ))
    }

    #[expect(
        unsafe_code,
        reason = "poll observes only the two owned child output pipes"
    )]
    fn read_pipes(
        mut stdout: ChildStdout,
        mut stderr: ChildStderr,
    ) -> io::Result<(Vec<u8>, Vec<u8>)> {
        let mut descriptors = [
            libc::pollfd {
                fd:      stdout.as_raw_fd(),
                events:  POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd:      stderr.as_raw_fd(),
                events:  POLLIN,
                revents: 0,
            },
        ];
        let mut output = Vec::new();
        let mut errors = Vec::new();
        while descriptors.iter().any(|descriptor| descriptor.fd >= 0) {
            // SAFETY: The array contains two valid descriptors for owned, open pipes.
            let result = unsafe { libc::poll(descriptors.as_mut_ptr(), 2, -1) };
            if result < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            read_ready_pipe(&mut stdout, &mut descriptors[0], &mut output)?;
            read_ready_pipe(&mut stderr, &mut descriptors[1], &mut errors)?;
        }
        Ok((output, errors))
    }

    fn read_ready_pipe(
        pipe: &mut impl Read,
        descriptor: &mut libc::pollfd,
        bytes: &mut Vec<u8>,
    ) -> io::Result<()> {
        if descriptor.fd < 0 || descriptor.revents == 0 {
            return Ok(());
        }
        let mut buffer = [0; CHILD_OUTPUT_CHUNK_BYTES];
        match pipe.read(&mut buffer) {
            Ok(0) => descriptor.fd = -1,
            Ok(count) => bytes.extend_from_slice(&buffer[..count]),
            Err(error) if error.kind() == ErrorKind::Interrupted => {},
            Err(error) => return Err(error),
        }
        Ok(())
    }
}

use std::io;
use std::process::Command;
use std::process::Output;

use super::disk_reads::DiskReadBytes;
#[cfg(target_os = "linux")]
use super::disk_reads::DiskReadMeasurement;

/// Capture the output of `command` and its disk reads.
///
/// On Linux with trace logging, `linux::capture` replaces the configured streams of `command`.
/// It sets stdin to null and pipes stdout and stderr.
/// It reads the counters before the kernel removes them.
/// Otherwise, the function returns `DiskReadBytes::Unavailable` with the output.
///
/// # Errors
/// Returns an error if spawning, reading the pipes, waiting, or converting the counters fails.
pub fn capture_measured_output(command: &mut Command) -> io::Result<(Output, DiskReadBytes)> {
    #[cfg(target_os = "linux")]
    if DiskReadMeasurement::enabled() {
        return linux::capture(command);
    }
    command
        .output()
        .map(|output| (output, DiskReadBytes::Unavailable))
}
