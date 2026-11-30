//! Select the mend build that matches the rustc release in the current directory.

use std::env;
use std::env::consts::EXE_SUFFIX;
use std::ffi::OsStr;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

use anyhow::Context;
use anyhow::Error;
use anyhow::Result;
use anyhow::ensure;

use crate::constants::BUILD_RUSTC_RELEASE;
use crate::constants::TOOLCHAIN_DISPATCH_ENV;
use crate::constants::VERSIONED_MEND_PREFIX;
#[cfg(not(unix))]
use crate::reporting::EXIT_CODE_ERROR;
use crate::rustc_release;
use crate::rustc_release::RUSTC_BIN;

#[derive(Debug, PartialEq, Eq)]
enum Dispatch {
    RunHere,
    Fallback(String),
    RunOther(PathBuf),
}

enum CandidateBuild {
    Available(PathBuf),
    Missing(PathBuf),
}

impl Dispatch {
    fn select(tree_release: &str, build_release: &str, candidate: CandidateBuild) -> Self {
        if tree_release == build_release {
            return Self::RunHere;
        }
        match candidate {
            CandidateBuild::Available(path) => Self::RunOther(path),
            CandidateBuild::Missing(path) => {
                let path_text = path.to_string_lossy();
                let path_text = path_text.escape_debug();
                Self::Fallback(format!(
                    "missing \"{path_text}\" for rustc {tree_release}. Mend uses rustc {build_release}. \
                     From a compatible checkout, run `RUSTC_BOOTSTRAP=1 cargo +{tree_release} install \
                     --path crates/cargo-mend --root <staging-dir>` and copy \
                     <staging-dir>/bin/cargo-mend{EXE_SUFFIX} to that path"
                ))
            },
        }
    }
}

pub(super) fn dispatch() -> Result<()> {
    let tree_release = rustc_release::read(OsStr::new(RUSTC_BIN)).map_err(Error::msg)?;

    let executable = env::current_exe().context("cannot find the current mend executable")?;
    let path = candidate_path(&executable, &tree_release);
    let candidate = if path.is_file() {
        CandidateBuild::Available(path)
    } else {
        CandidateBuild::Missing(path)
    };
    match Dispatch::select(&tree_release, BUILD_RUSTC_RELEASE, candidate) {
        Dispatch::RunHere => Ok(()),
        Dispatch::Fallback(notice) => {
            eprintln!("mend: {notice}");
            Ok(())
        },
        Dispatch::RunOther(path) => run_other(&executable, &path, &tree_release),
    }
}

fn candidate_path(executable: &Path, release: &str) -> PathBuf {
    executable.with_file_name(format!("{VERSIONED_MEND_PREFIX}{release}{EXE_SUFFIX}"))
}

fn run_other(executable: &Path, path: &Path, tree_release: &str) -> Result<()> {
    let versioned = executable.file_name().is_some_and(|name| {
        name.as_encoded_bytes()
            .starts_with(VERSIONED_MEND_PREFIX.as_bytes())
    });
    ensure!(
        env::var_os(TOOLCHAIN_DISPATCH_ENV).is_none() && !versioned,
        "{} was built with rustc {BUILD_RUSTC_RELEASE}. Use the mend build for rustc {tree_release}",
        executable.display()
    );
    let mut command = Command::new(path);
    command
        .args(env::args_os().skip(1))
        .env(TOOLCHAIN_DISPATCH_ENV, "1");

    #[cfg(unix)]
    {
        Err(command.exec())
            .with_context(|| format!("cannot run {} for rustc {tree_release}", path.display()))
    }
    #[cfg(not(unix))]
    {
        let status = command
            .status()
            .with_context(|| format!("cannot run {} for rustc {tree_release}", path.display()))?;
        std::process::exit(status.code().unwrap_or(i32::from(EXIT_CODE_ERROR)));
    }
}

#[cfg(test)]
mod tests {
    use std::env::consts::EXE_SUFFIX;
    use std::path::Path;
    use std::path::PathBuf;

    use super::CandidateBuild;
    use super::Dispatch;
    use super::candidate_path;

    const BUILD_RELEASE: &str = "1.100.1";
    const OTHER_RELEASE: &str = "1.99.1";

    #[test]
    fn matching_release_uses_the_current_build() {
        let candidate = candidate_path(Path::new("bin/cargo-mend"), BUILD_RELEASE);
        assert_eq!(
            Dispatch::select(
                BUILD_RELEASE,
                BUILD_RELEASE,
                CandidateBuild::Missing(candidate)
            ),
            Dispatch::RunHere
        );
    }

    #[test]
    fn different_release_uses_the_versioned_sibling() {
        let candidate = candidate_path(Path::new("bin/cargo-mend"), OTHER_RELEASE);
        let expected = PathBuf::from(format!("bin/cargo-mend-{OTHER_RELEASE}{EXE_SUFFIX}"));
        assert_eq!(
            Dispatch::select(
                OTHER_RELEASE,
                BUILD_RELEASE,
                CandidateBuild::Available(candidate)
            ),
            Dispatch::RunOther(expected)
        );
    }

    #[test]
    fn missing_sibling_uses_the_current_build_with_an_install_notice() {
        let candidate = candidate_path(Path::new("bin/cargo-mend"), OTHER_RELEASE);
        assert_eq!(
            Dispatch::select(
                OTHER_RELEASE,
                BUILD_RELEASE,
                CandidateBuild::Missing(candidate.clone())
            ),
            Dispatch::Fallback(format!(
                "missing \"{}\" for rustc {OTHER_RELEASE}. Mend uses rustc {BUILD_RELEASE}. \
                 From a compatible checkout, run `RUSTC_BOOTSTRAP=1 cargo +{OTHER_RELEASE} install \
                 --path crates/cargo-mend --root <staging-dir>` and copy \
                 <staging-dir>/bin/cargo-mend{EXE_SUFFIX} to that path",
                candidate.to_string_lossy().escape_debug()
            ))
        );
    }
}
