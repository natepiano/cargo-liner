//! The files of a folder, for a test that no file changes.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::time::SystemTime;

/// The content and the time of the last change of each file and folder below a folder. The content
/// of a folder is empty.
pub(crate) type Tree = BTreeMap<PathBuf, (Vec<u8>, SystemTime)>;

/// Each file and folder below `folder`.
pub(crate) fn below(folder: &Path) -> io::Result<Tree> {
    let mut tree = Tree::new();
    add_entries(folder, &mut tree)?;
    Ok(tree)
}

fn add_entries(folder: &Path, tree: &mut Tree) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        let metadata = path.symlink_metadata()?;
        let content = if metadata.is_dir() {
            add_entries(&path, tree)?;
            Vec::new()
        } else if metadata.is_file() {
            fs::read(&path)?
        } else {
            continue;
        };
        tree.insert(path, (content, metadata.modified()?));
    }
    Ok(())
}
