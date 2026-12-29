//! Release clean pages of the program and its libraries before a wait.

use std::fs;

use rustix::mm;
use rustix::mm::Advice;

pub(super) fn release() {
    // The kernel can deny access to smaps. Mail does not depend on this optimization.
    let Ok(maps) = fs::read_to_string("/proc/self/smaps") else {
        return;
    };
    let mut lines = maps.lines().peekable();
    while let Some(header) = lines.next() {
        let mut clean = false;
        let mut resident = false;
        while let Some(line) = lines.next_if(|line| {
            !line
                .split_ascii_whitespace()
                .next()
                .is_some_and(|field| field.contains('-'))
        }) {
            let mut fields = line.split_ascii_whitespace();
            match fields.next() {
                Some("Private_Dirty:") => clean = fields.next() == Some("0"),
                Some("Swap:") => resident = fields.next() == Some("0"),
                _ => {},
            }
        }
        if clean
            && resident
            && let Some((start, length)) = file_range(header)
        {
            discard(start, length);
        }
    }
}

fn file_range(header: &str) -> Option<(usize, usize)> {
    let mut fields = header.split_ascii_whitespace();
    let (start, end) = fields.next()?.split_once('-')?;
    if !matches!(fields.next()?, "r-xp" | "r--p") || !fields.nth(3)?.starts_with('/') {
        return None;
    }
    // Skip any range that the kernel does not describe in the expected format.
    let start = usize::from_str_radix(start, 16).ok()?;
    let end = usize::from_str_radix(end, 16).ok()?;
    Some((start, end.checked_sub(start)?))
}

#[allow(unsafe_code, reason = "madvise requires the address range from smaps")]
fn discard(start: usize, length: usize) {
    // SAFETY: This single thread keeps the read-only file mapping in place. It has no private
    // changes or swapped pages. The kernel reloads the same bytes from the program or library.
    // A failed request only leaves the pages in memory.
    let _ = unsafe { mm::madvise(start as *mut _, length, Advice::LinuxDontNeed) };
}
