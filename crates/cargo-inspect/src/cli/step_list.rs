use std::fmt::Write;

use super::Refusal;
use super::routing;
use super::verb::Verb;
use crate::call::ListItem;
use crate::call::ListItemChoice;
use crate::call::SessionFolderChoice;
use crate::constants::FLAG_GPU_TESTS;
use crate::constants::FLAG_ITEM;
use crate::constants::FLAG_REPLACE;
use crate::constants::FLAG_SESSION_DIR;

/// The parts of a call before the checks of the command.
pub(super) struct CallWords<'a> {
    pub(super) session:  SessionFolderChoice,
    pub(super) item:     ListItemChoice,
    /// The values of `--replace`. The help commands do not read them.
    pub(super) replaces: Vec<&'a str>,
    pub(super) command:  Vec<&'a str>,
}

pub(super) fn scan<'a>(words: &[&'a str]) -> Result<CallWords<'a>, Refusal> {
    let mut item = ListItemChoice::ByRule;
    let mut replaces = Vec::new();
    let mut args = Vec::new();
    let mut iter = words.iter().copied();
    while let Some(word) = iter.next() {
        match word {
            FLAG_ITEM if item != ListItemChoice::ByRule => {
                return Err(Refusal::Unexpected(word.into()));
            },
            FLAG_ITEM => {
                item =
                    ListItemChoice::Named(ListItem::try_from(iter.next().ok_or(Refusal::Item)?)?);
            },
            FLAG_REPLACE => replaces.push(iter.next().unwrap_or_default()),
            _ => {
                args.push(word);
                if word == FLAG_SESSION_DIR || routing::takes_value(word) {
                    args.extend(iter.next());
                }
            },
        }
    }
    let session = match args.as_slice() {
        [FLAG_SESSION_DIR, dir, ..] if !dir.is_empty() => {
            let path = SessionFolderChoice::Folder((*dir).into());
            args.drain(..2);
            path
        },
        [FLAG_SESSION_DIR, ..] => return Err(Refusal::Usage),
        _ => SessionFolderChoice::ByRule,
    };
    Ok(CallWords {
        session,
        item,
        replaces,
        command: args,
    })
}

pub(super) fn split<'a>(words: &[&'a str]) -> Result<Vec<Vec<&'a str>>, Refusal> {
    let Some(verb) = words.first() else {
        return Ok(Vec::new());
    };
    if verb.contains(',') && words.len() <= 2 {
        return Ok(vec![words.to_vec()]);
    }
    let mut steps = Vec::new();
    let mut step = Vec::new();
    let mut iter = words.iter().copied();
    while let Some(word) = iter.next() {
        if word == "+" {
            if step.is_empty() {
                return Err(Refusal::EmptyStep);
            }
            steps.push(std::mem::take(&mut step));
        } else {
            step.push(word);
            if step.len() > 1 && routing::takes_value(word) {
                step.extend(iter.next());
            }
        }
    }
    if step.is_empty() {
        return Err(Refusal::EmptyStep);
    }
    steps.push(step);
    if steps.len() > 1 {
        for step in &steps {
            if !matches!(
                Verb::try_from(step[0]),
                Ok(Verb::Check | Verb::Test | Verb::Lint | Verb::Doc)
            ) {
                return Err(Refusal::Step(quote_verb(step[0])));
            }
        }
    }
    Ok(steps)
}

pub(super) fn comma<'a>(verbs: &'a str, args: &[&'a str]) -> Result<Vec<Vec<&'a str>>, Refusal> {
    let (package, flags) = match args {
        [name, rest @ ..] if !name.starts_with('-') && *name != "+" && !name.contains(',') => {
            (&args[..1], rest)
        },
        _ => (&args[..0], args),
    };
    if !matches!(flags, [] | [FLAG_GPU_TESTS, ..]) {
        return Err(Refusal::VerbList);
    }
    let mut steps = Vec::new();
    if verbs.split(',').any(|verb| {
        !matches!(
            Verb::try_from(verb),
            Ok(Verb::Test | Verb::Lint | Verb::Doc)
        )
    }) {
        return Err(Refusal::VerbList);
    }
    let mut seen = Vec::new();
    for word in verbs.split(',') {
        let verb = Verb::try_from(word)?;
        if seen.contains(&verb) {
            return Err(Refusal::RepeatedVerb(word.into()));
        }
        seen.push(verb);
        let mut step = vec![word];
        step.extend_from_slice(package);
        if verb == Verb::Test {
            step.extend_from_slice(flags);
        }
        steps.push(step);
    }
    if !flags.is_empty() && !seen.contains(&Verb::Test) {
        return Err(Refusal::GpuScope);
    }
    if flags.len() > 2 {
        return Err(Refusal::Gpu);
    }
    Ok(steps)
}

// Match the shell's printf %q in the step error.
fn quote_verb(verb: &str) -> String {
    if verb.is_empty() {
        return "''".into();
    }
    if verb.contains(char::is_control) {
        return quote_controls(verb);
    }
    let mut quoted = String::new();
    let mut previous = None;
    for c in verb.chars() {
        if " !\"$&'()*,;<>?[\\]^`{|}".contains(c)
            || (c == '#' && previous.is_none())
            || (c == '~' && matches!(previous, None | Some('=' | ':')))
        {
            quoted.push('\\');
        }
        quoted.push(c);
        previous = Some(c);
    }
    quoted
}

fn quote_controls(verb: &str) -> String {
    let mut quoted = String::from("$'");
    for c in verb.chars() {
        match c {
            '\x07' => quoted.push_str("\\a"),
            '\x08' => quoted.push_str("\\b"),
            '\t' => quoted.push_str("\\t"),
            '\n' => quoted.push_str("\\n"),
            '\x0b' => quoted.push_str("\\v"),
            '\x0c' => quoted.push_str("\\f"),
            '\r' => quoted.push_str("\\r"),
            '\x1b' => quoted.push_str("\\E"),
            '\'' | '\\' => {
                quoted.push('\\');
                quoted.push(c);
            },
            _ if c.is_control() => {
                let _ = write!(quoted, "\\{:03o}", u32::from(c));
            },
            _ => quoted.push(c),
        }
    }
    quoted.push('\'');
    quoted
}
