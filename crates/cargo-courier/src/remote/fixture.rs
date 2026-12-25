//! A message for the tests of a request.

use serde_json::json;

use super::protocol::Mail;
use crate::mailbox::AdmitRequest;

/// The ID of a message.
pub(super) const ID: &str = "01900000-0000-7000-8000-000000000001";

/// Mail with the message `id` and the text `body`.
pub(super) fn mail(id: &str, body: &str) -> Mail {
    let admit_request: AdmitRequest = serde_json::from_value(json!({
        "message": {
            "id": id,
            "from": {
                "name": "tester",
                "identity": { "kind": "session", "native_id": "session:a" },
            },
            "sender_family": "claude",
            "to": "builder",
            "address_type": "name",
            "recipient": { "kind": "staff", "staff_id": "s0a1b2c3d4e5" },
            "reply_route": null,
            "sent_at": "2026-02-28T10:00:00.000000Z",
            "priority": "routine",
            "body": body,
        },
        "quiet": { "kind": "none" },
        "hold": "active",
        "protection": "normal",
    }))
    .unwrap();
    Mail::from(admit_request)
}
