//! Release clean pages of the program and its libraries before a wait.

use std::fs;

use rustix::mm;
use rustix::mm::Advice;

#[derive(Default)]
pub(super) struct CleanRanges(Vec<(usize, usize)>);

impl CleanRanges {
    pub(super) fn release(&mut self) {
        while let Some((start, length)) = self.0.pop() {
            discard(start, length);
        }
    }
}

pub(super) fn clean_ranges() -> CleanRanges {
    // The kernel can deny access to smaps. Mail does not depend on this optimization.
    let Ok(maps) = fs::read_to_string("/proc/self/smaps") else {
        return CleanRanges::default();
    };
    let mut ranges = Vec::new();
    releasable_ranges(&maps, |start, length| ranges.push((start, length)));
    drop(maps);
    // Release the mapping that contains our code last.
    let text = (discard as *const ()).addr();
    if let Some(index) = ranges
        .iter()
        .position(|&(start, length)| (start..start + length).contains(&text))
    {
        ranges.swap(0, index);
    }
    CleanRanges(ranges)
}

fn releasable_ranges(maps: &str, mut visit: impl FnMut(usize, usize)) {
    let mut lines = maps.lines().peekable();
    while let Some(header) = lines.next() {
        let mut no_anonymous_pages = false;
        let mut no_swap = false;
        while let Some(line) = lines.next_if(|line| {
            !line
                .split_ascii_whitespace()
                .next()
                .is_some_and(|field| field.contains('-'))
        }) {
            let mut fields = line.split_ascii_whitespace();
            match fields.next() {
                Some("Anonymous:") => no_anonymous_pages = fields.next() == Some("0"),
                Some("Swap:") => no_swap = fields.next() == Some("0"),
                _ => {},
            }
        }
        if no_anonymous_pages
            && no_swap
            && let Some((start, length)) = file_range(header)
        {
            visit(start, length);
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
    // SAFETY: This single thread keeps the read-only file mapping in place. The mapping has no
    // private copied page in memory or in swap. The kernel reloads the same bytes from the file.
    // A failed request only leaves the pages in memory.
    let _ = unsafe { mm::madvise(start as *mut _, length, Advice::LinuxDontNeed) };
}

#[cfg(test)]
mod tests {
    use super::releasable_ranges;

    #[test]
    fn only_read_only_file_ranges_without_private_copies_qualify() {
        let maps = "1000-2000 r-xp 0 08:01 1 /program
Anonymous: 0 kB
Swap: 0 kB
2000-3000 r--p 0 08:01 1 /program
Private_Dirty: 0 kB
Anonymous: 4 kB
Swap: 0 kB
3000-4000 r--p 0 08:01 1 /program
Anonymous: 0 kB
Swap: 4 kB
4000-5000 r--p 0 08:01 1 /program
Swap: 0 kB
5000-6000 rw-p 0 08:01 1 /program
Anonymous: 0 kB
Swap: 0 kB";
        let mut ranges = Vec::new();
        releasable_ranges(maps, |start, length| ranges.push((start, length)));
        assert_eq!(ranges, [(0x1000, 0x1000)]);
    }
}
