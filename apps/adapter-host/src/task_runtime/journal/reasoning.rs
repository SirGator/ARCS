//! Bind live Reason-Manager invocations to their owning operational task.
use super::{Journal, active, db};
use crate::{HostError, task_runtime::config::invalid};
use arcs::core::VersionId;
use arcs::reasoning::{ReasoningResources, general::ReportedUsage};
use arcs::runtime::resources::BudgetDimension;
use arcs::runtime::work_context::WorkBudget;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashSet;

pub(super) fn initialize(connection: &Connection) -> Result<(), HostError> {
    let tx = connection.unchecked_transaction().map_err(db)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS runtime_reasoning_requests(
            request_id TEXT PRIMARY KEY,sequence INTEGER NOT NULL REFERENCES runtime_jobs(sequence));
         CREATE INDEX IF NOT EXISTS runtime_task_reasoning ON runtime_reasoning_requests(sequence);
         CREATE TABLE IF NOT EXISTS runtime_recovery_bindings(
            sequence INTEGER PRIMARY KEY REFERENCES runtime_jobs(sequence),definition_version TEXT NOT NULL);",
    ).map_err(db)?;
    // Die erste Ledger-Version ordnete Versuche nach ihrer SQLite-rowid.
    // Diese Reihenfolge wird beim Upgrade als stabiler Primärschlüssel übernommen.
    let old_ledger: bool = tx
        .query_row(
            "SELECT COUNT(*)>0 AND COUNT(*) FILTER(WHERE name='reservation_id')=0
         FROM pragma_table_info('runtime_task_budget_reservations')",
            [],
            |row| row.get(0),
        )
        .map_err(db)?;
    if old_ledger {
        tx.execute_batch(
            "ALTER TABLE runtime_task_budget_reservations RENAME TO runtime_task_budget_reservations_legacy"
        ).map_err(db)?;
    }
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS runtime_task_budget_reservations(
            reservation_id INTEGER PRIMARY KEY,
            request_id TEXT NOT NULL REFERENCES runtime_reasoning_requests(request_id),
            retry_after TEXT NOT NULL, token_charge INTEGER NOT NULL CHECK(token_charge>=0),
            time_charge INTEGER NOT NULL CHECK(time_charge>=0), UNIQUE(request_id,retry_after));",
    )
    .map_err(db)?;
    if old_ledger {
        tx.execute_batch(
            "INSERT INTO runtime_task_budget_reservations(
                 reservation_id,request_id,retry_after,token_charge,time_charge)
             SELECT rowid,request_id,retry_after,token_charge,time_charge
             FROM runtime_task_budget_reservations_legacy;
             DROP TABLE runtime_task_budget_reservations_legacy;",
        )
        .map_err(db)?;
    }
    tx.commit().map_err(db)
}
impl Journal {
    pub(in crate::task_runtime) fn selection_job(
        &self,
        sequence: u64,
    ) -> Result<(String, arcs::core::VersionId), HostError> {
        self.connection
            .query_row(
                "SELECT route_id,input_version FROM runtime_jobs WHERE sequence=?1",
                [sequence.min(i64::MAX as u64) as i64],
                |row| Ok((row.get(0)?, arcs::core::VersionId(row.get(1)?))),
            )
            .map_err(db)
    }

    pub(in crate::task_runtime) fn selection_report_jobs(
        &self,
    ) -> Result<Vec<(u64, String)>, HostError> {
        let mut query = self.connection.prepare(&format!(
            "SELECT j.sequence,j.route_id FROM runtime_jobs j ORDER BY ({}) DESC,j.sequence DESC LIMIT 50",
            active("j")
        )).map_err(db)?;
        query
            .query_map([], |row| Ok((row.get::<_, i64>(0)? as u64, row.get(1)?)))
            .map_err(db)?
            .map(|row| row.map_err(db))
            .collect()
    }
    pub(in crate::task_runtime) fn reasoning_budget_scope(
        &self,
        sequence: u64,
    ) -> Result<u64, HostError> {
        self.connection
            .query_row(
                "SELECT COALESCE((SELECT parent_sequence FROM runtime_plan_steps WHERE sequence=?1),?1)",
                [sequence as i64],
                |row| row.get::<_, i64>(0).map(|n| n as u64),
            )
            .map_err(db)
    }

    pub(in crate::task_runtime) fn reasoning_request_count(
        &self,
        scope: u64,
    ) -> Result<u64, HostError> {
        Self::count_reasoning_requests(&self.connection, scope)
    }

    fn count_reasoning_requests(connection: &Connection, scope: u64) -> Result<u64, HostError> {
        connection
            .query_row(
                "SELECT count(*) FROM runtime_reasoning_requests
                 WHERE sequence=?1 OR sequence IN (
                    SELECT sequence FROM runtime_plan_steps WHERE parent_sequence=?1
                 )",
                [scope as i64],
                |row| row.get::<_, i64>(0).map(|n| n as u64),
            )
            .map_err(db)
    }

    pub(in crate::task_runtime) fn bind_reasoning(
        &self,
        sequence: u64,
        request: &str,
        budget: Option<(u64, u32)>,
        task_budget: Option<(&WorkBudget, &ReasoningResources)>,
        retry_after: Option<&VersionId>,
    ) -> Result<(), HostError> {
        let transaction = self.connection.unchecked_transaction().map_err(db)?;
        let existing: Option<i64> = transaction
            .query_row(
                "SELECT sequence FROM runtime_reasoning_requests WHERE request_id=?1",
                [request],
                |row| row.get(0),
            )
            .optional()
            .map_err(db)?;
        if let Some(owner) = existing {
            if owner != sequence as i64 {
                return Err(invalid("reasoning request task identity changed"));
            }
        } else {
            if let Some((scope, limit)) = budget
                && Self::count_reasoning_requests(&transaction, scope)? >= u64::from(limit)
            {
                return Err(HostError::ReasoningBudgetExhausted {
                    task_sequence: scope,
                    limit,
                });
            }
            transaction
                .execute(
                    "INSERT INTO runtime_reasoning_requests(request_id,sequence) VALUES(?1,?2)",
                    params![request, sequence as i64],
                )
                .map_err(db)?;
        }
        if let Some((limit, order)) = task_budget {
            reserve_task_budget(&transaction, sequence, request, limit, order, retry_after)?;
        }
        transaction.commit().map_err(db)
    }
    pub(in crate::task_runtime) fn task_has_time_charge(
        &self,
        request: &str,
    ) -> Result<bool, HostError> {
        self.connection
            .query_row(
                "SELECT COALESCE((SELECT time_charge>0 FROM runtime_task_budget_reservations
                              WHERE request_id=?1 ORDER BY reservation_id DESC LIMIT 1),0)",
                [request],
                |row| row.get(0),
            )
            .map_err(db)
    }

    /// Rechnet nur den letzten Versuch ab. Unterbrochene frühere Versuche
    /// behalten ihren bestellten Höchstverbrauch bis zu einer Klärung.
    pub(in crate::task_runtime) fn settle_task_budget(
        &self,
        request: &str,
        usage: ReportedUsage,
    ) -> Result<(), HostError> {
        let signed = |value: u64| i64::try_from(value).unwrap_or(i64::MAX);
        self.connection.execute(
            "UPDATE runtime_task_budget_reservations
             SET token_charge=CASE WHEN token_charge=0 THEN 0 ELSE COALESCE(?2,token_charge) END,
                 time_charge=CASE WHEN time_charge=0 THEN 0 ELSE COALESCE(?3,time_charge) END
             WHERE reservation_id=(SELECT MAX(reservation_id) FROM runtime_task_budget_reservations WHERE request_id=?1)",
            params![request, usage.output_tokens.map(signed), usage.latency_ms.map(signed)],
        ).map_err(db)?;
        Ok(())
    }

    pub(in crate::task_runtime) fn cancelled_reasoning<'a>(
        &self,
        requests: impl Iterator<Item = &'a str>,
    ) -> Result<HashSet<String>, HostError> {
        // Only inspect live worker IDs (at most the bounded pool), rather than
        // loading all cancelled tasks or all historical goal rounds.
        let mut query=self.connection.prepare("SELECT 1 FROM runtime_reasoning_requests r JOIN runtime_jobs j ON j.sequence=r.sequence WHERE r.request_id=?1 AND (j.state='cancelled' OR r.abandoned=1)").map_err(db)?;
        let mut cancelled = HashSet::new();
        for request in requests {
            if query
                .query_row([request], |_| Ok(()))
                .optional()
                .map_err(db)?
                .is_some()
            {
                cancelled.insert(request.to_owned());
            }
        }
        Ok(cancelled)
    }
}

impl Journal {
    pub(in crate::task_runtime) fn bind_recovery(
        &self,
        sequence: u64,
        definition: &arcs::core::VersionId,
    ) -> Result<(), HostError> {
        self.connection.execute("INSERT INTO runtime_recovery_bindings(sequence,definition_version) VALUES(?1,?2) ON CONFLICT(sequence) DO UPDATE SET definition_version=excluded.definition_version WHERE definition_version<>excluded.definition_version",params![sequence as i64,definition.0]).map_err(db)?;
        Ok(())
    }
    pub(in crate::task_runtime) fn recovery_report_jobs(
        &self,
    ) -> Result<Vec<(u64, String, arcs::core::VersionId)>, HostError> {
        let mut statement=self.connection.prepare("SELECT b.sequence,j.route_id,b.definition_version FROM runtime_recovery_bindings b JOIN runtime_jobs j ON j.sequence=b.sequence ORDER BY b.sequence DESC LIMIT 50").map_err(db)?;
        statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)? as u64,
                    row.get(1)?,
                    arcs::core::VersionId(row.get(2)?),
                ))
            })
            .map_err(db)?
            .map(|row| row.map_err(db))
            .collect()
    }
}

/// Summe der gebuchten Versuche, Ausgabetoken und Laufzeit einer Task-Sequenz.
pub(super) fn task_charges(
    connection: &Connection,
    sequence: u64,
) -> Result<(u64, u64, u64), HostError> {
    let (calls, tokens, time): (i64, i64, i64) = connection
        .query_row(
            "SELECT COUNT(*), COALESCE(SUM(b.token_charge),0), COALESCE(SUM(b.time_charge),0)
         FROM runtime_reasoning_requests r JOIN runtime_task_budget_reservations b USING(request_id)
         WHERE r.sequence=?1",
            [sequence as i64],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(db)?;
    Ok((calls as u64, tokens as u64, time as u64))
}

/// Der erste Auftrag und jede nach einem Hostausfall nötige erneute Sendung
/// erhalten einen eigenen Platz. Mehrfaches Polling und die Wiederholung
/// einer begonnenen Reservierung verwenden denselben Schlüssel.
fn reserve_task_budget(
    connection: &Connection,
    sequence: u64,
    request: &str,
    limit: &WorkBudget,
    order: &ReasoningResources,
    retry_after: Option<&VersionId>,
) -> Result<(), HostError> {
    let attempt = retry_after.map_or("", |version| version.0.as_str());
    let reserved: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM runtime_task_budget_reservations WHERE request_id=?1 AND retry_after=?2)",
        params![request, attempt], |row| row.get(0),
    ).map_err(db)?;
    if reserved {
        return Ok(());
    }

    let (calls, tokens, time) = task_charges(connection, sequence)?;
    let reserve = |dimension, limit: u64, used: u64, requested: Option<u64>| {
        if limit == 0 {
            return Ok(0);
        }
        let remaining = limit.saturating_sub(used);
        match requested {
            Some(amount) if amount <= remaining => Ok(amount as i64),
            _ => Err(HostError::TaskBudgetExhausted {
                task_sequence: sequence,
                dimension,
                remaining,
                requested,
            }),
        }
    };
    reserve(
        BudgetDimension::ModelCalls,
        u64::from(limit.max_model_calls),
        calls,
        Some(1),
    )?;
    let token_charge = reserve(
        BudgetDimension::ContextTokens,
        limit.max_tokens,
        tokens,
        order.max_output_tokens.map(|n| n as u64),
    )?;
    let time_charge = reserve(
        BudgetDimension::WallClock,
        limit.max_wall_clock_ms,
        time,
        Some(order.max_runtime_ms),
    )?;
    connection.execute(
        "INSERT INTO runtime_task_budget_reservations(request_id,retry_after,token_charge,time_charge)
         VALUES(?1,?2,?3,?4)",
        params![request, attempt, token_charge, time_charge],
    ).map_err(db)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

    #[test]
    fn interrupted_budget_migration_keeps_the_old_order_and_can_be_retried() {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(
            "CREATE TABLE runtime_jobs(sequence INTEGER PRIMARY KEY);
             INSERT INTO runtime_jobs VALUES(1);
             CREATE TABLE runtime_reasoning_requests(
                 request_id TEXT PRIMARY KEY,sequence INTEGER NOT NULL REFERENCES runtime_jobs(sequence));
             INSERT INTO runtime_reasoning_requests VALUES('q',1);
             CREATE TABLE runtime_task_budget_reservations(
                 request_id TEXT NOT NULL REFERENCES runtime_reasoning_requests(request_id),
                 retry_after TEXT NOT NULL,token_charge INTEGER NOT NULL CHECK(token_charge>=0),
                 time_charge INTEGER NOT NULL CHECK(time_charge>=0),PRIMARY KEY(request_id,retry_after));
             INSERT INTO runtime_task_budget_reservations(rowid,request_id,retry_after,token_charge,time_charge)
                 VALUES(9,'q','',10,20),(37,'q','retry-after-v2',7,8);"
        ).unwrap();
        connection
            .authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
                AuthAction::DropTable {
                    table_name: "runtime_task_budget_reservations_legacy",
                } => Authorization::Deny,
                _ => Authorization::Allow,
            }))
            .unwrap();
        assert!(initialize(&connection).is_err());
        let schema_count: i64 = connection.query_row(
            "SELECT count(*) FROM pragma_table_info('runtime_task_budget_reservations') WHERE name='reservation_id'",
            [], |row| row.get(0),
        ).unwrap();
        assert_eq!(schema_count, 0);
        assert_eq!(task_charges(&connection, 1).unwrap(), (2, 17, 28));

        connection
            .authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
            .unwrap();
        initialize(&connection).unwrap();
        initialize(&connection).unwrap();
        let latest: (i64,String) = connection.query_row(
            "SELECT reservation_id,retry_after FROM runtime_task_budget_reservations ORDER BY reservation_id DESC LIMIT 1",
            [], |row| Ok((row.get(0)?,row.get(1)?)),
        ).unwrap();
        assert_eq!(latest, (37, "retry-after-v2".into()));
        assert_eq!(task_charges(&connection, 1).unwrap(), (2, 17, 28));
    }
}
