use std::path::PathBuf;

use super::Environment;

pub(super) struct SessionVariables<'a> {
    pub(super) results:  &'a [&'a str],
    pub(super) activity: &'a str,
}

#[derive(Debug, Clone, Default)]
pub(super) struct SessionFolders {
    pub(super) results:  Folder,
    pub(super) activity: Folder,
    pub(super) named:    Vec<PathBuf>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) enum Folder {
    #[default]
    Absent,
    Path(PathBuf),
}
impl SessionVariables<'_> {
    pub(super) fn read(&self, env: &Environment) -> SessionFolders {
        let get = |name: &str| env.get(name).filter(|s| !s.is_empty()).map(PathBuf::from);
        let mut named: Vec<_> = self.results.iter().filter_map(|name| get(name)).collect();
        let results = named.first().cloned().map_or(Folder::Absent, Folder::Path);
        let activity = get(self.activity).map_or(Folder::Absent, |path| {
            if !named.contains(&path) {
                named.push(path.clone());
            }
            Folder::Path(path)
        });
        SessionFolders {
            results,
            activity,
            named,
        }
    }
}
