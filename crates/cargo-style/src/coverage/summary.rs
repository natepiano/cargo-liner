//! Key, read and store the coverage of one request shape in the selection database.

use rusqlite::Connection;
use rusqlite::types::ValueRef;
use serde::Serialize;
use sha2::Digest as _;
use sha2::Sha256;

use super::CoverageCatalog;
use super::CoverageError;
use super::CoverageFilter;
use super::CrateFilter;
use super::ReplyDetail;
use super::RuleFilter;
use super::constants::BLOB;
use super::constants::CELL_SUMMARY_VERSION;
use super::constants::CONFIG_MISSING;
use super::constants::CONFIG_PRESENT;
use super::constants::END_GROUP;
use super::constants::INTEGER;
use super::constants::MEMBERSHIP_PATH;
use super::constants::MEMBERSHIP_RULE;
use super::constants::NULL;
use super::constants::REAL;
use super::constants::ROW;
use super::constants::SELECTION_INPUTS_VERSION;
use super::constants::TEXT;
use super::ledger::CoverageLedger;
use super::ledger::StyleBranch;
use super::lint;
use crate::finding_source::FindingSource;
use crate::ledger_read::LedgerRevision;
use crate::outside_reads;
use crate::sites;
use crate::sites::SiteMembership;
use crate::sites::SummaryKey;
use crate::sites::Tier;
use crate::stage_times::Miss;
use crate::stage_times::Reuse;
use crate::support::digest_encoding;

/// Each request shape keeps one row. The key identifies its inputs.
#[derive(Serialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub(super) enum SummaryRequest<'a> {
    /// A `coverage` reply with its filters.
    Coverage {
        rule:   Option<&'a str>,
        member: Option<&'a str>,
        cells:  bool,
    },
    /// The full cell projection for queue and next.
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

/// The ledger changes that invalidate a stored summary.
pub(super) enum LedgerDependency<'a> {
    Revision,
    CellContent {
        sites:   &'a SiteMembership,
        catalog: &'a CoverageCatalog,
    },
}

/// The inputs of a stored summary that the request itself does not name.
pub(super) struct SummaryInputs<'a> {
    pub(super) ledger:     LedgerDependency<'a>,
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
        ledger: &CoverageLedger<'_>,
        request: &SummaryRequest<'_>,
        inputs: &SummaryInputs<'_>,
    ) -> Result<Self, CoverageError> {
        let LedgerRevision::Revision(revision) = LedgerRevision::read(ledger.connection)? else {
            return Ok(Self::Unkeyed);
        };
        let SummaryKey::Keyed(membership) = inputs.membership else {
            return Ok(Self::Unkeyed);
        };
        let shape = serde_json::to_string(request)?;
        let mut digest = Sha256::new();
        sites::update_part(&mut digest, CELL_SUMMARY_VERSION);
        sites::update_part(&mut digest, shape.as_bytes());
        sites::update_part(&mut digest, membership.as_bytes());
        sites::update_part(&mut digest, inputs.rules.as_bytes());
        match &inputs.ledger {
            LedgerDependency::Revision => sites::update_part(&mut digest, &revision.to_le_bytes()),
            LedgerDependency::CellContent { sites, catalog } => {
                sites::update_part(&mut digest, SELECTION_INPUTS_VERSION);
                selection_inputs(&mut digest, ledger, sites, catalog)?;
            },
        }
        sites::update_part(&mut digest, inputs.synced_tip.as_bytes());
        match lint::mend_global_config() {
            None => sites::update_part(&mut digest, b""),
            Some(path) => {
                sites::update_part(&mut digest, path.as_os_str().as_encoded_bytes());
                if outside_reads::is_file(&path) {
                    let Ok(bytes) = outside_reads::read(&path) else {
                        return Ok(Self::Unkeyed);
                    };
                    digest.update(CONFIG_PRESENT);
                    sites::update_part(&mut digest, &bytes);
                } else {
                    digest.update(CONFIG_MISSING);
                }
            },
        }
        Ok(Self::Keyed {
            request: shape,
            key:     digest_encoding::hexadecimal(&digest.finalize()),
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

/// Hash the same branch and effective site paths that the report uses.
/// The membership reader already resolved legacy listings and candidate catalogs.
fn selection_inputs(
    digest: &mut Sha256,
    ledger: &CoverageLedger<'_>,
    sites: &SiteMembership,
    catalog: &CoverageCatalog,
) -> Result<(), CoverageError> {
    let branch = match &ledger.sync.style_branch {
        StyleBranch::Saved(branch) => branch.as_bytes(),
        StyleBranch::Unspecified => b"",
    };
    sites::update_part(digest, branch);
    for (rule, definition) in &catalog.rules {
        // CellMembership takes all other paths from the Git tree.
        if !matches!(definition.policy.tier, Tier::B | Tier::D) {
            continue;
        }
        digest.update(MEMBERSHIP_RULE);
        sites::update_part(digest, rule.as_bytes());
        for path in sites.paths(rule) {
            digest.update(MEMBERSHIP_PATH);
            sites::update_part(digest, path.as_bytes());
        }
        digest.update(END_GROUP);
    }
    digest.update(END_GROUP);
    // Both active and inactive judgments affect coverage. The view normalizes the rule
    // before it compares generations. The rules digest already includes historical pins.
    for query in [
        "SELECT id,rule,path,ticket,recorded_at,rule_blob,input_fingerprint,\"commit\",
                verdict,worker,verdict_detail,input_scope,declared_scope,read_files,generation
         FROM judgments ORDER BY id",
        "SELECT rule,generation FROM rule_generations ORDER BY rule,generation",
        "SELECT id,tool,scope,tree,config_hash,passed,diagnostics_json,rule_blobs_json
         FROM lint_runs WHERE scope='workspace' ORDER BY id",
    ] {
        hash_rows(digest, ledger.connection, query)?;
    }
    Ok(())
}

fn hash_rows(digest: &mut Sha256, connection: &Connection, query: &str) -> rusqlite::Result<()> {
    let mut statement = connection.prepare(query)?;
    let columns = statement.column_count();
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        digest.update(ROW);
        for column in 0..columns {
            match row.get_ref(column)? {
                ValueRef::Null => digest.update(NULL),
                ValueRef::Integer(value) => {
                    digest.update(INTEGER);
                    digest.update(value.to_le_bytes());
                },
                ValueRef::Real(value) => {
                    digest.update(REAL);
                    digest.update(value.to_le_bytes());
                },
                ValueRef::Text(bytes) => {
                    digest.update(TEXT);
                    sites::update_part(digest, bytes);
                },
                ValueRef::Blob(bytes) => {
                    digest.update(BLOB);
                    sites::update_part(digest, bytes);
                },
            }
        }
    }
    digest.update(END_GROUP);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::error::Error;
    use std::fs;
    use std::sync::mpsc;
    use std::sync::mpsc::Receiver;

    use rusqlite::Connection;
    use rusqlite::hooks::AuthAction;
    use rusqlite::hooks::AuthContext;
    use rusqlite::hooks::Authorization;
    use sha2::Digest as _;
    use sha2::Sha256;

    use crate::coverage::CoverageFilter;
    use crate::coverage::CoverageInputs;
    use crate::coverage::CrateFilter;
    use crate::coverage::ReplyDetail;
    use crate::coverage::RuleFilter;
    use crate::coverage::catalog::CoverageCatalog;
    use crate::coverage::ledger::ACTIVE_JUDGMENTS;
    use crate::coverage::ledger::CoverageLedger;
    use crate::coverage::reply::CellProjection;
    use crate::coverage::summary;
    use crate::finding_source::FindingSource;
    use crate::fixed;
    use crate::ledger_read;
    use crate::rule_snapshot::RuleSnapshot;
    use crate::sites::Catalog;
    use crate::sites::SiteProjection;
    use crate::test_process;

    const JUDGMENTS: &str = "judgments";

    fn record_reads(db: &Connection) -> rusqlite::Result<Receiver<(String, String)>> {
        let (send, reads) = mpsc::channel();
        db.authorizer(Some(move |context: AuthContext<'_>| {
            if let AuthAction::Read {
                table_name,
                column_name,
            } = context.action
            {
                let table = if table_name == ACTIVE_JUDGMENTS {
                    JUDGMENTS
                } else {
                    table_name
                };
                let _ = send.send((table.to_owned(), column_name.to_owned()));
            }
            Authorization::Allow
        }))?;
        Ok(reads)
    }

    #[test]
    fn cell_key_covers_projection_reads() -> Result<(), Box<dyn Error>> {
        let directory = test_process::private_directory("cargo-style-cell-inputs-");
        let root = directory.path();
        let output = test_process::output(&mut fixed::command(root, "queue/ordering")?)?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        // The unique repository name selects an empty store.
        let repo = root.join(root.file_name().ok_or("missing test directory name")?);
        fs::rename(root.join("first-files/repo"), &repo)?;
        let global = root.join("global-rules");
        fs::create_dir_all(global.join("rust"))?;
        fs::write(
            global.join("rust/lint.md"),
            "---\ntier: A\nmechanism: clippy\n---\n# Lint\n",
        )?;
        let native = Catalog::read_at(&global, Some(&repo))?;
        let mut source = FindingSource::open(&repo)?;
        let mut connection = Connection::open(root.join("first-files/ledger.sqlite"))?;
        let db = connection.transaction()?;
        let synced = ledger_read::read_synced_tip(&db)?;
        let tip = source.tip(&synced)?;
        let sites = native.membership(
            &repo,
            &db,
            &synced,
            &mut source,
            &tip,
            SiteProjection::Coordinates,
        )?;
        let pins = RuleSnapshot::from_catalog(&native, &ledger_read::historical_pins(&db)?);
        // Membership and historical pins have separate keys. Measure only the full report.
        let catalog = CoverageCatalog::from_native(&native);
        let filter = CoverageFilter {
            rule_filter:  RuleFilter::All,
            crate_filter: CrateFilter::WholeRepository,
            detail:       ReplyDetail::WithCells,
        };
        let inputs = CoverageInputs {
            catalog: &catalog,
            native:  &native,
            pins:    &pins,
            sites:   &sites,
        };
        let projection = record_reads(&db)?;
        let report = filter.report(CoverageLedger::read(&db, &synced)?, &mut source, inputs)?;
        let CellProjection::IncludeCells(cells) = report.cells else {
            return Err("missing projection".into());
        };
        let projected: BTreeSet<_> = cells.iter().map(|cell| cell.rule.as_str()).collect();
        let expected: BTreeSet<_> = native
            .classified_rules()
            .map(|rule| rule.id.as_str())
            .collect();
        assert_eq!(projected, expected);
        let reads: BTreeSet<_> = projection.try_iter().collect();

        // Record the digest queries separately. Preparing the report statements also reads the
        // view.
        let ledger = CoverageLedger::read(&db, &synced)?;
        let digest = record_reads(&db)?;
        summary::selection_inputs(&mut Sha256::new(), &ledger, &sites, &catalog)?;
        let mut covered: BTreeSet<_> = digest.try_iter().collect();
        for column in ["id", "tip", "style_branch"] {
            let _ = covered.insert(("sync".to_owned(), column.to_owned()));
        }
        let uncovered: Vec<_> = reads.difference(&covered).collect();
        assert!(
            uncovered.is_empty(),
            "The key does not cover these ledger reads {uncovered:?}"
        );
        Ok(())
    }
}
