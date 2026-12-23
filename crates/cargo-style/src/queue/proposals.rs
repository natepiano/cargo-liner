//! Read proposals from their files or from the production adapter.

use std::collections::HashMap;
use std::io;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;

use super::proposal_header::ProposalHeader;
use crate::outside_reads;

/// The place that holds the live state of each proposal.
#[derive(Default, Deserialize)]
#[serde(from = "HashMap<PathBuf, SuppliedProposal>")]
pub(crate) enum ProposalSource {
    /// The adapter supplies each proposal. A saved file is not live.
    Supplied(HashMap<PathBuf, SuppliedProposal>),
    #[default]
    Files,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SuppliedProposal {
    fields: HashMap<String, Vec<String>>,
    body:   String,
}

pub(crate) enum Proposal {
    File(String),
    Supplied(SuppliedProposal),
}

impl From<HashMap<PathBuf, SuppliedProposal>> for ProposalSource {
    fn from(proposals: HashMap<PathBuf, SuppliedProposal>) -> Self { Self::Supplied(proposals) }
}

impl ProposalSource {
    pub(crate) fn read(&self, path: &Path) -> io::Result<Proposal> {
        match self {
            Self::Files => outside_reads::read_to_string(path).map(Proposal::File),
            Self::Supplied(proposals) => proposals
                .get(path)
                .cloned()
                .map(Proposal::Supplied)
                .ok_or_else(|| {
                    io::Error::new(
                        ErrorKind::NotFound,
                        format!("no supplied proposal: {}", path.display()),
                    )
                }),
        }
    }
}

impl Proposal {
    pub(crate) fn header(&self) -> ProposalHeader<'_> {
        match self {
            Self::File(text) => ProposalHeader::from(text.as_str()),
            Self::Supplied(proposal) => ProposalHeader::from(&proposal.fields),
        }
    }

    /// The text that holds the generated decision. The text of a file includes its header.
    pub(crate) fn text(&self) -> &str {
        match self {
            Self::File(text) => text,
            Self::Supplied(proposal) => &proposal.body,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::io::ErrorKind;
    use std::path::Path;

    use serde::Deserialize;
    use serde_json::json;

    use super::ProposalSource;

    #[derive(Deserialize)]
    struct State {
        #[serde(default)]
        proposals: ProposalSource,
    }

    #[test]
    fn supplied_values_replace_the_saved_files() -> Result<(), Box<dyn Error>> {
        let state: State = serde_json::from_value(json!({"proposals": {
            "/list/L1.md": {
                "fields": {
                    "status": ["open"],
                    "tags": ["issue", "proposal", "style"],
                    "style_rule": ["names \"a, b\" [c]"],
                    "unit": [""],
                },
                "body": "Parent: [[plan]]\n",
            },
        }}))?;
        let proposal = state.proposals.read(Path::new("/list/L1.md"))?;
        let header = proposal.header();
        assert_eq!(header.values("status"), ["open"]);
        assert_eq!(header.values("tags"), ["issue", "proposal", "style"]);
        assert_eq!(header.value("style_rule"), "names \"a, b\" [c]");
        assert_eq!(header.values("unit"), [""; 0]);
        assert_eq!(proposal.text(), "Parent: [[plan]]\n");

        // This file exists, but the adapter did not supply it.
        let missing = state.proposals.read(Path::new(file!())).err();
        assert_eq!(missing.map(|error| error.kind()), Some(ErrorKind::NotFound));
        Ok(())
    }

    #[test]
    fn a_null_value_does_not_select_the_files() {
        assert!(serde_json::from_value::<State>(json!({"proposals": null})).is_err());
    }

    #[test]
    fn a_bad_record_names_its_missing_field() {
        let refusal =
            serde_json::from_value::<State>(json!({"proposals": {"/list/L1.md": {"fields": {}}}}))
                .err()
                .map(|error| error.to_string());
        assert!(refusal.is_some_and(|text| text.contains("body")));
    }

    #[test]
    fn an_absent_key_selects_the_files_and_an_empty_map_does_not() -> Result<(), Box<dyn Error>> {
        let absent: State = serde_json::from_value(json!({}))?;
        assert!(matches!(absent.proposals, ProposalSource::Files));
        let empty: State = serde_json::from_value(json!({"proposals": {}}))?;
        assert!(matches!(empty.proposals, ProposalSource::Supplied(_)));
        Ok(())
    }
}
