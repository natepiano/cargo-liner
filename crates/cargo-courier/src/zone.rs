//! The time zone of the times that a person reads.

use std::fs::File;
use std::io::ErrorKind;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

use jiff::Error;
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;

use crate::constants::ZONE_FILE_BYTES;
use crate::constants::ZONE_RULE_LABELS;
use crate::constants::ZONE_TIME_FORMAT;
use crate::constants::ZONE_TRANSITION_BYTES;
use crate::support::limited_read;
use crate::support::limited_read::ReadError;
use crate::support::regular_file;

/// A time zone with the rules of its zone file. Each label is a text that one line can show.
#[derive(Debug)]
pub(crate) struct Zone(TimeZone);

fn instant(millis: u64) -> Timestamp {
    i64::try_from(millis)
        .ok()
        .and_then(|n| Timestamp::from_millisecond(n).ok())
        .unwrap_or(Timestamp::MAX)
}

impl Zone {
    #[cfg(test)]
    pub(crate) const UTC: Self = Self(TimeZone::UTC);

    /// Reads the zone file `name` in the first of `folders` where it opens.
    pub(crate) fn read(name: &str, folders: &[PathBuf]) -> Result<Self, ZoneError> {
        let inside_folder = Path::new(name)
            .components()
            .all(|component| matches!(component, Component::Normal(_)));
        if name.is_empty() || !inside_folder {
            return Err(ZoneError::Name(name.to_owned()));
        }
        let unusable = |reason| ZoneError::Unusable {
            name: name.to_owned(),
            reason,
        };
        let mut closed = None;
        for folder in folders {
            let path = folder.join(name);
            match regular_file::open(&path) {
                Ok(file) => return Self::from_file(name, &path, file).map_err(unusable),
                Err(error)
                    if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {},
                Err(error) => closed = closed.or(Some(error)),
            }
        }
        Err(closed.map_or_else(
            || ZoneError::Absent(name.to_owned()),
            |error| unusable(ReadError::from(error).into()),
        ))
    }

    fn from_file(name: &str, path: &Path, file: File) -> Result<Self, ZoneFileError> {
        let bytes = limited_read::file(path, file, ZONE_FILE_BYTES)?;
        let zone = TimeZone::tzif(name, &bytes).map_err(ZoneFileError::Damaged)?;
        // This number of steps reaches each transition of the file and each label of its rule.
        let steps = bytes.len() / ZONE_TRANSITION_BYTES + ZONE_RULE_LABELS;
        let first = zone.to_offset_info(Timestamp::MIN);
        if is_label(first.abbreviation())
            && zone
                .following(Timestamp::MIN)
                .take(steps)
                .all(|transition| is_label(transition.abbreviation()))
        {
            Ok(Self(zone))
        } else {
            Err(ZoneFileError::Label)
        }
    }

    /// The text `YYYY-MM-DD HH:MM <zone label>` of `time` in this zone.
    pub(crate) fn minute(&self, time: Timestamp) -> String { self.text(time, ZONE_TIME_FORMAT) }

    pub(crate) fn date(&self, millis: u64) -> Date {
        instant(millis).to_zoned(self.0.clone()).date()
    }

    pub(crate) fn due(&self, millis: u64) -> String { self.minute(instant(millis)) }

    pub(crate) fn today(&self) -> String {
        jiff::Timestamp::now()
            .to_zoned(self.0.clone())
            .date()
            .to_string()
    }
    fn text(&self, time: Timestamp, format: &str) -> String {
        let offset_info = self.0.to_offset_info(time);
        let local = offset_info.offset().to_datetime(time);
        format!("{} {}", local.strftime(format), offset_info.abbreviation())
    }
}

/// Why a zone name gives no zone.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ZoneError {
    #[error("`{0}` is not the name of a time zone")]
    Name(String),
    #[error("no folder has the file of the zone `{0}`")]
    Absent(String),
    #[error("the file of the zone `{name}` cannot be used: {reason}")]
    Unusable {
        name:   String,
        reason: ZoneFileError,
    },
}

/// Why a zone file gives no zone.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ZoneFileError {
    #[error(transparent)]
    Read(#[from] ReadError),
    #[error("the file is not a zone file")]
    Damaged(#[source] Error),
    #[error("a zone label is empty or has a character that is not visible ASCII")]
    Label,
}

fn is_label(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_graphic())
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
pub(crate) mod tests {
    use std::fs;

    use jiff::Timestamp;
    use tempfile::TempDir;

    use super::Zone;
    use super::ZoneError;
    use super::ZoneFileError;
    use crate::constants::ZONE_FILE_BYTES;

    const FEBRUARY: &str = "2026-02-01T00:00:00Z";
    const MARCH: &str = "2026-03-01T00:00:00Z";

    /// The bytes of a zone file with the offset of 7 hours and the label `+07` at each time.
    pub(crate) fn fixed_zone_file() -> Vec<u8> { zone_file(&[(25_200, "+07")], &[], "<+07>-7") }

    /// The bytes of a zone file. The first of `periods` ends at the first of `transitions`, and
    /// each later one starts at the next. `rule` is for each time after them.
    fn zone_file(periods: &[(i32, &str)], transitions: &[&str], rule: &str) -> Vec<u8> {
        [
            block(periods, &[]),
            block(periods, transitions),
            format!("\n{rule}\n").into_bytes(),
        ]
        .concat()
    }

    fn block(periods: &[(i32, &str)], transitions: &[&str]) -> Vec<u8> {
        let labels: Vec<_> = periods
            .iter()
            .map(|(_, label)| format!("{label}\0"))
            .collect();
        let mut block = b"TZif2".to_vec();
        block.extend([0; 15]);
        for count in [
            0,
            0,
            0,
            transitions.len(),
            periods.len(),
            labels.concat().len(),
        ] {
            block.extend(u32::try_from(count).unwrap().to_be_bytes());
        }
        for time in transitions {
            let time: Timestamp = time.parse().unwrap();
            block.extend(time.as_second().to_be_bytes());
        }
        block.extend((1..).take(transitions.len()));
        let mut label_start = 0;
        for ((offset, _), label) in periods.iter().zip(&labels) {
            block.extend(offset.to_be_bytes());
            block.extend([0, label_start]);
            label_start += u8::try_from(label.len()).unwrap();
        }
        block.extend(labels.concat().into_bytes());
        block
    }

    fn minute(zone: &Zone, time: &str) -> String { zone.minute(time.parse().unwrap()) }

    fn read(folder: &TempDir, name: &str) -> Result<Zone, ZoneError> {
        Zone::read(name, &[folder.path().to_owned()])
    }

    #[test]
    fn a_time_has_the_offset_and_the_label_of_its_zone() {
        let folder = TempDir::new().unwrap();
        fs::create_dir(folder.path().join("Area")).unwrap();
        for (name, bytes) in [
            ("Area/Fixed", fixed_zone_file()),
            (
                "Area/Summer",
                zone_file(&[(-18_000, "EST")], &[], "EST5EDT,M3.2.0,M11.1.0"),
            ),
            ("Area/Far", zone_file(&[(88_200, "FAR")], &[], "FAR-24:30")),
            (
                "Area/Table",
                zone_file(
                    &[(0, "AAA"), (3_600, "BBB"), (7_200, "CCC")],
                    &[FEBRUARY, MARCH],
                    "",
                ),
            ),
        ] {
            fs::write(folder.path().join(name), bytes).unwrap();
        }
        let fixed = read(&folder, "Area/Fixed").unwrap();
        let summer = read(&folder, "Area/Summer").unwrap();
        let far = read(&folder, "Area/Far").unwrap();
        let table = read(&folder, "Area/Table").unwrap();
        for (zone, time, text) in [
            (&fixed, "2026-02-03T17:05:59Z", "2026-02-04 00:05 +07"),
            (&fixed, "9999-12-30T22:00:00Z", "9999-12-31 05:00 +07"),
            (&summer, "2026-01-01T04:59:00Z", "2025-12-31 23:59 EST"),
            (&summer, "2026-07-01T00:00:00Z", "2026-06-30 20:00 EDT"),
            (&far, "2026-07-01T00:00:00Z", "2026-07-02 00:30 FAR"),
            // The file has no rule, so its table gives each label.
            (&table, "2026-01-31T23:59:00Z", "2026-01-31 23:59 AAA"),
            (&table, FEBRUARY, "2026-02-01 01:00 BBB"),
            (&table, "2027-01-01T00:00:00Z", "2027-01-01 02:00 CCC"),
            (&Zone::UTC, "2026-07-01T00:00:00Z", "2026-07-01 00:00 UTC"),
        ] {
            assert_eq!(minute(zone, time), text);
        }
    }

    #[test]
    fn the_first_folder_that_has_the_file_gives_the_zone() {
        let [first, second] = [TempDir::new().unwrap(), TempDir::new().unwrap()];
        let folders = [first.path().to_owned(), second.path().to_owned()];
        let time = "2026-02-03T04:05:00Z";
        fs::write(
            second.path().join("Zone"),
            zone_file(&[(3_600, "BBB")], &[], "BBB-1"),
        )
        .unwrap();
        assert_eq!(
            minute(&Zone::read("Zone", &folders).unwrap(), time),
            "2026-02-03 05:05 BBB"
        );
        fs::write(
            first.path().join("Zone"),
            zone_file(&[(7_200, "AAA")], &[], "AAA-2"),
        )
        .unwrap();
        assert_eq!(
            minute(&Zone::read("Zone", &folders).unwrap(), time),
            "2026-02-03 06:05 AAA"
        );
    }

    #[test]
    fn a_folder_where_the_file_does_not_open_does_not_end_the_search() {
        let [first, second] = [TempDir::new().unwrap(), TempDir::new().unwrap()];
        let file = first.path().join("file");
        fs::write(&file, "").unwrap();
        fs::create_dir(first.path().join("Zone")).unwrap();
        fs::write(second.path().join("Zone"), fixed_zone_file()).unwrap();
        for unusable in [file, first.path().to_owned()] {
            let folders = [unusable, second.path().to_owned()];
            assert_eq!(
                minute(
                    &Zone::read("Zone", &folders).unwrap(),
                    "2026-02-03T17:05:59Z"
                ),
                "2026-02-04 00:05 +07"
            );
        }
    }

    #[test]
    fn a_name_without_a_usable_file_gives_no_zone() {
        let folder = TempDir::new().unwrap();
        fs::write(folder.path().join("text"), "not a zone").unwrap();
        let mut large = zone_file(&[(0, "UTC")], &[], "UTC0");
        large.resize(ZONE_FILE_BYTES + 1, 0);
        fs::write(folder.path().join("large"), large).unwrap();
        let path = folder.path().join("folder");
        fs::create_dir(&path).unwrap();
        let open_error = format!(
            "the file of the zone `folder` cannot be used: cannot open {}: the path is not a regular file",
            path.display()
        );
        for (name, error) in [
            ("", "`` is not the name of a time zone"),
            (
                "/etc/passwd",
                "`/etc/passwd` is not the name of a time zone",
            ),
            ("a/../b", "`a/../b` is not the name of a time zone"),
            ("Other", "no folder has the file of the zone `Other`"),
            (
                "text",
                "the file of the zone `text` cannot be used: the file is not a zone file",
            ),
            (
                "large",
                "the file of the zone `large` cannot be used: the input is larger than its limit",
            ),
            ("folder", open_error.as_str()),
        ] {
            assert_eq!(read(&folder, name).unwrap_err().to_string(), error);
        }
    }

    #[test]
    fn a_label_that_one_line_cannot_show_makes_the_file_unusable() {
        let folder = TempDir::new().unwrap();
        for (name, bytes) in [
            ("empty", zone_file(&[(0, "")], &[], "")),
            ("first", zone_file(&[(0, "A\nB")], &[], "")),
            (
                "last",
                zone_file(
                    &[(0, "AAA"), (0, "BBB"), (0, "C\u{1b}C")],
                    &[FEBRUARY, MARCH],
                    "",
                ),
            ),
        ] {
            fs::write(folder.path().join(name), bytes).unwrap();
            assert!(
                matches!(
                    read(&folder, name),
                    Err(ZoneError::Unusable {
                        reason: ZoneFileError::Label,
                        ..
                    })
                ),
                "{name}"
            );
        }
    }
}
