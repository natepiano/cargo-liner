// Count page cache misses across the open databases and full steps in cached statements.
#include <sqlite3ext.h>
SQLITE_EXTENSION_INIT1

static void counters(sqlite3_context *ctx, int argc, sqlite3_value **argv) {
    sqlite3 *db = sqlite3_context_db_handle(ctx);
    int misses, high, scans = 0, sorts = 0, steps = 0;
    if (sqlite3_db_status(db, SQLITE_DBSTATUS_CACHE_MISS, &misses, &high, 0) != SQLITE_OK) {
        sqlite3_result_error(ctx, "No page count", -1);
        return;
    }
    for (sqlite3_stmt *s = sqlite3_next_stmt(db, 0); s; s = sqlite3_next_stmt(db, s)) {
        scans += sqlite3_stmt_status(s, SQLITE_STMTSTATUS_FULLSCAN_STEP, 0);
        sorts += sqlite3_stmt_status(s, SQLITE_STMTSTATUS_SORT, 0);
        steps += sqlite3_stmt_status(s, SQLITE_STMTSTATUS_VM_STEP, 0);
    }
    char *text = sqlite3_mprintf("[%d,%d,%d,%d]", misses, scans, sorts, steps);
    sqlite3_result_text(ctx, text, -1, sqlite3_free);
}

int sqlite3_extension_init(sqlite3 *db, char **error, const sqlite3_api_routines *api) {
    SQLITE_EXTENSION_INIT2(api);
    return sqlite3_create_function(db, "probe_counts", 0, SQLITE_UTF8, 0, counters, 0, 0);
}
