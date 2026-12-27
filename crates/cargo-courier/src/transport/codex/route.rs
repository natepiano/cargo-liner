//! The proof that one server owns a Codex thread.

use std::io::Error;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;

use super::client::Client;
use super::client::ClientError;
#[cfg(target_os = "linux")]
use super::client_process;
#[cfg(target_os = "linux")]
use super::client_process::AccountServer;
use super::constants::CONTROL_SOCKET;
use super::constants::LOADED_THREADS;
use super::constants::READ_THREAD;
use super::constants::USER_SOURCE;
use super::history;
use super::owners::PossibleOwner;
use super::owners::StandaloneOwners;
#[cfg(target_os = "linux")]
use super::server_constants::DISABLE;
use super::socket;
#[cfg(target_os = "linux")]
use super::unit::Availability;
#[cfg(target_os = "linux")]
use super::unit::Unit;
use crate::bounded::file_tail;
use crate::bounded::file_tail::Cursor;
use crate::budget::Budget;
#[cfg(target_os = "linux")]
use crate::config::Settings;
use crate::identity::NativeId;
use crate::identity::StaffId;
use crate::process::Liveness;
use crate::process::ProcessError;
use crate::process::ProcessIdentity;
use crate::routing::DutyHolder;
use crate::transport::RouteError;

/// The ID of a Codex thread. A conversation of another family has no such value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "NativeId", into = "NativeId")]
pub(super) struct CodexThread(pub(super) String);

impl TryFrom<NativeId> for CodexThread {
    type Error = RouteError;

    fn try_from(native_id: NativeId) -> Result<Self, Self::Error> {
        match native_id {
            NativeId::Codex(thread) => Ok(Self(thread)),
            NativeId::Claude(_) => Err(RouteError::WrongFamily),
        }
    }
}

impl From<CodexThread> for NativeId {
    fn from(thread: CodexThread) -> Self { Self::Codex(thread.0) }
}

/// The program that takes the messages of the thread from the queue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ThreadOwner {
    /// The server of the account has the thread.
    Daemon,
    /// A client without the server has the thread. The server only fills the queue.
    Standalone { client: ProcessIdentity },
}

/// The facts that `CodexTransport::prove` found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CodexRoute {
    pub(super) thread:   CodexThread,
    /// The staff member of the thread. Its row names the account.
    pub(super) staff_id: StaffId,
    /// The configuration folder of the account. Another account can have the same thread and
    /// another queue.
    pub(super) home:     PathBuf,
    pub(super) server:   ProcessIdentity,
    pub(super) owner:    ThreadOwner,
    pub(super) courier:  DutyHolder,
    /// The start of the next search for the completed input.
    pub(super) cursor:   Cursor,
}

impl CodexRoute {
    /// Checks that the programs still run and the client still writes only this history.
    pub(super) fn require_alive(&self, budget: &mut Budget) -> Result<(), RouteError> {
        let client = match &self.owner {
            ThreadOwner::Daemon => None,
            ThreadOwner::Standalone { client } => Some(client),
        };
        for process in [Some(&self.server), client].into_iter().flatten() {
            if process.liveness(budget)? != Liveness::Alive {
                return Err(RouteError::NoServer);
            }
        }
        #[cfg(target_os = "linux")]
        if let Some(client) = client {
            client_process::require_thread(client, &self.cursor, &self.home, budget)?;
        }
        Ok(())
    }
}

impl From<ProcessError> for RouteError {
    fn from(error: ProcessError) -> Self {
        match error {
            ProcessError::Budget { source, .. } => source.into(),
            error => Self::Read(Error::other(error)),
        }
    }
}

/// The socket that took the connection determines which record can change.
pub(super) enum Endpoint {
    Account,
    #[cfg(target_os = "linux")]
    Unit(Unit),
}

pub(super) enum ServerSearch {
    Connected(UnixStream, ProcessIdentity, Endpoint),
    #[cfg(target_os = "linux")]
    Absent(Unit),
}

/// Search both sockets. A failed kernel check never permits a second start.
pub(super) fn connect(
    home: &Path,
    #[cfg(target_os = "linux")] settings: &Settings,
    budget: &mut Budget,
) -> Result<ServerSearch, RouteError> {
    match socket::at_socket(&home.join(CONTROL_SOCKET), budget) {
        Ok((stream, server)) => Ok(ServerSearch::Connected(stream, server, Endpoint::Account)),
        #[cfg(target_os = "linux")]
        Err(RouteError::NoServer) => {
            let unit = Unit::of(home)?;
            match unit.existing(&settings.codex_servers, budget)? {
                Availability::Absent => Ok(ServerSearch::Absent(unit)),
                Availability::Connected(stream, server) => Ok(ServerSearch::Connected(
                    stream,
                    server,
                    Endpoint::Unit(unit),
                )),
            }
        },
        Err(error) => Err(error),
    }
}

/// Saves the history cursor and finds the owner of `thread` and its queue server.
///
/// This loads no thread. A standalone client can own a thread that the server
/// has not loaded. A client that starts after the search can escape the check for two owners.
pub(super) fn find_owner(
    thread: &CodexThread,
    home: &Path,
    #[cfg(target_os = "linux")] settings: &Settings,
    budget: &mut Budget,
) -> Result<(Cursor, ProcessIdentity, ThreadOwner), RouteError> {
    let file = history::history_file(home, &thread.0, budget)?;
    let cursor = file_tail::cursor_at_end(&file, budget)?;
    let server_search = connect(
        home,
        #[cfg(target_os = "linux")]
        settings,
        budget,
    )?;
    let (stream, server, endpoint, standalone_owners) = match server_search {
        ServerSearch::Connected(stream, server, endpoint) => {
            #[cfg(target_os = "linux")]
            let standalone_owners = client_process::standalone(
                &cursor,
                home,
                AccountServer::Connected(server.pid),
                budget,
            )?;
            #[cfg(not(target_os = "linux"))]
            let standalone_owners = StandaloneOwners::default();
            (stream, server, endpoint, standalone_owners)
        },
        #[cfg(target_os = "linux")]
        ServerSearch::Absent(unit) => {
            let standalone_owners =
                match client_process::standalone(&cursor, home, AccountServer::Absent, budget) {
                    Err(RouteError::SeveralOwners) => return Err(RouteError::NoServer),
                    result => result?,
                };
            let ([owner], PossibleOwner::Absent) = (
                standalone_owners.proven.as_slice(),
                standalone_owners.possible,
            ) else {
                return Err(RouteError::NoServer);
            };
            let (stream, server) = unit.start(owner, settings, budget)?;
            (stream, server, Endpoint::Unit(unit), standalone_owners)
        },
    };
    let mut client = match endpoint {
        Endpoint::Account => Client::connect(stream, budget)?,
        #[cfg(target_os = "linux")]
        Endpoint::Unit(_) => {
            let mut client = Client::connect(stream, budget)?;
            match client.call(DISABLE, &json!({"ephemeral":true}), budget) {
                Ok(_) | Err(ClientError::Refused) => {},
                Err(error) => return Err(error.into()),
            }
            client
        },
    };
    let thread_presence = thread_presence(&mut client, &thread.0, budget)?;
    if thread_presence == ThreadPresence::Loaded {
        require_user_thread(&mut client, &thread.0, budget)?;
    }
    Ok((
        cursor,
        server,
        only_owner(thread_presence, standalone_owners)?,
    ))
}

fn only_owner(
    thread_presence: ThreadPresence,
    standalone_owners: StandaloneOwners,
) -> Result<ThreadOwner, RouteError> {
    let mut clients = standalone_owners.proven.into_iter();
    match (
        thread_presence,
        clients.next(),
        clients.next(),
        standalone_owners.possible,
    ) {
        (ThreadPresence::Loaded, None, _, PossibleOwner::Absent) => Ok(ThreadOwner::Daemon),
        (ThreadPresence::NotLoaded, Some(client), None, PossibleOwner::Absent) => {
            Ok(ThreadOwner::Standalone { client })
        },
        (ThreadPresence::NotLoaded, None, _, _) => Err(RouteError::NoServer),
        _ => Err(RouteError::SeveralOwners),
    }
}

/// Whether the server has a thread in its memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ThreadPresence {
    Loaded,
    NotLoaded,
}

fn thread_presence(
    client: &mut Client,
    thread: &str,
    budget: &mut Budget,
) -> Result<ThreadPresence, ClientError> {
    let mut parameters = json!({});
    loop {
        let page = client.call(LOADED_THREADS, &parameters, budget)?;
        let threads = page
            .get("data")
            .and_then(Value::as_array)
            .ok_or(ClientError::Form)?;
        if threads.iter().any(|id| id == thread) {
            return Ok(ThreadPresence::Loaded);
        }
        // A server that repeats a page stops at the read limit or the deadline.
        match page.get("nextCursor") {
            None | Some(Value::Null) => return Ok(ThreadPresence::NotLoaded),
            Some(Value::String(cursor)) if cursor.is_empty() => {
                return Ok(ThreadPresence::NotLoaded);
            },
            Some(Value::String(cursor)) => parameters = json!({ "cursor": cursor }),
            Some(_) => return Err(ClientError::Form),
        }
    }
}

/// Checks that a person or a staff member started the thread. A thread of a helper and a thread
/// that Codex does not store take no mail.
fn require_user_thread(
    client: &mut Client,
    thread: &str,
    budget: &mut Budget,
) -> Result<(), RouteError> {
    let parameters = json!({ "threadId": thread, "includeTurns": false });
    let reply = client.call(READ_THREAD, &parameters, budget)?;
    let facts = reply.get("thread").ok_or(ClientError::Form)?;
    if facts["id"] == thread
        && facts["threadSource"] == USER_SOURCE
        && facts["ephemeral"] == false
        && facts["parentThreadId"].is_null()
    {
        Ok(())
    } else {
        Err(RouteError::NoServer)
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::array;

    use serde_json::Value;
    use serde_json::json;

    use super::CodexRoute;
    use super::PossibleOwner;
    use super::ProcessIdentity;
    use super::ThreadOwner;
    use super::ThreadPresence;
    use super::USER_SOURCE;
    use crate::budget::tests;
    use crate::mailbox::LAST_READ_BYTES;
    use crate::mailbox::ROUTE_BYTES;
    use crate::mailbox::WRITE_BYTES;
    use crate::routing::LOOKUP_BYTES;
    use crate::transport::RouteError;
    use crate::transport::codex::constants::CONNECT_BYTES;
    use crate::transport::codex::constants::PROOF_BYTES;
    use crate::transport::codex::constants::RECHECK_BYTES;
    use crate::transport::codex::constants::REPLY_BYTES;
    use crate::transport::codex::fixture;
    use crate::transport::codex::fixture::THREAD;

    fn process(pid: u32) -> ProcessIdentity {
        serde_json::from_value(json!({ "pid": pid, "start": "a" })).unwrap()
    }

    #[test]
    fn a_thread_has_exactly_one_owner() {
        let owner = |thread_presence, clients: &[u32], possible| {
            super::only_owner(
                thread_presence,
                super::StandaloneOwners {
                    proven: clients.iter().copied().map(process).collect(),
                    possible,
                },
            )
        };
        assert_eq!(
            owner(ThreadPresence::Loaded, &[], PossibleOwner::Absent).unwrap(),
            ThreadOwner::Daemon
        );
        assert_eq!(
            owner(ThreadPresence::NotLoaded, &[7], PossibleOwner::Absent).unwrap(),
            ThreadOwner::Standalone { client: process(7) }
        );
        for possible in [PossibleOwner::Absent, PossibleOwner::Present] {
            assert!(matches!(
                owner(ThreadPresence::NotLoaded, &[], possible),
                Err(RouteError::NoServer)
            ));
        }
        let several: [(ThreadPresence, &[u32], PossibleOwner); 4] = [
            (ThreadPresence::Loaded, &[7], PossibleOwner::Absent),
            (ThreadPresence::NotLoaded, &[7, 8], PossibleOwner::Absent),
            (ThreadPresence::Loaded, &[], PossibleOwner::Present),
            (ThreadPresence::NotLoaded, &[7], PossibleOwner::Present),
        ];
        for (thread_presence, clients, possible) in several {
            assert!(matches!(
                owner(thread_presence, clients, possible),
                Err(RouteError::SeveralOwners)
            ));
        }
    }

    #[test]
    fn each_page_of_the_loaded_threads_is_read() {
        let first = json!({ "id": 2, "result": { "data": ["a"], "nextCursor": "b" } });
        for (data, expected) in [
            (json!([THREAD]), ThreadPresence::Loaded),
            (json!([]), ThreadPresence::NotLoaded),
        ] {
            let last = json!({ "id": 3, "result": { "data": data, "nextCursor": null } });
            let (client, mut server) = fixture::client(&[fixture::started(), first.clone(), last]);
            let found = super::thread_presence(&mut client.unwrap(), THREAD, &mut tests::ample());
            assert_eq!(found.unwrap(), expected);

            fixture::skip_request(&mut server);
            // The two messages of the start and the first page come before the second page.
            let requests: [Value; 4] = array::from_fn(|_| {
                serde_json::from_slice(&fixture::read_frame(&mut server).1).unwrap()
            });
            assert_eq!(requests[3]["params"], json!({ "cursor": "b" }));
        }
    }

    #[test]
    fn a_thread_that_no_person_reads_has_no_server() {
        let facts = |name: &str, value: Value| {
            let mut thread = json!({
                "id": THREAD,
                "threadSource": USER_SOURCE,
                "ephemeral": false,
                "parentThreadId": null,
            });
            thread[name] = value;
            let reply = json!({ "id": 2, "result": { "thread": thread } });
            let (client, _server) = fixture::client(&[fixture::started(), reply]);
            super::require_user_thread(&mut client.unwrap(), THREAD, &mut tests::ample())
        };
        facts("id", json!(THREAD)).unwrap();
        for (name, value) in [
            ("id", json!("a")),
            ("threadSource", json!("subagent")),
            ("ephemeral", json!(true)),
            ("parentThreadId", json!("a")),
        ] {
            let result = facts(name, value);
            assert!(matches!(result, Err(RouteError::NoServer)), "{name}");
        }
    }

    #[test]
    fn the_largest_reads_of_a_submission_stay_in_their_parts() {
        let before_the_write = [
            // The holder of the duty and the account, for the proof and again before the write.
            4 * LOOKUP_BYTES,
            // The cursor and the initial search of open files share the proof limit.
            PROOF_BYTES,
            CONNECT_BYTES,
            // The second search includes all reads of flags and process start times.
            RECHECK_BYTES,
        ];
        let sum: u64 = before_the_write.iter().sum();
        assert!(sum + LAST_READ_BYTES <= ROUTE_BYTES);
        const { assert!(REPLY_BYTES <= WRITE_BYTES) }
    }

    #[test]
    fn a_claim_can_store_the_route() {
        let stored = json!({
            "thread": format!("codex:{THREAD}"),
            "staff_id": "s0a1b2c3d4e5",
            "home": "/a",
            "cursor": {
                "path": "/a/history.jsonl",
                "identity": { "device": 1, "inode": 2 },
                "position": "start_of_file",
            },
            "server": { "pid": 7, "start": "a" },
            "owner": { "kind": "standalone", "client": { "pid": 8, "start": "b" } },
            "courier": {
                "staff_id": "s5e4d3c2b1a0",
                "session": format!("codex:{THREAD}"),
                "machine": "server",
                "generation": 4,
            },
        });
        let route: CodexRoute = serde_json::from_value(stored.clone()).unwrap();
        assert_eq!(serde_json::to_value(route).unwrap(), stored);

        let mut other_family = stored;
        other_family["thread"] = json!(format!("session:{THREAD}"));
        assert!(serde_json::from_value::<CodexRoute>(other_family).is_err());
    }
}
