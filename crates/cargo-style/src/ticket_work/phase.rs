//! Check the selected phase against the ticket before the adapter publishes it.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use serde::Deserialize;
use serde::Serialize;

use crate::queue::reply::TicketKind;
use crate::queue::tickets;

const SINGLE_TEAM_LIMIT: usize = 12;

#[derive(Deserialize)]
pub(super) struct Phase {
    ticket:   String,
    kind:     TicketKind,
    family:   String,
    files:    Vec<String>,
    selected: Selection,
    current:  Current,
    plan:     String,
    rendered: String,
}

#[derive(Deserialize)]
struct Selection {
    rule_texts:      Vec<Pin>,
    held_findings:   Vec<Site>,
    waived_findings: Vec<Site>,
    review_scope:    Scope,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Scope {
    Production,
    TestOnly,
}

/// Item 1691 supplies the ordered pins, current finding sites and widened paths.
#[derive(Deserialize)]
struct Current {
    pins:        Vec<Pin>,
    findings:    BTreeMap<String, Location>,
    widened:     Vec<String>,
    /// Map each rule file name without its extension to the Git blob of its contents.
    saved_blobs: BTreeMap<String, String>,
}

#[derive(Deserialize, PartialEq, Eq)]
struct Pin {
    rule: String,
    blob: String,
}

#[derive(Deserialize)]
struct Site {
    finding_id: String,
    kind:       String,
    #[serde(flatten)]
    location:   Location,
}

#[derive(Deserialize, PartialEq, Eq)]
struct Location {
    path: String,
    line: usize,
}

#[derive(Serialize)]
#[serde(tag = "next", rename_all = "snake_case")]
pub(super) enum Preparation<'a> {
    StalePins,
    StaleFinding {
        finding_id: &'a str,
    },
    InvalidPhase,
    MissingHeading,
    Ready {
        workers: Workers,
        restore: BTreeSet<&'a str>,
        plan:    Option<String>,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Workers {
    TwoJudges,
    Writer,
    TwoWriters,
    WriterAndTester,
}

impl Phase {
    pub(super) fn prepare(&self) -> Preparation<'_> {
        if self.current.pins != self.selected.rule_texts {
            return Preparation::StalePins;
        }
        for finding in self
            .selected
            .held_findings
            .iter()
            .chain(&self.selected.waived_findings)
        {
            if self.current.findings.get(&finding.finding_id) != Some(&finding.location) {
                return Preparation::StaleFinding {
                    finding_id: &finding.finding_id,
                };
            }
        }
        if self.rendered.lines().next().and_then(ticket_id) != Some(self.ticket.as_str()) {
            return Preparation::InvalidPhase;
        }
        let Some(updated) = self.updated_plan() else {
            return Preparation::MissingHeading;
        };
        let restore = self
            .current
            .pins
            .iter()
            .filter(|pin| self.current.saved_blobs.get(&pin.blob) != Some(&pin.blob))
            .map(|pin| pin.blob.as_str())
            .collect();
        Preparation::Ready {
            workers: self.workers(),
            restore,
            plan: (updated != self.plan).then_some(updated),
        }
    }

    fn workers(&self) -> Workers {
        if self.kind == TicketKind::Read
            && self.family == "names"
            && !self
                .current
                .pins
                .iter()
                .any(|pin| tickets::name_bindings(&pin.rule))
        {
            return Workers::TwoJudges;
        }
        let held = &self.selected.held_findings;
        if self.kind == TicketKind::Proposal
            && !held.is_empty()
            && self.current.widened.is_empty()
            && (held.iter().all(|site| site.kind == "rename")
                || matches!(self.selected.review_scope, Scope::TestOnly))
        {
            return Workers::Writer;
        }
        if self.files.len() > SINGLE_TEAM_LIMIT {
            return Workers::TwoWriters;
        }
        Workers::WriterAndTester
    }

    /// Preserve active phases and the whitespace between adjacent phases.
    fn updated_plan(&self) -> Option<String> {
        let mut updated = String::new();
        let mut cursor = 0;
        let mut insertion = None;
        let mut offset = 0;
        for line in self.plan.split_inclusive('\n') {
            let start = offset;
            offset += line.len();
            if line.trim_end() == "## Phases" && insertion.is_none() {
                insertion = Some(self.plan.len());
            } else if line.starts_with("## ") && insertion == Some(self.plan.len()) {
                insertion = Some(start);
            }
            if ticket_id(line) != Some(self.ticket.as_str()) {
                continue;
            }
            if !line.contains("status: todo") {
                return Some(self.plan.clone());
            }
            let body = &self.plan[offset..];
            let end = offset
                + body
                    .split_inclusive('\n')
                    .take_while(|part| !part.starts_with("### Phase ") && !part.starts_with("## "))
                    .map(str::len)
                    .sum::<usize>();
            let previous = &self.plan[start..end];
            let suffix = &previous[previous.trim_end().len()..];
            updated.push_str(&self.plan[cursor..start]);
            updated.push_str(self.rendered.trim_end());
            updated.push_str(if suffix.contains('\n') { suffix } else { "\n" });
            cursor = end;
        }
        if cursor == 0 {
            let end = insertion?;
            updated.push_str(self.plan[..end].trim_end());
            updated.push_str("\n\n");
            updated.push_str(&self.rendered);
            cursor = end;
        }
        updated.push_str(&self.plan[cursor..]);
        Some(updated)
    }
}

fn ticket_id(line: &str) -> Option<&str> {
    let (number, rest) = line.strip_prefix("### Phase ")?.split_once(" — ")?;
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    rest.split_whitespace().next()
}
