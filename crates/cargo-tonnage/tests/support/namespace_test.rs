//! Provides a temporary filesystem for namespace tests.

use std::path::Path;

use rustix::mount;

pub(super) use super::support::in_namespace;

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
