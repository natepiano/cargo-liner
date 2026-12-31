use std::path::Component;
use std::path::Path;

use serde::Deserialize;
use serde::Serialize;
use tui_pane::PERF_LOG_TARGET;

use super::constants::GIT_CHECK_IGNORE_COMMAND;
use super::constants::GIT_DIFF_COMMAND;
use super::constants::GIT_DIFF_INDEX_COMMAND;
use super::constants::GIT_DOUBLE_DASH_ARG;
use super::constants::GIT_EXCLUDE_STANDARD_ARG;
use super::constants::GIT_HEAD;
use super::constants::GIT_IGNORED_STATUS_CODE;
use super::constants::GIT_LITERAL_PATHSPEC_PREFIX;
use super::constants::GIT_LS_FILES_COMMAND;
use super::constants::GIT_NAME_ONLY_ARG;
use super::constants::GIT_NO_EXT_DIFF_ARG;
use super::constants::GIT_NULL_ARG;
use super::constants::GIT_OTHERS_ARG;
use super::constants::GIT_QUIET_ARG;
use super::constants::GIT_QUIET_SHORT_ARG;
use super::constants::GIT_STATUS_COMMAND;
use super::constants::GIT_STATUS_IGNORED_MATCHING_ARG;
use super::constants::GIT_STATUS_PORCELAIN_V1_ARG;
use super::constants::GIT_STATUS_UNTRACKED_ALL_ARG;
use super::constants::GIT_UNTRACKED_STATUS_CODE;
use super::head_state::HeadState;
use super::support;
use super::support::GitAnswer;
use crate::constants::GIT_STATUS_CLEAN;
use crate::constants::GIT_STATUS_MODIFIED;
use crate::constants::GIT_STATUS_UNREADABLE;
use crate::constants::GIT_STATUS_UNTRACKED;
use crate::constants::GIT_UNREADABLE_LABEL;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum GitStatus {
    Unreadable,
    Clean,
    Modified,
    Untracked,
    Ignored,
}

impl GitStatus {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Unreadable => GIT_UNREADABLE_LABEL,
            Self::Clean => "clean",
            Self::Modified => "modified",
            Self::Untracked => "untracked",
            Self::Ignored => "ignored",
        }
    }

    pub(crate) const fn icon(self) -> &'static str {
        match self {
            Self::Unreadable => GIT_STATUS_UNREADABLE,
            Self::Clean => GIT_STATUS_CLEAN,
            Self::Modified => GIT_STATUS_MODIFIED,
            Self::Untracked => GIT_STATUS_UNTRACKED,
            Self::Ignored => "",
        }
    }

    pub(crate) fn label_with_icon(self) -> String {
        let icon = self.icon();
        if icon.is_empty() {
            self.label().to_string()
        } else {
            format!("{icon} {}", self.label())
        }
    }
}

/// What the change probe in `tracked_change` proves about tracked paths.
enum TrackedChange {
    /// A tracked path differs from `HEAD`.
    Found,
    /// No index entry differs from `HEAD`, and no file stat differs from the index.
    Absent,
    /// The probe failed, or its first listed path differs only in its file stat.
    Unproved,
}

/// Get git path state when the repo root is already known, avoiding a
/// redundant `git_repo_root()` call.
pub(super) fn get_git_status(project_dir: &Path, repo_root: &Path, head: &HeadState) -> GitStatus {
    let started = std::time::Instant::now();
    let state = read_git_status(project_dir, repo_root, head);
    tracing::trace!(
        target: PERF_LOG_TARGET,
        elapsed_ms = tui_pane::perf_log_ms(started.elapsed().as_millis()),
        repo_root = %repo_root.display(),
        project_dir = %project_dir.display(),
        state = %state.label(),
        "git_status_single"
    );
    state
}

/// The state needs only one real change. `HEAD` with a commit lets
/// `tracked_change` stop at the first changed path, so Git does not read or
/// filter every modified file. Each other answer gets the full `git status`.
fn read_git_status(project_dir: &Path, repo_root: &Path, head: &HeadState) -> GitStatus {
    let relative_path = relative_git_path(repo_root, project_dir);
    if relative_path != "." {
        match support::git_answer_logged(
            repo_root,
            "check_ignore",
            &[
                GIT_CHECK_IGNORE_COMMAND,
                GIT_QUIET_SHORT_ARG,
                GIT_DOUBLE_DASH_ARG,
                &relative_path,
            ],
        ) {
            Ok(GitAnswer::Yes(_)) => return GitStatus::Ignored,
            Ok(GitAnswer::No) => {},
            Err(_) => return GitStatus::Unreadable,
        }
    }
    match head {
        HeadState::Branch(_) | HeadState::Detached { .. } => {
            match tracked_change(repo_root, &relative_path) {
                TrackedChange::Found => GitStatus::Modified,
                TrackedChange::Absent => untracked_status(repo_root, &relative_path),
                TrackedChange::Unproved => full_git_status(repo_root, &relative_path),
            }
        },
        HeadState::Unborn | HeadState::Unreadable => full_git_status(repo_root, &relative_path),
    }
}

/// `git diff-index HEAD` lists each path whose index entry differs from `HEAD`
/// or whose file stat differs from the index. It reads file content only for an
/// index entry that is as new as the index itself.
/// `git diff --quiet HEAD` then reads only the first listed path.
fn tracked_change(repo_root: &Path, relative_path: &str) -> TrackedChange {
    let Ok(listed) = support::git_output_logged(
        repo_root,
        "diff_index_changes",
        &[
            GIT_DIFF_INDEX_COMMAND,
            GIT_NAME_ONLY_ARG,
            GIT_NULL_ARG,
            GIT_HEAD,
            GIT_DOUBLE_DASH_ARG,
            relative_path,
        ],
    ) else {
        return TrackedChange::Unproved;
    };
    let Some(first_path) = listed.nul_paths().next() else {
        return TrackedChange::Absent;
    };
    let pathspec = format!("{GIT_LITERAL_PATHSPEC_PREFIX}{}", first_path.display());
    match support::git_answer_logged(
        repo_root,
        "diff_first_change",
        &[
            GIT_DIFF_COMMAND,
            GIT_QUIET_ARG,
            GIT_NO_EXT_DIFF_ARG,
            GIT_HEAD,
            GIT_DOUBLE_DASH_ARG,
            &pathspec,
        ],
    ) {
        Ok(GitAnswer::No) => TrackedChange::Found,
        Ok(GitAnswer::Yes(_)) | Err(_) => TrackedChange::Unproved,
    }
}

fn untracked_status(repo_root: &Path, relative_path: &str) -> GitStatus {
    support::git_output_logged(
        repo_root,
        "untracked_paths",
        &[
            GIT_LS_FILES_COMMAND,
            GIT_OTHERS_ARG,
            GIT_EXCLUDE_STANDARD_ARG,
            GIT_NULL_ARG,
            GIT_DOUBLE_DASH_ARG,
            relative_path,
        ],
    )
    .map_or(GitStatus::Unreadable, |stdout| {
        if stdout.nul_paths().next().is_some() {
            GitStatus::Untracked
        } else {
            GitStatus::Clean
        }
    })
}

fn full_git_status(repo_root: &Path, relative_path: &str) -> GitStatus {
    let Ok(stdout) = support::git_output_logged(
        repo_root,
        "status",
        &[
            GIT_STATUS_COMMAND,
            GIT_STATUS_PORCELAIN_V1_ARG,
            GIT_STATUS_IGNORED_MATCHING_ARG,
            GIT_STATUS_UNTRACKED_ALL_ARG,
            GIT_DOUBLE_DASH_ARG,
            relative_path,
        ],
    ) else {
        return GitStatus::Unreadable;
    };
    let mut status = GitStatus::Clean;
    for line in stdout.lines().filter(|line| line.len() >= 3) {
        let status_code = &line[..2];
        match status_code {
            GIT_IGNORED_STATUS_CODE => {},
            GIT_UNTRACKED_STATUS_CODE => {
                if status != GitStatus::Modified {
                    status = GitStatus::Untracked;
                }
            },
            _ => status = GitStatus::Modified,
        }
    }
    status
}

fn relative_git_path(repo_root: &Path, project_dir: &Path) -> String {
    project_dir.strip_prefix(repo_root).ok().map_or_else(
        || ".".to_string(),
        |path| {
            let normalized = path
                .components()
                .filter_map(|component| match component {
                    Component::Normal(segment) => Some(segment.to_string_lossy().to_string()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("/");
            if normalized.is_empty() {
                ".".to_string()
            } else {
                normalized
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::Mutex;

    use anyhow::Context;
    use tracing::Event;
    use tracing::Metadata;
    use tracing::Subscriber;
    use tracing::field::Field;
    use tracing::field::Visit;
    use tracing::span::Attributes;
    use tracing::span::Id;
    use tracing::span::Record;

    use super::*;
    use crate::project::git::head_state;
    use crate::project::git::support::committed_repo;
    use crate::project::git::support::run_git;

    #[derive(Clone, Default)]
    struct GitStatusTrace {
        events: Arc<Mutex<Vec<String>>>,
    }

    impl Subscriber for GitStatusTrace {
        fn enabled(&self, _: &Metadata<'_>) -> bool { true }
        fn new_span(&self, _: &Attributes<'_>) -> Id { tracing::span::Id::from_u64(1) }
        fn record(&self, _: &Id, _: &Record<'_>) {}
        fn record_follows_from(&self, _: &Id, _: &Id) {}
        fn enter(&self, _: &Id) {}
        fn exit(&self, _: &Id) {}
        fn event(&self, event: &Event<'_>) {
            if event.metadata().target() == PERF_LOG_TARGET {
                let mut fields = TraceFields::default();
                event.record(&mut fields);
                let events = self.events.lock();
                assert!(events.is_ok(), "trace lock");
                if let Ok(mut events) = events {
                    events.push(fields.message);
                }
            }
        }
    }

    #[derive(Default)]
    struct TraceFields {
        message: String,
    }

    impl Visit for TraceFields {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" {
                self.message = format!("{value:?}");
            }
        }
    }

    #[test]
    fn ignored_git_path_emits_one_status_performance_trace() -> anyhow::Result<()> {
        let repo = tempfile::tempdir().context("fixture")?;
        crate::test_support::init_git_repo(repo.path());
        let ignored = repo.path().join("ignored");
        std::fs::create_dir(&ignored).context("ignored directory")?;
        std::fs::write(repo.path().join(".gitignore"), "ignored/\n").context("ignore rule")?;
        let trace = GitStatusTrace::default();
        tracing::subscriber::with_default(trace.clone(), || {
            assert_eq!(
                get_git_status(
                    &ignored,
                    repo.path(),
                    &head_state::resolve_head_state(repo.path())
                ),
                GitStatus::Ignored
            );
        });
        let events = trace.events.lock().ok().context("trace lock")?;
        assert_eq!(
            events
                .iter()
                .filter(|message| message.as_str() == "git_status_single")
                .count(),
            1
        );
        Ok(())
    }

    #[test]
    fn git_status_of_an_unreadable_checkout_is_unreadable_not_clean() -> anyhow::Result<()> {
        let repo = tempfile::tempdir().context("fixture")?;
        crate::test_support::init_git_repo(repo.path());
        std::fs::create_dir(repo.path().join("member")).context("member")?;
        std::fs::write(repo.path().join(".git/HEAD"), "garbage\n").context("corrupt HEAD")?;
        assert_eq!(
            get_git_status(
                repo.path(),
                repo.path(),
                &head_state::resolve_head_state(repo.path())
            ),
            GitStatus::Unreadable
        );
        assert_eq!(
            get_git_status(
                &repo.path().join("member"),
                repo.path(),
                &head_state::resolve_head_state(repo.path())
            ),
            GitStatus::Unreadable
        );
        Ok(())
    }

    fn status_of(project_dir: &Path, repo_root: &Path) -> GitStatus {
        get_git_status(
            project_dir,
            repo_root,
            &head_state::resolve_head_state(repo_root),
        )
    }

    #[test]
    fn modified_status_filters_only_one_changed_file() -> anyhow::Result<()> {
        let repo = committed_repo(&[
            (".gitattributes", "*.md filter=count\n"),
            ("a.md", "a\n"),
            ("b.md", "b\n"),
            ("c.md", "c\n"),
            ("d.md", "d\n"),
        ]);
        let counter = tempfile::tempdir().context("counter")?;
        let count_file = counter.path().join("count");
        let script = counter.path().join("count.sh");
        std::fs::write(
            &script,
            format!("echo x >> '{}'\nexec cat\n", count_file.display()),
        )
        .context("filter script")?;
        let filter = format!("sh '{}'", script.display());
        run_git(repo.path(), &["config", "filter.count.clean", &filter]);
        // A change of the same size makes `git status` read and filter each file.
        for (name, text) in [
            ("a.md", "A\n"),
            ("b.md", "B\n"),
            ("c.md", "C\n"),
            ("d.md", "D\n"),
        ] {
            std::fs::write(repo.path().join(name), text).context("modify")?;
        }

        assert_eq!(status_of(repo.path(), repo.path()), GitStatus::Modified);
        let filter_runs = std::fs::read_to_string(&count_file)
            .unwrap_or_default()
            .lines()
            .count();
        assert!(filter_runs <= 1, "the clean filter ran {filter_runs} times");
        Ok(())
    }

    #[test]
    fn staged_change_reverted_in_the_worktree_is_modified() -> anyhow::Result<()> {
        let repo = committed_repo(&[("lib.rs", "one\n")]);
        std::fs::write(repo.path().join("lib.rs"), "two\n").context("modify")?;
        run_git(repo.path(), &["add", "lib.rs"]);
        std::fs::write(repo.path().join("lib.rs"), "one\n").context("revert")?;
        assert_eq!(status_of(repo.path(), repo.path()), GitStatus::Modified);
        Ok(())
    }

    #[test]
    fn untracked_file_alone_is_untracked() -> anyhow::Result<()> {
        let repo = committed_repo(&[("lib.rs", "one\n")]);
        std::fs::write(repo.path().join("new.rs"), "new\n").context("untracked")?;
        assert_eq!(status_of(repo.path(), repo.path()), GitStatus::Untracked);
        Ok(())
    }

    #[test]
    fn rewritten_file_with_the_same_content_is_clean() -> anyhow::Result<()> {
        let repo = committed_repo(&[("lib.rs", "one\n")]);
        assert_eq!(status_of(repo.path(), repo.path()), GitStatus::Clean);
        std::fs::write(repo.path().join("lib.rs"), "one\n").context("rewrite")?;
        assert_eq!(status_of(repo.path(), repo.path()), GitStatus::Clean);
        Ok(())
    }

    #[test]
    fn change_outside_a_member_leaves_the_member_clean() -> anyhow::Result<()> {
        let repo = committed_repo(&[("member/lib.rs", "one\n"), ("other.rs", "one\n")]);
        std::fs::write(repo.path().join("other.rs"), "two\n").context("modify")?;
        std::fs::write(repo.path().join("new.rs"), "new\n").context("untracked")?;
        assert_eq!(
            status_of(&repo.path().join("member"), repo.path()),
            GitStatus::Clean
        );
        assert_eq!(status_of(repo.path(), repo.path()), GitStatus::Modified);
        Ok(())
    }
}
