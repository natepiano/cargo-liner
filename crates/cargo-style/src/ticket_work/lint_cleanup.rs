//! Decide from facts that Python reads through held directory descriptors.
use std::collections::BTreeMap;
use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

type Identity = (u64, u64);

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Checkout {
    Missing,
    Link(Identity),
    Directory(Identity),
    Other(Identity),
}

impl Checkout {
    const fn identity(&self) -> Option<Identity> {
        match self {
            Self::Missing => None,
            Self::Link(id) | Self::Directory(id) | Self::Other(id) => Some(*id),
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "review", rename_all = "snake_case")]
pub(super) enum Cleanup {
    Folder {
        owner:     u32,
        user:      u32,
        directory: bool,
        expected:  Identity,
        current:   Identity,
    },
    Registration {
        marker:          String,
        destination:     String,
        entry:           String,
        common:          String,
        expected_common: String,
    },
    Candidate {
        saved:     Value,
        current:   Identity,
        reference: Reference,
        duplicate: bool,
    },
    Complete {
        files:   Vec<String>,
        entries: BTreeSet<String>,
        regular: BTreeSet<String>,
    },
    Registered {
        saved:     Value,
        current:   Identity,
        restoring: bool,
    },
    Recovery {
        intent:  Value,
        current: Identity,
    },
    Work {
        changes:     String,
        unprotected: String,
    },
    Restore {
        saved:   Value,
        entries: BTreeMap<String, Vec<u64>>,
    },
    Stable {
        expected: Identity,
        current:  Identity,
        before:   Checkout,
        after:    Checkout,
    },
    Unlink {
        before: Checkout,
        locked: Checkout,
    },
    Confirm {
        before: Value,
        after:  Value,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Reference {
    Missing,
    Named { path: String, expected: String },
}

impl Cleanup {
    pub(super) fn decide(self) -> Result<Value, String> {
        let allowed = match self {
            Self::Folder {
                owner,
                user,
                directory,
                expected,
                current,
            } => owner == user && directory && expected == current,
            Self::Registration {
                marker,
                destination,
                entry,
                common,
                expected_common,
            } => {
                if !marker.starts_with("gitdir:")
                    || marker.trim_start_matches("gitdir:").trim().is_empty()
                    || destination != entry
                    || common != expected_common
                {
                    return Err("the checkout does not name the selected Git registration".into());
                }
                true
            },
            Self::Candidate {
                saved,
                current,
                reference,
                duplicate,
            } => candidate(&saved, current, reference, duplicate)?,
            Self::Complete {
                files,
                entries,
                regular,
            } => {
                files.iter().all(|name| entries.contains(name))
                    && ["HEAD", "gitdir", "commondir"]
                        .iter()
                        .all(|name| regular.contains(*name))
            },
            Self::Registered {
                saved,
                current,
                restoring,
            } => {
                if (restoring || !(saved.is_null() || saved == json!([])))
                    && saved != json!(current)
                {
                    return Err("the Git registration changed after removal began".into());
                }
                true
            },
            Self::Recovery { intent, current } => recovery(&intent, current)?,
            Self::Work {
                changes,
                unprotected,
            } => {
                if !changes.is_empty() {
                    return Err("the checkout has uncommitted changes".into());
                }
                if !unprotected.is_empty() {
                    return Err("it has commits that are on no remote".into());
                }
                true
            },
            Self::Restore { saved, entries } => {
                let previous = saved.as_object().ok_or("invalid removal intent")?;
                for (name, values) in entries {
                    if previous.get(&name) != Some(&json!(values)) {
                        return Err("entries changed after removal began".into());
                    }
                }
                true
            },
            Self::Stable {
                expected,
                current,
                before,
                after,
            } => expected == current && before.identity() == after.identity(),
            Self::Unlink { before, locked } => match locked {
                Checkout::Missing => false,
                Checkout::Link(id) if before.identity() == Some(id) => true,
                _ => return Err("the checkout name is occupied".into()),
            },
            Self::Confirm { before, after } => {
                if before.is_null() || before != after {
                    return Err("the checkout changed after its first review".into());
                }
                true
            },
        };
        Ok(json!({"allowed":allowed}))
    }
}

fn candidate(
    saved: &Value,
    current: Identity,
    reference: Reference,
    duplicate: bool,
) -> Result<bool, String> {
    let remembered = *saved == json!(current);
    let selected = match reference {
        Reference::Missing => remembered,
        Reference::Named { path, expected } => path == expected,
    };
    if !selected && remembered {
        return Err("the saved Git registration names a different checkout".into());
    }
    if selected && duplicate {
        return Err("more than one Git registration names this checkout".into());
    }
    Ok(selected)
}

fn recovery(intent: &Value, current: Identity) -> Result<bool, String> {
    let fields = intent.as_object().ok_or("invalid removal intent")?;
    if !fields.contains_key("removal_stage")
        || fields.get("registration_reviewed") != Some(&Value::Bool(true))
        || !fields.get("reviewed_entries").is_some_and(Value::is_object)
        || fields.get("copy_device").and_then(Value::as_u64) != Some(current.0)
        || fields.get("copy_inode").and_then(Value::as_u64) != Some(current.1)
    {
        return Ok(false);
    }
    if let Some(files) = fields.get("registration_files")
        && !files
            .as_array()
            .is_some_and(|names| names.iter().all(Value::is_string))
    {
        return Err("invalid saved registration files".into());
    }
    Ok(true)
}
