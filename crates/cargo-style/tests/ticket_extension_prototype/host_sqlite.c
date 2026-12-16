#include <stdatomic.h>
#include <sqlite3ext.h>

typedef void (*scalar_function)(sqlite3_context *, int, sqlite3_value **);

static _Atomic(const sqlite3_api_routines *) host_sqlite_api;

int register_ticket_prototype(sqlite3 *connection, const sqlite3_api_routines *api,
                              scalar_function add, scalar_function crash)
{
    const sqlite3_api_routines *previous = 0;
    if (!atomic_compare_exchange_strong(&host_sqlite_api, &previous, api) && previous != api)
        return SQLITE_ERROR;
    // The prototype uses built-in JSON functions and the transaction state API.
    if (api->libversion_number() < 3038000)
        return SQLITE_ERROR;

    int flags = SQLITE_UTF8 | SQLITE_DIRECTONLY;
    int result = api->create_function_v2(connection, "ticket_prototype_add", 7, flags,
                                         0, add, 0, 0, 0);
    if (result != SQLITE_OK)
        return result;
    result = api->create_function_v2(connection, "ticket_prototype_crash", 0, flags,
                                     0, crash, 0, 0, 0);
    if (result != SQLITE_OK)
        api->create_function_v2(connection, "ticket_prototype_add", 7, flags, 0, 0, 0, 0, 0);
    return result;
}

sqlite3 *ticket_write_connection(sqlite3_context *context)
{
    const sqlite3_api_routines *api = atomic_load(&host_sqlite_api);
    sqlite3 *connection = api->context_db_handle(context);
    return api->txn_state(connection, "main") == SQLITE_TXN_WRITE ? connection : 0;
}

int ticket_value_type(sqlite3_value *value)
{
    return atomic_load(&host_sqlite_api)->value_type(value);
}

int execute_ticket_write(sqlite3 *connection, const char *sql, int count,
                         sqlite3_value *const *values, int *changed_rows)
{
    const sqlite3_api_routines *api = atomic_load(&host_sqlite_api);
    sqlite3_stmt *statement = 0;
    int result = api->prepare_v2(connection, sql, -1, &statement, 0);
    if (result != SQLITE_OK)
        return result;

    for (int index = 0; result == SQLITE_OK && index < count; index++)
        result = api->bind_value(statement, index + 1, values[index]);
    if (result == SQLITE_OK) {
        result = api->step(statement);
        if (result == SQLITE_DONE) {
            *changed_rows = api->changes(connection);
            result = SQLITE_OK;
        }
    }
    int finalized = api->finalize(statement);
    return result == SQLITE_OK ? finalized : result;
}

void report_ticket_failure(sqlite3_context *context, const char *refusal, int sqlite_status)
{
    const sqlite3_api_routines *api = atomic_load(&host_sqlite_api);
    if (refusal != 0)
        api->result_error(context, refusal, -1);
    else
        api->result_error_code(context, sqlite_status);
}
