//! Checks exact paths in the sizes file.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use serde_json::Value;
use serde_json::json;

use super::SizesFile;
use crate::drive;
use crate::drive::Drive;
use crate::fixture;
use crate::measure;
use crate::output::DriveReport;
use crate::output::DriveState;
use crate::output::FolderSizes;
use crate::output::SizeSample;
use crate::output::UnixSeconds;
use crate::output::WalkHistory;
use crate::roots::Depth;
use crate::roots::FollowMode;

fn refusal_report(follow: FollowMode) -> serde_json::Result<Value> {
    let root = Path::new("/build");
    let mut folders = FolderSizes::unread(root);
    let at = UnixSeconds::now();
    let measured = SizeSample::indexed(4096, at);
    folders.set(root.to_path_buf(), SizeSample::indexed(32768, at));
    folders.set(root.join("a"), measured);
    for name in [
        b"x\ny".as_slice(),
        b"x y",
        b"raw-\xfe",
        b"raw-\xff",
        b"unread",
    ] {
        folders.set(root.join(OsStr::from_bytes(name)), SizeSample::Unread);
    }
    for (path, cause) in [
        (b"a: x".as_slice(), "missing from the report"),
        (b"x\ny", "refused newline name"),
        (b"raw-\xff", "refused non-UTF-8 name"),
        (b"a/deep/child", "refused below the sample depth"),
    ] {
        folders.refuse(root.join(OsStr::from_bytes(path)), cause.to_owned());
    }
    let roots = [DriveReport {
        attempt_id: 1,
        depth: Depth::Children,
        follow,
        state: DriveState::error(
            "cannot read folder /build/a: x: Permission denied",
            WalkHistory::NeverCompleted,
        ),
        folders,
    }];
    serde_json::to_value(SizesFile::new("fixture", at, &roots))
}

fn root_read_reports() -> anyhow::Result<[Value; 3]> {
    let root = fixture::tempdir()?;
    let drive = Drive::folder_with_report_path(root.path(), Path::new("/build"))?;
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o000))?;
    let reports = [
        (FollowMode::Index, Depth::Root),
        (FollowMode::Measure, Depth::Root),
        (FollowMode::Measure, Depth::Children),
    ]
    .map(|(follow, depth)| read_root(&drive, follow, depth));
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700))?;
    let [index, measure, discovery] = reports;
    Ok([index?, measure?, discovery?])
}

fn read_root(drive: &Drive, follow: FollowMode, depth: Depth) -> anyhow::Result<Value> {
    let (folders, error) = match follow {
        FollowMode::Index => drive::read_refused_root(drive, depth)?,
        FollowMode::Measure => measure::read_refused_root(drive, depth)?,
    };
    let roots = [DriveReport {
        attempt_id: 1,
        depth,
        follow,
        state: DriveState::error(error, WalkHistory::NeverCompleted),
        folders,
    }];
    Ok(serde_json::to_value(SizesFile::new(
        "fixture",
        UnixSeconds::now(),
        &roots,
    ))?)
}

#[test]
fn the_sizes_file_preserves_the_exact_paths_of_refusals() -> anyhow::Result<()> {
    let reports = [
        refusal_report(FollowMode::Index)?,
        refusal_report(FollowMode::Measure)?,
    ];
    for report in &reports {
        let root = &report["roots"][0];
        assert_eq!(root["refusals"].as_array().map(Vec::len), Some(4));
        assert!(root["refusals"].as_array().is_some_and(|entries| {
            entries
                .iter()
                .any(|entry| entry["path_bytes"] == "2f6275696c642f612f646565702f6368696c64")
        }));
        assert_eq!(
            root["folder_samples"]["2f6275696c642f7261772dfe"]["bytes"],
            0
        );
        assert_eq!(
            root["folder_samples"]["2f6275696c642f7261772dff"]["bytes"],
            0
        );
        assert!(root["folders"].get("/build/raw-\u{fffd}").is_some());
    }
    let root_reports = root_read_reports()?;
    for report in &root_reports {
        let root = &report["roots"][0];
        let refusals = &root["refusals"];
        let cause = &refusals[0]["cause"];
        assert_eq!(refusals.as_array().map(Vec::len), Some(1), "{root}");
        assert_eq!(refusals[0]["path"], "/build");
        assert_eq!(refusals[0]["path_bytes"], "2f6275696c64");
        assert_eq!(
            root["folder_samples"],
            json!({"2f6275696c64": {"bytes": 0, "measured_at": null}})
        );
        assert!(
            cause.as_str().is_some_and(|cause| root["error"]
                == format!("cannot read folder /build: {cause}")),
            "{root}"
        );
    }
    if let Some(path) = env::var_os("TONNAGE_REFUSAL_FIXTURE") {
        let fixture = json!({"folders": reports, "roots": root_reports});
        fs::write(path, serde_json::to_vec(&fixture)?)?;
    }
    Ok(())
}
