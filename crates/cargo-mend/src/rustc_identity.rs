//! Read the compiler identity that rustc reports in verbose version output.

use std::env::consts::EXE_SUFFIX;
use std::ffi::OsStr;
use std::fmt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

pub(crate) const RUSTC_BIN: &str = "rustc";
pub(crate) const RUSTC_ENV: &str = "RUSTC";
const COMMIT_PREFIX: &str = "commit-hash: ";
const HOST_PREFIX: &str = "host: ";
const RELEASE_PREFIX: &str = "release: ";
const UNKNOWN: &str = "unknown";
const VERBOSE_VERSION: &str = "-vV";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CommitHash<'a> {
    Known(&'a str),
    Unknown,
}

impl<'a> From<&'a str> for CommitHash<'a> {
    fn from(value: &'a str) -> Self {
        if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            Self::Known(value)
        } else {
            Self::Unknown
        }
    }
}

impl fmt::Display for CommitHash<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Known(hash) => hash,
            Self::Unknown => UNKNOWN,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RustcIdentity<'a> {
    pub(crate) release:     &'a str,
    pub(crate) commit_hash: CommitHash<'a>,
    pub(crate) host:        &'a str,
}

impl<'a> TryFrom<&'a str> for RustcIdentity<'a> {
    type Error = &'static str;

    fn try_from(stdout: &'a str) -> Result<Self, Self::Error> {
        Ok(Self {
            release:     release(stdout)?,
            commit_hash: field(stdout, COMMIT_PREFIX).map_or(CommitHash::Unknown, CommitHash::from),
            host:        field(stdout, HOST_PREFIX)
                .filter(|host| !host.is_empty())
                .ok_or("rustc -vV did not report a host")?,
        })
    }
}

impl fmt::Display for RustcIdentity<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "release {}, commit hash {}, host {}",
            self.release, self.commit_hash, self.host
        )
    }
}

pub(crate) fn read(rustc: &OsStr) -> Result<String, String> {
    let output = Command::new(rustc)
        .arg(VERBOSE_VERSION)
        .output()
        .map_err(|error| format!("cannot run {} {VERBOSE_VERSION}: {error}", rustc.display()))?;
    let rustc = rustc.display();
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = stderr.lines().map(str::trim).find(|line| !line.is_empty());
        let status = output.status;
        return Err(reason.map_or_else(
            || format!("{rustc} {VERBOSE_VERSION} failed ({status})"),
            |line| format!("{rustc} {VERBOSE_VERSION} failed ({status}): {line}"),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub(crate) fn compiler_path(sysroot: &Path) -> PathBuf {
    sysroot.join("bin").join(format!("{RUSTC_BIN}{EXE_SUFFIX}"))
}

pub(crate) fn sysroot(rustc: &OsStr) -> Result<PathBuf, String> {
    let name = rustc.display();
    let output = Command::new(rustc)
        .args(["--print", "sysroot"])
        .output()
        .map_err(|error| format!("failed to run `{name} --print sysroot`: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "`{name} --print sysroot` failed with status {}",
            output.status
        ));
    }
    let stdout = String::from_utf8(output.stdout)
        .map_err(|error| format!("{name} sysroot output was not UTF-8: {error}"))?;
    let path = PathBuf::from(stdout.trim());
    if !path.is_absolute() {
        return Err(format!(
            "{name} --print sysroot did not report an absolute path"
        ));
    }
    Ok(path)
}

pub(crate) fn release(stdout: &str) -> Result<&str, &'static str> {
    parse(stdout).ok_or("rustc -vV did not report a valid release")
}

fn field<'a>(stdout: &'a str, prefix: &str) -> Option<&'a str> {
    stdout
        .lines()
        .find_map(|line| line.strip_prefix(prefix))
        .map(str::trim)
}

fn parse(stdout: &str) -> Option<&str> {
    field(stdout, RELEASE_PREFIX).filter(|release| {
        !release.is_empty()
            && release.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'+')
            })
    })
}

#[cfg(test)]
mod tests {
    use super::CommitHash;
    use super::RustcIdentity;
    use super::parse;

    #[test]
    fn reads_compiler_identity() {
        for (line, commit_hash) in [
            ("commit-hash: abc", CommitHash::Known("abc")),
            ("commit-hash: abc def", CommitHash::Unknown),
            ("commit-hash: unknown", CommitHash::Unknown),
            ("", CommitHash::Unknown),
        ] {
            let version = format!("release: 1.100.1\n{line}\nhost: test-host\n");
            assert_eq!(
                RustcIdentity::try_from(version.as_str()),
                Ok(RustcIdentity {
                    release: "1.100.1",
                    commit_hash,
                    host: "test-host",
                })
            );
        }
        assert_eq!(
            RustcIdentity::try_from("release: 1.100.1"),
            Err("rustc -vV did not report a host")
        );
        assert_eq!(
            RustcIdentity::try_from("host: test-host"),
            Err("rustc -vV did not report a valid release")
        );
    }

    #[test]
    fn reads_the_release_field() {
        assert_eq!(
            parse("rustc 1.99.1\r\nhost: aarch64-apple-darwin\r\nrelease: 1.99.1\r\n"),
            Some("1.99.1")
        );
        assert_eq!(parse("release: 1.100.0-nightly\n"), Some("1.100.0-nightly"));
    }

    #[test]
    fn rejects_missing_releases_and_path_components() {
        for stdout in ["rustc 1.99.1\n", "release: \n", "release: 1.99.1/other\n"] {
            assert_eq!(parse(stdout), None);
        }
    }
}
