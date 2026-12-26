//! The private folders of a measurement.

use std::env;
use std::fs;
use std::fs::DirBuilder;
use std::io;
use std::io::ErrorKind;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use std::path::PathBuf;
use std::process;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::Ordering;

use super::constants::RUNTIME_PARENT;
use super::peers::Folders;
use crate::constants::PRIVATE_FOLDER_MODE;
use crate::constants::PROGRAM;
use crate::stream;

/// The number of the next `PrivateFolder` of this process.
static NEXT_NUMBER: AtomicU32 = AtomicU32::new(0);

/// A folder that this process made. The drop removes it with its files. A value exists only after
/// the folder was made, so the drop never removes a folder that existed before.
struct PrivateFolder {
    path: PathBuf,
}

impl PrivateFolder {
    /// Makes a folder for this user only below `parent`. A name that exists is not used.
    fn create(parent: &Path) -> io::Result<Self> {
        loop {
            let path = parent.join(Self::name(NEXT_NUMBER.fetch_add(1, Ordering::Relaxed)));
            match DirBuilder::new().mode(PRIVATE_FOLDER_MODE).create(&path) {
                // A process that stopped early can have left the folder.
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {},
                result => return result.map(|()| Self { path }),
            }
        }
    }

    fn name(number: u32) -> String { format!("courier-{}-{number}", process::id()) }
}

impl Drop for PrivateFolder {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.path); }
}

/// The folder of all runs with the copy of the program that they measure. The drop removes it.
pub(super) struct Workspace {
    /// The executable of this process. The helper processes run it.
    pub(super) helper:  PathBuf,
    /// The copy, which only the measured commands run. So the helpers share no memory page with
    /// them, and no page of it is in use between two commands.
    pub(super) program: PathBuf,
    folder:             PrivateFolder,
}

impl Workspace {
    /// Makes a new folder below `out`, and `out` too when it is absent.
    pub(super) fn create(out: &Path) -> io::Result<Self> {
        let helper = env::current_exe()?;
        stream::create_folder(out, out)?;
        let folder = PrivateFolder::create(out)?;
        let program = folder.path.join(PROGRAM);
        fs::copy(&helper, &program)?;
        Ok(Self {
            helper,
            program,
            folder,
        })
    }

    /// Makes two empty folders that no other machine has.
    pub(super) fn run_folders(&self) -> io::Result<RunFolders> {
        RunFolders::create(&self.folder.path, Path::new(RUNTIME_PARENT))
    }
}

/// The two folders of one machine. The drop removes them.
pub(super) struct RunFolders {
    root:    PrivateFolder,
    runtime: PrivateFolder,
}

impl RunFolders {
    /// When the second folder cannot be made, the first one is removed.
    fn create(root_parent: &Path, runtime_parent: &Path) -> io::Result<Self> {
        let runtime = PrivateFolder::create(runtime_parent)?;
        let root = PrivateFolder::create(root_parent)?;
        Ok(Self { root, runtime })
    }

    /// The folder with each file of the machine.
    pub(super) fn root(&self) -> &Path { &self.root.path }

    /// The paths of both folders.
    pub(super) fn paths(&self) -> Folders {
        Folders {
            root:    self.root.path.clone(),
            runtime: self.runtime.path.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;
    use std::io::ErrorKind;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::Ordering;

    use tempfile::TempDir;

    use super::NEXT_NUMBER;
    use super::PRIVATE_FOLDER_MODE;
    use super::PrivateFolder;
    use super::RunFolders;
    use super::Workspace;

    const KNOWN: &str = "known";

    #[test]
    fn the_drop_removes_only_the_folders_that_this_process_made() -> io::Result<()> {
        let out = TempDir::new()?;
        // The next names of this process exist too, so the creation must go past them.
        let next = NEXT_NUMBER.load(Ordering::Relaxed);
        let mut existing: Vec<_> = (next..next + 4).map(PrivateFolder::name).collect();
        existing.push("work".to_owned());
        for name in &existing {
            let folder = out.path().join(name);
            fs::create_dir(&folder)?;
            fs::write(folder.join(KNOWN), name)?;
        }

        let workspace = Workspace::create(out.path())?;
        let folders = workspace.run_folders()?;
        let created = [
            workspace.folder.path.clone(),
            folders.root.path.clone(),
            folders.runtime.path.clone(),
        ];
        for folder in &created {
            let mode = fs::metadata(folder)?.permissions().mode() & 0o777;
            assert_eq!(mode, PRIVATE_FOLDER_MODE, "{}", folder.display());
        }
        drop(folders);
        drop(workspace);

        assert!(!created.iter().any(|folder| folder.exists()), "{created:?}");
        assert_eq!(fs::read_dir(out.path())?.count(), existing.len());
        for name in &existing {
            assert_eq!(
                fs::read_to_string(out.path().join(name).join(KNOWN))?,
                *name
            );
        }
        Ok(())
    }

    #[test]
    fn a_failed_second_folder_removes_only_the_first_one() -> io::Result<()> {
        let parent = TempDir::new()?;
        fs::write(parent.path().join(KNOWN), "")?;
        let absent = parent.path().join("absent");
        let result = RunFolders::create(&absent, parent.path()).map(drop);
        assert_eq!(
            result.map_err(|error| error.kind()),
            Err(ErrorKind::NotFound)
        );
        let left: Vec<_> = fs::read_dir(parent.path())?
            .map(|entry| Ok(entry?.file_name()))
            .collect::<io::Result<_>>()?;
        assert_eq!(left, [KNOWN]);
        Ok(())
    }
}
