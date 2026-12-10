//! Additive Migration der einmaligen Aktivierung zu mehreren Wartebelegen.
use rusqlite::Connection;

use super::{HostError, db};

const TABLE: &str = "CREATE TABLE IF NOT EXISTS runtime_job_schedules(
    sequence INTEGER NOT NULL REFERENCES runtime_jobs(sequence),
    revision INTEGER NOT NULL DEFAULT 0 CHECK(revision>=0),
    activation_json TEXT NOT NULL,
    accepted_at INTEGER NOT NULL CHECK(accepted_at>=0),
    not_before INTEGER CHECK(not_before>=0),
    event_adapter TEXT,
    event_cursor INTEGER NOT NULL CHECK(event_cursor>=0),
    released_at INTEGER CHECK(released_at>=0),
    wake_event_version TEXT,
    PRIMARY KEY(sequence,revision));";

pub(in crate::task_runtime::journal) fn initialize(
    connection: &Connection,
) -> Result<(), HostError> {
    let transaction = connection.unchecked_transaction().map_err(db)?;
    transaction.execute_batch(TABLE).map_err(db)?;
    let revision: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('runtime_job_schedules') WHERE name='revision')",
        [], |row| row.get(0),
    ).map_err(db)?;
    if !revision {
        transaction
            .execute_batch(
                "DROP INDEX IF EXISTS runtime_schedule_due;
            ALTER TABLE runtime_job_schedules RENAME TO runtime_job_schedules_previous;",
            )
            .map_err(db)?;
        transaction.execute_batch(TABLE).map_err(db)?;
        transaction.execute_batch("INSERT INTO runtime_job_schedules(sequence,activation_json,accepted_at,not_before,event_adapter,event_cursor,released_at,wake_event_version)
            SELECT sequence,activation_json,accepted_at,not_before,event_adapter,event_cursor,released_at,wake_event_version FROM runtime_job_schedules_previous;
            DROP TABLE runtime_job_schedules_previous;").map_err(db)?;
    }
    transaction.execute_batch("CREATE INDEX IF NOT EXISTS runtime_schedule_due ON runtime_job_schedules(released_at,not_before,sequence);
        CREATE UNIQUE INDEX IF NOT EXISTS runtime_schedule_open ON runtime_job_schedules(sequence) WHERE released_at IS NULL;
        CREATE INDEX IF NOT EXISTS runtime_schedule_event_wait ON runtime_job_schedules(sequence) WHERE released_at IS NULL AND event_adapter IS NOT NULL;
        CREATE TABLE IF NOT EXISTS runtime_scheduler(singleton INTEGER PRIMARY KEY CHECK(singleton=1),cursor INTEGER NOT NULL DEFAULT 0 CHECK(cursor>=0));
        INSERT OR IGNORE INTO runtime_scheduler(singleton) VALUES(1);").map_err(db)?;
    index_pending_events(&transaction)?;
    transaction.commit().map_err(db)
}

// One open schedule per job is enforced by runtime_schedule_open. Only changes to that
// schedule toggle this flag. State transitions enter or leave the partial index directly.
fn index_pending_events(connection: &Connection) -> Result<(), HostError> {
    let installed: bool = connection.query_row(
        "SELECT COUNT(*)=4 FROM sqlite_schema WHERE name IN (
            'runtime_pending_event', 'runtime_event_insert', 'runtime_event_update', 'runtime_event_delete')",
        [], |row| row.get(0),
    ).map_err(db)?;
    if installed {
        return Ok(());
    }
    // A legacy table rebuild can leave surviving triggers bound to a renamed table.
    // Replace the entire trigger set while restoring a partial installation.
    connection
        .execute_batch(
            "DROP TRIGGER IF EXISTS runtime_event_insert;
        DROP TRIGGER IF EXISTS runtime_event_update;
        DROP TRIGGER IF EXISTS runtime_event_delete;",
        )
        .map_err(db)?;
    let has_column: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('runtime_jobs') WHERE name='has_open_event')",
        [], |row| row.get(0),
    ).map_err(db)?;
    if has_column {
        // A replaced schedule table loses its triggers but can leave old job flags behind.
        connection
            .execute(
                "UPDATE runtime_jobs SET has_open_event=0 WHERE has_open_event=1",
                [],
            )
            .map_err(db)?;
    } else {
        connection.execute_batch("ALTER TABLE runtime_jobs ADD COLUMN has_open_event INTEGER NOT NULL DEFAULT 0 CHECK(has_open_event IN (0,1));").map_err(db)?;
    }
    connection.execute_batch(
        "UPDATE runtime_jobs SET has_open_event=1 WHERE sequence IN (
            SELECT sequence FROM runtime_job_schedules WHERE released_at IS NULL AND event_adapter IS NOT NULL);
        CREATE INDEX IF NOT EXISTS runtime_pending_event ON runtime_jobs(sequence)
            WHERE state='pending' AND has_open_event=1;
        CREATE TRIGGER runtime_event_insert AFTER INSERT ON runtime_job_schedules
            WHEN NEW.released_at IS NULL AND NEW.event_adapter IS NOT NULL
            BEGIN UPDATE runtime_jobs SET has_open_event=1 WHERE sequence=NEW.sequence; END;
        CREATE TRIGGER runtime_event_delete AFTER DELETE ON runtime_job_schedules
            WHEN OLD.released_at IS NULL AND OLD.event_adapter IS NOT NULL
            BEGIN UPDATE runtime_jobs SET has_open_event=0 WHERE sequence=OLD.sequence; END;
        CREATE TRIGGER runtime_event_update
            AFTER UPDATE OF sequence,released_at,event_adapter ON runtime_job_schedules
            WHEN OLD.sequence<>NEW.sequence OR
                (OLD.released_at IS NULL AND OLD.event_adapter IS NOT NULL)<>
                (NEW.released_at IS NULL AND NEW.event_adapter IS NOT NULL)
            BEGIN
                UPDATE runtime_jobs SET has_open_event=0 WHERE sequence=OLD.sequence
                    AND OLD.released_at IS NULL AND OLD.event_adapter IS NOT NULL;
                UPDATE runtime_jobs SET has_open_event=1 WHERE sequence=NEW.sequence
                    AND NEW.released_at IS NULL AND NEW.event_adapter IS NOT NULL;
            END;"
    ).map_err(db)
}
