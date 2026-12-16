//! Lexical reservation scopes and repository path comparison policy.

mod antichain;
mod path_parser;

use std::collections::HashMap;
use std::collections::HashSet;
use std::error::Error;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fs;
use std::path::Path;
use std::path::PathBuf;

pub(crate) use path_parser::DeclaredReservationScopeError;
use path_parser::ScopePathParser;

use crate::ids::ReservationScopePath;
use crate::ledger::FileOperationError;
use crate::ledger::ReservationScope;
use crate::ledger::ReservationScopeSet;
use crate::ledger::ScopeKind;
#[cfg(test)]
use crate::test_work;
#[cfg(test)]
use crate::test_work::Work;

pub(crate) const GIT_CONFIG_FILE_NAME: &str = "config";

/// Whether repository paths compare with their original component case.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PathCase {
    /// Compare each UTF-8 component exactly.
    Sensitive,
    /// Compare each UTF-8 component after Unicode lowercase folding.
    Insensitive,
}

/// A non-empty set of lexically valid scopes before antichain reduction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DeclaredReservationScopeSet(ReservationScopeSet);

impl PathCase {
    /// Read `core.ignoreCase` from the common git configuration without a subprocess.
    pub(crate) fn read(common_git_directory: &Path) -> Result<Self, PathCaseError> {
        let path = common_git_directory.join(GIT_CONFIG_FILE_NAME);
        let configuration = fs::read_to_string(&path)
            .map_err(PathCaseError::at("read the Git path-case policy", &path))?;
        parse_path_case(&configuration).map_err(|cause| {
            PathCaseError::new(
                "parse the Git path-case policy",
                &path,
                std::io::Error::other(cause),
            )
        })
    }

    pub(super) fn component_eq(self, left: &str, right: &str) -> bool {
        #[cfg(test)]
        test_work::record(Work::ScopeComparison);
        match self {
            Self::Sensitive => left == right,
            Self::Insensitive if left.is_ascii() && right.is_ascii() => {
                left.eq_ignore_ascii_case(right)
            },
            // String lowercase has contextual final-sigma rules; retain those exact semantics.
            Self::Insensitive if left.contains('Σ') || right.contains('Σ') => {
                left.to_lowercase() == right.to_lowercase()
            },
            Self::Insensitive => left
                .chars()
                .flat_map(char::to_lowercase)
                .eq(right.chars().flat_map(char::to_lowercase)),
        }
    }

    /// Spell a component so two components are `component_eq` exactly when their keys are equal.
    pub(super) fn component_key(self, component: &str) -> String {
        match self {
            Self::Sensitive => component.to_owned(),
            Self::Insensitive => component.to_lowercase(),
        }
    }
}

impl DeclaredReservationScopeSet {
    /// Build exact-file declarations from already validated repository paths.
    pub(crate) fn from_file_paths(
        paths: Vec<ReservationScopePath>,
    ) -> Result<Self, DeclaredReservationScopeSetError> {
        let scopes = paths
            .into_iter()
            .map(|path| ReservationScope {
                path,
                kind: ScopeKind::File,
            })
            .collect::<Vec<_>>();
        ReservationScopeSet::try_from(scopes)
            .map(Self)
            .map_err(|_| DeclaredReservationScopeSetError::Empty)
    }

    /// Parse literal paths and preserve their declared scope kinds.
    pub(crate) fn parse(
        paths: Vec<PathBuf>,
        default_kind: ScopeKind,
    ) -> Result<Self, DeclaredReservationScopeSetError> {
        Self::parse_paths(paths, default_kind, ScopePathParser::Literal)
    }

    /// Parse one scope per shell argument.
    pub(crate) fn parse_arguments(
        paths: Vec<PathBuf>,
        literal_paths: Vec<PathBuf>,
        default_kind: ScopeKind,
    ) -> Result<Self, DeclaredReservationScopeSetError> {
        let mut command_line = ScopePathParser::CommandLine;
        let scopes = paths
            .into_iter()
            .map(|path| command_line.parse(path, default_kind))
            .chain(
                literal_paths
                    .into_iter()
                    .map(|path| ScopePathParser::Literal.parse(path, default_kind)),
            )
            .collect::<Result<Vec<_>, _>>()?;
        ReservationScopeSet::try_from(scopes)
            .map(Self)
            .map_err(|_| DeclaredReservationScopeSetError::Empty)
    }

    fn parse_paths(
        paths: Vec<PathBuf>,
        default_kind: ScopeKind,
        mut parser: ScopePathParser,
    ) -> Result<Self, DeclaredReservationScopeSetError> {
        let scopes = paths
            .into_iter()
            .map(|path| parser.parse(path, default_kind))
            .collect::<Result<Vec<_>, _>>()?;
        ReservationScopeSet::try_from(scopes)
            .map(Self)
            .map_err(|_| DeclaredReservationScopeSetError::Empty)
    }

    /// Reduce the declared scopes to a minimal component antichain.
    pub(crate) fn into_minimal_antichain(self, path_case: PathCase) -> ReservationScopeSet {
        antichain::reduce(self.0, path_case)
    }

    /// Replace every caller-supplied kind with exact-file meaning before antichain reduction.
    pub(crate) fn into_exact_file_antichain(self, path_case: PathCase) -> ReservationScopeSet {
        let scopes = self
            .0
            .as_slice()
            .iter()
            .map(|scope| ReservationScope {
                path: scope.path.clone(),
                kind: ScopeKind::File,
            })
            .collect::<Vec<_>>();
        ReservationScopeSet::try_from(scopes)
            .map_or_else(|_| self.0, |scopes| antichain::reduce(scopes, path_case))
    }
}

impl ReservationScope {
    /// Return whether this scope conflicts with another scope.
    pub(crate) fn overlaps(&self, other: &Self, path_case: PathCase) -> bool {
        antichain::overlaps(self, other, path_case)
    }

    /// Return whether this scope contains all paths represented by another scope.
    pub(crate) fn contains(&self, other: &Self, path_case: PathCase) -> bool {
        antichain::contains(self, other, path_case)
    }

    /// Return whether the scope contains this Git path under the repository case policy.
    pub(crate) fn contains_file_path(&self, path: &[u8], path_case: PathCase) -> bool {
        self.covers_path_by(path, |scope_component, path_component| {
            let (Ok(scope_component), Ok(path_component)) = (
                str::from_utf8(scope_component),
                str::from_utf8(path_component),
            ) else {
                return false;
            };
            path_case.component_eq(scope_component, path_component)
        })
    }

    /// Spell each path component so two scopes share a path exactly when their keys are equal.
    pub(crate) fn component_keys(&self, path_case: PathCase) -> Vec<String> {
        antichain::component_keys(self, path_case)
    }
}

/// Borrowed declarations narrowed by their first path component and exact file spelling.
pub(crate) struct ScopeContainmentIndex<'scope> {
    by_first_component: HashMap<&'scope str, PathRootCoverage<'scope>>,
}

/// Exact files and containing trees beneath one shared first component.
#[derive(Default)]
struct PathRootCoverage<'scope> {
    files: HashSet<&'scope str>,
    trees: Vec<&'scope ReservationScope>,
}

impl<'scope> ScopeContainmentIndex<'scope> {
    pub(crate) fn new(scopes: impl Iterator<Item = &'scope ReservationScope>) -> Self {
        let mut by_first_component: HashMap<&str, PathRootCoverage<'scope>> = HashMap::new();
        for scope in scopes {
            let path = scope.path.as_str();
            let first = path.split_once('/').map_or(path, |(first, _)| first);
            let root = by_first_component.entry(first).or_default();
            match scope.kind {
                ScopeKind::File => {
                    root.files.insert(path);
                },
                ScopeKind::Tree => root.trees.push(scope),
            }
        }
        Self { by_first_component }
    }

    pub(crate) fn contains(&self, candidate: &ReservationScope) -> bool {
        let path = candidate.path.as_str();
        let first = path.split_once('/').map_or(path, |(first, _)| first);
        self.by_first_component.get(first).is_some_and(|root| {
            (candidate.kind == ScopeKind::File && root.files.contains(path))
                || root
                    .trees
                    .iter()
                    .any(|scope| scope.contains(candidate, PathCase::Sensitive))
        })
    }
}

impl ReservationScopeSet {
    /// Return a minimal component antichain under the repository's case policy.
    pub(crate) fn minimal_antichain(&self, path_case: PathCase) -> Self {
        antichain::reduce(self.clone(), path_case)
    }
}

pub(crate) type PathCaseError = FileOperationError;

/// A failure while constructing a non-empty declared scope set.
#[derive(Debug)]
pub(crate) enum DeclaredReservationScopeSetError {
    /// One path did not satisfy the lexical scope contract.
    InvalidScope(DeclaredReservationScopeError),
    /// No paths were provided.
    Empty,
}

impl Display for DeclaredReservationScopeSetError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidScope(error) => error.fmt(formatter),
            Self::Empty => formatter.write_str("provide at least one reservation path and retry"),
        }
    }
}

impl Error for DeclaredReservationScopeSetError {}

impl From<DeclaredReservationScopeError> for DeclaredReservationScopeSetError {
    fn from(error: DeclaredReservationScopeError) -> Self { Self::InvalidScope(error) }
}

fn parse_path_case(configuration: &str) -> Result<PathCase, String> {
    let mut in_core_section = false;
    let mut path_case = PathCase::Sensitive;
    for line in configuration.lines() {
        let line = line
            .split_once(['#', ';'])
            .map_or(line, |(before_comment, _)| before_comment)
            .trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_core_section = line[1..line.len() - 1].trim().eq_ignore_ascii_case("core");
            continue;
        }
        if !in_core_section || line.is_empty() {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            if line.eq_ignore_ascii_case("ignorecase") {
                path_case = PathCase::Insensitive;
            }
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("ignorecase") {
            continue;
        }
        path_case = match value.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" | "1" => PathCase::Insensitive,
            "false" | "no" | "off" | "0" => PathCase::Sensitive,
            _ => {
                return Err(format!(
                    "invalid core.ignoreCase Boolean value: {}",
                    value.trim()
                ));
            },
        };
    }
    Ok(path_case)
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::path::PathBuf;

    use super::DeclaredReservationScopeSet;
    use super::PathCase;
    use super::parse_path_case;
    use crate::git::GitError;
    use crate::ledger::ReservationScope;
    use crate::ledger::ScopeKind;

    #[test]
    fn path_case_errors_distinguish_read_and_parse() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let path = root.path().join(super::GIT_CONFIG_FILE_NAME);
        let cause = std::fs::read(&path)
            .err()
            .ok_or("expected missing config")?;
        let read = PathCase::read(root.path())
            .err()
            .ok_or("expected read failure")?;
        assert_eq!(
            read.to_string(),
            format!(
                "Cannot read the Git path-case policy at {}: {cause}",
                path.display()
            )
        );
        assert_eq!(
            GitError::PathCase(read).to_string(),
            format!(
                "Cannot read the Git path-case policy at {}: {cause}",
                path.display()
            )
        );
        std::fs::write(&path, "[core]\nignoreCase = invalid\n")?;
        let parse = PathCase::read(root.path())
            .err()
            .ok_or("expected parse failure")?;
        assert_eq!(
            parse.to_string(),
            format!(
                "Cannot parse the Git path-case policy at {}: invalid core.ignoreCase Boolean value: invalid",
                path.display()
            )
        );
        Ok(())
    }

    #[test]
    fn parsing_is_lexical_and_accepts_future_paths() {
        let scopes = DeclaredReservationScopeSet::parse(
            vec![PathBuf::from("file:future/generated.rs")],
            ScopeKind::Tree,
        )
        .expect("future path should parse")
        .into_minimal_antichain(PathCase::Sensitive);

        assert_eq!(scopes.as_slice()[0].kind, ScopeKind::File);
        for invalid in ["../outside", "/absolute", "tree:crates/../outside"] {
            assert!(
                DeclaredReservationScopeSet::parse(vec![PathBuf::from(invalid)], ScopeKind::Tree)
                    .is_err()
            );
        }
    }

    #[test]
    fn component_ancestry_does_not_treat_siblings_as_prefixes() {
        let left = reservation_scope("crates/hana_kana", ScopeKind::Tree);
        let right = reservation_scope("crates/hana_kana_extra", ScopeKind::Tree);

        assert!(!left.overlaps(&right, PathCase::Sensitive));
    }

    #[test]
    fn file_and_tree_scopes_differ_for_descendants() {
        let descendant = reservation_scope("generated/child.rs", ScopeKind::File);
        for (kind, expected_overlap) in [(ScopeKind::File, false), (ScopeKind::Tree, true)] {
            let parent = reservation_scope("generated", kind);
            assert_eq!(
                parent.overlaps(&descendant, PathCase::Sensitive),
                expected_overlap
            );
            assert_eq!(
                descendant.overlaps(&parent, PathCase::Sensitive),
                expected_overlap
            );
        }
    }

    #[test]
    fn case_insensitive_comparison_blocks_component_case_variants() {
        let left = reservation_scope("Crates/Hana", ScopeKind::Tree);
        let right = reservation_scope("crates/hana/src/lib.rs", ScopeKind::File);

        assert!(left.overlaps(&right, PathCase::Insensitive));
        assert!(!left.overlaps(&right, PathCase::Sensitive));
    }

    #[test]
    fn bare_ignore_case_key_enables_case_insensitive_comparison() {
        let path_case = parse_path_case("[core]\nignorecase\n")
            .expect("bare ignoreCase should be a valid Boolean true");

        assert_eq!(path_case, PathCase::Insensitive);
    }

    fn reservation_scope(path: &str, kind: ScopeKind) -> ReservationScope {
        DeclaredReservationScopeSet::parse(vec![PathBuf::from(path)], kind)
            .expect("scope should parse")
            .into_minimal_antichain(PathCase::Sensitive)
            .as_slice()[0]
            .clone()
    }
}
