//! Record what one unit of `next` work reads at the run tip. A later run at another tip proves
//! from the paths that changed between the two tips that the work gives the same answer.
//!
//! Reads at any other commit need no record: a commit id names fixed contents. A read that no
//! path list can scope, such as a walk of the whole tree, makes the record whole. So does an
//! outside read, such as a file or a command outside the repository objects.
//!
//! A reader that keeps a value across units captures the reads that made the value, and replays
//! them at each later use: the later unit depends on those reads too.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::collections::BTreeSet;

use serde::Deserialize;
use serde::Serialize;

use crate::finding_source::CommitResolution;
use crate::finding_source::SearchFiles;

/// One scoped read at the run tip.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "read", rename_all = "snake_case")]
pub(crate) enum TipRead {
    /// The entry at one path.
    Path { path: String },
    /// The entries at a path and under it.
    Folder { folder: String },
    /// The files that hold a name as a word.
    Name { name: String, files: SearchFiles },
    /// Whether a commit is an ancestor of the tip.
    Ancestor { commit: String, ancestor: bool },
}

/// The tip reads of one unit of work.
#[derive(Clone)]
pub(crate) enum TipReads {
    /// Every read, each scoped.
    Scoped(ScopedReads),
    /// The work read the whole tip or an outside input, or ran outside a record.
    Whole,
}

/// The scoped tip reads and fixed commit resolutions of one unit of work.
#[derive(Clone, Default, Deserialize, Serialize)]
pub(crate) struct ScopedReads {
    pub(crate) tip:   BTreeSet<TipRead>,
    pub(crate) fixed: BTreeMap<String, CommitResolution>,
}

/// The tip reads that made one kept value.
#[derive(Clone)]
pub(crate) enum CapturedReads {
    Recorded(TipReads),
    /// The value was made outside a record, so its reads are not known.
    Unknown,
}

impl TipReads {
    fn merge(&mut self, other: &Self) {
        match (self, other) {
            (Self::Scoped(reads), Self::Scoped(other)) => {
                reads.tip.extend(other.tip.iter().cloned());
                reads.fixed.extend(other.fixed.clone());
            },
            (record, Self::Whole) => *record = Self::Whole,
            (Self::Whole, Self::Scoped(_)) => {},
        }
    }
}

struct Recording {
    tip:    String,
    frames: Vec<TipReads>,
    pause:  usize,
}

impl Recording {
    fn top(&mut self) -> Option<&mut TipReads> {
        if self.pause == 0 {
            self.frames.last_mut()
        } else {
            None
        }
    }
}

thread_local! {
    static RECORDING: RefCell<Option<Recording>> = const { RefCell::new(None) };
}

/// Start to record the reads at `tip` of one unit of work.
pub(crate) fn start(tip: &str) {
    RECORDING.with_borrow_mut(|recording| {
        *recording = Some(Recording {
            tip:    tip.to_owned(),
            frames: vec![TipReads::Scoped(ScopedReads::default())],
            pause:  0,
        });
    });
}

/// Stop recording and return the reads since `start`.
pub(crate) fn finish() -> TipReads {
    RECORDING
        .with_borrow_mut(Option::take)
        .and_then(|mut recording| recording.frames.pop())
        .unwrap_or(TipReads::Whole)
}

/// Run `read` without a record: its caller records what it uses of the result.
pub(crate) fn unrecorded<T>(read: impl FnOnce() -> T) -> T {
    pause(1);
    let value = read();
    pause(-1);
    value
}

/// Make a value that a reader keeps across units, and return the reads that made it.
pub(crate) fn capture<T>(make: impl FnOnce() -> T) -> (T, CapturedReads) {
    let open = RECORDING.with_borrow_mut(|recording| {
        recording.as_mut().is_some_and(|recording| {
            let open = recording.pause == 0;
            if open {
                recording
                    .frames
                    .push(TipReads::Scoped(ScopedReads::default()));
            }
            open
        })
    });
    let value = make();
    if !open {
        return (value, CapturedReads::Unknown);
    }
    let frame = RECORDING.with_borrow_mut(|recording| {
        let recording = recording.as_mut()?;
        let frame = recording.frames.pop()?;
        if let Some(top) = recording.frames.last_mut() {
            top.merge(&frame);
        }
        Some(frame)
    });
    (
        value,
        frame.map_or(CapturedReads::Unknown, CapturedReads::Recorded),
    )
}

/// Record again the reads that made a kept value, at each later use of the value.
pub(crate) fn replay(captured: &CapturedReads) {
    if let CapturedReads::Recorded(TipReads::Scoped(reads)) = captured {
        for read in &reads.tip {
            if let TipRead::Name { name, files } = read {
                eprintln!("probe-reuse {}", serde_json::json!([name, files]));
            }
        }
    }
    RECORDING.with_borrow_mut(|recording| {
        if let Some(top) = recording.as_mut().and_then(Recording::top) {
            match captured {
                CapturedReads::Recorded(frame) => top.merge(frame),
                CapturedReads::Unknown => *top = TipReads::Whole,
            }
        }
    });
}

/// Record a fixed revision that a fresh follow resolves.
pub(crate) fn fixed_commit(revision: &str, resolution: &CommitResolution) {
    RECORDING.with_borrow_mut(|recording| {
        if let Some(TipReads::Scoped(reads)) = recording.as_mut().and_then(Recording::top) {
            let _ = reads.fixed.insert(revision.to_owned(), resolution.clone());
        }
    });
}

pub(crate) fn path(commit: &str, path: &str) {
    record(commit, |reads| {
        let _ = reads.insert(TipRead::Path {
            path: path.to_owned(),
        });
    });
}

/// Record a read of the entries under `folder`; the root folder `.` is the whole tip.
pub(crate) fn folder(commit: &str, folder: &str) {
    if folder == "." {
        whole(commit);
        return;
    }
    record(commit, |reads| {
        let _ = reads.insert(TipRead::Folder {
            folder: folder.to_owned(),
        });
    });
}

pub(crate) fn name(commit: &str, name: &str, files: SearchFiles) {
    record(commit, |reads| {
        let _ = reads.insert(TipRead::Name {
            name: name.to_owned(),
            files,
        });
    });
}

/// Record `is_ancestor(commit, tip)`; an ancestry read from the tip itself is whole.
///
/// A commit is its own ancestor at every tip, so that answer needs no record.
pub(crate) fn ancestor(commit: &str, tip: &str, ancestor: bool) {
    if commit == tip {
        return;
    }
    whole(commit);
    record(tip, |reads| {
        let _ = reads.insert(TipRead::Ancestor {
            commit: commit.to_owned(),
            ancestor,
        });
    });
}

/// Record a read of the whole tip.
pub(crate) fn whole(commit: &str) {
    RECORDING.with_borrow_mut(|recording| {
        if let Some(recording) = recording
            && recording.tip == commit
            && let Some(top) = recording.top()
        {
            *top = TipReads::Whole;
        }
    });
}

/// Record a read outside the repository objects: no tip change can prove it the same.
pub(crate) fn outside() {
    RECORDING.with_borrow_mut(|recording| {
        if let Some(top) = recording.as_mut().and_then(Recording::top) {
            *top = TipReads::Whole;
        }
    });
}

fn record(commit: &str, add: impl FnOnce(&mut BTreeSet<TipRead>)) {
    RECORDING.with_borrow_mut(|recording| {
        if let Some(recording) = recording
            && recording.tip == commit
            && let Some(TipReads::Scoped(reads)) = recording.top()
        {
            add(&mut reads.tip);
        }
    });
}

fn pause(step: isize) {
    RECORDING.with_borrow_mut(|recording| {
        if let Some(recording) = recording {
            recording.pause = recording.pause.saturating_add_signed(step);
        }
    });
}
