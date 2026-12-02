use std::time::SystemTime;

use serde::Serialize;

use super::DriveReport;
use crate::constants::SIZES_FILE_VERSION;

/// The sizes file.
#[derive(Serialize)]
pub(super) struct SizesFile<'a> {
    version:    u32,
    host:       &'a str,
    updated_at: UnixSeconds,
    keep_bytes: u64,
    drives:     &'a [DriveReport],
}

impl<'a> SizesFile<'a> {
    pub(super) const fn new(
        host: &'a str,
        updated_at: UnixSeconds,
        keep_bytes: u64,
        drives: &'a [DriveReport],
    ) -> Self {
        Self {
            version: SIZES_FILE_VERSION,
            host,
            updated_at,
            keep_bytes,
            drives,
        }
    }
}

/// A time as whole seconds since 1970-01-01 UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub(crate) struct UnixSeconds(u64);

impl UnixSeconds {
    pub(crate) fn now() -> Self {
        Self(
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |since| since.as_secs()),
        )
    }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::path::PathBuf;

    use super::SizesFile;
    use super::UnixSeconds;
    use crate::output::DriveReport;
    use crate::output::DriveState;
    use crate::output::FolderSizes;
    use crate::output::WalkHistory;

    fn report(state: DriveState) -> DriveReport {
        let mount = PathBuf::from("/build");
        let folders = vec![(mount.clone(), 3_100), (mount.join("hana"), 900)];
        DriveReport {
            state,
            folders: FolderSizes::from_tree(&mount, folders).expect("the mount is first"),
        }
    }

    fn json(state: DriveState) -> String {
        let drives = [report(state)];
        let file = SizesFile::new("natedev", UnixSeconds(1_796_170_000), 256, &drives);
        serde_json::to_string(&file).expect("the file is written")
    }

    fn expected(drive: &str) -> String {
        format!(
            concat!(
                r#"{{"version":1,"host":"natedev","updated_at":1796170000,"keep_bytes":256,"#,
                r#""drives":[{{"mount":"/build",{}"#,
                r#","folders":{{"/build":3100,"/build/hana":900}}}}]}}"#,
            ),
            drive
        )
    }

    #[test]
    fn each_state_has_the_fields_of_the_contract() {
        assert_eq!(
            json(DriveState::FirstWalk),
            expected(r#""state":"walking","walked_at":null,"error":null"#)
        );
        assert_eq!(
            json(DriveState::Rewalking(UnixSeconds(1_796_169_000))),
            expected(r#""state":"walking","walked_at":1796169000,"error":null"#)
        );
        assert_eq!(
            json(DriveState::Ready(UnixSeconds(1_796_169_000))),
            expected(r#""state":"ready","walked_at":1796169000,"error":null"#)
        );
        assert_eq!(
            json(DriveState::Error {
                message: "no rights".to_owned(),
                history: WalkHistory::LastCompleted(UnixSeconds(1_796_169_000)),
            }),
            expected(r#""state":"error","walked_at":1796169000,"error":"no rights""#)
        );
    }
}
