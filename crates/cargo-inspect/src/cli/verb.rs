use super::Refusal;
use crate::call::HelpTopic;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Verb {
    Check,
    Build,
    Test,
    Lint,
    Doc,
    Example,
    Final,
    ExampleTest,
    Help,
}

impl TryFrom<&str> for Verb {
    type Error = Refusal;

    fn try_from(word: &str) -> Result<Self, Self::Error> {
        match word {
            "check" => Ok(Self::Check),
            "build" => Ok(Self::Build),
            "test" => Ok(Self::Test),
            "lint" => Ok(Self::Lint),
            "doc" => Ok(Self::Doc),
            "example" => Ok(Self::Example),
            "final" => Ok(Self::Final),
            "example-test" => Ok(Self::ExampleTest),
            "help" => Ok(Self::Help),
            _ => Err(Refusal::Usage),
        }
    }
}

impl From<Verb> for HelpTopic {
    fn from(verb: Verb) -> Self {
        match verb {
            Verb::Check => Self::Check,
            Verb::Build => Self::Build,
            Verb::Test => Self::Test,
            Verb::Lint => Self::Lint,
            Verb::Doc => Self::Doc,
            Verb::Example => Self::Example,
            Verb::Final => Self::Final,
            Verb::ExampleTest => Self::ExampleTest,
            Verb::Help => Self::Help,
        }
    }
}
