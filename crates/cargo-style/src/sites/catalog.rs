//! Read current rule pins and resolve member reach from the checkout.

use std::collections::BTreeMap;
use std::io::Error;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;

use super::evaluation;
use super::frontmatter;
use super::frontmatter::Field;
use super::frontmatter::Fields;
use crate::blob_reader::BlobReader;
use crate::footprint;
use crate::outside_reads;
use crate::outside_reads::FolderEntry;
use crate::outside_reads::Links;
use crate::outside_reads::ObservedInputs;
use crate::outside_reads::PathKind;
use crate::outside_reads::WorkspaceSource;
use crate::rule_snapshot;
use crate::rule_snapshot::CandidateSurface;
use crate::rule_snapshot::Family;
use crate::rule_snapshot::RuleFamily;
use crate::rule_snapshot::Surface;
use crate::site_ledger::InputScope;
use crate::tip_view::WorkspaceMember;
use crate::tip_view::WorkspaceReadFailure;

pub(crate) struct Catalog {
    pub(super) checkout: String,
    pub(super) global:   String,
    rules:               Vec<Rule>,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) struct RulePolicy {
    pub(crate) tier:        Tier,
    pub(crate) family:      RuleFamily,
    pub(crate) input_scope: RuleInputScope,
    #[serde(default)]
    pub(crate) surface:     CandidateSurface,
}

pub(crate) struct Rule {
    pub(crate) id:        String,
    pub(crate) pin:       String,
    pub(crate) reach:     Reach,
    pub(crate) policy:    RulePolicy,
    pub(super) listing:   Listing,
    pub(crate) mechanism: String,
    pub(crate) identity:  String,
    pub(crate) mode:      ProposalMode,
    fields:               Fields,
    title:                String,
    body_identity:        String,
    path:                 PathBuf,
    origin:               Origin,
}

/// How a rule's findings are proposed, from its `mode` field.
#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) enum ProposalMode {
    /// `mode: propose`: every finding is a restructure proposal.
    Restructure,
    /// Each finding is proposed as its own kind.
    FindingKind,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(crate) enum Tier {
    A,
    B,
    C,
    D,
    E,
    #[serde(rename = "unclassified")]
    Unclassified,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RuleInputScope {
    File,
    Crate,
    Manifest,
}

impl From<RuleInputScope> for InputScope {
    fn from(scope: RuleInputScope) -> Self {
        match scope {
            RuleInputScope::File => Self::File,
            RuleInputScope::Crate => Self::Crate,
            RuleInputScope::Manifest => Self::Manifest,
        }
    }
}

#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub(crate) enum Reach {
    Repository,
    Member(String),
}

impl Reach {
    pub(crate) fn includes(&self, path: &str) -> bool {
        match self {
            Self::Repository => true,
            Self::Member(directory) => footprint::under(path, directory),
        }
    }
}

#[derive(Deserialize, Serialize)]
pub(super) enum Generator {
    Regex(RegexSpec),
    FieldAffixes,
    EnumVariantStutter,
    FieldTypeStutter,
    StructFields(StructFieldsSpec),
    SingleImplTraits,
    AllowsWithoutReason,
    TestAllowBoilerplate,
    ObserverGuards,
    Literals { exemptions: Vec<String> },
    TestLiterals,
    ModuleRootItems,
    SubmoduleNames,
    WorkspaceDeps,
    BevyKanaUsage,
    Unsupported { kind: String, origin: PathBuf },
}

#[derive(Deserialize, Serialize)]
pub(super) enum Listing {
    Candidates(Generator),
    Prefilter(String),
    NoSites,
}

impl Listing {
    pub(super) const fn enumerates_sites(&self) -> bool {
        !matches!(
            self,
            Self::NoSites | Self::Candidates(Generator::Unsupported { .. })
        )
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct RegexSpec {
    pub(super) origin:     PathBuf,
    pub(super) pattern:    String,
    pub(super) exclusion:  Exclusion,
    pub(super) globs:      Vec<String>,
    pub(super) paths:      Vec<String>,
    pub(super) exemptions: Vec<String>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct StructFieldsSpec {
    pub(super) origin:             PathBuf,
    pub(super) structs:            Vec<String>,
    pub(super) field_type_pattern: String,
}

#[derive(Deserialize, Serialize)]
pub(super) enum Exclusion {
    None,
    Pattern(String),
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Origin {
    Global,
    Local,
}

impl Origin {
    fn id(self, relative: &Path) -> String {
        let prefix = match self {
            Self::Global => "global",
            Self::Local => "local",
        };
        format!("{prefix}:{}", relative.display())
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum CatalogFailure {
    #[error("cannot read catalog path {path:?}")]
    Read {
        path:   PathBuf,
        #[source]
        source: Error,
    },
    #[error("{path}: {reason}")]
    InvalidRule { path: PathBuf, reason: String },
    #[error("cannot read the workspace at {root:?}")]
    Workspace {
        root:   PathBuf,
        source: WorkspaceReadFailure,
    },
    #[error("unknown rule {0}")]
    UnknownRule(String),
}

impl Catalog {
    pub(crate) fn read(checkout: &Path) -> Result<Self, CatalogFailure> {
        let checkout = canonical(checkout)?;
        Self::read_at(&global_root()?, Some(&checkout))
    }

    pub(crate) fn read_at(
        global: &Path,
        repository: Option<&Path>,
    ) -> Result<Self, CatalogFailure> {
        Self::read_matching(global, repository, &[])
    }

    pub(crate) fn read_matching(
        global: &Path,
        repository: Option<&Path>,
        names: &[String],
    ) -> Result<Self, CatalogFailure> {
        Self::scan(global, repository, names, &mut ObservedInputs::default())
    }

    pub(crate) fn observed(
        checkout: &Path,
        inputs: &mut ObservedInputs,
    ) -> Result<Self, CatalogFailure> {
        let checkout = canonical(checkout)?;
        Self::scan(&global_root()?, Some(&checkout), &[], inputs)
    }

    fn scan(
        global: &Path,
        repository: Option<&Path>,
        names: &[String],
        inputs: &mut ObservedInputs,
    ) -> Result<Self, CatalogFailure> {
        let mut rules = Vec::new();
        if names.is_empty() || names.iter().any(|name| name.starts_with("global:")) {
            load_directory(
                inputs,
                &global.join("rust"),
                global,
                Origin::Global,
                &Reach::Repository,
                names,
                &mut rules,
            )?;
        }
        let Some(checkout) = repository else {
            return Ok(Self {
                checkout: String::new(),
                global: global.display().to_string(),
                rules,
            });
        };
        let docs = checkout.join("docs");
        load_directory(
            inputs,
            &docs.join("style"),
            checkout,
            Origin::Local,
            &Reach::Repository,
            names,
            &mut rules,
        )?;

        let directories = children(inputs, &docs)?
            .into_iter()
            .map(|path| path.join("style"))
            .filter(|path| outside_reads::is_dir(path))
            .collect::<Vec<_>>();
        if !directories.is_empty() {
            let members = checkout_members(inputs, checkout)?;
            for directory in directories {
                let paths = markdown(inputs, &directory, checkout, Origin::Local, names)?;
                if paths.is_empty() {
                    continue;
                }
                let member = directory
                    .parent()
                    .and_then(Path::file_name)
                    .and_then(|name| name.to_str())
                    .unwrap_or_default();
                let reach = members
                    .iter()
                    .find(|item| {
                        item.package == member
                            || outside_reads::canonicalize(&checkout.join(&item.directory))
                                .is_ok_and(|path| {
                                    path.file_name().is_some_and(|name| name == member)
                                })
                    })
                    .ok_or_else(|| CatalogFailure::InvalidRule {
                        path:   paths[0].clone(),
                        reason: format!("member-local rule names no workspace member {member}"),
                    })?;
                add_rules(
                    inputs,
                    paths,
                    checkout,
                    Origin::Local,
                    &Reach::Member(reach.directory.clone()),
                    &mut rules,
                )?;
            }
        }
        Ok(Self {
            checkout: checkout.to_string_lossy().into_owned(),
            global: global.to_string_lossy().into_owned(),
            rules,
        })
    }

    pub(crate) fn global_rule_root(&self) -> &Path { Path::new(&self.global) }

    pub(crate) fn rule(&self, id: &str) -> Result<&Rule, CatalogFailure> {
        self.rules
            .iter()
            .rev()
            .find(|rule| rule.id == id)
            .ok_or_else(|| CatalogFailure::UnknownRule(id.to_owned()))
    }

    pub(crate) fn discoveries(&self, id: &str) -> impl Iterator<Item = &Rule> {
        self.rules.iter().filter(move |rule| rule.id == id)
    }

    pub(crate) fn classified_rules(&self) -> impl Iterator<Item = &Rule> {
        self.rules
            .iter()
            .filter(|rule| rule.policy.tier != Tier::Unclassified)
    }

    pub(crate) fn rules(&self) -> impl Iterator<Item = &Rule> { self.rules.iter() }

    pub(crate) fn listing_pins(&self) -> impl Iterator<Item = (&str, &str)> {
        self.rules
            .iter()
            .filter(|rule| !matches!(rule.listing, Listing::NoSites))
            .map(|rule| (rule.id.as_str(), rule.pin.as_str()))
    }

    pub(super) fn has_regex_generator(&self) -> bool {
        self.generator_rules()
            .any(|(_, generator)| matches!(generator, Generator::Regex(_)))
    }

    pub(super) fn generator_rules(&self) -> impl Iterator<Item = (&Rule, &Generator)> {
        self.rules.iter().filter_map(|rule| match &rule.listing {
            Listing::Candidates(generator) => Some((rule, generator)),
            Listing::Prefilter(_) | Listing::NoSites => None,
        })
    }

    pub(super) fn prefilter_rules(&self) -> impl Iterator<Item = (&Rule, &str)> {
        self.rules.iter().filter_map(|rule| match &rule.listing {
            Listing::Prefilter(pattern) => Some((rule, pattern.as_str())),
            Listing::Candidates(_) | Listing::NoSites => None,
        })
    }
}

/// A ticket can request the text again after the catalog scan.
#[derive(Deserialize, Serialize)]
struct RuleDocument {
    text: String,
    rule: Result<ParsedRule, String>,
}

#[derive(Deserialize, Serialize)]
struct ParsedRule {
    pin:           String,
    policy:        RulePolicy,
    listing:       Listing,
    mechanism:     String,
    identity:      String,
    mode:          ProposalMode,
    fields:        Fields,
    title:         String,
    body_identity: String,
}

impl Rule {
    fn read(
        inputs: &mut ObservedInputs,
        path: &Path,
        root: &Path,
        origin: Origin,
        reach: &Reach,
    ) -> Result<Self, CatalogFailure> {
        let path = canonical(path)?;
        let fail = |reason: String| CatalogFailure::InvalidRule {
            path: path.clone(),
            reason,
        };
        let relative = path
            .strip_prefix(root)
            .map_err(|error| fail(error.to_string()))?;
        let document =
            Self::document(inputs, &path, origin).map_err(|source| CatalogFailure::Read {
                path: path.clone(),
                source,
            })?;
        let parsed = document.rule.map_err(fail)?;
        Ok(Self {
            id: origin.id(relative),
            reach: reach.clone(),
            path,
            origin,
            pin: parsed.pin,
            policy: parsed.policy,
            listing: parsed.listing,
            mechanism: parsed.mechanism,
            identity: parsed.identity,
            mode: parsed.mode,
            fields: parsed.fields,
            title: parsed.title,
            body_identity: parsed.body_identity,
        })
    }

    pub(crate) fn current_text(&self, inputs: &mut ObservedInputs) -> Result<String, Error> {
        Ok(Self::document(inputs, &self.path, self.origin)?.text)
    }

    fn document(
        inputs: &mut ObservedInputs,
        path: &Path,
        origin: Origin,
    ) -> Result<RuleDocument, Error> {
        let kind = match origin {
            Origin::Global => "global_rule",
            Origin::Local => "local_rule",
        };
        inputs.file(kind, path, |bytes| match String::from_utf8(bytes) {
            Ok(text) => RuleDocument {
                rule: Self::parse(path, origin, &text),
                text,
            },
            Err(error) => RuleDocument {
                text: String::from_utf8_lossy(error.as_bytes()).into_owned(),
                rule: Err(error.utf8_error().to_string()),
            },
        })
    }

    fn parse(path: &Path, origin: Origin, text: &str) -> Result<ParsedRule, String> {
        let fields =
            frontmatter::parse(text).map_err(|reason| frontmatter::diagnostic(path, &reason))?;
        let (policy, listing) = classify(&fields, origin, path)?;
        let mechanism = scalar(&fields, "mechanism", "")
            .unwrap_or_default()
            .to_owned();
        let mode = if scalar(&fields, "mode", "")? == "propose" {
            ProposalMode::Restructure
        } else {
            ProposalMode::FindingKind
        };
        let pin = gix::objs::compute_hash(
            gix::hash::Kind::Sha1,
            gix::objs::Kind::Blob,
            text.as_bytes(),
        )
        .map_err(|error| error.to_string())?
        .to_string();
        Ok(ParsedRule {
            pin,
            fields,
            title: evaluation::title(path, text).to_owned(),
            body_identity: rule_snapshot::body_identity(text),
            policy,
            listing,
            mechanism,
            mode,
            identity: rule_snapshot::judgment_identity(text)
                .map_err(std::string::ToString::to_string)?,
        })
    }

    pub(crate) fn catalog_entry(&self) -> Value {
        let path = &self.path;
        let member = match self.reach {
            Reach::Repository => None,
            Reach::Member(_) => path
                .parent()
                .and_then(Path::parent)
                .and_then(Path::file_name)
                .and_then(|name| name.to_str()),
        };
        json!({
            "classified": self.policy.tier != Tier::Unclassified,
            "uncovered": (self.policy.tier == Tier::B
                && self.policy.surface == CandidateSurface::Declared(Surface::Partial))
                .then(|| format!("{}#uncovered", self.id)),
            "path": path, "rule_id": self.id, "blob": self.pin, "tier": self.policy.tier,
            "family": self.policy.family, "input_scope": self.policy.input_scope,
            "surface": self.policy.surface, "member": member, "directory": self.reach,
            "mode_propose": self.mode == ProposalMode::Restructure,
            "approval": matches!(self.fields.get("approval"), Some(Field::Scalar(_))),
            "metadata": evaluation::metadata(path, &self.title, &self.fields),
            "body_identity": self.body_identity, "judgment_identity": self.identity,
            "origin": match self.origin { Origin::Global => "global", Origin::Local => "local" },
            "name": path.file_stem().and_then(|name| name.to_str()),
        })
    }

    /// The rule file that the catalog read.
    pub(crate) fn path(&self) -> &Path { &self.path }

    /// Whether the rule lists its sites from a `candidates` block.
    pub(crate) const fn has_candidates(&self) -> bool {
        matches!(self.listing, Listing::Candidates(_))
    }

    pub(crate) fn historical_identity(&self, pin: &str) -> String {
        self.origin
            .historical_identity(&self.path, pin)
            .unwrap_or_default()
    }
}

impl Origin {
    pub(super) fn historical_identity(self, path: &Path, pin: &str) -> Option<String> {
        if pin.len() != 40
            || !pin
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return None;
        }
        let root = path.ancestors().skip(1).find(|path| {
            outside_reads::path_kind(&path.join(".git"), Links::Follow) != PathKind::Absent
        })?;
        let bytes = BlobReader::open(root).ok()?.raw_bytes(pin).ok()??;
        self.validate_pin(path, &bytes)
    }

    pub(super) fn validate_pin(self, path: &Path, bytes: &[u8]) -> Option<String> {
        let text = std::str::from_utf8(bytes).ok()?;
        let fields = frontmatter::parse(text).ok()?;
        let _ = classify(&fields, self, path).ok()?;
        rule_snapshot::judgment_identity(text).ok()
    }
}

/// Whether a pinned rule text declares a tier D rule with `input_scope: manifest`.
pub(crate) fn declares_manifest_scope(text: &str) -> bool {
    frontmatter::parse(text).is_ok_and(|fields| {
        values(&fields, "tier").is_ok_and(|tier| tier == ["D"])
            && values(&fields, "input_scope").is_ok_and(|scope| scope == ["manifest"])
    })
}

fn load_directory(
    inputs: &mut ObservedInputs,
    directory: &Path,
    root: &Path,
    origin: Origin,
    reach: &Reach,
    names: &[String],
    rules: &mut Vec<Rule>,
) -> Result<(), CatalogFailure> {
    let paths = markdown(inputs, directory, root, origin, names)?;
    add_rules(inputs, paths, root, origin, reach, rules)
}

fn add_rules(
    inputs: &mut ObservedInputs,
    paths: Vec<PathBuf>,
    root: &Path,
    origin: Origin,
    reach: &Reach,
    rules: &mut Vec<Rule>,
) -> Result<(), CatalogFailure> {
    for path in paths {
        rules.push(Rule::read(inputs, &path, root, origin, reach)?);
    }
    Ok(())
}

fn global_root() -> Result<PathBuf, CatalogFailure> {
    let root = outside_reads::var_os("STYLE_HISTORY_NATE_STYLE_DIR").map_or_else(
        || {
            outside_reads::home_dir()
                .unwrap_or_default()
                .join("rust/nate_style")
        },
        PathBuf::from,
    );
    match outside_reads::canonicalize(&root) {
        Ok(root) => Ok(root),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            std::path::absolute(&root).map_err(|source| CatalogFailure::Read { path: root, source })
        },
        Err(source) => Err(CatalogFailure::Read { path: root, source }),
    }
}

fn canonical(path: &Path) -> Result<PathBuf, CatalogFailure> {
    outside_reads::canonicalize(path).map_err(|source| CatalogFailure::Read {
        path: path.to_owned(),
        source,
    })
}

fn children(inputs: &mut ObservedInputs, directory: &Path) -> Result<Vec<PathBuf>, CatalogFailure> {
    Ok(entries(inputs, directory)?
        .into_iter()
        .map(|entry| entry.path)
        .collect())
}

/// The entries of `directory` in path order, or none when it is absent.
fn entries(
    inputs: &mut ObservedInputs,
    directory: &Path,
) -> Result<Vec<FolderEntry>, CatalogFailure> {
    let mut entries = match inputs.folder(directory) {
        Ok(entries) => entries,
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(Vec::new());
        },
        Err(source) => {
            return Err(CatalogFailure::Read {
                path: directory.to_owned(),
                source,
            });
        },
    };
    entries.sort_unstable_by(|left, right| left.path.cmp(&right.path));
    Ok(entries)
}

fn markdown(
    inputs: &mut ObservedInputs,
    directory: &Path,
    root: &Path,
    origin: Origin,
    names: &[String],
) -> Result<Vec<PathBuf>, CatalogFailure> {
    // A direct global file has repository reach even if another entry links to it.
    if let (Origin::Global, [name]) = (origin, names) {
        let name = rule_snapshot::base_rule(name);
        if let Some(file) = name
            .strip_prefix("global:rust/")
            .filter(|file| !file.contains('/'))
        {
            let path = directory.join(file);
            if path.extension().is_some_and(|extension| extension == "md")
                && outside_reads::is_file(&path)
                && outside_reads::canonicalize(&path).is_ok_and(|absolute| absolute == path)
            {
                return Ok(vec![path]);
            }
        }
    }
    Ok(children(inputs, directory)?
        .into_iter()
        .filter(|path| {
            path.extension().is_some_and(|extension| extension == "md")
                && outside_reads::is_file(path)
                && (names.is_empty()
                    || outside_reads::canonicalize(path).is_ok_and(|absolute| {
                        absolute.strip_prefix(root).is_ok_and(|relative| {
                            let id = origin.id(relative);
                            names
                                .iter()
                                .any(|name| rule_snapshot::base_rule(name) == id)
                        })
                    }))
        })
        .collect())
}

fn scalar<'a>(fields: &'a Fields, key: &str, default: &'a str) -> Result<&'a str, String> {
    match fields.get(key) {
        None => Ok(default),
        Some(Field::Scalar(text)) if !text.trim().is_empty() => Ok(text),
        _ => Err(format!("{key} must be a nonempty scalar")),
    }
}

pub(super) fn values(fields: &Fields, key: &str) -> Result<Vec<String>, String> {
    match fields.get(key) {
        None => Ok(Vec::new()),
        Some(Field::Scalar(value)) => Ok(vec![value.clone()]),
        Some(Field::List(values)) => Ok(values.clone()),
        Some(Field::Candidates(_)) => Err(format!("{key} is a mapping, not scalar values")),
    }
}

enum Candidates {
    Absent,
    Declared {
        surface:   Surface,
        generator: Generator,
    },
}

fn candidates(fields: &Fields, path: &Path) -> Result<Candidates, String> {
    let block = match fields.get("candidates") {
        None => return Ok(Candidates::Absent),
        Some(Field::Candidates(block)) => block,
        _ => return Err("candidates must be a mapping".to_owned()),
    };
    let kind = scalar(block, "kind", "")?;
    if kind.is_empty() {
        return Err("candidates.kind is required".to_owned());
    }
    let surface = match scalar(block, "surface", "")? {
        "whole" => Surface::Whole,
        "partial" => Surface::Partial,
        _ if block.contains_key("surface") => {
            return Err("candidates.surface must be whole or partial".to_owned());
        },
        _ => Surface::Unclassified,
    };
    if matches!(surface, Surface::Partial) && scalar(block, "uncovered", "")?.is_empty() {
        return Err("partial candidates.surface requires uncovered".to_owned());
    }
    let _ = scalar(block, "uncovered", "")?;
    let pattern = scalar(block, "pattern", "")?.to_owned();
    let exclusion = match scalar(block, "exclude_pattern", "")? {
        "" => Exclusion::None,
        value => Exclusion::Pattern(value.to_owned()),
    };
    let field_type_pattern = scalar(block, "field_type_pattern", "")?.to_owned();
    let globs = values(block, "globs")?;
    let paths = values(block, "paths")?;
    let exemptions = values(block, "paths_exempt")?;
    let structs = values(block, "structs")?;
    let generator = match kind {
        "regex" => Generator::Regex(RegexSpec {
            origin: path.to_owned(),
            pattern,
            exclusion,
            globs,
            paths,
            exemptions,
        }),
        "field_affixes" => Generator::FieldAffixes,
        "enum_variant_stutter" => Generator::EnumVariantStutter,
        "field_type_stutter" => Generator::FieldTypeStutter,
        "struct_fields" => Generator::StructFields(StructFieldsSpec {
            origin: path.to_owned(),
            structs,
            field_type_pattern,
        }),
        "single_impl_traits" => Generator::SingleImplTraits,
        "allows_without_reason" => Generator::AllowsWithoutReason,
        "test_allow_boilerplate" => Generator::TestAllowBoilerplate,
        "observer_guards" => Generator::ObserverGuards,
        "literals" => Generator::Literals { exemptions },
        "test_literals" => Generator::TestLiterals,
        "module_root_items" => Generator::ModuleRootItems,
        "submodule_names" => Generator::SubmoduleNames,
        "workspace_deps" => Generator::WorkspaceDeps,
        "bevy_kana_usage" => Generator::BevyKanaUsage,
        _ => Generator::Unsupported {
            kind:   kind.to_owned(),
            origin: path.to_owned(),
        },
    };
    Ok(Candidates::Declared { surface, generator })
}

/// Check the rule fields in a fixed order, so that a rule with several faults always gives the
/// same refusal reason.
fn classify(fields: &Fields, origin: Origin, path: &Path) -> Result<(RulePolicy, Listing), String> {
    let candidates = candidates(fields, path)?;
    let classified = matches!(origin, Origin::Local)
        || ["tier", "family", "input_scope"]
            .iter()
            .any(|key| fields.contains_key(*key));
    let mut policy = if classified {
        let classification = read_classification(fields)?;
        if matches!(
            candidates,
            Candidates::Declared {
                surface: Surface::Unclassified,
                ..
            }
        ) {
            return Err("classified rule's candidates.surface must be whole or partial".to_owned());
        }
        classification
    } else {
        RulePolicy {
            tier:        Tier::Unclassified,
            family:      RuleFamily::Unspecified,
            input_scope: RuleInputScope::Crate,
            surface:     CandidateSurface::NoCandidates,
        }
    };
    let approval = scalar(fields, "approval", "")?;
    if !approval.is_empty() {
        if approval != "always" {
            return Err("approval must be always".to_owned());
        }
        if !matches!(policy.tier, Tier::B | Tier::C | Tier::D) {
            return Err("approval always requires a family".to_owned());
        }
    }
    let prefilter = match fields.get("pre_filter") {
        Some(Field::Scalar(value)) => value.as_str(),
        None => "",
        _ => return Err("pre_filter must be a scalar".to_owned()),
    };
    if policy.tier == Tier::B && matches!(candidates, Candidates::Absent) && prefilter.is_empty() {
        return Err("tier B requires candidates or pre_filter".to_owned());
    }
    let _ = scalar(fields, "mode", "")?;
    policy.surface = match &candidates {
        Candidates::Declared { surface, .. } => CandidateSurface::Declared(*surface),
        Candidates::Absent => CandidateSurface::NoCandidates,
    };
    let listing = match (policy.tier, candidates) {
        (Tier::B | Tier::D, Candidates::Declared { generator, .. }) => {
            Listing::Candidates(generator)
        },
        (Tier::B, Candidates::Absent) => Listing::Prefilter(prefilter.to_owned()),
        _ => Listing::NoSites,
    };
    Ok((policy, listing))
}

fn read_classification(fields: &Fields) -> Result<RulePolicy, String> {
    let tier = match scalar(fields, "tier", "")? {
        "A" => Tier::A,
        "B" => Tier::B,
        "C" => Tier::C,
        "D" => Tier::D,
        "E" => Tier::E,
        _ => return Err("tier must be A, B, C, D or E".to_owned()),
    };
    let mechanism = scalar(fields, "mechanism", "")?;
    if (tier == Tier::A) != matches!(mechanism, "clippy" | "mend" | "rustfmt") {
        return Err(
            "tier A requires a clippy, mend or rustfmt mechanism, and vice versa".to_owned(),
        );
    }
    let family = scalar(fields, "family", "")?;
    if matches!(tier, Tier::B | Tier::C | Tier::D) && family.is_empty() {
        return Err("family is required for tier B, C and D".to_owned());
    }
    if matches!(tier, Tier::A | Tier::E) && !family.is_empty() {
        return Err("family is forbidden for tier A and E".to_owned());
    }
    let family = match family {
        "" => RuleFamily::Unspecified,
        "names" => RuleFamily::Known(Family::Names),
        "values" => RuleFamily::Known(Family::Values),
        "types" => RuleFamily::Known(Family::Types),
        "modules" => RuleFamily::Known(Family::Modules),
        _ => return Err("family must be names, values, types or modules".to_owned()),
    };
    if tier == Tier::D && family != RuleFamily::Known(Family::Modules) {
        return Err("tier D requires the modules family".to_owned());
    }
    let scope = match scalar(fields, "input_scope", "crate")? {
        "file" => RuleInputScope::File,
        "crate" => RuleInputScope::Crate,
        "manifest" => RuleInputScope::Manifest,
        _ => return Err("input_scope must be file, crate or manifest".to_owned()),
    };
    Ok(RulePolicy {
        tier,
        family,
        input_scope: scope,
        surface: CandidateSurface::NoCandidates,
    })
}

fn checkout_members(
    inputs: &mut ObservedInputs,
    root: &Path,
) -> Result<Vec<WorkspaceMember>, CatalogFailure> {
    let mut directories = vec![root.to_owned()];
    let mut manifests = BTreeMap::new();
    while let Some(directory) = directories.pop() {
        for entry in entries(inputs, &directory)? {
            let path = entry.path;
            if entry.kind == PathKind::Folder {
                // Git changes its own folders without changing workspace members.
                if directory == root && entry.name == ".git" {
                    continue;
                }
                directories.push(path);
            } else if path.file_name().is_some_and(|name| name == "Cargo.toml")
                && outside_reads::is_file(&path)
            {
                let relative = directory.strip_prefix(root).unwrap_or(&directory);
                let name = if relative.as_os_str().is_empty() {
                    ".".to_owned()
                } else {
                    relative.to_string_lossy().into_owned()
                };
                let text = inputs
                    .file("manifest", &path, std::convert::identity)
                    .and_then(|bytes| {
                        String::from_utf8(bytes)
                            .map_err(|error| Error::new(ErrorKind::InvalidData, error))
                    })
                    .map_err(|source| CatalogFailure::Read {
                        path: path.clone(),
                        source,
                    })?;
                let _ = manifests.insert(name, text);
            }
        }
    }
    inputs
        .workspace(root, WorkspaceSource::Checkout, &manifests)
        .map_err(|source| CatalogFailure::Workspace {
            root: root.to_owned(),
            source,
        })
}
