//! The requests that a test sends to a machine, with their replies.

use std::io;

use serde_json::Value;

use super::machine::Machine;
use super::request;
use super::request::Request;

impl Request {
    pub(crate) fn id(&self) -> String {
        self.header
            .pointer("/message/id")
            .or_else(|| self.header.get("id"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    }

    pub(crate) fn send(&self, machine: &Machine) -> io::Result<Value> {
        request::reply(&machine.run(&["receive"], &self.input())?)
    }

    pub(crate) fn assert_reply(&self, machine: &Machine, result: &str) -> io::Result<()> {
        let reply = self.send(machine)?;
        assert_eq!(reply["result"], result, "{reply}");
        assert_eq!(reply["id"], self.id(), "{reply}");
        Ok(())
    }
}
