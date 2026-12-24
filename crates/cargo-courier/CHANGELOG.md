# Changelog

## Unreleased

- Add the command table, the result lines and the settings reader.
- Add the options of `send`, the rule for urgent mail and the text that a recipient reads.
- Show the time of a message in the time zone of `user_zone.conf`.
- Stop the read of a message at its size limit.
- Add `staff-index build`, which writes the index of the staff record.
- Add `staff-index lookup`, which prints the recipient of an address.
- Count the bytes of the settings files in the read limit of a delivery.
- Add `listen`, which gives each request of a sender to the Claude Courier.
- Add `hook-check`, which approves the one tool call that carries a request.
- Add `receive`, which stores a message from another machine or reads its result.
- Add `status`, which prints the result of a message by its ID.
