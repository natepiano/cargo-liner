-- Keep the epoch across opens. Each change gets its own token, even after a rollback.
CREATE TABLE IF NOT EXISTS selection_epoch (
    id INTEGER PRIMARY KEY CHECK(id=1),
    epoch BLOB NOT NULL,
    head INTEGER NOT NULL
);
INSERT INTO selection_epoch(id, epoch, head)
SELECT 1, randomblob(16), 0 WHERE NOT EXISTS (SELECT 1 FROM selection_epoch);

CREATE TABLE IF NOT EXISTS selection_changes (
    seq INTEGER PRIMARY KEY,
    token BLOB NOT NULL,
    source TEXT NOT NULL,
    op TEXT NOT NULL,
    old_key TEXT,
    new_key TEXT,
    old_links TEXT,
    new_links TEXT
);
