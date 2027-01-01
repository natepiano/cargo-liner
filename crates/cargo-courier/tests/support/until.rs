//! The test runner stops a test that hangs.

use std::thread;
use std::time::Duration;

pub(super) fn until<T>(mut check: impl FnMut() -> Option<T>) -> T {
    loop {
        if let Some(value) = check() {
            return value;
        }
        thread::sleep(Duration::from_millis(1));
    }
}
