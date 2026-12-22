use std::process::Command;
use std::time::Duration;

use super::Environment;
use super::hash::Parts;
use crate::child_output;
use crate::constants::CARGO;
use crate::constants::TAPLO;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum LintVersions {
    Known(Versions),
    Unknown(String),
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

fn output(
    env: &Environment,
    program: &str,
    args: &[&str],
    limit: Duration,
) -> Result<String, String> {
    if !env.contains_key("PATH") {
        return Err("PATH is absent".into());
    }
    let result = child_output::run(
        Command::new(program).args(args).env_clear().envs(env),
        limit,
    )
    .map_err(|e| e.to_string())?;
    let text = String::from_utf8(result.stdout).map_err(|e| e.to_string())?;
    if !result.status.success() || text.trim().is_empty() || text.contains('\0') {
        return Err(format!("{program} {} gave no version", args.join(" ")));
    }
    Ok(text.trim().to_owned())
}

fn mend(env: &Environment, limit: Duration) -> Result<String, String> {
    let info = output(env, CARGO, &["mend", "--build-info"], limit)?;
    for field in ["git_hash:", "build_id:"] {
        let mut values = info
            .lines()
            .filter_map(|line| line.strip_prefix(field))
            .map(str::trim);
        if matches!(values.next(), None | Some("" | "unknown")) || values.next().is_some() {
            return Err(format!("invalid mend {field}"));
        }
    }
    Ok(info)
}

impl Versions {
    fn read(env: &Environment, limit: Duration) -> Result<Self, String> {
        Ok(Self {
            mend:    mend(env, limit)?,
            taplo:   output(env, TAPLO, &["--version"], limit)?,
            rustfmt: output(env, CARGO, &["+nightly", "fmt", "--version"], limit)?,
            clippy:  output(env, CARGO, &["clippy", "--version"], limit)?,
        })
    }

    pub(super) fn add(&self, parts: &mut Parts) {
        parts.add("mend", &self.mend);
        parts.add("taplo", &self.taplo);
        parts.add("rustfmt", &self.rustfmt);
        parts.add("clippy", &self.clippy);
    }
}

impl LintVersions {
    pub(super) fn current(&self, env: &Environment, limit: Duration) -> bool {
        matches!(self,Self::Known(versions) if mend(env,limit).is_ok_and(|id|id==versions.mend))
    }
}
