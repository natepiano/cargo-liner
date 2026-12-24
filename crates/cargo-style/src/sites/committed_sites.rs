//! List site coordinates and compute their identities at the synced commit.

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::path::Path;

use rusqlite::Connection;
use rusqlite::Error;
use rusqlite::types::Type;
use serde::Serialize;
use sha2::Digest;
use sha2::Sha256;

use super::allow_sites;
use super::catalog::Catalog;
use super::catalog::Generator;
use super::catalog::Listing;
use super::catalog::Rule;
use super::failure::SitesFailure;
use super::ledger;
use super::ledger::ListedCoordinate;
use super::ledger::ListedHistory;
use super::ledger::ListedMembership;
use super::ledger::SitesLedgerFailure;
use super::literal_sites;
use super::manifest_inputs::ManifestBlobs;
use super::manifest_sites;
use super::membership_summary;
use super::membership_summary::GeneratorTools;
use super::membership_summary::PythonUse;
use super::membership_summary::SummaryKey;
use super::module_sites;
use super::observer_sites;
use super::prefilter_sites;
use super::regex_sites;
use super::regex_sites::RegexTool;
use super::rust_sources;
use super::rust_sources::RustSources;
use super::site_scope::SiteScope;
use super::source_tree::SourceTree;
use super::trait_sites;
use super::type_sites;
use crate::finding_source::FindingSource;
use crate::stage_times;
use crate::stage_times::Stage;
use crate::support::digest_encoding;
use crate::tip_view::RepositoryTip;

pub(super) struct CommittedSites<'a, 'repo> {
    pub(super) repo:    &'a Path,
    pub(super) source:  &'a mut FindingSource<'repo>,
    pub(super) tree:    &'a SourceTree,
    pub(super) catalog: &'a Catalog,
}

impl<'a> CommittedSites<'a, '_> {
    pub(super) fn outcome(
        mut self,
        rule: &Rule,
        history: ListedHistory,
    ) -> Result<SitesOutcome, SitesFailure> {
        let mut manifests = ManifestBlobs::new(self.tree);
        manifests.validate_root(self.source)?;
        let checks_regex_tool = match &rule.listing {
            Listing::Candidates(Generator::Regex(_)) => true,
            Listing::Prefilter(_) => self.catalog.has_regex_generator(),
            _ => false,
        };
        let regex_tool = OnceCell::new();
        if checks_regex_tool {
            let _ = RegexTool::read_once(&regex_tool)?;
        }
        let coordinates = match &rule.listing {
            Listing::NoSites => Vec::new(),
            Listing::Candidates(Generator::Unsupported { .. }) => {
                return Ok(SitesOutcome::Unavailable {
                    reason: UnavailableReason::UnsupportedGenerator,
                });
            },
            Listing::Candidates(generator) => match history {
                ListedHistory::UseLegacy(coordinates) => coordinates,
                ListedHistory::Enumerate => {
                    let scope = self.scope()?;
                    let mut coordinates =
                        self.generate(rule, generator, &scope, &regex_tool, &mut manifests)?;
                    coordinates.sort_unstable();
                    coordinates.dedup();
                    coordinates
                },
            },
            Listing::Prefilter(_) => match history {
                ListedHistory::UseLegacy(coordinates) => coordinates,
                ListedHistory::Enumerate => self.prefilter(rule, &regex_tool, &mut manifests)?,
            },
        };
        let sites = coordinates
            .into_iter()
            .map(|coordinate| site(self.tree, &rule.id, &rule.pin, coordinate))
            .collect::<Result<_, _>>()?;
        Ok(SitesOutcome::Listed { sites })
    }

    pub(super) fn membership(
        mut self,
        connection: &Connection,
        commit: &str,
        tip: &RepositoryTip,
        projection: SiteProjection,
    ) -> Result<SiteMembership, SitesFailure> {
        let regex_tool = OnceCell::new();
        if self.catalog.has_regex_generator() {
            let _ = RegexTool::read_once(&regex_tool)?;
        }
        let key = summary_key(self.source, self.catalog, commit, regex_tool.get())?;
        let listing = stage_times::during!(Stage::Ledger, || {
            ledger::listing_source(connection, self.catalog, commit)
        })
        .map_err(SitesLedgerFailure::from)?;
        if matches!(listing, ListedMembership::KeepRows) {
            let membership = stage_times::during!(Stage::Ledger, || {
                SiteMembership::read_legacy(connection, commit, projection)
            })
            .map_err(SitesLedgerFailure::from)?;
            return Ok(membership.keyed(key));
        }
        if let SummaryKey::Keyed(stored_key) = &key
            && let Some(stored) = self.source.cached_membership(stored_key)
            && let Ok(membership) = SiteMembership::decode(&stored, projection)
        {
            self.tree.verify_blobs(self.repo)?;
            ledger::validate_listing_keys(self.catalog)?;
            return Ok(membership.keyed(key));
        }
        let membership =
            stage_times::during!(Stage::Facts, || self.enumerate_membership(tip, &regex_tool))?;
        // Python inserts `listed_rules` after it enumerates all sites.
        ledger::validate_listing_keys(self.catalog)?;
        if let SummaryKey::Keyed(stored_key) = &key
            && let Ok(encoded) = membership.encode()
        {
            self.source.store_membership(stored_key, &encoded);
        }
        Ok(membership.project(projection).keyed(key))
    }

    /// Every coordinate at the tree, from the generators and then the prefilters.
    fn enumerate_membership(
        &mut self,
        tip: &RepositoryTip,
        regex_tool: &OnceCell<RegexTool>,
    ) -> Result<SiteMembership, SitesFailure> {
        let scope = self.scope()?;
        let mut manifests = ManifestBlobs::new(self.tree);
        let mut membership = self.generator_membership(
            &scope,
            regex_tool,
            &mut manifests,
            SiteProjection::Coordinates,
        )?;
        if self.catalog.prefilter_rules().next().is_some() {
            let universe = membership.universe(tip.rust_paths());
            prefilter_sites::enumerate(
                self.source,
                self.tree,
                self.catalog,
                &universe,
                |rule, line| {
                    membership.add(
                        &rule.id,
                        ListedCoordinate {
                            path: line.path.to_owned(),
                            line: line.number,
                            text: line.text.to_owned(),
                        },
                    );
                },
            )?;
        }
        Ok(membership)
    }

    /// The sites of every listing rule at `commit`, by rule, with the full-refresh refusal of
    /// Python `_refresh_candidate_sites`.
    pub(super) fn listed_rules(
        self,
        connection: &Connection,
        commit: &str,
        tip: &RepositoryTip,
    ) -> Result<BTreeMap<String, Vec<Site>>, SitesFailure> {
        let tree = self.tree;
        let catalog = self.catalog;
        let membership = self.membership(connection, commit, tip, SiteProjection::Coordinates)?;
        catalog
            .listing_pins()
            .map(|(rule, pin)| {
                let sites = membership
                    .coordinates(rule)
                    .cloned()
                    .map(|coordinate| site(tree, rule, pin, coordinate))
                    .collect::<Result<_, _>>()?;
                Ok((rule.to_owned(), sites))
            })
            .collect()
    }

    fn scope(&mut self) -> Result<SiteScope<'a>, SitesFailure> {
        self.tree.verify_blobs(self.repo)?;
        SiteScope::read(self.tree, self.source)
    }

    fn prefilter(
        &mut self,
        requested: &Rule,
        regex_tool: &OnceCell<RegexTool>,
        manifests: &mut ManifestBlobs<'_>,
    ) -> Result<Vec<ListedCoordinate>, SitesFailure> {
        let scope = self.scope()?;
        let membership =
            self.generator_membership(&scope, regex_tool, manifests, SiteProjection::Paths)?;
        let universe = membership.universe(scope.rust_paths());
        let mut coordinates = Vec::new();
        prefilter_sites::enumerate(
            self.source,
            self.tree,
            self.catalog,
            &universe,
            |rule, line| {
                if rule.id == requested.id {
                    coordinates.push(ListedCoordinate {
                        path: line.path.to_owned(),
                        line: line.number,
                        text: line.text.to_owned(),
                    });
                }
            },
        )?;
        coordinates.sort_unstable();
        coordinates.dedup();
        Ok(coordinates)
    }

    fn generator_membership(
        &mut self,
        scope: &SiteScope<'_>,
        regex_tool: &OnceCell<RegexTool>,
        manifests: &mut ManifestBlobs<'_>,
        projection: SiteProjection,
    ) -> Result<SiteMembership, SitesFailure> {
        let mut membership = SiteMembership::new(projection);
        for (rule, generator) in self.catalog.generator_rules() {
            let coordinates = self.generate(rule, generator, scope, regex_tool, manifests)?;
            for coordinate in coordinates {
                membership.add(&rule.id, coordinate);
            }
        }
        Ok(membership)
    }

    fn generate(
        &mut self,
        rule: &Rule,
        generator: &Generator,
        scope: &SiteScope<'_>,
        regex_tool: &OnceCell<RegexTool>,
        manifests: &mut ManifestBlobs<'_>,
    ) -> Result<Vec<ListedCoordinate>, SitesFailure> {
        let mut coordinates = match generator {
            Generator::Regex(spec) => {
                let tool = RegexTool::read_once(regex_tool)?;
                Ok(regex_sites::enumerate(
                    self.source,
                    self.tree,
                    rule,
                    spec,
                    tool,
                )?)
            },
            Generator::FieldAffixes => self.rust(type_sites::field_affixes),
            Generator::EnumVariantStutter => self.rust(type_sites::enum_variant_stutter),
            Generator::FieldTypeStutter => self.rust(type_sites::field_type_stutter),
            Generator::StructFields(spec) => {
                self.rust(|sources| type_sites::struct_fields(sources, rule, spec))
            },
            Generator::SingleImplTraits => self.rust(trait_sites::single_impl_traits),
            Generator::AllowsWithoutReason => self.rust(allow_sites::allows_without_reason),
            Generator::TestAllowBoilerplate => self.rust(allow_sites::test_allow_boilerplate),
            Generator::ObserverGuards => self.rust(observer_sites::observer_guards),
            Generator::Literals { exemptions } => {
                self.rust(|sources| literal_sites::literals(sources, exemptions))
            },
            Generator::TestLiterals => self.rust(literal_sites::test_literals),
            Generator::ModuleRootItems => {
                let sources = RustSources::read(self.tree, self.source, |path| {
                    rust_sources::rust_path(path) && module_sites::is_module_root(path)
                })?;
                module_sites::module_root_items(&sources)
            },
            Generator::SubmoduleNames => Ok(module_sites::submodule_names(self.tree)),
            Generator::WorkspaceDeps => {
                manifest_sites::workspace_deps(self.tree, self.source, manifests)
            },
            Generator::BevyKanaUsage => {
                manifest_sites::bevy_kana_usage(self.tree, self.source, manifests)
            },
            Generator::Unsupported { kind, origin } => Err(SitesFailure::UnsupportedGenerator {
                rule:   rule.id.clone(),
                kind:   kind.clone(),
                origin: origin.clone(),
            }),
        }?;
        coordinates.retain(|coordinate| scope.includes(&coordinate.path, &rule.reach));
        Ok(coordinates)
    }

    fn rust(
        &mut self,
        generate: impl FnOnce(&RustSources) -> Result<Vec<ListedCoordinate>, SitesFailure>,
    ) -> Result<Vec<ListedCoordinate>, SitesFailure> {
        let sources = RustSources::read(self.tree, self.source, rust_sources::rust_path)?;
        generate(&sources)
    }
}

/// The membership summary key at `commit`.
fn summary_key(
    source: &mut FindingSource<'_>,
    catalog: &Catalog,
    commit: &str,
    regex: Option<&RegexTool>,
) -> Result<SummaryKey, SitesFailure> {
    let Some(python) = PythonUse::read(catalog) else {
        return Ok(SummaryKey::Unkeyed);
    };
    let tree = source.tree_id(commit)?;
    Ok(SummaryKey::Keyed(membership_summary::key(
        tree,
        catalog,
        &GeneratorTools { regex, python },
    )))
}

impl Catalog {
    /// The key of the stored membership at `commit`, without a read of the membership.
    pub(crate) fn membership_key(
        &self,
        source: &mut FindingSource<'_>,
        commit: &str,
    ) -> Result<SummaryKey, SitesFailure> {
        let regex_tool = OnceCell::new();
        let regex = if self.has_regex_generator() {
            Some(RegexTool::read_once(&regex_tool)?)
        } else {
            None
        };
        summary_key(source, self, commit, regex)
    }

    /// Make the checks that a stored membership makes before use: every blob of the tree at
    /// `commit` is present, and no two listing rules share a key.
    pub(crate) fn confirm_stored_tree(
        &self,
        repo: &Path,
        source: &mut FindingSource<'_>,
        commit: &str,
    ) -> Result<(), SitesFailure> {
        SourceTree::read(source, commit)?.verify_blobs(repo)?;
        ledger::validate_listing_keys(self)?;
        Ok(())
    }

    pub(crate) fn membership(
        &self,
        repo: &Path,
        connection: &Connection,
        commit: &str,
        source: &mut FindingSource<'_>,
        tip: &RepositoryTip,
        projection: SiteProjection,
    ) -> Result<SiteMembership, SitesFailure> {
        let tree = SourceTree::read(source, commit)?;
        CommittedSites {
            repo,
            source,
            tree: &tree,
            catalog: self,
        }
        .membership(connection, commit, tip, projection)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum SiteProjection {
    Paths,
    Coordinates,
}

enum SiteCoordinates {
    Retained(BTreeMap<String, BTreeSet<ListedCoordinate>>),
    Omitted,
}

/// Sites at the synced tip, by rule.
pub(crate) struct SiteMembership {
    paths:       BTreeMap<String, BTreeSet<String>>,
    coordinates: SiteCoordinates,
    key:         SummaryKey,
}

impl SiteMembership {
    const fn new(projection: SiteProjection) -> Self {
        Self {
            paths:       BTreeMap::new(),
            coordinates: match projection {
                SiteProjection::Paths => SiteCoordinates::Omitted,
                SiteProjection::Coordinates => SiteCoordinates::Retained(BTreeMap::new()),
            },
            key:         SummaryKey::Unkeyed,
        }
    }

    /// The key of the stored membership, which also keys the summaries derived from it.
    pub(crate) const fn summary_key(&self) -> &SummaryKey { &self.key }

    fn keyed(self, key: SummaryKey) -> Self { Self { key, ..self } }

    pub(crate) fn paths(&self, rule: &str) -> impl Iterator<Item = &str> {
        self.paths
            .get(rule)
            .into_iter()
            .flatten()
            .map(String::as_str)
    }

    fn include(&mut self, rule: &str, path: String) {
        if let Some(paths) = self.paths.get_mut(rule) {
            paths.insert(path);
        } else {
            self.paths.insert(rule.to_owned(), BTreeSet::from([path]));
        }
    }

    fn add(&mut self, rule: &str, coordinate: ListedCoordinate) {
        if let SiteCoordinates::Retained(coordinates) = &mut self.coordinates {
            coordinates
                .entry(rule.to_owned())
                .or_default()
                .insert(coordinate.clone());
        }
        self.include(rule, coordinate.path);
    }

    pub(crate) fn coordinates(&self, rule: &str) -> impl Iterator<Item = &ListedCoordinate> {
        let coordinates = match &self.coordinates {
            SiteCoordinates::Retained(coordinates) => coordinates.get(rule),
            SiteCoordinates::Omitted => None,
        };
        coordinates.into_iter().flatten()
    }

    /// Encode every coordinate. A membership without coordinates has nothing to store.
    fn encode(&self) -> Result<String, MembershipEncoding> {
        match &self.coordinates {
            SiteCoordinates::Retained(coordinates) => Ok(serde_json::to_string(coordinates)?),
            SiteCoordinates::Omitted => Err(MembershipEncoding::NoCoordinates),
        }
    }

    fn decode(text: &str, projection: SiteProjection) -> serde_json::Result<Self> {
        let coordinates: BTreeMap<String, BTreeSet<ListedCoordinate>> = serde_json::from_str(text)?;
        let paths = coordinates
            .iter()
            .map(|(rule, listed)| {
                let paths = listed.iter().map(|coordinate| coordinate.path.clone());
                (rule.clone(), paths.collect())
            })
            .collect();
        Ok(Self {
            paths,
            coordinates: match projection {
                SiteProjection::Paths => SiteCoordinates::Omitted,
                SiteProjection::Coordinates => SiteCoordinates::Retained(coordinates),
            },
            key: SummaryKey::Unkeyed,
        })
    }

    fn project(self, projection: SiteProjection) -> Self {
        match projection {
            SiteProjection::Paths => Self {
                paths:       self.paths,
                coordinates: SiteCoordinates::Omitted,
                key:         self.key,
            },
            SiteProjection::Coordinates => self,
        }
    }

    fn universe<'p>(&self, rust_paths: impl Iterator<Item = &'p str>) -> BTreeSet<String> {
        rust_paths
            .map(str::to_owned)
            .chain(self.paths.values().flatten().cloned())
            .collect()
    }

    fn read_legacy(
        connection: &Connection,
        commit: &str,
        projection: SiteProjection,
    ) -> Result<Self, Error> {
        let query = match projection {
            SiteProjection::Paths => "SELECT DISTINCT rule,path FROM listed_sites WHERE tip=?1",
            SiteProjection::Coordinates => {
                "SELECT rule,path,line,text FROM listed_sites WHERE tip=?1"
            },
        };
        let mut statement = connection.prepare(query)?;
        let mut membership = Self::new(projection);
        let mut rows = statement.query([commit])?;
        while let Some(row) = rows.next()? {
            let rule = row
                .get_ref(0)?
                .as_str()
                .map_err(|error| Error::FromSqlConversionFailure(0, Type::Text, Box::new(error)))?;
            match projection {
                SiteProjection::Paths => membership.include(rule, row.get(1)?),
                SiteProjection::Coordinates => {
                    membership.add(rule, ListedCoordinate::read(row, 1)?);
                },
            }
        }
        Ok(membership)
    }
}

#[derive(Debug, thiserror::Error)]
enum MembershipEncoding {
    #[error("the membership holds no coordinates")]
    NoCoordinates,
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum SitesOutcome {
    Listed { sites: Vec<Site> },
    Unavailable { reason: UnavailableReason },
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum UnavailableReason {
    UnsupportedGenerator,
}

#[derive(Serialize)]
pub(super) struct Site {
    file: String,
    line: usize,
    /// The stored display text, as Python keeps it in `listed_sites.text`.
    text: String,
    #[serde(rename = "site_id")]
    id:   String,
}

fn site(
    tree: &SourceTree,
    rule: &str,
    pin: &str,
    coordinate: ListedCoordinate,
) -> Result<Site, SitesFailure> {
    let blob = tree
        .blob(&coordinate.path)
        .ok_or_else(|| SitesFailure::SiteBlob(coordinate.path.clone()))?;
    let identity = serde_json::to_vec(&(
        rule,
        pin,
        &coordinate.path,
        blob,
        coordinate.line,
        &coordinate.text,
    ))?;
    Ok(Site {
        file: coordinate.path,
        line: coordinate.line,
        text: coordinate.text,
        id:   digest_encoding::hexadecimal(&Sha256::digest(identity)),
    })
}
