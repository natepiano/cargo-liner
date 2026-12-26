use std::collections::HashSet;

use cargo_metadata::PackageName;

use crate::call;
use crate::call::Features;
use crate::call::Scope;

#[derive(Clone, Copy)]
pub(super) enum FeatureScope<'a> {
    Package(&'a PackageName),
    Unchanged,
}

impl<'a> From<&'a Scope> for FeatureScope<'a> {
    fn from(scope: &'a Scope) -> Self {
        match scope {
            Scope::Workspace => Self::Unchanged,
            Scope::Package(package) => Self::Package(package.name()),
        }
    }
}

impl FeatureScope<'_> {
    pub(super) fn qualified(self, name: &str) -> String {
        match self {
            Self::Package(package) => call::qualified_feature(package, name),
            Self::Unchanged => name.into(),
        }
    }
}

pub(super) struct FeatureSelection {
    names:      Vec<String>,
    before_dev: usize,
}

impl FeatureSelection {
    pub(super) fn new(
        scope: FeatureScope<'_>,
        requested: &Features,
        required: Vec<String>,
        dev: &[String],
    ) -> Self {
        let mut names = match requested {
            Features::Default => Vec::new(),
            Features::Named(items) => items.iter().map(|name| name.as_ref().to_owned()).collect(),
        };
        names.extend(required);
        // verify.sh checks the comma-separated dev list even for release builds.
        if dev.is_empty() || matches!(dev, [only] if only.is_empty()) {
            return Self {
                before_dev: names.len(),
                names,
            };
        }
        let mut seen = HashSet::new();
        names.retain(|name| seen.insert(name.clone()));
        let before_dev = names.len();
        names.extend(
            dev.iter()
                .flat_map(|name| name.split(','))
                .filter(|name| !name.is_empty())
                .map(|name| scope.qualified(name))
                .filter(|name| seen.insert(name.clone())),
        );
        Self { names, before_dev }
    }

    pub(super) fn with_dev(&self) -> &[String] { &self.names }
    pub(super) fn without_dev(&self) -> &[String] { &self.names[..self.before_dev] }
}
