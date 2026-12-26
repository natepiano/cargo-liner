//! Changes of the staff record of a test machine.

use std::fs;
use std::io;

use serde_json::Value;
use serde_json::json;

use super::machine::Machine;

/// The duty of the staff member that gets the alerts.
pub(crate) const OWNER_DUTY: &str = "message-owner-notices";

/// Writes the staff record again after `change`.
pub(crate) fn change_staff(machine: &Machine, change: impl FnOnce(&mut Value)) -> io::Result<()> {
    let file = machine.staff_file();
    let mut staff = serde_json::from_slice(&fs::read(&file)?)?;
    change(&mut staff);
    fs::remove_file(&file)?;
    fs::write(&file, staff.to_string())
}

/// Gives the duties in `duties` to the staff members with those names.
pub(crate) fn set_duties(machine: &Machine, duties: &[(&str, &[&str])]) -> io::Result<()> {
    change_staff(machine, |staff| {
        for row in staff["rows"].as_array_mut().into_iter().flatten() {
            if let Some((_, held)) = duties.iter().find(|(name, _)| row["name"] == *name) {
                row["duties"] = json!(held);
            }
        }
    })
}
