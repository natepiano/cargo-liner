//! Runs the test in a private mount namespace.

use std::env;
use std::ffi::OsString;
use std::process::Command;

const CHILD: &str = "CARGO_TONNAGE_MEASURE_NAMESPACE";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MountNamespace {
    User,
    Sudo,
}

impl MountNamespace {
    fn command(self) -> Command {
        match self {
            Self::User => {
                let mut command = Command::new("unshare");
                command.args(["-Urm", "--"]);
                command
            },
            Self::Sudo => {
                let mut command = Command::new("sudo");
                command.args(["-n", "unshare", "-m", "--"]);
                command
            },
        }
    }

    fn probe(self) -> Result<(), String> {
        let output = self
            .command()
            .arg("true")
            .output()
            .map_err(|error| error.to_string())?;
        if output.status.success() {
            Ok(())
        } else {
            Err(format!(
                "{} {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ))
        }
    }
}

fn select_namespace(
    user: Result<(), String>,
    sudo: impl FnOnce() -> Result<(), String>,
) -> Result<MountNamespace, String> {
    match user {
        Ok(()) => Ok(MountNamespace::User),
        Err(reason) => sudo()
            .map(|()| MountNamespace::Sudo)
            .map_err(|error| format!("unshare -Urm: {reason}\nsudo -n unshare -m: {error}")),
    }
}

#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
pub(crate) fn in_namespace(test: &str, work: impl FnOnce()) {
    if env::var_os(CHILD).is_some() {
        work();
        return;
    }
    let user = MountNamespace::User.probe().and_then(|()| {
        if kernel_predates_namespace_tmpfs_marks() {
            Err("user namespace tmpfs marks require Linux 6.16".to_owned())
        } else {
            Ok(())
        }
    });
    let namespace =
        select_namespace(user, || MountNamespace::Sudo.probe()).expect("create a mount namespace");
    let mut command = namespace.command();
    // Set the child marker after sudo clears the environment.
    command.args(["env", &format!("{CHILD}=1")]);
    if namespace == MountNamespace::Sudo {
        command.arg("CARGO_TONNAGE_SUDO=1");
        if let Some(folder) = env::var_os("TMPDIR") {
            let mut setting = OsString::from("TMPDIR=");
            setting.push(folder);
            command.arg(setting);
        }
    }
    let output = command
        .arg(env::current_exe().expect("locate the test binary"))
        .args(["--include-ignored", "--exact", test, "--nocapture"])
        .output()
        .expect("run the test in a mount namespace");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{namespace:?} {test}: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr),
    );
}

fn kernel_predates_namespace_tmpfs_marks() -> bool {
    let system = rustix::system::uname();
    let release = system.release().to_string_lossy();
    let mut components = release.split(['.', '-']);
    let major = components.next().and_then(|part| part.parse::<u32>().ok());
    let minor = components.next().and_then(|part| part.parse::<u32>().ok());
    matches!((major, minor), (Some(major), Some(minor)) if (major, minor) < (6, 16))
}

#[test]
fn a_refused_uid_map_selects_sudo_or_reports_both_errors() {
    let refused = || Err("uid_map refused".to_owned());
    assert_eq!(
        select_namespace(refused(), || Ok(())),
        Ok(MountNamespace::Sudo)
    );
    assert_eq!(
        select_namespace(refused(), || Err("password required".to_owned())),
        Err("unshare -Urm: uid_map refused\nsudo -n unshare -m: password required".to_owned())
    );
}
