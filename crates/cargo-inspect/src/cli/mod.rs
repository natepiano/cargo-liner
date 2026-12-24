mod arguments;
mod refusal;
mod resolve;
mod routing;
mod step_list;
mod usage;

#[cfg(test)]
pub(crate) mod tests;

use cargo_metadata::PackageName;
pub(crate) use refusal::Refusal;

use crate::call::Call;
use crate::call::HelpTopic;
use crate::call::Request;
use crate::call::SessionFolderChoice;
use crate::workspace::DevUse;
use crate::workspace::WorkspaceError;

pub(crate) fn parse<Workspace>(
    words: &[&str],
    open: impl FnOnce(DevUse) -> Result<Workspace, WorkspaceError>,
    members: impl FnOnce(&Workspace) -> Result<Vec<PackageName>, WorkspaceError>,
) -> Result<Call, Refusal> {
    let (context, words) = step_list::context(words)?;
    let mut steps = step_list::split(&words)?;
    let request = match words.as_slice() {
        ["-h" | "--help" | "help", ..]
            if !matches!(context.session, SessionFolderChoice::ByRule) =>
        {
            return Err(Refusal::Usage);
        },
        ["-h" | "--help", ..] => Request::Help(HelpTopic::Usage),
        ["help", verb] => Request::Help(arguments::topic(verb)?),
        ["help" | "", ..] => return Err(Refusal::Usage),
        _ => {
            if let [verbs, args @ ..] = words.as_slice()
                && verbs.contains(',')
            {
                steps = step_list::comma(verbs, args)?;
            }
            let modes = steps
                .iter()
                .map(|step| routing::gpu_options(step))
                .collect::<Result<Vec<_>, _>>()?;
            match words.as_slice() {
                ["example-test", ..] => return Err(Refusal::ExampleTest),
                ["final-pass", ..] => return Err(Refusal::Help(HelpTopic::Final)),
                _ => {},
            }
            let pending = steps
                .iter()
                .zip(modes)
                .map(|(step, mode)| arguments::step(step, mode))
                .collect::<Result<Vec<_>, _>>()?;
            let usage = if pending.iter().any(|step| {
                matches!(
                    step.action,
                    arguments::Action::Test(..) | arguments::Action::Final(_)
                )
            }) {
                DevUse::Tests
            } else {
                DevUse::Features
            };
            if matches!(
                pending.as_slice(),
                [arguments::PendingStep {
                    action: arguments::Action::Query(_),
                    ..
                }]
            ) {
                resolve::request(pending, || Ok(Vec::new()))?
            } else {
                let workspace = open(usage)?;
                resolve::request(pending, || members(&workspace).map_err(Refusal::from))?
            }
        },
    };
    Ok(Call { context, request })
}
