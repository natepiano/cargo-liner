//! Plan ticket paths on one ledger connection. Only proposals need repository data.

use std::collections::BTreeSet;
use std::collections::HashSet;
use std::error::Error;

use rusqlite::Connection;
use rusqlite::OptionalExtension as _;
use rusqlite::Row;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;

use super::paths;
use super::paths::OpenTicketReservations;

/// The saved reservation with its paths, moves, names and roots in ledger order.
#[derive(Deserialize, Serialize)]
pub(crate) struct TicketReservation {
    #[serde(default)]
    pub(super) base:       ReservationBase,
    pub(super) paths:      Vec<ReservedPath>,
    #[serde(default)]
    pub(super) moves:      Vec<ReservedMove>,
    #[serde(default)]
    pub(super) names:      Vec<String>,
    #[serde(default)]
    pub(super) attributes: PathAttributes,
    pub(super) roots:      Vec<String>,
}

/// The commit used to plan the reservation, if recorded.
#[derive(Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(from = "String")]
pub(super) enum ReservationBase {
    Recorded(String),
    #[default]
    Unrecorded,
}

impl From<String> for ReservationBase {
    fn from(commit: String) -> Self {
        if commit.is_empty() {
            Self::Unrecorded
        } else {
            Self::Recorded(commit)
        }
    }
}

impl Serialize for ReservationBase {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(match self {
            Self::Recorded(commit) => commit,
            Self::Unrecorded => "",
        })
    }
}

/// A path and its role in the reservation.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct ReservedPath(pub(super) String, pub(super) ReservationRole);

/// The source and destination of a move in the reservation.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct ReservedMove(pub(super) String, pub(super) String);

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(from = "bool")]
#[serde(into = "bool")]
pub(super) enum PathAttributes {
    Scan,
    #[default]
    Skip,
}

impl From<bool> for PathAttributes {
    fn from(scan: bool) -> Self { if scan { Self::Scan } else { Self::Skip } }
}

impl From<PathAttributes> for bool {
    fn from(attributes: PathAttributes) -> Self { matches!(attributes, PathAttributes::Scan) }
}

// Python sorts paths by the serialized role when two entries share a path.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub(super) enum ReservationRole {
    #[serde(rename = "checkpoint edit")]
    CheckpointEdit,
    #[serde(rename = "existing destination")]
    ExistingDestination,
    #[serde(rename = "new destination")]
    NewDestination,
    #[serde(rename = "recorded need")]
    RecordedNeed,
    #[serde(rename = "reference update")]
    ReferenceUpdate,
    Source,
    #[serde(rename = "widened path")]
    WidenedPath,
}

impl TicketReservation {
    pub(crate) fn reserved_paths(&self) -> HashSet<String> {
        self.paths
            .iter()
            .map(|ReservedPath(path, _)| path.clone())
            .collect()
    }

    pub(crate) fn into_open_reservations(self) -> OpenTicketReservations {
        OpenTicketReservations {
            paths: self
                .paths
                .into_iter()
                .map(|ReservedPath(path, _)| path)
                .collect(),
            roots: self.roots.into_iter().collect(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Change {
    Assign,
    Plan,
    Update {
        previous: TicketReservation,
        release:  bool,
    },
}

#[derive(Debug, thiserror::Error)]
pub(super) enum Refusal {
    #[error("{0}")]
    Invalid(String),
    #[error("overlap: {} held by ticket {holder}", paths.join(", "))]
    Overlap { paths: Vec<String>, holder: String },
}

/// The proposal edits visible to the transaction that owns the reservation.
#[derive(Deserialize, Serialize)]
pub(super) struct ProposalEdits {
    pub(super) findings: Vec<[String; 5]>,
    pub(super) needs:    Vec<String>,
}

impl ProposalEdits {
    pub(super) fn read(
        db: &Connection,
        id: &str,
        row: &Row<'_>,
        freed: &HashSet<String>,
    ) -> Result<Self, Box<dyn Error>> {
        let mut ids: String = row.get(6)?;
        if !freed.is_empty() {
            let mut kept: Vec<String> = serde_json::from_str(&ids)?;
            kept.retain(|finding| !freed.contains(finding));
            ids = serde_json::to_string(&kept)?;
        }
        let mut query = db.prepare(
            "SELECT j.value,h.path,h.kind,h.before,h.after FROM json_each(?) j
             LEFT JOIN held_findings h ON h.finding_id=j.value ORDER BY j.key",
        )?;
        let mut rows = query.query([&ids])?;
        let mut findings = Vec::new();
        while let Some(item) = rows.next()? {
            let Some(path) = item.get::<_, Option<String>>(1)? else {
                return Err(Refusal::Invalid(format!("{id}: findings cannot be read")).into());
            };
            findings.push([item.get(0)?, path, item.get(2)?, item.get(3)?, item.get(4)?]);
        }
        if findings.is_empty() {
            return Err(Refusal::Invalid(format!("{id}: findings cannot be read")).into());
        }
        let mut needs = db.prepare(
            "SELECT path FROM finding_needs WHERE finding_id IN (SELECT value FROM json_each(?1))
             UNION SELECT path FROM blocked_finding_needs WHERE ?2 AND finding_id IN (SELECT value FROM json_each(?1))",
        )?;
        let needs = needs
            .query_map((ids, row.get::<_, bool>(7)?), |r| r.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        Ok(Self { findings, needs })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PlanRequest<W> {
    pub(super) id:         String,
    pub(super) change:     Change,
    #[serde(default)]
    pub(super) report:     bool,
    pub(super) trees:      Option<(String, BTreeSet<String>)>,
    pub(super) checkpoint: Option<String>,
    #[serde(default)]
    pub(super) freed:      HashSet<String>,
    #[serde(default)]
    pub(super) yielded:    Vec<String>,
    #[serde(default)]
    pub(super) branch_tip: String,
    #[serde(default)]
    pub(super) head:       String,
    #[serde(default)]
    pub(super) actual:     Vec<String>,
    #[serde(default)]
    pub(super) word_class: W,
}

impl<W> PlanRequest<W> {
    pub(crate) fn after_yield(
        db: &Connection,
        id: String,
        path: String,
        freed: HashSet<String>,
        word_class: W,
    ) -> Result<Self, Box<dyn Error>> {
        let saved: String = db
            .query_row(
                "SELECT plan FROM ticket_reservations WHERE ticket=?",
                [&id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| format!("{id}: missing saved reservation"))?;
        let previous = serde_json::from_str(&saved)?;
        Ok(Self {
            id,
            change: Change::Update {
                previous,
                release: true,
            },
            report: true,
            trees: None,
            checkpoint: None,
            freed,
            yielded: vec![path],
            branch_tip: String::new(),
            head: String::new(),
            actual: Vec::new(),
            word_class,
        })
    }

    pub(super) fn report(
        self,
        db: &Connection,
        revision: impl Serialize,
        proposal: impl FnOnce(
            &mut TicketReservation,
            &str,
            &Row<'_>,
            &str,
            BTreeSet<String>,
            HashSet<String>,
            W,
        ) -> Result<(), Box<dyn Error>>,
    ) -> Result<Value, Box<dyn Error>> {
        let report = self.report;
        match self.plan(db, proposal) {
            Ok(plan) => Ok(json!({"plan":plan,"revision":revision})),
            Err(error) if report => match error.downcast_ref::<Refusal>() {
                Some(Refusal::Invalid(reason)) => Ok(json!({"refused":reason,"revision":revision})),
                Some(Refusal::Overlap { paths, holder }) => {
                    Ok(json!({"overlap":paths,"holder":holder,"revision":revision}))
                },
                None => Err(error),
            },
            Err(error) => Err(error),
        }
    }

    pub(super) fn plan(
        self,
        db: &Connection,
        proposal: impl FnOnce(
            &mut TicketReservation,
            &str,
            &Row<'_>,
            &str,
            BTreeSet<String>,
            HashSet<String>,
            W,
        ) -> Result<(), Box<dyn Error>>,
    ) -> Result<TicketReservation, Box<dyn Error>> {
        let id = &self.id;
        let mut query = db.prepare(
            "SELECT unit,kind,base,checkpoint,files,crate,finding_ids,state='queued',
            coalesce((SELECT tip FROM sync WHERE id=1),'') FROM tickets WHERE id=?",
        )?;
        let mut rows = query.query([id])?;
        let row = rows.next()?.ok_or_else(|| format!("unknown ticket {id}"))?;
        let unit: String = row.get(0)?;
        let kind: String = row.get(1)?;
        let mut base: String = row.get(2)?;
        if let Some((requested, _)) = &self.trees {
            base.clone_from(requested);
        } else if base.is_empty() {
            base = match &self.change {
                Change::Update { previous, .. } => match &previous.base {
                    ReservationBase::Recorded(commit) => commit.clone(),
                    ReservationBase::Unrecorded => String::new(),
                },
                _ if self.branch_tip.is_empty() => self.head,
                _ => self.branch_tip,
            };
        }
        let mut plan = TicketReservation {
            base:       base.clone().into(),
            paths:      self
                .actual
                .into_iter()
                .map(|path| ReservedPath(path, ReservationRole::CheckpointEdit))
                .collect(),
            names:      Vec::new(),
            moves:      Vec::new(),
            attributes: PathAttributes::Skip,
            roots:      Vec::new(),
        };
        let mut widened = db.prepare("SELECT path FROM ticket_widened_paths WHERE ticket=?")?;
        for path in widened.query_map([id], |r| r.get(0))? {
            plan.paths
                .push(ReservedPath(path?, ReservationRole::WidenedPath));
        }
        if kind == "proposal" {
            let commits = match self.trees {
                Some((_, commits)) => commits,
                None => BTreeSet::from([
                    base.clone(),
                    self.checkpoint.unwrap_or(row.get(3)?),
                    row.get(8)?,
                ]),
            };
            proposal(
                &mut plan,
                id,
                row,
                &base,
                commits,
                self.freed,
                self.word_class,
            )?;
        } else {
            let files: Vec<String> = serde_json::from_str(&row.get::<_, String>(4)?)?;
            if files.is_empty() {
                if kind == "structure" {
                    plan.roots.push(row.get(5)?);
                } else if plan.paths.is_empty() {
                    return Err(Refusal::Invalid(format!("{id}: empty pipeline footprint")).into());
                }
            }
            let mut statement = db.prepare("SELECT path FROM ticket_yields WHERE ticket=?")?;
            let mut yielded = statement
                .query_map([id], |r| r.get(0))?
                .collect::<Result<HashSet<String>, _>>()?;
            yielded.extend(self.yielded);
            plan.paths.extend(
                files
                    .into_iter()
                    .filter(|p| !yielded.contains(p))
                    .map(|p| ReservedPath(p, ReservationRole::Source)),
            );
        }
        plan.validate(db, id, &unit, self.change)?;
        plan.paths.sort_unstable();
        plan.paths.dedup();
        Ok(plan)
    }
}

impl TicketReservation {
    pub(crate) fn relative(path: &str) -> Result<String, String> {
        if path.starts_with('/') || path.split('/').any(|part| part == "..") {
            return Err(format!("path must be relative to the repository: {path}"));
        }
        let parts = path
            .split('/')
            .filter(|part| !matches!(*part, "" | "."))
            .collect::<Vec<_>>();
        Ok(if parts.is_empty() {
            ".".to_owned()
        } else {
            parts.join("/")
        })
    }

    pub(super) fn validate(
        &mut self,
        db: &Connection,
        id: &str,
        unit: &str,
        change: Change,
    ) -> Result<(), Box<dyn Error>> {
        match change {
            Change::Plan => {},
            Change::Assign => {
                check(db, id, unit, &self.reserved_paths(), &self.roots, false)?;
                let needs = self
                    .paths
                    .iter()
                    .filter(|p| p.1 == ReservationRole::RecordedNeed)
                    .map(|p| p.0.clone())
                    .collect();
                check(db, id, unit, &needs, &[], true)?;
            },
            Change::Update { previous, release } => {
                let held = previous.reserved_paths();
                let added = self
                    .reserved_paths()
                    .into_iter()
                    .filter(|p| {
                        !held.contains(p)
                            && !previous.roots.iter().any(|root| paths::under(p, root))
                    })
                    .collect();
                check(db, id, unit, &added, &[], false)?;
                if !release {
                    self.paths.extend(previous.paths.into_iter().filter(|p| {
                        matches!(
                            p.1,
                            ReservationRole::ReferenceUpdate | ReservationRole::CheckpointEdit
                        )
                    }));
                }
            },
        }
        Ok(())
    }
}

fn check(
    db: &Connection,
    id: &str,
    unit: &str,
    paths: &HashSet<String>,
    roots: &[String],
    same: bool,
) -> Result<(), Box<dyn Error>> {
    if paths.is_empty() && roots.is_empty() {
        return Ok(());
    }
    let roots = roots.iter().map(String::as_str).collect::<Vec<_>>();
    let mut q=db.prepare("SELECT t.id,r.plan FROM tickets t LEFT JOIN ticket_reservations r ON r.ticket=t.id
        WHERE t.state IN ('assigned','checkpointed') AND t.id<>?1 AND (?2 OR t.unit<>?3) ORDER BY t.created_at,t.id")?;
    let mut rows = q.query((id, same, unit))?;
    while let Some(row) = rows.next()? {
        let holder: String = row.get(0)?;
        let encoded = row
            .get::<_, Option<String>>(1)?
            .ok_or_else(|| format!("{holder}: missing saved reservation"))?;
        let held: TicketReservation = serde_json::from_str(&encoded)?;
        let mut overlap = held
            .into_open_reservations()
            .overlaps(paths, &roots)
            .into_iter()
            .collect::<Vec<_>>();
        if !overlap.is_empty() {
            overlap.sort_unstable();
            return Err(Refusal::Overlap {
                paths: overlap,
                holder,
            }
            .into());
        }
    }
    Ok(())
}
