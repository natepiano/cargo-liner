//! A private account with a client and a service manager that records calls.

use std::env;
use std::fs;
use std::io;
use std::io::Read;
use std::io::Write;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::process::Child;
use std::process::Command;
use std::process::Output;
use std::process::Stdio;

use jiff::Timestamp;
use serde_json::json;
use sha2::Digest;
use sha2::Sha256;
use uuid::Uuid;

use super::codex_server::Behavior;
use super::codex_server::CodexServer;
use super::machine;
use super::staff_record;
use super::temporary_machine::TemporaryMachine;

pub(super) const DEFAULT_SECONDS: u32 = 15 * 60;
pub(super) const DEFAULT_SERVER: u32 = 128;
pub(super) const DEFAULT_SLICE: u32 = 288;
pub(super) const MIB: u32 = 1 << 20;
pub(super) const ON: &str = "courier.route.codex=on\n";
pub(super) const READER: &str = "staff-s00000000007";
const SEND: &[&str] = &["send", "--to", "builder", "--urgent", "--text"];
const DEFAULT_TEXT: &str = "check the map";

// Keep the timer calls separate. Preserve the argument boundaries of each server call.
const MANAGER: &str = r#"
case "$*" in
    *cargo-courier-codex-*|*cargo_courier_codex.slice*) ;;
    *) timer=yes ;;
esac
if [ -z "$timer" ]; then
    cd "$HOME" || exit 1
    IFS='	'
    printf '%s\t%s\n' "${0##*/}" "$*" >> calls
    case "$2" in
        show)
            case "$4" in
                --property=ControlGroup) echo "ControlGroup=/../../..$HOME" ;;
                --property=MemoryMax,MemorySwapMax) file=limits ;;
                *) file=unit ;;
            esac ;;
        reset-failed) file="$XDG_STATE_HOME/cargo-courier/codex-servers.json"
            if [ -f "$file" ]; then
                while IFS= read -r line || [ -n "$line" ]; do echo "$line"; done < "$file" > at-reset
            fi
            [ ! -f refuse-reset ] || exit 1
            exit 0 ;;
        list-units) file=active ;;
        --quiet)
            file="$XDG_STATE_HOME/cargo-courier/codex-servers.json"
            while IFS= read -r line || [ -n "$line" ]; do echo "$line"; done < "$file" > at-launch
            if [ -p launch ] && [ -z "$SECOND_SENDER" ]; then
                exec 3< release || exit 1
                echo started > launch
                read -r answer <&3 || exit 1
                if [ -f deactivating ]; then
                    printf '\n%s loaded deactivating stop-sigterm Server\n' "${3#--unit=}" >> active
                fi
            fi
            [ ! -f fail ] || exit 1
            for word; do socket=${word#unix://}; done
            case "$socket" in "$XDG_RUNTIME_DIR"/cargo-courier-codex-*/s) ;; *) exit 1 ;; esac
            exec ln "$XDG_RUNTIME_DIR/ready" "$socket" ;;
    esac
    if [ -n "$file" ]; then
        while IFS= read -r line || [ -n "$line" ]; do echo "$line"; done < "$file"
    fi
    exit 0
fi
"#;

pub(super) struct Account {
    pub(super) machine: TemporaryMachine,
    pub(super) home:    PathBuf,
    pub(super) hash:    String,
    pub(super) history: PathBuf,
}

impl Account {
    pub(super) fn new(settings: &str) -> io::Result<Self> {
        let machine = TemporaryMachine::new(machine::THERE, env!("CARGO_BIN_EXE_cargo-courier"))?;
        for name in [machine::SYSTEMCTL, machine::SYSTEMD_RUN] {
            machine.add_program(name, &format!("{MANAGER}{}", machine::answers(name, "")))?;
        }
        machine.add_program("timeout", "exit 1")?;
        let paths = env::var_os("PATH").ok_or(io::ErrorKind::NotFound)?;
        let link = env::split_paths(&paths)
            .map(|dir| dir.join("ln"))
            .find(|path| path.is_file())
            .ok_or(io::ErrorKind::NotFound)?;
        symlink(link, machine.root().join("bin/ln"))?;
        fs::OpenOptions::new()
            .append(true)
            .open(machine.settings().join("send.conf"))?
            .write_all(settings.as_bytes())?;
        let home = machine.runtime().join(".codex");
        let thread = Uuid::now_v7();
        let date = Timestamp::now();
        let folder = home
            .join("sessions")
            .join(date.strftime("%Y/%m/%d").to_string());
        fs::create_dir_all(&folder)?;
        let history = folder.join(format!(
            "rollout-{}-{thread}.jsonl",
            date.strftime("%FT%H-%M-%S")
        ));
        fs::write(&history, "")?;
        staff_record::change_staff(&machine, |staff| {
            for row in staff["rows"].as_array_mut().into_iter().flatten() {
                if row["name"] == "builder" || row["name"] == "courier" {
                    row["home"] = json!(home);
                }
                if row["name"] == "builder" {
                    row["current_session"] = json!(thread.to_string());
                }
            }
        })?;
        staff_record::set_duties(
            &machine,
            &[
                ("courier", &["codex-delivery"]),
                ("reader", &[staff_record::OWNER_DUTY]),
            ],
        )?;
        let output = machine.run(&["staff-index", "build"], b"")?;
        assert!(output.status.success(), "{output:?}");
        let digest = Sha256::digest(home.as_os_str().as_encoded_bytes());
        let hash = format!(
            "{:016x}",
            u64::from_be_bytes(digest[..8].try_into().map_err(io::Error::other)?)
        );
        let account = Self {
            machine,
            home,
            hash,
            history,
        };
        fs::create_dir(
            account
                .socket()
                .parent()
                .ok_or(io::ErrorKind::InvalidInput)?,
        )?;
        fs::copy("/bin/sh", account.program())?;
        account.set("unit", "LoadState=not-found\nActiveState=inactive\n")?;
        account.set("calls", "")?;
        account.set("active", "")?;
        account.limits(&(DEFAULT_SLICE * MIB).to_string(), "0")?;
        account.server_limit(DEFAULT_SERVER)?;
        Ok(account)
    }

    pub(super) fn set(&self, name: &str, text: &str) -> io::Result<()> {
        fs::write(self.machine.root().join(name), text)
    }

    pub(super) fn server_group(&self) -> PathBuf {
        self.machine.root().join(format!("{}.service", self.unit()))
    }

    pub(super) fn server_limit(&self, mib: u32) -> io::Result<()> {
        let group = self.server_group();
        fs::create_dir_all(&group)?;
        fs::write(group.join("memory.max"), format!("{}\n", mib * MIB))
    }

    pub(super) fn limits(&self, bytes: &str, swap: &str) -> io::Result<()> {
        self.set(
            "limits",
            &format!("MemoryMax={bytes}\nMemorySwapMax={swap}\n"),
        )?;
        self.set("memory.max", &format!("{bytes}\n"))
    }

    pub(super) fn failed(
        &self,
        result: &str,
        status: u32,
        exit: u64,
        peak: &str,
    ) -> io::Result<()> {
        let answer = format!(
            "LoadState=loaded\nActiveState=failed\nResult={result}\n\
             ExecMainStatus={status}\nMemoryPeak={peak}\n\
             ExecMainStartTimestampMonotonic=1000000\nExecMainExitTimestampMonotonic={exit}\n"
        );
        self.set("unit", &answer)
    }

    pub(super) fn calls(&self) -> io::Result<String> {
        fs::read_to_string(self.machine.root().join("calls"))
    }

    pub(super) fn program(&self) -> PathBuf { self.machine.runtime().join("codex") }

    pub(super) fn unit(&self) -> String { format!("cargo-courier-codex-{}", self.hash) }

    pub(super) fn socket(&self) -> PathBuf { self.machine.runtime().join(self.unit()).join("s") }

    pub(super) fn record(&self) -> PathBuf {
        self.machine
            .state()
            .join("cargo-courier/codex-servers.json")
    }

    pub(super) fn client(&self) -> io::Result<Client> {
        let process = Command::new(self.program())
            .args([
                "-c",
                r#"exec 3>>"$HISTORY" || exit 1; printf .; read -r finish"#,
            ])
            .env_clear()
            .env("CODEX_HOME", &self.home)
            .env("HISTORY", &self.history)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut client = Client(process);
        let mut ready = [0];
        client
            .0
            .stdout
            .as_mut()
            .ok_or(io::ErrorKind::BrokenPipe)?
            .read_exact(&mut ready)?;
        Ok(client)
    }

    pub(super) fn server(&self, behavior: Behavior) -> io::Result<CodexServer> {
        CodexServer::start(&self.machine.runtime().join("ready"), behavior, &[])
    }

    pub(super) fn direct(&self) -> Command { self.direct_with_text(DEFAULT_TEXT) }

    pub(super) fn direct_with_text(&self, text: &str) -> Command {
        let mut command = self.machine.command(SEND);
        command
            .arg(text)
            .env("CODEX_THREAD_ID", "00000000-0000-4000-8000-00000000000a")
            .stdin(Stdio::null());
        command
    }

    pub(super) fn stored(&self) -> io::Result<Output> {
        self.machine
            .command(SEND)
            .arg(DEFAULT_TEXT)
            .args(["--from", "tester"])
            .output()
    }
}

pub(super) struct Client(Child);

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
