use std::collections::HashMap;
use std::path::PathBuf;

use super::SettingFault;
use super::constants::MIN_REPEAT_COUNT;
use super::rule;
use super::setting_reader::SettingReader;
use crate::constants;
use crate::identity::MachineName;
use crate::identity::Priority;
use crate::zone::Zone;

pub(crate) const MAX_BODY_BYTES: u64 = 16_384;
const SEND: &str = "send.conf";

#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub(crate) messages: u64,
    pub(crate) bytes:    u64,
}

pub(crate) struct Settings {
    pub(crate) body_bytes:        u64,
    pub(crate) batch:             Limits,
    pub(crate) zone:              Zone,
    pub(crate) producer_delay_ms: u64,
    pub(crate) session_delay_ms:  u64,
    #[cfg(target_os = "linux")]
    pub(crate) stall_minutes:     u64,
    pub(crate) signal_seconds:    u64,
    pub(crate) window_seconds:    u64,
    pub(crate) repeat_count:      u64,
    pub(crate) duty:              String,
    routine:                      Limits,
    urgent:                       Limits,
    aliases:                      HashMap<MachineName, bool>,
    hosts:                        Vec<String>,
}

fn host_key(host: &str) -> String { host.split('.').next().unwrap_or(host).to_ascii_lowercase() }

fn host_name() -> String { host_key(&rustix::system::uname().nodename().to_string_lossy()) }

pub(crate) fn phone_command() -> Result<String, SettingFault> {
    SettingReader::open(&directory()?, SEND, &host_name())?.phone_command()
}

pub(crate) fn command_seconds() -> Result<u64, SettingFault> {
    SettingReader::open(&directory()?, "waits.conf", &host_name())?
        .count("size.short.seconds", u64::MAX)
}

pub(crate) fn notice_duty() -> Result<String, SettingFault> {
    SettingReader::open(&directory()?, SEND, &host_name())?.duty()
}

// A fault in another setting must not cancel the delay of the alert holder.
pub(crate) fn notice_delay(key: &str) -> u64 {
    directory()
        .and_then(|folder| {
            SettingReader::open(&folder, SEND, &host_name())?.parse(key, rule::delay_ms)
        })
        .unwrap_or_default()
}

fn directory() -> Result<PathBuf, SettingFault> {
    constants::settings_directory().map_err(|error| SettingFault {
        context: SEND.to_owned(),
        cause:   Box::new(error),
    })
}

impl Settings {
    pub(crate) fn load() -> Result<Self, SettingFault> {
        let folder = directory()?;
        let host = host_name();
        let send = SettingReader::open(&folder, SEND, &host)?;
        let body_bytes = send.count("courier.message.body_bytes", MAX_BODY_BYTES)?;
        let batch = Limits {
            messages: send.count("courier.batch.messages", 32)?,
            bytes:    send.parse("courier.batch.bytes", |text| {
                let bytes = rule::count(text, u64::MAX)?;
                if bytes < body_bytes {
                    return Err("must be at least courier.message.body_bytes".to_owned());
                }
                Ok(bytes)
            })?,
        };
        let limits = |priority| -> Result<Limits, SettingFault> {
            Ok(Limits {
                messages: send.count(&format!("courier.mailbox.{priority}_messages"), 512)?,
                bytes:    send.count(&format!("courier.mailbox.{priority}_bytes"), u64::MAX)?,
            })
        };
        let routine = limits(Priority::Routine)?;
        let urgent = limits(Priority::Urgent)?;
        let duty = send.duty()?;
        send.phone_command()?;
        let producer_delay_ms = send.parse("producer_batch_minutes", rule::delay_ms)?;
        let session_delay_ms = send.parse("session_batch_minutes", rule::delay_ms)?;
        let guard = SettingReader::open(&folder, "send_repeat_guard.conf", &host)?;
        let window_seconds = guard.count("window_seconds", u64::MAX)?;
        let repeat_count = guard.parse("repeat_count", |text| {
            let n = rule::count(text, u64::MAX)?;
            if n < MIN_REPEAT_COUNT {
                return Err(format!("expected at least {MIN_REPEAT_COUNT}"));
            }
            Ok(n)
        })?;
        let waits = SettingReader::open(&folder, "waits.conf", &host)?;
        let signal_seconds = waits.count("size.short.seconds", u64::MAX)?;
        let stall_minutes = waits.count("stall_alert.minutes", u64::MAX)?;
        #[cfg(not(target_os = "linux"))]
        let _ = stall_minutes;
        let zone = SettingReader::open(&folder, "user_zone.conf", &host)?
            .parse("zone", |name| Zone::read(name, &constants::zone_folders()))?;
        let machines = SettingReader::open(&folder, "machines.conf", &host)?;
        let mut aliases = HashMap::new();
        let mut local_hosts = Vec::new();
        for alias in machines.parse("aliases", rule::names)? {
            let hosts = machines.parse(&format!("{alias}.hosts"), rule::names)?;
            let local = hosts.iter().any(|name| host_key(&name.to_string()) == host);
            aliases.insert(alias, local);
            if local {
                local_hosts.extend(hosts.iter().map(|name| host_key(&name.to_string())));
            }
        }
        Ok(Self {
            body_bytes,
            batch,
            zone,
            producer_delay_ms,
            session_delay_ms,
            #[cfg(target_os = "linux")]
            stall_minutes,
            signal_seconds,
            window_seconds,
            repeat_count,
            duty,
            routine,
            urgent,
            aliases,
            hosts: local_hosts,
        })
    }

    pub(crate) const fn limits(&self, priority: Priority) -> Limits {
        match priority {
            Priority::Routine => self.routine,
            Priority::Urgent => self.urgent,
        }
    }

    pub(crate) fn is_local(&self, machine: &MachineName) -> bool {
        self.aliases
            .get(machine)
            .copied()
            .unwrap_or_else(|| self.hosts.contains(&host_key(&machine.to_string())))
    }
}
