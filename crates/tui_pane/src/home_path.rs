use std::path::Path;
use std::path::PathBuf;

/// Expand `~` and `~/` with the home directory when it is available.
#[must_use]
pub fn expand_home_path(raw: &str) -> PathBuf {
    if raw == "~" {
        return dirs::home_dir().unwrap_or_else(|| PathBuf::from(raw));
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return dirs::home_dir().map_or_else(|| PathBuf::from(raw), |home| home.join(rest));
    }
    PathBuf::from(raw)
}

/// Replace the home directory prefix with `~/`. Display other paths unchanged.
#[must_use]
pub fn home_relative_path(path: &Path) -> String {
    if let Some(home) = dirs::home_dir()
        && let Ok(rel) = path.strip_prefix(&home)
    {
        return format!("~/{}", rel.display());
    }
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::expand_home_path;

    #[test]
    fn expands_home_prefixes_when_home_is_available() {
        let home = dirs::home_dir();
        assert_eq!(
            expand_home_path("~"),
            home.clone().unwrap_or_else(|| PathBuf::from("~"))
        );
        assert_eq!(
            expand_home_path("~/src"),
            home.map_or_else(|| PathBuf::from("~/src"), |path| path.join("src"))
        );
        assert_eq!(expand_home_path("~other/src"), PathBuf::from("~other/src"));
        assert_eq!(expand_home_path("src"), PathBuf::from("src"));
    }
}
