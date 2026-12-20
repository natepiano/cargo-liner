//! Read Git objects when a replacement ref can change their contents.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::io;
use std::io::BufRead as _;
use std::io::BufReader;
use std::io::Read;
use std::io::Seek as _;
use std::io::Write as _;
use std::path::Path;
use std::process::Command;
use std::process::ExitStatus;
use std::process::Output;
use std::process::Stdio;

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
    let mut input = tempfile::tempfile()?;
    writeln!(input, "{id}")?;
    input.rewind()?;
    let reply = contents(output(
        command(repo).args(["cat-file", "--batch"]).stdin(input),
    )?)?;
    let mut lines = reply.splitn(2, |&byte| byte == b'\n');
    let header = std::str::from_utf8(lines.next().unwrap_or_default()).map_err(io::Error::other)?;
    let mut fields = header.split(' ');
    let reported = fields.next();
    let kind = fields.next();
    let size = fields.next();
    if reported == Some(id.to_string().as_str()) && fields.next().is_none() {
        if kind == Some("missing") && size.is_none() {
            return Ok(None);
        }
        if kind == Some("blob")
            && let Some(size) = size.and_then(|size| size.parse::<usize>().ok())
            && let Some(bytes) = lines.next().and_then(|line| line.strip_suffix(b"\n"))
            && bytes.len() == size
        {
            return Ok(Some(bytes.to_vec()));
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

/// Read one response per object in a single Git process.
pub(crate) fn batch<'a>(
    repo: &Path,
    blobs: &[(&'a str, &str)],
) -> io::Result<BTreeMap<&'a str, Vec<u8>>> {
    let mut input = tempfile::tempfile()?;
    for (_, id) in blobs {
        writeln!(input, "{id}")?;
    }
    input.rewind()?;
    let mut child = command(repo)
        .args(["cat-file", "--batch"])
        .stdin(input)
        .stdout(Stdio::piped())
        .spawn()?;
    let result = read_batch(
        child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing Git output"))?,
        blobs,
    );
    let status = child.wait()?;
    if !status.success() {
        return Err(io::Error::other(format!("git cat-file failed: {status}")));
    }
    result
}

fn read_batch<'a>(
    output: impl Read,
    blobs: &[(&'a str, &str)],
) -> io::Result<BTreeMap<&'a str, Vec<u8>>> {
    let mut reader = BufReader::new(output);
    let mut files = BTreeMap::new();
    let mut header = String::new();
    for &(path, id) in blobs {
        header.clear();
        reader.read_line(&mut header)?;
        let mut fields = header.split_ascii_whitespace();
        if fields.next() != Some(id) || fields.next() != Some("blob") {
            return Err(io::Error::other(format!("cannot read {path}: {header}")));
        }
        let size = fields
            .next()
            .and_then(|value| value.parse::<usize>().ok())
            .ok_or_else(|| io::Error::other("missing blob size"))?;
        let mut content = vec![0; size];
        reader.read_exact(&mut content)?;
        let mut newline = [0];
        reader.read_exact(&mut newline)?;
        if newline != *b"\n" || fields.next().is_some() {
            return Err(io::Error::other("invalid Git batch record"));
        }
        files.insert(path, content);
    }
    Ok(files)
}
