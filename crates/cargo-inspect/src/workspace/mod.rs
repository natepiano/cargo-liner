#[cfg(test)]
mod dev_shell;
mod error;
mod facts;
mod manifest;
mod metadata;
mod root;
#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use dev_shell::environment;
#[cfg(test)]
pub(crate) use error::UnknownPackage;
pub(crate) use error::WorkspaceError;
pub(crate) use facts::WorkspaceFacts;
#[cfg(test)]
pub(crate) use manifest::DevTable;
pub(crate) use manifest::DevUse;
#[cfg(test)]
pub(crate) use manifest::Platform;
pub(crate) use root::OpenedWorkspace;
pub(crate) use root::open;
