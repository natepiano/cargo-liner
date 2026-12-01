//! Read the listed commit and the legacy listed-site projection.

use std::collections::BTreeSet;
use std::path::Path;

use rusqlite::Connection;
use rusqlite::Error;
use rusqlite::Row;
use serde::Serialize;

use super::catalog::Catalog;
use super::catalog::Rule;
use super::failure::SitesFailure;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::ledger_read::LedgerReadFailure;
use crate::ledger_read::LedgerSnapshot;

#[derive(Debug, thiserror::Error)]
pub(crate) enum SitesLedgerFailure {
    #[error(transparent)]
    Snapshot(#[from] LedgerReadFailure),
    #[error("cannot query the sites ledger")]
    Query(#[from] Error),
    #[error(
        "UNIQUE constraint failed: listed_rules.rule, listed_rules.rule_blob, listed_rules.tip"
    )]
    DuplicateListedRule,
    #[error("synced commit {0} is unavailable")]
    UnresolvedTip(String),
    #[error("commit {0} is unavailable")]
    UnresolvedCommit(String),
    #[error(transparent)]
    Source(#[from] FindingSourceFailure),
}

/// One listed-site coordinate and its display text.
#[derive(Clone, Ord, PartialOrd, Eq, PartialEq, serde::Deserialize, Serialize)]
pub(crate) struct ListedCoordinate {
    pub(crate) path: String,
    pub(super) line: usize,
    pub(super) text: String,
}

impl ListedCoordinate {
    pub(super) fn read(row: &Row<'_>, column: usize) -> Result<Self, Error> {
        let line: i64 = row.get(column + 1)?;
        Ok(Self {
            path: row.get(column)?,
            line: usize::try_from(line)
                .map_err(|_| Error::IntegralValueOutOfRange(column + 1, line))?,
            text: row.get(column + 2)?,
        })
    }
}

pub(super) enum ListedHistory {
    Enumerate,
    UseLegacy(Vec<ListedCoordinate>),
}

/// The commit whose sites a request lists.
pub(super) enum ListedTip {
    /// The ledger's synced commit.
    Synced,
    /// A commit that the caller names, such as the tip that Python `set_tip` lists before the
    /// `sync` row names it.
    Commit(String),
}

impl ListedTip {
    /// Read the ledger with the listed commit resolved to its full object name.
    pub(super) fn read<R>(
        &self,
        path: &Path,
        source: &mut FindingSource<'_>,
        mut read: impl FnMut(&Connection, &str, &mut FindingSource<'_>) -> Result<R, SitesFailure>,
    ) -> Result<R, SitesFailure> {
        let mut listed = |connection: &Connection, revision: &str| {
            let CommitResolution::Resolved(commit) = source
                .resolve_commit(revision)
                .map_err(SitesLedgerFailure::from)?
            else {
                return Err(self.unresolved(revision).into());
            };
            let commit = commit.clone();
            read(connection, &commit, source)
        };
        match self {
            Self::Synced => LedgerSnapshot::read(path, listed),
            Self::Commit(commit) => {
                LedgerSnapshot::read_projection(path, |connection| listed(connection, commit))
            },
        }
    }

    fn unresolved(&self, revision: &str) -> SitesLedgerFailure {
        match self {
            Self::Synced => SitesLedgerFailure::UnresolvedTip(revision.to_owned()),
            Self::Commit(_) => SitesLedgerFailure::UnresolvedCommit(revision.to_owned()),
        }
    }
}

pub(super) struct SitesLedger {
    pub(super) tip:     String,
    pub(super) history: ListedHistory,
}

impl SitesLedger {
    pub(super) fn read(
        path: &Path,
        catalog: &Catalog,
        rule: &Rule,
        tip: &ListedTip,
        source: &mut FindingSource<'_>,
    ) -> Result<Self, SitesFailure> {
        tip.read(path, source, |connection, commit, _| {
            let history = if rule.listing.enumerates_sites()
                && matches!(
                    listing_source(connection, catalog, commit)
                        .map_err(SitesLedgerFailure::from)?,
                    ListedMembership::KeepRows
                ) {
                let mut statement = connection
                    .prepare(
                        "SELECT path,line,text FROM listed_sites WHERE rule=?1 AND tip=?2
                     ORDER BY path,line,text",
                    )
                    .map_err(SitesLedgerFailure::from)?;
                ListedHistory::UseLegacy(
                    statement
                        .query_map([rule.id.as_str(), commit], |row| {
                            ListedCoordinate::read(row, 0)
                        })
                        .and_then(Iterator::collect)
                        .map_err(SitesLedgerFailure::from)?,
                )
            } else {
                ListedHistory::Enumerate
            };
            Ok(Self {
                tip: commit.to_owned(),
                history,
            })
        })
    }
}

pub(super) enum ListedMembership {
    KeepRows,
    Enumerate,
}

pub(super) fn listing_source(
    connection: &Connection,
    catalog: &Catalog,
    tip: &str,
) -> Result<ListedMembership, Error> {
    let mut statement =
        connection.prepare("SELECT rule,rule_blob FROM listed_rules WHERE tip=?1")?;
    let markers = statement
        .query_map([tip], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<BTreeSet<_>, _>>()?;
    let pins: BTreeSet<_> = catalog.listing_pins().collect();
    if markers.is_empty() && pins.is_empty() {
        return Ok(ListedMembership::KeepRows);
    }
    if !markers
        .iter()
        .map(|(rule, blob)| (rule.as_str(), blob.as_str()))
        .eq(pins.iter().copied())
    {
        return Ok(ListedMembership::Enumerate);
    }
    let exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='refill_candidates')",
        [],
        |row| row.get(0),
    )?;
    if !exists {
        return Ok(ListedMembership::KeepRows);
    }
    let uncached = connection.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM refill_candidates
         WHERE CASE WHEN json_valid(catalog)
               THEN json_extract(catalog,'$[0]')=?1 AND json_extract(catalog,'$[1]')=?2
               ELSE 0 END)",
        [&catalog.checkout, &catalog.global],
        |row| row.get(0),
    )?;
    Ok(if uncached {
        ListedMembership::KeepRows
    } else {
        ListedMembership::Enumerate
    })
}

pub(super) fn validate_listing_keys(catalog: &Catalog) -> Result<(), SitesLedgerFailure> {
    let mut pins = BTreeSet::new();
    if catalog.listing_pins().any(|pin| !pins.insert(pin)) {
        return Err(SitesLedgerFailure::DuplicateListedRule);
    }
    Ok(())
}
