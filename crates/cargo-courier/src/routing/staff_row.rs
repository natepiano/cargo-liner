use std::path::Path;

use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::Value;

use crate::config;
use crate::config::Settings;
use crate::constants::SEND_HINT;
use crate::identity::Family;
use crate::identity::MachineName;
use crate::identity::NativeId;
use crate::identity::StaffId;
use crate::message::RecipientRole;
use crate::outcome::Problem;

#[derive(Deserialize)]
struct LaunchFolder {
    machine: Option<MachineName>,
}

#[derive(Deserialize)]
struct MemberFolder {
    machine: Option<MachineName>,
    #[serde(default)]
    state:   Value,
}

#[derive(Default, Deserialize, Eq, PartialEq)]
#[serde(from = "Option<IgnoredAny>")]
pub(crate) enum Pause {
    #[default]
    Inactive,
    Active,
}

impl From<Option<IgnoredAny>> for Pause {
    fn from(value: Option<IgnoredAny>) -> Self {
        if value.is_some() {
            Self::Active
        } else {
            Self::Inactive
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct StaffRow {
    pub(crate) id:     StaffId,
    pub(crate) name:   String,
    #[serde(default)]
    pub(crate) paused: Pause,
    kind:              String,
    #[serde(default)]
    former_names:      Vec<String>,
    #[serde(default)]
    current_session:   String,
    #[serde(default)]
    duties:            Vec<String>,
    #[serde(default)]
    pub(super) parent: Parent,
    family:            Option<Family>,
    home:              Option<String>,
    launch_folder:     Option<LaunchFolder>,
    worktree:          Option<MemberFolder>,
    doc:               Option<MemberFolder>,
}

#[derive(Default, Deserialize)]
#[serde(from = "Value")]
pub(super) enum Parent {
    Director(StaffId),
    #[default]
    Missing,
}

impl From<Value> for Parent {
    fn from(value: Value) -> Self {
        match value {
            Value::String(id) => {
                StaffId::try_from(id.as_str()).map_or(Self::Missing, Self::Director)
            },
            _ => Self::Missing,
        }
    }
}

enum AgentFamily {
    Known(Family),
    Unknown,
}

#[cfg(target_os = "linux")]
pub(crate) enum CodexAccount<'a> {
    Ready { home: &'a Path, thread: &'a str },
    Unavailable,
}

impl StaffRow {
    pub(crate) fn active(&self) -> bool {
        self.worktree
            .as_ref()
            .is_none_or(|tree| tree.state != "removed")
            && self.doc.as_ref().is_none_or(|doc| doc.state != "wrapped")
    }

    pub(super) fn holds(&self, duty: &str) -> bool {
        self.active() && self.duties.iter().any(|name| name == duty)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn session(&self, family: Family) -> Result<NativeId, &'static str> {
        NativeId::new(family, &self.current_session).map_err(|_| "invalid current session")
    }

    pub(super) fn named(&self, name: &str) -> bool {
        let key = name.to_lowercase();
        self.name.to_lowercase() == key
            || self
                .former_names
                .iter()
                .any(|former| former.to_lowercase() == key)
    }

    pub(crate) fn owns(&self, id: &NativeId) -> bool {
        let (NativeId::Claude(session) | NativeId::Codex(session)) = id;
        if self.current_session != *session {
            return false;
        }
        match self.family() {
            AgentFamily::Known(family) => family == id.family(),
            AgentFamily::Unknown => true,
        }
    }

    fn family(&self) -> AgentFamily {
        if let Some(family) = self.family {
            return AgentFamily::Known(family);
        }
        let folder = self
            .home
            .as_deref()
            .map(Path::new)
            .and_then(Path::file_name)
            .and_then(std::ffi::OsStr::to_str);
        match folder {
            Some(name) if name.starts_with(".claude") => AgentFamily::Known(Family::Claude),
            Some(name) if name.starts_with(".codex") => AgentFamily::Known(Family::Codex),
            _ => AgentFamily::Unknown,
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn codex_account(&self) -> CodexAccount<'_> {
        if let Some(home) = self.home.as_deref()
            && !home.is_empty()
            && !self.current_session.is_empty()
            && matches!(self.family(), AgentFamily::Known(Family::Codex))
        {
            CodexAccount::Ready {
                home:   Path::new(home),
                thread: &self.current_session,
            }
        } else {
            CodexAccount::Unavailable
        }
    }

    fn base_kind(&self) -> &str { self.kind.strip_prefix("test_").unwrap_or(&self.kind) }

    pub(crate) fn is_worker(&self) -> bool { self.base_kind() == "worker" }

    pub(crate) fn pause_holds_mail(&self) -> bool {
        self.paused == Pause::Active && !self.is_worker()
    }

    pub(crate) fn delay_ms(&self, settings: &Settings) -> u64 {
        if self.base_kind() == "producer" {
            settings.producer_delay_ms
        } else {
            settings.session_delay_ms
        }
    }

    pub(crate) fn notice_delay(&self) -> u64 {
        let key = if self.base_kind() == "producer" {
            "producer_batch_minutes"
        } else {
            "session_batch_minutes"
        };
        config::notice_delay(key)
    }

    pub(crate) fn role(&self) -> RecipientRole {
        match self.base_kind() {
            "producer" | "showrunner" | "unit" => RecipientRole::Director,
            _ => RecipientRole::Other,
        }
    }

    fn machine(&self) -> Result<&MachineName, Problem> {
        self.launch_folder
            .as_ref()
            .and_then(|folder| folder.machine.as_ref())
            .or_else(|| self.worktree.as_ref()?.machine.as_ref())
            .or_else(|| self.doc.as_ref()?.machine.as_ref())
            .ok_or_else(|| Problem::Refused(format!("no machine for {}. {SEND_HINT}", self.name)))
    }

    pub(super) fn check_local(&self, settings: &Settings) -> Result<(), Problem> {
        let machine = self.machine()?;
        if !settings.is_local(machine) {
            return Err(Problem::Refused(format!(
                "{} is on {machine}, not on this machine. {SEND_HINT}",
                self.name
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::StaffRow;
    use crate::message::RecipientRole;
    use crate::outcome::Problem;

    #[test]
    fn the_kind_gives_the_role() -> serde_json::Result<()> {
        for (kind, role) in [
            ("producer", RecipientRole::Director),
            ("test_producer", RecipientRole::Director),
            ("showrunner", RecipientRole::Director),
            ("test_showrunner", RecipientRole::Director),
            ("unit", RecipientRole::Director),
            ("test_unit", RecipientRole::Director),
            ("session", RecipientRole::Other),
            ("worker", RecipientRole::Other),
            ("unknown", RecipientRole::Other),
        ] {
            let row: StaffRow = serde_json::from_value(json!({
                "id": "s00000000001", "name": "reader", "kind": kind
            }))?;
            assert_eq!(row.role(), role, "{kind}");
        }
        Ok(())
    }

    #[test]
    fn the_launch_folder_precedes_the_worktree_and_the_document() -> serde_json::Result<()> {
        let launch = json!({"machine": "launch"});
        let tree = json!({"machine": "tree"});
        let doc = json!({"machine": "document"});
        for (folder, worktree, document, expected) in [
            (launch, tree.clone(), doc.clone(), Some("launch")),
            (json!({}), tree, doc.clone(), Some("tree")),
            (json!(null), json!({}), doc, Some("document")),
            (json!(null), json!(null), json!(null), None),
        ] {
            let row: StaffRow = serde_json::from_value(json!({
                "id": "s00000000001", "name": "reader", "kind": "session",
                "launch_folder": folder, "worktree": worktree, "doc": document
            }))?;
            match expected {
                Some(name) => assert!(
                    matches!(row.machine(), Ok(machine) if machine.to_string() == name),
                    "{name}"
                ),
                None => assert!(matches!(row.machine(), Err(Problem::Refused(_)))),
            }
        }
        Ok(())
    }
}
