use cargo_metadata::PackageName;

use super::ValueError;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Package(PackageName);

impl Package {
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
    pub(crate) fn qualified(package: &str, feature: &Self) -> Self {
        Self(format!("{package}/{}", feature.0))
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
impl AsRef<str> for FeatureName {
    fn as_ref(&self) -> &str { &self.0 }
}

#[cfg(test)]
impl AsRef<str> for TestName {
    fn as_ref(&self) -> &str { &self.0 }
}
