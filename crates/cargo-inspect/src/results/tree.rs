use std::collections::BTreeMap;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Output;
use std::process::Stdio;

use super::Environment;
use super::error::ReadError;
use super::hash::Parts;
use crate::constants::GIT;
use crate::workspace::WorkspaceFacts;

#[derive(Debug)]
pub(super) struct Tree {
    root:           PathBuf,
    head:           Vec<u8>,
    entries:        BTreeMap<PathBuf, Vec<u8>>,
    changes:        BTreeMap<PathBuf, Change>,
    pub(super) env: Environment,
}

#[derive(Debug)]
enum Change {
    File,
    Link(PathBuf),
    Deleted,
}

struct Git<'a> {
    folder: &'a Path,
    env:    &'a Environment,
}

impl Git<'_> {
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(GIT);
        command
            .current_dir(self.folder)
            .env_clear()
            .envs(self.env)
            .arg("--no-optional-locks")
            .args(args);
        command
    }

    fn run(&self, args: &[&str]) -> Result<Vec<u8>, ReadError> {
        checked(self.command(args).output()?)
    }

    fn link_id(&self, target: &Path) -> Result<Vec<u8>, ReadError> {
        let mut child = self
            .command(&["hash-object", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let sent = child
            .stdin
            .take()
            .ok_or_else(|| ReadError::Git("missing stdin".into()))?
            .write_all(target.as_os_str().as_bytes());
        let id = checked(child.wait_with_output()?)?;
        sent?;
        Ok(id)
    }

    fn changes(
        &self,
        status: &[u8],
        entries: &mut BTreeMap<PathBuf, Vec<u8>>,
    ) -> Result<BTreeMap<PathBuf, Change>, ReadError> {
        let excluded: Vec<_> = ["UNIT_SESSION_DIR", "UNIT_RUN_DIR"]
            .iter()
            .filter_map(|key| self.env.get(*key))
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .map(|p| p.canonicalize().unwrap_or(p))
            .filter(|p| p != self.folder && p.starts_with(self.folder))
            .collect();
        let mut changes = BTreeMap::new();
        let mut files = Vec::new();
        for line in status.split(|b| *b == 0).filter(|line| line.len() > 3) {
            let path = PathBuf::from(OsStr::from_bytes(&line[3..]));
            let full = self.folder.join(&path);
            if excluded.iter().any(|p| full.starts_with(p)) {
                continue;
            }
            let change = match fs::symlink_metadata(&full) {
                Ok(meta) if meta.is_symlink() => {
                    let target = fs::read_link(full)?;
                    let id = self.link_id(&target)?;
                    entries.insert(
                        path.clone(),
                        [b"120000 blob ".as_slice(), id.trim_ascii()].concat(),
                    );
                    Change::Link(target)
                },
                Ok(meta) if meta.is_file() => {
                    let mode = if meta.permissions().mode() & 0o100 == 0 {
                        b"100644 blob "
                    } else {
                        b"100755 blob "
                    };
                    files.push((path.clone(), mode));
                    Change::File
                },
                Err(error)
                    if !matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
                {
                    return Err(error.into());
                },
                _ => {
                    entries.remove(&path);
                    Change::Deleted
                },
            };
            changes.insert(path, change);
        }
        if !files.is_empty() {
            let ids = checked(
                self.command(&["hash-object", "--no-filters", "--"])
                    .args(files.iter().map(|(p, _)| p))
                    .output()?,
            )?;
            let mut ids = ids.split(|b| *b == b'\n').filter(|id| !id.is_empty());
            for (path, mode) in files {
                let id = ids
                    .next()
                    .ok_or_else(|| ReadError::Git("missing blob ID".into()))?;
                entries.insert(path, [mode.as_slice(), id].concat());
            }
        }
        Ok(changes)
    }
}

fn checked(output: Output) -> Result<Vec<u8>, ReadError> {
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(ReadError::Git(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ))
    }
}

pub(super) fn read(folder: &Path, env: &Environment) -> Result<Tree, ReadError> {
    let top = Git { folder, env }.run(&["rev-parse", "--show-toplevel"])?;
    let root = PathBuf::from(OsStr::from_bytes(top.strip_suffix(b"\n").unwrap_or(&top)));
    let git = Git { folder: &root, env };
    let status = git.run(&[
        "status",
        "--porcelain",
        "-z",
        "--untracked-files=all",
        "--no-renames",
    ])?;
    let head = git.run(&["rev-parse", "HEAD^{tree}"])?;
    let listing = git.run(&[
        "ls-tree",
        "-r",
        "-z",
        "--full-tree",
        OsStr::from_bytes(head.trim_ascii())
            .to_str()
            .ok_or_else(|| ReadError::Git("invalid tree ID".into()))?,
    ])?;
    let mut entries = BTreeMap::new();
    for row in listing.split(|b| *b == 0).filter(|row| !row.is_empty()) {
        let tab = row
            .iter()
            .position(|b| *b == b'\t')
            .ok_or_else(|| ReadError::Git("invalid tree entry".into()))?;
        entries.insert(
            PathBuf::from(OsStr::from_bytes(&row[tab + 1..])),
            row[..tab].to_vec(),
        );
    }
    let changes = git.changes(&status, &mut entries)?;
    Ok(Tree {
        root,
        head,
        entries,
        changes,
        env: env.clone(),
    })
}

impl Tree {
    pub(super) fn source(&self, workspace: &WorkspaceFacts, packages: &[&str]) -> Parts {
        let mut parts = Parts::default();
        parts.add("root", self.root.as_os_str().as_bytes());
        if let [name] = packages {
            let scope = Members::new(workspace, name);
            for (path, entry) in &self.entries {
                if scope.counts(&self.root.join(path)) {
                    parts.add("path", path.as_os_str().as_bytes());
                    parts.add("entry", entry);
                }
            }
        } else {
            parts.add("head", &self.head);
            for (path, change) in &self.changes {
                parts.add("changed", path.as_os_str().as_bytes());
                match change {
                    Change::File => parts.add("file", &self.entries[path][b"100644 blob ".len()..]),
                    Change::Link(target) => parts.add("link", target.as_os_str().as_bytes()),
                    Change::Deleted => parts.add("absent", []),
                }
            }
        }
        parts
    }
}

struct Members {
    roots: HashSet<PathBuf>,
    built: HashSet<PathBuf>,
}
pub(super) fn resolved(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

impl Members {
    fn new(workspace: &WorkspaceFacts, name: &str) -> Self {
        let members: BTreeMap<_, _> = workspace
            .metadata()
            .workspace_packages()
            .into_iter()
            .filter_map(|p| Some((resolved(p.manifest_path.as_std_path().parent()?), p)))
            .collect();
        let mut pending: Vec<_> = members
            .iter()
            .filter(|(_, p)| p.name.as_str() == name)
            .map(|(path, _)| path.clone())
            .collect();
        let mut built = HashSet::new();
        while let Some(path) = pending.pop() {
            if !built.insert(path.clone()) {
                continue;
            }
            if let Some(member) = members.get(&path) {
                pending.extend(
                    member
                        .dependencies
                        .iter()
                        .filter_map(|dep| dep.path.as_ref())
                        .map(|p| resolved(p.as_std_path())),
                );
            }
        }
        Self {
            roots: members.into_keys().collect(),
            built,
        }
    }

    fn counts(&self, path: &Path) -> bool {
        path.ancestors()
            .skip(1)
            .find(|p| self.roots.contains(*p))
            .is_none_or(|root| self.built.contains(root) || path == root.join("Cargo.toml"))
    }
}
