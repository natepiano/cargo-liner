//! The fanotify group and the records that it gives Linux callers.

use std::io;
use std::io::ErrorKind;
use std::mem;
use std::mem::offset_of;
use std::os::fd::AsFd;
use std::os::fd::AsRawFd;
use std::os::fd::BorrowedFd;

use libc::FAN_EVENT_INFO_TYPE_DFID;
use libc::FAN_EVENT_INFO_TYPE_DFID_NAME;
use libc::FAN_EVENT_INFO_TYPE_FID;
use libc::FAN_NOFD;
use libc::FAN_ONDIR;
use libc::FAN_Q_OVERFLOW;
use libc::FAN_REPORT_DIR_FID;
use libc::FAN_REPORT_FID;
use libc::FANOTIFY_METADATA_VERSION;
use libc::fanotify_event_info_header;
use libc::fanotify_event_metadata;
use libc::file_handle;
use nix::sys::fanotify::EventFFlags;
use nix::sys::fanotify::Fanotify;
use nix::sys::fanotify::InitFlags;
use nix::sys::fanotify::MarkFlags;
use nix::sys::fanotify::MaskFlags;
use rustix::io::Errno;

use super::WatchFailure;
use super::batch::Change;
use super::batch::LostChanges;
use crate::file_handle::FileHandle;

/// Enough room for many FID events in one read.
pub(super) const READ_BYTES: usize = 64 * 1024;
const METADATA_BYTES: usize = mem::size_of::<fanotify_event_metadata>();
const INFO_HEADER_BYTES: usize = mem::size_of::<fanotify_event_info_header>();

pub(super) fn group() -> Result<Fanotify, WatchFailure> {
    // nix 0.29 does not name the two FID init flags.
    let flags = InitFlags::FAN_CLASS_NOTIF
        | InitFlags::FAN_CLOEXEC
        | InitFlags::FAN_NONBLOCK
        | InitFlags::from_bits_retain(FAN_REPORT_FID | FAN_REPORT_DIR_FID);
    Fanotify::init(flags, EventFFlags::O_RDONLY).map_err(|error| WatchFailure::Init(error.into()))
}

const WATCH_MASK: MaskFlags = MaskFlags::FAN_CREATE
    .union(MaskFlags::FAN_DELETE)
    .union(MaskFlags::FAN_MOVED_FROM)
    .union(MaskFlags::FAN_MOVED_TO)
    .union(MaskFlags::FAN_MODIFY)
    .union(MaskFlags::FAN_CLOSE_WRITE)
    .union(MaskFlags::FAN_ATTRIB)
    .union(MaskFlags::FAN_ONDIR);

pub(super) fn mark(group: &Fanotify, drive: BorrowedFd<'_>) -> Result<(), WatchFailure> {
    // Resolve "." from the O_PATH descriptor that open_tree gives the drive.
    group
        .mark(
            MarkFlags::FAN_MARK_ADD | MarkFlags::FAN_MARK_FILESYSTEM,
            WATCH_MASK,
            Some(drive.as_raw_fd()),
            Some(c"."),
        )
        .map_err(|error| WatchFailure::Mark(error.into()))
}

pub(super) fn drain(
    group: &Fanotify,
    buffer: &mut [u8],
    mut change: impl FnMut(Change),
) -> io::Result<()> {
    loop {
        match rustix::io::read(group.as_fd(), &mut *buffer) {
            Ok(0) => return Err(io::Error::from(ErrorKind::UnexpectedEof)),
            Ok(bytes) => changes(&buffer[..bytes], &mut change),
            Err(Errno::AGAIN) => return Ok(()),
            Err(Errno::INTR) => {},
            Err(error) => return Err(error.into()),
        }
    }
}

pub(super) fn changes(buffer: &[u8], mut change: impl FnMut(Change)) {
    if let Err(cause) = parse(buffer, &mut change) {
        change(Change::Lost(LostChanges::MalformedBuffer(cause)));
    }
}

fn parse(mut buffer: &[u8], change: &mut impl FnMut(Change)) -> Result<(), String> {
    while !buffer.is_empty() {
        let (metadata, _) = buffer
            .split_at_checked(METADATA_BYTES)
            .ok_or("short event metadata")?;
        let length = field::<4>(metadata, offset_of!(fanotify_event_metadata, event_len))?;
        let [version] = field(metadata, offset_of!(fanotify_event_metadata, vers))?;
        let metadata_length =
            field::<2>(metadata, offset_of!(fanotify_event_metadata, metadata_len))?;
        let mask = field::<8>(metadata, offset_of!(fanotify_event_metadata, mask))?;
        let fd = field::<4>(metadata, offset_of!(fanotify_event_metadata, fd))?;
        if version != FANOTIFY_METADATA_VERSION {
            return Err("unknown event metadata version".into());
        }
        let (event, next) = buffer
            .split_at_checked(u32::from_ne_bytes(length) as usize)
            .ok_or("event extends past the read")?;
        let info_start = usize::from(u16::from_ne_bytes(metadata_length));
        if info_start < METADATA_BYTES {
            return Err("short event metadata length".into());
        }
        let info = event
            .get(info_start..)
            .ok_or("metadata extends past the event")?;
        let mask = u64::from_ne_bytes(mask);
        if i32::from_ne_bytes(fd) != FAN_NOFD {
            return Err("an event has an unexpected file descriptor".into());
        }
        if mask & FAN_Q_OVERFLOW != 0 {
            change(Change::Lost(LostChanges::QueueOverflow));
        } else {
            parse_handles(info, mask, change)?;
        }
        buffer = next;
    }
    Ok(())
}

fn parse_handles(
    mut info: &[u8],
    mask: u64,
    change: &mut impl FnMut(Change),
) -> Result<(), String> {
    let mut folder = None;
    let mut file = None;
    while !info.is_empty() {
        let (header, _) = info
            .split_at_checked(INFO_HEADER_BYTES)
            .ok_or("short information header")?;
        let [kind] = field(header, offset_of!(fanotify_event_info_header, info_type))?;
        let length = field::<2>(header, offset_of!(fanotify_event_info_header, len))?;
        let (record, next) = info
            .split_at_checked(usize::from(u16::from_ne_bytes(length)))
            .ok_or("information record extends past the event")?;
        let payload = record
            .get(INFO_HEADER_BYTES..)
            .ok_or("short information record")?;
        match kind {
            FAN_EVENT_INFO_TYPE_DFID | FAN_EVENT_INFO_TYPE_DFID_NAME => {
                folder = Some(parse_handle(payload)?);
            },
            FAN_EVENT_INFO_TYPE_FID => file = Some(parse_handle(payload)?),
            _ => {},
        }
        info = next;
    }
    if folder.is_none() && file.is_none() {
        return Err("event has no usable handle".into());
    }
    if mask & FAN_ONDIR != 0 {
        // A directory can have only its own FID, for example the root of a filesystem.
        if let Some(handle) = folder.or(file) {
            let changes_path = (MaskFlags::FAN_CREATE
                | MaskFlags::FAN_DELETE
                | MaskFlags::FAN_MOVED_FROM
                | MaskFlags::FAN_MOVED_TO)
                .bits();
            if mask & changes_path != 0 {
                change(Change::DirectoryEntry(handle));
            } else {
                change(Change::Folder(handle));
            }
        }
    } else {
        if let Some(handle) = folder {
            change(Change::Folder(handle));
        }
        if let Some(handle) = file {
            change(Change::LinkedFile(handle));
        }
    }
    Ok(())
}

fn parse_handle(payload: &[u8]) -> Result<FileHandle, String> {
    const FS_ID_BYTES: usize = 8;
    let handle = payload.get(FS_ID_BYTES..).ok_or("short filesystem ID")?;
    let (header, bytes) = handle
        .split_at_checked(mem::size_of::<file_handle>())
        .ok_or("short file handle header")?;
    let length = field::<4>(header, offset_of!(file_handle, handle_bytes))?;
    let kind = field::<4>(header, offset_of!(file_handle, handle_type))?;
    let bytes = bytes
        .get(..u32::from_ne_bytes(length) as usize)
        .ok_or("file handle extends past the information record")?;
    FileHandle::from_event(i32::from_ne_bytes(kind), bytes).map_err(|error| error.to_string())
}

fn field<const N: usize>(buffer: &[u8], offset: usize) -> Result<[u8; N], &'static str> {
    buffer
        .get(offset..offset + N)
        .and_then(|field| field.try_into().ok())
        .ok_or("short event field")
}

#[cfg(test)]
pub(crate) fn test_inode_watch(folder: BorrowedFd<'_>) -> Result<Fanotify, WatchFailure> {
    let group = group()?;
    group
        .mark(
            MarkFlags::FAN_MARK_ADD | MarkFlags::FAN_MARK_INODE,
            WATCH_MASK | MaskFlags::FAN_EVENT_ON_CHILD,
            Some(folder.as_raw_fd()),
            Some(c"."),
        )
        .map_err(|error| WatchFailure::Mark(error.into()))?;
    Ok(group)
}

#[cfg(test)]
pub(crate) fn read_test_changes(group: &Fanotify) -> io::Result<Vec<Change>> {
    let mut buffer = vec![0; READ_BYTES];
    let mut events = Vec::new();
    drain(group, &mut buffer, |change| events.push(change))?;
    Ok(events)
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;
    use std::fs::File;
    use std::os::fd::AsFd;

    #[cfg(target_endian = "little")]
    use super::parse;
    use super::read_test_changes;
    use super::test_inode_watch;
    use crate::drive;
    use crate::file_handle::FileHandle;
    use crate::follow::batch::Change;
    #[cfg(target_endian = "little")]
    use crate::follow::batch::LostChanges;

    #[cfg(target_endian = "little")]
    #[test]
    fn recorded_events_give_the_changed_handles() {
        fn captured(hex: &str) -> Vec<u8> {
            hex.as_bytes()
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| {
                    let digits = std::str::from_utf8(pair).expect("read the capture");
                    u8::from_str_radix(digits, 16).expect("read a byte")
                })
                .collect()
        }

        let first = FileHandle::from_event(1, &captured("aba337073074945c"))
            .expect("read the first ext4 folder handle");
        let second = FileHandle::from_event(1, &captured("aca337071bf05eb7"))
            .expect("read the second ext4 folder handle");
        let file = FileHandle::from_event(1, &captured("325f44330400000000000000"))
            .expect("read the tmpfs file handle");
        let modified = FileHandle::from_event(1, &captured("aea33707c7e5069e"))
            .expect("read the ext4 file handle");
        // Linux 6.18 on natedev supplied these records for ext4 and tmpfs.
        let records = [
            (
                concat!(
                    "34000000030018000001000000000000ffffffff59863100",
                    "03001c00826b914a260f94670800000001000000aba337073074945c"
                ),
                vec![Change::Folder(first)],
            ),
            (
                concat!(
                    "34000000030018000002000000000000ffffffff59863100",
                    "03001c00826b914a260f94670800000001000000aba337073074945c"
                ),
                vec![Change::Folder(first)],
            ),
            (
                concat!(
                    "34000000030018004000000000000000ffffffff59863100",
                    "03001c00826b914a260f94670800000001000000aca337071bf05eb7"
                ),
                vec![Change::Folder(second)],
            ),
            (
                concat!(
                    "34000000030018008000000000000000ffffffff59863100",
                    "03001c00826b914a260f94670800000001000000aba337073074945c"
                ),
                vec![Change::Folder(first)],
            ),
            (
                concat!(
                    "50000000030018000a00000000000000ffffffff59863100",
                    "03001c00826b914a260f94670800000001000000aba337073074945c",
                    "01001c00826b914a260f94670800000001000000aea33707c7e5069e"
                ),
                vec![Change::Folder(first), Change::LinkedFile(modified)],
            ),
            (
                concat!(
                    "34000000030018000400004000000000ffffffff59863100",
                    "03001c00826b914a260f94670800000001000000aba337073074945c"
                ),
                vec![Change::Folder(first)],
            ),
            (
                concat!(
                    "38000000030018000400000000000000ffffffff90bc3100",
                    "01002000148f180282d0d2400c00000001000000325f44330400000000000000"
                ),
                vec![Change::LinkedFile(file)],
            ),
            (
                "18000000030018000040000000000000ffffffff00000000",
                vec![Change::Lost(LostChanges::QueueOverflow)],
            ),
        ];
        let mut buffer = Vec::new();
        let mut expected = Vec::new();
        for (record, changes) in records {
            buffer.extend(captured(record));
            expected.extend(changes);
        }
        let mut changes = Vec::new();
        parse(&buffer, &mut |change| changes.push(change)).expect("parse the recorded events");
        assert_eq!(changes, expected);

        check_malformed_records(&buffer);
    }

    #[cfg(target_endian = "little")]
    fn check_malformed_records(buffer: &[u8]) {
        for (offset, value, cause) in [
            (0, 0, "metadata extends past the event"),
            (6, 0, "short event metadata length"),
            (24, 0, "event has no usable handle"),
            (26, 0, "short information record"),
            (36, 64, "file handle extends past the information record"),
        ] {
            let mut bad = buffer.to_vec();
            bad[offset] = value;
            assert_eq!(parse(&bad, &mut drop), Err(cause.into()));
        }
        assert_eq!(
            parse(&buffer[..23], &mut drop),
            Err("short event metadata".into())
        );
        assert_eq!(
            parse(&buffer[..51], &mut drop),
            Err("event extends past the read".into())
        );
    }

    #[test]
    fn a_child_event_gives_the_handle_of_the_marked_folder() {
        let path = tempfile::tempdir().expect("make a folder");
        let folder = File::open(path.path()).expect("open the marked folder");
        let group = test_inode_watch(folder.as_fd()).expect("mark the folder");

        let file = path.path().join("file");
        fs::write(&file, [1; 8192]).expect("create and write the file");
        let expected = FileHandle::of_open(folder.as_fd()).expect("read the marked folder handle");
        let linked = FileHandle::of(folder.as_fd(), c"file").expect("read the file handle");
        let created = read_test_changes(&group).expect("read the kernel events");
        assert!(created.contains(&Change::Folder(expected)), "{created:?}");
        assert!(
            created.iter().all(|change| {
                *change == Change::Folder(expected) || *change == Change::LinkedFile(linked)
            }),
            "{created:?}"
        );

        let status = drive::write_shared_mapping(&file).expect("write through a mapping and close");
        assert!(status.success());
        let closed = read_test_changes(&group).expect("read the close event");
        assert!(closed.contains(&Change::Folder(expected)), "{closed:?}");
        assert!(
            closed.iter().all(|change| {
                *change == Change::Folder(expected) || *change == Change::LinkedFile(linked)
            }),
            "{closed:?}"
        );
    }
}
