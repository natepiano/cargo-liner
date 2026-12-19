//! Runs one test again in a user and mount namespace.

use std::env;
use std::path::Path;
use std::process::Command;

use rustix::mount;

use super::support;

const NAMESPACE_CHILD: &str = "CARGO_TONNAGE_MEASURE_NAMESPACE";

#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
pub(super) fn in_namespace(test: &str, work: impl FnOnce()) {
    if env::var_os(NAMESPACE_CHILD).is_some() {
        work();
        return;
    }
    if support::kernel_predates_namespace_tmpfs_marks() {
        eprintln!("Skip {test}. This kernel cannot mark namespace tmpfs.");
        return;
    }
    let mut command = Command::new(env::current_exe().expect("locate the test binary"));
    command.args(["--exact", test, "--nocapture"]);
    let output = support::user_mount_namespace(&command)
        .env(NAMESPACE_CHILD, "1")
        .output()
        .expect("run the test in a mount namespace");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

pub(super) struct Tmpfs<'a>(pub(super) &'a Path);

impl<'a> Tmpfs<'a> {
    #[allow(
        clippy::expect_used,
        reason = "tests should panic on unexpected values"
    )]
    pub(super) fn mount(path: &'a Path) -> Self {
        mount::mount("tmpfs", path, "tmpfs", mount::MountFlags::empty(), None)
            .expect("mount the test filesystem");
        Self(path)
    }
}

impl Drop for Tmpfs<'_> {
    fn drop(&mut self) { let _ = mount::unmount(self.0, mount::UnmountFlags::DETACH); }
}
