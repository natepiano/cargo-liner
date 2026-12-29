//! Read one ledger snapshot for finding proofs and ticket selection.

mod capture;
mod constants;
pub(crate) mod decisions;
pub(crate) mod held;
mod peers;
mod selection;
pub(crate) mod tickets;

use std::error::Error;
use std::ffi::OsStr;
use std::fmt::Display;
use std::fs;
use std::io;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;

use rusqlite::Connection;
use rusqlite::Error as SqliteError;
use rusqlite::Row;
use rusqlite::types::FromSql;
use serde::Serialize;

use self::capture::Capture;
use self::constants::LEDGER_FILE;
pub(crate) use self::selection::OpenFinding;
pub(crate) use self::selection::OpenFindingState;
pub(crate) use self::selection::SelectionRows;
pub(crate) use self::selection::historical_pins;
use crate::applied_tickets::AppliedTickets;
use crate::applied_tickets::BuildComparison;
use crate::binding;
use crate::binding::Pair;
use crate::constants::LEDGER_SCHEMA_VERSIONS;
use crate::relocation_ledger::RelocationEvidence;
use crate::relocation_ledger::RelocationFindingState;
use crate::site_ledger::FindingState;
use crate::site_ledger::SiteEvidence;
use crate::site_ledger::SiteRows;
use crate::sqlite_read;
use crate::sqlite_read::DatabaseFiles;
use crate::sqlite_read::DatabaseReadMode;
use crate::tip_reads;

const LEDGER_READ_ATTEMPTS: usize = 3;

/// One read of the sync row, ledger revision, requested findings and the rows a request reads
/// beside them.
pub(crate) struct LedgerSnapshot<T, B = (), S = String> {
    pub(crate) synced_tip:      S,
    pub(crate) ledger_revision: LedgerRevision,
    pub(crate) findings:        Vec<FindingLookup<T>>,
    pub(crate) beside:          B,
}

/// One held finding in state `built`, as its built rename reads it.
#[derive(Hash, Clone)]
pub(crate) struct BuiltRow {
    pub(crate) id:       String,
    pub(crate) path:     String,
    pub(crate) line:     usize,
    pub(crate) edit:     FindingEdit,
    pub(crate) proposal: String,
    pub(crate) follow:   FindingFollow,
    pub(crate) history:  FindingSourceHistory,
}

type FindingRead<T, B> = (Vec<FindingLookup<T>>, B);

pub(crate) enum RenameProofTarget {
    SyncedTip,
    Commit(String),
}

impl RenameProofTarget {
    pub(crate) fn commit<'a>(&'a self, synced_tip: &'a str) -> &'a str {
        match self {
            Self::SyncedTip => synced_tip,
            Self::Commit(commit) => commit,
        }
    }
}

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum FindingSync {
    Recorded(String),
    NoSync,
}

impl FindingSync {
    /// A rename-only request can use its explicit target when the ledger has no sync.
    pub(crate) fn context<'a>(
        &'a self,
        target: &'a RenameProofTarget,
    ) -> Result<&'a str, LedgerReadFailure> {
        match (self, target) {
            (Self::Recorded(tip), _) | (Self::NoSync, RenameProofTarget::Commit(tip)) => Ok(tip),
            (Self::NoSync, RenameProofTarget::SyncedTip) => {
                Err(invalid_row("sync", "1", "tip", &"no synced tip"))
            },
        }
    }
}

impl From<String> for FindingSync {
    fn from(commit: String) -> Self { Self::Recorded(commit) }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LedgerRevision {
    Absent,
    Revision(u64),
}

pub(crate) enum FindingLookup<T> {
    Held(T),
    Unknown,
}

#[derive(Hash)]
pub(crate) struct HeldSite {
    pub(crate) finding:    HeldRename,
    pub(crate) site:       SiteEvidence,
    pub(crate) relocation: RelocationEvidence,
}

#[derive(Hash)]
pub(crate) struct HeldRename {
    pub(crate) anchor:     HeldAnchor,
    pub(crate) edit:       FindingEdit,
    pub(crate) needs:      Vec<String>,
    pub(crate) rule:       String,
    pub(crate) rule_blob:  String,
    pub(crate) ticket:     String,
    pub(crate) follow:     FindingFollow,
    pub(crate) history:    FindingSourceHistory,
    pub(crate) comparison: BuildComparison,
}

#[derive(Hash, Clone)]
pub(crate) struct FindingEdit {
    pub(crate) kind:   FindingKind,
    pub(crate) before: String,
    pub(crate) after:  String,
}

#[derive(Hash, Clone)]
pub(crate) enum FindingKind {
    Rename,
    Restructure,
    Type,
    Other(String),
}

impl FindingKind {
    pub(crate) const fn as_str(&self) -> &str {
        match self {
            Self::Rename => "rename",
            Self::Restructure => "restructure",
            Self::Type => "type",
            Self::Other(kind) => kind.as_str(),
        }
    }
}

impl From<String> for FindingKind {
    fn from(kind: String) -> Self {
        match kind.as_str() {
            "rename" => Self::Rename,
            "restructure" => Self::Restructure,
            "type" => Self::Type,
            _ => Self::Other(kind),
        }
    }
}

#[derive(Hash, Clone, Serialize)]
#[serde(untagged)]
pub(crate) enum FindingFollow {
    NotFollowed {},
    Followed {
        commit:    String,
        from_line: i64,
        from_path: String,
    },
}

#[derive(Hash, Clone, Serialize)]
pub(crate) struct FindingSourceHistory {
    anchor_commit:        String,
    judging:              Vec<[String; 2]>,
    previous_site_commit: String,
}

/// Whether a finding's judging ticket names a commit.
pub(crate) enum JudgingHistory {
    Recorded,
    Empty,
}

impl FindingSourceHistory {
    fn read(row: &Row<'_>, id: &str, judging: [String; 2]) -> Result<Self, LedgerReadFailure> {
        let table = "held_findings";
        Ok(Self {
            anchor_commit:        read_revision(row, table, id, "anchor_commit")?,
            judging:              if judging.iter().all(String::is_empty) {
                Vec::new()
            } else {
                vec![judging]
            },
            previous_site_commit: read_revision(row, table, id, "followed_from_commit")?,
        })
    }

    pub(crate) fn anchor_commit(&self) -> &str { &self.anchor_commit }

    pub(crate) fn previous_site_commit(&self) -> &str { &self.previous_site_commit }

    pub(crate) const fn judging(&self) -> JudgingHistory {
        if self.judging.is_empty() {
            JudgingHistory::Empty
        } else {
            JudgingHistory::Recorded
        }
    }

    pub(crate) fn judging_commits(&self) -> impl Iterator<Item = &str> {
        self.judging
            .iter()
            .flatten()
            .map(String::as_str)
            .filter(|commit| !commit.is_empty())
    }
}

#[derive(Hash)]
pub(crate) struct HeldAnchor {
    pub(crate) path:     String,
    pub(crate) line:     usize,
    pub(crate) text:     String,
    pub(crate) evidence: AnchorEvidence,
}

#[derive(Hash)]
pub(crate) enum AnchorEvidence {
    Followed(String),
    Recorded(String),
    Judging(JudgingRevisions),
    NoJudgingTicket,
}

#[derive(Hash)]
pub(crate) enum OriginalJudgment {
    Recorded(String),
    Anchor,
    PriorTicket(Vec<String>),
}

#[derive(Hash)]
pub(crate) struct JudgingRevisions(JudgingCommits);

#[derive(Hash)]
enum JudgingCommits {
    One(String),
    CheckpointAndBase([String; 2]),
}

impl JudgingRevisions {
    pub(crate) const fn candidates(&self) -> &[String] {
        match &self.0 {
            JudgingCommits::One(revision) => std::slice::from_ref(revision),
            JudgingCommits::CheckpointAndBase(revisions) => revisions,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum LedgerReadFailure {
    #[error("cannot prepare the ledger capture in the build folder")]
    BuildFolder(#[source] io::Error),
    #[error("missing ledger at {0}")]
    Missing(PathBuf),
    #[error("unsupported ledger schema: {0}")]
    UnsupportedSchema(String),
    #[error("invalid row in {table} at key {key:?}: {detail}")]
    InvalidRow {
        table:  &'static str,
        key:    String,
        detail: String,
    },
    #[error("cannot read the {projection} projection from the ledger database")]
    TicketProjection {
        projection: &'static str,
        source:     SqliteError,
    },
    #[error("cannot read the ledger database")]
    Database(#[source] Box<dyn Error + Send + Sync>),
}

impl From<SqliteError> for LedgerReadFailure {
    fn from(error: SqliteError) -> Self { Self::Database(Box::new(error)) }
}

impl From<io::Error> for LedgerReadFailure {
    fn from(error: io::Error) -> Self { Self::Database(Box::new(error)) }
}

impl LedgerSnapshot<HeldRename, (), FindingSync> {
    pub(crate) fn read_renames(
        path: &Path,
        ids: &[String],
        target: &RenameProofTarget,
    ) -> Result<Self, LedgerReadFailure> {
        LedgerSnapshot::read_projection(path, |connection| {
            Self::read_renames_in(connection, ids, target)
        })
    }

    pub(crate) fn read_renames_in(
        connection: &Connection,
        ids: &[String],
        target: &RenameProofTarget,
    ) -> Result<Self, LedgerReadFailure> {
        let synced_tip = match StoredSync::read(connection)? {
            StoredSync::Present { tip, .. } => FindingSync::Recorded(tip),
            StoredSync::Absent => FindingSync::NoSync,
        };
        let mut tickets =
            AppliedTickets::new(connection, target.commit(synced_tip.context(target)?));
        let ledger_revision = LedgerRevision::read(connection)?;
        let findings = read_findings(connection, ids, |row, id| {
            read_rename(connection, row, id, &mut tickets)
        })?;
        Ok(Self {
            synced_tip,
            ledger_revision,
            findings,
            beside: (),
        })
    }
}

impl LedgerSnapshot<HeldSite, Vec<BuiltRow>> {
    pub(crate) fn read_sites(
        path: &Path,
        ids: &[String],
        target: &RenameProofTarget,
    ) -> Result<Self, LedgerReadFailure> {
        Self::read_findings_snapshot(path, |connection, tip| {
            Self::read_sites_in(connection, target.commit(tip), ids)
        })
    }

    pub(crate) fn read_sites_in(
        connection: &Connection,
        tip: &str,
        ids: &[String],
    ) -> Result<FindingRead<HeldSite, Vec<BuiltRow>>, LedgerReadFailure> {
        Ok((
            Self::read_site_rows_in(connection, tip, ids)?,
            read_built(connection)?,
        ))
    }

    pub(crate) fn read_site_rows_in(
        connection: &Connection,
        tip: &str,
        ids: &[String],
    ) -> Result<Vec<FindingLookup<HeldSite>>, LedgerReadFailure> {
        let mut tickets = AppliedTickets::new(connection, tip);
        let mut sites = SiteRows::prepare(connection)?;
        read_findings(connection, ids, |row, id| {
            let finding = read_rename(connection, row, id, &mut tickets)?;
            let original = finding.original_judgment();
            let site = sites.read(id, &finding.ticket, &finding.anchor.path, original)?;
            let relocation = RelocationEvidence::read(row, id)?;
            Ok(HeldSite {
                finding,
                site,
                relocation,
            })
        })
    }
}

impl HeldRename {
    fn original_judgment(&self) -> OriginalJudgment {
        if !self.history.anchor_commit().is_empty() {
            OriginalJudgment::Recorded(self.history.anchor_commit().to_owned())
        } else if matches!(self.anchor.evidence, AnchorEvidence::Followed(_)) {
            OriginalJudgment::PriorTicket(
                self.history.judging_commits().map(str::to_owned).collect(),
            )
        } else {
            OriginalJudgment::Anchor
        }
    }

    fn follow_to(&mut self, path: &str, line: usize, tip: &str, read: &str) {
        self.follow = FindingFollow::Followed {
            commit:    tip.to_owned(),
            from_path: std::mem::replace(&mut self.anchor.path, path.to_owned()),
            from_line: i64::try_from(std::mem::replace(&mut self.anchor.line, line))
                .unwrap_or_default(),
        };
        self.anchor.evidence = AnchorEvidence::Followed(tip.to_owned());
        read.clone_into(&mut self.history.previous_site_commit);
    }
}

impl HeldSite {
    pub(crate) fn follow_to(&mut self, path: &str, line: usize, tip: &str, read: &str) {
        self.finding.follow_to(path, line, tip, read);
        self.site.original = self.finding.original_judgment();
    }

    pub(crate) fn resolve(&mut self) {
        self.relocation.finding = RelocationFindingState::Closed;
        self.site.state = FindingState::Closed;
    }
}

impl<T, B> LedgerSnapshot<T, B> {
    fn read_findings_snapshot(
        path: &Path,
        findings: impl Fn(&Connection, &str) -> Result<FindingRead<T, B>, LedgerReadFailure>,
    ) -> Result<Self, LedgerReadFailure> {
        LedgerSnapshot::read(path, |connection, synced_tip| {
            let ledger_revision = LedgerRevision::read(connection)?;
            let (findings, beside) = findings(connection, synced_tip)?;
            Ok(Self {
                synced_tip: synced_tip.to_owned(),
                ledger_revision,
                findings,
                beside,
            })
        })
    }
}

impl LedgerRevision {
    pub(crate) fn read(connection: &Connection) -> Result<Self, LedgerReadFailure> {
        if !(has_table(connection, "ledger_revision")?
            || connection.path().unwrap_or_default().is_empty() && connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='view' AND name='ledger_revision')",
                [], |row| row.get::<_, bool>(0),
            )?)
        {
            return Ok(Self::Absent);
        }
        let revision = one_integer(connection, "ledger_revision", "revision")?;
        Ok(Self::Revision(revision.try_into().map_err(|error| {
            invalid_row("ledger_revision", "1", "revision", &error)
        })?))
    }
}

impl LedgerSnapshot<()> {
    pub(crate) fn read<R, E: From<LedgerReadFailure>>(
        path: &Path,
        mut read: impl FnMut(&Connection, &str) -> Result<R, E>,
    ) -> Result<R, E> {
        Self::read_projection(path, |connection| {
            let synced_tip = read_synced_tip(connection)?;
            read(connection, &synced_tip)
        })
    }

    pub(crate) fn read_projection<R, E: From<LedgerReadFailure>>(
        path: &Path,
        read: impl FnMut(&Connection) -> Result<R, E>,
    ) -> Result<R, E> {
        Self::read_projection_with(path, Capture::create, read)
    }

    fn read_projection_with<R, E: From<LedgerReadFailure>>(
        path: &Path,
        capture: impl Fn(&OsStr) -> io::Result<Capture>,
        mut read: impl FnMut(&Connection) -> Result<R, E>,
    ) -> Result<R, E> {
        let absolute = fs::canonicalize(path).map_err(|error| {
            if error.kind() == ErrorKind::NotFound {
                LedgerReadFailure::Missing(path.to_owned())
            } else {
                error.into()
            }
        })?;
        for _ in 0..LEDGER_READ_ATTEMPTS {
            let files = DatabaseFiles::read(&absolute).map_err(LedgerReadFailure::from)?;
            if files.is_quiet() {
                let result = Self::read_database(&absolute, DatabaseReadMode::Immutable, &mut read);
                if files == DatabaseFiles::read(&absolute).map_err(LedgerReadFailure::from)? {
                    return result;
                }
            } else if files.uses_wal() {
                let repository = absolute.parent().and_then(Path::file_name).ok_or_else(|| {
                    LedgerReadFailure::BuildFolder(io::Error::other(format!(
                        "missing ledger repository name for {}",
                        absolute.display()
                    )))
                })?;
                // The capture location does not affect the ledger values in the follow memo.
                let directory = tip_reads::unrecorded(|| capture(repository))
                    .map_err(LedgerReadFailure::BuildFolder)?;
                let copy = directory.path().join(LEDGER_FILE);
                let copied = files.copy_wal_database(&absolute, &copy);
                if files == DatabaseFiles::read(&absolute).map_err(LedgerReadFailure::from)? {
                    copied.map_err(LedgerReadFailure::from)?;
                    return Self::read_database(&copy, DatabaseReadMode::Locked, &mut read);
                }
            } else {
                return Self::read_database(&absolute, DatabaseReadMode::Locked, &mut read);
            }
        }
        Err(
            LedgerReadFailure::from(io::Error::other("the ledger files changed during the read"))
                .into(),
        )
    }

    fn read_database<R, E: From<LedgerReadFailure>>(
        path: &Path,
        mode: DatabaseReadMode,
        read: &mut impl FnMut(&Connection) -> Result<R, E>,
    ) -> Result<R, E> {
        let mut connection =
            sqlite_read::open_read_only(path, mode).map_err(LedgerReadFailure::from)?;
        connection
            .pragma_update(None, "temp_store", "MEMORY")
            .map_err(LedgerReadFailure::from)?;
        let snapshot = connection.transaction().map_err(LedgerReadFailure::from)?;
        check_schema(&snapshot)?;
        let result = read(&snapshot)?;
        snapshot.commit().map_err(LedgerReadFailure::from)?;
        Ok(result)
    }
}

fn has_table(connection: &Connection, table: &str) -> Result<bool, SqliteError> {
    connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)",
        [table],
        |row| row.get(0),
    )
}

fn check_schema(connection: &Connection) -> Result<(), LedgerReadFailure> {
    if !has_table(connection, "schema_version")? {
        return Err(LedgerReadFailure::UnsupportedSchema(
            "no schema_version table".to_owned(),
        ));
    }
    let version = one_integer(connection, "schema_version", "version")?;
    if !LEDGER_SCHEMA_VERSIONS.contains(&version) {
        return Err(LedgerReadFailure::UnsupportedSchema(version.to_string()));
    }
    Ok(())
}

fn one_integer(
    connection: &Connection,
    table: &'static str,
    column: &'static str,
) -> Result<i64, LedgerReadFailure> {
    let mut statement = connection.prepare_cached(&format!("SELECT {column} FROM {table}"))?;
    let mut rows = statement.query([])?;
    let Some(row) = rows.next()? else {
        return Err(invalid_row(table, "1", column, &"missing row"));
    };
    let value = read_column(row, table, "1", column)?;
    if rows.next()?.is_some() {
        return Err(invalid_row(table, "1", column, &"expected one row"));
    }
    Ok(value)
}

pub(crate) enum StoredSync {
    Absent,
    Present {
        tip:          String,
        style_branch: String,
    },
}

pub(crate) fn read_synced_tip(connection: &Connection) -> Result<String, LedgerReadFailure> {
    match StoredSync::read(connection)? {
        StoredSync::Absent => Err(invalid_row("sync", "1", "tip", &"no synced tip")),
        StoredSync::Present { tip, .. } => Ok(tip),
    }
}

impl StoredSync {
    pub(crate) fn read(connection: &Connection) -> Result<Self, LedgerReadFailure> {
        let mut statement =
            connection.prepare_cached("SELECT tip,style_branch FROM sync WHERE id = 1")?;
        let mut rows = statement.query([])?;
        let Some(row) = rows.next()? else {
            return Ok(Self::Absent);
        };
        let tip: String = read_column(row, "sync", "1", "tip")?;
        if !matches!(tip.len(), 40 | 64) || !tip.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(invalid_row(
                "sync",
                "1",
                "tip",
                &"expected a full Git object ID",
            ));
        }
        let style_branch = read_column(row, "sync", "1", "style_branch")?;
        Ok(Self::Present { tip, style_branch })
    }
}

fn read_findings<T>(
    connection: &Connection,
    ids: &[String],
    mut read: impl FnMut(&Row<'_>, &str) -> Result<T, LedgerReadFailure>,
) -> Result<Vec<FindingLookup<T>>, LedgerReadFailure> {
    let mut statement = connection.prepare_cached(
        "SELECT h.path, h.line, h.text, h.followed_at, h.anchor_commit, h.ticket, \
                h.rule, h.rule_blob, h.kind, h.before, h.after, h.followed_from, \
                h.followed_from_line, h.followed_from_commit, h.build_ticket, h.state, h.proposal, \
                t.id AS judging_ticket, t.checkpoint, t.base, t.state AS judging_state, \
                b.id AS build_id, b.state AS build_state \
         FROM held_findings h LEFT JOIN tickets t ON t.id = h.ticket \
         LEFT JOIN tickets b ON b.id = h.build_ticket \
         WHERE h.finding_id = ?1",
    )?;
    ids.iter()
        .map(|id| {
            let mut rows = statement.query([id])?;
            rows.next()?.map_or(Ok(FindingLookup::Unknown), |row| {
                read(row, id).map(FindingLookup::Held)
            })
        })
        .collect()
}

fn read_rename(
    connection: &Connection,
    row: &Row<'_>,
    id: &str,
    tickets: &mut AppliedTickets<'_>,
) -> Result<HeldRename, LedgerReadFailure> {
    let anchor = read_anchor(row, id)?;
    let table = "held_findings";
    let ticket: String = read_column(row, table, id, "ticket")?;
    let followed = read_revision(row, table, id, "followed_at")?;
    let follow = FindingFollow::read(row, id, followed)?;
    let history = FindingSourceHistory::read(row, id, read_judging(row, &ticket)?)?;
    let edit = FindingEdit::read(row, id)?;
    let comparison = match binding::read_pair(
        edit.kind.as_str(),
        &edit.before,
        &edit.after,
        anchor.line,
        &anchor.text,
    ) {
        Pair::Local(rename) => {
            let build_ticket: String = read_column(row, table, id, "build_ticket")?;
            tickets.read(id, &anchor.path, &build_ticket, &rename)?
        },
        Pair::NonLocal => BuildComparison::NotBinding,
    };
    Ok(HeldRename {
        anchor,
        edit,
        needs: read_needs(connection, id)?,
        rule: read_column(row, table, id, "rule")?,
        rule_blob: read_column(row, table, id, "rule_blob")?,
        ticket,
        follow,
        history,
        comparison,
    })
}

impl FindingFollow {
    fn read(row: &Row<'_>, id: &str, followed: String) -> Result<Self, LedgerReadFailure> {
        let table = "held_findings";
        Ok(if followed.is_empty() {
            Self::NotFollowed {}
        } else {
            Self::Followed {
                commit:    followed,
                from_line: read_column(row, table, id, "followed_from_line")?,
                from_path: read_column(row, table, id, "followed_from")?,
            }
        })
    }
}

impl FindingEdit {
    fn read(row: &Row<'_>, id: &str) -> Result<Self, LedgerReadFailure> {
        let table = "held_findings";
        let kind: String = read_column(row, table, id, "kind")?;
        Ok(Self {
            kind:   kind.into(),
            before: read_column(row, table, id, "before")?,
            after:  read_column(row, table, id, "after")?,
        })
    }
}

fn read_judging(row: &Row<'_>, ticket: &str) -> Result<[String; 2], LedgerReadFailure> {
    let checkpoint: Option<String> = read_column(row, "tickets", ticket, "checkpoint")?;
    let base: Option<String> = read_column(row, "tickets", ticket, "base")?;
    Ok([checkpoint.unwrap_or_default(), base.unwrap_or_default()])
}

/// The built findings in Python `_held_rows` order.
pub(crate) fn read_built(connection: &Connection) -> Result<Vec<BuiltRow>, LedgerReadFailure> {
    let mut statement = connection.prepare(
        "SELECT h.finding_id, h.path, h.line, h.kind, h.before, h.after, h.proposal, \
                h.ticket, h.followed_at, h.followed_from, h.followed_from_line, \
                h.followed_from_commit, h.anchor_commit, t.checkpoint, t.base \
         FROM held_findings h LEFT JOIN tickets t ON t.id = h.ticket \
         WHERE h.state = 'built' ORDER BY h.created_at, h.finding_id",
    )?;
    let mut rows = statement.query([])?;
    let mut built = Vec::new();
    while let Some(row) = rows.next()? {
        let table = "held_findings";
        let id: String = read_column(row, table, "built", "finding_id")?;
        let ticket: String = read_column(row, table, &id, "ticket")?;
        let judging = read_judging(row, &ticket)?;
        built.push(BuiltRow {
            path: read_column(row, table, &id, "path")?,
            line: read_finding_line(row, &id)?,
            edit: FindingEdit::read(row, &id)?,
            proposal: read_column(row, table, &id, "proposal")?,
            follow: FindingFollow::read(row, &id, read_revision(row, table, &id, "followed_at")?)?,
            history: FindingSourceHistory::read(row, &id, judging)?,
            id,
        });
    }
    Ok(built)
}

pub(crate) fn read_needs(
    connection: &Connection,
    id: &str,
) -> Result<Vec<String>, LedgerReadFailure> {
    let sql = if has_table(connection, "blocked_finding_needs")? {
        "SELECT path FROM finding_needs WHERE finding_id = ?1 \
         UNION SELECT path FROM blocked_finding_needs WHERE finding_id = ?1 ORDER BY path"
    } else {
        "SELECT path FROM finding_needs WHERE finding_id = ?1 ORDER BY path"
    };
    let mut statement = connection.prepare_cached(sql)?;
    let mut rows = statement.query([id])?;
    let mut paths = Vec::new();
    while let Some(row) = rows.next()? {
        paths.push(read_column(row, "finding_needs", id, "path")?);
    }
    Ok(paths)
}

fn read_anchor(row: &Row<'_>, id: &str) -> Result<HeldAnchor, LedgerReadFailure> {
    let path: String = read_column(row, "held_findings", id, "path")?;
    if path.is_empty()
        || path.contains('\0')
        || path.starts_with('/')
        || path.split('/').any(|part| part == "..")
    {
        return Err(invalid_row(
            "held_findings",
            id,
            "path",
            &"expected a path relative to the repository",
        ));
    }
    let line = read_finding_line(row, id)?;
    let text = read_column(row, "held_findings", id, "text")?;
    let evidence = read_evidence(row, id)?;
    Ok(HeldAnchor {
        path,
        line,
        text,
        evidence,
    })
}

pub(crate) fn read_finding_line(row: &Row<'_>, id: &str) -> Result<usize, LedgerReadFailure> {
    let stored_line: i64 = read_column(row, "held_findings", id, "line")?;
    usize::try_from(stored_line)
        .ok()
        .filter(|&line| line > 0)
        .ok_or_else(|| {
            invalid_row(
                "held_findings",
                id,
                "line",
                &"expected a positive line number",
            )
        })
}

fn read_evidence(row: &Row<'_>, id: &str) -> Result<AnchorEvidence, LedgerReadFailure> {
    let followed = read_revision(row, "held_findings", id, "followed_at")?;
    if !followed.is_empty() {
        return Ok(AnchorEvidence::Followed(followed));
    }
    let recorded = read_revision(row, "held_findings", id, "anchor_commit")?;
    if !recorded.is_empty() {
        return Ok(AnchorEvidence::Recorded(recorded));
    }
    let ticket: String = read_column(row, "held_findings", id, "ticket")?;
    let judging: Option<String> = read_column(row, "tickets", &ticket, "judging_ticket")?;
    if judging.is_some() {
        let checkpoint = read_revision(row, "tickets", &ticket, "checkpoint")?;
        let base = read_revision(row, "tickets", &ticket, "base")?;
        return Ok(AnchorEvidence::judging(checkpoint, base));
    }
    Ok(AnchorEvidence::NoJudgingTicket)
}

pub(crate) fn read_revision(
    row: &Row<'_>,
    table: &'static str,
    key: &str,
    column: &'static str,
) -> Result<String, LedgerReadFailure> {
    let revision: String = read_column(row, table, key, column)?;
    if revision.contains('\0') {
        return Err(invalid_row(table, key, column, &"expected a Git revision"));
    }
    Ok(revision)
}

pub(crate) fn read_column<T: FromSql>(
    row: &Row<'_>,
    table: &'static str,
    key: &str,
    column: &'static str,
) -> Result<T, LedgerReadFailure> {
    row.get(column)
        .map_err(|error| invalid_row(table, key, column, &error))
}

pub(crate) fn invalid_row(
    table: &'static str,
    key: &str,
    column: &'static str,
    reason: &impl Display,
) -> LedgerReadFailure {
    LedgerReadFailure::InvalidRow {
        table,
        key: key.to_owned(),
        detail: format!("{column}: {reason}"),
    }
}

impl AnchorEvidence {
    pub(crate) fn judging(checkpoint: String, base: String) -> Self {
        let revisions = match (checkpoint.is_empty(), base.is_empty()) {
            (true, true) => return Self::NoJudgingTicket,
            (true, false) => JudgingCommits::One(base),
            (false, true) => JudgingCommits::One(checkpoint),
            (false, false) => JudgingCommits::CheckpointAndBase([checkpoint, base]),
        };
        Self::Judging(JudgingRevisions(revisions))
    }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::path::PathBuf;

    use rusqlite::Connection;

    use super::LedgerReadFailure;
    use super::LedgerSnapshot;
    use super::capture::Capture;
    use super::constants::BUILD_CONFIG;
    use super::constants::BUILD_ROOT;
    use super::constants::CAPTURE_FOLDER;
    use super::constants::LEDGER_FILE;
    use crate::constants::LEDGER_SCHEMA_VERSIONS;

    fn open_writer(directory: &Path) -> (PathBuf, Connection) {
        let build = directory.join("build");
        fs::create_dir(&build).expect("create build folder");
        fs::create_dir(directory.join("temp")).expect("create temporary folder");
        fs::write(
            directory.join(BUILD_CONFIG),
            format!("{BUILD_ROOT}={}\n", build.display()),
        )
        .expect("write build settings");
        let repository = directory.join("fixture-repo");
        fs::create_dir(&repository).expect("create repository folder");
        let path = repository.join(LEDGER_FILE);
        let writer = Connection::open(&path).expect("create ledger");
        writer
            .execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE schema_version(version INTEGER);")
            .expect("create schema in WAL");
        writer
            .execute(
                "INSERT INTO schema_version VALUES (?1)",
                [LEDGER_SCHEMA_VERSIONS[0]],
            )
            .expect("write schema version");
        (path, writer)
    }

    fn read_fixture<R>(
        path: &Path,
        read: impl FnMut(&Connection) -> Result<R, LedgerReadFailure>,
    ) -> Result<R, LedgerReadFailure> {
        let root = path.parent().and_then(Path::parent).expect("fixture root");
        LedgerSnapshot::read_projection_with(
            path,
            |repository| Capture::create_in(repository, root, &root.join("temp")),
            read,
        )
    }

    fn read_copy_path(path: &Path) -> PathBuf {
        read_fixture(path, |connection| {
            let copy = PathBuf::from(connection.path().expect("read SQLite path"));
            assert_ne!(copy, path);
            assert!(copy.is_file());
            Ok::<_, LedgerReadFailure>(copy)
        })
        .expect("read WAL snapshot")
    }

    #[test]
    fn wal_capture_avoids_system_temp() {
        let directory = tempfile::tempdir().expect("create ledger folder");
        let (path, _writer) = open_writer(directory.path());
        let copy = read_copy_path(&path);
        assert!(
            copy.starts_with(
                directory
                    .path()
                    .join("build")
                    .canonicalize()
                    .expect("resolve build folder")
            ),
            "copy at {}",
            copy.display()
        );
        let captures = copy
            .parent()
            .and_then(Path::parent)
            .expect("capture folder");
        assert!(
            captures.ends_with(Path::new("fixture-repo/fixture-repo-style").join(CAPTURE_FOLDER))
        );
        assert!(!copy.exists());
    }

    #[test]
    fn wal_capture_keeps_an_active_copy() {
        let directory = tempfile::tempdir().expect("create ledger folder");
        let (path, _writer) = open_writer(directory.path());
        read_fixture(&path, |connection| {
            let active = Path::new(connection.path().expect("read SQLite path"));
            let second = read_copy_path(&path);
            assert_ne!(active, second);
            assert!(active.is_file());
            Ok::<_, LedgerReadFailure>(())
        })
        .expect("read overlapping snapshots");
    }

    #[test]
    fn wal_capture_leaves_an_abandoned_copy_unchanged() {
        let directory = tempfile::tempdir().expect("create ledger folder");
        let (path, _writer) = open_writer(directory.path());
        let copy = read_copy_path(&path);
        fs::create_dir(copy.parent().expect("snapshot folder")).expect("restore snapshot folder");
        fs::write(&copy, b"partial").expect("write abandoned copy");

        let second = read_copy_path(&path);
        assert!(!second.exists());
        assert_eq!(fs::read(copy).expect("read abandoned copy"), b"partial");
    }
}
