// folders
pub(crate) const MAILBOXES_FOLDER: &str = "mailboxes";

// message size
// The 16 MiB staff record limits both Sender::name and StoredMessage::to.
// Allow space for both fields, the escaped body and the rest of the JSON.
pub(super) const MAIL_BYTES: usize = 40 * 1024 * 1024;
