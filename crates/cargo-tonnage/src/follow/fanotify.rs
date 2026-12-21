//! The fanotify group and the records that it gives Linux callers.

use std::ffi::CStr;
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
use libc::FAN_EVENT_INFO_TYPE_NEW_DFID_NAME;
use libc::FAN_EVENT_INFO_TYPE_OLD_DFID_NAME;
use libc::FAN_NOFD;
use libc::FAN_ONDIR;
use libc::FAN_Q_OVERFLOW;
use libc::FAN_RENAME;
use libc::FAN_REPORT_DFID_NAME;
#[cfg(test)]
use libc::FAN_REPORT_DIR_FID;
use libc::FAN_REPORT_FID;
use libc::FAN_REPORT_TARGET_FID;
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
use super::batch::EventName;
use super::batch::LostChanges;
use super::batch::Operation;
use super::batch::TargetChange;
use super::batch::TargetKind;
use crate::file_handle::FileHandle;

/// Enough room for many FID events in one read.
pub(super) const READ_BYTES: usize = 64 * 1024;
const METADATA_BYTES: usize = mem::size_of::<fanotify_event_metadata>();
const INFO_HEADER_BYTES: usize = mem::size_of::<fanotify_event_info_header>();

pub(super) fn group() -> Result<Fanotify, WatchFailure> {
    open_group(FAN_REPORT_DFID_NAME | FAN_REPORT_FID | FAN_REPORT_TARGET_FID)
}

fn open_group(reports: u32) -> Result<Fanotify, WatchFailure> {
    let flags = InitFlags::FAN_CLASS_NOTIF
        | InitFlags::FAN_CLOEXEC
        | InitFlags::FAN_NONBLOCK
        | InitFlags::from_bits_retain(reports);
    Fanotify::init(flags, EventFFlags::O_RDONLY).map_err(|error| WatchFailure::Init(error.into()))
}

const WATCH_MASK: MaskFlags = MaskFlags::FAN_CREATE
    .union(MaskFlags::FAN_DELETE)
    .union(MaskFlags::FAN_MODIFY)
    .union(MaskFlags::FAN_CLOSE_WRITE)
    .union(MaskFlags::FAN_ATTRIB)
    .union(MaskFlags::FAN_ONDIR);

pub(super) fn mark(group: &Fanotify, drive: BorrowedFd<'_>) -> Result<(), WatchFailure> {
    // Resolve "." from the O_PATH descriptor that open_tree gives the drive.
    group
        .mark(
            MarkFlags::FAN_MARK_ADD | MarkFlags::FAN_MARK_FILESYSTEM,
            WATCH_MASK | MaskFlags::from_bits_retain(FAN_RENAME),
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
    let mut name = EventName::Unnamed;
    let mut old_name = None;
    let mut new_name = None;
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
            FAN_EVENT_INFO_TYPE_DFID => folder = Some(parse_handle(payload)?.0),
            FAN_EVENT_INFO_TYPE_DFID_NAME => {
                let (parent, entry) = parse_name(payload)?;
                folder = Some(parent);
                name = entry;
            },
            FAN_EVENT_INFO_TYPE_OLD_DFID_NAME => old_name = Some(parse_name(payload)?),
            FAN_EVENT_INFO_TYPE_NEW_DFID_NAME => new_name = Some(parse_name(payload)?),
            FAN_EVENT_INFO_TYPE_FID => file = Some(parse_handle(payload)?.0),
            _ => {},
        }
        info = next;
    }
    let kind = if mask & FAN_ONDIR == 0 {
        TargetKind::File
    } else {
        TargetKind::Directory
    };
    let moves = (MaskFlags::FAN_MOVED_FROM | MaskFlags::FAN_MOVED_TO).bits();
    if kind == TargetKind::Directory && mask & (FAN_RENAME | moves) != 0 && file.is_none() {
        change(Change::Lost(LostChanges::MissingMoveTarget));
        return Ok(());
    }
    if mask & FAN_RENAME != 0 {
        if old_name.is_none() && new_name.is_none() {
            return Err("rename has no usable location".into());
        }
        rename_changes(old_name, new_name, file, kind, change);
        return Ok(());
    }
    if folder.is_none() && file.is_none() {
        return Err("event has no usable handle".into());
    }
    let operation = target_operation(mask);
    if let (Some(parent), Some(target)) = (folder, file)
        && (kind == TargetKind::File || matches!(name, EventName::Named(_)))
    {
        change(Change::Target(
            target,
            TargetChange {
                operation,
                parent,
                name,
                kind,
            },
        ));
        return Ok(());
    }
    if mask & FAN_ONDIR != 0 {
        // A directory can have only its own FID, for example the root of a filesystem.
        if let Some(handle) = folder.or(file) {
            if mask & moves != 0 {
                change(Change::Lost(LostChanges::MissingMoveTarget));
            } else if mask & (MaskFlags::FAN_CREATE | MaskFlags::FAN_DELETE).bits() != 0 {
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
            change(Change::LinkedFile(handle, operation));
        }
    }
    Ok(())
}

// A merged event can report a delete and a name change together.
const fn target_operation(mask: u64) -> Operation {
    if mask & MaskFlags::FAN_CREATE.bits() != 0 {
        Operation::Create
    } else if mask & MaskFlags::FAN_MOVED_FROM.bits() != 0 {
        Operation::MoveFrom
    } else if mask & MaskFlags::FAN_MOVED_TO.bits() != 0 {
        Operation::MoveTo
    } else if mask & MaskFlags::FAN_DELETE.bits() != 0 {
        Operation::Delete
    } else {
        Operation::Change
    }
}

type NamedParent = (FileHandle, EventName);

fn rename_changes(
    old_name: Option<NamedParent>,
    new_name: Option<NamedParent>,
    file: Option<FileHandle>,
    kind: TargetKind,
    change: &mut impl FnMut(Change),
) {
    for (location, operation) in [
        (old_name, Operation::MoveFrom),
        (new_name, Operation::MoveTo),
    ] {
        if let Some((parent, name)) = location {
            if let Some(target) = file {
                change(Change::Target(
                    target,
                    TargetChange {
                        operation,
                        parent,
                        name,
                        kind,
                    },
                ));
            } else {
                change(Change::Folder(parent));
            }
        }
    }
}

fn parse_name(payload: &[u8]) -> Result<NamedParent, String> {
    let (parent, tail) = parse_handle(payload)?;
    let entry = CStr::from_bytes_until_nul(tail).map_err(|_| "unterminated event name")?;
    if entry == c".." || entry.is_empty() || entry.to_bytes().contains(&b'/') {
        return Err("invalid event name".into());
    }
    let name = if entry == c"." {
        EventName::Unnamed
    } else {
        EventName::Named(entry.to_owned())
    };
    Ok((parent, name))
}

fn parse_handle(payload: &[u8]) -> Result<(FileHandle, &[u8]), String> {
    const FS_ID_BYTES: usize = 8;
    let handle = payload.get(FS_ID_BYTES..).ok_or("short filesystem ID")?;
    let (header, bytes) = handle
        .split_at_checked(mem::size_of::<file_handle>())
        .ok_or("short file handle header")?;
    let length = field::<4>(header, offset_of!(file_handle, handle_bytes))?;
    let kind = field::<4>(header, offset_of!(file_handle, handle_type))?;
    let (bytes, tail) = bytes
        .split_at_checked(u32::from_ne_bytes(length) as usize)
        .ok_or("file handle extends past the information record")?;
    let handle = FileHandle::from_event(i32::from_ne_bytes(kind), bytes)
        .map_err(|error| error.to_string())?;
    Ok((handle, tail))
}

fn field<const N: usize>(buffer: &[u8], offset: usize) -> Result<[u8; N], &'static str> {
    buffer
        .get(offset..offset + N)
        .and_then(|field| field.try_into().ok())
        .ok_or("short event field")
}

#[cfg(test)]
pub(crate) fn test_inode_watch(folder: BorrowedFd<'_>) -> Result<Fanotify, WatchFailure> {
    inode_mark(
        open_group(FAN_REPORT_FID | FAN_REPORT_DIR_FID)?,
        folder,
        WATCH_MASK,
    )
}

#[cfg(test)]
fn inode_mark(
    group: Fanotify,
    folder: BorrowedFd<'_>,
    mask: MaskFlags,
) -> Result<Fanotify, WatchFailure> {
    group
        .mark(
            MarkFlags::FAN_MARK_ADD | MarkFlags::FAN_MARK_INODE,
            mask | MaskFlags::FAN_EVENT_ON_CHILD,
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
    use std::os::fd::AsRawFd;

    use nix::sys::fanotify::MarkFlags;
    use nix::sys::fanotify::MaskFlags;

    use super::WATCH_MASK;
    #[cfg(target_endian = "little")]
    use super::parse;
    use super::read_test_changes;
    use super::test_inode_watch;
    use crate::drive;
    use crate::file_handle::FileHandle;
    use crate::follow::batch::Change;
    use crate::follow::batch::EventName;
    #[cfg(target_endian = "little")]
    use crate::follow::batch::LostChanges;
    use crate::follow::batch::Operation;
    use crate::follow::batch::TargetChange;
    use crate::follow::batch::TargetKind;

    #[cfg(target_endian = "little")]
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

    #[cfg(target_endian = "little")]
    #[test]
    fn recorded_events_give_the_changed_handles() {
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
                vec![Change::Target(
                    modified,
                    TargetChange {
                        operation: Operation::Change,
                        parent:    first,
                        name:      EventName::Unnamed,
                        kind:      TargetKind::File,
                    },
                )],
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
                vec![Change::LinkedFile(file, Operation::Change)],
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

        check_rename_records(first);
    }

    #[cfg(target_endian = "little")]
    fn check_rename_records(first: FileHandle) {
        let mut rename = captured("18000000030018000000001000000000ffffffff00000000");
        assert_eq!(
            parse(&rename, &mut drop),
            Err("rename has no usable location".into())
        );
        rename[0] = 56;
        rename.extend(captured(
            "0c002000826b914a260f94670800000001000000aba337073074945c61000000",
        ));
        let mut one_sided = Vec::new();
        parse(&rename, &mut |change| one_sided.push(change)).expect("parse a one-sided rename");
        assert_eq!(one_sided, [Change::Folder(first)]);
        for mask in [
            super::FAN_RENAME,
            MaskFlags::FAN_MOVED_FROM.bits(),
            MaskFlags::FAN_MOVED_TO.bits(),
        ] {
            if mask != super::FAN_RENAME {
                rename[24] = super::FAN_EVENT_INFO_TYPE_DFID_NAME;
            }
            rename[8..16].copy_from_slice(&(mask | super::FAN_ONDIR).to_ne_bytes());
            let mut changes = Vec::new();
            parse(&rename, &mut |change| changes.push(change)).expect("parse a directory move");
            assert_eq!(changes, [Change::Lost(LostChanges::MissingMoveTarget)]);
        }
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
    fn ext4_rename_delivers_the_parent_name_and_target_handle() -> anyhow::Result<()> {
        let path = tempfile::tempdir()?;
        let folder = File::open(path.path())?;
        let file_system = rustix::fs::fstatfs(&folder)?;
        if file_system.f_type != libc::EXT4_SUPER_MAGIC {
            eprintln!("Skip the target FID test. The test folder is not on ext4.");
            return Ok(());
        }
        let mask = WATCH_MASK | super::MaskFlags::from_bits_retain(super::FAN_RENAME);
        let group = super::inode_mark(super::group()?, folder.as_fd(), mask)?;
        let original = path.path().join("source");
        fs::write(&original, [1; 8192])?;
        let expected = FileHandle::of(folder.as_fd(), c"source")?;
        let parent = FileHandle::of_open(folder.as_fd())?;
        fs::rename(original, path.path().join("target"))?;
        let changes = read_test_changes(&group)?;
        for (operation, name) in [
            (super::Operation::Create, c"source"),
            (super::Operation::MoveFrom, c"source"),
            (super::Operation::MoveTo, c"target"),
        ] {
            assert!(changes.iter().any(|change| matches!(
                change,
                Change::Target(target, record) if *target == expected && record.parent == parent
                    && record.operation == operation && record.name == super::EventName::Named(name.to_owned())
            )), "{changes:?}");
        }
        Ok(())
    }

    #[test]
    fn a_hard_link_reports_a_create_and_a_change_without_a_parent() -> anyhow::Result<()> {
        let path = crate::fixture::tempdir()?;
        let folder = File::open(path.path())?;
        let group = super::inode_mark(super::group()?, folder.as_fd(), WATCH_MASK)?;
        let source = path.path().join("source");
        fs::write(&source, [1; 8192])?;
        let target = FileHandle::of(folder.as_fd(), c"source")?;
        let parent = FileHandle::of_open(folder.as_fd())?;
        let created = read_test_changes(&group)?;
        let change = Change::LinkedFile(target, Operation::Change);
        assert!(!created.contains(&change), "{created:?}");

        // The file mark captures the change to the link count without a filesystem mark.
        group.mark(
            MarkFlags::FAN_MARK_ADD | MarkFlags::FAN_MARK_INODE,
            MaskFlags::FAN_ATTRIB,
            Some(folder.as_raw_fd()),
            Some(c"source"),
        )?;
        fs::hard_link(source, path.path().join("second"))?;
        let linked = read_test_changes(&group)?;
        assert!(linked.contains(&change), "{linked:?}");
        for (events, name) in [(&created, c"source"), (&linked, c"second")] {
            let create = Change::Target(
                target,
                TargetChange {
                    operation: Operation::Create,
                    parent,
                    name: EventName::Named(name.to_owned()),
                    kind: TargetKind::File,
                },
            );
            assert!(events.contains(&create), "{events:?}");
        }
        Ok(())
    }

    #[test]
    fn a_child_event_gives_the_handle_of_the_marked_folder() {
        let path = crate::fixture::tempdir().expect("make a folder");
        let folder = File::open(path.path()).expect("open the marked folder");
        let group = test_inode_watch(folder.as_fd()).expect("mark the folder");

        let file = path.path().join("file");
        fs::write(&file, [1; 8192]).expect("create and write the file");
        let expected = FileHandle::of_open(folder.as_fd()).expect("read the marked folder handle");
        let linked = FileHandle::of(folder.as_fd(), c"file").expect("read the file handle");
        let created = read_test_changes(&group).expect("read the kernel events");
        assert!(created.contains(&Change::Folder(expected)), "{created:?}");

        let status = drive::write_shared_mapping(&file).expect("write through a mapping and close");
        assert!(status.success());
        let closed = read_test_changes(&group).expect("read the close event");
        let unnamed = Change::Target(
            linked,
            TargetChange {
                operation: Operation::Change,
                parent:    expected,
                name:      EventName::Unnamed,
                kind:      TargetKind::File,
            },
        );
        for changes in [&created, &closed] {
            assert!(changes.contains(&unnamed), "{changes:?}");
            assert!(
                changes
                    .iter()
                    .all(|change| *change == Change::Folder(expected)
                        || *change == Change::LinkedFile(linked, Operation::Change)
                        || *change == unnamed),
                "{changes:?}"
            );
        }
    }
}
