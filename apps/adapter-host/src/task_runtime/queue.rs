//! Read-only, bounded pages over the active runtime journal.
use arcs::core::VersionId;
use arcs::runtime::work_context::WorkBudget;
use serde::{Deserialize, Serialize};
use std::collections::btree_map::{BTreeMap, Entry};

use super::{TaskRuntime, config::invalid};
use crate::HostError;

pub(crate) const MAX_TASK_QUEUE_PAGE: usize = 100;

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskQueueScope {
    #[default]
    Open,
    All,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskQueueQuery {
    #[serde(default)]
    pub scope: TaskQueueScope,
    #[serde(default)]
    pub after_sequence: u64,
    #[serde(default)]
    pub through_sequence: Option<u64>,
    pub limit: usize,
}

impl TaskQueueQuery {
    fn validate(&self) -> Result<(), HostError> {
        if !(1..=MAX_TASK_QUEUE_PAGE).contains(&self.limit)
            || self.after_sequence > i64::MAX as u64
            || self
                .through_sequence
                .is_some_and(|end| end < self.after_sequence || end > i64::MAX as u64)
        {
            return Err(invalid("invalid task queue page size or sequence range"));
        }
        Ok(())
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskWait {
    Time,
    Event,
    Dependency,
    Approval,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct ReasoningRequestBudget {
    pub task_sequence: u64,
    pub used: u64,
    pub limit: u32,
}

/// Cumulative journal charge, including reservations for unresolved attempts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct TaskBudgetDimension {
    pub limit: u64,
    pub charged: u64,
}

/// Only configured positive limits are reported. Charges use the admission
/// ledger, which keeps the reserved maximum until a measurement settles it.
#[derive(Debug, Serialize)]
pub struct TaskBudgetReport {
    pub task_sequence: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_calls: Option<TaskBudgetDimension>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<TaskBudgetDimension>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wall_clock_ms: Option<TaskBudgetDimension>,
}

impl TaskBudgetReport {
    pub(super) fn from_charges(
        sequence: u64,
        budget: WorkBudget,
        (calls, tokens, time): (u64, u64, u64),
    ) -> Self {
        let dimension =
            |limit, charged| (limit > 0).then_some(TaskBudgetDimension { limit, charged });
        Self {
            task_sequence: sequence,
            model_calls: dimension(u64::from(budget.max_model_calls), calls),
            output_tokens: dimension(budget.max_tokens, tokens),
            wall_clock_ms: dimension(budget.max_wall_clock_ms, time),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct TaskQueueRow {
    pub sequence: u64,
    pub route_id: String,
    pub input_version_id: VersionId,
    pub priority: u8,
    pub state: String,
    pub goal_state: Option<String>,
    pub waiting_for: Option<TaskWait>,
    pub not_before_unix_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback_at_unix_ms: Option<u64>,
    pub deadline_unix_ms: Option<u64>,
    pub parent_plan_sequence: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_budget: Option<ReasoningRequestBudget>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_budget: Option<TaskBudgetReport>,
    pub series_sequence: Option<u64>,
    pub control_revision: u64,
    pub locally_paused: bool,
    pub paused: bool,
    pub can_control: bool,
    pub action_recovery_required: bool,
}

#[derive(Debug, Serialize)]
pub struct TaskQueuePage {
    pub scope: TaskQueueScope,
    pub after_sequence: u64,
    pub through_sequence: u64,
    pub next_after_sequence: Option<u64>,
    pub tasks: Vec<TaskQueueRow>,
}

impl TaskRuntime {
    /// The initial page captures the largest existing sequence. Later pages
    /// reuse it while reporting the current state of each matching task.
    pub fn task_queue(&self, query: TaskQueueQuery) -> Result<TaskQueuePage, HostError> {
        query.validate()?;
        let mut page = self.journal.task_queue(query)?;
        if self.has_reasoning_request_limits {
            let mut scopes = BTreeMap::new();
            for task in &mut page.tasks {
                let scope = task.parent_plan_sequence.unwrap_or(task.sequence);
                task.reasoning_budget = match scopes.entry(scope) {
                    Entry::Occupied(entry) => *entry.get(),
                    Entry::Vacant(entry) => {
                        let budget = if let Some(limit) = self.reasoning_request_limit(scope)? {
                            Some(ReasoningRequestBudget {
                                task_sequence: scope,
                                used: self.journal.reasoning_request_count(scope)?,
                                limit,
                            })
                        } else {
                            None
                        };
                        *entry.insert(budget)
                    }
                };
            }
        }
        if self.has_task_budgets {
            for task in &mut page.tasks {
                if let Some(budget) = self.queue_task_budget_limit(task)? {
                    task.task_budget = Some(self.journal.queue_task_budget(task.sequence, budget)?);
                }
            }
        }
        Ok(page)
    }

    fn queue_task_budget_limit(
        &self,
        task: &TaskQueueRow,
    ) -> Result<Option<WorkBudget>, HostError> {
        if let Some(route) = self.config.routes.iter().find(|r| r.id == task.route_id) {
            return Ok(route.task_budget);
        }
        if task.route_id.starts_with("check:") {
            return Ok(self
                .recurring_route(task.sequence, &task.route_id)?
                .task_budget);
        }
        // Generated steps take their limits from the bound operator template.
        let (origin, template) = self.journal.queue_plan_template(task.sequence)?;
        self.config
            .routes
            .iter()
            .find(|r| r.id == origin)
            .and_then(|r| r.plan.as_ref())
            .and_then(|plan| plan.templates.iter().find(|t| t.route.id == template))
            .map(|t| t.route.task_budget)
            .ok_or_else(|| invalid("queued plan step has no authorized template"))
    }
}
