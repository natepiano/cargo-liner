use cargo_metadata::Metadata;

#[cfg(test)]
use super::UnknownPackage;
#[cfg(test)]
use super::manifest;
#[cfg(test)]
use super::manifest::ExampleError;
#[cfg(test)]
use crate::call::Command;
#[cfg(test)]
use crate::call::Package;
#[cfg(test)]
use crate::call::Test;
#[cfg(test)]
use crate::call::TestScope;

#[derive(Debug)]
pub(crate) struct WorkspaceFacts(Metadata);

impl From<Metadata> for WorkspaceFacts {
    fn from(metadata: Metadata) -> Self { Self(metadata) }
}

impl WorkspaceFacts {
    pub(crate) const fn metadata(&self) -> &Metadata { &self.0 }

    #[cfg(test)]
    pub(crate) fn member(
        &self,
        package: &Package,
    ) -> Result<&cargo_metadata::Package, UnknownPackage> {
        self.0
            .workspace_packages()
            .into_iter()
            .find(|member| member.name == *package.name())
            .ok_or_else(|| UnknownPackage(package.as_ref().into()))
    }

    #[cfg(test)]
    pub(crate) fn check_examples(&self, command: &Command) -> Result<(), ExampleError> {
        let mut faults = Vec::new();
        for package in self.0.workspace_packages() {
            let selected = match command {
                Command::Final(_)
                | Command::Test(Test::All {
                    scope: TestScope::Workspace,
                    ..
                }) => true,
                Command::Test(Test::All {
                    scope: TestScope::Package(p),
                    ..
                }) => p.as_ref() == package.name.as_str(),
                Command::Test(Test::All {
                    scope: TestScope::Packages(ps),
                    ..
                }) => ps.iter().any(|p| p.as_ref() == package.name.as_str()),
                _ => return Ok(()),
            };
            if selected {
                manifest::example_faults(package, &mut faults)?;
            }
        }
        if faults.is_empty() {
            Ok(())
        } else {
            Err(ExampleError::Tests(faults.join("\n\n")))
        }
    }
}
