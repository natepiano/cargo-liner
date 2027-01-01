use serde::Serialize;

/// `BisectVariable` identifies the required revision and step counts in Git output.
enum BisectVariable<'a> {
    Revisions(&'a str),
    Steps(&'a str),
    Unrelated,
}

impl<'a> From<&'a str> for BisectVariable<'a> {
    fn from(line: &'a str) -> Self {
        line.strip_prefix("bisect_nr=").map_or_else(
            || {
                line.strip_prefix("bisect_steps=")
                    .map_or(Self::Unrelated, Self::Steps)
            },
            Self::Revisions,
        )
    }
}

/// Progress of an in-flight `git bisect`.
///
/// `git bisect` checks out each candidate in detached `HEAD`, so this is
/// the only context where the Git pane reports position-in-history rather
/// than just the detached SHA.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum BisectProgress {
    /// Bisect started, but a known-good and known-bad commit are not both
    /// marked yet, so git cannot estimate the remaining work.
    Awaiting,
    /// Git could not read or estimate the active bisect.
    Unreadable,
    /// Narrowing the range, carrying git's own remaining-work estimate:
    /// `revisions` left to test and the rough `steps` count.
    Narrowing { revisions: usize, steps: usize },
}

/// Parse the `bisect_nr` (revisions left) and `bisect_steps` (rough step
/// count) fields from `git rev-list --bisect-vars` output. `None` if
/// either field is absent or unparseable.
pub(super) fn parse_bisect_vars(stdout: &str) -> Option<BisectProgress> {
    let mut revisions = None;
    let mut steps = None;
    for line in stdout.lines() {
        match BisectVariable::from(line) {
            BisectVariable::Revisions(value) => revisions = value.trim().parse::<usize>().ok(),
            BisectVariable::Steps(value) => steps = value.trim().parse::<usize>().ok(),
            BisectVariable::Unrelated => {},
        }
    }
    Some(BisectProgress::Narrowing {
        revisions: revisions?,
        steps:     steps?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_bisect_vars_reads_nr_and_steps() {
        let stdout = "\
bisect_rev=abc123
bisect_nr=6
bisect_steps=3
bisect_good=def456
bisect_bad=789abc
bisect_all=13
";
        assert_eq!(
            parse_bisect_vars(stdout),
            Some(BisectProgress::Narrowing {
                revisions: 6,
                steps:     3,
            })
        );
    }

    #[test]
    fn parse_bisect_vars_missing_field_is_none() {
        assert_eq!(parse_bisect_vars("bisect_nr=6\n"), None);
        assert_eq!(parse_bisect_vars(""), None);
    }
}
