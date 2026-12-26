use std::collections::BTreeMap;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Output;
use std::process::Stdio;

use super::Environment;
use super::error::ReadError;
use super::hash::Parts;
use super::session::SessionFolders;
use crate::call::Package;
use crate::constants::FLAG_CACHED;
use crate::constants::FLAG_DIRECTORY;
use crate::constants::FLAG_EXCLUDE_STANDARD;
use crate::constants::FLAG_FULL_TREE;
use crate::constants::FLAG_GET;
use crate::constants::FLAG_GIT_PATH;
use crate::constants::FLAG_IGNORED;
use crate::constants::FLAG_NO_FILTERS;
use crate::constants::FLAG_NO_OPTIONAL_LOCKS;
use crate::constants::FLAG_NO_RENAMES;
use crate::constants::FLAG_NUL_ENDED;
use crate::constants::FLAG_NULL;
use crate::constants::FLAG_OTHERS;
use crate::constants::FLAG_PATH;
use crate::constants::FLAG_PATH_FORMAT_ABSOLUTE;
use crate::constants::FLAG_PORCELAIN;
use crate::constants::FLAG_QUIET;
use crate::constants::FLAG_RECURSIVE;
use crate::constants::FLAG_SHOW_TOPLEVEL;
use crate::constants::FLAG_STDIN;
use crate::constants::FLAG_UNTRACKED_FILES_ALL;
use crate::constants::GIT;
use crate::workspace::UnknownPackage;
use crate::workspace::WorkspaceFacts;

#[derive(Debug)]
pub(super) struct Tree {
    pub(super) root:    PathBuf,
    head:               Vec<u8>,
    pub(super) entries: BTreeMap<PathBuf, Vec<u8>>,
    changes:            BTreeMap<PathBuf, Change>,
    pub(super) env:     Environment,
}

#[derive(Debug)]
enum Change {
    File,
    Link(PathBuf),
    Deleted,
}

pub(super) struct Git<'a> {
    pub(super) folder: &'a Path,
    pub(super) env:    &'a Environment,
}

impl Git<'_> {
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(GIT);
        command
            .current_dir(self.folder)
            .env_clear()
            .envs(self.env)
            .arg(FLAG_NO_OPTIONAL_LOCKS)
            .args(args);
        command
    }

    fn run(&self, args: &[&str]) -> Result<Vec<u8>, ReadError> {
        checked(self.command(args).output()?)
    }

    fn optional(&self, args: &[&str]) -> Result<Vec<u8>, ReadError> {
        let output = self.command(args).output()?;
        if output.status.code() == Some(1) {
            Ok(Vec::new())
        } else {
            checked(output)
        }
    }

    pub(super) fn ignored(&self) -> Result<Vec<u8>, ReadError> {
        self.run(&[
            "ls-files",
            FLAG_NUL_ENDED,
            FLAG_OTHERS,
            FLAG_IGNORED,
            FLAG_DIRECTORY,
            FLAG_EXCLUDE_STANDARD,
        ])
    }

    pub(super) fn tracked(&self) -> Result<Vec<u8>, ReadError> {
        self.run(&["ls-files", FLAG_NUL_ENDED, FLAG_CACHED])
    }

    pub(super) fn control_paths(&self) -> Result<Vec<u8>, ReadError> {
        let mut command = self.command(&["rev-parse", FLAG_PATH_FORMAT_ABSOLUTE]);
        for name in [
            "HEAD",
            "index",
            "packed-refs",
            "info/exclude",
            "config",
            "config.worktree",
        ] {
            command.args([FLAG_GIT_PATH, name]);
        }
        let branch = self.optional(&["symbolic-ref", FLAG_QUIET, "HEAD"])?;
        if !branch.is_empty() {
            command
                .arg(FLAG_GIT_PATH)
                .arg(OsStr::from_bytes(branch.trim_ascii()));
        }
        checked(command.output()?)
    }

    pub(super) fn exclude_paths(&self) -> Result<Vec<PathBuf>, ReadError> {
        let configured = self.optional(&[
            "config",
            FLAG_NULL,
            FLAG_PATH,
            FLAG_GET,
            "core.excludesFile",
        ])?;
        let excludes = if configured.is_empty() {
            let config =
                if let Some(path) = self.env.get("XDG_CONFIG_HOME").filter(|s| !s.is_empty()) {
                    PathBuf::from(path)
                } else if let Some(home) = self.env.get("HOME").filter(|s| !s.is_empty()) {
                    Path::new(home).join(".config")
                } else {
                    return Ok(Vec::new());
                };
            self.folder.join(config).join("git/ignore")
        } else {
            self.folder.join(OsStr::from_bytes(
                configured.strip_suffix(&[0]).unwrap_or(&configured),
            ))
        };
        Ok(vec![exclude_target(&excludes), excludes])
    }

    fn link_id(&self, target: &Path) -> Result<Vec<u8>, ReadError> {
        let mut child = self
            .command(&["hash-object", FLAG_STDIN])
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
        excluded: &[PathBuf],
        entries: &mut BTreeMap<PathBuf, Vec<u8>>,
    ) -> Result<BTreeMap<PathBuf, Change>, ReadError> {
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
                self.command(&["hash-object", FLAG_NO_FILTERS, "--"])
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

pub(super) fn read(
    folder: &Path,
    env: &Environment,
    folders: &SessionFolders,
) -> Result<Tree, ReadError> {
    read_root(root_path(folder, env)?, env, folders)
}

pub(super) fn root_path(folder: &Path, env: &Environment) -> Result<PathBuf, ReadError> {
    let top = Git { folder, env }.run(&["rev-parse", FLAG_SHOW_TOPLEVEL])?;
    Ok(PathBuf::from(OsStr::from_bytes(
        top.strip_suffix(b"\n").unwrap_or(&top),
    )))
}

pub(super) fn read_root(
    root: PathBuf,
    env: &Environment,
    folders: &SessionFolders,
) -> Result<Tree, ReadError> {
    let git = Git { folder: &root, env };
    let status = git.run(&[
        "status",
        FLAG_PORCELAIN,
        FLAG_NUL_ENDED,
        FLAG_UNTRACKED_FILES_ALL,
        FLAG_NO_RENAMES,
    ])?;
    let head = git.run(&["rev-parse", "HEAD^{tree}"])?;
    let listing = git.run(&[
        "ls-tree",
        FLAG_RECURSIVE,
        FLAG_NUL_ENDED,
        FLAG_FULL_TREE,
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
    let excluded = folders.excluded(&root);
    if !excluded.is_empty() {
        entries.retain(|path, _| !excluded.iter().any(|dir| root.join(path).starts_with(dir)));
    }
    let changes = git.changes(&status, &excluded, &mut entries)?;
    Ok(Tree {
        root,
        head,
        entries,
        changes,
        env: env.clone(),
    })
}

impl Tree {
    pub(super) fn source(&self, scope: &WatchScope) -> Parts {
        let mut parts = Parts::default();
        parts.add("root", self.root.as_os_str().as_bytes());
        if matches!(scope.selection, Selection::Package(_)) {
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

#[derive(Debug)]
pub(super) struct WatchScope {
    roots:      HashSet<PathBuf>,
    selection:  Selection,
    cargo_root: PathBuf,
}

#[derive(Debug)]
enum Selection {
    Workspace,
    Package(HashSet<PathBuf>),
}

impl SessionFolders {
    pub(super) fn excluded(&self, root: &Path) -> Vec<PathBuf> {
        self.named
            .iter()
            .map(|p| resolved(p))
            .filter(|p| p != root && p.starts_with(root))
            .collect()
    }
}
pub(super) fn resolved(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

// An exclude file can first appear at the target of a dangling link.
fn exclude_target(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    resolve_links(path, &mut result, &mut HashSet::new());
    result
}

fn resolve_links(path: &Path, result: &mut PathBuf, links: &mut HashSet<PathBuf>) {
    for part in path.components() {
        if part == Component::ParentDir {
            result.pop();
            continue;
        }
        result.push(part);
        if let Ok(target) = fs::read_link(result.as_path()) {
            let link = result.clone();
            if links.insert(link.clone()) {
                result.pop();
                resolve_links(&target, result, links);
                links.remove(&link);
            }
        }
    }
}

impl WatchScope {
    pub(super) fn new(
        workspace: &WorkspaceFacts,
        packages: &[&Package],
    ) -> Result<Self, UnknownPackage> {
        let members: BTreeMap<_, _> = workspace
            .metadata()
            .workspace_packages()
            .into_iter()
            .filter_map(|p| Some((resolved(p.manifest_path.as_std_path().parent()?), p)))
            .collect();
        let cargo_root = resolved(workspace.metadata().workspace_root.as_std_path());
        let [package] = packages else {
            for package in packages {
                workspace.member(package)?;
            }
            return Ok(Self {
                cargo_root,
                roots: members.into_keys().collect(),
                selection: Selection::Workspace,
            });
        };
        let member = workspace.member(package)?;
        let mut pending: Vec<_> = members
            .iter()
            .filter(|(_, package)| package.name == member.name)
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
        Ok(Self {
            roots: members.into_keys().collect(),
            selection: Selection::Package(built),
            cargo_root,
        })
    }

    fn owners<'a>(&'a self, path: &'a Path) -> impl Iterator<Item = &'a Path> {
        path.ancestors().skip(1).filter(|p| self.roots.contains(*p))
    }

    fn counts(&self, path: &Path) -> bool {
        match &self.selection {
            Selection::Workspace => true,
            Selection::Package(built) => self
                .owners(path)
                .next()
                .is_none_or(|root| built.contains(root) || path == root.join("Cargo.toml")),
        }
    }

    pub(super) fn watched(&self, path: &Path) -> bool {
        let cargo = path.strip_prefix(&self.cargo_root).is_ok_and(|relative| {
            matches!(
                relative.to_str(),
                Some("Cargo.toml" | "Cargo.lock" | "rust-toolchain" | "rust-toolchain.toml")
            ) || relative.starts_with(".cargo") && relative != Path::new(".cargo")
        });
        self.counts(path) && (cargo || self.owners(path).next().is_some())
    }
}
