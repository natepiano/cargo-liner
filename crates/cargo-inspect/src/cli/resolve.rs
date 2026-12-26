use cargo_metadata::PackageName;

use super::Refusal;
use super::arguments::Action;
use super::arguments::Packages;
use super::arguments::PendingStep;
use super::arguments::Selection;
use crate::call::Build;
use crate::call::Check;
use crate::call::Command;
use crate::call::Doc;
use crate::call::Example;
use crate::call::Features;
use crate::call::Final;
use crate::call::Lint;
use crate::call::ListableStep;
use crate::call::Package;
use crate::call::Request;
use crate::call::Scope;
use crate::call::Test;
use crate::call::TestScope;
use crate::call::TwoOrMore;

pub(super) fn request(
    pending: Vec<PendingStep<'_>>,
    members: impl FnOnce() -> Result<Vec<PackageName>, Refusal>,
) -> Result<Request, Refusal> {
    let names = if pending
        .iter()
        .any(|step| !matches!(step.packages, Packages::Workspace))
    {
        members()?
    } else {
        Vec::new()
    };
    let mut requests = pending.into_iter().map(|step| step.resolve(&names));
    let first = requests.next().ok_or(Refusal::Usage)??;
    let Some(second) = requests.next() else {
        return Ok(first);
    };
    Ok(Request::Steps(TwoOrMore::new(
        listable(first)?,
        listable(second?)?,
        requests.map(|r| listable(r?)).collect::<Result<_, _>>()?,
    )))
}

fn listable(request: Request) -> Result<ListableStep, Refusal> {
    match request {
        Request::One(Command::Check(check)) => Ok(ListableStep::Check(check)),
        Request::One(Command::Test(test)) => Ok(ListableStep::Test(test)),
        Request::One(Command::Lint(lint)) => Ok(ListableStep::Lint(lint)),
        Request::One(Command::Doc(doc)) => Ok(ListableStep::Doc(doc)),
        _ => Err(Refusal::Usage),
    }
}

impl PendingStep<'_> {
    fn resolve(self, members: &[PackageName]) -> Result<Request, Refusal> {
        let scope = match self.packages {
            Packages::Workspace => TestScope::Workspace,
            Packages::One(name) => TestScope::Package(Package::new(name, members)?),
            Packages::Several(names) => TestScope::Packages(names.resolve(members)?),
        };
        let command = match self.action {
            Action::Check(failure_mode, features) => Command::Check(Check {
                features: qualify(&scope, features),
                scope: single(scope)?,
                failure_mode,
            }),
            Action::Build(target, profile, features, attachment, system) => Command::Build(Build {
                features: qualify(&scope, features),
                scope: single(scope)?,
                target,
                profile,
                attachment,
                system,
            }),
            Action::Lint(mode, saved_results) => Command::Lint(Lint {
                scope: single(scope)?,
                mode,
                saved_results,
            }),
            Action::Doc(features) => Command::Doc(Doc {
                features: qualify(&scope, features),
                scope:    single(scope)?,
            }),
            Action::Example(selection) => Command::Example(Example {
                scope: single(scope)?,
                selection,
            }),
            Action::Final(gpu_tests) => Command::Final(Final {
                scope: single(scope)?,
                gpu_tests,
            }),
            Action::Query(query) => return Ok(Request::SavedFinalQuery(query)),
            Action::Test(selection, features, gpu_tests, saved_results) => {
                let features = qualify(&scope, features);
                let test = match selection {
                    Selection::All => Test::All {
                        scope,
                        features,
                        gpu_tests,
                        saved_results,
                    },
                    Selection::Names(names) => Test::Names {
                        scope,
                        names,
                        features,
                        gpu_tests,
                        saved_results,
                    },
                    Selection::Ignored(names) => Test::Ignored {
                        scope,
                        names,
                        features,
                        gpu_tests,
                        saved_results,
                    },
                    Selection::Integration(target) => Test::IntegrationTarget {
                        scope: single(scope)?,
                        target,
                        features,
                        gpu_tests,
                        saved_results,
                    },
                };
                Command::Test(test)
            },
        };
        Ok(Request::One(command))
    }
}

fn single(scope: TestScope) -> Result<Scope, Refusal> {
    match scope {
        TestScope::Workspace => Ok(Scope::Workspace),
        TestScope::Package(package) => Ok(Scope::Package(package)),
        TestScope::Packages(_) => Err(Refusal::TargetPackages),
    }
}

fn qualify(scope: &TestScope, features: Features) -> Features {
    match (scope, features) {
        (TestScope::Package(package), Features::Named(names)) => {
            Features::Named(names.map(|name| name.qualify(package.name())))
        },
        (_, features) => features,
    }
}
