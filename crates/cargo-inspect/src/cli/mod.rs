mod arguments;
mod refusal;
mod resolve;
mod routing;
mod step_list;
mod usage;

#[cfg(test)]
mod tests;

use cargo_metadata::PackageName;
pub(crate) use refusal::Refusal;

use crate::call::Call;
use crate::call::HelpTopic;
use crate::call::Request;
use crate::call::SessionFolderChoice;

pub(crate) fn parse(
    words: &[&str],
    members: impl FnOnce() -> Result<Vec<PackageName>, Refusal>,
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
            resolve::request(pending, members)?
        },
    };
    Ok(Call { context, request })
}
