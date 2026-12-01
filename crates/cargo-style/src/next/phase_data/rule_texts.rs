//! Read the pinned rule texts of a ticket, as Python `pinned_rule_texts` does.

use std::collections::BTreeMap;
use std::fs;

use rusqlite::Connection;
use serde::Serialize;

use super::PhaseDataFailure;
use crate::constants::UNCOVERED;
use crate::ledger_read::tickets;
use crate::ledger_read::tickets::PinnedText;
use crate::next::reply::TicketOrigin;
use crate::sites::Catalog;

/// One rule of the ticket with the text of its pin.
#[derive(Serialize)]
pub(super) struct PinnedRuleText {
    rule: String,
    blob: String,
    text: String,
}

impl PinnedRuleText {
    pub(super) fn rule(&self) -> &str { &self.rule }

    pub(super) fn text(&self) -> &str { &self.text }

    /// The texts of the ticket's rules, in ticket order. A new ticket pins each rule at the
    /// catalog blob; when the ledger does not store that text yet, the rule file gives it.
    pub(super) fn read(
        connection: &Connection,
        catalog: &Catalog,
        id: &str,
        rules: &[String],
        origin: TicketOrigin,
    ) -> Result<Vec<Self>, PhaseDataFailure> {
        let pins = match origin {
            TicketOrigin::New => rules
                .iter()
                .map(|rule| Ok((rule.clone(), catalog.rule(canonical(rule))?.pin.clone())))
                .collect::<Result<BTreeMap<_, _>, PhaseDataFailure>>()?,
            TicketOrigin::Retained => tickets::rule_blobs(connection, id)?,
        };
        rules
            .iter()
            .map(|rule| {
                let blob = pins.get(rule).ok_or_else(|| PhaseDataFailure::MissingPin {
                    ticket: id.to_owned(),
                    rule:   rule.clone(),
                })?;
                let bytes = match (tickets::rule_text(connection, blob)?, origin) {
                    (PinnedText::Stored(bytes), _) => bytes,
                    (PinnedText::Missing, TicketOrigin::New) => {
                        let path = catalog.rule(canonical(rule))?.path();
                        fs::read(path).map_err(|error| PhaseDataFailure::RuleFile {
                            path: path.to_owned(),
                            error,
                        })?
                    },
                    (PinnedText::Missing, TicketOrigin::Retained) => {
                        return Err(PhaseDataFailure::MissingText {
                            ticket: id.to_owned(),
                            blob:   blob.clone(),
                        });
                    },
                };
                Ok(Self {
                    rule: rule.clone(),
                    blob: blob.clone(),
                    text: String::from_utf8_lossy(&bytes).into_owned(),
                })
            })
            .collect()
    }
}

/// The catalog rule of a ticket rule: an `#uncovered` rule reads its partial rule's text.
fn canonical(rule: &str) -> &str { rule.strip_suffix(UNCOVERED).unwrap_or(rule) }
