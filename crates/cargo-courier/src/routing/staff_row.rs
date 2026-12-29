use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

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

#[derive(Deserialize)]
pub(crate) struct StaffRow {
    pub(crate) id:   StaffId,
    pub(crate) name: String,
    kind:            String,
    #[serde(default)]
    former_names:    Vec<String>,
    #[serde(default)]
    current_session: String,
    #[serde(default)]
    duties:          Vec<String>,
    family:          Option<Family>,
    home:            Option<String>,
    launch_folder:   Option<LaunchFolder>,
    worktree:        Option<MemberFolder>,
    doc:             Option<MemberFolder>,
}

impl StaffRow {
    pub(super) fn holds(&self, duty: &str) -> bool {
        self.worktree
            .as_ref()
            .is_none_or(|tree| tree.state != "removed")
            && self.doc.as_ref().is_none_or(|doc| doc.state != "wrapped")
            && self.duties.iter().any(|name| name == duty)
    }

    pub(super) fn named(&self, name: &str) -> bool {
        let key = name.to_lowercase();
        self.name.to_lowercase() == key
            || self
                .former_names
                .iter()
                .any(|former| former.to_lowercase() == key)
    }

    pub(super) fn owns(&self, id: &NativeId) -> bool {
        let (NativeId::Claude(session) | NativeId::Codex(session)) = id;
        if self.current_session != *session {
            return false;
        }
        let family = self.family.or_else(|| {
            let folder = Path::new(self.home.as_deref()?).file_name()?.to_str()?;
            if folder.starts_with(".claude") {
                Some(Family::Claude)
            } else if folder.starts_with(".codex") {
                Some(Family::Codex)
            } else {
                None
            }
        });
        family.is_none_or(|known| known == id.family())
    }

    fn base_kind(&self) -> &str { self.kind.strip_prefix("test_").unwrap_or(&self.kind) }

    pub(super) fn is_worker(&self) -> bool { self.base_kind() == "worker" }

    pub(crate) fn role(&self) -> RecipientRole {
        match self.base_kind() {
            "producer" | "showrunner" | "unit" => RecipientRole::Director,
            _ => RecipientRole::Other,
        }
    }

    pub(super) fn check_local(&self, settings: &Settings) -> Result<(), Problem> {
        let name = &self.name;
        let refuse = |reason| Problem::Refused(format!("{reason}. {SEND_HINT}"));
        let machine = self
            .launch_folder
            .as_ref()
            .and_then(|folder| folder.machine.as_ref())
            .or_else(|| self.worktree.as_ref()?.machine.as_ref())
            .or_else(|| self.doc.as_ref()?.machine.as_ref())
            .ok_or_else(|| refuse(format!("no machine for {name}")))?;
        if !settings.is_local(machine) {
            return Err(refuse(format!(
                "{name} is on {machine}, not on this machine"
            )));
        }
        Ok(())
    }
}
