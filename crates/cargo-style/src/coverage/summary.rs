//! Key, read and store the coverage of one request shape in the selection database.

use rusqlite::Connection;
use serde::Serialize;
use sha2::Digest as _;
use sha2::Sha256;

use super::CoverageError;
use super::CoverageFilter;
use super::CrateFilter;
use super::ReplyDetail;
use super::RuleFilter;
use super::constants::CELL_SUMMARY_VERSION;
use super::lint;
use crate::finding_source::FindingSource;
use crate::ledger_read::LedgerRevision;
use crate::outside_reads;
use crate::sites;
use crate::sites::SummaryKey;
use crate::stage_times::Miss;
use crate::stage_times::Reuse;
use crate::support::digest_encoding;

/// The request shape that one stored summary answers. Each shape keeps one row, so two
/// ledgers of one repository replace each other's rows; the ledger revision keeps each row
/// correct.
#[derive(Serialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub(super) enum SummaryRequest<'a> {
    /// A `coverage` reply with its filters.
    Coverage {
        rule:   Option<&'a str>,
        member: Option<&'a str>,
        cells:  bool,
    },
    /// The full cell projection that `queue` and `next` read.
    Cells,
}

impl<'a> SummaryRequest<'a> {
    pub(super) fn coverage(filter: &'a CoverageFilter) -> Self {
        Self::Coverage {
            rule:   match &filter.rule_filter {
                RuleFilter::All => None,
                RuleFilter::Named(rule) => Some(rule),
            },
            member: match &filter.crate_filter {
                CrateFilter::WholeRepository => None,
                CrateFilter::Member(member) => Some(member),
            },
            cells:  matches!(filter.detail, ReplyDetail::WithCells),
        }
    }
}

/// The inputs of a stored summary that the request itself does not name.
pub(super) struct SummaryInputs<'a> {
    /// The key of the site membership at the synced tip: tree, rules and tools.
    pub(super) membership: &'a SummaryKey,
    /// The digest of the rule policy and pin identities that the cells compare.
    pub(super) rules:      &'a str,
    pub(super) synced_tip: &'a str,
}

/// Where one request reads and stores its summary.
pub(super) enum CellSummary {
    Keyed { request: String, key: String },
    Unkeyed,
}

impl CellSummary {
    /// The summary location, or `Unkeyed` when an input outside the key can change the answer:
    /// a ledger without `ledger_revision`, a membership without a key or an unreadable global
    /// lint configuration.
    pub(super) fn new(
        connection: &Connection,
        request: &SummaryRequest<'_>,
        inputs: &SummaryInputs<'_>,
    ) -> Result<Self, CoverageError> {
        let LedgerRevision::Revision(revision) = LedgerRevision::read(connection)? else {
            return Ok(Self::Unkeyed);
        };
        let SummaryKey::Keyed(membership) = inputs.membership else {
            return Ok(Self::Unkeyed);
        };
        let request = serde_json::to_string(request)?;
        let mut digest = Sha256::new();
        sites::update_part(&mut digest, CELL_SUMMARY_VERSION);
        sites::update_part(&mut digest, request.as_bytes());
        sites::update_part(&mut digest, membership.as_bytes());
        sites::update_part(&mut digest, inputs.rules.as_bytes());
        sites::update_part(&mut digest, &revision.to_le_bytes());
        sites::update_part(&mut digest, inputs.synced_tip.as_bytes());
        match lint::mend_global_config() {
            None => sites::update_part(&mut digest, b""),
            Some(path) => {
                sites::update_part(&mut digest, path.as_os_str().as_encoded_bytes());
                if outside_reads::is_file(&path) {
                    let Ok(bytes) = outside_reads::read(&path) else {
                        return Ok(Self::Unkeyed);
                    };
                    sites::update_part(&mut digest, &bytes);
                } else {
                    sites::update_part(&mut digest, b"absent");
                }
            },
        }
        Ok(Self::Keyed {
            request,
            key: digest_encoding::hexadecimal(&digest.finalize()),
        })
    }

    /// The stored summary when its commit resolutions and comparison blobs still hold.
    pub(super) fn cached(
        &self,
        source: &mut FindingSource<'_>,
    ) -> Result<Option<Vec<u8>>, CoverageError> {
        Ok(match self {
            Self::Keyed { request, key } => source.cached_cells(request, key)?,
            Self::Unkeyed => {
                Reuse::Cells.miss(Miss::Unkeyed);
                None
            },
        })
    }

    /// Keep the summary for the store after the ledger snapshot.
    pub(super) fn store(self, source: &mut FindingSource<'_>, summary: Vec<u8>) {
        if let Self::Keyed { request, key } = self {
            source.store_cells(&request, &key, summary);
        }
    }
}
