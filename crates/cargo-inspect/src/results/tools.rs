use std::io::Error;
use std::process::Command;
use std::time::Duration;

use super::Environment;
use super::hash::Parts;
use crate::child_output::ChildError;
use crate::child_output::{self};
use crate::constants::CARGO;
use crate::constants::TAPLO;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LintTool {
    Mend,
    Taplo,
    Rustfmt,
    Clippy,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum ToolError {
    #[error("{tool:?}: PATH is absent")]
    MissingPath { tool: LintTool },
    #[error("{tool:?}: {source}")]
    Start { tool: LintTool, source: Error },
    #[error("{tool:?}: {source}")]
    Read { tool: LintTool, source: Error },
    #[error("{tool:?} timed out")]
    Timeout { tool: LintTool },
    #[error("{tool:?}: invalid text")]
    BadText { tool: LintTool },
    #[error("{tool:?}: no version")]
    NoVersion { tool: LintTool },
    #[error("{tool:?}: invalid {field}")]
    BadField {
        tool:  LintTool,
        field: &'static str,
    },
}

#[derive(Debug)]
pub(super) enum LintVersions {
    Known(Versions),
    Unknown(ToolError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Versions {
    mend:    String,
    taplo:   String,
    rustfmt: String,
    clippy:  String,
}

pub(super) fn versions(env: &Environment, limit: Duration) -> LintVersions {
    Versions::read(env, limit).map_or_else(LintVersions::Unknown, LintVersions::Known)
}

impl LintTool {
    fn version(self, env: &Environment, limit: Duration) -> Result<String, ToolError> {
        let tool = self;
        if !env.contains_key("PATH") {
            return Err(ToolError::MissingPath { tool });
        }
        let (program, args): (&str, &[&str]) = match self {
            Self::Mend => (CARGO, &["mend", "--build-info"]),
            Self::Taplo => (TAPLO, &["--version"]),
            Self::Rustfmt => (CARGO, &["+nightly", "fmt", "--version"]),
            Self::Clippy => (CARGO, &["clippy", "--version"]),
        };
        let result = child_output::run(
            Command::new(program).args(args).env_clear().envs(env),
            limit,
        )
        .map_err(|error| match error {
            ChildError::Start(source) => ToolError::Start { tool, source },
            ChildError::Read(source) => ToolError::Read { tool, source },
            ChildError::Timeout(_) => ToolError::Timeout { tool },
        })?;
        let text = String::from_utf8(result.stdout).map_err(|_| ToolError::BadText { tool })?;
        if text.contains('\0') {
            return Err(ToolError::BadText { tool });
        }
        if !result.status.success() || text.trim().is_empty() {
            return Err(ToolError::NoVersion { tool });
        }
        let text = text.trim();
        if tool == Self::Mend {
            for field in ["git_hash:", "build_id:"] {
                let mut values = text
                    .lines()
                    .filter_map(|line| line.strip_prefix(field))
                    .map(str::trim);
                if matches!(values.next(), None | Some("" | "unknown")) || values.next().is_some() {
                    return Err(ToolError::BadField { tool, field });
                }
            }
        }
        Ok(text.into())
    }
}

impl Versions {
    fn read(env: &Environment, limit: Duration) -> Result<Self, ToolError> {
        Ok(Self {
            mend:    LintTool::Mend.version(env, limit)?,
            taplo:   LintTool::Taplo.version(env, limit)?,
            rustfmt: LintTool::Rustfmt.version(env, limit)?,
            clippy:  LintTool::Clippy.version(env, limit)?,
        })
    }
    pub(super) fn add(&self, parts: &mut Parts) {
        parts.add("mend", &self.mend);
        parts.add("taplo", &self.taplo);
        parts.add("rustfmt", &self.rustfmt);
        parts.add("clippy", &self.clippy);
    }
    pub(super) fn current(&self, env: &Environment, limit: Duration) -> bool {
        let current = LintTool::Mend.version(env, limit);
        match (&self.mend, current) {
            (saved, Ok(identity)) => *saved == identity,
            (_, Err(_)) => false,
        }
    }
}
