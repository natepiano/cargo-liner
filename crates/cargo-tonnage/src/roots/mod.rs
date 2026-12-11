//! Defines configured roots and their ownership boundaries.

mod layout;

use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;

pub(crate) use self::layout::LayoutError;
pub(crate) use self::layout::RootLayout;
pub(crate) use self::layout::SharedLayout;

/// How many levels below a root have their own records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "u8", into = "u8")]
pub(crate) enum Depth {
    Root,
    Children,
    Grandchildren,
}

impl Depth {
    pub(crate) fn tracks(self, path: &Path) -> bool {
        path.components().count() <= usize::from(u8::from(self))
    }

    pub(crate) fn tracks_children(self, path: &Path) -> bool {
        path.components().count() < usize::from(u8::from(self))
    }
}

impl TryFrom<u8> for Depth {
    type Error = &'static str;

    fn try_from(depth: u8) -> Result<Self, Self::Error> {
        match depth {
            0 => Ok(Self::Root),
            1 => Ok(Self::Children),
            2 => Ok(Self::Grandchildren),
            _ => Err("depth must be 0, 1 or 2"),
        }
    }
}

impl From<Depth> for u8 {
    fn from(depth: Depth) -> Self {
        match depth {
            Depth::Root => 0,
            Depth::Children => 1,
            Depth::Grandchildren => 2,
        }
    }
}

/// How the service keeps a root's folder sizes current.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum FollowMode {
    Index,
    Measure,
}

/// The settings of one root.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RootConfig {
    pub(crate) path:   PathBuf,
    pub(crate) depth:  Depth,
    pub(crate) follow: FollowMode,
}

/// The path has no parent components that bypass a root boundary.
pub(crate) fn absolute_root(path: &Path) -> bool {
    path.is_absolute() && !path.components().any(|part| part == Component::ParentDir)
}

/// Append a relative path without changing the base when the suffix is empty.
pub(crate) fn join_relative(base: &Path, suffix: &Path) -> PathBuf {
    if suffix.as_os_str().is_empty() {
        base.to_path_buf()
    } else {
        base.join(suffix)
    }
}
