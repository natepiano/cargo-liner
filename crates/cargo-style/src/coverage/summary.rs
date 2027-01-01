//! Key, read and store the coverage of one request shape in the selection database.

use std::collections::BTreeMap;

use rusqlite::Error;
use rusqlite::Row;
use rusqlite::types::ValueRef;
use serde::Serialize;
use sha2::Digest as _;
use sha2::Sha256;

use super::CoverageError;
use super::CoverageFilter;
use super::CoverageInputs;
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
use super::lint::LintInputs;
use super::lint::MendConfig;
use super::membership::CoverageComponent;
use crate::finding_source::FindingSource;
use crate::ledger_read::LedgerRevision;
use crate::sites;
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
    /// The base rule includes its uncovered cells.
    Cells { rule: &'a str },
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
        ledger: &CoverageLedger<'_>,
        request: &SummaryRequest<'_>,
        inputs: &SummaryInputs<'_>,
        lint_inputs: &LintInputs,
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
        sites::update_part(&mut digest, &revision.to_le_bytes());
        sites::update_part(&mut digest, inputs.synced_tip.as_bytes());
        if !hash_lint(&mut digest, lint_inputs) {
            return Ok(Self::Unkeyed);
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

fn hash_lint(digest: &mut Sha256, lint_inputs: &LintInputs) -> bool {
    match lint_inputs.mend() {
        MendConfig::Unset => sites::update_part(digest, b""),
        MendConfig::Unreadable(..) => return false,
        MendConfig::Missing(path) => {
            sites::update_part(digest, path.as_os_str().as_encoded_bytes());
            digest.update(CONFIG_MISSING);
        },
        MendConfig::Present(path, bytes) => {
            sites::update_part(digest, path.as_os_str().as_encoded_bytes());
            digest.update(CONFIG_PRESENT);
            sites::update_part(digest, bytes);
        },
    }

    true
}

pub(super) enum SelectionKeys {
    Keyed(BTreeMap<String, String>),
    Unkeyed,
}

/// Route both judgment components to the same base rule.
pub(super) fn selection_inputs(
    ledger: &CoverageLedger<'_>,
    inputs: CoverageInputs<'_>,
    lint_inputs: &LintInputs,
) -> Result<SelectionKeys, CoverageError> {
    // A literal rule can share an uncovered component and its base generation.
    let mut owners = BTreeMap::new();
    for (id, rule) in &inputs.catalog.rules {
        for part in CoverageComponent::for_rule(id, rule) {
            if owners.insert(part.id().to_owned(), id.as_str()).is_some() {
                return Ok(SelectionKeys::Unkeyed);
            }
        }
    }
    let SummaryKey::Keyed(membership) = inputs.sites.summary_key() else {
        return Ok(SelectionKeys::Unkeyed);
    };
    let mut shared = Sha256::new();
    if matches!(
        LedgerRevision::read(ledger.connection)?,
        LedgerRevision::Absent
    ) || !hash_lint(&mut shared, lint_inputs)
    {
        return Ok(SelectionKeys::Unkeyed);
    }
    let branch = match &ledger.sync.style_branch {
        StyleBranch::Saved(branch) => branch.as_bytes(),
        StyleBranch::Unspecified => b"",
    };
    for part in [
        CELL_SUMMARY_VERSION,
        SELECTION_INPUTS_VERSION,
        membership.as_bytes(),
        ledger.sync.commit.as_bytes(),
        branch,
    ] {
        sites::update_part(&mut shared, part);
    }
    let mut lint = ledger.connection.prepare(
        "SELECT id,tool,scope,tree,config_hash,passed,diagnostics_json,rule_blobs_json
         FROM lint_runs WHERE scope='workspace' ORDER BY id",
    )?;
    let mut rows = lint.query([])?;
    while let Some(row) = rows.next()? {
        hash_row(&mut shared, row)?;
    }
    shared.update(END_GROUP);
    let mut digests = BTreeMap::new();
    for (rule, definition) in &inputs.catalog.rules {
        if definition.policy.tier == Tier::Unclassified {
            continue;
        }
        let native = inputs.native.rule(rule)?;
        let mut digest = shared.clone();
        digest.update(MEMBERSHIP_RULE);
        sites::update_part(&mut digest, rule.as_bytes());
        sites::update_part(&mut digest, native.pin.as_bytes());
        sites::update_part(&mut digest, &serde_json::to_vec(&definition.policy)?);
        if matches!(definition.policy.tier, Tier::B | Tier::D) {
            for path in inputs.sites.paths(rule) {
                digest.update(MEMBERSHIP_PATH);
                sites::update_part(&mut digest, path.as_bytes());
            }
        }
        digest.update(END_GROUP);
        let _ = digests.insert(rule.as_str(), digest);
    }
    hash_rule_inputs(ledger, inputs, &owners, &mut digests)?;
    let mut keys = BTreeMap::new();
    for (rule, digest) in digests {
        let request = serde_json::to_string(&SummaryRequest::Cells { rule })?;
        let _ = keys.insert(request, digest_encoding::hexadecimal(&digest.finalize()));
    }
    Ok(SelectionKeys::Keyed(keys))
}

fn hash_rule_inputs(
    ledger: &CoverageLedger<'_>,
    inputs: CoverageInputs<'_>,
    owners: &BTreeMap<String, &str>,
    digests: &mut BTreeMap<&str, Sha256>,
) -> Result<(), CoverageError> {
    // Only active judgments and workspace lint runs supply pins for cells.
    let mut pins = ledger.connection.prepare(
        "SELECT rule,rule_blob FROM active_judgments
         UNION SELECT pins.key,pins.value FROM lint_runs AS run, json_each(
           CASE WHEN json_valid(run.rule_blobs_json) THEN run.rule_blobs_json ELSE '{}' END
         ) AS pins WHERE run.scope='workspace' AND pins.type='text' AND typeof(pins.key)='text'
         ORDER BY 1,2",
    )?;
    let mut rows = pins.query([])?;
    while let Some(row) = rows.next()? {
        let rule: String = row.get(0)?;
        if let Some(digest) = owners.get(&rule).and_then(|owner| digests.get_mut(*owner)) {
            let pin: String = row.get(1)?;
            hash_row(digest, row)?;
            digest.update([u8::from(inputs.pins.current_text_matches(&rule, &pin)?)]);
        }
    }
    for digest in digests.values_mut() {
        digest.update(END_GROUP);
    }
    for query in [
        "SELECT rule,id,path,ticket,recorded_at,rule_blob,input_fingerprint,\"commit\",
                verdict,worker,verdict_detail,input_scope,declared_scope,read_files,generation
         FROM judgments ORDER BY id",
        "SELECT rule,generation FROM rule_generations ORDER BY rule,generation",
    ] {
        let mut statement = ledger.connection.prepare(query)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let rule = row.get_ref(0)?.as_str().map_err(|_| Error::InvalidQuery)?;
            if let Some(digest) = owners.get(rule).and_then(|owner| digests.get_mut(*owner)) {
                hash_row(digest, row)?;
            }
        }
        for digest in digests.values_mut() {
            digest.update(END_GROUP);
        }
    }
    Ok(())
}

fn hash_row(digest: &mut Sha256, row: &Row<'_>) -> rusqlite::Result<()> {
    digest.update(ROW);
    for column in 0..row.as_ref().column_count() {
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
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::env;
    use std::error::Error;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::Path;
    use std::process::Command;
    use std::rc::Rc;
    use std::sync::mpsc;
    use std::sync::mpsc::Receiver;

    use rusqlite::Connection;
    use rusqlite::hooks::AuthAction;
    use rusqlite::hooks::AuthContext;
    use rusqlite::hooks::Authorization;
    use rusqlite::params;
    use serde_json::Value;

    use crate::cache_constants::FACT_DATABASE_NAME;
    use crate::coverage;
    use crate::coverage::CellState;
    use crate::coverage::CoverageFilter;
    use crate::coverage::CoverageInputs;
    use crate::coverage::CrateFilter;
    use crate::coverage::ReplyDetail;
    use crate::coverage::RuleFilter;
    use crate::coverage::catalog::CoverageCatalog;
    use crate::coverage::ledger::ACTIVE_JUDGMENTS;
    use crate::coverage::ledger::CoverageLedger;
    use crate::coverage::lint;
    use crate::coverage::lint::LintInputs;
    use crate::coverage::lint::LintTool;
    use crate::coverage::membership::CoverageComponent;
    use crate::coverage::reply::CellProjection;
    use crate::coverage::summary;
    use crate::finding_source::FindingSource;
    use crate::finding_source::TreeBlobs;
    use crate::fixed;
    use crate::fixed::Fixture;
    use crate::ledger_read;
    use crate::rule_snapshot::RuleSnapshot;
    use crate::search;
    use crate::sites::Catalog;
    use crate::sites::SiteProjection;
    use crate::stage_times;
    use crate::stage_times_constants::STAGE_TIMES_ENV;
    use crate::state_directory::STATE_DIRECTORY;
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
        run_probe("cell_key_covers_projection_reads", check_projection)
    }

    #[test]
    fn shared_component_disables_cell_reuse() -> Result<(), Box<dyn Error>> {
        run_probe(
            "shared_component_disables_cell_reuse",
            check_shared_component,
        )
    }

    fn run_probe(
        name: &str,
        check: fn(&Path) -> Result<(), Box<dyn Error>>,
    ) -> Result<(), Box<dyn Error>> {
        const PROBE: &str = "CARGO_STYLE_TEST_CELL_INPUTS";
        if let Some(root) = env::var_os(PROBE) {
            return check(Path::new(&root));
        }
        let directory = test_process::private_directory("cargo-style-cell-inputs-");
        let root = directory.path();
        let output = test_process::output(
            Command::new(env::current_exe()?)
                .arg("--exact")
                .arg(format!("coverage::summary::tests::{name}"))
                .env(PROBE, root)
                .env("PATH", search::path()?)
                .env_remove("RIPGREP_CONFIG_PATH")
                .env(STAGE_TIMES_ENV, root.join("reports"))
                .env(STATE_DIRECTORY, root.join("state"))
                .env("XDG_CONFIG_HOME", root.join("xdg")),
        )?;
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        Ok(())
    }

    fn restore_inputs(root: &Path) -> Result<Connection, Box<dyn Error>> {
        let fixture = Fixture {
            group: "queue/ordering",
            names: &["first-files"],
        };
        let output = test_process::output(&mut fixed::command(root, fixture)?)?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let global = root.join("global-rules");
        fs::create_dir_all(global.join("rust"))?;
        fs::write(
            global.join("rust/partial.md"),
            "---\ntier: B\nfamily: names\ninput_scope: file\ncandidates:\n  kind: regex\n  pattern: sample\n  surface: partial\n  uncovered: other files\n---\n# Partial\n",
        )?;
        let db = Connection::open(root.join("first-files/ledger.sqlite"))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS ledger_revision(id INTEGER PRIMARY KEY, revision INTEGER NOT NULL);
             INSERT OR REPLACE INTO ledger_revision VALUES(1,1);",
        )?;
        Ok(db)
    }

    fn check_projection(root: &Path) -> Result<(), Box<dyn Error>> {
        let mut connection = restore_inputs(root)?;
        let global = root.join("global-rules");
        fs::write(
            global.join("rust/lint.md"),
            "---\ntier: A\nmechanism: clippy\n---\n# Lint\n",
        )?;
        fs::write(
            global.join("rust/mend.md"),
            "---\ntier: A\nmechanism: mend\n---\n# Mend\n",
        )?;
        let repo = root.join("first-files/repo");
        let native = Catalog::read_at(&global, Some(&repo))?;
        let mut source = FindingSource::open(&repo)?;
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
        let catalog = CoverageCatalog::from_native(&native);
        let inputs = CoverageInputs {
            catalog: &catalog,
            native:  &native,
            pins:    &pins,
            sites:   &sites,
        };
        let path = root.join("config.toml");
        fs::write(&path, "enabled = true")?;
        let lint_inputs = LintInputs::fixture(path);
        // Record only the selection with no rules.
        let reports = root.join("reports");
        fs::create_dir(&reports)?;
        let empty = Catalog::read_at(&root.join("empty"), None)?;
        let cells = stage_times::record(|| {
            coverage::project_cells(&db, &synced, &mut source, &empty, &pins, &sites)
        })?;
        assert!(cells.is_empty());
        let report = fs::read_dir(reports)?
            .next()
            .ok_or("missing stage report")??;
        let times: Value = serde_json::from_slice(&fs::read(report.path())?)?;
        assert_eq!(times["reuse"]["cells"]["hits"], 0);
        assert_eq!(times["reuse"]["cells"]["misses"], 0);
        check_rule_reads(&db, &synced, &mut source, inputs, &lint_inputs)?;
        let mend = inputs
            .native
            .rules()
            .find(|rule| rule.mechanism == LintTool::Mend.name())
            .ok_or("missing Mend rule")?;
        let TreeBlobs::Listed(entries) = source.tree(&synced)? else {
            return Err("missing fixture tree".into());
        };
        let entries = Rc::clone(entries);
        let config = lint::digest_with_inputs(&mut source, &entries, LintTool::Mend, &lint_inputs)?;
        let _ = db.execute(
            "INSERT INTO lint_runs(tip,tree,tool,scope,config_hash,passed,diagnostics_json,rule_blobs_json)
             VALUES(?1,?2,?3,'workspace',?4,1,'{}',json_object(?5,?6))",
            params![
                synced,
                source.tree_id(&synced)?,
                LintTool::Mend.name(),
                config,
                mend.id,
                mend.pin,
            ],
        )?;
        db.commit()?;
        drop(connection);
        check_mend_change(root, &synced, inputs, &mend.id)
    }

    fn check_shared_component(root: &Path) -> Result<(), Box<dyn Error>> {
        let db = restore_inputs(root)?;
        let synced = &ledger_read::read_synced_tip(&db)?;
        let lint_inputs = &LintInputs::fixture(root.join("config.toml"));
        let base = "global:rust/partial.md";
        let shared = "global:rust/partial.md#uncovered";
        let global = root.join("global-rules");
        fs::write(
            global.join("rust/partial.md#uncovered"),
            "---\ntier: C\nfamily: names\ninput_scope: file\n---\n# Separate rule\n",
        )?;
        symlink("partial.md#uncovered", global.join("rust/alias.md"))?;
        let repo = root.join("first-files/repo");
        let native = Catalog::read_at(&global, Some(&repo))?;
        let catalog = CoverageCatalog::from_native(&native);
        assert!(catalog.rules[base].has_uncovered());
        assert!(catalog.rules.contains_key(shared));
        let mut source = FindingSource::open(&repo)?;
        let tip = source.tip(synced)?;
        let sites = native.membership(
            &repo,
            &db,
            synced,
            &mut source,
            &tip,
            SiteProjection::Coordinates,
        )?;
        let path = "crates/alpha/src/lib.rs";
        let pin = &native.rule(base)?.pin;
        let _ = db.execute(
            r#"INSERT INTO judgments(rule,rule_blob,input_scope,input_fingerprint,path,"commit",
               verdict,verdict_detail,ticket,worker,recorded_at) VALUES
               (?1,?2,'file',?3,?4,?5,'clean','','91','reader','2026-12-24'),
               (?1,?2,'file','old','crates/beta/src/a.rs',?5,'removed','','91','reader','2026-12-24')"#,
            params![shared, pin, source.blob(synced, path)?.ok_or("missing blob")?, path, synced],
        )?;
        let mut check = || -> Result<(), Box<dyn Error>> {
            let pins = RuleSnapshot::from_catalog(&native, &ledger_read::historical_pins(&db)?);
            let inputs = CoverageInputs {
                catalog: &catalog,
                native:  &native,
                pins:    &pins,
                sites:   &sites,
            };
            let ledger = CoverageLedger::read(&db, synced)?;
            assert!(matches!(
                summary::selection_inputs(&ledger, inputs, lint_inputs)?,
                summary::SelectionKeys::Unkeyed
            ));
            let selected = coverage::project_with_lints(ledger, &mut source, inputs, lint_inputs)?;
            let clean = coverage::calculate_cells(
                CoverageLedger::read(&db, synced)?,
                &mut source,
                inputs,
                lint_inputs,
                RuleFilter::All,
            )?;
            assert_eq!(serde_json::to_vec(&selected)?, serde_json::to_vec(&clean)?);
            Ok(())
        };
        check()?;
        let _ = db.execute(
            "INSERT INTO rule_generations(rule,rule_blob,generation) VALUES(?1,?2,1)",
            params![base, pin],
        )?;
        check()
    }

    fn check_rule_reads(
        db: &Connection,
        synced: &str,
        source: &mut FindingSource<'_>,
        inputs: CoverageInputs<'_>,
        lint_inputs: &LintInputs,
    ) -> Result<(), Box<dyn Error>> {
        let filter = CoverageFilter {
            rule_filter:  RuleFilter::All,
            crate_filter: CrateFilter::WholeRepository,
            detail:       ReplyDetail::WithCells,
        };
        let projection = record_reads(db)?;
        let report = filter.report(
            CoverageLedger::read(db, synced)?,
            source,
            inputs,
            lint_inputs,
        )?;
        let CellProjection::IncludeCells(cells) = report.cells else {
            return Err("missing projection".into());
        };
        let projected: BTreeSet<_> = cells.iter().map(|cell| cell.rule.as_str()).collect();
        let expected: BTreeSet<_> = inputs
            .native
            .classified_rules()
            .map(|rule| rule.id.as_str())
            .collect();
        check_components(inputs, projected, expected.len());
        let reads: BTreeSet<_> = projection.try_iter().collect();

        // Record the digest queries separately. Preparing the report statements also reads the
        // view.
        let ledger = CoverageLedger::read(db, synced)?;
        let digest = record_reads(db)?;
        let summary::SelectionKeys::Keyed(keys) =
            summary::selection_inputs(&ledger, inputs, lint_inputs)?
        else {
            return Err("missing keys".into());
        };
        let mut covered: BTreeSet<_> = digest.try_iter().collect();
        for column in ["id", "tip", "style_branch"] {
            let _ = covered.insert(("sync".to_owned(), column.to_owned()));
        }
        let uncovered: Vec<_> = reads.difference(&covered).collect();
        assert!(
            uncovered.is_empty(),
            "The key does not cover these ledger reads {uncovered:?}"
        );

        let assembled = coverage::project_with_lints(
            CoverageLedger::read(db, synced)?,
            source,
            inputs,
            lint_inputs,
        )?;
        assert_eq!(serde_json::to_vec(&assembled)?, serde_json::to_vec(&cells)?);
        for rule in expected {
            let request = serde_json::to_string(&summary::SummaryRequest::Cells { rule })?;
            assert!(keys.contains_key(&request), "{rule}");
            let projection = record_reads(db)?;
            let group = coverage::calculate_cells(
                CoverageLedger::read(db, synced)?,
                source,
                inputs,
                lint_inputs,
                RuleFilter::Named(rule.to_owned()),
            )?;
            let reads: BTreeSet<_> = projection.try_iter().collect();
            assert!(
                reads.is_subset(&covered),
                "{rule}: {:?}",
                reads.difference(&covered)
            );
            let parts: Vec<_> =
                CoverageComponent::for_rule(rule, &inputs.catalog.rules[rule]).collect();
            for part in &parts {
                check_component_key(&ledger, inputs, lint_inputs, rule, part.id())?;
            }
            let clean: Vec<_> = cells
                .iter()
                .filter(|cell| parts.iter().any(|part| part.id() == cell.rule))
                .collect();
            assert_eq!(
                serde_json::to_vec(&group)?,
                serde_json::to_vec(&clean)?,
                "{rule}"
            );
        }
        Ok(())
    }

    fn check_components(inputs: CoverageInputs<'_>, projected: BTreeSet<&str>, count: usize) {
        let components: BTreeSet<_> = inputs
            .catalog
            .rules
            .iter()
            .flat_map(|(id, rule)| {
                CoverageComponent::for_rule(id, rule).map(|part| part.id().to_owned())
            })
            .collect();
        assert!(components.len() > count);
        assert_eq!(
            projected
                .into_iter()
                .map(str::to_owned)
                .collect::<BTreeSet<_>>(),
            components
        );
    }

    fn check_component_key(
        ledger: &CoverageLedger<'_>,
        inputs: CoverageInputs<'_>,
        lint_inputs: &LintInputs,
        rule: &str,
        component: &str,
    ) -> Result<(), Box<dyn Error>> {
        let keys = || -> Result<_, Box<dyn Error>> {
            let summary::SelectionKeys::Keyed(keys) =
                summary::selection_inputs(ledger, inputs, lint_inputs)?
            else {
                return Err("missing keys".into());
            };
            Ok(keys)
        };
        let request = serde_json::to_string(&summary::SummaryRequest::Cells { rule })?;
        let db = ledger.connection;
        db.execute_batch("SAVEPOINT component")?;
        let pin = &inputs.native.rule(rule)?.pin;
        let _ = db.execute(
            r#"INSERT INTO judgments(rule,rule_blob,input_scope,input_fingerprint,path,"commit",
               verdict,verdict_detail,ticket,worker,recorded_at)
               VALUES(?1,?2,'file','one','crates/alpha/src/lib.rs',?3,'clean','','91','reader','2026-12-24')"#,
            params![component,pin,ledger.sync.commit],
        )?;
        let mut before = keys()?;
        for sql in [
            "UPDATE judgments SET input_fingerprint='two' WHERE rule=?1 AND ticket='91'",
            "INSERT INTO rule_generations(rule,rule_blob,generation) VALUES(?1,?2,1)
             ON CONFLICT(rule) DO UPDATE SET generation=generation+1",
        ] {
            let mut statement = db.prepare(sql)?;
            let count = statement.parameter_count();
            assert_eq!(statement.execute(&params![component, pin][..count])?, 1);
            let after = keys()?;
            assert_eq!(before.len(), after.len());
            for (id, key) in &before {
                assert_eq!(*key != after[id], *id == request, "{component} {id} {sql}");
            }
            before = after;
        }
        db.execute_batch("ROLLBACK TO component; RELEASE component")?;
        Ok(())
    }

    fn check_mend_change(
        root: &Path,
        synced: &str,
        inputs: CoverageInputs<'_>,
        rule: &str,
    ) -> Result<(), Box<dyn Error>> {
        let repo = root.join("first-files/repo");
        let ledger = root.join("first-files/ledger.sqlite");
        let path = root.join("config.toml");
        let project = |lint_inputs: &LintInputs, expected| -> Result<String, Box<dyn Error>> {
            let cells = FindingSource::open(&repo)?.read_ledger(&ledger, |source, db| {
                coverage::project_with_lints(
                    CoverageLedger::read(db, synced)?,
                    source,
                    inputs,
                    lint_inputs,
                )
            })?;
            let store = Connection::open(root.join("state/repo").join(FACT_DATABASE_NAME))?;
            let (key, bytes): (String, Vec<u8>) = store.query_row(
                "SELECT summary_key, summary FROM cell_summaries WHERE request=?1",
                [serde_json::to_string(&summary::SummaryRequest::Cells {
                    rule,
                })?],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let group: Vec<_> = cells.iter().filter(|cell| cell.rule == rule).collect();
            assert_eq!(bytes, serde_json::to_vec(&group)?);
            let mut assembled = Vec::new();
            let mut statement =
                store.prepare("SELECT summary FROM cell_summaries ORDER BY request")?;
            for row in statement.query_map([], |row| row.get::<_, Vec<u8>>(0))? {
                assembled.extend(serde_json::from_slice::<Vec<coverage::Cell>>(&row?)?);
            }
            assembled.sort_unstable_by(|a, b| (&a.rule, &a.path).cmp(&(&b.rule, &b.path)));
            assert_eq!(serde_json::to_vec(&cells)?, serde_json::to_vec(&assembled)?);
            let cell = cells
                .iter()
                .find(|cell| cell.rule == rule)
                .ok_or("missing Mend cell")?;
            assert!(cell.state == expected);
            Ok(key)
        };
        let contents = fs::read(&path)?;
        let original = project(&LintInputs::fixture(path.clone()), CellState::Current)?;
        fs::write(&path, "enabled = false")?;
        let changed = LintInputs::fixture(path.clone());
        fs::write(&path, contents)?;
        assert_ne!(original, project(&changed, CellState::Stale)?);
        Ok(())
    }
}
