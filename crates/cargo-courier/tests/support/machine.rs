//! A private home for each test.

use std::fs;
use std::io;
use std::path::Path;
use std::process::Command;

use serde_json::json;
use tempfile::TempDir;

pub(crate) const SENDER: &str = "00000000-0000-4000-8000-000000000001";
pub(crate) const READER: &str = "00000000-0000-4000-8000-000000000002";
pub(crate) const INBOX: &str = "s00000000002";

pub(crate) struct Machine(pub(crate) TempDir);

impl Machine {
    pub(crate) fn new(changes: &[(&str, &str)]) -> io::Result<Self> {
        let home = TempDir::new()?;
        let root = home.path();
        let conf = root.join("conf");
        fs::create_dir(&conf)?;
        fs::create_dir(root.join("state"))?;
        Self::write_settings(&conf, changes)?;
        Self::write_staff(root)?;
        Ok(Self(home))
    }

    fn write_settings(conf: &Path, changes: &[(&str, &str)]) -> io::Result<()> {
        let host = rustix::system::uname();
        let host = host.nodename().to_string_lossy();
        let files = [
            (
                "machines.conf",
                format!(
                    "aliases=local remote\nlocal.hosts={host}\nremote.hosts=elsewhere.invalid\n"
                ),
            ),
            (
                "waits.conf",
                "size.short.seconds=3600\nstall_alert.minutes=5\n".to_owned(),
            ),
            ("user_zone.conf", "zone=UTC\n".to_owned()),
            (
                "send_repeat_guard.conf",
                "window_seconds=1800\nrepeat_count=3\n".to_owned(),
            ),
            (
                "send.conf",
                "courier.message.body_bytes=4096
courier.batch.messages=8
courier.batch.bytes=32768
courier.mailbox.routine_messages=16
courier.mailbox.routine_bytes=131072
courier.mailbox.urgent_messages=8
courier.mailbox.urgent_bytes=65536
courier.alert.duty=mail-alerts
courier.alert.phone_command=~/alert --channel mail
producer_batch_minutes=15
session_batch_minutes=15
"
                .to_owned(),
            ),
        ];
        for (file, mut text) in files {
            for &(old, new) in changes {
                text = text.replace(old, new);
            }
            fs::write(conf.join(file), text)?;
        }
        Ok(())
    }

    fn write_staff(root: &Path) -> io::Result<()> {
        let member = |id: &str, name: &str, session: &str, machine: &str| {
            json!({
                "id": id, "kind": "unit", "name": name, "former_names": [],
                "current_session": session, "home": root.join(".claude"), "duties": [],
                "worktree": {"machine":machine, "path":root}
            })
        };
        let mut sender = member("s00000000001", "writer", SENDER, "local");
        sender["home"] = json!(root.join(".codex"));
        sender["former_names"] = json!(["shared"]);
        let mut reader = member(INBOX, "reader", READER, "local");
        reader["former_names"] = json!(["shared", "previous"]);
        let worker = json!({
            "id": "s00000000003", "name": "helper", "kind": "worker", "role": "implement",
            "home": root.join(".claude"), "parent": INBOX,
            "current_session": "00000000-0000-4000-8000-000000000003"
        });
        let test_worker = json!({
            "id": "s00000000008", "name": "assistant", "kind": "test_worker", "role": "review",
            "home": root.join(".claude"), "parent": INBOX,
            "current_session": "00000000-0000-4000-8000-000000000008"
        });
        let remote = member(
            "s00000000004",
            "away",
            "00000000-0000-4000-8000-000000000004",
            "remote",
        );
        let mut duty = member(
            "s00000000005",
            "monitor",
            "00000000-0000-4000-8000-000000000005",
            "local",
        );
        duty["duties"] = json!(["mail-alerts"]);
        let mut removed = member(
            "s00000000007",
            "retired",
            "00000000-0000-4000-8000-000000000007",
            "local",
        );
        removed["duties"] = json!(["mail-alerts"]);
        removed["worktree"]["state"] = json!("removed");
        let mut fallback = member(
            "s00000000006",
            "backup",
            "00000000-0000-4000-8000-000000000006",
            "local",
        );
        fallback["duties"] = json!(["message-owner-notices"]);
        let mut recipient = member(
            "s00000000009",
            "receiver",
            "00000000-0000-4000-8000-000000000009",
            "local",
        );
        recipient["home"] = json!(root.join("account/.codex"));
        let staff = json!({
            "schema": 2,
            "rows": [sender, reader, worker, remote, removed, duty, fallback, test_worker, recipient]
        });
        fs::write(root.join("staff.json"), staff.to_string())
    }

    pub(crate) fn command(&self, words: &[&str]) -> Command {
        // The Linux unit test runs its own test executable in the private home.
        let binary = option_env!("CARGO_BIN_EXE_cargo-courier").unwrap_or("/proc/self/exe");
        let mut command = self.program(Path::new(binary));
        command.args(words);
        if words.first() == Some(&"send") {
            command.env("CODEX_THREAD_ID", SENDER);
        }
        command
    }

    pub(crate) fn program(&self, path: &Path) -> Command {
        let root = self.0.path();
        let mut command = Command::new(path);
        command
            .env_clear()
            .current_dir(root)
            .env("HOME", root)
            .env("XDG_RUNTIME_DIR", root)
            .env("PATH", root)
            .env("XDG_STATE_HOME", root.join("state"))
            .env("STAFF_FILE", root.join("staff.json"))
            .env("CONF_DIR", root.join("conf"))
            .env("CLAUDE_CODE_SESSION_ID", READER);
        command
    }
}
