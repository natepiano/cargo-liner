use std::path::Component;
use std::path::Path;

/// Join normal path components with slashes. Replace invalid Unicode with the replacement
/// character.
#[must_use]
pub fn normal_path_segments(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(segment) => Some(segment.to_string_lossy().to_string()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_non_normal_components() {
        assert_eq!(normal_path_segments(Path::new("./a/../b//c")), "a/b/c");
        assert_eq!(normal_path_segments(Path::new("..")), "");
    }
}
