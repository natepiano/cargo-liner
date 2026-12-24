use std::time::SystemTime;

use serde::Serialize;

use super::DriveReport;
use crate::constants::SIZES_FILE_VERSION;

#[cfg(test)]
#[path = "../../tests/follow/refusal_report.rs"]
mod refusal_report;

/// The sizes file.
#[derive(Serialize)]
pub(super) struct SizesFile<'a> {
    version:    u32,
    host:       &'a str,
    updated_at: UnixSeconds,
    roots:      &'a [DriveReport],
}

impl<'a> SizesFile<'a> {
    pub(super) const fn new(
        host: &'a str,
        updated_at: UnixSeconds,
        roots: &'a [DriveReport],
    ) -> Self {
        Self {
            version: SIZES_FILE_VERSION,
            host,
            updated_at,
            roots,
        }
    }
}

/// A time as whole seconds since 1970-01-01 UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub(crate) struct UnixSeconds(u64);

impl UnixSeconds {
    pub(crate) fn now() -> Self { Self::from(SystemTime::now()) }
}

impl From<SystemTime> for UnixSeconds {
    fn from(time: SystemTime) -> Self {
        Self(
            time.duration_since(SystemTime::UNIX_EPOCH)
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
    use crate::output::SizeSample;
    use crate::output::WalkHistory;
    use crate::roots::Depth;
    use crate::roots::FollowMode;

    fn report(state: DriveState) -> DriveReport {
        let mount = PathBuf::from("/build");
        let mut folders = FolderSizes::unread(&mount);
        let measured_at = UnixSeconds(1_796_169_500);
        folders.set(mount.join("hana"), SizeSample::indexed(900, measured_at));
        folders.set(mount, SizeSample::indexed(3_100, measured_at));
        DriveReport {
            attempt_id: 1,
            depth: Depth::Children,
            follow: FollowMode::Index,
            state,
            folders,
        }
    }

    fn json(state: DriveState) -> String {
        let drives = [report(state)];
        let file = SizesFile::new("natedev", UnixSeconds(1_796_170_000), &drives);
        serde_json::to_string(&file).expect("the file is written")
    }

    fn expected(drive: &str) -> String {
        format!(
            concat!(
                r#"{{"version":2,"host":"natedev","updated_at":1796170000,"#,
                r#""roots":[{{"path":"/build","depth":1,"follow":"index",{}"#,
                r#","folders":{{"/build":{{"bytes":3100,"measured_at":1796169500}},"#,
                r#""/build/hana":{{"bytes":900,"measured_at":1796169500}}}},"#,
                r#""folder_samples":{{"2f6275696c64":{{"bytes":3100,"measured_at":1796169500}},"#,
                r#""2f6275696c642f68616e61":{{"bytes":900,"measured_at":1796169500}}}},"#,
                r#""refusals":[],"attempt_id":1}}]}}"#,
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
