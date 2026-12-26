use cargo_metadata::PackageName;

use super::Refusal;
use super::arguments;
use super::resolve;
use super::routing;
use super::step_list;
use super::step_list::CallWords;
use super::verb::Verb;
use crate::call::Call;
use crate::call::CallContext;
use crate::call::HelpTopic;
use crate::call::Request;
use crate::call::SessionFolderChoice;
use crate::call::WaitingRunNumber;
use crate::constants::FLAG_HELP;
use crate::constants::FLAG_SHORT_HELP;
use crate::workspace::DevUse;
use crate::workspace::WorkspaceError;

enum FirstWords {
    Help(HelpTopic),
    Command,
}

pub(crate) fn parse<Workspace>(
    words: &[&str],
    open: impl FnOnce(DevUse) -> Result<Workspace, WorkspaceError>,
    members: impl FnOnce(&Workspace) -> Result<Vec<PackageName>, WorkspaceError>,
) -> Result<Call, Refusal> {
    let CallWords {
        session,
        item,
        replaces,
        command: words,
    } = step_list::scan(words)?;
    let mut steps = step_list::split(&words)?;
    if session == SessionFolderChoice::ByRule
        && let FirstWords::Help(topic) = help_topic(&words)?
    {
        return Ok(Call {
            context: CallContext {
                session,
                item,
                replaces: Vec::new(),
            },
            request: Request::Help(topic),
        });
    }
    let replaces = replaces
        .into_iter()
        .map(WaitingRunNumber::try_from)
        .collect::<Result<Vec<_>, _>>()?;
    let context = CallContext {
        session,
        item,
        replaces,
    };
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
        [] | [FLAG_SHORT_HELP | FLAG_HELP | "help" | "", ..] => return Err(Refusal::Usage),
        ["example-test", ..] => return Err(Refusal::ExampleTest),
        ["final-pass", ..] => return Err(Refusal::Help(HelpTopic::Final)),
        _ => {},
    }
    if !context.replaces.is_empty()
        && modes
            .iter()
            .any(|mode| matches!(mode.operation, routing::Operation::SavedFinalQuery))
    {
        return Err(Refusal::ReplaceWithoutRun);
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
    let request = if matches!(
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
    };
    Ok(Call { context, request })
}

/// Find the topic of a call that only prints help.
fn help_topic(words: &[&str]) -> Result<FirstWords, Refusal> {
    match words {
        [FLAG_SHORT_HELP | FLAG_HELP, ..] => Ok(FirstWords::Help(HelpTopic::Usage)),
        ["help", verb] => Ok(FirstWords::Help(Verb::try_from(*verb)?.into())),
        [] | ["help" | "", ..] => Err(Refusal::Usage),
        _ => Ok(FirstWords::Command),
    }
}
