//! The time zone of the times that a person reads.

use std::fs::File;
use std::io::ErrorKind;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

use chrono::DateTime;
use chrono::FixedOffset;
use chrono::Utc;
use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::constants::ZONE_FILE_BYTES;
use crate::constants::ZONE_TIME_FORMAT;
use crate::limited_read::LimitedRead;

/// A time zone with the rules of its zone file.
#[derive(Debug)]
pub(crate) struct Zone(TimeZone);

/// Why a zone name gives no zone.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum ZoneError {
    #[error("`{0}` is not the name of a time zone")]
    Name(String),
    #[error("no folder has the file of the zone `{0}`")]
    Absent(String),
    #[error("the file of the zone `{0}` cannot be used")]
    Unusable(String),
}

impl Zone {
    pub(crate) const UTC: Self = Self(TimeZone::UTC);

    /// Reads the zone file `name` in the first of `folders` that has it.
    pub(crate) fn read(name: &str, folders: &[PathBuf]) -> Result<Self, ZoneError> {
        let inside_folder = Path::new(name)
            .components()
            .all(|component| matches!(component, Component::Normal(_)));
        if name.is_empty() || !inside_folder {
            return Err(ZoneError::Name(name.to_owned()));
        }
        for folder in folders {
            let file = match File::open(folder.join(name)) {
                Ok(file) => file,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(_) => return Err(ZoneError::Unusable(name.to_owned())),
            };
            return match LimitedRead::read(file, ZONE_FILE_BYTES) {
                Ok(LimitedRead::Complete(bytes)) => TimeZone::tzif(name, &bytes).ok().map(Self),
                Ok(LimitedRead::TooLarge) | Err(_) => None,
            }
            .ok_or_else(|| ZoneError::Unusable(name.to_owned()));
        }
        Err(ZoneError::Absent(name.to_owned()))
    }

    /// The text `YYYY-MM-DD HH:MM <zone label>` of `time` in this zone.
    pub(crate) fn minute(&self, time: DateTime<Utc>) -> String {
        // The rules cover fewer years than `DateTime`. The last rule holds for each later time.
        let instant =
            Timestamp::from_microsecond(time.timestamp_micros()).unwrap_or(Timestamp::MAX);
        let offset_info = self.0.to_offset_info(instant);
        // A zone file can have an offset of one day or more, which `FixedOffset` cannot hold.
        FixedOffset::east_opt(offset_info.offset().seconds()).map_or_else(
            || Self::UTC.minute(time),
            |east| {
                let local = time.with_timezone(&east).format(ZONE_TIME_FORMAT);
                format!("{local} {}", offset_info.abbreviation())
            },
        )
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
pub(crate) mod tests {
    use std::fs;
    use std::path::PathBuf;

    use chrono::DateTime;
    use tempfile::TempDir;

    use super::Zone;
    use super::ZoneError;
    use crate::constants::ZONE_FILE_BYTES;

    /// The bytes of a zone file with one offset in its table and `rule` for each later time.
    pub(crate) fn zone_file(offset: i32, label: &str, rule: &str) -> Vec<u8> {
        let mut block = b"TZif2".to_vec();
        block.extend([0; 15]);
        for count in [0, 0, 0, 0, 1, label.len() + 1] {
            block.extend(u32::try_from(count).unwrap().to_be_bytes());
        }
        block.extend(offset.to_be_bytes());
        block.extend([0, 0]);
        block.extend(label.as_bytes());
        block.push(0);
        [&block, &block, format!("\n{rule}\n").as_bytes()].concat()
    }

    fn minute(zone: &Zone, time: &str) -> String {
        zone.minute(DateTime::parse_from_rfc3339(time).unwrap().to_utc())
    }

    #[test]
    fn a_time_has_the_offset_and_the_label_of_its_zone() {
        let folder = TempDir::new().unwrap();
        let folders = [folder.path().to_owned()];
        fs::create_dir(folder.path().join("Area")).unwrap();
        for (name, bytes) in [
            ("Area/Fixed", zone_file(25_200, "+07", "<+07>-7")),
            (
                "Area/Summer",
                zone_file(-18_000, "EST", "EST5EDT,M3.2.0,M11.1.0"),
            ),
            ("Area/Far", zone_file(88_200, "FAR", "FAR-24:30")),
        ] {
            fs::write(folder.path().join(name), bytes).unwrap();
        }
        let fixed = Zone::read("Area/Fixed", &folders).unwrap();
        let summer = Zone::read("Area/Summer", &folders).unwrap();
        let far = Zone::read("Area/Far", &folders).unwrap();
        for (zone, time, text) in [
            (&fixed, "2026-02-03T17:05:59Z", "2026-02-04 00:05 +07"),
            (&fixed, "9999-12-31T23:59:59Z", "+10000-01-01 06:59 +07"),
            (&summer, "2026-01-01T04:59:00Z", "2025-12-31 23:59 EST"),
            (&summer, "2026-07-01T00:00:00Z", "2026-06-30 20:00 EDT"),
            (&far, "2026-07-01T00:00:00Z", "2026-07-01 00:00 UTC"),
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
        fs::write(second.path().join("Zone"), zone_file(3_600, "BBB", "BBB-1")).unwrap();
        assert_eq!(
            minute(&Zone::read("Zone", &folders).unwrap(), time),
            "2026-02-03 05:05 BBB"
        );
        fs::write(first.path().join("Zone"), zone_file(7_200, "AAA", "AAA-2")).unwrap();
        assert_eq!(
            minute(&Zone::read("Zone", &folders).unwrap(), time),
            "2026-02-03 06:05 AAA"
        );
    }

    #[test]
    fn a_name_without_a_usable_file_gives_no_zone() {
        let folder = TempDir::new().unwrap();
        let folders = [PathBuf::from("absent"), folder.path().to_owned()];
        fs::write(folder.path().join("text"), "not a zone").unwrap();
        let mut large = zone_file(0, "UTC", "UTC0");
        large.resize(usize::try_from(ZONE_FILE_BYTES).unwrap() + 1, 0);
        fs::write(folder.path().join("large"), large).unwrap();
        fs::create_dir(folder.path().join("folder")).unwrap();
        for (name, error) in [
            ("", ZoneError::Name(String::new())),
            ("/etc/passwd", ZoneError::Name("/etc/passwd".to_owned())),
            ("a/../b", ZoneError::Name("a/../b".to_owned())),
            ("Other", ZoneError::Absent("Other".to_owned())),
            ("text", ZoneError::Unusable("text".to_owned())),
            ("large", ZoneError::Unusable("large".to_owned())),
            ("folder", ZoneError::Unusable("folder".to_owned())),
        ] {
            assert_eq!(Zone::read(name, &folders).unwrap_err(), error);
        }
    }
}
