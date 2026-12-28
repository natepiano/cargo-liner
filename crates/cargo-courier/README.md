# cargo-courier

Send, store and confirm messages between agent sessions.
One executable holds each command.

`send`, `status`, `receive`, `staff-index`, `wake`, `repair`, `restore`, `review`, `prompt`, `listen`, `hook-check`, `measure` and `move` work.
Each other command prints a `REFUSED` line and returns 2.

## Commands

| Command | Purpose |
| --- | --- |
| `send` | Send one message to one recipient |
| `status` | Show the result of a message by its ID |
| `receive` | Accept a request from another machine |
| `staff-index` | Build or read the routing index |
| `wake` | Do the due work of a mailbox |
| `timer` | Arm or fire the timer of a mailbox |
| `repair` | Arm the timer of a mailbox after its last wake failed |
| `restore` | Arm each timer that is missing or too late |
| `prompt` | Record a user prompt (`record`, `hold`, `settle`) |
| `hook-check` | Check one tool call before it sends |
| `listen` | Wait for requests to the Claude Courier |
| `review` | Show the mail that needs its owner, and end or restart a delivery |
| `measure` | Measure the resource use of each command |
| `move` | Stop or start one mailbox |

`cargo-courier --help` prints this list. `cargo-courier --version` prints the version.
An option name has no short form: `--tex` is not `--text`.

## Options of `send`

| Option | Meaning |
| --- | --- |
| `--to <address>` | The recipient. This option is required. |
| `--from <name>` | The sender name that the recipient sees |
| `--id <ID>` | The ID of the message, for a repeat of the same command. See [Repeat a `send`](#repeat-a-send). |
| `--text <text>` | The message |
| `--file <path>` | The file that holds the message. `-` is the standard input. |
| `--urgent` | Deliver the message without the wait for a group. A text that starts with `URGENT:` has the same effect. For a producer, a showrunner or a unit, so does `URGENT:`, `FAULT:`, `OUTAGE:` or `BLOCKED:` in upper or lower case. |
| `--summary <text>` | Accepted from old command lines and not used |
| `--human` | A person wrote the message. The repeat guard skips it. |
| `--machine <alias>` | Find the recipient on this machine |
| `--here` | Find the recipient only on the machine that runs the command |
| `--timeout <seconds>` | The time limit of a routine delivery |

`--text` and `--file` exclude each other. `--machine` and `--here` exclude each other.
With no `--text` and no `--file`, the message comes from the standard input.
A message above `courier.message.body_bytes` is refused.
Each other option of `send.py` is refused, and the refusal names the option.
A `--to` address of `user`, `uds:` or `worker:` is refused.
Use a lower-case UUID for the conversation ID in a `session:` or `codex:` address.
`send` refuses other forms, such as `session:undefined`.
For a local `session:` address without a current staff row, `send` also checks whether Claude knows the conversation.
A value that is the name of an option of the command needs the form `--summary=--urgent`. Only `--text` takes such a value as the next word.

## Results of `send`

`send` submits a message at most once. Urgent mail between conversations of the same agent family on this machine goes direct.
The mailbox counts direct and stored copies together. It stores no text for direct mail.
Without proof that the conversation read direct mail, a [later check](#later-checks-of-direct-mail) can send a notice.
The mailbox on the recipient’s machine stores all other mail. This machine tries to deliver stored urgent mail immediately.

| Case | Header | `SEND_STATE` |
| --- | --- | --- |
| The recipient recorded the urgent message | `SENT` | `confirmed` |
| The direct message is in the input queue of the recipient, and no proof came in time that the conversation read it | `SENT` | `submitted` |
| The mailbox has the message, and the first line gives its due time or its next step | `KEPT` | `saved` |
| The limit of messages to the recipient is reached. The mailbox has the urgent message and tries again at the time in the first line | `KEPT` | `saved` |
| The mailbox submitted the urgent message, and the receipt checks continue | `KEPT` | `submitted` |
| The stored urgent message can be at the recipient, and the receipt checks ended with no proof | `PENDING` | `uncertain` |
| The direct message can be at the recipient, and no proof came in time | `PENDING` | `unknown` |
| Another task stores the message, or the mailbox or the other machine gave no sure answer | `PENDING` | `unknown` |
| Proof exists that the message was not stored and did not go to the recipient. After a lost reply or with `--id`, this can also be the stored result: the delivery failed | `FAILED` | `failed` |
| The command with `--id` failed, but an earlier one can have stored the message | `PENDING` | `unknown` |
| The limit of messages to the recipient is reached for a direct message without `--id`. Nothing was sent, and the first line gives the time from which the next message can go | `FAILED` | `failed` |
| The file of the stored urgent message was absent or damaged before the delivery. Nothing went to the recipient, and no try follows. You can send the message again | `FAILED` | `failed` |
| The complete local search finds no Claude session record or transcript for a new message | `REFUSED` | none |
| The mailbox is full, or the message or its address does not fit | `REFUSED` | none |
| The repeat guard held a direct or stored copy. The command sent no message | `HELD` | none |

`SENT` means that the session of the recipient has the message. With `confirmed`, the conversation recorded it. With `submitted`, only the input queue of the session is proved to have it.
`submitted` does not prove that the conversation read the message. A complete write alone proves nothing, and its result is `PENDING`.
After the write, receipt checks use the remaining time from `size.short.seconds`. No time may remain.
After `SENT` with `submitted`, the message waits in the input queue of the session. A Claude session can end before it reads the message. The Codex queue keeps the message after the process ends. Do not send the message again. `status` has no record of direct mail. The line `SEND_ACTION` says if a later check follows.
After `PENDING`, do what `SEND_ACTION` says and do not send the message again. Only a [repeat](#repeat-a-send) of stored mail is safe.
`status` knows only stored mail. For direct mail, ask the recipient.
A `send` that is stopped before its end prints no result. The message can be stored or delivered. With `--id`, ask `status` for stored mail. For direct mail, or without `--id`, ask the recipient before you send it again. A direct message then has no notice, or gets it later.
After a rejection of stored urgent mail, `send` reports `KEPT` with `SEND_STATE: saved`.
The first line says whether the mailbox tries again.
After the last attempt or a stop during the attempt, the mailbox does not try again.
The owner decides with `review`.
The cause of a delivery that waits for the next try is on stderr. The cause of a lost message file is there too. At the limit of messages to the recipient, only the first line gives the cause.
An urgent delivery on this machine uses one of the `courier.slots.urgent`, also when no mailbox stores the message. A direct delivery uses the slot only until its submission ends, and its receipt checks use no slot. When the slot is free again, `send` wakes the mailbox that waits longest for an urgent slot. An error of this wake does not change the result.
The direct count starts no new step after 100 ms or the urgent deadline, whichever comes first.
This time includes the time to open the mailbox and wait for the lock.
A step that already started, such as a slow disk write, can end later.
The count has its own read allowance. If the count fails, `send` prints the cause on stderr and continues delivery.
`size.short.seconds` sets the urgent mail limit. Routine mail uses `--timeout` or, without that option, `delivery_timeout`.
`send` ends at most 5 seconds after the applicable limit unless it stores a notice about a `waits.conf` fault.
That notice has its own `delivery_timeout`. A disk write can also take longer.
The command uses the extra time to store the delivery result and delivery alerts.
The alerts take at most 4.5 seconds after the result line, even when the message fails at once.
The local Claude search uses at most half the remaining time for urgent or routine mail.
After the first check and any `--id` lookup, `send` compares the remaining search time with `size.fast.seconds`.
If too little time remains, `send` continues without waiting.
If the search deadline passes during a wait or check, `send` continues with the remaining message time.
A `send` to a recipient on a machine without `cargo-courier` gives `FAILED`, or `PENDING` with `--id`, and this command sends and stores nothing.

### Read limits for `send`

Each look for a local Claude conversation has a separate allowance of 131,072 bytes for session records.
The search checks transcript paths without reading transcript contents.
With `size.fast.seconds=8` and a 100 ms interval, the search permits at most 81 looks, or 10,616,832 bytes of records.
A complete search takes 8 seconds before `send` refuses a new unknown ID.
With a total time below about 16.1 seconds, `send` skips the remaining search and accepts the message.
With `--id`, one mailbox lookup can also read up to the remaining attempt allowance.
These reads leave the delivery allowance unchanged.

### Repeat a `send`

`--id` gives the message its ID, so a program can repeat a `send` whose result it lost, or whose result is `PENDING`. The mailbox stores one message for one ID, and the repeat prints the stored result.
Only stored mail has this guarantee. The repeat guard remembers the last four IDs for each sender and text in the window.
A known ID adds no copy. It keeps its decision unless the guard removes an earlier copy of the same text.
Then the guard can let a held copy pass. A direct message that passed can reach the recipient again.
Do not repeat a direct send. Ask the recipient.

1. Make a new lower-case UUID of version 7 for each message. Another value gives `REFUSED`. The message has the time of its ID as its time.
2. Repeat the same command with the same recipient, sender, options and text. Another message with the same ID gives `REFUSED`. Use a `staff:<id>` address, because the owner of a name can change.
3. Repeat it only from the same conversation, and only while the recipient has the same machine, agent program and role. These facts give the route, so another route can store a second copy. If one of them changed, ask the recipient.
4. Repeat it less than `courier.receipt.keep_hours` after the time of the ID. After that, a message with no stored result gives `REFUSED`. So does an ID whose time is more than `courier.clock.skew_seconds` later than the clock.

With `--id`, a failure of the command does not prove that an earlier one stored nothing, so it gives `PENDING`. `REFUSED` tells only about this command. Ask `status --id` before you send the text with a new ID. When `status` has no record, ask the recipient, because the message can be direct mail that arrived.

### Limit of messages to a Claude conversation

A Claude session silently drops messages that come too fast from one sender address. Thus the program limits its messages before it writes them.
24 messages can go at once from one sender address to one conversation. After that, one more message can go each 3 seconds.
The limit counts direct mail and stored mail together, and each try that is about to write counts.
At the limit, nothing goes out. A stored message stays in the mailbox and goes later, and this uses no try. A direct message gives `FAILED`, or `PENDING` with `--id`. This command sent nothing, and the next message can go from the time in the first line.
The program keeps the limit in the folder `send_limit/` of the state folder. When this folder cannot be used, nothing goes out.
The limit uses the clock of the machine. A clock that goes forward can free places too early, and the session can then drop a message.

## `status`

`status --id <ID> --to <address>` shows the result of a message that was sent before. It changes no file.
`--from`, `--machine` and `--here` have the same meaning as for `send`. Give the same sender and recipient as for the message.

| Result of the message | Header | `SEND_STATE` |
| --- | --- | --- |
| The recipient recorded it | `SENT` | `confirmed` |
| The mailbox has it | `KEPT` | `saved` |
| The delivery failed | `FAILED` | `failed` |
| No proof exists | `PENDING` | `unknown` |

`PENDING` proves nothing about the message. These are examples of its causes:

- The mailbox does not know the message, or it is damaged.
- The other machine did not answer.
- The recipient is unknown, or the address names more than one.
- The sender has no known name, or its conversation is not known. `--from` gives a name.
- The routing index is absent or does not fit the staff record.

An address that the program does not deliver to, such as `user`, gives `REFUSED`. So does a `session:` or `codex:` address whose ID is no lower-case UUID.

## `receive`

`receive` accepts one request from another machine through SSH.
The request comes from the standard input: one line of JSON and then the text of the message. No command line holds the text.
The command first prints the line `cargo-courier receive 1`. The sender sends nothing before it reads this line.
Then the command stores the message or reads its result, and prints one line of JSON.
When the routing index is absent or does not fit the staff record, the command builds it again. This writes the index file beside the staff record.
The build uses the time limit and the read limit of the request, and its bytes count in `bytes_read` of the reply.
A staff record above the read limit that is left is not read, and the old index stays. A `new` request then gives `failed`. Run `staff-index build` on the receiver.
The same request two times stores one message.
A `session:` or `codex:` address whose ID is no lower-case UUID gives `refused`.
A sender that repeats a request must give it the kind `retry`. The kind `new` is only for a message that no earlier request stored.
The answer to a `retry` request is `kept`, a stored result, `in_progress`, `no_record` or `unknown` with a reason.
The stored results are `saved`, `claimed`, `confirmed` and `delivery_failed`, which has the time of the failure. `failed` says only that this request stored nothing.
A question for the result never gives `kept` or `in_progress`.
The answer to a `retry` request never says that the message was refused or failed because of the repeated request itself.
A header that the command cannot read gives `unknown`.
The sender can reduce the time and the read limit of a request. It cannot increase them above the settings of the receiver.
The time limit of a request starts when the command has read the header. The wait for the header has the limit `delivery_timeout`.
The creation of a mailbox and a store of its files continue to their end when they began before the limit.
A request that stores nothing has 5 more seconds to remove what it began. After that it changes no record of the mailbox. It can still remove its own temporary file and write its log line.
A step that already runs can end later, such as a slow disk write, or the last read of a record and the change that follows it.
To store a message, the programs of both machines need the same settings version, and their clocks can differ by `courier.clock.skew_seconds` at most. A question for the result needs neither.
A login shell that prints text for a command without a terminal stops each request.

## `move`

Use these commands on the machine that holds the mailbox.

After a move back, a working service continues to deliver the mail it still holds.
New mail can arrive before older mail.

1. Run `cargo-courier move stop --mailbox <mailbox>` before the old service takes the mail.
2. Check the counts in the first line against the remaining lines.
3. Store only the waiting messages in the old service.
4. Remove the staff field `mailbox` after the old service has the messages.

The first JSON line gives `form` (1), `mailbox`, `generation` and the three counts.
Each subsequent line has a `kind`. Each group sorts by `sent_at` and then by `id`.

- Each `waiting` line has the complete `message` with its body.
- An `uncertain` message can already have reached the recipient. Never submit it again.
- A `failed` message needs a decision from its owner.

The last two groups give `id`, `from`, `sender_key`, `priority` and `sent_at`.
An unreadable message or a changed body gives `null` for `from`.
A stopped mailbox refuses new messages and retries. Receipt checks continue.
A repeated stop gives the current list. Run `restore` to arm the cleanup timer of a new stopped mailbox.

To return to this service, run `cargo-courier move start --mailbox <mailbox>`.
The command keeps claims for uncertain messages and final failures in the mailbox.
It moves waiting texts to `moved/`. These include texts that the list marks as failed because they changed or the command could not read them.

On success, `move start` prints `taking mail` to stdout.
If the command moves no text, this is the only line.
Otherwise, the second line gives the number of messages.

- For one message, it prints `1 waiting message is in moved/. This service does not deliver it.`
- For more messages, it prints `<n> waiting messages are in moved/. This service does not deliver them.`

Do not use `move stop` and `move start` as pause and continue.
This service never delivers the waiting messages that `move start` puts in `moved/`.

After a successful start, set the staff field `mailbox` to `cargo-courier`.
Conversation addresses use the route switch of their family.
A notice goes only to a receiver that uses this service.
If either command prints `PENDING` (exit 5), repeat the command after the active attempt ends.

The default limits permit 264 messages and 2,359,296 bytes of bodies per move.
The files include message metadata. Each move can add more files.
The program never removes `moved/` or its contents. A person must remove them.
While a file remains there, `send --id` refuses its ID.

### Read limits

These sums give the largest number of bytes that one command reads with the default settings.

| Command | Sum | Bytes |
| --- | --- | ---: |
| `move stop` | 393,221 + 802,818 + 37,020,175 + 3 × 280 × 290,817 | 282,502,494 |
| `move start` | 393,221 + 802,818 + 1,614,085 + 4 × 280 × 290,817 + 136 × 401,409 | 383,116,788 |

- The settings and the time zone use 5 × 65,537 + 65,536 = 393,221 bytes.
- The recovery reads the schedule and the index: 270,337 + 532,481 = 802,818 bytes.
- The other reads of `move stop` are the schedule, the index and 264 messages: 5 × 270,337 + 2 × 532,481 + 256 + 264 × 131,073 = 37,020,175 bytes.
- The other reads of `move start` are the schedule and the index: 4 × 270,337 + 532,481 + 256 = 1,614,085 bytes.
- One claim uses 290,817 bytes. The sums have one claim for each of the 264 messages, and 16 claims of direct mail. `move stop` reads each claim three times, and `move start` four times.
- One receipt page uses 401,409 bytes. `move start` reads 136 pages at most.

The sums apply to an existing mailbox that always had the default settings.
The mailbox has no other claim files, no open reservation, no prepared claim and no unfinished change of a stopped process.
The sums do not include folder entries and the metadata of files.

In each other case, a command can read more, and the code has no limit for the number of claim files.
Each recovery step then has 512 × 131,073 + `courier.attempt.read_bytes` = 69,206,528 bytes for its reads. The reads of claims, receipt pages and the repeat record are not in this number.
One step repairs `courier.wake.cleanup_entries` reservations and claims at most.
No new step starts after 30 seconds.
A step that already runs, such as a slow disk write, can end later.

## `wake`

`wake --mailbox <name> [--version <number>]` does the due work of one mailbox and then ends.
The name is `staff-<id>`, `session-<id>` or `codex-<id>`.
A timer gives `--version` to name itself. A person can omit it. The due work always comes from the files of the mailbox.
The command does the work in this order:

1. Deliver each urgent message alone.
2. Look for the receipt of each earlier delivery of stored mail.
3. Try the rejected urgent deliveries again, and then the rejected routine deliveries.
4. Deliver one group of routine messages.
5. Look for the receipt of each earlier direct message. Send a notice or an alert only when the last check finds no proof.
6. Remove what expired.
7. Send the other notices to the senders and the other alerts to the owner.

`courier.batch.messages` and `courier.batch.bytes` limit a group. Mail for a recipient with no quiet period goes one message at a time.
A delivery can hold fewer messages than `courier.batch.messages`. It becomes smaller when `courier.attempt.read_bytes` cannot hold its reads, its receipt checks and the store of its result. The other messages wait for the next group. Mail that does not fit at any size waits for `courier.repair.interval_seconds`.
When the files of the route are near all of their limits, the attempt can end before the write. Nothing is then sent, and the mail waits for the same time. The error text names the bytes that the attempt permits or has left, and the bytes that it read or still needs.
A hold of the recipient keeps the routine mail. Urgent mail still goes.
The end of a pause starts no wake. The next `restore` finds the mail that waits. For a delivery at once, the program that ends the pause must run `wake --mailbox staff-<id>`. It must also run `wake` for the `session-<id>` or `codex-<id>` mailbox of the conversation, because the pause also holds the routine mail there.
Mail for a conversation that never returns stays in the mailbox. It has one `wake` each `courier.repair.interval_seconds`, 300 seconds by default, with no end. No program removes this mail.
A route that is `off` keeps all mail.
`courier.slots.routine` and `courier.slots.urgent` limit the deliveries at one time on the machine. When a delivery ends, the command wakes the mailbox that waits longest for a slot.
Before the first byte leaves, the mailbox records that the delivery can reach the recipient. After that, only proof that the recipient got nothing permits another try.
A delivery without proof is not sent again.

At its end, the command makes sure that a timer exists for the first work that remains. It keeps a timer that already covers this work. Work that no route or slot takes waits `courier.repair.interval_seconds`. Mail that is at the limit of messages to the recipient waits only until the next message can go. The other work keeps its time.
After `courier.wake.cpu_seconds` of processor time, the command begins no more work and leaves the rest to the next timer. When no work moved in this time, the rest waits `courier.repair.interval_seconds`, and the owner gets an alert.
The timer is a unit of the systemd user manager, so `systemd-run` and `systemctl` must be in `PATH`. A timer on another machine is not built.
The name of the timer is `cargo-courier-wake-<owner>-<mailbox>-<version>`. `<owner>` is the alias of the machine of the mailbox in `machines.conf`. A name that is too long for a unit starts no timer and gives a failure.
An absent mailbox or a mailbox with no work starts no timer and gives success. A mailbox whose `schedule.json` is absent while `index.json` holds mail is not absent. It gives a failure.
A recipient that cannot be read at the start gives a failure, and no deadline of the mail changes. A recipient that is not in the staff record is no failure. Its mail stays, and the command tries again after `courier.repair.interval_seconds`.
A message whose file is absent or damaged before its delivery ends as `failed`, and the other mail goes. The command names the message and the cause on stderr.

If the sender does not know that the message was stored, the command keeps the damaged file. It moves the file unchanged to `damaged/` in the folder of the mailbox and records one notice. The message then leaves the mailbox. `damaged/` holds at most 64 items. When it is full, or has an item of the same message, the file stays in `pending/` and keeps its place in the mailbox. The other mail continues. A damaged delivery record of a direct message goes to `damaged/` too, or stays in `delivery/` when it cannot move there. No command deletes an item in `damaged/`. To free a place there, remove the item by hand. The place of a file that stays in `pending/` becomes free when its notice was sent and you removed the file. It also becomes free when the sender sends the same message again, which replaces the file.

When the routing index is absent or does not fit the staff record, the command builds it again. The build uses the time limit and the read limit of a delivery.
A staff record above the read limit that is left is not read, and the old index stays. At the start, the command then returns 3. Run `staff-index build`. A later start of `wake` then delivers the mail.
A failure in one part of the work does not stop the other parts. The command then returns 3.
A route that refuses a delivery is no failure, and a rejected message is no failure. The cause goes to stderr, and the mail stays.

When a `wake` that a timer started fails, the service manager starts it again after each wait of `courier.wake.retry_delays_seconds`. After the last failure it waits the last delay one more time, and then it starts `repair`.
Each number of this setting is at least 1 and not smaller than the number before it, and the ratio between neighbors is the same. One number is permitted.
This needs the template unit `cargo-courier-repair@.service` in the systemd user manager. Without it, no timer starts, and the command that needs the timer reports the failure:

```ini
[Unit]
Description=Repair the wake of a mailbox

[Service]
Type=oneshot
ExecStart=<absolute path of cargo-courier> repair --instance %i
TimeoutStartSec=150
MemoryMax=128M
MemorySwapMax=0
```

`TimeoutStartSec` must be larger than 3 times `delivery_timeout`: the store of the alert, one check that uses its whole time, and the start of the timer that runs `repair` again. The default `delivery_timeout` is 40 seconds, so the three steps use at most 120 seconds. With a value of 50 seconds or more, make `TimeoutStartSec` larger too. When more steps are slow, the service manager can stop the command before its end. The next `restore` then arms the wake. A stored alert stays open until the next `repair` sends it, or until a `wake` with no failure removes it.

The template needs the same `PATH` and the same variables for the folders as the other commands.

When a `wake` without `--version` fails, nothing starts it again. The command then makes sure that a timer covers the work. When no timer does, it arms a new one for `courier.repair.interval_seconds` from now or later. When it cannot arm this timer, it starts one timer that runs `repair`, or keeps the one that exists. The command still returns 3.
When none of these timers can start, the command opens the alert in the repair request.

Each failure of `wake` stores its error text in the repair request of the mailbox. A `wake` with no failure removes the request.
A machine whose name is not known has no repair request and no timer. The command then only names the error on stderr and returns 3.

After the deliveries, `wake` removes what expired in the mailbox: old temporary files and reservations of stopped commands after `courier.temporary.expire_minutes`, and receipts after their end.
One `wake` looks at about `courier.wake.cleanup_entries` entries, and a new timer continues the rest. The cleanup also runs when the route is off.
It never removes a message that is not confirmed, or an item in `damaged/`.
A damaged receipt page stays. The cleanup continues with the other pages, and the owner gets an alert. The command names the first damaged page and the cause on stderr, and this is no failure.
A mailbox that holds nothing more loses its files and its timer. Only its `.lock` file stays, and the next message makes the files again. The cleanup removes only the files and folders of a mailbox. When the folder of an empty mailbox holds something else, or a symbolic link, the mailbox keeps all its files. The command then names the path and returns 3, and the next cleanup is after `courier.receipt.keep_hours`. Each later cleanup fails in the same way until a person removes the entry. The next start of `wake` has no cleanup to do, so it succeeds and removes the repair request. Thus this error opens no alert. In `tmp/`, `pending/` and `delivery/`, only a file with the name of a temporary file, a message or a claim is mail. Any other entry there also keeps the files and gives the same error. When `schedule.json` is gone and another file cannot be removed, the command names the error on stderr and still returns 0. A mailbox that moved to another writer keeps its files.

No command changes or removes a file through a symbolic link in a mailbox. When `mailboxes/` of the state folder, the folder of a mailbox, a folder in it, a temporary file or the `.lock` file is a link, the change stops with an error. The state folder itself can be a link.
The same rule applies to the folders `repairs/`, `slots/`, `send_limit/`, `direct-failures/`, `machine-failures/` and `tmp/` of the state folder, and to the folders of the sockets. Without `XDG_RUNTIME_DIR`, the sockets of the Claude Courier are in `run/` of the state folder, and `run/` can be no link. The Codex servers have no such folder: without an absolute `XDG_RUNTIME_DIR`, no server starts. With `XDG_RUNTIME_DIR`, its folder `cargo-courier/` can be a link. A link in the place of a record or a socket is replaced or removed, and its target stays the same.

### Notices and alerts

A notice goes to the sender of a message. An alert goes to the staff member that holds the duty in `courier.alert.duty`. An alert is urgent.
Both are normal messages from `delivery service` in the mailbox of their receiver. They name the messages and never have their text. The alert about a Codex server names the account and the recipient, and no message.

| Condition | Notice to the sender | Alert to the owner |
| --- | --- | --- |
| A delivery is `failed` | yes | yes |
| A delivery is `uncertain` | yes | yes |
| The [last check](#later-checks-of-direct-mail) of a direct message found no proof | yes, urgent | only when no notice can reach the sender |
| The delivery record of a direct message is damaged | no | yes |
| Something keeps due mail for 15 minutes | yes | only when no notice can reach a sender |
| The stored file of a message is damaged | no | yes |
| The routine mailbox is full | no | yes |
| A `wake` used its processor time and no work moved | no | yes |
| A receipt page is damaged | no | yes |
| A direct message failed | no | yes, with the exceptions below |
| The files that a delivery must read before its write are too large | no | yes |
| The session records of Claude have more than 98,304 bytes | no | yes |
| A Codex server fails three times in sequence | no | yes, once for the recipient |

Each open condition gives one notice to each sender and one alert, as the table shows. A part that was sent is not sent again, also when another part cannot be stored for a long time. When a condition ends and starts again, it gives new ones. A hold of the recipient and a route that is `off` do not keep them back.
A sender on another machine, a sender with no reply route and a sender that the staff record does not know get no notice. The same is true for the sender of a message whose file cannot be read. The alert about a delivery or about due mail names these senders and the reason.
A notice of the delivery service itself gives no other notice when its delivery fails.
A mailbox keeps the requests of at most 576 damaged messages. A new one then replaces the oldest one whose file is gone.

The notice about due mail has the cause in its text. These causes keep mail:

- The recipient is not live: it has no conversation, its conversation does not run or the staff record does not have it.
- The route to the conversation is not proved.
- The delivery needs more reads than `courier.attempt.read_bytes` permits.
- The send limit of the recipient is reached, or each delivery slot is in use.
- The `wake` used its processor time before the delivery and no work moved.
- Another error stops the delivery before its text goes out.

The 15 minutes start when a `wake` finds a cause, and not before the message is due. A routine message is due at the end of the quiet period of its batch. A retry is due when the quiet period after the last prompt is over. A different cause does not start the 15 minutes again. Each sender with a due message gets one notice while the delay continues.
When no notice can reach some of the senders, the owner gets one alert while the delay continues. It names only these senders. A sender whose mail is late after this alert is named only on stderr. When the owner no longer has the receipt of the alert, or the duty moved to another staff member, the alert about this sender is stored.
The delay ends when a `wake` tries all mail that something kept, an attempt has the proof of its route and nothing keeps mail. New mail that is not due does not keep the delay. It also ends when no mail waits, or when a hold or a route that is `off` keeps the mail. A paused, stopped or held recipient and a route that is `off` give no such notice and no such alert.
One `wake` stores one cause for all mail of the mailbox: the first one that it finds. The notice names the cause that the `wake` before it stored.

When a notice or an alert cannot be stored, for example because no staff member holds the duty, the command names the cause on stderr and tries again after `courier.repair.interval_seconds`. This is no failure of `wake`.

### Alerts about deliveries that stopped before their write

The sender of a direct message gets the result of the submission from `send`. The owner also gets an alert when the message failed because of a fault. These causes give an alert:

- no slot is free before the time limit, or the slots cannot be used
- the staff record cannot be read immediately before the write
- no Courier has the route, or its endpoint is stale
- the transcript of the conversation is absent, or there is more than one
- no server, more than one server, or a server that refuses the connection
- all places for Codex servers are in use
- the account of the conversation is not known
- the proof of the route needs more reads than its limit permits
- the server refuses the message
- the time limit or the read limit ends before the write
- another fault before the first byte of the message

These causes are no fault and give no alert:

- the route is `off`
- the recipient is not live, has another conversation now, or cannot have direct mail because of its row in the staff record
- the limit of messages to the recipient is reached
- the message is a notice or an alert of the delivery service

A recipient gets one alert, and a later failure of a direct message to it gives no other one. The condition ends when a direct message to this recipient gives `SENT`, also with the state `submitted`. A delivery of stored mail that `send` or `wake` confirms ends it too. A confirmation through `review` or a recovery does not end it. A `wake` that removes expired records also ends the condition of a recipient that is not in the staff record.
Direct mail and stored mail both give the alert about files that are too large, and they share the one alert of the recipient. The alert has the cause with its numbers.
The delivery that finds the third failure of a Codex server opens an alert for direct or stored mail.
The alert names the account, the cause and the peak memory use.
It says when the peak is unknown.
An open alert for the recipient covers this failure.
A start that the pause refuses gives no alert.
An alert about a delivery to the owner is stored too. It waits in `pending/` of the owner until a delivery there works, and a failure of its own delivery gives no second alert.

One delivery search of the session records of Claude accepts at most 131,072 bytes. It can read one more byte to find a larger size. Above this limit, no message can go to a Claude agent on the machine, and that includes an alert. Thus the alert opens at a search with more than 98,304 bytes, while each delivery still works. The machine has one such alert at a time. It ends at a search with 98,304 bytes or less. To make the records smaller, end Claude sessions that are not in use. A killed session leaves its record in `~/.claude/sessions` until the next start of a Claude session, which removes it.

An empty file marks each open condition: `direct-failures/<mailbox>.sent` for a recipient and `machine-failures/session-records.sent` for the session records, both in the state folder. The ending is `.open` while a command stores the alert. The next failure can reuse an `.open` mark when the alert time expires.
These alerts use `size.short.seconds`. If that setting has a fault, they use `delivery_timeout`.
These alerts change no result of `send` or `wake`. `send` prints its result before it stores an alert. An alert that has no file when the time of the command ends is not stored. When an alert cannot be stored, the command names the cause on stderr, and the next failure tries again.

### Files that another program can read

Another program can read the messages that wait in the state folder. These facts stay the same in each version:

- Each `mailboxes/<mailbox>/pending/<message ID>.json` is one message. The mailbox of a staff member is `staff-<staff ID>`. The file stays until the proof that the recipient has the message, so the file of a `failed` or `uncertain` message stays too. After a stop of a command, the file can stay for a short time after this proof.
- A damaged file stays in `pending/` or goes to `damaged/` in the same mailbox. Thus a reader must continue after a file that it cannot read.
- `sent_at` is the time of the message in UTC, for example `2026-02-28T10:15:00.000000Z`.
- `priority` is `urgent` for an alert and for the notice about a direct message. It is `routine` for each other notice.
- An alert is always in the mailbox of the owner, which is the agent with the duty `courier.alert.duty`.
- Each `mailboxes/<mailbox>/delivery/<delivery ID>.json` is one claim. `messages` has the IDs of the messages that this delivery takes.
- When the `state` of a claim is `rejected` and `retry_at` is `null`, its messages are not sent again until the owner uses [`review --action retry`](#review). The claim is then absent, and a new claim takes its messages. With a time in `retry_at`, they are sent again.
- The messages of an `uncertain` claim are not sent again while the claim has this state. In a rare case, a later proof that the recipient did not get them changes the state to `rejected`. So a reader must read the claim again at each check.
- A claim with the `state` `direct` is the record of a direct message. `messages` has the ID of the direct message, and `retry_at` is `null`. This message has no file in `pending/`, and the program never sends it again.
- A damaged claim stays in `delivery/` or goes to `damaged/` in the same mailbox, and its messages are not sent again.

`from.identity` of a notice and of an alert is now `{"kind":"unavailable","reason":"service_notice"}`. This value can change before the first release. In the mailbox of the owner, this value and the `priority` `urgent` together show an alert now. A notice about a direct message that the owner sent has the same two values.

Only `cargo-courier` changes these files.

## `repair`

`repair --owner <machine> --mailbox <name> [--version <number>]` arms the wake of a mailbox after its last `wake` failed.
`repair --instance <machine>:<mailbox>:<version>` does the same for the template unit. `--instance` excludes the other options.
The command delivers no mail of the mailbox and resets no limit of a delivery.

With a version, the command first opens the alert in the repair request `repairs/<machine>-<mailbox>.json` in the state folder. An alert that is open or sent stays as it is.
It writes a damaged request again.
Without a version, the command does not open the alert first. An absent request changes nothing, because the store of a request can fail, for example on a full disk.
Then the command asks the service manager for the timer of the mailbox. When the timer is missing, used or too late for the work, it arms a new one. The new time is `courier.repair.interval_seconds` from now or later. `restore` has the rule for a timer that is too late. A mailbox with no work or with a timer that covers the work needs no new timer, and the command returns 0.
A request that cannot be read does not stop this step, and the command returns 3 at the end. The same is true for a damaged request without a version.
The request stays until a `wake` ends with no failure.

When the timer cannot be armed, the command opens the alert, returns 3 and starts one timer that runs `repair` again.
The name of this timer is `cargo-courier-repair-wake-<owner>-<mailbox>-<time>`. `<time>` is a multiple of `courier.repair.interval_seconds` since 1970: the first one that is more than 10 seconds after the start of the command. When the service manager already has this timer or its service, the command starts no other one. Thus one mailbox has one sequence of these timers, also after many failures.
For a mailbox of another machine, the command keeps the request and returns 3, because a timer on another machine is not built.

As its last step, the command sends an open alert to the holder of the duty in `courier.alert.duty` and marks it as sent in the request. It does this also when the timer cannot be armed. When no timer program is available, the alert stays open, and one line on stderr says this. When the alert cannot be stored, it stays open, the cause goes to stderr, and the next `repair` sends it.

## `restore`

`restore` looks at each mailbox of this machine and arms each timer that is missing or too late. A restart of the machine loses all timers.
A timer covers the work when it starts at most `courier.repair.interval_seconds` after the time of the work. For work that is already due, this interval starts now.
When a timer does not cover the work, the command reads the recipient one time. A hold keeps the routine mail, so that mail needs no timer. The mailbox then has only a timer for its cleanup, or no timer when no cleanup is due. When the recipient cannot be read, the command names the error on stderr and arms the timer as if there is no hold.
It reads no message and starts no delivery. Work that is already due gets a timer that starts at once.
Each mailbox has its own time limit and read limit, so a mailbox whose lock another process holds does not use the limits of the others.
One group has at most `courier.wake.cleanup_entries` mailboxes. One `systemctl` process gives the states of at most 256 timers. When it fails, each mailbox of the group that has work has an error. When the end of the 60 seconds stops it, these mailboxes count as not checked.
After a group in which it armed a timer or found an error, the command stores its position in `restore.json` in the state folder. A run that finds nothing to do writes no file. A call after a stop checks the mailboxes after this position first. Then it checks the mailboxes up to and with the position, because a restart of the machine loses their timers too.
When `restore.json` is absent or damaged, the command begins with the first mailbox, and this is no error. When the file cannot be read or written, the command does not stop. The command names the error on stderr, checks each mailbox and then returns 3.
An error of one mailbox does not stop the others. The command names the mailbox on stderr and then returns 3.
The checks end 60 seconds after the start of the command. When mailboxes remain, the command stores its position, so the next call begins with them. It returns 3, and its error text has the number of the mailboxes that got no check. Its service has 150 seconds, so the command can store this failure before the service manager stops it. This is true for a `delivery_timeout` of less than 45 seconds. The rule is below, next to the unit files.
When a mailbox with mail lost its `schedule.json`, stderr names the mailbox, and no command makes this file again. Move the folder of the mailbox out of `mailboxes/` of the state folder, and tell the senders of the messages in it that this mail was not delivered or is uncertain.

`restore --mailbox <name>` checks one mailbox and prints one line:

| Line | Meaning |
| --- | --- |
| `verified` | A timer covers the work, another command changed the wake during the check, or the mailbox needs no timer |
| `armed` | The timer was missing or too late, and the command armed a new one |

When `restore` returns 3, it starts one timer that runs `restore` with the same options after `courier.repair.interval_seconds`. After a failure, the service manager starts this service again after each interval, until a run succeeds.
The name of this timer is `cargo-courier-restore-again-<owner>`. For one mailbox, `-<mailbox>` follows. When the service manager already has this timer or its service, the command starts no other one.
An error of this start goes to stderr. A machine whose name is not known starts no such timer.

Each failure of a `restore` for all mailboxes stores its error text in `restore-failure.json` in the state folder. The second failure in sequence opens one alert in this file. The command then sends this alert to the holder of the duty in `courier.alert.duty` and marks it as sent. An alert that cannot be stored stays open, and the next failure sends it. The same is true when no timer program is available, and one line on stderr says this. The first `restore` for all mailboxes with no error removes the file.
`restore --mailbox` does not read or change this file and opens no alert. The regular `restore` for all mailboxes finds the same failure and opens the alert. A machine whose name is not known has no such file.

Two units of the systemd user manager run `restore` regularly. They also find work when no program of `cargo-courier` ran. `cargo-courier-restore.service` has this text:

```ini
[Unit]
Description=Arm the missing wakes of the mailboxes

[Service]
Type=oneshot
ExecStart=<absolute path of cargo-courier> restore
TimeoutStartSec=150
MemoryMax=128M
MemorySwapMax=0
```

`TimeoutStartSec` must be larger than 60 seconds plus 2 times `delivery_timeout`: the checks, the store of the position and the store of the failure. With the default of 40 seconds these use at most 140 seconds. With a `delivery_timeout` of 45 seconds or more, make `TimeoutStartSec` larger too. If you do not, the service manager can stop the command before it stores its failure, and then no alert opens.

`cargo-courier-restore.timer` starts it at the start of the user manager and then each 15 minutes:

```ini
[Unit]
Description=Arm the missing wakes of the mailboxes regularly

[Timer]
OnStartupSec=0
OnUnitActiveSec=15min

[Install]
WantedBy=timers.target
```

The service needs the same `PATH` and the same variables for the folders as the other commands. Put both files in `~/.config/systemd/user/`. Then run these commands:

```sh
systemctl --user daemon-reload
systemctl --user enable --now --no-reload cargo-courier-restore.timer
```

The second command starts the timer now and at each start of the user manager. After a boot, the user manager starts at the first login of the user, so the timer starts then too. If agents run before that login, also run `loginctl enable-linger`. The user manager then starts at each boot.
To remove the units, run `systemctl --user disable --now --no-reload cargo-courier-restore.timer`, remove both files, and run `systemctl --user daemon-reload`.
Without `--no-reload`, `enable` and `disable` each reload the user manager one more time. With it, `systemctl` can print the warning that a unit file changed on disk until the next reload. You can ignore this warning here.

## `review`

`review --mailbox <name>` shows the mail of one mailbox that needs its owner. It reads no message text and changes no file.

| Line | Meaning |
| --- | --- |
| `uncertain <delivery ID>: messages <IDs>; <reason>` | The recipient can have the messages, and no receipt check found proof |
| `failed <delivery ID>: messages <IDs>; <cause>` | The recipient did not get the messages, and no attempt remains |
| `damaged <delivery ID>: messages <IDs>` | The record of the delivery cannot be read |
| `damaged <ID>: <number> bytes in <path>` | This file cannot be used, and the program keeps it |
| `repair: <error>` | The last `wake` of the mailbox failed |
| `waiting: <number>` | The number of messages that no delivery has |

Two forms change one delivery. The command prints the IDs of its messages. It never sends a message itself.

| Command | Effect |
| --- | --- |
| `review --mailbox <name> --delivery <delivery ID> --evidence <file>` | End an `uncertain` or `damaged` delivery as `confirmed`, and remove its messages |
| `review --mailbox <name> --delivery <delivery ID> --action retry` | Give the messages of a `failed` delivery to a new delivery with a first attempt, and start a `wake` |

With the default settings, one `review --evidence` reads at most 46,456,930 bytes for a delivery of up to 32 messages.
The sum is 2,097,152 for general reads + 1,048,576 for evidence + 32 × 131,072 for message files +
64 × 401,409 to find receipts + 32 × 401,409 to store receipts + 2 × 290,817 for the claim.
Each receipt page and claim read includes one byte to check the end of the file.

A stopped mailbox refuses `review --action retry` with `REFUSED` and exit code 2.
It changes no file and starts no timer. The list and `review --evidence` still work.

The evidence file has one record from the transcript of the recipient. The record must show that the conversation read the input. An entry of the input queue is no proof. The text in the record must be equal to the text of the delivery, which the command makes again from the stored messages. Thus correct evidence is refused after a change of `user_zone.conf`, because the text has times in this zone. For Codex, supply the completed user input from the history of the thread.
A damaged delivery does not name its conversation. The record must then come from the current conversation of the recipient.
An `uncertain` or `damaged` delivery has no `retry`, because the recipient can have its messages. To send such a text again, send a new message.
A `retry` also ends the notice about the failed delivery, also when no person got it.
The new delivery can end as `failed` too. Its sender and the owner then each get a new message about it.

A refusal prints `REFUSED: <reason>`, changes no file and returns 2. A wrong option also returns 2, and stderr gives the reason. Each other failure returns 3.
When only the timer does not start after a `retry`, the restart is stored. The messages wait until the next `restore` starts the timer.
An earlier command can have stopped before it stored each file. The command then returns 3 and starts a `wake` that finishes the earlier change. Repeat the command after this `wake`. If the mailbox then has no such delivery, the earlier change is complete.
When the earlier command ended a damaged delivery, its file can stay in `delivery/`. A repeat is then refused, because no message names this delivery. Its messages are `confirmed`.

## `prompt record`

`prompt record --native <conversation> --at <time>` tells the mailboxes of a conversation that the user typed a prompt. Routine mail then waits for its quiet period after the prompt.
`--native` is `session:<id>` for a Claude conversation or `codex:<id>` for a Codex conversation.
`--at` is the time of the prompt in UTC, for example `2026-02-28T10:12:00Z`. Another offset is a usage error.
So is a time that is later than the clock by more than `courier.clock.skew_seconds`.
A time that is later than the clock by less than this counts as the present time.

The command looks at the mailbox of the conversation and at the mailbox of the staff member that has this conversation now.
A mailbox that does not exist is not created, and a mailbox with no routine mail does not change.
An earlier prompt never replaces a later one, so a second call with the same time changes nothing.
The command starts no timer and changes no stored deadline. At the deadline, the delivery compares the prompt time with the quiet period and waits longer when necessary.

The command prints nothing to the standard output. It returns 0 when each mailbox that it found has the time or does not need it.
It returns 3 when it cannot confirm this, and stderr names each cause. These are examples:

- The routing index is absent or does not fit the staff record. The mailbox of the conversation still gets the time. The command does not build the index, because the user waits for the prompt.
- Another process holds a mailbox for one second, or a mailbox is damaged, for example when it holds mail and has no schedule. The other mailbox still gets the time.

After the repair of the cause, the same call is safe.

## `prompt hold` and `prompt settle`

Use these commands for Codex. They control the quiet period for routine mail and retries. Neither command confirms delivery.

1. Run `prompt hold --thread <id> --turn <id> --at <time> --digest <sha256>` when the `UserPromptSubmit` hook starts.
2. Run `prompt settle --thread <id> --turn <id>` after the hook returns.

Use the bare UUID of the thread and a nonempty turn ID of at most 64 bytes.
Use the time rules of `prompt record`.
Give the SHA-256 digest of the exact prompt text as 64 lowercase hexadecimal digits without a prefix.
Both commands leave stdout empty. A thread without a mailbox needs no action.
Both commands return 2 for invalid options. They return 3 if the search of the staff member or a mailbox update fails.
If an earlier timer fails to start, `settle` reports the error on stderr and keeps the later timer.

`hold` checks the same mailboxes as `prompt record`. It stores a hold only for routine mail and reads no history.
The latest prompt or hold sets the quiet period. Each mailbox keeps up to 64 holds.
When another hold arrives, the mailbox counts the oldest as a user prompt.

`settle` checks the last 64 KiB of the thread history.
A user turn counts as a prompt, even when the user pastes a copy of a delivery.
For a queue turn, the completed input must match the thread, turn and digest.
Its client ID must name a claim or a direct delivery record in that mailbox.
Only then does the mailbox remove the hold without counting a user prompt.
If this makes routine mail due earlier, the command can start an earlier timer.

Each wake pass also checks holds before it selects due work.
A pass does not check them if the staff member is not in the staff record or if its recovery has more work.
`settle` keeps the hold of a thread without a staff entry.
A retry that the mailbox postponed during a hold keeps its later time.
Without proof, the hold lasts one quiet period. The next pass removes expired holds.
This can happen when delivery ends before `settle` or when a direct send confirms delivery immediately.
The commands do not search receipt pages. A receipt page needs the message ID, and the input gives only the delivery ID.

## Routing index

`staff-index build` reads the staff record and replaces its index in one step.
`--staff <path>` names the record. The default is `$STAFF_FILE`, or `~/.local/state/staff/staff.json`.
`--out <path>` names the index. The default is `staff.index.json` in the folder of the record. A path that is the staff record itself is a usage error.
A row that cannot be read stops the build, and the old index stays. So does a record with a `schema` other than 2 or with more than 16,777,216 bytes. A record without `schema` is accepted.
The read limit `courier.attempt.read_bytes` does not apply to this command.
A record that changes during the build starts it again. After three tries the build stops, and the old index stays.
Two builds do not replace an index at the same time, and an index never replaces the index of a newer record.

`staff-index lookup <address>` prints the recipient of an address and the bytes that it read, as one JSON line.
It reads the index in the folder of the record and writes nothing.

| Address | Recipient |
| --- | --- |
| `<name>` | The staff member with this current or former name, in upper or lower case |
| `staff:<id>` | The staff member with this ID |
| `session:<id>` | The Claude conversation with this lower-case UUID. Local sends check for a conversation without a current staff row. |
| `codex:<id>` | The Codex conversation with this ID, which is a lower-case UUID |

`machine` is the machine in the staff record.
When no staff row names a conversation, `staff-index lookup` prints `assumed_machine` in place of `machine`.
The conversation can be absent or on another machine. Use `--machine <alias>` to name that machine.

For a new local message to such a Claude conversation, `send` checks session records first.
A record counts even after the process ends. Without a record, `send` checks for a transcript in each project folder.
One match in either source lets the message proceed immediately.
After a complete check finds nothing, `send` repeats the check because the sender can know the ID before Claude writes the record.
With `--id`, `send` checks the mailbox before it waits.
A reservation, index entry or receipt for that ID from any sender lets the usual route decide the result.
A mailbox read error also ends the search and lets the usual route continue.
The final check starts when the search time ends or after the last scheduled wait, even if the clock stops.
If that check finds nothing, `send` refuses the message and stores nothing.
An incomplete check lets the message proceed. This includes a missing folder, a damaged record or a limit that stops the search.
Staff addresses, current staff conversations, remote destinations and Codex conversations skip this search.

Each of these addresses gives `REFUSED`:

- A staff name or staff ID that identifies no staff member or more than one.
- The address of a worker.
- A staff member whose row gives no agent family or no known machine.
- An address of a form that the program does not deliver to, such as `user`.
- A conversation address whose ID is no lower-case UUID, such as `session:undefined`.

An index that is absent or does not fit the record gives `FAILED`.

## Claude Courier

The Courier is the Claude session of the staff member that has the duty `claude-delivery`.
A sender gives it one request at a time through sockets. No file holds the text of a message.
The folder of the sockets is `$XDG_RUNTIME_DIR/cargo-courier`.
With no `XDG_RUNTIME_DIR`, it is `run` in the state folder `$XDG_STATE_HOME/cargo-courier`.

A delivery searches the Claude session records for the process of the recipient. One search accepts at most 256 records with 131,072 bytes together.
Above a limit, nothing goes out, and the cause names the limit. This does not mean that the recipient has no process.
Direct mail then gives `FAILED`, or `PENDING` with `--id`. Above the byte limit, stored mail stays in the mailbox and goes later, and this uses no try.

### `listen`

`listen --session <ID>` waits for the requests to the Courier.
The Courier starts it and reads its output. Other processes, for example a shell, can be between the Claude process and the command.
Its standard input must be a pipe or a socket that the Courier holds open. The command refuses another input, because only a pipe or a socket shows the end of the Courier.
`--session` is the conversation of the Courier. The command does not read the staff record.
At its start, the command goes up its parent processes to the first one with a valid Claude session record. The record must have the conversation of `--session`. If it has another conversation, or if no parent has a record, the command returns 3 with the reason and makes no file.
A nearer session record that is damaged or too large stops the search. The command then also returns 3 and makes no file.
The session records are in `$NOTIFIER_SESSIONS_DIR`, or in `~/.claude/sessions`.
A sender finds the command through the conversation of the duty holder. When the duty moves to another conversation, start the command for that conversation. A new `delivery_generation` alone needs no new start.
When the Claude process of the Courier changes its conversation, end that `listen` and start one for the new conversation.
The command prints one line for each request:

```json
{"request_socket":"<path>"}
```

It accepts a request only from a process that runs the same program.
Only one process can listen for one conversation.
At its start, the command removes the sockets of each sender that a signal ended. A folder that it cannot remove does not stop it.
The command ends when the other end of its standard input closes, and then removes its files.

`listen --check --session <ID>` tells whether a sender can use the endpoint of this conversation.
It requires that the Claude process of the Courier and its `listen` process run. It sends no request, makes no file and does not read the staff record. It accepts any standard input.
The exit status is 0 when the endpoint is usable, 3 when it is not usable and 2 for a wrong command line.
The command prints nothing on stdout. With the status 3, the reason is the last line on stderr.
Faults of the settings can print lines on stderr before the reason, also with the status 0.

### `hook-check`

`hook-check [--otherwise <program> <argument>...]` reads the input of a `PreToolUse` hook from the standard input.
A `SendMessage` call to the socket of a request needs the approval of the sender.
The sender approves one call with the exact text and address, from the Courier only.
The command prints the decision `allow` or `deny` in the form that Claude reads.
An input with a repeated key, above 18,907,136 bytes or with more than 128 levels is always denied.
Each other input goes to the `--otherwise` program without a change. The command gives the output and the exit code of that program.
With no `--otherwise`, the command prints nothing and returns 0.

A failure of the check itself returns 2, and stderr gives the reason and another way to send the text. Claude stops the tool call at this status.
Examples are an absent home folder and an `--otherwise` program that does not start.

This entry in the Claude settings starts the check:

```json
{
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "SendMessage",
        "hooks": [
          { "type": "command", "command": "cargo-courier hook-check", "timeout": 10 }
        ]
      }
    ]
  }
}
```

The check decides about a request in 5 seconds or less. Keep the time limit of the hook above this time.
Claude lets the tool call run when the hook reaches its time limit, when a signal ends the hook and when the program is absent.
The Courier then gets no approval from the check, and the sender refuses the request.

## Receipt from a Codex conversation

The command first tries the server in the account folder.
On macOS, a missing server stops delivery.
On Linux, the command then tries the socket of the account in `$XDG_RUNTIME_DIR`.
If neither socket answers, only one proven client with no other possible owner permits a start.
The command uses the executable of this client.
A removed executable stops the start.

The staff record must name the account, also for a `codex:<id>` address.
The server proves ownership when it has the thread loaded.
On Linux, the command also checks histories that clients open for writing under the account’s `sessions/` folder.
A client of this account that writes only this thread’s history proves ownership.
A client that also writes another history is a possible owner.
The command reads the command line of each `codex` process that writes this thread’s history. It reads the environment only of a client that writes no other history. When the system gives an empty text for one of them, the proof stops. Stored mail waits. Direct mail gives `FAILED`, or `PENDING` with `--id`.

After it connects to a server, the command reports several owners and writes nothing in these cases.
If neither socket answers, the command reports no server in these cases.

- Another app server writes this history.
- A client of another account writes only this history.
- Two or more programs prove ownership.
- A possible owner exists alongside a proven owner.

Otherwise, the command reports no owner if no program proves ownership.
A new standalone client opens its history file on its first turn. Until then, stored mail waits and direct mail fails.

The history search counts up to 16,384 entries across the folders of a thread.
More entries stop mail to that thread.
Every search counts each entry directly in `archived_sessions/`, including folders.
More than 16,384 entries there stop mail to all threads.
The same limit applies to `prompt settle` and each wake pass.
Above the limit, neither can prove the turn from the history.
Without proof, a hold delays routine mail for one quiet period.

The command saves the end of the newest history file before submission.
Only an `item_completed` event for a `UserMessage` in that thread can confirm the delivery.
The event must have the delivery ID and the exact text that the command sent.
A queue reply proves only that the queue accepted the message. The queue keeps it after the process ends.
If a file moves to the archive during a check, the check stops. The command never repeats a possible write.

### Codex servers on Linux

The command needs `systemctl`, `systemd-run` and `timeout` in `PATH`.
Each account has one user unit.
The unit name uses a hash of the real path of the account folder.
The unit has a private network and a private socket folder.
Each proof asks the server of the unit to disable remote control before it checks the thread.
A refusal of this request permits delivery.

The kernel limits each server and the sum of all servers in `cargo_courier_codex.slice`.
Before each start, the command sets the slice limits. It then checks the memory limit and the swap limit.
After a start, the command checks two memory limits in the kernel, one for the slice and one for the server.
It checks both before each use of the unit socket, including submission.
If the server has no group folder, the server ended and the command sends nothing.
The next attempt reads the state of the unit and applies the rules for ends below.
Otherwise, the command treats a limit it cannot read as a wrong limit.
With a wrong limit, the command sends nothing and tries to stop the unit.
If the stop fails, the command repeats the check before the next use of the unit socket.
The slice has room for its servers and 32 MiB more. This reserve is for file pages of ended servers.
By default, two servers can run at the same time.

The command records the start time and the lifetime before it starts a unit.
A start error or an early end counts once, even if the server reports success.
For a unit that is inactive or absent, the command uses the time of its next check as the end.
If that check comes after the lifetime, an early end without an error does not count.
A failed reset cannot count the same end twice.
An end at or after the original lifetime does not count.
A change to the lifetime affects only new starts.
A server that still runs when the request expires can answer the next request.
The third consecutive failure pauses starts for this account.
After the pause, the command can start one server.
Another failure starts a new pause.
When the server of the unit accepts a message, the command clears the count and keeps the open start.
A delivery through the account socket leaves the record unchanged.

Direct mail can give either result below.

- `FAILED: all places for Codex servers are in use`
- `FAILED: the Codex server of this account ended 3 times; the next start is possible at <time>`

With `--id`, an earlier command can have sent the message, so the result is `PENDING` with the same cause.
In both cases, stored mail waits without a try.
All commands of the user share the lock `$XDG_RUNTIME_DIR/cargo-courier-codex.lock`, even with different state folders.
A start holds this lock until the server accepts the connection, so other starts wait.
The state folder holds `codex-servers.json`.
The record holds up to 32 accounts and 16 KiB.
A write keeps the newest accounts and drops entries older than 14 days.
The command treats a damaged or oversized record as empty.
The next write replaces it.
A file system error during the read prevents a start.

## Receipt from a Claude conversation

A message is `confirmed` only when the transcript of the conversation has its complete text.
The transcript is the file `<conversation>.jsonl` in one project folder of `~/.claude/projects`.
An idle conversation records the message as a `user` record. A conversation at work records it as an `attachment` record when its running step ends.
A record of the input queue never makes a message `confirmed`. For direct mail it proves `submitted`, and the checks continue. A notice about direct mail also uses it. For stored mail it changes nothing.
A conversation with no transcript, or with two different ones, gets no delivery.

`courier.receipt.check_age_seconds` lists the check ages in seconds. Each age measures the time from submission to the check. The first check comes directly after the submission and uses the first age, also when this age is not 0. Direct mail uses only the ages that fall after `send` ends. More numbers give more checks.
The default for both Claude and Codex is 0, 30, 90, 300 and 900 seconds. Thus a recipient at work can take a message up to 15 minutes later, and the last check can still find it.
During `send`, direct mail has one check each second until its time limit `size.short.seconds`. The checks end earlier with a proof, with no bytes left or when the transcript cannot be read.

Each check starts where the last one stopped, and reads `courier.receipt.check_bytes` at most. The default is 1,048,576.
This limit is also valid for the last check. It can miss an input that comes after more bytes of other records, and the delivery is then `uncertain`.
The smallest value of `courier.receipt.check_bytes` is 147,466, which is enough for the record of a group with the default `courier.batch.bytes`. For larger groups, or for text with many quotes or line ends, increase it.
All receipt checks of one attempt share `courier.attempt.read_bytes`. Its default and its largest value are 2,097,152. When too few bytes are left for one more check of stored mail, the delivery is `uncertain` before the last check.
`courier.receipt.check_bytes` must be at most `courier.attempt.read_bytes`. If it is larger, both settings take their defaults.

A stored message with no proof after the last check stays in the mailbox, and the program does not send it again.
Its delivery is then `uncertain`, and the sender and the owner each get one message about it.
A damaged delivery record in the mailbox also gives these messages, at any time.

### Later checks of direct mail

When `send` ends with no proof that the conversation read a direct message, it tries to store a delivery record in the mailbox of the recipient. It then prints `submitted` or `unknown`. With a stored record, the timer of this mailbox does the later checks.
The record has the message ID, the sender, the recipient, a checksum and the position in the transcript. It never has the text of the message. A proof removes the record and gives no notice.
After the last check with no proof, the sender gets one urgent notice, and the record is removed. The notice says one of these results:

| Result of the last check | What to do |
| --- | --- |
| The process that had the conversation at the submission ended, and no record in the transcript of that conversation shows that it read the message | You can send the message again. A second copy is possible. |
| This process still runs, and the message was in its input queue | Do not send it again. The process can read it later. |
| This process still runs, and the transcript of that conversation has no record of the message | Ask the recipient before you send it again. |
| The Codex queue accepted the message | It can still arrive. Do not send it again. |
| No reply shows that the Codex queue accepted the message | It can still arrive. Ask the recipient before you send it again. |
| The check did not end, and the notice has the cause | Ask the recipient before you send it again. |

A conversation that starts again after the submission is another process, so it does not count as the process that had the conversation at the submission.
When no notice can reach the sender, the owner gets the text with the reason. When the owner cannot get it either, the record stays, and the command tries again after `courier.repair.interval_seconds`.
The later checks use the bytes of `courier.attempt.read_bytes` that `send` did not use. With no bytes left, the first later check is the last one, and it gives a notice with this cause.
One mailbox has at most 16 of these records. When the record cannot be stored or its timer does not start, `send` names the cause on stderr, and `SEND_ACTION` says that no later check follows. When that record cannot be removed again, `SEND_ACTION` says that a later check can send a notice. The result stays the same.
A `send` that is stopped before it stores the record gives no notice. When it stops before the start of the timer, the notice can come late.
`status` has no answer for direct mail, also while a record exists.

## Results

`send` and `status` print one result line, `<HEADER>: <detail>`.

| Header | Exit | Meaning |
| --- | ---: | --- |
| `SENT` | 0 | The session of the recipient has the message. `SEND_STATE` says if it is proved that the conversation read the message. |
| `KEPT` | 0 | The mailbox has the complete message and a recovery deadline. |
| `REFUSED` | 2 | Rejected before any write. This command kept nothing. |
| `FAILED` | 3 | Proof exists that the destination did not accept the message. |
| `HELD` | 4 | The repeat rule held this copy. |
| `PENDING` | 5 | The program does not know the outcome. A second send can make a duplicate. |

These lines can follow, in this order:

```text
SEND_HANDOFF: resume | batch
SEND_ID: <message ID>
SEND_STATE: saved | submitted | confirmed | failed | uncertain | unknown
SEND_ACTION: <one sentence>
```

`SEND_HANDOFF` shows what holds a routine message: `resume` for a paused or stopped recipient, `batch` for the quiet period.
When the first request of `send` gives `KEPT`, an absent line means that no pause and no batch held the message at that time.
`status` never prints the line. After a lost reply, `send` can also omit it. In these results, and after `PENDING`, an absent line does not prove that nothing holds the message.

Each other command returns 0 for success, 2 for a usage error or a refusal, and 3 for a failure.
When the result line cannot be written, `REFUSED` and `FAILED` keep their exit codes. Each other result returns 5, because the caller does not know it.
Without a home folder and without `CONF_DIR`, `send` prints `REFUSED` and `status` prints `PENDING`.

## Log

The commands record mailbox results as JSON lines in `log/courier.jsonl` in the state folder.
When the local Claude search refuses a message, `send` writes no log line.
For direct urgent mail, only a held copy gets an admission line with the outcome `repeat_held`.
A line has the time, the step, the mailbox, the IDs of the messages and of the delivery, the outcome and the bytes. It never has the text of a message.
When the file would pass `courier.log.file_bytes` (1 MiB), it becomes `courier.1.jsonl`, and each older file gets the next number. At most `courier.log.files` files (4) stay.
When a folder or another entry that is no file has the name of a log file, for example `courier.5.jsonl`, the rotation moves and removes nothing. The commands still write their lines to `courier.jsonl` and name the entry on stderr. While the entry stays, `courier.jsonl` can pass its size limit.
The cleanup removes a log file that got no line for `courier.log.keep_days` days (7), also while such an entry stays.
When `log/` is a symbolic link, the commands write no line and remove no log file. When `courier.jsonl` is a symbolic link, the commands write no line.
An error of the log gives one line on stderr. It changes no result and no exit code.

## Settings

The settings are in `waits.conf`, `send.conf`, `machines.conf`, `codex_daemon.conf`, `send_repeat_guard.conf` and `user_zone.conf`.
The folder is `$CONF_DIR`, or `~/.claude/config`.
Outside `waits.conf`, a missing or invalid setting takes its default. The command names it on stderr. The missing settings of one file are in one line.
`courier.route.claude` and `courier.route.codex` are `off` by default.
On macOS, only the account server can prove that it has the Codex thread.
A changed `courier.receipt.pages` applies to new mailboxes only.
The repeat guard uses `send_repeat_guard.conf`. Each mailbox counts copies from the same sender with the same text.

- `repeat_count` sets the first copy to hold. The default is 3. The guard holds that copy and all later copies.
- `window_seconds` sets the time from the last copy, including a held copy. The default is 1800 seconds.
- `max_keys` limits the number of sender and text pairs. The default is 256. The oldest pair leaves first.

The guard skips `--human` and service notices. It removes a new direct count after proof that delivery failed. An uncertain delivery keeps its count.
The first direct count can create a mailbox. It sets a cleanup time and starts no timer. Run `restore` to arm the timer.
Without timer support, a direct send creates no mailbox. A stopped mailbox accepts no new counts.

These counts have a largest value. A value outside its range is not valid.

| Setting | Range |
| --- | --- |
| `courier.batch.messages` | 1 to 32 |
| `courier.mailbox.routine_messages` | 1 to 512 |
| `courier.mailbox.urgent_messages` | 1 to 512 |
| `courier.receipt.page_entries` | 1 to 256 |
| `max_keys` in `send_repeat_guard.conf` | 1 to 512 |

The sum of `courier.mailbox.routine_messages` and `courier.mailbox.urgent_messages` is at most 512. So each of them is at most 511. With a larger sum, both settings take their defaults.
Routine mail leaves the places of `courier.mailbox.urgent_messages` free.
`zone` in `user_zone.conf` names the time zone of the `Sent:` line in a message, for example `Europe/Paris`.
A zone that is absent or not valid gives UTC.
The zone file comes from the first of these folders that has it: `$TZDIR`, `/etc/zoneinfo` and `/usr/share/zoneinfo`.
A relative path in `XDG_STATE_HOME` or `XDG_RUNTIME_DIR` is ignored.

### Wait times

Set both times in `waits.conf`. Both accept fractions of a second. Neither has a default.
The first line for each name wins. A line for `<key>.<host>` replaces the common value on that host.

| Setting | Range in seconds | Use |
| --- | --- | --- |
| `size.short.seconds` | 1 to 120 inclusive | All work on one urgent message |
| `size.fast.seconds` | At least 0.1 | One receipt read or the full search for a new local Claude conversation |

In `send.conf`, `courier.recipient.search_interval_milliseconds` sets the interval between looks. It accepts 1 to 1,000 whole milliseconds and defaults to 100.

A fault in one time leaves the other usable. Commands that need neither time report no wait fault.

- The recipient lookup uses the routine limit if the short time has a fault. The recipient role helps determine the priority.
- Urgent mail needs the short time. Local urgent mail also needs the fast time.
- Routine mail to staff needs neither time. A local Claude conversation needs the fast time only after a complete miss.
  A record, transcript or mailbox trace for `--id` lets delivery proceed.
- If a required time has a fault, `send` stops before it counts, stores or sends the message.
  It reports the fault and `FAILED` for a new ID. With `--id`, it reports `PENDING` and directs the caller to `status`.
- `wake` still sends stored mail. Without a valid fast time, stored and direct receipt checks wait for the repair interval.
  The claim keeps its bytes and check count. A fault alone never makes delivery uncertain, even after the last check age.
  A direct record with completed checks still gives its notice. The next pass after repair resumes due checks.

After it prints a result for a wait fault, `send` stores an urgent notice for the holder of `courier.alert.duty`.
Each `wake` pass with a fault also tries to store the notice, even without a due check.
The mark `machine-failures/wait-times.open` prevents a second notice. It changes to `.sent` after storage.
The notice and its open mark use `delivery_timeout`.
Correct both values in `waits.conf`. The next command that loads both valid times removes the mark.
A removal error goes to stderr and stops no command.

### Server settings

These settings in `send.conf` control the servers that the command starts on Linux.

| Setting | Default | Meaning |
| --- | ---: | --- |
| `courier.codex.server_minutes` | 15 | Time until the server stops, even if mail still arrives |
| `courier.codex.server_memory_mib` | 128 | Memory limit of one server in MiB |
| `courier.codex.all_servers_memory_mib` | 288 | Memory limit of the slice in MiB |
| `courier.codex.server_pause_hours` | 6 | Hours before the next start after three failures |

Use positive whole numbers.
The number of servers that can run at the same time is the slice memory less 32 MiB, divided by the memory of one server.
The pause can last up to 168 hours.
The slice must hold at least one server and 32 MiB.
Otherwise, both memory settings take their defaults.

## `measure`

`measure <scenario> --out <path> [--runs <number>]` runs other commands of the program and reports what each of them uses.
The folder `--out` must be absent or empty, and its absolute path must not have a `:`, which ends a folder name in `PATH`. `--runs` repeats the scenario, and its default is 1.
Each run has its own machine, and `limits` has one for each group of cases. A machine is a folder with its own settings, staff record and state. No command gets a variable or a path of the caller, and no message goes to a real conversation. `measure` does the work of the Claude Courier, the Codex server and the recipient. The report excludes model time.

Each run keeps its sockets in a folder in `TMPDIR`.
If you do not set `TMPDIR`, the system selects the temporary folder.
The absolute path of the temporary folder must leave room for the process ID and the socket names.
These limits allow for the longest process ID on each system.

| System | Digits in the process ID | Maximum path length in bytes |
| --- | ---: | ---: |
| Linux | 7 | 45 |
| macOS | 5 | 43 |

Each digit less in the process ID permits one more byte in the path.
The default temporary folder on macOS has a path that is too long.
Set `TMPDIR` to a folder with a shorter path before you run `measure`.
If the path is too long, `measure` returns 2 before it creates any file or folder.
The command refuses paths with invalid UTF-8 or control characters.
It also returns 2 if the folder is absent, the path names a file, or the program cannot make the path absolute.

At the end, `measure` removes its machines.
A signal that stops `measure` can leave these folders.

- `--out` can contain `courier-<process ID>-<number>`.
- The temporary folder can contain `c<process ID>-<digit>`, with a digit from 0 to 9.

Remove the folders of the stopped process by hand.

The command returns 0 for success, 2 for a usage error, and 3 when a run or a case failed. The first failed run is the last one.
When `--out` has a file or a link with the name of a report file at the end, it stays as it is, and the command returns 3.

| Scenario | What it measures |
| --- | --- |
| `startup` | The start of the program, first with no page of it in the file cache, then with all of them |
| `send-stored` | `send` to a mailbox with a short text, a long text and a long text that JSON makes longer |
| `send-direct-claude` | `send --urgent` to a Claude conversation that reads the message at once |
| `claude-stored` | The delivery of one stored message, and of a group of two long messages in one notice |
| `hook-check` | `hook-check` with the largest input that it accepts |
| `listen-idle` | The memory of `listen` after its start, after 60 seconds and after 100 requests. It takes more than one minute. |
| `listen-short` | The same with no idle time and with 25 requests |
| `receipt-checks` | Each receipt check of a message that the recipient never records. It takes 15 minutes. |
| `status` | `status` of a stored message |
| `prompt-record` | `prompt record` for a conversation with a stored message |
| `urgent-deadline` | `send --urgent` to a conversation that does not read the message before the deadline |
| `wake-not-live` | Two `wake` passes over a mailbox with mail whose recipient has no process |
| `restore-paused` | `restore` with stored mail for a paused recipient |
| `limits` | Commands that reach a limit. Each case passes only when the command stops there and gives the correct result. |
| `mailbox-full` | `send` until a mailbox has the largest number of messages that the default limits permit, and one `wake` over it. The mailbox also has 64 held prompts and the records of 16 direct messages with no proof of their arrival. |
| `receipts-day` | The receipts of 3,072 messages in one day, and `status` of a message on the largest page. It takes several minutes. |
| `cleanup` | The removal of expired temporary files: a pass that a signal stops after its removals, the pass after it, and two passes with no interruption |
| `wake-empty` | One `wake` over a mailbox whose mail is not due |
| `wake-batch` | One `wake` with the largest number of messages in a group, and one with the largest text |
| `batches-20` | 20 mailboxes whose routine mail is due at one time, with one urgent message at the same time. `measure` starts each later pass at the time that the timer program got. |
| `repair` | `repair` of a mailbox whose last pass failed |
| `restore-130` | `restore` of 130 mailboxes whose timers all exist |
| `traffic-day` | The mail of one day for 8 mailboxes. Each hour has four routine messages and one urgent message for each mailbox. It takes several minutes. |
| `codex-stored` | A Codex server receives stored messages of 512 bytes and 16 KiB, then two messages in one notice near 32 KiB. |
| `send-direct-codex` | A Codex server receives direct urgent messages of 512 bytes and 16 KiB. |
| `codex-receipt-late` | One submission and five receipt checks. The history shows the input just before the last check. |
| `prompt-hold-settle` | `send` stores routine mail for a Codex thread. Then `prompt hold` and `prompt settle` process a user turn. |

The Codex scenarios use a private account and thread.
On Linux, `codex-stored`, `send-direct-codex` and `codex-receipt-late` check the owner of the thread.
The number of Codex processes that the user runs changes the results of these three scenarios.
For each later receipt check, `codex-receipt-late` moves the submission time in the private claim back by one interval.
The system clock stays unchanged.

In `prompt-hold-settle`, the result `settled prompt holds` is 1 when the history proves the user turn.
A result of 0 means the run found no proof and the hold remains.
That row is invalid. Repeat the measurement.

### Report of `measure`

`report.md` is a table for a person. `report.json` has the same numbers for a program, with times in microseconds and sizes in bytes.
Each run has one row for each command and one row for the sum. The processor time and the peak memory of a command include the programs that it started and waited for.

- The elapsed time of a run is the time from the start of its first command to the end of its last one. It includes the waits between them.
- The `Floor` is the peak memory of the small process that starts a command, before that start. On Linux, the peak memory of the command includes it, so a peak near the `Floor` does not show how much less the command used. Both counts are approximate, so the peak can be a little below the `Floor`. On macOS, the peak does not include the `Floor`.
- The size of a notice is the size of the text that the recipient got, with the lines of the program.
- The time of the first input ends at the approved request, before the command writes the message to the recipient.
- The peak memory of a sum is the largest peak of one process.
- `Settings` names each setting that the scenario changed. A run with the default settings has no such line, and `limits` does not give its settings. The direct messages of `mailbox-full` come from a machine with short time limits, which the report does not name.
- The storage scenarios put all commands with the same name in one row of a second table. It has the number of the commands, the largest values of one command and the sums of all.
- A third table shows what each part of a mailbox uses at the end: its files, their length, the largest file and the size on the disk. For `batches-20`, this is the mailbox of the urgent message. `restore-130` and `traffic-day` have no such table.
- `Result` gives the numbers that belong to one scenario only, for example the calls of the timer programs.
- `Read` and `Written` are the counts of the system. They include the line with which the command gives its own count to `measure`, but not the bytes that it took from a socket.
- `Counted` is the count of the program itself. It also has the bytes from a socket and the text of `--text`. The bytes that no reader counts are the unused input of `listen`, the error text of a timer program that failed, and the data that macOS gives about a process.
- `Started` is the number of processes that the command started. The timer programs of the machine are small fixtures that start no timer, so the report has no time and no memory of the real programs. Each fixture writes one line for this count, and `Written` includes it.

`measure` gives each of its commands the variable `COURIER_MEASURE_FILE`. When it is set, each command adds one line to that file at its end: its process ID and its count of the bytes that it read.
A count can be incomplete. The report then gives the reason and no number, and each sum with that count is incomplete too.

- On macOS, `Read` and `Written` are always incomplete, because the system does not give them.
- `Counted` and `Started` are incomplete when a signal stopped the command, or when the command could not write its counts.
- The first start of `startup` is absent on macOS, and also when `--out` is on a file system in memory. The program cannot be removed from the file cache there.

## Check of the encoder

This command compares the installed Claude Code with the recorded texts of the message encoder:

```text
python3 crates/cargo-courier/tests/fixtures/claude_frame/check.py
```

It needs Python 3.12 and Linux. When `source.claude_code` in `cases.json` is the installed version, it ends at once and starts no session.
For another version, it starts a test session of Claude Code with the present account, which must trust the folder of the check. The session sends each text to a private socket and gets one message. Then the check stops it. The transcript of the session stays in the account.
The check leaves out the empty text, because Claude Code does not send it, and prints its name.
The check returns 0 when each other text and the form of the transcript are the same. It returns 1 for a difference, with both versions and the names of the texts. It changes no file of the repository: write the new version to `cases.json` after a pass.

## Check of the removals

This command runs the program on Linux with hostile entries in its folders:

```text
cargo nextest run -p cargo-courier --test removal --run-ignored only
```

It needs `bwrap` (bubblewrap) in `PATH` and user namespaces that the system permits. Without them, the tests fail and name `bwrap`.
In the sandbox, the program can write only in the folders of the test: the state, the sockets, the log files of the fixtures, an outside folder and a private folder in the place of `/tmp`. It has no network and no session bus.
Links, unknown files, unknown folders and stored names lead to the outside folder or are not of the program. The tests prove for these cases that a command removes or replaces its own files, and that the outside folder and the unknown files stay the same.
The normal test run ignores these tests.

## Memory of a helper

The memory of a helper is the memory that one idle `listen` process adds to the machine.
On Linux it is `Pss` in `/proc/<pid>/smaps_rollup`. `Pss` has no pages in swap, so the report gives `SwapPss` in its own column. The complete memory is the sum of both.
On macOS it is the physical footprint of the process, which has the compressed pages and the pages in swap. The system does not give them apart, so the column gives that reason and no number.
