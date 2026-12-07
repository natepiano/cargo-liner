//! Add one proposal ticket on the caller's SQLite connection.

use std::ffi::{CStr, c_char, c_int};
use std::ptr::{NonNull, null};

// These opaque types belong to the host SQLite library.
#[repr(C)]
struct SqliteConnection {
    _opaque: [u8; 0],
}

#[repr(C)]
struct SqliteApi {
    _opaque: [u8; 0],
}

#[repr(C)]
struct SqliteContext {
    _opaque: [u8; 0],
}

#[repr(C)]
struct SqliteValue {
    _opaque: [u8; 0],
}

type ScalarFunction = unsafe extern "C" fn(*mut SqliteContext, c_int, *mut *mut SqliteValue);

unsafe extern "C" {
    fn register_ticket_prototype(
        connection: *mut SqliteConnection,
        api: *const SqliteApi,
        add: ScalarFunction,
        crash: ScalarFunction,
    ) -> c_int;
    fn ticket_write_connection(context: *mut SqliteContext) -> *mut SqliteConnection;
    fn ticket_value_type(value: *mut SqliteValue) -> c_int;
    fn execute_ticket_write(
        connection: *mut SqliteConnection,
        sql: *const c_char,
        count: c_int,
        values: *const *mut SqliteValue,
        changed_rows: *mut c_int,
    ) -> c_int;
    fn report_ticket_failure(context: *mut SqliteContext, refusal: *const c_char, status: c_int);
}

struct ProposalTicketDraft {
    reserved_id: *mut SqliteValue,
    finding_id: *mut SqliteValue,
    unit: *mut SqliteValue,
    crate_path: *mut SqliteValue,
    rule_blob: *mut SqliteValue,
    rule_text: *mut SqliteValue,
    recorded_at: *mut SqliteValue,
}

enum TicketAddFailure {
    NoWriteTransaction,
    InvalidArguments,
    ClaimConflict,
    Database(c_int),
}

impl TicketAddFailure {
    /// Report the failure before SQLite frees the callback context.
    unsafe fn report(self, context: *mut SqliteContext) {
        let refusal = match self {
            Self::NoWriteTransaction => c"ticket prototype requires the caller's write transaction",
            Self::InvalidArguments => c"ticket prototype requires six text arguments and one blob",
            Self::ClaimConflict => {
                c"ticket prototype requires a reserved ID and an unclaimed filed finding"
            },
            Self::Database(status) => {
                // SAFETY: The callback context is still active.
                unsafe { report_ticket_failure(context, null(), status) };
                return;
            },
        };
        // SAFETY: The callback context is active and the message is a static C string.
        unsafe { report_ticket_failure(context, refusal.as_ptr(), 0) };
    }
}

/// Execute a statement with values from the active callback.
unsafe fn write_ticket_rows<const PARAMETERS: usize>(
    connection: NonNull<SqliteConnection>,
    sql: &CStr,
    values: [*mut SqliteValue; PARAMETERS],
) -> Result<c_int, TicketAddFailure> {
    let mut changed_rows = 0;
    let count = c_int::try_from(PARAMETERS).map_err(|_| TicketAddFailure::InvalidArguments)?;
    // SAFETY: The callback owns the connection and values until this statement finishes.
    let status = unsafe {
        execute_ticket_write(
            connection.as_ptr(),
            sql.as_ptr(),
            count,
            values.as_ptr(),
            &mut changed_rows,
        )
    };
    if status != 0 {
        return Err(TicketAddFailure::Database(status));
    }
    Ok(changed_rows)
}

/// Insert the ticket, proposal membership, rule text, and claim in the caller's savepoint.
unsafe fn add_proposal_ticket(
    connection: NonNull<SqliteConnection>,
    draft: ProposalTicketDraft,
) -> Result<(), TicketAddFailure> {
    // SAFETY: The statements use only the live connection and callback values.
    unsafe {
        let inserted = write_ticket_rows(
            connection,
            c"INSERT INTO tickets(
                id,unit,kind,family,rule,crate,files,sites,rules,rule_blobs,state,branch,checkpoint,
                created_at,updated_at,proposal,cells,finding_ids
            )
            SELECT ?1,?2,'proposal','names','',?3,json_array(path),'[]',json_array(rule),
                json_object(rule,?4),'queued','','',?5,?5,proposal,'[]',json_array(finding_id)
            FROM held_findings
            WHERE finding_id=?6 AND state='filed' AND proposal!='' AND build_ticket=''
                AND ?1=(SELECT CAST(value AS TEXT) FROM ticket_counter WHERE id=1)",
            [
                draft.reserved_id,
                draft.unit,
                draft.crate_path,
                draft.rule_blob,
                draft.recorded_at,
                draft.finding_id,
            ],
        )?;
        if inserted != 1 {
            return Err(TicketAddFailure::ClaimConflict);
        }
        write_ticket_rows(
            connection,
            c"INSERT INTO rule_texts VALUES (?,?) ON CONFLICT(blob) DO NOTHING",
            [draft.rule_blob, draft.rule_text],
        )?;
        write_ticket_rows(
            connection,
            c"INSERT INTO ticket_proposals SELECT ?,proposal FROM held_findings WHERE finding_id=?",
            [draft.reserved_id, draft.finding_id],
        )?;
        write_ticket_rows(
            connection,
            c"UPDATE held_findings SET build_ticket=?,updated_at=? WHERE finding_id=?",
            [draft.reserved_id, draft.recorded_at, draft.finding_id],
        )?;
    }
    Ok(())
}

unsafe extern "C" fn add_from_sqlite(
    context: *mut SqliteContext,
    count: c_int,
    arguments: *mut *mut SqliteValue,
) {
    // SAFETY: SQLite passes a live context and seven values to this registered callback.
    let result = unsafe { add_from_callback(context, count, arguments) };
    if let Err(failure) = result {
        // SAFETY: The context remains active until this callback returns.
        unsafe { failure.report(context) };
    }
}

unsafe fn add_from_callback(
    context: *mut SqliteContext,
    count: c_int,
    arguments: *mut *mut SqliteValue,
) -> Result<(), TicketAddFailure> {
    const SQLITE_TEXT: c_int = 3;
    const SQLITE_BLOB: c_int = 4;
    // SAFETY: The context belongs to the current SQLite callback.
    let connection = NonNull::new(unsafe { ticket_write_connection(context) })
        .ok_or(TicketAddFailure::NoWriteTransaction)?;
    if count != 7 {
        return Err(TicketAddFailure::InvalidArguments);
    }
    // SAFETY: SQLite passes count values that stay live until the callback returns.
    let [
        reserved_id,
        finding_id,
        unit,
        crate_path,
        rule_blob,
        rule_text,
        recorded_at,
    ] = unsafe { arguments.cast::<[*mut SqliteValue; 7]>().read() };
    for value in [
        reserved_id,
        finding_id,
        unit,
        crate_path,
        rule_blob,
        recorded_at,
    ] {
        // SAFETY: Each value belongs to the active SQLite callback.
        if unsafe { ticket_value_type(value) } != SQLITE_TEXT {
            return Err(TicketAddFailure::InvalidArguments);
        }
    }
    // SAFETY: The value belongs to the active SQLite callback.
    if unsafe { ticket_value_type(rule_text) } != SQLITE_BLOB {
        return Err(TicketAddFailure::InvalidArguments);
    }
    let draft = ProposalTicketDraft {
        reserved_id,
        finding_id,
        unit,
        crate_path,
        rule_blob,
        rule_text,
        recorded_at,
    };
    // SAFETY: The live write connection and draft values belong to this callback.
    unsafe { add_proposal_ticket(connection, draft) }
}

unsafe extern "C" fn simulate_native_crash(
    _: *mut SqliteContext,
    _: c_int,
    _: *mut *mut SqliteValue,
) {
    std::process::abort();
}

// SAFETY: SQLite uses this unique entry point with the extension loader ABI.
#[unsafe(no_mangle)]
unsafe extern "C" fn sqlite3_ticketprototype_init(
    connection: *mut SqliteConnection,
    _error: *mut *mut c_char,
    api: *const SqliteApi,
) -> c_int {
    // SAFETY: SQLite supplies the live connection and its API table.
    unsafe { register_ticket_prototype(connection, api, add_from_sqlite, simulate_native_crash) }
}
