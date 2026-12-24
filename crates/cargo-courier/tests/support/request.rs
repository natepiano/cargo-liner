//! The requests that another machine sends to `receive`.

use std::io;
use std::process::Output;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use jiff::Timestamp;
use serde_json::Value;
use serde_json::json;
use sha2::Digest;
use sha2::Sha256;
use uuid::Uuid;

use super::machine::HERE;
use super::machine::Machine;

/// One request to `receive`: the header and the body after it.
pub(crate) struct Request {
    pub(crate) header: Value,
    body:              Vec<u8>,
}

impl Request {
    /// A message from the member s00000000009 on the other machine to builder.
    pub(crate) fn new(body: &str) -> Self {
        let now = time(Duration::ZERO);
        Self {
            header: json!({
                "v": 1,
                "kind": "new",
                "settings_version": 1,
                "sender_clock": now,
                "remaining": { "read_bytes": 900_000, "milliseconds": 25_000 },
                "message": {
                    "id": Uuid::now_v7(),
                    "from": {
                        "name": "tester",
                        "identity": {
                            "kind": "staff",
                            "staff_id": "s00000000009",
                            "native_id": "session:00000000-0000-4000-8000-000000000009",
                        },
                    },
                    "sender_family": "claude",
                    "to": "builder",
                    "address_type": "name",
                    "recipient": { "kind": "staff", "staff_id": "s00000000001" },
                    "reply_route": { "address": "staff:s00000000009", "machine": HERE },
                    "sent_at": now,
                    "priority": "routine",
                    "body": "",
                },
                "quiet": { "kind": "minutes", "minutes": 15.0 },
                "hold": "active",
                "protection": "normal",
                "body_bytes": body.len(),
                "body_checksum": checksum(body.as_bytes()),
            }),
            body:   body.as_bytes().to_vec(),
        }
    }

    pub(crate) fn with(mut self, pointer: &str, value: Value) -> Self {
        self.set(pointer, value);
        self
    }

    pub(crate) fn set(&mut self, pointer: &str, value: Value) {
        if let Some(place) = self.header.pointer_mut(pointer) {
            *place = value;
        }
    }

    pub(crate) fn id(&self) -> String {
        self.header["message"]["id"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    pub(crate) fn header_line(&self) -> Vec<u8> { format!("{}\n", self.header).into_bytes() }

    pub(crate) fn send(&self, machine: &Machine) -> io::Result<Value> {
        reply(&machine.run(
            &["receive"],
            &[self.header_line(), self.body.clone()].concat(),
        )?)
    }

    pub(crate) fn assert_reply(&self, machine: &Machine, result: &str) -> io::Result<()> {
        let reply = self.send(machine)?;
        assert_eq!(reply["result"], result, "{reply}");
        assert_eq!(reply["id"], self.header["message"]["id"], "{reply}");
        Ok(())
    }
}

/// The time `before` now in the form of a message.
pub(crate) fn time(before: Duration) -> String {
    let since_1970 = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .saturating_sub(before);
    let time = i64::try_from(since_1970.as_micros())
        .ok()
        .and_then(|micros| Timestamp::from_microsecond(micros).ok())
        .unwrap_or_default();
    format!("{time:.6}")
}

pub(crate) fn checksum(bytes: &[u8]) -> String {
    let digits: Vec<_> = Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("sha256:{}", digits.concat())
}

/// The last line of `receive`, which is the reply.
fn reply(output: &Output) -> io::Result<Value> {
    let line = output.stdout.trim_ascii_end();
    let line = line
        .rsplit(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default();
    serde_json::from_slice(line).map_err(|error| io::Error::other(format!("{error}: {output:?}")))
}
