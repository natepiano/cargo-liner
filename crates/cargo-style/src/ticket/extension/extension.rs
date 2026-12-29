//! Register the ticket writer with the SQLite instance that owns the connection.

#[path = "../assignment.rs"]
mod assignment;
mod berth;
mod build_inputs;
#[path = "../build_marks.rs"]
mod build_marks;
#[path = "../candidate.rs"]
mod candidate;
mod candidates;
#[path = "../../coverage/refill.rs"]
mod cells;
mod checkpoint;
#[path = "../../coverage/completion.rs"]
mod completion;
mod coverage;
#[path = "../create.rs"]
mod create;
mod decisions;
#[path = "../../support/digest_encoding.rs"]
mod digest_encoding;
#[path = "../edits.rs"]
mod edits;
#[path = "../../facts/python_json.rs"]
mod facts;
mod findings;
#[path = "../fold.rs"]
mod fold;
#[path = "../../footprint/footprint_paths.rs"]
mod footprint_paths;
#[path = "../../footprint/refill.rs"]
mod footprints;
mod handoff;
#[path = "../held.rs"]
mod held;
mod history;
mod judgment;
#[path = "../../footprint/ledger_plan.rs"]
mod ledger_plan;
#[path = "../../facts/lines.rs"]
mod lines;
#[path = "../listing.rs"]
mod listing;
#[path = "../maintenance.rs"]
mod maintenance;
#[path = "../merge.rs"]
mod merge;
#[path = "../../footprint/paths.rs"]
mod paths;
#[path = "../../ledger_read/peers.rs"]
mod peers;
mod pins;
mod pipeline;
mod proof_inputs;
#[path = "../proof_rows.rs"]
mod proof_rows;
#[path = "../publication.rs"]
mod publication;
mod publication_check;
mod record;
#[path = "../../fact_store/refill.rs"]
mod refill;
#[path = "../../coverage/refill_rows.rs"]
mod refill_rows;
mod reservation;
mod schema;
mod staff;
mod status;
#[path = "../store.rs"]
mod store;
mod sync;
#[path = "../unfold.rs"]
mod unfold;
#[path = "../../line_boundaries.rs"]
mod unicode_tables;
mod withdrawal;
#[path = "../write_error.rs"]
mod write_error;
#[path = "../yield_path.rs"]
mod yield_path;

use std::ffi::CStr;
use std::ffi::OsStr;
use std::ffi::c_char;
use std::ffi::c_int;
use std::mem::MaybeUninit;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
use std::path::PathBuf;
use std::sync::OnceLock;

use gix_hash as hash;
use lines::line_count;
use rusqlite::Connection;
use rusqlite::Error;
use rusqlite::ffi;
use rusqlite::functions::Context;
use rusqlite::functions::FunctionFlags;
use write_error::WriteError;

static PROGRAM: OnceLock<PathBuf> = OnceLock::new();

/// SQLite calls this entry point when the adapter loads the extension.
///
/// # Safety
/// SQLite must supply a live connection, error slot, and its own API table.
#[allow(
    unsafe_code,
    reason = "SQLite requires the exported C entry point and its raw arguments"
)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqlite3_styleticket_init(
    database: *mut ffi::sqlite3,
    message: *mut *mut c_char,
    api: *mut ffi::sqlite3_api_routines,
) -> c_int {
    let mut info = MaybeUninit::<libc::Dl_info>::uninit();
    // SAFETY: The entry point stays loaded during initialization. dladdr writes the
    // library information on success. Copy its name before the callback returns.
    unsafe {
        if libc::dladdr(
            (sqlite3_styleticket_init as *const ()).cast(),
            info.as_mut_ptr(),
        ) != 0
        {
            let name = info.assume_init().dli_fname;
            if !name.is_null() {
                let path = Path::new(OsStr::from_bytes(CStr::from_ptr(name).to_bytes()));
                if let Ok(library) = path.canonicalize() {
                    PROGRAM.get_or_init(|| library.with_file_name("cargo-style"));
                }
            }
        }
    }
    // SAFETY: SQLite owns the three arguments. The initializer only registers functions.
    unsafe {
        Connection::extension_init2(database, message, api, |connection| register(&connection))
    }
}

fn register(connection: &Connection) -> rusqlite::Result<bool> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DIRECTONLY;
    connection
        .create_scalar_function("style_ticket_protocol", 0, flags, |_| Ok(store::PROTOCOL))?;
    connection.create_scalar_function("style_ticket_protocol", 1, flags, |_| {
        Ok(env!("CARGO_STYLE_PROGRAM_VERSION"))
    })?;
    connection.create_scalar_function("style_ticket_write", 2, flags, write)?;
    Ok(false)
}

#[allow(
    unsafe_code,
    reason = "SQLite owns the callback connection and transaction handle"
)]
fn write(context: &Context<'_>) -> rusqlite::Result<String> {
    let action: String = context.get(0)?;
    let request: String = context.get(1)?;
    // SAFETY: The callback owns the connection reference until it returns to SQLite.
    let connection = unsafe { context.get_connection()? };
    if action.starts_with("decide-") {
        let answer = match decisions::decide(&connection, &action, &request) {
            Ok(result) => serde_json::json!({"result": result}),
            Err(WriteError::Refused(reason)) => serde_json::json!({"refused": reason}),
            Err(error) => return Err(sql_error(error)),
        };
        return Ok(answer.to_string());
    }
    if action.starts_with("lookup-") {
        let result = refill::read(&connection, &action, &request).map_err(sql_error)?;
        return Ok(serde_json::json!({"result": result}).to_string());
    }
    // SAFETY: The reference is live. The database name is a static C string.
    let state = unsafe { ffi::sqlite3_txn_state(connection.handle(), c"main".as_ptr()) };
    if state != ffi::SQLITE_TXN_WRITE || connection.is_autocommit() {
        return Err(Error::UserFunctionError(
            "ticket writes require a write transaction".into(),
        ));
    }
    if action.starts_with("save-") {
        let result = refill::write(&connection, &action, &request).map_err(sql_error)?;
        return Ok(serde_json::json!({"result": result}).to_string());
    }
    if action == "drop-candidates" {
        let [idea]: [String; 1] = serde_json::from_str(&request)
            .map_err(|error| Error::UserFunctionError(Box::new(error)))?;
        let count = connection.execute("DELETE FROM rule_candidates WHERE idea=?", [idea])?;
        return Ok(serde_json::json!({"status":"removed","count":count}).to_string());
    }
    let reply = match action.as_str() {
        name if name.starts_with("berth-") => berth::write(&connection, name, &request),
        "schema" => schema::open(&connection),
        "build-change" => build_inputs::write(&connection, &request),
        "tip-done" | "split" => status::write(&connection, &action, &request),
        "set-tip" | "wait-sync" | "clear-sync" | "ack-sync" => {
            sync::write(&connection, &action, &request)
        },
        "migrate-staff" => staff::migrate(&connection, &request),
        "candidate" | "listed-sites" | "lint" => candidates::write(&connection, &action, &request),
        "generation" | "record" | "correct" => judgment::write(&connection, &action, &request),
        _ => store::write(&connection, &action, &request),
    }
    .map_err(sql_error)?;
    serde_json::to_string(&reply).map_err(|error| Error::UserFunctionError(Box::new(error)))
}

fn sql_error(error: WriteError) -> Error {
    match error {
        WriteError::Database(source) => source,
        other => Error::UserFunctionError(Box::new(other)),
    }
}
