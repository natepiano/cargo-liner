/// Release metadata from one crates.io response. Kept together through fetching,
/// project storage and rendering so metadata cannot come from another release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CratesIoRelease {
    /// Latest stable version, or the newest prerelease when no stable exists.
    pub version:    String,
    /// Newer prerelease alongside the stable version, when one exists.
    pub prerelease: Option<String>,
    pub downloads:  u64,
}

impl CratesIoRelease {
    /// Use `max_stable_version` for display when it is available.
    /// Show a distinct prerelease from `max_version` beside the stable version.
    /// Use the newest version alone if the response has no stable version.
    pub(crate) fn from_versions(
        stable: Option<&str>,
        newest: Option<&str>,
        downloads: u64,
    ) -> Option<Self> {
        let (version, prerelease) = match (stable, newest) {
            (Some(stable), Some(newest)) if newest != stable && newest.contains('-') => {
                (stable.to_string(), Some(newest.to_string()))
            },
            (Some(stable), _) => (stable.to_string(), None),
            (None, Some(newest)) => (newest.to_string(), None),
            (None, None) => return None,
        };
        Some(Self {
            version,
            prerelease,
            downloads,
        })
    }
}

pub(crate) enum CratesIoVersion<'a> {
    AwaitingRelease,
    Available(&'a str),
}

/// Whether a crates.io lookup has supplied a release for this package.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum CratesIoReleaseState {
    #[default]
    Awaiting,
    Released(CratesIoRelease),
}

impl CratesIoReleaseState {
    pub(crate) fn accept(&mut self, release: CratesIoRelease) { *self = Self::Released(release); }

    pub(crate) fn version(&self) -> CratesIoVersion<'_> {
        match self {
            Self::Awaiting => CratesIoVersion::AwaitingRelease,
            Self::Released(crates_io_release) => {
                CratesIoVersion::Available(&crates_io_release.version)
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::CratesIoRelease;

    #[test]
    fn selects_version_and_prerelease() {
        for (stable, newest, expected) in [
            (
                Some("1.0.0"),
                Some("2.0.0-rc.1"),
                Some(("1.0.0", Some("2.0.0-rc.1"))),
            ),
            (Some("1.0.0"), Some("2.0.0"), Some(("1.0.0", None))),
            (Some("1.0.0"), None, Some(("1.0.0", None))),
            (None, Some("2.0.0-rc.1"), Some(("2.0.0-rc.1", None))),
            (None, None, None),
        ] {
            let release = CratesIoRelease::from_versions(stable, newest, 0);
            assert_eq!(
                release
                    .as_ref()
                    .map(|release| (release.version.as_str(), release.prerelease.as_deref())),
                expected
            );
        }
    }
}
