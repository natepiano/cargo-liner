use crate::glob_segment_matches;

/// Match slash-separated segments. A double star matches zero or more complete segments.
#[must_use]
pub fn path_glob_matches(pattern: &str, path: &str) -> bool {
    let pattern_segments: Vec<&str> = pattern
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    let path_segments: Vec<&str> = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    path_glob_matches_segments(&pattern_segments, &path_segments)
}

fn path_glob_matches_segments(pattern: &[&str], path: &[&str]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((&"**", rest)) => {
            path_glob_matches_segments(rest, path)
                || (!path.is_empty() && path_glob_matches_segments(pattern, &path[1..]))
        },
        Some((segment, rest)) => {
            !path.is_empty()
                && glob_segment_matches(segment, path[0])
                && path_glob_matches_segments(rest, &path[1..])
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_star_consumes_whole_segments() {
        assert!(path_glob_matches("a/**/b", "/a//b/"));
        assert!(path_glob_matches("a/**/b", "a/x/y/b"));
        assert!(!path_glob_matches("a/*/b", "a/b"));
        assert!(path_glob_matches("**", ""));
        assert!(!path_glob_matches("*", ""));
        assert!(!path_glob_matches("?", "é"));
    }
}
