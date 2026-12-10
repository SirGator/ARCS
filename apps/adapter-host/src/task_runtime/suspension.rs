//! Durable scheduling control inside the existing task runtime.
//! Operators authenticate at the application boundary; models gain no control port.
use super::{TaskRuntime, config::invalid, scheduler::now_unix_ms};
use crate::{Host, HostError};
use arcs::core::{Actor, ActorType};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum TaskChange {
    Pause,
    Resume {
        #[serde(default)]
        recover_dispatched: bool,
    },
    Cancel,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskControlCommand {
    pub sequence: u64,
    pub expected_revision: u64,
    pub command_id: String,
    pub operator: Actor,
    pub reason: String,
    pub change: TaskChange,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskControlReceipt {
    pub sequence: u64,
    pub revision: u64,
    pub command_id: String,
    pub paused: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cancelled: bool,
    pub changed_at_unix_ms: u64,
}

#[derive(Debug, Serialize)]
pub struct TaskControlEvent {
    pub command: TaskControlCommand,
    pub receipt: TaskControlReceipt,
}

#[derive(Debug, Serialize)]
pub struct TaskControlStatus {
    pub sequence: u64,
    pub route_id: String,
    pub revision: u64,
    pub paused: bool,
    pub paused_by: Vec<u64>,
    pub reason: Option<String>,
    pub action_recovery_required: bool,
}

impl TaskControlCommand {
    pub fn validate(&self) -> Result<(), HostError> {
        if !valid_control_fields(
            self.sequence,
            self.expected_revision,
            &self.command_id,
            &self.operator,
            &self.reason,
        ) {
            return Err(invalid(
                "invalid task control identity, actor, revision or reason",
            ));
        }
        Ok(())
    }
}

pub(super) fn valid_control_fields(
    sequence: u64,
    expected_revision: u64,
    command_id: &str,
    operator: &Actor,
    reason: &str,
) -> bool {
    (1..=i64::MAX as u64).contains(&sequence)
        && expected_revision < i64::MAX as u64
        && (1..=128).contains(&command_id.len())
        && command_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
        && !reason.trim().is_empty()
        && reason.len() <= 2000
        && !reason.chars().any(char::is_control)
        && !operator.id.trim().is_empty()
        && operator.id.len() <= 128
        && !operator.id.chars().any(char::is_control)
        && matches!(operator.actor_type, ActorType::Human | ActorType::System)
}

impl TaskRuntime {
    pub fn control_task(
        &mut self,
        host: &mut Host,
        command: TaskControlCommand,
    ) -> Result<TaskControlReceipt, HostError> {
        if host.database_path() != self.core_database
            || self.config.identity(host)? != self.identity
        {
            return Err(invalid("runtime topology changed"));
        }
        command.validate()?;
        let affected = self.journal.control_scope(command.sequence)?;
        let is_plan = affected.iter().any(|(sequence, id)| {
            *sequence == command.sequence
                && self
                    .config
                    .routes
                    .iter()
                    .any(|route| route.id == *id && route.plan.is_some())
        });
        // Only resume needs the authorized round budgets of the affected goals.
        let mut limits = std::collections::BTreeMap::new();
        let core_cursor = if matches!(command.change, TaskChange::Resume { .. }) {
            for (sequence, route) in &affected {
                if let Some(goal) = self.raw_route_for_job(host, *sequence, route)?.goal {
                    limits.insert(*sequence, goal.max_rounds);
                }
            }
            host.store().latest_sequence().map_err(HostError::Store)?
        } else {
            0
        };
        let receipt = self.journal.change_task_control(
            &command,
            now_unix_ms()?,
            core_cursor,
            &limits,
            is_plan,
        )?;
        // A failed control transaction must never discard a live response.
        self.reap_abandoned_task_work(host)?;
        for (sequence, _) in affected {
            self.cleanup_control(host, sequence)?;
        }
        Ok(receipt)
    }

    pub fn task_controls_after(
        &self,
        sequence: u64,
        limit: usize,
    ) -> Result<Vec<TaskControlStatus>, HostError> {
        self.journal.task_controls_after(sequence, limit)
    }

    pub fn task_control_history(
        &self,
        sequence: u64,
        after_revision: u64,
        limit: usize,
    ) -> Result<Vec<TaskControlEvent>, HostError> {
        self.journal
            .task_control_history(sequence, after_revision, limit)
    }

    pub(super) fn collect_waiting_reasoning(
        &mut self,
        host: &mut Host,
        has_deadlines: bool,
        live_clock: bool,
        report: &mut super::TickReport,
    ) -> Result<(), HostError> {
        let owned = self.journal.reasoning_to_collect(
            host.pending_reasoning_requests(&self.journal.path),
            self.config.max_jobs_per_tick,
        )?;
        for job in owned {
            if has_deadlines && live_clock {
                self.journal.advance_deadline_clock(now_unix_ms()?)?;
            }
            if has_deadlines && self.expire_task(host, job.sequence, report)? {
                continue;
            }
            let poll = host.collect_owned_reasoning(&self.journal.path, &job.invocation);
            self.record_reasoning_poll(host, job.sequence, &job.request, &poll)?;
            if let Err(failure) = poll {
                let error = failure.into_host_error();
                if !job.paused {
                    // The owner's regular turn consumes a durable failure or chooses
                    // recovery. A broken or unrecorded completion must surface now.
                    if !super::is_core_failure(&error)
                        && host.reasoning_status(&job.invocation)?
                            == Some(arcs::runtime::InvocationStatus::Failed)
                    {
                        continue;
                    }
                    return Err(error);
                }
                let route = self.raw_route_for_job(host, job.sequence, &job.route)?;
                // A paused task with recovery evaluates the failure after resume.
                if route.reasoning_recovery.is_some() && !super::is_core_failure(&error) {
                    continue;
                }
                self.record_job_failure(host, job.sequence, &route, error, report)?;
            }
        }
        Ok(())
    }
}
