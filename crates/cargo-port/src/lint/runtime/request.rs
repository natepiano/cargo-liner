use super::AbsolutePath;
use super::CARGO_TOML;
use super::LintConfig;
use super::Path;
use super::project;

#[derive(Clone)]
pub struct RegisterProjectRequest {
    pub project_label:       String,
    pub abs_path:            AbsolutePath,
    pub linked_primary_root: Option<AbsolutePath>,
}

impl RegisterProjectRequest {
    pub fn new(project_label: impl Into<String>, abs_path: AbsolutePath) -> Self {
        Self {
            project_label: project_label.into(),
            abs_path,
            linked_primary_root: None,
        }
    }

    pub fn with_linked_primary_root(mut self, primary_root: Option<AbsolutePath>) -> Self {
        self.linked_primary_root = primary_root;
        self
    }
}

pub fn project_is_eligible(
    lint_config: &LintConfig,
    project_label: &str,
    abs_path: &Path,
    is_rust: bool,
) -> bool {
    if !is_rust {
        return false;
    }
    should_watch_project(
        lint_config,
        &RegisterProjectRequest::new(project_label, AbsolutePath::from(abs_path)),
    )
}

pub(super) fn project_still_runnable(project_root: &Path) -> bool {
    project_root.is_dir() && project_root.join(CARGO_TOML).is_file()
}

pub(super) fn should_watch_project(lint: &LintConfig, request: &RegisterProjectRequest) -> bool {
    if !request.abs_path.join(CARGO_TOML).is_file() {
        return false;
    }
    if !request_matches_prefixes(&lint.include, request, false) {
        return false;
    }
    !request_matches_prefixes(&lint.exclude, request, false)
}

fn request_matches_prefixes(
    prefixes: &[String],
    request: &RegisterProjectRequest,
    empty_means_match: bool,
) -> bool {
    matches_prefixes(
        prefixes,
        &request.project_label,
        &request.abs_path,
        empty_means_match,
    ) || request.linked_primary_root.as_ref().is_some_and(|root| {
        let label = project::home_relative_path(root);
        matches_prefixes(prefixes, &label, root, false)
    })
}

fn matches_prefixes(
    prefixes: &[String],
    project_label: &str,
    abs_path: &Path,
    empty_means_match: bool,
) -> bool {
    if prefixes.is_empty() {
        return empty_means_match;
    }
    let abs = abs_path.to_string_lossy();
    prefixes.iter().any(|prefix| {
        project_label.starts_with(prefix)
            || abs.starts_with(prefix)
            || project_label
                .split('/')
                .any(|part| !part.is_empty() && part.starts_with(prefix))
            || abs_path
                .components()
                .filter_map(|component| component.as_os_str().to_str())
                .any(|part| !part.is_empty() && part.starts_with(prefix))
    })
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use super::AbsolutePath;
    use super::LintConfig;
    use super::RegisterProjectRequest;
    use super::project_is_eligible;
    use super::should_watch_project;
    use crate::config::LintIndicator;

    #[test]
    fn non_rust_projects_are_never_watched() {
        let project_dir = tempfile::tempdir().expect("tempdir");
        assert!(!project_is_eligible(
            &LintConfig::default(),
            "~/rust/not-rust",
            project_dir.path(),
            false
        ));
    }

    #[test]
    fn include_and_exclude_filters_match_display_or_absolute_paths() {
        let project_dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            project_dir.path().join("Cargo.toml"),
            "[package]\nname='demo'\nversion='0.1.0'\n",
        )
        .expect("write manifest");
        let lint = LintConfig {
            enabled: LintIndicator::Enabled,
            include: vec!["~/rust/demo".to_string()],
            exclude: vec![project_dir.path().to_string_lossy().to_string()],
            commands: Vec::new(),
            ..LintConfig::default()
        };

        let req =
            RegisterProjectRequest::new("~/rust/demo", AbsolutePath::from(project_dir.path()));
        assert!(!should_watch_project(&lint, &req));

        let lint = LintConfig {
            exclude: Vec::new(),
            ..lint
        };
        assert!(should_watch_project(&lint, &req));
    }

    #[test]
    fn include_filters_match_project_name_prefixes() {
        let project_dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            project_dir.path().join("Cargo.toml"),
            "[package]\nname='demo'\nversion='0.1.0'\n",
        )
        .expect("write manifest");

        let lint = LintConfig {
            enabled: LintIndicator::Enabled,
            include: vec!["bevy_lagrange".to_string()],
            exclude: Vec::new(),
            commands: Vec::new(),
            ..LintConfig::default()
        };

        let abs_path = AbsolutePath::from(project_dir.path());
        let direct = RegisterProjectRequest::new("~/rust/bevy_lagrange", abs_path.clone());
        let worktree = RegisterProjectRequest::new("~/rust/bevy_lagrange_style_fix", abs_path);

        assert!(should_watch_project(&lint, &direct));
        assert!(should_watch_project(&lint, &worktree));
    }

    #[test]
    fn include_filters_match_linked_worktree_primary_root() {
        let project_dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            project_dir.path().join("Cargo.toml"),
            "[workspace]\nmembers=[]\n",
        )
        .expect("write manifest");
        let primary_root = AbsolutePath::from(project_dir.path().join("bevy_hana"));

        let lint = LintConfig {
            enabled: LintIndicator::Enabled,
            include: vec!["bevy_hana".to_string()],
            exclude: Vec::new(),
            commands: Vec::new(),
            ..LintConfig::default()
        };
        let request =
            RegisterProjectRequest::new("~/rust/test", AbsolutePath::from(project_dir.path()))
                .with_linked_primary_root(Some(primary_root));

        assert!(should_watch_project(&lint, &request));
    }

    #[test]
    fn empty_allow_list_watches_no_projects() {
        let project_dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            project_dir.path().join("Cargo.toml"),
            "[package]\nname='demo'\nversion='0.1.0'\n",
        )
        .expect("write manifest");
        let req =
            RegisterProjectRequest::new("~/rust/demo", AbsolutePath::from(project_dir.path()));
        assert!(!should_watch_project(&LintConfig::default(), &req));
    }
}
