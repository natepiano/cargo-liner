use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;

use super::arguments::Arguments;
use super::arguments::HUMAN;
use super::arguments::KEY;
use super::arguments::PROGRAM_OPTION;
use super::arguments::REPEAT_MINUTES;
use super::arguments::SEND_OPTIONS;
use super::arguments::TEXT;
use super::arguments::TO;
use super::arguments::URGENT;
use super::output;
use crate::config::SettingFault;
use crate::config::Settings;
use crate::constants::HELP_OPTION;
use crate::constants::HOOK;
use crate::constants::PROGRAM;
use crate::constants::READ;
use crate::constants::VERSION_OPTION;
use crate::constants::WAIT;
#[cfg(target_os = "linux")]
use crate::hook;
use crate::journal;
use crate::notice;
use crate::outcome::Outcome;
use crate::outcome::Problem;
use crate::read;
use crate::routing::Caller;
use crate::send;
use crate::status;

const STATUS: &str = "status";
const SEND: &str = "send";
enum Command {
    Read,
    Status,
}

fn usage() -> String {
    format!(
        "Usage: {PROGRAM} <command> [options]
  {SEND} {TO} NAME [{PROGRAM_OPTION} VALUE [{KEY} KEY [{REPEAT_MINUTES} N]]] [{URGENT}] [{HUMAN}] [{TEXT} TEXT]   Saves one message from standard input or {TEXT}.
  {READ}   Prints due mail and archives it. Moves invalid mail to damaged/.
  {STATUS} ID   Shows waiting, read or unknown mail. Changes no mailbox.
  {HOOK}   Only for the hook entries: saves the prompt time and starts the waiter.
  {WAIT}   Only for hook: waits beside the agent and wakes it when mail is due.

Give {PROGRAM_OPTION} a program name or a file path.
Use {STATUS} {KEY} KEY {PROGRAM_OPTION} VALUE {TO} MEMBER to find the newest matching message without changing files.
Routine mail waits for the quiet period. {HUMAN} permits repeated urgent mail without a key.
With valid settings, {STATUS} ID clears the settings-notice mark."
    )
}

pub(crate) fn run(mut words: impl Iterator<Item = OsString>) -> ExitCode {
    let first = words.next();
    let command = match first.as_deref().and_then(|word| word.to_str()) {
        Some(HELP_OPTION) => return output::information(usage()),
        Some(VERSION_OPTION) => {
            return output::information(format_args!("{PROGRAM} {}", env!("CARGO_PKG_VERSION")));
        },
        Some(SEND) => {
            return report(send_mail(
                &Arguments::new(words),
                Path::new(journal::SOCKET),
            ));
        },
        Some(STATUS) => Command::Status,
        #[cfg(target_os = "linux")]
        Some(HOOK) => return hook::run(&Arguments::new(words), load_settings),
        #[cfg(not(target_os = "linux"))]
        Some(HOOK) => {
            output::error(format_args!("{PROGRAM} hook needs Linux"));
            return Outcome::Failed.exit();
        },
        Some(READ) => Command::Read,
        _ => {
            let reason = first.as_deref().map_or_else(
                || "no command given".to_owned(),
                |word| format!("unknown command {}", word.to_string_lossy()),
            );
            output::error(Outcome::Refused.line(reason));
            output::error(usage());
            return Outcome::Refused.exit();
        },
    };
    let args = Arguments::new(words);
    if matches!(command, Command::Status) && args.has_options() {
        return report(status::by_key(&args));
    }
    let settings = load_settings().map_err(|fault| {
        if !matches!(command, Command::Status) {
            notice::settings(&fault, Caller::for_read());
        }
        Problem::refuse(fault)
    });
    match command {
        Command::Status => report(settings.and_then(|settings| status::run(&args, &settings))),
        Command::Read => match settings.and_then(|settings| read::run(&args, &settings)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                let outcome = error.outcome();
                output::error(outcome.line(error));
                outcome.exit()
            },
        },
    }
}

fn report(result: Result<(Outcome, String), Problem>) -> ExitCode {
    result.map_or_else(
        |error| output::report(error.outcome(), error),
        |(outcome, detail)| output::report(outcome, detail),
    )
}

fn send_mail(args: &Arguments, socket: &Path) -> Result<(Outcome, String), Problem> {
    let options = args.read(&SEND_OPTIONS)?;
    options.no_words()?;
    let caller = Caller::for_send(&options)?;
    let repeat = send::RepeatPolicy::read(&options, &caller)?;
    if !matches!(caller, Caller::Agent(_)) {
        let to = options.required(TO)?;
        let input = send::ProgramInput::read(&options)?;
        let settings = load_settings();
        if let Err(fault) = &settings {
            notice::settings(fault, Ok(caller.clone()));
        }
        return Ok(send::program(
            &options,
            &caller,
            repeat,
            to,
            input,
            settings.as_ref(),
            socket,
        ));
    }
    let settings = match load_settings() {
        Ok(settings) => settings,
        Err(fault) => {
            notice::settings(&fault, Ok(caller));
            return Err(Problem::refuse(fault));
        },
    };
    send::agent(&options, &settings, &caller, socket)
}

fn load_settings() -> Result<Settings, SettingFault> {
    let settings = Settings::load()?;
    if let Err(error) = notice::clear_settings() {
        output::error(format_args!("cannot clear the settings notice: {error}"));
    }
    Ok(settings)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::env;
    use std::ffi::OsString;
    use std::fs;
    use std::io;
    use std::os::unix::net::UnixDatagram;
    use std::path::Path;
    use std::process::ExitCode;

    use serde_json::Value;

    use super::Arguments;
    use super::send_mail;
    use crate::config::MAX_BODY_BYTES;
    use crate::machine::Machine;
    use crate::outcome::Outcome;

    fn check_entry(receiver: &UnixDatagram, to: &str, body: &str, reason: &str) -> io::Result<()> {
        let mut data = vec![0; 20_000];
        let size = receiver.recv(&mut data)?;
        let text = format!("Not delivered to {to}: {reason}\n\n{body}");
        let message = data[..size]
            .strip_prefix(b"PRIORITY=3\nSYSLOG_IDENTIFIER=cargo-courier\nMESSAGE\n")
            .ok_or_else(|| io::Error::other("missing fields"))?;
        assert_eq!(&message[..8], &(text.len() as u64).to_le_bytes());
        assert_eq!(&message[8..], format!("{text}\n").as_bytes());
        Ok(())
    }

    fn check_name_conflicts(receiver: &UnixDatagram, journal: &Path, long: &str) -> io::Result<()> {
        let state = Path::new("state/cargo-courier");
        let boxes = state.join("mailboxes");
        let mark = state.join("settings-notice");
        let staff = fs::read_to_string("staff.json")?;
        let check = |options: &[&str], body: &str, reason: &str| -> io::Result<()> {
            let args = Arguments::new(
                options
                    .iter()
                    .copied()
                    .chain(["--to", "reader", "--text", body])
                    .map(OsString::from),
            );
            let (outcome, detail) = send_mail(&args, journal).map_err(io::Error::other)?;
            assert!(matches!(outcome, Outcome::Refused));
            assert_eq!(outcome.exit(), ExitCode::from(2));
            assert_eq!(
                outcome.line(detail),
                format!("REFUSED: {reason}. The text is in the system journal")
            );
            check_entry(receiver, "reader", body, reason)
        };

        fs::create_dir(state)?;
        fs::write(&mark, "notice")?;
        fs::write("staff.json", staff.replace("previous", "Writer-program"))?;
        check(
            &["--program=tools/Writer.sh"],
            long,
            "--program still matches a staff name after adding -program",
        )?;
        assert!(!boxes.try_exists()?);
        assert_eq!(fs::metadata(mark)?.len(), 0);

        let zone = "conf/user_zone.conf";
        fs::write(zone, "zone=Invalid/Zone\n")?;
        fs::write("staff.json", staff.replace("backup", "previous-program"))?;
        check(
            &["--program", "previous", "--urgent"],
            "report",
            "user_zone.conf: zone: no folder has the file of the zone `Invalid/Zone`",
        )?;
        assert!(!boxes.join("s00000000002").try_exists()?);
        assert!(!boxes.join("s00000000007").try_exists()?);
        let holder = "s00000000005";
        let mut entries = fs::read_dir(boxes.join(holder).join("new"))?;
        let path = entries
            .next()
            .ok_or_else(|| io::Error::other("missing settings notice"))??
            .path();
        assert!(entries.next().is_none());
        assert!(path.to_string_lossy().contains("-urgent-"));
        let mail: Value = serde_json::from_slice(&fs::read(path)?)?;
        assert_eq!(mail["recipient"], holder);
        assert_eq!(mail["priority"], "urgent");
        assert_eq!(
            mail["from"]["name"],
            "cargo-courier, started by an unknown caller"
        );
        fs::write(zone, "zone=UTC\n")?;
        fs::write("staff.json", staff)
    }

    #[test]
    fn failed_sends_use_the_journal() -> io::Result<()> {
        let long = format!("first\n{}\r\n", "é".repeat(8192));
        // Only the child has the private settings, staff and mailboxes.
        if env::var_os("CONF_DIR") != Some(OsString::from("./conf")) {
            let machine = Machine::new(&[
                ("body_bytes=4096", &format!("body_bytes={MAX_BODY_BYTES}")),
                ("routine_messages=16", "routine_messages=1"),
            ])?;
            let output = machine
                .command(&[
                    "--exact",
                    "cli::command::tests::failed_sends_use_the_journal",
                ])
                .env("CONF_DIR", "./conf")
                .output()?;
            assert!(output.status.success(), "{output:?}");
            let start = "Not delivered to missing: unknown address missing\n\n";
            assert_eq!(
                String::from_utf8_lossy(&output.stderr),
                format!("{start}report\n{start}{long}\n")
            );
            return Ok(());
        }
        let root = env::current_dir()?;
        assert_eq!(
            env::var_os("XDG_STATE_HOME"),
            Some(root.join("state").into_os_string())
        );
        assert_eq!(
            env::var_os("STAFF_FILE"),
            Some(root.join("staff.json").into_os_string())
        );
        let journal = Path::new("journal");
        let receiver = UnixDatagram::bind(journal)?;
        receiver.set_nonblocking(true)?;
        check_name_conflicts(&receiver, journal, &long)?;
        let send = |to: &str, text: &str, socket: &Path| {
            let args = Arguments::new(
                ["--program=check", "--to", to, "--text", text]
                    .into_iter()
                    .map(OsString::from),
            );
            send_mail(&args, socket).map_err(io::Error::other)
        };
        let check = |to: &str, body: &str, reason: &str| -> io::Result<()> {
            let (outcome, detail) = send(to, body, journal)?;
            assert_eq!(
                detail,
                format!("{reason}. The text is in the system journal")
            );
            assert!(matches!(
                (to, outcome),
                ("reader", Outcome::Failed) | ("monitor" | "missing", Outcome::Refused)
            ));
            check_entry(&receiver, to, body, reason)
        };
        assert!(matches!(
            send("monitor", "first", journal)?.0,
            Outcome::Saved
        ));
        check(
            "monitor",
            "report",
            "the routine mailbox for monitor (s00000000005) is full (1 messages)",
        )?;
        let boxes = root.join("state/cargo-courier/mailboxes");
        fs::rename(&boxes, root.join("saved"))?;
        fs::write(boxes, "blocked")?;
        check("missing", "report", "unknown address missing")?;
        for body in ["report", long.as_str()] {
            let (outcome, detail) = send("missing", body, Path::new("absent"))?;
            assert!(matches!(outcome, Outcome::Refused));
            assert_eq!(
                detail,
                "unknown address missing. The text is on standard error"
            );
        }
        let staff = root.join("staff.json");
        fs::rename(&staff, root.join("unavailable"))?;
        let reason = format!(
            "cannot open {}: {}",
            staff.display(),
            io::Error::from(rustix::io::Errno::NOENT)
        );
        check("reader", &format!("first\n{}", "é".repeat(8189)), &reason)
    }
}
