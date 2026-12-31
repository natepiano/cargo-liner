//! Select the compiler that matches the libraries linked into mend.

use std::ffi::OsStr;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::sync::LazyLock;

use anyhow::Context;
use anyhow::Result;
use anyhow::anyhow;
use anyhow::ensure;

use crate::compiler::constants::PASSTHROUGH_RUSTC_WRAPPER_ENV;
use crate::compiler::constants::RUSTC_WORKSPACE_WRAPPER_ENV;
use crate::constants::BUILD_RUSTC_COMMIT_HASH;
use crate::constants::BUILD_RUSTC_HOST;
use crate::constants::BUILD_RUSTC_RELEASE;
use crate::rustc_identity;
use crate::rustc_identity::CommitHash::Known;
use crate::rustc_identity::CommitHash::Unknown;
use crate::rustc_identity::RUSTC_BIN;
use crate::rustc_identity::RUSTC_ENV;
use crate::rustc_identity::RustcIdentity;
use crate::toolchain_dispatch;

/// The compiler shared by all driver commands in one mend process.
pub(super) struct DriverCompiler {
    rustc:             PathBuf,
    #[cfg(target_os = "linux")]
    runtime_libraries: PathBuf,
}

impl DriverCompiler {
    pub(super) fn for_build() -> Result<&'static Self> {
        static COMPILER: LazyLock<Result<DriverCompiler>> = LazyLock::new(|| {
            let sysroot =
                option_env!("MEND_BUILD_SYSROOT").context("mend has no recorded build sysroot")?;
            let build = RustcIdentity {
                release:     BUILD_RUSTC_RELEASE,
                commit_hash: BUILD_RUSTC_COMMIT_HASH.into(),
                host:        BUILD_RUSTC_HOST,
            };
            DriverCompiler::select(
                Path::new(sysroot),
                &build,
                toolchain_dispatch::active_version,
                || rustc_identity::sysroot(OsStr::new(RUSTC_BIN)),
                rustc_identity::read,
            )
        });
        COMPILER.as_ref().map_err(|error| anyhow!("{error:#}"))
    }

    fn select<'a>(
        build_root: &Path,
        build: &RustcIdentity<'_>,
        version: impl FnOnce() -> Result<&'a str>,
        sysroot: impl FnOnce() -> Result<PathBuf, String>,
        read: impl FnOnce(&OsStr) -> Result<String, String>,
    ) -> Result<Self> {
        let compiler = Self::from_sysroot(build_root);
        if toolchain_dispatch::compiler_exists(&compiler.rustc, build_root)? {
            return Ok(compiler);
        }
        let missing = format!(
            "mend cannot find rustc in its build sysroot: {}",
            build_root.display()
        );
        let incomplete =
            |cause: &str| anyhow!("{missing}. The active rustc gave an incomplete answer: {cause}");
        let check = |text: &str| {
            let active = RustcIdentity::try_from(text).map_err(incomplete)?;
            check_identity(build, &active)
                .map_err(|error| anyhow!("{missing}. {error}. Build: {build}. Active: {active}"))
        };
        let active = version()
            .map_err(|error| anyhow!("{missing}, and no active toolchain was found: {error:#}"))?;
        check(active)?;
        let root = sysroot().map_err(|error| incomplete(&error))?;
        let compiler = Self::from_sysroot(&root);
        ensure!(
            toolchain_dispatch::compiler_exists(&compiler.rustc, build_root)?,
            "{missing}. The active sysroot has no rustc at {}",
            compiler.rustc.display()
        );
        let selected =
            read(compiler.rustc.as_os_str()).map_err(|error| anyhow!("{missing}. {error}"))?;
        check(&selected)?;
        Ok(compiler)
    }

    fn from_sysroot(sysroot: &Path) -> Self {
        let rustc = rustc_identity::compiler_path(sysroot);
        Self {
            rustc,
            #[cfg(target_os = "linux")]
            runtime_libraries: sysroot.join("lib"),
        }
    }

    /// Set the compiler and mend's workspace wrapper together.
    ///
    /// Cargo records the workspace wrapper in each unit's fingerprint.
    /// This lets the build-specific wrapper alias trigger fresh analysis after a mend update.
    /// The user's `RUSTC_WRAPPER` remains active for dependency builds.
    pub(super) fn configure(&self, command: &mut Command, wrapper: &Path) {
        command
            .env(RUSTC_ENV, &self.rustc)
            .env(RUSTC_WORKSPACE_WRAPPER_ENV, wrapper)
            .env_remove(PASSTHROUGH_RUSTC_WRAPPER_ENV);
    }

    #[cfg(target_os = "linux")]
    pub(super) fn configure_runtime_libraries(&self, command: &mut Command) -> Result<()> {
        // Cargo adds rustlib before RUNPATH. Its driver needs the matching top-level libraries.
        let inherited = command
            .get_envs()
            .find(|(key, _)| *key == "LD_LIBRARY_PATH")
            .map_or_else(
                || std::env::var_os("LD_LIBRARY_PATH"),
                |(_, value)| value.map(std::ffi::OsStr::to_os_string),
            );
        let paths = std::iter::once(self.runtime_libraries.clone()).chain(
            inherited
                .as_deref()
                .into_iter()
                .flat_map(std::env::split_paths),
        );
        command.env(
            "LD_LIBRARY_PATH",
            std::env::join_paths(paths).context("cannot set the compiler library path")?,
        );
        Ok(())
    }
}

fn check_identity(build: &RustcIdentity<'_>, active: &RustcIdentity<'_>) -> Result<()> {
    if build.release == active.release {
        match (&build.commit_hash, &active.commit_hash) {
            (Unknown, Unknown) => anyhow::bail!("Both compilers lack a commit hash"),
            (Unknown, Known(_)) => anyhow::bail!("The build compiler lacks a commit hash"),
            (Known(_), Unknown) => anyhow::bail!("The active compiler lacks a commit hash"),
            (Known(_), Known(_)) => {},
        }
    }
    ensure!(build == active, "The compiler identities differ");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::env::consts::EXE_SUFFIX;
    use std::ffi::OsStr;
    #[cfg(unix)]
    use std::io::Write;
    use std::path::Path;
    use std::process::Command;
    #[cfg(unix)]
    use std::process::Stdio;

    use anyhow::Context;
    use anyhow::Result;

    use super::DriverCompiler;
    use super::check_identity;
    use crate::compiler::constants::CARGO_BIN;
    use crate::compiler::constants::CARGO_SUBCOMMAND_CHECK;
    use crate::compiler::constants::PASSTHROUGH_RUSTC_WRAPPER_ENV;
    use crate::compiler::constants::RUSTC_WORKSPACE_WRAPPER_ENV;
    use crate::rustc_identity::CommitHash;
    use crate::rustc_identity::RUSTC_BIN;
    use crate::rustc_identity::RUSTC_ENV;
    use crate::rustc_identity::RustcIdentity;

    const BUILD: RustcIdentity<'static> = RustcIdentity {
        release:     "1",
        commit_hash: CommitHash::Known("abc"),
        host:        "host",
    };
    const MATCHING: &str = "release: 1\ncommit-hash: abc\nhost: host";
    const DIFFERENT: &str = "release: 1\ncommit-hash: def\nhost: host";

    // Exceed a pipe buffer so a loader failure cannot appear as a successful write.
    #[cfg(unix)]
    const PROBE_PAYLOAD_SIZE: usize = 256 * 1024;

    #[test]
    fn driver_command_uses_build_compiler_and_wrapper_without_passthrough() -> Result<()> {
        let compiler = DriverCompiler::for_build()?;
        let expected = Path::new(env!("MEND_BUILD_SYSROOT"))
            .join("bin")
            .join(format!("{RUSTC_BIN}{EXE_SUFFIX}"));
        let wrapper = Path::new("mend-driver");
        let mut command = Command::new(CARGO_BIN);
        command
            .arg(CARGO_SUBCOMMAND_CHECK)
            .env(RUSTC_ENV, "project-rustc")
            .env(RUSTC_WORKSPACE_WRAPPER_ENV, "project-workspace-wrapper")
            .env(PASSTHROUGH_RUSTC_WRAPPER_ENV, "project-wrapper");
        compiler.configure(&mut command, wrapper);
        assert_eq!(
            command.get_envs().find(|(key, _)| *key == RUSTC_ENV),
            Some((OsStr::new(RUSTC_ENV), Some(expected.as_os_str())))
        );
        assert_eq!(
            command
                .get_envs()
                .find(|(key, _)| *key == RUSTC_WORKSPACE_WRAPPER_ENV),
            Some((
                OsStr::new(RUSTC_WORKSPACE_WRAPPER_ENV),
                Some(wrapper.as_os_str())
            ))
        );
        assert_eq!(
            command
                .get_envs()
                .find(|(key, _)| *key == PASSTHROUGH_RUSTC_WRAPPER_ENV),
            Some((OsStr::new(PASSTHROUGH_RUSTC_WRAPPER_ENV), None))
        );
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn compiler_library_path_preserves_command_paths() -> Result<()> {
        let compiler = DriverCompiler::for_build()?;
        let existing = [Path::new("project-libraries"), Path::new("cache-libraries")];
        let mut command = Command::new(CARGO_BIN);
        command.env("LD_LIBRARY_PATH", std::env::join_paths(existing)?);
        compiler.configure_runtime_libraries(&mut command)?;
        let path = command
            .get_envs()
            .find_map(|(key, value)| (key == "LD_LIBRARY_PATH").then_some(value).flatten())
            .ok_or_else(|| anyhow::anyhow!("compiler library path"))?;
        assert_eq!(
            std::env::split_paths(path).collect::<Vec<_>>(),
            [
                Path::new(env!("MEND_BUILD_SYSROOT")).join("lib"),
                existing[0].to_path_buf(),
                existing[1].to_path_buf(),
            ]
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn build_script_starts_compiler_with_its_runtime_libraries() -> Result<()> {
        let mut command = build_script_command()?;
        command.arg("exec \"$RUSTC\" --version");
        let output = command.output()?;
        assert!(
            output.status.success(),
            "build script starts rustc: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).starts_with("rustc "));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn build_script_compiler_probe_reads_stdin() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let mut command = build_script_command()?;
        command
            .arg("exec \"$RUSTC\" --crate-type=rlib --emit=metadata -o \"$1\" -")
            .arg("build-script")
            .arg(fixture.path().join("probe.rmeta"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn()?;
        let mut input = child
            .stdin
            .take()
            .ok_or_else(|| anyhow::anyhow!("probe stdin"))?;
        let source = " ".repeat(PROBE_PAYLOAD_SIZE) + "pub fn probe() {}\n";
        let written = input.write_all(source.as_bytes());
        drop(input);
        let output = child.wait_with_output()?;
        assert!(
            output.status.success(),
            "compiler probe succeeds: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        written?;
        assert!(fixture.path().join("probe.rmeta").is_file());
        Ok(())
    }

    #[cfg(unix)]
    fn build_script_command() -> Result<Command> {
        let sysroot = Path::new(env!("MEND_BUILD_SYSROOT"));
        let compiler = DriverCompiler::for_build()?;
        let version = Command::new(&compiler.rustc).arg("-vV").output()?;
        let version = String::from_utf8(version.stdout)?;
        let host = version
            .lines()
            .find_map(|line| line.strip_prefix("host: "))
            .ok_or_else(|| anyhow::anyhow!("rustc host"))?;
        let mut command = Command::new("sh");
        command.arg("-c");
        // Cargo prepends this directory when it starts build scripts and wrappers.
        #[cfg(target_os = "linux")]
        command.env(
            "LD_LIBRARY_PATH",
            sysroot.join("lib/rustlib").join(host).join("lib"),
        );
        #[cfg(target_os = "macos")]
        command.env(
            "DYLD_LIBRARY_PATH",
            sysroot.join("lib/rustlib").join(host).join("lib"),
        );
        #[cfg(target_os = "linux")]
        compiler.configure_runtime_libraries(&mut command)?;
        compiler.configure(&mut command, Path::new("unused-workspace-wrapper"));
        Ok(command)
    }

    #[test]
    fn refuses_different_or_unknown_compilers() -> Result<()> {
        for (release, build_hash, active_hash, host, reason) in [
            ("2", "abc", "abc", "host", "identities differ"),
            ("1", "abc", "def", "host", "identities differ"),
            ("1", "abc", "abc", "other", "identities differ"),
            (
                "1",
                "unknown",
                "abc",
                "host",
                "build compiler lacks a commit hash",
            ),
            (
                "1",
                "abc",
                "unknown",
                "host",
                "active compiler lacks a commit hash",
            ),
            (
                "1",
                "unknown",
                "unknown",
                "host",
                "Both compilers lack a commit hash",
            ),
        ] {
            let build = RustcIdentity {
                release:     "1",
                commit_hash: build_hash.into(),
                host:        "host",
            };
            let active = RustcIdentity {
                release,
                commit_hash: active_hash.into(),
                host,
            };
            let error = check_identity(&build, &active)
                .err()
                .ok_or_else(|| anyhow::anyhow!("accepted {active}"))?;
            assert!(error.to_string().contains(reason), "{error}");
        }
        Ok(())
    }

    #[test]
    fn refuses_a_different_compiler_before_asking_for_the_sysroot() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let mut asked = false;
        let error = DriverCompiler::select(
            directory.path(),
            &BUILD,
            || Ok(DIFFERENT),
            || {
                asked = true;
                Err("sysroot query failed".to_owned())
            },
            |_| Err("unexpected version query".to_owned()),
        )
        .err()
        .context("accepted a different active compiler")?;
        assert!(!asked);
        assert!(error.to_string().contains(&BUILD.to_string()));
        assert!(
            error
                .to_string()
                .contains("release 1, commit hash def, host host")
        );
        Ok(())
    }

    #[test]
    fn selects_the_active_compiler_only_when_the_build_compiler_is_missing() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let build = directory.path().join("build");
        let active = directory.path().join("active");
        let probe = || {
            DriverCompiler::select(
                &build,
                &BUILD,
                || Ok(MATCHING),
                || Ok(active.clone()),
                |path| std::fs::read_to_string(path).map_err(|error| error.to_string()),
            )
        };
        let rustc = active.join("bin").join(format!("{RUSTC_BIN}{EXE_SUFFIX}"));
        let error = probe()
            .err()
            .ok_or_else(|| anyhow::anyhow!("accepted missing active compiler"))?;
        assert!(error.to_string().contains(&rustc.display().to_string()));
        assert!(error.to_string().contains(&build.display().to_string()));
        std::fs::create_dir_all(active.join("bin"))?;
        std::fs::write(&rustc, DIFFERENT)?;
        let error = probe()
            .err()
            .context("accepted a different sysroot compiler")?;
        assert!(error.to_string().contains(&BUILD.to_string()));
        assert!(
            error
                .to_string()
                .contains("release 1, commit hash def, host host")
        );
        std::fs::write(&rustc, MATCHING)?;
        let selected = probe()?;
        assert_eq!(selected.rustc, rustc);
        #[cfg(target_os = "linux")]
        assert_eq!(selected.runtime_libraries, active.join("lib"));
        let preferred = DriverCompiler::select(
            &active,
            &BUILD,
            || anyhow::bail!("unexpected probe"),
            || Err("unexpected sysroot query".to_owned()),
            |_| Err("unexpected version query".to_owned()),
        )?;
        assert_eq!(preferred.rustc, rustc);
        Ok(())
    }

    #[test]
    fn missing_build_compiler_reports_its_sysroot() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let result = DriverCompiler::select(
            directory.path(),
            &BUILD,
            || anyhow::bail!("rustc failed"),
            || Err("unexpected sysroot query".to_owned()),
            |_| Err("unexpected version query".to_owned()),
        );
        let error = result
            .err()
            .ok_or_else(|| anyhow::anyhow!("missing rustc must fail"))?;
        assert!(
            error
                .to_string()
                .contains(&directory.path().display().to_string())
        );
        assert!(error.to_string().contains("cannot find rustc"));
        assert!(
            error
                .to_string()
                .contains("no active toolchain was found: rustc failed")
        );
        Ok(())
    }
}
