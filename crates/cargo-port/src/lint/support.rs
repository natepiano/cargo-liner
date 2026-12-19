use std::path::Path;

use crate::cache_paths;
use crate::constants::LINTS_CACHE_DIR;

pub(super) fn assert_not_default_user_cache_root(cache_root: &Path) {
    let default_lint_root = cache_paths::default_app_cache_root().join(LINTS_CACHE_DIR);
    assert_ne!(
        cache_root,
        default_lint_root.as_path(),
        "tests must write lint artifacts under a temp cache root, not {}",
        default_lint_root.display(),
    );
}
