//! Key the stored site membership by every input that can change it.

use std::io;
use std::path::Path;

use sha2::Digest as _;
use sha2::Sha256;

use super::catalog::Catalog;
use super::catalog::Exclusion;
use super::catalog::Generator;
use super::catalog::Reach;
use super::regex_sites;
use super::regex_sites::RegexTool;
use crate::outside_reads;
use crate::support::digest_encoding;

/// The key of a stored summary, or the reason that no key exists.
pub(crate) enum SummaryKey {
    /// Every input of the summary is in the key.
    Keyed(String),
    /// An input outside the key can change the summary, so no summary is read or stored.
    Unkeyed,
}

/// The inputs outside the tree and the catalog that decide generator output.
pub(super) struct GeneratorTools<'a> {
    pub(super) regex:  Option<&'a RegexTool>,
    pub(super) python: PythonUse,
}

pub(super) enum PythonUse {
    Unused,
    /// The digest of the selected executable: its path, size and modification time.
    Selected(String),
}

impl PythonUse {
    /// The Python that the catalog's patterns need, or `None` when it cannot be selected. A
    /// fresh calculation then reports the failure only if a pattern runs.
    pub(super) fn read(catalog: &Catalog) -> Option<Self> {
        let needs_python = catalog.prefilter_rules().next().is_some()
            || catalog.generator_rules().any(|(_, generator)| {
                matches!(
                    generator,
                    Generator::Regex(spec) if matches!(spec.exclusion, Exclusion::Pattern(_))
                )
            });
        if !needs_python {
            return Some(Self::Unused);
        }
        let python = regex_sites::python_identity().ok()?;
        let mut identity = Sha256::new();
        update_executable(&mut identity, &python).ok()?;
        Some(Self::Selected(digest_encoding::hexadecimal(
            &identity.finalize(),
        )))
    }
}

/// The key of one stored membership: the commit tree, the rule catalog and the tools.
pub(super) fn key(tree: &str, catalog: &Catalog, tools: &GeneratorTools<'_>) -> String {
    let mut digest = Sha256::new();
    update_part(&mut digest, tree.as_bytes());
    for rule in catalog.rules() {
        update_part(&mut digest, rule.id.as_bytes());
        update_part(&mut digest, rule.pin.as_bytes());
        match &rule.reach {
            Reach::Repository => update_part(&mut digest, b"repository"),
            Reach::Member(directory) => {
                update_part(&mut digest, b"member");
                update_part(&mut digest, directory.as_bytes());
            },
        }
    }
    match tools.regex {
        Some(tool) => update_part(&mut digest, tool.identity().as_bytes()),
        None => update_part(&mut digest, b""),
    }
    match &tools.python {
        PythonUse::Unused => update_part(&mut digest, b""),
        PythonUse::Selected(identity) => update_part(&mut digest, identity.as_bytes()),
    }
    digest_encoding::hexadecimal(&digest.finalize())
}

/// Add one length-prefixed part, so that two part lists never share a digest input.
pub(crate) fn update_part(digest: &mut Sha256, part: &[u8]) {
    digest.update(part.len().to_le_bytes());
    digest.update(part);
}

/// Add the path, size and modification time of an executable, so that a replaced program
/// changes the digest.
pub(super) fn update_executable(digest: &mut Sha256, executable: &Path) -> io::Result<()> {
    let identity = outside_reads::identity(executable)?;
    update_part(digest, executable.as_os_str().as_encoded_bytes());
    digest.update(identity.size.to_le_bytes());
    digest.update(identity.modified.to_le_bytes());
    digest.update(identity.modified_fraction.to_le_bytes());
    Ok(())
}
