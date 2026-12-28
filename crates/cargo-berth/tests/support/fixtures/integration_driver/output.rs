//! Git invocation shared by the `cargo-berth` integration tests.
//!
//! Each test file selects the optional lock policy and any additional variables to clear.

use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::process::Output;

use super::super::shared::git_driver::GitDriver;
use super::super::shared::git_driver::arguments_without_hooks;
use super::super::shared::git_driver::assert_success;
use super::super::shared::git_driver::capture;
use crate::git::CommandDeadlineExt as _;

impl GitDriver {
    /// Run git, assert it succeeded, and return its trimmed standard output.
    ///
    /// # Panics
    ///
    /// Panics when git cannot be started, reports failure, or writes output
    /// that is not UTF-8.
    #[must_use]
    pub fn stdout<Arguments, Argument>(self, repository_root: &Path, arguments: Arguments) -> String
    where
        Arguments: IntoIterator<Item = Argument>,
        Argument: AsRef<OsStr>,
    {
        let (mut command, arguments) = self.prepare(repository_root, arguments);
        if let FixtureReferenceRead::Resolved(object) =
            fixture_reference_read(repository_root, &arguments)
        {
            return object;
        }
        let output = capture(&mut command);
        assert_success(&output, &arguments);
        String::from_utf8(output.stdout)
            .expect("git output should be UTF-8")
            .trim()
            .to_owned()
    }

    /// Run git and return its captured result, whether it succeeded or not.
    ///
    /// # Panics
    ///
    /// Panics when git cannot be started.
    #[must_use]
    pub fn output<Arguments, Argument>(self, repository_root: &Path, arguments: Arguments) -> Output
    where
        Arguments: IntoIterator<Item = Argument>,
        Argument: AsRef<OsStr>,
    {
        let (mut command, _) = self.prepare(repository_root, arguments);
        capture(&mut command)
    }

    /// Run git with one variable set, overriding whatever this policy clears.
    ///
    /// The variable is applied after the policy's clears, so a test can hand a
    /// hook exactly the value the policy exists to keep out of it.
    ///
    /// # Panics
    ///
    /// Panics when git cannot be started.
    #[must_use]
    pub fn output_with_environment(
        self,
        repository_root: &Path,
        arguments: &[&str],
        name: &str,
        value: &str,
    ) -> Output {
        let (mut command, _) = self.prepare(repository_root, arguments);
        command.env(name, value);
        capture(&mut command)
    }

    /// Run git without capturing its streams and report whether it succeeded.
    ///
    /// # Panics
    ///
    /// Panics when git cannot be started.
    #[must_use]
    pub fn succeeds(self, repository_root: &Path, arguments: &[&str]) -> bool {
        let (mut command, _) = self.prepare(repository_root, arguments);
        command.bounded_status().expect("git should run").success()
    }

    /// Run git without running any hook, and return its captured result, whether it succeeded or
    /// not.
    ///
    /// # Panics
    ///
    /// Panics when git cannot be started.
    #[must_use]
    pub fn output_without_hooks<Arguments, Argument>(
        self,
        repository_root: &Path,
        arguments: Arguments,
    ) -> Output
    where
        Arguments: IntoIterator<Item = Argument>,
        Argument: AsRef<OsStr>,
    {
        self.output(repository_root, arguments_without_hooks(arguments))
    }
}

/// A known fixture reference can be read directly; every other expression stays Git's job.
enum FixtureReferenceRead {
    Resolved(String),
    UseGit,
}

fn fixture_reference_read(root: &Path, arguments: &[OsString]) -> FixtureReferenceRead {
    let [command, reference] = arguments else {
        return FixtureReferenceRead::UseGit;
    };
    if command != "rev-parse" {
        return FixtureReferenceRead::UseGit;
    }
    let Some(reference) = reference.to_str() else {
        return FixtureReferenceRead::UseGit;
    };
    // These fixture branches are created explicitly. Revision expressions, options and
    // ambiguous short names must still be interpreted by Git.
    let reference = match reference {
        "HEAD" => "HEAD",
        "main" | "refs/heads/main" => "refs/heads/main",
        "integration" | "refs/heads/integration" => "refs/heads/integration",
        _ => return FixtureReferenceRead::UseGit,
    };
    read_fixture_reference(root, reference)
        .map_or(FixtureReferenceRead::UseGit, FixtureReferenceRead::Resolved)
}

/// The optional result is a filesystem fast-path boundary, never a missing-ref verdict.
fn read_fixture_reference(root: &Path, reference: &str) -> Option<String> {
    let git = root.join(".git");
    let administration = if git.is_dir() {
        git
    } else {
        let pointer = fs::read_to_string(git).ok()?;
        root.join(pointer.trim().strip_prefix("gitdir: ")?)
    };
    let common = match fs::read_to_string(administration.join("commondir")) {
        Ok(relative) => administration.join(relative.trim()),
        Err(error) if error.kind() == ErrorKind::NotFound => administration.clone(),
        Err(_) => return None,
    };
    let mut reference = reference.to_owned();
    for _ in 0..8 {
        let directory = if reference == "HEAD" {
            &administration
        } else {
            &common
        };
        match fs::read_to_string(directory.join(&reference)) {
            Ok(value) => {
                let value = value.trim();
                if let Some(target) = value.strip_prefix("ref: ") {
                    if !target.starts_with("refs/") || target.split('/').any(|part| part == "..") {
                        return None;
                    }
                    target.clone_into(&mut reference);
                } else {
                    return fixture_object_name(value);
                }
            },
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let packed = fs::read_to_string(common.join("packed-refs")).ok()?;
                for line in packed.lines() {
                    if let Some((object, name)) = line.split_once(' ')
                        && name == reference
                    {
                        return fixture_object_name(object);
                    }
                }
                return None;
            },
            Err(_) => return None,
        }
    }
    None
}

fn fixture_object_name(value: &str) -> Option<String> {
    (matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| value.to_owned())
}
