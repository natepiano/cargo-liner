use std::collections::HashSet;

use cargo_metadata::PackageName;

use super::Package;
use super::ValueError;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct OneOrMore<T> {
    first: T,
    more:  Vec<T>,
}

impl<T> OneOrMore<T> {
    pub(crate) const fn new(first: T, more: Vec<T>) -> Self { Self { first, more } }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TwoOrMore<T> {
    first:  T,
    second: T,
    more:   Vec<T>,
}

impl<T: AsRef<str>> TwoOrMore<T> {
    pub(crate) fn new(first: T, second: T, more: Vec<T>) -> Result<Self, ValueError> {
        let mut seen = HashSet::new();
        for name in [&first, &second].into_iter().chain(&more) {
            if !seen.insert(name.as_ref()) {
                return Err(ValueError::RepeatedPackage(name.as_ref().into()));
            }
        }
        Ok(Self {
            first,
            second,
            more,
        })
    }
}

impl TwoOrMore<&str> {
    pub(crate) fn resolve(self, members: &[PackageName]) -> Result<TwoOrMore<Package>, ValueError> {
        Ok(TwoOrMore {
            first:  Package::new(self.first, members)?,
            second: Package::new(self.second, members)?,
            more:   self
                .more
                .into_iter()
                .map(|name| Package::new(name, members))
                .collect::<Result<_, _>>()?,
        })
    }
}

#[cfg(test)]
impl<T> OneOrMore<T> {
    pub(crate) fn iter(&self) -> impl Iterator<Item = &T> {
        std::iter::once(&self.first).chain(&self.more)
    }
}
#[cfg(test)]
impl<T> TwoOrMore<T> {
    pub(crate) fn iter(&self) -> impl Iterator<Item = &T> {
        [&self.first, &self.second].into_iter().chain(&self.more)
    }
}
