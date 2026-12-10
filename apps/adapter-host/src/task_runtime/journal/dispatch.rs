//! Dauerhafter, gewichteter Umlauf für begrenzte Aufgabenschritte.
//! Ein Turn ist ein Ausführungsversuch, keine Zusage freier Adapterressourcen.
use super::{Journal, db};
use crate::HostError;
use crate::task_runtime::{RuntimeConfig, config::invalid};
use arcs::core::VersionId;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

// Interleaved weights 1:2:4:8; every class has a slot in every full cycle.
const WHEEL: [u8; 15] = [3, 2, 3, 1, 3, 2, 3, 0, 3, 2, 3, 1, 3, 2, 3];
pub(in crate::task_runtime) type SelectedTask = (u64, String, VersionId, u8);

#[derive(Debug, Serialize)]
pub struct DispatchReport {
    pub policy: &'static str,
    pub next_slot: usize,
    pub classes: Vec<DispatchClassReport>,
}

#[derive(Debug, Serialize)]
pub struct DispatchClassReport {
    pub priority: u8,
    pub weight: u8,
    pub selections: u64,
    pub last_sequence: u64,
    pub round_end: u64,
}

pub(super) fn initialize(connection: &Connection, config: &RuntimeConfig) -> Result<(), HostError> {
    connection.execute_batch("BEGIN IMMEDIATE;
        CREATE TABLE IF NOT EXISTS runtime_dispatch_state(singleton INTEGER PRIMARY KEY CHECK(singleton=1),next_slot INTEGER NOT NULL CHECK(next_slot BETWEEN 0 AND 14));
        INSERT OR IGNORE INTO runtime_dispatch_state VALUES(1,0);
        CREATE TABLE IF NOT EXISTS runtime_reasoning_dispatch(singleton INTEGER PRIMARY KEY CHECK(singleton=1),next_slot INTEGER NOT NULL CHECK(next_slot BETWEEN 0 AND 14));
        INSERT OR IGNORE INTO runtime_reasoning_dispatch VALUES(1,0);
        CREATE TABLE IF NOT EXISTS runtime_dispatch_classes(priority INTEGER PRIMARY KEY CHECK(priority BETWEEN 0 AND 3),cursor INTEGER NOT NULL DEFAULT 0 CHECK(cursor>=0),round_end INTEGER NOT NULL DEFAULT 0 CHECK(round_end>=0),selections INTEGER NOT NULL DEFAULT 0 CHECK(selections>=0));
        INSERT OR IGNORE INTO runtime_dispatch_classes(priority) VALUES(0),(1),(2),(3);
        CREATE TABLE IF NOT EXISTS runtime_job_priorities(sequence INTEGER PRIMARY KEY REFERENCES runtime_jobs(sequence),priority INTEGER NOT NULL CHECK(priority BETWEEN 0 AND 3));
        CREATE INDEX IF NOT EXISTS runtime_priority_jobs ON runtime_job_priorities(priority,sequence);
        CREATE TEMP TABLE IF NOT EXISTS runtime_dispatch_visited(sequence INTEGER PRIMARY KEY);
        COMMIT;").map_err(db)?;
    // Additive migration: derive old job priorities only from the bound operator
    // definition, including dynamic templates. The model cannot supply priorities.
    let transaction = connection.unchecked_transaction().map_err(db)?;
    let has_last_selection: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('runtime_dispatch_classes') WHERE name='last_selected')",
        [], |row| row.get(0),
    ).map_err(db)?;
    if !has_last_selection {
        transaction.execute_batch("ALTER TABLE runtime_dispatch_classes ADD COLUMN last_selected INTEGER NOT NULL DEFAULT 0;
            UPDATE runtime_dispatch_classes SET last_selected=cursor;").map_err(db)?;
    }

    for route in &config.routes {
        transaction.execute(
            "INSERT OR IGNORE INTO runtime_job_priorities SELECT sequence,?2 FROM runtime_jobs WHERE route_id=?1",
            params![route.id,route.priority],
        ).map_err(db)?;
        if let Some(plan) = &route.plan {
            for template in &plan.templates {
                transaction.execute(
                    "INSERT OR IGNORE INTO runtime_job_priorities SELECT s.sequence,?3 FROM runtime_plan_steps s JOIN runtime_jobs parent ON parent.sequence=s.parent_sequence WHERE parent.route_id=?1 AND s.template_id=?2",
                    params![route.id,template.route.id,template.route.priority],
                ).map_err(db)?;
            }
        }
    }
    let missing: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM runtime_jobs j LEFT JOIN runtime_job_priorities p ON p.sequence=j.sequence WHERE p.sequence IS NULL)",
        [], |row| row.get(0),
    ).map_err(db)?;
    if missing {
        return Err(invalid("saved task has no authorized priority definition"));
    }
    transaction.commit().map_err(db)
}

impl Journal {
    pub(in crate::task_runtime) fn assign_priority(
        connection: &Connection,
        sequence: u64,
        priority: u8,
    ) -> Result<(), HostError> {
        connection
            .execute(
                "INSERT INTO runtime_job_priorities VALUES(?1,?2)",
                params![sequence as i64, priority],
            )
            .map_err(db)?;
        Ok(())
    }

    pub(in crate::task_runtime) fn begin_dispatch_tick(&self) -> Result<(), HostError> {
        self.connection
            .execute("DELETE FROM runtime_dispatch_visited", [])
            .map_err(db)?;
        Ok(())
    }

    pub(in crate::task_runtime) fn next(&self) -> Result<Option<SelectedTask>, HostError> {
        select(&self.connection)
    }

    pub(in crate::task_runtime) fn retry_reasoning(
        &self,
        sequence: u64,
    ) -> Result<Option<SelectedTask>, HostError> {
        let tx = self.connection.unchecked_transaction().map_err(db)?;
        let sql = format!(
            "SELECT p.sequence,j.route_id,j.input_version,p.priority FROM runtime_job_priorities p
            JOIN runtime_jobs j ON j.sequence=p.sequence WHERE p.sequence=?1 AND {}",
            eligible()
        );
        let task = tx
            .query_row(&sql, [sequence as i64], selected_task)
            .optional()
            .map_err(db)?;
        if let Some(task) = &task {
            // A retry is an ordinary bounded step but does not rotate another class or open a new cohort.
            record_selection(&tx, task, None)?;
        }
        tx.commit().map_err(db)?;
        Ok(task)
    }

    pub(in crate::task_runtime) fn reasoning_order(&self) -> Result<[u8; 15], HostError> {
        let slot: u8 = self
            .connection
            .query_row(
                "SELECT next_slot FROM runtime_reasoning_dispatch WHERE singleton=1",
                [],
                |row| row.get(0),
            )
            .map_err(db)?;
        let mut order = WHEEL;
        order.rotate_left(usize::from(slot));
        Ok(order)
    }

    pub(in crate::task_runtime) fn reasoning_started(&self, priority: u8) -> Result<(), HostError> {
        let order = self.reasoning_order()?;
        let distance = order
            .iter()
            .position(|&p| p == priority)
            .ok_or_else(|| invalid("invalid reasoning priority"))?
            + 1;
        self.connection.execute("UPDATE runtime_reasoning_dispatch SET next_slot=(next_slot+?1)%15 WHERE singleton=1", [distance as i64]).map_err(db)?;
        Ok(())
    }

    pub(in crate::task_runtime) fn dispatch_report(&self) -> Result<DispatchReport, HostError> {
        let next_slot = self
            .connection
            .query_row(
                "SELECT next_slot FROM runtime_dispatch_state WHERE singleton=1",
                [],
                |row| row.get::<_, i64>(0).map(|n| n as usize),
            )
            .map_err(db)?;
        let mut query = self
            .connection
            .prepare(
                "SELECT priority,selections,last_selected,round_end FROM runtime_dispatch_classes ORDER BY priority",
            )
            .map_err(db)?;
        let classes = query
            .query_map([], |row| {
                let priority: u8 = row.get(0)?;
                Ok(DispatchClassReport {
                    priority,
                    weight: 1 << priority,
                    selections: row.get::<_, i64>(1)? as u64,
                    last_sequence: row.get::<_, i64>(2)? as u64,
                    round_end: row.get::<_, i64>(3)? as u64,
                })
            })
            .map_err(db)?
            .map(|row| row.map_err(db))
            .collect::<Result<_, _>>()?;
        Ok(DispatchReport {
            policy: "weighted_round_robin_v1",
            next_slot,
            classes,
        })
    }
}

fn eligible() -> String {
    format!("{} AND NOT EXISTS(SELECT 1 FROM runtime_dispatch_visited v WHERE v.sequence=j.sequence)
        AND NOT EXISTS(SELECT 1 FROM runtime_job_schedules s WHERE s.sequence=j.sequence AND s.released_at IS NULL)
        AND NOT EXISTS(SELECT 1 FROM runtime_job_joins d WHERE d.sequence=j.sequence AND d.state!='ready')
        AND NOT ({})",super::active("j"),super::suspension::PAUSED)
}

fn selected_task(row: &rusqlite::Row<'_>) -> rusqlite::Result<SelectedTask> {
    Ok((
        row.get::<_, i64>(0)? as u64,
        row.get(1)?,
        VersionId(row.get(2)?),
        row.get(3)?,
    ))
}

fn record_selection(
    transaction: &rusqlite::Transaction<'_>,
    task: &SelectedTask,
    round_end: Option<i64>,
) -> Result<(), HostError> {
    // Retries update the public last selection and count while preserving the general cohort.
    transaction.execute(
        "UPDATE runtime_dispatch_classes SET last_selected=?2,selections=MIN(selections,9223372036854775806)+1,
             cursor=CASE WHEN ?3 IS NULL THEN cursor ELSE ?2 END, round_end=COALESCE(?3,round_end) WHERE priority=?1",
        params![task.3, task.0 as i64, round_end],
    ).map_err(db)?;
    transaction
        .execute(
            "INSERT INTO runtime_dispatch_visited VALUES(?1)",
            [task.0 as i64],
        )
        .map_err(db)?;
    Ok(())
}

fn select(connection: &Connection) -> Result<Option<SelectedTask>, HostError> {
    // Only operational scheduling metadata is locked; commit precedes any Core
    // access or external I/O. A crash may consume one turn, never an extra action.
    let transaction = connection.unchecked_transaction().map_err(db)?;
    let slot: usize = transaction
        .query_row(
            "SELECT next_slot FROM runtime_dispatch_state WHERE singleton=1",
            [],
            |row| row.get::<_, i64>(0).map(|n| n as usize),
        )
        .map_err(db)?;
    let sql = format!(
        "SELECT j.sequence,j.route_id,j.input_version,p.priority FROM runtime_job_priorities p
        JOIN runtime_jobs j ON j.sequence=p.sequence WHERE p.priority=?1 AND {}
        AND p.sequence > ?2 AND p.sequence <= ?3 ORDER BY p.sequence LIMIT 1",
        eligible()
    );
    let mut selected = None;
    {
        let mut query = transaction.prepare(&sql).map_err(db)?;
        let mut empty = [false; 4];
        // Each distinct class needs at most two indexed range queries, avoiding
        // a sort of its entire job history. Empty classes are skipped for this
        // selection only, so a newly ready class retains its future turns.
        for offset in 0..WHEEL.len() {
            let current_slot = (slot + offset) % WHEEL.len();
            let priority = WHEEL[current_slot];
            if empty[priority as usize] {
                continue;
            }
            let (cursor, mut round_end): (i64, i64) = transaction
                .query_row(
                    "SELECT cursor,round_end FROM runtime_dispatch_classes WHERE priority=?1",
                    [priority],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(db)?;
            let task = match query
                .query_row(params![priority, cursor, round_end], selected_task)
                .optional()
                .map_err(db)?
            {
                Some(task) => Some(task),
                None => {
                    // Freeze the next cohort. A stream of newly appended jobs
                    // cannot indefinitely postpone another turn for old workers.
                    round_end = transaction.query_row(
                        "SELECT COALESCE(MAX(sequence),0) FROM runtime_job_priorities WHERE priority=?1",[priority],|row|row.get(0),
                    ).map_err(db)?;
                    query
                        .query_row(params![priority, 0, round_end], selected_task)
                        .optional()
                        .map_err(db)?
                }
            };
            if let Some(task) = task {
                selected = Some((task, current_slot, round_end));
                break;
            }
            empty[priority as usize] = true;
        }
    }
    let Some((task, current_slot, round_end)) = selected else {
        return Ok(None);
    };
    transaction
        .execute(
            "UPDATE runtime_dispatch_state SET next_slot=?1 WHERE singleton=1",
            [((current_slot + 1) % WHEEL.len()) as i64],
        )
        .map_err(db)?;
    record_selection(&transaction, &task, Some(round_end))?;
    transaction.commit().map_err(db)?;
    Ok(Some(task))
}

#[cfg(test)]
mod tests;
