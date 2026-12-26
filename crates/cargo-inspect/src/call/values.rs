use std::collections::HashSet;

use cargo_metadata::PackageName;

use super::TwoOrMore;
use super::ValueError;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Package(PackageName);

impl Package {
    pub(crate) const fn name(&self) -> &PackageName { &self.0 }

    pub(crate) fn new(name: &str, members: &[PackageName]) -> Result<Self, ValueError> {
        members
            .iter()
            .find(|member| member.as_str() == name)
            .cloned()
            .map(Self)
            .ok_or_else(|| ValueError::UnknownPackage(name.into()))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PackageList<Name>(TwoOrMore<Name>);

impl<Name: AsRef<str>> PackageList<Name> {
    pub(crate) fn new(names: TwoOrMore<Name>) -> Result<Self, Name> {
        let mut seen = HashSet::new();
        names
            .try_map(|name| {
                if seen.insert(name.as_ref().to_owned()) {
                    Ok(name)
                } else {
                    Err(name)
                }
            })
            .map(Self)
    }
}

impl PackageList<&str> {
    pub(crate) fn resolve(
        self,
        members: &[PackageName],
    ) -> Result<PackageList<Package>, ValueError> {
        self.0
            .try_map(|name| Package::new(name, members))
            .map(PackageList)
    }
}

#[cfg(test)]
impl PackageList<Package> {
    pub(crate) fn iter(&self) -> impl Iterator<Item = &Package> { self.0.iter() }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TestName(String);

impl TryFrom<&str> for TestName {
    type Error = ValueError;

    fn try_from(name: &str) -> Result<Self, ValueError> {
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b':'))
        {
            return Err(ValueError::TestName);
        }
        Ok(Self(name.into()))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ListItem(String);

impl TryFrom<&str> for ListItem {
    type Error = ValueError;

    fn try_from(word: &str) -> Result<Self, ValueError> {
        let digits = word.strip_prefix('L').ok_or(ValueError::Item)?;
        if digits.is_empty()
            || digits.starts_with('0')
            || !digits.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(ValueError::Item);
        }
        Ok(Self(word.into()))
    }
}

/// The number of a run that waits in the queue, as the start message of the run shows it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct WaitingRunNumber(String);

impl TryFrom<&str> for WaitingRunNumber {
    type Error = ValueError;

    /// Read `<date>T<time>-<pid>-<hex>`. A worker's number has `@<staff ID>` after it.
    fn try_from(word: &str) -> Result<Self, ValueError> {
        let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        let number = word.split_once('@').map_or(word, |(number, _)| number);
        match number.split('-').collect::<Vec<_>>().as_slice() {
            [start, pid, suffix]
                if !word.contains('\n')
                    && start.split_once('T').is_some_and(|(date, time)| {
                        date.len() == 8 && time.len() == 6 && digits(date) && digits(time)
                    })
                    && digits(pid)
                    && suffix.len() == 4
                    && suffix
                        .bytes()
                        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) =>
            {
                Ok(Self(number.into()))
            },
            _ => Err(ValueError::RunNumber(word.into())),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TreeWord(String);

impl TryFrom<&str> for TreeWord {
    type Error = ValueError;

    fn try_from(word: &str) -> Result<Self, ValueError> {
        if word.is_empty() {
            return Err(ValueError::EmptyTree);
        }
        Ok(Self(word.into()))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct FeatureName(String);

impl FeatureName {
    pub(crate) fn qualify(self, package: &PackageName) -> Self {
        Self(qualified_feature(package, &self.0))
    }
}

impl TryFrom<&str> for FeatureName {
    type Error = ValueError;

    fn try_from(name: &str) -> Result<Self, ValueError> {
        if name.is_empty() || name.contains(',') || name.contains(char::is_whitespace) {
            return Err(ValueError::Feature);
        }
        Ok(Self(name.into()))
    }
}

#[cfg(test)]
impl AsRef<str> for FeatureName {
    fn as_ref(&self) -> &str { &self.0 }
}

impl AsRef<str> for Package {
    fn as_ref(&self) -> &str { self.0.as_str() }
}

fn checked_name(name: &str) -> Result<String, ValueError> {
    if name.is_empty() {
        return Err(ValueError::EmptyName);
    }
    if name.starts_with("--") {
        return Err(ValueError::FlagAsName);
    }
    Ok(name.into())
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TargetName(String);

impl TryFrom<&str> for TargetName {
    type Error = ValueError;

    fn try_from(name: &str) -> Result<Self, Self::Error> { checked_name(name).map(Self) }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ProgramName(String);

impl TryFrom<&str> for ProgramName {
    type Error = ValueError;

    fn try_from(name: &str) -> Result<Self, Self::Error> { checked_name(name).map(Self) }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ExampleName(String);

impl TryFrom<&str> for ExampleName {
    type Error = ValueError;

    fn try_from(name: &str) -> Result<Self, Self::Error> { checked_name(name).map(Self) }
}

#[cfg(test)]
impl AsRef<str> for TargetName {
    fn as_ref(&self) -> &str { &self.0 }
}

#[cfg(test)]
impl AsRef<str> for ExampleName {
    fn as_ref(&self) -> &str { &self.0 }
}

#[cfg(test)]
impl AsRef<str> for ProgramName {
    fn as_ref(&self) -> &str { &self.0 }
}

#[cfg(test)]
impl AsRef<str> for TestName {
    fn as_ref(&self) -> &str { &self.0 }
}

pub(crate) fn qualified_feature(package: &PackageName, name: &str) -> String {
    if name.contains('/') {
        name.into()
    } else {
        format!("{package}/{name}")
    }
}
