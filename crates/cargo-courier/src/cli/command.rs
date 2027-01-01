use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;

use super::arguments::Arguments;
use super::arguments::DURING_PAUSE;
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
  {SEND} {TO} NAME [{PROGRAM_OPTION} VALUE [{KEY} KEY [{REPEAT_MINUTES} N]]] [{URGENT}] [{HUMAN}] [{DURING_PAUSE}] [{TEXT} TEXT]   Saves one message from standard input or {TEXT}.
  {READ}   Prints due mail and archives it. Moves invalid mail to damaged/.
  {STATUS} ID   Shows waiting, read or unknown mail. Changes no mailbox.
  {HOOK}   Only for the hook entries: saves the prompt time and starts the waiter.
  {WAIT}   Only for hook: waits beside the agent and wakes it when mail is due.

Give {PROGRAM_OPTION} a program name or a file path.
Use {STATUS} {KEY} KEY {PROGRAM_OPTION} VALUE {TO} MEMBER to find the newest matching message without changing files.
For a paused agent, {SEND} saves mail as routine.
For a paused agent, {DURING_PAUSE} makes mail urgent and due immediately.
It also skips the urgent repeat guard. The option has no effect for workers or agents without a pause.
During a pause, {READ} prints only due urgent mail and counts routine mail.
Routine mail waits for the quiet period.
Use {HUMAN} to permit repeated urgent mail without a key.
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
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixDatagram;
    use std::path::Path;
    use std::process::ExitCode;
    use std::sync::Barrier;
    use std::thread;

    use rustix::fs as unix_fs;
    use rustix::fs::CWD;
    use rustix::fs::Mode;
    use serde_json::Value;

    use super::Arguments;
    use super::send_mail;
    use crate::config::MAX_BODY_BYTES;
    use crate::config::Settings;
    use crate::hook::ContextEvent;
    use crate::journal;
    use crate::machine::Machine;
    use crate::mailbox::Mailbox;
    use crate::message::SenderKind;
    use crate::outcome::Outcome;
    use crate::outcome::Problem;
    use crate::read;
    use crate::read::DeliveryTarget;
    use crate::routing::Staff;

    const MARK: &str = "cargo-courier-phone-alert";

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

    fn reset_alert() -> io::Result<()> {
        fs::write(MARK, "")?;
        fs::write("alerts", "")
    }

    fn check_alert(to: &str, reason: &str) -> io::Result<()> {
        let reason: String = reason.chars().take(200).collect();
        assert_eq!(
            fs::read_to_string("alerts")?,
            format!(
                "--channel\nmail\n--value\nprogram=check\n--value\nrecipient={to}\n--value\nreason={reason}\n"
            )
        );
        Ok(())
    }

    fn check_concurrent_reports(
        report: &(impl Fn() -> io::Result<()> + Sync),
        expected: &str,
    ) -> io::Result<()> {
        reset_alert()?;
        let start = Barrier::new(2);
        let together = || {
            start.wait();
            report()
        };
        thread::scope(|scope| {
            let other = scope.spawn(together);
            together()?;
            other
                .join()
                .map_err(|_| io::Error::other("report thread failed"))?
        })?;
        assert_eq!(fs::read_to_string("alerts")?, expected);

        reset_alert()?;
        for pipe in ["started", "release"] {
            unix_fs::mkfifoat(CWD, pipe, Mode::RUSR | Mode::WUSR)?;
        }
        fs::write(
            "alert",
            "#!/bin/sh\nprintf ready > \"$HOME/started\"\nread -r done < \"$HOME/release\"\n",
        )?;
        thread::scope(|scope| {
            let active = scope.spawn(report);
            let ready = fs::read_to_string("started")?;
            let lock = fs::File::open(MARK).map(|file| file.try_lock());
            fs::write("release", "done\n")?;
            assert_eq!(ready, "ready");
            assert!(lock?.is_ok(), "the command holds the mark lock");
            active
                .join()
                .map_err(|_| io::Error::other("report thread failed"))?
        })
    }

    fn check_phone_faults(receiver: &UnixDatagram, socket: &Path) -> io::Result<()> {
        let mark = Path::new(MARK);
        let reason = format!("bad\n{}", "é".repeat(201));
        let problem = Problem::Refused(reason.clone());
        let report = || -> io::Result<()> {
            let (outcome, detail) = journal::report(
                socket,
                SenderKind::Program("check"),
                "two words",
                &problem,
                "private body",
            );
            assert!(matches!(outcome, Outcome::Refused));
            assert_eq!(
                detail,
                format!("{reason}. The text is in the system journal")
            );
            let mut data = [0; 1024];
            let size = receiver.recv(&mut data)?;
            assert!(data[..size].ends_with(b"private body\n"));
            Ok(())
        };
        let diagnostic = |expected: &str| -> io::Result<()> {
            let mut data = [0; 1024];
            let size = receiver.recv(&mut data)?;
            let entry = String::from_utf8_lossy(&data[..size]);
            assert!(entry.contains(expected), "{entry}");
            Ok(())
        };

        reset_alert()?;
        report()?;
        report()?;
        let expected = format!(
            "--channel\nmail\n--value\nprogram=check\n--value\nrecipient=two words\n--value\nreason=bad {}\n",
            "é".repeat(196)
        );
        assert_eq!(fs::read_to_string("alerts")?, expected);

        fs::rename(mark, "prior-mark")?;
        fs::create_dir(mark)?;
        report()?;
        assert_eq!(fs::read_to_string("alerts")?, expected.repeat(2));
        fs::rename(mark, "blocked-mark")?;

        check_concurrent_reports(&report, &expected)?;
        reset_alert()?;
        fs::write("alert", "#!/bin/sh\nexit 7\n")?;
        report()?;
        diagnostic("command ended with")?;
        assert_eq!(mark.metadata()?.len(), 0);
        fs::rename("alert", "unused")?;
        report()?;
        diagnostic("cannot start command")?;
        assert_eq!(mark.metadata()?.len(), 0);

        fs::write("alert", "#!/bin/sh\nprintf ready > \"$HOME/gate\"\n")?;
        fs::set_permissions("alert", fs::Permissions::from_mode(0o700))?;
        fs::rename("conf/send.conf", "saved-send.conf")?;
        report()?;
        assert_eq!(mark.metadata()?.len(), 0);
        fs::rename("saved-send.conf", "conf/send.conf")?;

        // The script cannot finish until the test opens the other end of the pipe.
        unix_fs::mkfifoat(CWD, "gate", Mode::RUSR | Mode::WUSR)?;
        fs::write("conf/waits.conf", "size.short.seconds=invalid\n")?;
        report()?;
        diagnostic("no time limit")?;
        assert!(mark.metadata()?.len() > 0);
        assert_eq!(fs::read_to_string("gate")?, "ready");
        Ok(())
    }

    fn private_alert_command(root: &Path) -> io::Result<()> {
        for key in ["XDG_RUNTIME_DIR", "HOME"] {
            assert_eq!(env::var_os(key).as_deref(), Some(root.as_os_str()));
        }
        fs::write(
            "alert",
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> \"$HOME/alerts\"\n",
        )?;
        fs::set_permissions("alert", fs::Permissions::from_mode(0o700))
    }

    fn check_holder_recovery(
        receiver: &UnixDatagram,
        journal: &Path,
        first: &str,
    ) -> io::Result<()> {
        let saved = |words: &[&str]| -> io::Result<()> {
            let args = Arguments::new(words.iter().copied().map(OsString::from));
            let (outcome, detail) = send_mail(&args, journal).map_err(io::Error::other)?;
            assert!(matches!(outcome, Outcome::Saved), "{detail}");
            Ok(())
        };
        let other = |text: &str| {
            saved(&[
                "--program=other",
                "--to",
                "reader",
                "--urgent",
                "--text",
                text,
            ])
        };
        let fill = || saved(&["--program=check", "--to", "monitor", "--text", "first"]);
        let fail = || -> io::Result<()> {
            let reason = "the routine mailbox for monitor (s00000000005) is full (1 messages)";
            let args = Arguments::new(
                ["--program=check", "--to", "monitor", "--text", "report"]
                    .into_iter()
                    .map(OsString::from),
            );
            let (outcome, detail) = send_mail(&args, journal).map_err(io::Error::other)?;
            assert!(matches!(outcome, Outcome::Refused));
            assert_eq!(
                detail,
                format!("{reason}. The text is in the system journal")
            );
            check_entry(receiver, "monitor", "report", reason)
        };
        other("before")?;
        fill()?;
        fail()?;
        let alerts = fs::read_to_string("alerts")?;
        assert_eq!(alerts.lines().count(), 16);
        assert!(alerts.starts_with(first));
        assert!(alerts.contains("recipient=monitor\n"));
        other("during")?;
        fail()?;
        assert_eq!(fs::read_to_string("alerts")?, alerts);

        let settings = Settings::load().map_err(io::Error::other)?;
        let staff = Staff::load().map_err(io::Error::other)?;
        let holder = staff.duty(&settings.duty).map_err(io::Error::other)?;
        let mailbox = Mailbox::open(&holder.id).map_err(io::Error::other)?;
        // Read all mail before the routine delay ends.
        read::deliver(
            &mailbox,
            &settings,
            DeliveryTarget::Worker(ContextEvent::UserPromptSubmit),
        )
        .map_err(io::Error::other)?;
        other("after")?;
        assert_eq!(fs::metadata(MARK)?.len(), 0);
        fill()?;
        fail()?;
        assert_eq!(fs::read_to_string("alerts")?.lines().count(), 24);
        Ok(())
    }

    fn check_file_alerts(
        root: &Path,
        boxes: &Path,
        check: &impl Fn(&str, &str, &str) -> io::Result<()>,
    ) -> io::Result<()> {
        reset_alert()?;
        let blocked = io::Error::from(rustix::io::Errno::EXIST);
        check(
            "reader",
            "report",
            &format!("cannot create {}: {blocked}", boxes.display()),
        )?;
        check_alert("reader", "cannot create a folder: file exists")?;
        assert!(!fs::read_to_string("alerts")?.contains(boxes.to_string_lossy().as_ref()));

        let zone = "conf/user_zone.conf";
        let settings_problem = || {
            Settings::load()
                .err()
                .map(|fault| Problem::from(&fault))
                .ok_or_else(|| io::Error::other("accepted invalid settings"))
        };
        for (file, key, value) in [
            ("user_zone.conf", "zone", "/missing/zone"),
            ("machines.conf", "aliases", "/other"),
        ] {
            let path = Path::new("conf").join(file);
            let original = fs::read(&path)?;
            fs::write(&path, format!("{key}={value}\n"))?;
            let problem = settings_problem()?;
            assert!(problem.to_string().contains(value));
            assert_eq!(
                problem.short_reason(),
                format!("{file}: {key}: the setting is not valid")
            );
            assert!(!problem.short_reason().contains('/'));
            fs::write(path, original)?;
        }

        fs::write(zone, "zone=conf\n")?;
        let problem = settings_problem()?;
        assert!(
            problem
                .to_string()
                .contains(root.join("conf").to_string_lossy().as_ref())
        );
        assert_eq!(
            problem.short_reason(),
            "user_zone.conf: zone: cannot open a file: invalid input parameter"
        );
        assert!(!problem.short_reason().contains('/'));
        fs::rename(zone, "bad-zone.conf")?;
        let problem = settings_problem()?;
        assert!(problem.to_string().contains("./conf/user_zone.conf"));
        assert!(!problem.short_reason().contains('/'));
        fs::write(zone, "zone=UTC\n")?;

        let staff = root.join("staff.json");
        fs::rename(&staff, root.join("unavailable"))?;
        let reason = format!(
            "cannot open {}: {}",
            staff.display(),
            io::Error::from(rustix::io::Errno::NOENT)
        );
        reset_alert()?;
        check("reader", &format!("first\n{}", "é".repeat(8189)), &reason)?;
        check_alert("reader", "cannot open a file: no such file or directory")?;
        for (data, damage, column) in [
            ("{", "EOF while parsing an object at line 1 column 1", 1),
            (
                r#"{"rows":[{"worktree":"/folder/data"}]}"#,
                "/folder/data",
                35,
            ),
        ] {
            fs::write(&staff, data)?;
            let Err(problem) = Staff::load() else {
                return Err(io::Error::other("accepted damaged staff data"));
            };
            let full = problem.to_string();
            assert!(full.starts_with(&format!("{}: ", staff.display())));
            assert!(full.contains(damage), "{full}");
            assert_eq!(
                problem.short_reason(),
                format!("staff.json: invalid data at line 1 column {column}")
            );
            assert!(!problem.short_reason().contains('/'));
        }
        Ok(())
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
                .env("TZDIR", machine.0.path())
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
        private_alert_command(&root)?;
        let journal = Path::new("journal");
        let receiver = UnixDatagram::bind(journal)?;
        receiver.set_nonblocking(true)?;
        check_name_conflicts(&receiver, journal, &long)?;
        let first = fs::read_to_string("alerts")?;
        assert_eq!(first.lines().count(), 8);
        assert!(first.contains("program=writer\n"));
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
                ("reader", Outcome::Failed) | ("missing", Outcome::Refused)
            ));
            check_entry(&receiver, to, body, reason)
        };
        check_holder_recovery(&receiver, journal, &first)?;
        let boxes = root.join("state/cargo-courier/mailboxes");
        fs::rename(&boxes, root.join("saved"))?;
        fs::write(&boxes, "blocked")?;
        reset_alert()?;
        check("missing", "report", "unknown address missing")?;
        check_alert("missing", "unknown address missing")?;
        for body in ["report", long.as_str()] {
            reset_alert()?;
            let (outcome, detail) = send("missing", body, Path::new("absent"))?;
            check_alert("missing", "unknown address missing")?;
            assert!(matches!(outcome, Outcome::Refused));
            assert_eq!(
                detail,
                "unknown address missing. The text is on standard error"
            );
        }
        check_file_alerts(&root, &boxes, &check)?;
        check_phone_faults(&receiver, journal)
    }
}
