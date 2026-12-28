//! The proof of the route and the one request to the queue.

use std::path::PathBuf;

use super::client::Client;
use super::constants::CONNECT_BYTES;
use super::constants::PROOF_BYTES;
use super::constants::RECHECK_BYTES;
use super::constants::REPLY_BYTES;
use super::receipt;
use super::route;
use super::route::CodexRoute;
use super::route::CodexThread;
use super::route::Endpoint;
use super::route::ServerSearch;
use crate::budget::AllowanceError;
use crate::budget::Budget;
use crate::config::Settings;
use crate::constants;
use crate::constants::HomeError;
use crate::routing;
use crate::routing::CurrentAccount;
use crate::routing::Duty;
use crate::transport;
use crate::transport::ConversationOwner;
use crate::transport::Destination;
use crate::transport::ExpectedText;
use crate::transport::PreWrite;
use crate::transport::ProvenRoute;
use crate::transport::ReceiptCheck;
use crate::transport::RejectionReason;
use crate::transport::RouteError;
use crate::transport::Submission;
use crate::transport::SubmitResult;
use crate::transport::Transport;

/// The route through the server of the account of the recipient.
pub(in crate::transport) struct CodexTransport<'settings> {
    settings: &'settings Settings,
    /// The staff record.
    staff:    PathBuf,
}

impl<'settings> CodexTransport<'settings> {
    pub(in crate::transport) fn new(settings: &'settings Settings) -> Result<Self, HomeError> {
        Ok(Self {
            settings,
            staff: constants::staff_record()?,
        })
    }

    /// Checks the duty, account and processes again. A standalone client must still write the
    /// same history file.
    fn require_unchanged(&self, route: &CodexRoute, budget: &mut Budget) -> Result<(), RouteError> {
        let courier =
            transport::local_holder(Duty::CodexDelivery, &self.staff, self.settings, budget)?;
        if courier != route.courier {
            return Err(RouteError::NoCourier);
        }
        if routing::account_home(&route.staff_id, &self.staff, budget)? != route.home {
            return Err(RouteError::NoServer);
        }
        let timeout = self.settings.codex_daemon.queue_timeout;
        budget.with_part(RECHECK_BYTES, timeout, |part| route.require_alive(part))
    }

    fn deliver(
        &self,
        route: &CodexRoute,
        submission: &Submission,
        before_write: &dyn Fn(&mut Budget) -> PreWrite,
        budget: &mut Budget,
    ) -> Result<SubmitResult, RouteError> {
        let queue_timeout = self.settings.codex_daemon.queue_timeout;
        let (mut client, endpoint) = budget.with_part(CONNECT_BYTES, queue_timeout, |part| {
            match route::connect(
                &route.home,
                #[cfg(target_os = "linux")]
                self.settings,
                part,
            )? {
                ServerSearch::Connected(stream, server, endpoint) => {
                    if server != route.server {
                        return Err(RouteError::NoServer);
                    }
                    Ok((Client::connect(stream, part)?, endpoint))
                },
                #[cfg(target_os = "linux")]
                ServerSearch::Absent(_) => Err(RouteError::NoServer),
            }
        })?;
        self.require_unchanged(route, budget)?;
        if before_write(budget) == PreWrite::Stop {
            return Ok(SubmitResult::Rejected(RejectionReason::Stopped));
        }
        let result = budget.with_part(REPLY_BYTES, queue_timeout, |part| {
            client.queue_add(&route.thread.0, submission, part)
        });
        match endpoint {
            Endpoint::Account => Ok(result),
            #[cfg(target_os = "linux")]
            Endpoint::Unit(unit) => {
                if result == SubmitResult::Submitted {
                    // A record error cannot permit a second write.
                    let _ = unit.accepted(budget);
                }
                Ok(result)
            },
        }
    }
}

impl Transport for CodexTransport<'_> {
    fn prove(
        &self,
        recipient: &Destination,
        budget: &mut Budget,
    ) -> Result<ProvenRoute, RouteError> {
        let thread = CodexThread::try_from(recipient.native_id.clone())?;
        let (staff_id, home) = match &recipient.owner {
            ConversationOwner::Staff { staff_id } => (
                staff_id.clone(),
                routing::account_home(staff_id, &self.staff, budget)?,
            ),
            ConversationOwner::Unlisted => {
                match routing::current_account(&recipient.native_id, &self.staff, budget)? {
                    CurrentAccount::Known { staff_id, home } => (staff_id, home),
                    CurrentAccount::None => return Err(RouteError::UnknownAccount),
                }
            },
        };
        let courier =
            transport::local_holder(Duty::CodexDelivery, &self.staff, self.settings, budget)?;
        let is_whole_part = budget.reads.remaining() >= PROOF_BYTES;
        let time_limit = self.settings.codex_daemon.request_timeout;
        let (cursor, server, owner) = budget
            .with_part(PROOF_BYTES, time_limit, |part| {
                route::find_owner(
                    &thread,
                    &home,
                    #[cfg(target_os = "linux")]
                    self.settings,
                    part,
                )
            })
            .map_err(|error| match error {
                RouteError::Allowance(AllowanceError::Exhausted { .. }) if is_whole_part => {
                    RouteError::ProofTooLarge(PROOF_BYTES)
                },
                error => error,
            })?;
        Ok(ProvenRoute::Codex(CodexRoute {
            thread,
            staff_id,
            home,
            server,
            owner,
            courier,
            cursor,
        }))
    }

    fn submit(
        &self,
        route: &ProvenRoute,
        submission: &Submission,
        before_write: &dyn Fn(&mut Budget) -> PreWrite,
        budget: &mut Budget,
    ) -> SubmitResult {
        let ProvenRoute::Codex(route) = route else {
            return SubmitResult::Rejected(transport::nothing_written(RouteError::WrongFamily));
        };
        self.deliver(route, submission, before_write, budget)
            .unwrap_or_else(|error| SubmitResult::Rejected(transport::nothing_written(error)))
    }

    fn check(
        &self,
        route: &mut ProvenRoute,
        expected: &ExpectedText,
        budget: &mut Budget,
    ) -> ReceiptCheck {
        receipt::check(route, expected, budget)
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::cell::Cell;
    use std::fs;
    use std::io::Read;
    use std::io::Write;
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::thread;

    use serde_json::Value;
    use serde_json::json;
    use tempfile::TempDir;

    use super::CodexRoute;
    use super::CodexThread;
    use super::CodexTransport;
    use super::Duty;
    use super::PreWrite;
    use super::ProvenRoute;
    use super::RouteError;
    use super::Settings;
    use super::Submission;
    use super::SubmitResult;
    use super::Transport;
    use super::transport;
    use crate::bounded::file_tail;
    #[cfg(target_os = "linux")]
    use crate::bounded::fixture as bounded_fixture;
    use crate::budget::tests;
    use crate::identity::StaffId;
    use crate::process::ProcessIdentity;
    #[cfg(target_os = "linux")]
    use crate::process::RECORD_BYTES;
    use crate::shared_fixture;
    use crate::shared_fixture::SERVER;
    use crate::short_folder;
    #[cfg(target_os = "linux")]
    use crate::transport::codex::client_process;
    use crate::transport::codex::constants::CONTROL_SOCKET;
    use crate::transport::codex::constants::INITIALIZE;
    use crate::transport::codex::constants::INITIALIZED;
    use crate::transport::codex::constants::QUEUE_ADD;
    #[cfg(target_os = "linux")]
    use crate::transport::codex::constants::RECHECK_BYTES;
    use crate::transport::codex::constants::TEXT_FRAME;
    use crate::transport::codex::fixture;
    use crate::transport::codex::fixture::ACCEPTED;
    use crate::transport::codex::fixture::THREAD;
    use crate::transport::codex::history;
    use crate::transport::codex::route::ThreadOwner;

    /// The configuration folder of the account in the folder of the user.
    const ACCOUNT_FOLDER: &str = ".codex";
    const COURIER_THREAD: &str = "01a2ad8c-e206-71a3-8417-90727b49b2f7";
    const GENERATION: u64 = 4;
    const MEMBER: &str = "s00000000002";
    /// The most bytes that the submission can read after the proof of its route.
    const SUBMISSION_READS: u64 = 64 * 1024;

    /// The account of a recipient whose server is the process of the test.
    struct Fixture {
        listener: UnixListener,
        settings: Settings,
        folder:   TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            // The path must leave room for the path of the socket.
            let folder = short_folder::create().unwrap();
            let socket = folder.path().join(ACCOUNT_FOLDER).join(CONTROL_SOCKET);
            fs::create_dir_all(socket.parent().unwrap()).unwrap();
            let fixture = Self {
                listener: UnixListener::bind(socket).unwrap(),
                settings: shared_fixture::settings(folder.path()),
                folder,
            };
            fixture::write_history(&fixture.home());
            fixture.write_staff(&json!({}), &json!({}));
            fixture
        }

        fn home(&self) -> PathBuf { self.folder.path().join(ACCOUNT_FOLDER) }

        /// Writes the rows of the Courier and of the recipient with the values of `courier` and
        /// `member`.
        fn write_staff(&self, courier: &Value, member: &Value) {
            let row = |id: &str, thread: &str| {
                json!({
                    "id": id,
                    "kind": "session",
                    "name": id,
                    "current_session": thread,
                    "home": self.home(),
                    "worktree": { "machine": SERVER, "path": "/w" },
                    "delivery_generation": GENERATION,
                })
            };
            let duty = json!({ "duties": [Duty::CodexDelivery.to_string()] });
            let holder = shared_fixture::changed(row("s00000000001", COURIER_THREAD), &duty);
            shared_fixture::write_staff(
                &self.transport().staff,
                &[
                    shared_fixture::changed(holder, courier),
                    shared_fixture::changed(row(MEMBER, THREAD), member),
                ],
                &self.settings,
            );
        }

        fn transport(&self) -> CodexTransport<'_> {
            CodexTransport {
                settings: &self.settings,
                staff:    self.folder.path().join("staff.json"),
            }
        }

        fn route(&self) -> CodexRoute {
            let budget = &mut tests::ample();
            let transport = self.transport();
            let courier = transport::local_holder(
                Duty::CodexDelivery,
                &transport.staff,
                transport.settings,
                budget,
            );
            let path = history::history_file(&self.home(), THREAD, budget).unwrap();
            CodexRoute {
                cursor:   file_tail::cursor_at_end(&path, budget).unwrap(),
                thread:   CodexThread(THREAD.to_owned()),
                staff_id: StaffId::try_from(MEMBER).unwrap(),
                home:     self.home(),
                server:   ProcessIdentity::current(budget).unwrap(),
                owner:    ThreadOwner::Daemon,
                courier:  courier.unwrap(),
            }
        }

        /// Submits a text through `route`. The server accepts each request and gets exactly
        /// `methods`. The caller of the transport permits the write `permissions` times.
        fn submit(&self, route: CodexRoute, methods: &[&str], permissions: usize) -> SubmitResult {
            let mut answers = ACCEPTED.to_vec();
            for answer in [fixture::started(), json!({ "id": 2, "result": {} })] {
                answers.extend(fixture::frame(TEXT_FRAME, answer.to_string().as_bytes()));
            }
            let permitted = Cell::new(0);
            let submission = Submission::of("a \"b\"\n");
            let mut budget = tests::ample();
            let (result, mut server) = thread::scope(|scope| {
                let server = scope.spawn(|| {
                    let (mut server, _) = self.listener.accept().unwrap();
                    // The client can close the connection first.
                    drop(server.write_all(&answers));
                    server
                });
                let before_write = |_: &mut _| {
                    permitted.set(permitted.get() + 1);
                    PreWrite::Proceed
                };
                let result = self.transport().submit(
                    &ProvenRoute::Codex(route),
                    &submission,
                    &before_write,
                    &mut budget,
                );
                (result, server.join().unwrap())
            });
            assert!(budget.reads.used() < SUBMISSION_READS);
            if !methods.is_empty() {
                fixture::skip_request(&mut server);
            }
            for method in methods {
                let request: Value =
                    serde_json::from_slice(&fixture::read_frame(&mut server).1).unwrap();
                assert_eq!(request["method"], *method);
                if *method == QUEUE_ADD {
                    let parameters = &request["params"];
                    assert_eq!(
                        parameters["clientUserMessageId"],
                        submission.delivery.to_string()
                    );
                    assert_eq!(
                        parameters["input"],
                        json!([{ "type": "text", "text": submission.text }])
                    );
                }
            }
            // The client closed the connection, with or without unread answers.
            assert!(!matches!(server.read(&mut [0; 1]), Ok(1)));
            assert_eq!(permitted.get(), permissions);
            result
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_client_with_an_open_history_fits_the_recheck_budget() {
        let fixture = Fixture::new();
        let home = fixture.home();
        let file = history::history_file(&home, THREAD, &tests::ample()).unwrap();
        let writer = fs::OpenOptions::new().append(true).open(file).unwrap();
        let mut route = fixture.route();
        let client = route.server.clone();
        route.owner = ThreadOwner::Standalone { client };
        let mut recheck = bounded_fixture::budget(RECHECK_BYTES);
        route.require_alive(&mut recheck).unwrap();
        let mut budget = tests::ample();
        client_process::require_thread(&route.server, &route.cursor, &home, &mut budget).unwrap();
        // The server start and the first client start have their own shares.
        assert!(budget.reads.used() <= RECHECK_BYTES - 2 * RECORD_BYTES as u64);
        drop(writer);
    }

    #[test]
    fn a_change_after_the_proof_stops_the_submission_before_its_request() {
        let fixture = Fixture::new();
        let route = fixture.route();
        let connected = [INITIALIZE, INITIALIZED];
        let complete = [INITIALIZE, INITIALIZED, QUEUE_ADD];
        let result = fixture.submit(route.clone(), &complete, 1);
        assert_eq!(result, SubmitResult::Submitted);

        let mut other = serde_json::to_value(&route.server).unwrap();
        other["start"] = json!("1");
        let other: ProcessIdentity = serde_json::from_value(other).unwrap();
        let other_server = CodexRoute {
            server: other.clone(),
            ..route.clone()
        };
        assert_nothing_written(&fixture.submit(other_server, &[], 0), RouteError::NoServer);
        let ended_client = CodexRoute {
            owner: ThreadOwner::Standalone { client: other },
            ..route.clone()
        };
        assert_nothing_written(
            &fixture.submit(ended_client, &connected, 0),
            RouteError::NoServer,
        );

        for (courier, member, error) in [
            (
                json!({ "delivery_generation": GENERATION + 1 }),
                json!({}),
                RouteError::NoCourier,
            ),
            (
                json!({}),
                json!({ "home": "/home/b/.codex" }),
                RouteError::NoServer,
            ),
        ] {
            fixture.write_staff(&courier, &member);
            assert_nothing_written(&fixture.submit(route.clone(), &connected, 0), error);
        }
    }

    fn assert_nothing_written(result: &SubmitResult, error: RouteError) {
        assert_eq!(
            *result,
            SubmitResult::Rejected(transport::nothing_written(error))
        );
    }
}
