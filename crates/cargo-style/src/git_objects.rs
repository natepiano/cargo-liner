//! Read Git objects when a replacement ref can change their contents.

use std::collections::BTreeSet;
use std::io;
use std::io::BufWriter;
use std::io::Seek as _;
use std::io::Write as _;
use std::path::Path;
use std::process::Command;
use std::process::ExitStatus;
use std::process::Output;

use gix::ObjectId;
use gix::Repository;

use crate::outside_reads;
use crate::outside_reads::Capture;
use crate::outside_reads::ProgramKind;
use crate::stage_times;
use crate::stage_times::Stage;

pub(crate) enum ReplacementRefs {
    Listed(BTreeSet<ObjectId>),
    ResolveWithGit,
}

impl ReplacementRefs {
    pub(crate) fn read(repository: &Repository) -> Self {
        if outside_reads::var_os("GIT_REPLACE_REF_BASE").is_some()
            || outside_reads::var_os("GIT_NAMESPACE").is_some()
        {
            return Self::ResolveWithGit;
        }
        let Ok(refs) = repository.references() else {
            return Self::ResolveWithGit;
        };
        let Ok(replacements) = refs.prefixed("refs/replace/") else {
            return Self::ResolveWithGit;
        };
        let mut ids = BTreeSet::new();
        for reference in replacements {
            let Ok(reference) = reference else {
                return Self::ResolveWithGit;
            };
            if let Some(name) = reference.name().as_bstr().strip_prefix(b"refs/replace/")
                && let Ok(id) = ObjectId::from_hex(name)
            {
                let _ = ids.insert(id);
            }
        }
        Self::Listed(ids)
    }

    pub(crate) fn can_change_tree(&self) -> bool {
        match self {
            Self::Listed(ids) => !ids.is_empty(),
            Self::ResolveWithGit => true,
        }
    }

    pub(crate) fn can_change_blob(&self, blob: ObjectId) -> bool {
        match self {
            Self::Listed(ids) => ids.contains(&blob),
            Self::ResolveWithGit => true,
        }
    }
}

pub(crate) fn read(repo: &Path, arguments: &[&str]) -> io::Result<Vec<u8>> {
    contents(output(command(repo).args(arguments))?)
}

pub(crate) fn output(command: &mut Command) -> io::Result<Output> {
    stage_times::during!(Stage::Git, || command.output())
}

/// Run `git` with `arguments` as a recorded outside read: a stored answer runs it again.
pub(crate) fn read_recorded(repo: &Path, arguments: &[&str]) -> io::Result<Vec<u8>> {
    contents(recorded_output(command(repo).args(arguments))?)
}

/// Run Git with no standard input and record its status and standard output.
pub(crate) fn recorded_output(command: &mut Command) -> io::Result<Output> {
    outside_reads::run(command, Capture::StatusAndOutput, ProgramKind::Git, output)
}

/// Run Git with no standard input and record its status.
pub(crate) fn recorded_status(command: &mut Command) -> io::Result<ExitStatus> {
    outside_reads::run(command, Capture::Status, ProgramKind::Git, output)
        .map(|output| output.status)
}

pub(crate) fn blob(repo: &Path, id: ObjectId) -> io::Result<Option<Vec<u8>>> {
    let name = id.to_string();
    let reply = contents(blob_batch(repo, std::slice::from_ref(&name))?)?;
    let mut remaining = reply.as_slice();
    let result = next_blob(&mut remaining, &name)?;
    if !remaining.is_empty() {
        return Err(io::Error::other("unexpected trailing git cat-file data"));
    }
    Ok(result.map(<[u8]>::to_vec))
}

pub(crate) fn blob_batch(repo: &Path, ids: &[String]) -> io::Result<Output> {
    let mut input = tempfile::tempfile()?;
    {
        let mut batch = BufWriter::new(&mut input);
        for id in ids {
            writeln!(batch, "{id}")?;
        }
        batch.flush()?;
    }
    input.rewind()?;
    output(command(repo).args(["cat-file", "--batch"]).stdin(input))
}

pub(crate) fn next_blob<'a>(reply: &mut &'a [u8], id: &str) -> io::Result<Option<&'a [u8]>> {
    let mut lines = reply.splitn(2, |&byte| byte == b'\n');
    let header = std::str::from_utf8(lines.next().unwrap_or_default()).map_err(io::Error::other)?;
    let mut fields = header.split(' ');
    let reported = fields.next();
    let kind = fields.next();
    let size = fields.next();
    if reported == Some(id) && fields.next().is_none() {
        if kind == Some("missing") && size.is_none() {
            *reply = lines.next().unwrap_or_default();
            return Ok(None);
        }
        if kind == Some("blob")
            && let Some(size) = size.and_then(|size| size.parse::<usize>().ok())
            && let Some((bytes, rest)) = lines.next().and_then(|line| line.split_at_checked(size))
            && let Some(tail) = rest.strip_prefix(b"\n")
        {
            *reply = tail;
            return Ok(Some(bytes));
        }
    }
    Err(io::Error::other(format!(
        "unexpected git cat-file response: {header}"
    )))
}

fn command(repo: &Path) -> Command {
    let mut command = Command::new("git");
    command.arg("-C").arg(repo);
    command
}

fn contents(output: Output) -> io::Result<Vec<u8>> {
    if output.status.success() {
        return Ok(output.stdout);
    }
    Err(io::Error::other(
        String::from_utf8_lossy(&output.stderr)
            .trim_end()
            .to_owned(),
    ))
}
