#[cfg(test)]
use std::io::Error;
#[cfg(test)]
use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;

#[cfg(test)]
use cargo_metadata::Package;
use toml::Table;
use toml::Value;

use crate::call::OneOrMore;
use crate::constants::PREFIX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Platform {
    Linux,
    Macos,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DevUse {
    Features,
    Tests,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Checkout {
    None,
    Required {
        variable: VariableName,
        packages: OneOrMore<CheckoutPackage>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CheckoutPackage(String);

impl TryFrom<&str> for CheckoutPackage {
    type Error = ManifestError;

    fn try_from(name: &str) -> Result<Self, Self::Error> {
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err(ManifestError::Checkout);
        }
        Ok(Self(name.into()))
    }
}

impl AsRef<str> for CheckoutPackage {
    fn as_ref(&self) -> &str { &self.0 }
}

#[derive(Debug)]
#[cfg_attr(not(test), expect(dead_code, reason = "Phase 9 reads prebuild fields"))]
pub(crate) struct Prebuild {
    package:      String,
    target:       String,
    env:          VariableName,
    for_packages: OneOrMore<String>,
    platforms:    OneOrMore<Platform>,
}

#[cfg(test)]
impl Prebuild {
    pub(crate) fn package(&self) -> &str { &self.package }
    pub(crate) fn target(&self) -> &str { &self.target }
    pub(crate) const fn env(&self) -> &VariableName { &self.env }
    pub(super) const fn for_packages(&self) -> &OneOrMore<String> { &self.for_packages }
    pub(crate) const fn platforms(&self) -> &OneOrMore<Platform> { &self.platforms }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct VariableName(String);

#[derive(Debug, thiserror::Error)]
#[error("expected a variable name")]
pub(crate) struct InvalidVariableName;

impl TryFrom<&str> for VariableName {
    type Error = InvalidVariableName;

    fn try_from(name: &str) -> Result<Self, Self::Error> {
        if name.is_empty()
            || name.starts_with(|c: char| c.is_ascii_digit())
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(InvalidVariableName);
        }
        Ok(Self(name.into()))
    }
}
impl AsRef<str> for VariableName {
    fn as_ref(&self) -> &str { &self.0 }
}

#[derive(Debug)]
pub(crate) struct DevTable {
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "Phase 8 passes dev features to Cargo")
    )]
    pub(crate) features:  Vec<String>,
    pub(super) checkout:  Checkout,
    pub(crate) prebuilds: Vec<Prebuild>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ManifestError {
    #[error("{PREFIX} workspace.metadata.dev.features must be a list of strings")]
    Features,
    #[error(
        "{PREFIX} workspace.metadata.dev.claude_checkout must be a table with a variable name and a list of package names"
    )]
    Checkout,
    #[error("{0}")]
    Prebuild(String),
}

impl DevTable {
    pub(crate) fn parse(text: &str, usage: DevUse) -> Result<Self, ManifestError> {
        let document = text.parse::<Table>().map_err(|_| ManifestError::Features)?;
        let mut table = &document;
        let empty = Table::new();
        for key in ["workspace", "metadata", "dev"] {
            table = match table.get(key) {
                None => &empty,
                Some(value) => value.as_table().ok_or(ManifestError::Features)?,
            };
        }
        let features = table
            .get("features")
            .map(strings)
            .transpose()
            .map_err(|()| ManifestError::Features)?
            .unwrap_or_default();
        let mut dev = Self {
            features,
            checkout: Checkout::None,
            prebuilds: Vec::new(),
        };
        if usage == DevUse::Tests {
            if let Some(value) = table.get("claude_checkout") {
                dev.checkout = checkout(value)?;
            }
            if let Some(value) = table.get("prebuild") {
                dev.prebuilds = prebuilds(value).map_err(ManifestError::Prebuild)?;
            }
        }
        Ok(dev)
    }
}

fn strings(value: &Value) -> Result<Vec<String>, ()> {
    value
        .as_array()
        .ok_or(())?
        .iter()
        .map(|value| value.as_str().map(str::to_owned).ok_or(()))
        .collect()
}

fn nonempty<T, E>(items: Vec<T>, error: E) -> Result<OneOrMore<T>, E> {
    let mut items = items.into_iter();
    let first = items.next().ok_or(error)?;
    Ok(OneOrMore::new(first, items.collect()))
}

fn checkout(value: &Value) -> Result<Checkout, ManifestError> {
    let fields = value.as_table().ok_or(ManifestError::Checkout)?;
    let name = fields
        .get("variable")
        .and_then(Value::as_str)
        .and_then(|name| VariableName::try_from(name).ok())
        .ok_or(ManifestError::Checkout)?;
    if fields.len() != 2 {
        return Err(ManifestError::Checkout);
    }
    let packages = fields
        .get("packages")
        .and_then(Value::as_array)
        .ok_or(ManifestError::Checkout)?
        .iter()
        .map(|value| CheckoutPackage::try_from(value.as_str().ok_or(ManifestError::Checkout)?))
        .collect::<Result<_, _>>()?;
    Ok(Checkout::Required {
        variable: name,
        packages: nonempty(packages, ManifestError::Checkout)?,
    })
}

fn prebuilds(value: &Value) -> Result<Vec<Prebuild>, String> {
    const BASE: &str = "workspace.metadata.dev.prebuild";
    let table = value
        .as_table()
        .ok_or_else(|| format!("{BASE} must be a table"))?;
    let mut entries = table.iter().collect::<Vec<_>>();
    entries.sort_unstable_by_key(|(key, _)| *key);
    entries
        .into_iter()
        .map(|(package, value)| {
            let path = format!("{BASE}.{package}");
            let fields = value
                .as_table()
                .ok_or_else(|| format!("{path} must be a table"))?;
            if let Some(key) = fields
                .keys()
                .filter(|key| !matches!(key.as_str(), "env" | "for" | "platforms" | "target"))
                .min()
            {
                return Err(format!("{path}: unknown key {key}"));
            }
            let required = |key: &str| {
                fields
                    .get(key)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .ok_or_else(|| format!("{path}.{key} must be a non-empty string"))
            };
            let name = required("env")?;
            let env = VariableName::try_from(name.as_str())
                .map_err(|_| format!("{path}.env must be a variable name"))?;
            if env.as_ref() == "COPIES_MIRROR_LEASE_FDS" {
                return Err(format!("{path}.env: the runner sets {name}."));
            }
            let list = |key: &str, kind: &str| {
                let items = fields
                    .get(key)
                    .and_then(Value::as_array)
                    .ok_or_else(|| format!("{path}.{key} must be a non-empty list of {kind}"))?;
                items
                    .iter()
                    .map(|item| {
                        item.as_str()
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .ok_or_else(|| format!("{path}.{key} must be a non-empty string"))
                    })
                    .collect::<Result<Vec<_>, _>>()
            };
            let for_packages = nonempty(
                list("for", "package names")?,
                format!("{path}.for must be a non-empty list of package names"),
            )?;
            let platforms = if fields.contains_key("platforms") {
                let selected = list("platforms", "linux and macos")?
                    .iter()
                    .map(|word| match word.as_str() {
                        "linux" => Ok(Platform::Linux),
                        "macos" => Ok(Platform::Macos),
                        _ => Err(format!(
                            "{path}.platforms must be a non-empty list of linux and macos"
                        )),
                    })
                    .collect::<Result<_, _>>()?;
                nonempty(
                    selected,
                    format!("{path}.platforms must be a non-empty list of linux and macos"),
                )?
            } else {
                OneOrMore::new(Platform::Linux, vec![Platform::Macos])
            };
            Ok(Prebuild {
                package: package.clone(),
                target: required("target")?,
                env,
                for_packages,
                platforms,
            })
        })
        .collect()
}

#[cfg(test)]
#[derive(Debug, thiserror::Error)]
pub(crate) enum ExampleError {
    #[error(transparent)]
    Read(#[from] Error),
    #[error("{0}")]
    Tests(String),
}

#[cfg(test)]
fn marker(line: &str) -> Option<&str> {
    let line = line.trim_start();
    let (attribute, _) = line.split_once(']')?;
    let inner = attribute.strip_prefix("#[")?;
    if inner != "cfg(test)" && inner != "test" {
        let path = inner.strip_suffix("::test")?;
        if !path
            .split("::")
            .all(|part| !part.is_empty() && part.chars().all(|c| c == '_' || c.is_alphanumeric()))
        {
            return None;
        }
    }
    line.get(..=attribute.len())
}

#[cfg(test)]
fn sources(folder: &Path, files: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            sources(&path, files)?;
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn example_faults(
    package: &Package,
    faults: &mut Vec<String>,
) -> Result<(), ExampleError> {
    for target in package.targets.iter().filter(|t| t.is_example()) {
        let source = target.src_path.as_std_path();
        let mut files = Vec::new();
        if source.ends_with("main.rs")
            && let Some(folder) = source.parent()
            && folder
                .parent()
                .is_some_and(|path| path.ends_with("examples"))
        {
            sources(folder, &mut files)?;
            files.sort();
        } else {
            files.push(source.to_owned());
        }
        let name = &target.name;
        for path in files {
            let text = std::fs::read_to_string(&path)?;
            if let Some((line, attribute)) = text
                .lines()
                .enumerate()
                .find_map(|(index, line)| marker(line).map(|attr| (index + 1, attr)))
            {
                faults.push(format!(
                    "example {name} holds a test: {}:{line} has {attribute}, and examples carry no tests.\n\
                     move it into {}'s src/ or tests/, or delete it.",
                    path.display(),package.name
                ));
                break;
            }
        }
        if target.test {
            faults.push(format!(
                "example {name} sets test = true in {}, and examples carry no tests.\n\
                 remove test = true from its [[example]] entry.",
                package.manifest_path
            ));
        }
    }
    Ok(())
}
