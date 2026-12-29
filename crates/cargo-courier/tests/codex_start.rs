//! The Linux Codex route when the account has no server.

#![cfg(target_os = "linux")]

#[path = "support/codex_launch.rs"]
mod codex_launch;
#[path = "support/codex_server.rs"]
mod codex_server;
#[path = "support/codex_unit.rs"]
mod codex_unit;
#[path = "support/folder.rs"]
mod folder;
#[path = "support/machine.rs"]
mod machine;
#[path = "support/short_folder.rs"]
mod short_folder;
#[path = "support/staff_record.rs"]
mod staff_record;
#[path = "support/temporary_machine.rs"]
mod temporary_machine;

use std::fs;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::process::Output;
use std::process::Stdio;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

use codex_server::Behavior;
use codex_server::CodexServer;
use codex_server::QUEUE_ADD;
use codex_unit::Account;
use codex_unit::DEFAULT_SECONDS;
use codex_unit::DEFAULT_SERVER;
use codex_unit::DEFAULT_SLICE;
use codex_unit::MIB;
use codex_unit::ON;
use codex_unit::READER;
use jiff::Timestamp;
use machine::BUILDER;
use serde_json::Value;
use serde_json::json;

const DISABLE: &str = "remoteControl/disable";
const FULL: &str = "FAILED: all places for Codex servers are in use";
const GROUP: &str = "systemctl --user show cargo_courier_codex.slice --property=ControlGroup";
const LIMITS: &str =
    "systemctl --user show cargo_courier_codex.slice --property=MemoryMax,MemorySwapMax";
const LIST: &str = "systemctl --user list-units --plain --no-legend --state=active,activating,deactivating cargo-courier-codex-*.service";
const NO_SERVER: &str = "FAILED: no server is proved to own the conversation";
const PAUSE: &str =
    "FAILED: the Codex server of this account ended 3 times; the next start is possible at ";
const SLICE: &str = "cargo_courier_codex.slice";
const TASKS: u32 = 256;

fn outcome(output: &Output, code: i32, line: &str) {
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    assert!(output.stdout.starts_with(line.as_bytes()), "{output:?}");
}

fn read(path: &Path) -> io::Result<Value> { Ok(serde_json::from_slice(&fs::read(path)?)?) }

fn show(account: &Account) -> String {
    format!(
        "systemctl --user show {}.service --property=LoadState,ActiveState,Result,ExecMainStatus,MemoryPeak,ExecMainStartTimestampMonotonic,ExecMainExitTimestampMonotonic",
        account.unit()
    )
}

fn assert_start(account: &Account, call: &str, seconds: u32, mib: u32) {
    let name = account.unit();
    let folder = account.machine.runtime().join(&name);
    let words: Vec<_> = call.split('\t').collect();
    assert_eq!(
        &words[..5],
        [
            "systemd-run",
            "--user",
            "--quiet",
            &format!("--unit={name}.service"),
            &format!("--slice={SLICE}")
        ]
    );
    let mut properties = vec![
        format!("MemoryMax={}", mib * MIB),
        format!("MemoryHigh={}", mib * MIB * 7 / 8),
        format!("TasksMax={TASKS}"),
        format!("RuntimeMaxSec={}", seconds + 30),
        format!("RuntimeDirectory={name}"),
        format!("ReadWritePaths={}", folder.display()),
    ];
    properties.extend(
        [
            "MemorySwapMax=0",
            "OOMPolicy=kill",
            "LimitCORE=0",
            "SuccessExitStatus=124",
            "TimeoutStopSec=5",
            "Restart=no",
            "KillMode=control-group",
            "PrivateNetwork=yes",
            "RuntimeDirectoryMode=0700",
            "StandardOutput=null",
            "StandardError=null",
            "ReadOnlyPaths=/run /dev/shm",
        ]
        .map(String::from),
    );
    let tail = 5 + properties.len();
    let mut actual: Vec<_> = words[5..tail].to_vec();
    let mut expected: Vec<_> = properties
        .iter()
        .map(|property| format!("--property={property}"))
        .collect();
    actual.sort_unstable();
    expected.sort_unstable();
    assert_eq!(actual, expected);
    assert_eq!(
        &words[tail..],
        [
            format!("--setenv=CODEX_HOME={}", account.home.display()),
            account
                .machine
                .root()
                .join("bin/timeout")
                .display()
                .to_string(),
            "--kill-after=5".into(),
            seconds.to_string(),
            account.program().display().to_string(),
            "app-server".into(),
            "--listen".into(),
            format!("unix://{}", account.socket().display())
        ]
    );
}

fn assert_delivery(server: &CodexServer) {
    // The fixture refuses unknown methods. This refusal must permit the queue request.
    assert_eq!(server.received(DISABLE), [json!({"ephemeral":true})]);
    let requests = server.received(QUEUE_ADD);
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(
        requests[0]["input"][0]["text"]
            .as_str()
            .is_some_and(|text| text.contains("check the map"))
    );
}

#[test]
fn a_start_checks_the_slice_and_uses_the_client_program() -> io::Result<()> {
    let defaults = (DEFAULT_SECONDS, DEFAULT_SERVER, DEFAULT_SLICE, 512);
    for (settings, (seconds, mib, slice, tasks)) in [
        ("", defaults),
        (
            "courier.codex.server_memory_mib=192\ncourier.codex.all_servers_memory_mib=223\n",
            defaults,
        ),
        (
            "courier.codex.server_minutes=7\ncourier.codex.server_memory_mib=160\ncourier.codex.all_servers_memory_mib=640\n",
            (7 * 60, 160, 640, 768),
        ),
    ] {
        let total = slice * MIB;
        let account = Account::new(&format!("{ON}{settings}"))?;
        account.limits(&total.to_string(), "0")?;
        account.server_limit(mib)?;
        let client = account.client()?;
        let server = account.server(Behavior::Complete(account.history.clone()))?;
        outcome(&account.direct().output()?, 0, "SENT: ");
        assert_delivery(&server);
        let calls = account.calls()?;
        let lines: Vec<_> = calls.lines().collect();
        assert_eq!(lines.len(), 7, "{calls}");
        let set = format!(
            "systemctl --user set-property --runtime {SLICE} MemoryMax={total} MemorySwapMax=0 TasksMax={tasks}"
        );
        assert_eq!(
            lines[..4]
                .iter()
                .map(|line| line.replace('\t', " "))
                .collect::<Vec<_>>(),
            [show(&account), LIST.into(), set, LIMITS.into()]
        );
        assert_start(&account, lines[4], seconds, mib);
        assert_eq!(lines[5].replace('\t', " "), GROUP);
        assert_eq!(lines[6].replace('\t', " "), GROUP);
        drop(client);
    }
    Ok(())
}

#[test]
fn the_account_socket_takes_priority_over_the_unit_socket() -> io::Result<()> {
    let account = Account::new(ON)?;
    let client = account.client()?;
    prior_ends(&account, 2)?;
    let before = fs::read(account.record())?;
    let folder = account.home.join("app-server-control");
    fs::create_dir(&folder)?;
    let owner = CodexServer::start(
        &folder.join("app-server-control.sock"),
        Behavior::Complete(account.history.clone()),
        &[],
    )?;
    let unit = CodexServer::start(&account.socket(), Behavior::Accept, &[])?;
    outcome(&account.direct().output()?, 0, "SENT: ");
    assert_eq!(owner.received(QUEUE_ADD).len(), 1);
    assert_eq!(unit.received("initialize"), [] as [Value; 0]);
    assert_eq!(owner.received(DISABLE), [] as [Value; 0]);
    assert_eq!(fs::read(account.record())?, before);
    assert_eq!(account.calls()?, "");
    drop(client);
    Ok(())
}

#[test]
fn only_one_proved_client_with_a_program_can_start_a_server() -> io::Result<()> {
    let account = Account::new(ON)?;
    outcome(&account.direct().output()?, 3, NO_SERVER);
    let first = account.client()?;
    let second = account.client()?;
    outcome(&account.direct().output()?, 3, "FAILED: ");
    drop(second);
    fs::remove_file(account.program())?;
    outcome(&account.direct().output()?, 3, NO_SERVER);
    assert_eq!(account.calls()?, "");
    drop(first);

    let off = Account::new("")?;
    let client = off.client()?;
    outcome(&off.direct().output()?, 3, "FAILED: the codex route is off");
    assert_eq!(off.calls()?, "");
    drop(client);
    Ok(())
}

#[test]
fn wrong_limits_prevent_delivery_and_stop_new_or_existing_units() -> io::Result<()> {
    enum Fault {
        Manager(String),
        Slice,
        Server,
        MissingServerLimit,
    }

    let bytes = DEFAULT_SLICE * MIB;
    for (fault, running) in [
        (
            Fault::Manager(format!("MemoryMax={}\nMemorySwapMax=0\n", bytes + 1)),
            false,
        ),
        (
            Fault::Manager(format!("MemoryMax={bytes}\nMemorySwapMax=1\n")),
            false,
        ),
        (Fault::Slice, false),
        (Fault::Slice, true),
        (Fault::Server, false),
        (Fault::Server, true),
        (Fault::MissingServerLimit, false),
        (Fault::MissingServerLimit, true),
    ] {
        let account = Account::new(ON)?;
        let client = account.client()?;
        let server = account.server(Behavior::Complete(account.history.clone()))?;
        if running {
            fs::hard_link(account.machine.runtime().join("ready"), account.socket())?;
        }
        match &fault {
            Fault::Manager(answer) => account.set("limits", answer)?,
            Fault::Slice => account.set("memory.max", "max\n")?,
            Fault::Server => account.server_limit(DEFAULT_SLICE)?,
            Fault::MissingServerLimit => {
                fs::remove_file(account.server_group().join("memory.max"))?;
            },
        }
        outcome(&account.direct().output()?, 3, NO_SERVER);
        let calls = account.calls()?.replace('\t', " ");
        let lines: Vec<_> = calls.lines().collect();
        if matches!(fault, Fault::Manager(_)) {
            assert_eq!(lines.len(), 4, "{calls}");
            assert_eq!(lines[3], LIMITS);
            assert!(!calls.contains("systemd-run"), "{calls}");
        } else if running {
            let stop = format!("systemctl --user stop {}.service", account.unit());
            assert_eq!(lines, [GROUP, stop.as_str()]);
        } else {
            assert_eq!(lines.len(), 7, "{calls}");
            assert!(lines[4].starts_with("systemd-run "), "{calls}");
            assert_eq!(lines[5], GROUP);
            assert_eq!(
                lines[6],
                format!("systemctl --user stop {}.service", account.unit())
            );
            let rows = read(&account.record())?;
            assert_eq!(rows[0]["start"], "settled");
            let last = &rows[0]["ends"]["last"];
            assert_eq!(last["count"], 1);
            assert_eq!(last["cause"], "wrong memory limit");
        }
        assert_no_delivery(&server);
        drop(client);
    }
    Ok(())
}

fn assert_no_delivery(server: &CodexServer) {
    assert_eq!(server.received("initialize"), [] as [Value; 0]);
    assert_eq!(server.received(QUEUE_ADD), [] as [Value; 0]);
    assert_eq!(server.received(DISABLE), [] as [Value; 0]);
}

#[test]
fn a_missing_server_group_leaves_the_cause_for_the_next_start() -> io::Result<()> {
    let account = Account::new(ON)?;
    let client = account.client()?;
    let server = account.server(Behavior::Complete(account.history.clone()))?;
    fs::remove_dir_all(account.server_group())?;
    outcome(&account.direct().output()?, 3, NO_SERVER);
    assert_no_delivery(&server);
    let stop = format!("systemctl --user stop {}.service", account.unit());
    let checks = format!("{GROUP}\n{stop}\n");
    assert!(account.calls()?.replace('\t', " ").ends_with(&checks));
    assert_eq!(assert_open(&account)?[0]["ends"], "none");

    let before = fs::read(account.record())?;
    let retry = |expected: &str| -> io::Result<()> {
        account.set("calls", "")?;
        outcome(&account.direct().output()?, 3, NO_SERVER);
        assert_no_delivery(&server);
        assert_eq!(account.calls()?.replace('\t', " "), expected);
        assert_eq!(fs::read(account.record())?, before);
        Ok(())
    };

    // The socket still accepts connections after the first stop request.
    retry(&checks)?;

    // Without a socket, prepare reads the state of the active unit.
    fs::remove_file(account.socket())?;
    account.set("unit", "LoadState=loaded\nActiveState=active\n")?;
    retry(&format!("{}\n{checks}", show(&account)))?;

    account.failed("oom-kill", 9, 2_000_000, "54321")?;
    account.server_limit(DEFAULT_SERVER)?;
    outcome(&account.direct().output()?, 0, "SENT: ");
    assert_delivery(&server);
    let reset = read(&account.machine.root().join("at-reset"))?;
    assert_eq!(reset[0]["start"], "settled");
    let last = &reset[0]["ends"]["last"];
    assert_eq!(last["count"], 1);
    assert_eq!(last["cause"], "oom-kill, status 9");
    let launch = read(&account.machine.root().join("at-launch"))?;
    assert_eq!(launch[0]["start"]["open"]["seconds"], DEFAULT_SECONDS);
    assert_eq!(launch[0]["ends"], reset[0]["ends"]);
    drop(client);
    Ok(())
}

#[test]
fn three_stops_for_a_wrong_memory_limit_start_the_pause() -> io::Result<()> {
    let account = Account::new(&format!("{ON}courier.codex.server_minutes=1\n"))?;
    let client = account.client()?;
    let server = account.server(Behavior::Accept)?;
    account.set("memory.max", "max\n")?;
    for count in 1..=3 {
        // A direct failure would open a general alert before the third stop.
        if count < 3 {
            outcome(&account.stored()?, 0, "KEPT: ");
            assert_eq!(account.machine.pending(READER)?, [] as [PathBuf; 0]);
        } else {
            outcome(&account.direct().output()?, 3, PAUSE);
        }
        let launch = read(&account.machine.root().join("at-launch"))?;
        assert_eq!(launch[0]["start"]["open"]["seconds"], 60);
        let rows = read(&account.record())?;
        assert_eq!(rows[0]["start"], "settled");
        let last = &rows[0]["ends"]["last"];
        assert_eq!(last["count"], count);
        assert_eq!(last["cause"], "wrong memory limit");
        assert_eq!(last["peak"], "unknown");
        // The stopped unit loses its socket before the next attempt.
        fs::remove_file(account.socket())?;
    }
    assert_alert(&account, "wrong memory limit", "unknown")?;
    outcome(&account.direct().output()?, 3, PAUSE);
    assert_alert(&account, "wrong memory limit", "unknown")?;
    let calls = account.calls()?;
    assert_eq!(calls.matches("systemd-run").count(), 3);
    assert_eq!(calls.matches("stop\t").count(), 3);
    assert_eq!(server.received("initialize"), [] as [Value; 0]);
    drop(client);
    Ok(())
}

fn assert_kept(account: &Account, output: &Output) -> io::Result<()> {
    outcome(output, 0, "KEPT: ");
    assert_eq!(account.machine.pending(BUILDER)?.len(), 1);
    let mailbox = account.machine.mailbox(BUILDER);
    let index = read(&mailbox.join("index.json"))?;
    assert_eq!(index["entries"][0]["state"], "pending", "{index}");
    assert_eq!(fs::read_dir(mailbox.join("delivery"))?.count(), 0);
    Ok(())
}

fn fill(account: &Account, count: usize) -> io::Result<()> {
    let units = (0..count)
        .map(|id| format!("cargo-courier-codex-{id:016x}.service loaded active running Server"))
        .collect::<Vec<_>>();
    account.set("active", &units.join("\n"))
}

#[test]
fn a_full_slice_refuses_a_start_and_uses_no_try() -> io::Result<()> {
    let slice = DEFAULT_SERVER * 3 + 32;
    let account = Account::new(&format!(
        "{ON}courier.codex.all_servers_memory_mib={slice}\n"
    ))?;
    account.limits(&(slice * MIB).to_string(), "0")?;
    let client = account.client()?;
    fill(&account, 3)?;
    outcome(&account.direct().output()?, 3, FULL);
    assert_kept(&account, &account.stored()?)?;
    let pair = format!("{}\n{LIST}\n", show(&account));
    assert_eq!(account.calls()?.replace('\t', " "), pair.repeat(2));
    assert_eq!(account.machine.pending(READER)?.len(), 1);

    fill(&account, 2)?;
    let server = account.server(Behavior::Complete(account.history.clone()))?;
    outcome(&account.direct().output()?, 0, "SENT: ");
    assert_delivery(&server);
    assert_eq!(account.calls()?.matches("systemd-run").count(), 1);
    drop(client);
    Ok(())
}

fn save(account: &Account, text: &str) -> io::Result<()> {
    fs::create_dir_all(account.machine.state().join("cargo-courier"))?;
    fs::write(account.record(), text)
}

fn prior_ends(account: &Account, count: u32) -> io::Result<()> {
    previous_failure(account, count, 2, &json!("settled"))
}

fn open_start(seconds: u32) -> Value {
    json!({"open": {"time": Timestamp::now().to_string(), "seconds": seconds}})
}

fn previous_failure(account: &Account, count: u32, hours: u64, start: &Value) -> io::Result<()> {
    let time = Timestamp::now()
        .checked_sub(Duration::from_hours(hours))
        .map_err(io::Error::other)?;
    let rows = json!([{
        "hash": account.hash,
        "start": start,
        "ends": {"last": {
            "count": count,
            "time": format!("{time:.0}"),
            "cause": "start failed",
            "peak": "unknown"
        }}
    }]);
    save(account, &rows.to_string())
}

#[test]
fn only_early_ends_count_before_reset() -> io::Result<()> {
    let lifetime = u64::from(DEFAULT_SECONDS + 1) * 1_000_000;
    for (result, status, exit, count) in [
        ("oom-kill", 9, 2_000_000, 2),
        ("signal", 15, 2_000_000, 2),
        ("exit-code", 1, 2_000_000, 2),
        ("signal", 9, lifetime, 1),
        ("timeout", 9, lifetime + 30_000_000, 1),
    ] {
        let account = Account::new(&format!("{ON}courier.codex.server_minutes=45\n"))?;
        let client = account.client()?;
        previous_failure(&account, 1, 2, &open_start(DEFAULT_SECONDS))?;
        account.failed(result, status, exit, "54321")?;
        fill(&account, 2)?;
        assert_kept(&account, &account.stored()?)?;
        let calls = account.calls()?.replace('\t', " ");
        assert_eq!(
            calls,
            format!(
                "{}\nsystemctl --user reset-failed {}.service\n{LIST}\n",
                show(&account),
                account.unit()
            )
        );
        let rows = read(&account.record())?;
        assert_eq!(read(&account.machine.root().join("at-reset"))?, rows);
        assert_eq!(rows[0]["start"], "settled");
        assert_eq!(rows[0]["ends"]["last"]["count"], count, "{result} {rows}");
        if count == 2 {
            assert_eq!(
                rows[0]["ends"]["last"]["cause"],
                format!("{result}, status {status}")
            );
            assert_eq!(rows[0]["ends"]["last"]["peak"], 54321);
        }
        assert_eq!(account.machine.pending(READER)?, [] as [PathBuf; 0]);
        drop(client);
    }
    Ok(())
}

fn assert_alert(account: &Account, cause: &str, peak: &str) -> io::Result<()> {
    let alerts = account.machine.pending(READER)?;
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    let text = fs::read_to_string(&alerts[0])?;
    assert!(
        text.contains(&format!(
            "The Codex server of {} ended 3 times.",
            account.home.display()
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!("The cause was {cause}. The peak was {peak}.")),
        "{text}"
    );
    Ok(())
}

#[test]
fn the_third_end_opens_one_alert_and_a_failed_restart_renews_the_pause() -> io::Result<()> {
    for (peak, recorded, description) in [
        ("54321", json!(54321), "54321 bytes"),
        ("[not set]", json!("unknown"), "unknown"),
    ] {
        let hours = if peak == "54321" { 1 } else { 168 };
        let account = Account::new(&format!("{ON}courier.codex.server_pause_hours={hours}\n"))?;
        let client = account.client()?;
        previous_failure(&account, 2, 2, &open_start(DEFAULT_SECONDS))?;
        account.failed("oom-kill", 9, 2_000_000, peak)?;
        if peak == "54321" {
            outcome(&account.direct().output()?, 3, PAUSE);
        } else {
            assert_kept(&account, &account.stored()?)?;
        }
        assert_alert(&account, "oom-kill, status 9", description)?;
        let rows = read(&account.record())?;
        assert_eq!(rows[0]["ends"]["last"]["count"], 3);
        assert_eq!(rows[0]["ends"]["last"]["peak"], recorded);
        let calls = account.calls()?;
        assert!(
            calls.contains("reset-failed") && !calls.contains("systemd-run"),
            "{calls}"
        );
        account.set("unit", "LoadState=not-found\nActiveState=inactive\n")?;
        outcome(&account.direct().output()?, 3, PAUSE);
        let later = account.calls()?;
        assert_eq!(
            later
                .strip_prefix(&calls)
                .unwrap_or_default()
                .replace('\t', " "),
            format!("{}\n", show(&account))
        );
        assert_alert(&account, "oom-kill, status 9", description)?;

        previous_failure(&account, 3, hours + 1, &json!("settled"))?;
        account.set("fail", "")?;
        outcome(&account.direct().output()?, 3, PAUSE);
        let failed = read(&account.record())?;
        assert_eq!(failed[0]["ends"]["last"]["count"], 4);
        assert_eq!(failed[0]["ends"]["last"]["cause"], "start failed");
        assert_eq!(failed[0]["ends"]["last"]["peak"], "unknown");
        outcome(&account.direct().output()?, 3, PAUSE);
        assert_eq!(account.calls()?.matches("systemd-run").count(), 1);
        assert_alert(&account, "oom-kill, status 9", description)?;
        drop(client);
    }
    Ok(())
}

#[test]
fn a_pause_alone_opens_no_alert() -> io::Result<()> {
    let account = Account::new(ON)?;
    let client = account.client()?;
    prior_ends(&account, 3)?;
    let rows = read(&account.record())?;
    let end = rows[0]["ends"]["last"]["time"]
        .as_str()
        .ok_or(io::ErrorKind::InvalidData)?
        .parse::<Timestamp>()
        .map_err(io::Error::other)?;
    let until = end
        .checked_add(Duration::from_hours(6))
        .map_err(io::Error::other)?;
    let line = format!("{PAUSE}{} UTC\n", until.strftime("%Y-%m-%d %H:%M:%S"));
    outcome(&account.direct().output()?, 3, &line);
    assert_kept(&account, &account.stored()?)?;
    assert_eq!(account.machine.pending(READER)?, [] as [PathBuf; 0]);
    assert_eq!(
        account.calls()?.replace('\t', " "),
        format!("{}\n", show(&account)).repeat(2)
    );
    drop(client);
    Ok(())
}

fn assert_open(account: &Account) -> io::Result<Value> {
    let rows = read(&account.record())?;
    assert_eq!(rows.as_array().map(Vec::len), Some(1), "{rows}");
    assert_eq!(rows[0]["hash"], account.hash);
    let start = &rows[0]["start"]["open"];
    assert_eq!(start["seconds"], DEFAULT_SECONDS);
    start["time"]
        .as_str()
        .ok_or(io::ErrorKind::InvalidData)?
        .parse::<Timestamp>()
        .map_err(io::Error::other)?;
    Ok(rows)
}

#[test]
fn an_accepted_message_clears_only_the_ends_before_a_receipt() -> io::Result<()> {
    let account = Account::new(ON)?;
    let client = account.client()?;
    prior_ends(&account, 2)?;
    let history = account.history.clone();
    let server = CodexServer::start_with(
        &account.machine.runtime().join("ready"),
        Behavior::Accept,
        &[],
        move |stream, _, request, answer| {
            if request["method"] == QUEUE_ADD {
                // The replacement ends the receipt check without a receipt.
                fs::rename(&history, history.with_extension("original"))?;
                fs::write(&history, "")?;
            }
            codex_server::write_reply(stream, request, answer)
        },
    )?;
    let output = account.direct().output()?;
    outcome(&output, 0, "SENT: ");
    assert!(String::from_utf8_lossy(&output.stdout).contains("SEND_STATE: submitted"));
    assert_delivery(&server);
    let before = read(&account.machine.root().join("at-launch"))?;
    assert_eq!(before[0]["ends"]["last"]["count"], 2);
    let after = assert_open(&account)?;
    assert_eq!(after[0]["start"], before[0]["start"]);
    assert_eq!(after[0]["ends"], "none");
    drop(client);
    Ok(())
}

#[test]
fn a_start_replaces_a_damaged_or_oversized_record() -> io::Result<()> {
    for text in [
        "[{".to_owned(),
        "[{}]".to_owned(),
        format!("[]{}", " ".repeat(16 * 1024)),
    ] {
        let account = Account::new(ON)?;
        let client = account.client()?;
        save(&account, &text)?;
        let server = account.server(Behavior::Complete(account.history.clone()))?;
        outcome(&account.direct().output()?, 0, "SENT: ");
        assert_delivery(&server);
        assert_eq!(account.calls()?.matches("systemd-run").count(), 1);
        assert_eq!(assert_open(&account)?[0]["ends"], "none");
        drop(client);
    }
    Ok(())
}

#[test]
fn a_failed_reset_does_not_count_the_same_end_twice() -> io::Result<()> {
    let account = Account::new(ON)?;
    let client = account.client()?;
    previous_failure(&account, 1, 2, &open_start(DEFAULT_SECONDS))?;
    account.failed("signal", 9, 2_000_000, "12345")?;
    account.set("refuse-reset", "")?;
    for _ in 0..2 {
        outcome(&account.direct().output()?, 3, "FAILED: ");
        let rows = read(&account.record())?;
        assert_eq!(rows[0]["start"], "settled");
        assert_eq!(rows[0]["ends"]["last"]["count"], 2);
        assert_eq!(read(&account.machine.root().join("at-reset"))?, rows);
    }
    let calls = account.calls()?;
    assert_eq!(calls.matches("reset-failed").count(), 2);
    assert!(!calls.contains("systemd-run"), "{calls}");
    drop(client);
    Ok(())
}

#[test]
fn three_clean_exits_before_the_socket_appears_start_the_pause() -> io::Result<()> {
    let account = Account::new(ON)?;
    let client = account.client()?;
    for starts in 1..=3 {
        // Each interrupted sender leaves its count in the mailbox.
        let text = format!("check map {starts:03}");
        codex_launch::interrupt(&account, &mut account.direct_with_text(&text))?;
        let rows = assert_open(&account)?;
        if starts == 1 {
            assert_eq!(rows[0]["ends"], "none");
        } else {
            assert_eq!(rows[0]["ends"]["last"]["count"], starts - 1);
        }
        account.set(
            "unit",
            "LoadState=loaded\nActiveState=inactive\nResult=success\nExecMainStatus=0\n",
        )?;
    }
    for _ in 0..2 {
        outcome(&account.direct().output()?, 3, PAUSE);
        let rows = read(&account.record())?;
        assert_eq!(rows[0]["start"], "settled");
        let last = &rows[0]["ends"]["last"];
        assert_eq!(last["count"], 3);
        assert_eq!(last["cause"], "ended with no error");
        assert_eq!(last["peak"], "unknown");
    }
    assert_eq!(account.calls()?.matches("systemd-run").count(), 3);
    drop(client);
    Ok(())
}

#[test]
fn a_late_socket_disables_remote_control_before_the_thread_requests() -> io::Result<()> {
    let account = Account::new(ON)?;
    let client = account.client()?;
    codex_launch::interrupt(&account, &mut account.direct())?;
    let before = assert_open(&account)?;
    account.set("calls", "")?;
    let disabled = AtomicBool::new(false);
    let server = CodexServer::start_with(
        &account.socket(),
        Behavior::Complete(account.history.clone()),
        &[],
        move |stream, _, request, answer| {
            let method = request["method"].as_str().unwrap_or_default();
            if method == DISABLE {
                disabled.store(true, Ordering::Relaxed);
            }
            if method.starts_with("thread/") {
                assert!(disabled.load(Ordering::Relaxed), "{request}");
            }
            codex_server::write_reply(stream, request, answer)
        },
    )?;
    outcome(&account.direct().output()?, 0, "SENT: ");
    assert_delivery(&server);
    assert_eq!(
        account.calls()?.replace('\t', " "),
        format!("{GROUP}\n").repeat(2)
    );
    assert_eq!(read(&account.record())?, before);
    drop(client);
    Ok(())
}

#[test]
fn two_accounts_compete_for_the_last_place() -> io::Result<()> {
    let first = Account::new(ON)?;
    let second = Account::new(ON)?;
    let clients = (first.client()?, second.client()?);
    let server = first.server(Behavior::Complete(first.history.clone()))?;
    fill(&first, 1)?;
    first.set("deactivating", "")?;

    // Share the service manager and the runtime lock. Each account keeps its own staff file.
    let mut command = second.direct();
    command
        .env("HOME", first.machine.root())
        .env("XDG_RUNTIME_DIR", first.machine.runtime())
        .env("CODEX_THREAD_ID", "00000000-0000-4000-8000-00000000000b")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (sent, refused) = codex_launch::together(&first, &mut command)?;
    outcome(&sent, 0, "SENT: ");
    outcome(&refused, 3, FULL);
    assert_delivery(&server);
    let calls = first.calls()?.replace('\t', " ");
    assert!(calls.contains(&show(&second)), "{calls}");
    assert_eq!(calls.matches(LIST).count(), 2, "{calls}");
    assert_eq!(calls.matches("systemd-run").count(), 1, "{calls}");
    drop(clients);
    Ok(())
}

#[test]
fn two_senders_share_one_start() -> io::Result<()> {
    for state in ["state", "other-state"] {
        let account = Account::new(&format!("{ON}courier.slots.urgent=2\n"))?;
        let client = account.client()?;
        let server = account.server(Behavior::Complete(account.history.clone()))?;
        let second_state = account.machine.root().join(state);
        if second_state != account.machine.state() {
            let index = account
                .machine
                .command(&["staff-index", "build"])
                .env("XDG_STATE_HOME", &second_state)
                .output()?;
            assert!(index.status.success(), "{index:?}");
        }
        let mut second = account.direct();
        second
            .env("CODEX_THREAD_ID", "00000000-0000-4000-8000-00000000000b")
            .env("XDG_STATE_HOME", second_state)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (first, second) = codex_launch::together(&account, &mut second)?;
        outcome(&first, 0, "SENT: ");
        outcome(&second, 0, "SENT: ");
        assert_eq!(account.calls()?.matches("systemd-run").count(), 1);
        assert_eq!(server.received(DISABLE), vec![json!({"ephemeral":true}); 2]);
        let requests = server.received(QUEUE_ADD);
        assert_eq!(requests.len(), 2, "{requests:?}");
        assert_ne!(
            requests[0]["clientUserMessageId"],
            requests[1]["clientUserMessageId"]
        );
        drop(client);
    }
    Ok(())
}
