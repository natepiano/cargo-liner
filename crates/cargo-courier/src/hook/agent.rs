//! Identify the nearest agent by its full process name.

use std::fs;
use std::io;
use std::path::PathBuf;

use crate::identity::Family;
use crate::outcome;
use crate::outcome::Problem;

pub(super) fn caller(mut pid: i32) -> Result<(Family, i32), Problem> {
    while pid > 0 {
        let path = PathBuf::from(format!("/proc/{pid}/status"));
        let status = outcome::at("read parent status", &path, fs::read(&path))?;
        let status = String::from_utf8_lossy(&status);
        let field = |key| status.lines().find_map(|line| line.strip_prefix(key));
        match field("Name:\t") {
            Some("claude") => return Ok((Family::Claude, pid)),
            Some("codex") => return Ok((Family::Codex, pid)),
            _ => {
                let parent = field("PPid:\t")
                    .ok_or_else(|| io::Error::other("missing parent ID"))
                    .and_then(|text| text.parse().map_err(io::Error::other));
                pid = outcome::at("parse parent ID in", &path, parent)?;
            },
        }
    }
    Err(Problem::refuse("no Claude or Codex ancestor"))
}

#[cfg(test)]
mod tests {
    use super::caller;

    #[test]
    fn search_from_init_finds_no_agent() {
        assert!(
            matches!(caller(1), Err(error) if error.to_string().contains("no Claude or Codex ancestor"))
        );
    }
}
