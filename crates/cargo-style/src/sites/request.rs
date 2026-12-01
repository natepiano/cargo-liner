//! Parse a sites request and write its reply.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::path::PathBuf;

use serde::Serialize;

use super::catalog::Catalog;
use super::catalog::Rule;
use super::committed_sites::CommittedSites;
use super::committed_sites::Site;
use super::committed_sites::SitesOutcome;
use super::constants::ALL_FLAG;
use super::constants::SITES_REPLY_SCHEMA;
use super::constants::TIP_FLAG;
use super::failure::SitesFailure;
use super::ledger::ListedTip;
use super::ledger::SitesLedger;
use super::source_tree::SourceTree;
use crate::constants::CHECKOUT_FLAG;
use crate::finding_source::FindingSource;

pub(crate) struct SitesRequest {
    repo:           PathBuf,
    ledger:         PathBuf,
    checkout:       CheckoutSource,
    listed_tip:     ListedTip,
    rule_selection: RuleSelection,
}

pub(crate) enum CheckoutSource {
    Repository,
    Explicit(PathBuf),
}

impl CheckoutSource {
    pub(crate) fn path<'a>(&'a self, repository: &'a Path) -> &'a Path {
        match self {
            Self::Repository => repository,
            Self::Explicit(path) => path,
        }
    }
}

/// The rules that one request lists.
enum RuleSelection {
    One(String),
    /// Every listing rule, in one reply, as Python `_refresh_candidate_sites` lists them.
    All,
}

impl SitesRequest {
    pub(crate) fn parse(
        mut arguments: impl Iterator<Item = OsString>,
    ) -> Result<Self, SitesFailure> {
        let mut repo = None;
        let mut ledger = None;
        let mut checkout = None;
        let mut tip = None;
        let mut rule_selection = None;
        while let Some(argument) = arguments.next() {
            let slot = match argument.to_str() {
                Some("--repo") => &mut repo,
                Some("--ledger") => &mut ledger,
                Some(CHECKOUT_FLAG) => &mut checkout,
                Some(TIP_FLAG) if tip.is_none() => {
                    let commit = arguments.next().ok_or(SitesFailure::Arguments)?;
                    tip = Some(commit.into_string().map_err(|_| SitesFailure::Arguments)?);
                    continue;
                },
                Some(ALL_FLAG) if rule_selection.is_none() => {
                    rule_selection = Some(RuleSelection::All);
                    continue;
                },
                Some(text)
                    if !text.is_empty() && !text.starts_with('-') && rule_selection.is_none() =>
                {
                    rule_selection = Some(RuleSelection::One(text.to_owned()));
                    continue;
                },
                _ => return Err(SitesFailure::Arguments),
            };
            if slot.is_some() {
                return Err(SitesFailure::Arguments);
            }
            *slot = Some(arguments.next().ok_or(SitesFailure::Arguments)?.into());
        }
        Ok(Self {
            repo:           repo.ok_or(SitesFailure::Arguments)?,
            ledger:         ledger.ok_or(SitesFailure::Arguments)?,
            checkout:       checkout.map_or(CheckoutSource::Repository, CheckoutSource::Explicit),
            listed_tip:     tip.map_or(ListedTip::Synced, ListedTip::Commit),
            rule_selection: rule_selection.ok_or(SitesFailure::Arguments)?,
        })
    }

    pub(crate) fn answer(self) -> Result<(), SitesFailure> {
        let catalog = Catalog::read(self.checkout.path(&self.repo))?;
        let mut source = FindingSource::open(&self.repo)?;
        let mut line = match &self.rule_selection {
            RuleSelection::One(rule) => {
                self.rule_reply(&catalog, catalog.rule(rule)?, &mut source)?
            },
            RuleSelection::All => self.all_reply(&catalog, &mut source)?,
        };
        line.push(b'\n');
        io::Write::write_all(&mut io::stdout().lock(), &line)?;
        Ok(())
    }

    fn rule_reply(
        &self,
        catalog: &Catalog,
        rule: &Rule,
        source: &mut FindingSource<'_>,
    ) -> Result<Vec<u8>, SitesFailure> {
        let ledger = SitesLedger::read(&self.ledger, catalog, rule, &self.listed_tip, source)?;
        let tree = SourceTree::read(source, &ledger.tip)?;
        let outcome = CommittedSites {
            repo: &self.repo,
            source,
            tree: &tree,
            catalog,
        }
        .outcome(rule, ledger.history)?;
        Ok(serde_json::to_vec(&SitesReply {
            schema: SITES_REPLY_SCHEMA,
            rule: &rule.id,
            observed: SitesObservation {
                tip:             &ledger.tip,
                rule_pin:        &rule.pin,
                ledger_revision: LedgerRevision::Absent,
            },
            outcome,
        })?)
    }

    fn all_reply(
        &self,
        catalog: &Catalog,
        source: &mut FindingSource<'_>,
    ) -> Result<Vec<u8>, SitesFailure> {
        self.listed_tip
            .read(&self.ledger, source, |connection, commit, source| {
                let tip = source.tip(commit)?;
                let tree = SourceTree::read(source, commit)?;
                let rules = CommittedSites {
                    repo: &self.repo,
                    source,
                    tree: &tree,
                    catalog,
                }
                .listed_rules(connection, commit, &tip)?;
                Ok(serde_json::to_vec(&AllSitesReply {
                    schema: SITES_REPLY_SCHEMA,
                    observed: AllSitesObservation {
                        tip:             commit,
                        rule_pins:       catalog.listing_pins().collect(),
                        ledger_revision: LedgerRevision::Absent,
                    },
                    rules,
                })?)
            })
    }
}

#[derive(Serialize)]
struct SitesReply<'a> {
    schema:   u32,
    rule:     &'a str,
    observed: SitesObservation<'a>,
    #[serde(flatten)]
    outcome:  SitesOutcome,
}

#[derive(Serialize)]
struct SitesObservation<'a> {
    tip:             &'a str,
    rule_pin:        &'a str,
    ledger_revision: LedgerRevision,
}

#[derive(Serialize)]
struct AllSitesReply<'a> {
    schema:   u32,
    observed: AllSitesObservation<'a>,
    rules:    BTreeMap<String, Vec<Site>>,
}

#[derive(Serialize)]
struct AllSitesObservation<'a> {
    tip:             &'a str,
    rule_pins:       BTreeMap<&'a str, &'a str>,
    ledger_revision: LedgerRevision,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum LedgerRevision {
    Absent,
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::ListedTip;
    use super::RuleSelection;
    use super::SitesFailure;
    use super::SitesRequest;

    fn parse(arguments: &[&str]) -> Result<SitesRequest, SitesFailure> {
        let base = ["--repo", "repo", "--ledger", "ledger.sqlite"];
        SitesRequest::parse(base.iter().chain(arguments).map(OsString::from))
    }

    #[test]
    fn all_with_a_named_tip_parses() -> Result<(), SitesFailure> {
        let request = parse(&["--tip", "abc", "--all"])?;
        assert!(matches!(request.rule_selection, RuleSelection::All));
        assert!(matches!(request.listed_tip, ListedTip::Commit(ref commit) if commit == "abc"));
        Ok(())
    }

    #[test]
    fn one_rule_reads_the_synced_tip() -> Result<(), SitesFailure> {
        let request = parse(&["global:rust/marker.md"])?;
        assert!(
            matches!(request.rule_selection, RuleSelection::One(ref rule) if rule == "global:rust/marker.md")
        );
        assert!(matches!(request.listed_tip, ListedTip::Synced));
        Ok(())
    }

    #[test]
    fn conflicting_selections_and_repeated_tips_are_refused() {
        for arguments in [
            &["--all", "global:rust/marker.md"][..],
            &["global:rust/marker.md", "--all"],
            &["--all", "--all"],
            &["--tip", "abc", "--tip", "def", "--all"],
            &["--tip"],
            &[],
        ] {
            assert!(
                matches!(parse(arguments), Err(SitesFailure::Arguments)),
                "{arguments:?} must be refused"
            );
        }
    }
}
