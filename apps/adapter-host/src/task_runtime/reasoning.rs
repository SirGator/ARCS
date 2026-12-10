//! Aufgabenschritte und Reason-Manager verbinden; keine Journal-SQL-Abfragen.
use super::*;
use crate::runtime::ReasoningAdmission;
use arcs::adapters::AdapterId;
use arcs::reasoning::{ContextSelection, ReasoningRequestV2};
use arcs::runtime::{InvocationKind, deterministic_invocation_id};
use std::collections::BTreeMap;

// Binary input endpoints come from configured goal sources. Together with the selected
// reasoner, the exact footprint bounds nominations independently of job IDs and payloads.
#[derive(Default)]
pub(super) struct ReasoningWaiters(BTreeMap<(u8, Vec<AdapterId>), u64>);

impl TaskRuntime {
    pub(super) fn next_dispatch(
        &mut self,
        host: &Host,
    ) -> Result<Option<journal::dispatch::SelectedTask>, HostError> {
        let mut ready: Vec<_> = self
            .reasoning_waiters
            .0
            .iter()
            .filter(|((_, endpoints), _)| {
                host.can_retry_reasoning(endpoints, self.config.max_concurrent_reasoning)
            })
            .map(|(key, seq)| (key.clone(), *seq))
            .collect();
        if !ready.is_empty() {
            let order = self.journal.reasoning_order()?;
            ready.sort_unstable_by_key(|((priority, _), sequence)| {
                (order.iter().position(|p| p == priority), *sequence)
            });
            for (key, sequence) in ready {
                self.reasoning_waiters.0.remove(&key);
                // Reread the ordinary task gates, including pause, joins and tick limits.
                if let Some(task) = self.journal.retry_reasoning(sequence)? {
                    return Ok(Some(task));
                }
            }
        }
        self.journal.next()
    }

    pub(super) fn advance_job(
        &mut self,
        host: &mut Host,
        sequence: u64,
        route: &ReasoningRoute,
        input: &Artifact,
        now_unix_ms: u64,
    ) -> Result<Option<CompletedTask>, HostError> {
        let route = self.apply_saved_reasoner(host, sequence, route.clone())?;
        let route = &route;
        let route = if route.goal.is_none() {
            self.bind_reasoner_route(host, sequence, route, input, &[], &[])?
        } else {
            route.clone()
        };
        let route = &route;
        if route.plan.is_some() {
            self.advance_plan(host, sequence, route, input, now_unix_ms)?;
            return Ok(None);
        }
        if let Some(config) = &route.goal {
            self.advance_goal(host, sequence, route, config, input, now_unix_ms)?;
            return Ok(None);
        }
        self.journal.start(sequence)?;
        let request = ReasoningRequestV2 {
            request_id: deterministic_invocation_id(
                InvocationKind::Reasoning,
                &[
                    "task-runtime",
                    &self.config.runtime_id,
                    &route.id,
                    &input.version_id.0,
                ],
            ),
            capability: route.reasoner.clone(),
            method: route.method,
            objective: route.objective.clone(),
            context: vec![ContextSelection {
                version_id: input.version_id.clone(),
                payload_fields: route.payload_fields.clone(),
            }],
            target_schema_id: route.target_schema_id.clone(),
            allowed_capabilities: route.allowed_capabilities.clone(),
            constraints: if route.recurrence.is_some() {
                self.recurring_constraints(sequence, &route.constraints)?
            } else {
                route.constraints.clone()
            },
            budget: route.budget.clone(),
        };
        let Some(result) =
            self.reason_for_task(host, sequence, request, &[], route, now_unix_ms)?
        else {
            return Ok(None);
        };
        Ok(Some(CompletedTask {
            sequence,
            route_id: route.id.clone(),
            input_version_id: input.version_id.clone(),
            reasoning_status: result.status,
            request_version_id: result.request_version_id,
            result_version_id: result.result_version_id,
            candidate_version_ids: result
                .candidates
                .into_iter()
                .map(|candidate| candidate.version_id)
                .collect(),
        }))
    }

    pub(super) fn reasoning_request_limit(&self, scope: u64) -> Result<Option<u32>, HostError> {
        let (id, _) = self.journal.selection_job(scope)?;
        if id.starts_with("check:") {
            return Ok(self.recurring_route(scope, &id)?.max_reasoning_requests);
        }
        self.config
            .routes
            .iter()
            .find(|route| route.id == id)
            .map(|route| route.max_reasoning_requests)
            .ok_or_else(|| config::invalid("reasoning budget scope has no entry route"))
    }

    pub(super) fn reasoning_request_budget_for_task(
        &self,
        sequence: u64,
    ) -> Result<Option<(u64, u32)>, HostError> {
        if !self.has_reasoning_request_limits {
            return Ok(None);
        }
        let scope = self.journal.reasoning_budget_scope(sequence)?;
        Ok(self
            .reasoning_request_limit(scope)?
            .map(|limit| (scope, limit)))
    }

    pub(super) fn reason_for_task(
        &mut self,
        host: &mut Host,
        sequence: u64,
        mut request: ReasoningRequestV2,
        inputs: &[arcs::adapters::input_data::InputDataSelection],
        route: &ReasoningRoute,
        now_unix_ms: u64,
    ) -> Result<Option<arcs::reasoning::general::ReasoningResult>, HostError> {
        if let Some(binding) = self.saved_reasoner_for_task(host, sequence)? {
            let matches_phase = binding.round.is_none()
                || self
                    .saved_goal(sequence)?
                    .is_some_and(|goal| request.request_id == self.goal_request_id(&goal, "plan"));
            let selection = binding.selection;
            let choice = selection.choice();
            if matches_phase
                && choice.capability == request.capability
                && choice.method == request.method
                && choice.budget == request.budget
                && selection.record.policy.target_schema_id == request.target_schema_id
            {
                if let Some(object) = request.constraints.as_object_mut() {
                    object.insert(
                        arcs::reasoning::selection::CONSTRAINT.into(),
                        serde_json::json!(selection.version_id),
                    );
                } else {
                    request.constraints = serde_json::json!({"operator_constraints":request.constraints,arcs::reasoning::selection::CONSTRAINT:selection.version_id});
                }
            }
        }
        let dependencies = self.journal.dependency_bindings(sequence)?;
        if !dependencies.is_empty() {
            request.context.extend(
                dependencies
                    .iter()
                    .flat_map(|binding| binding.context.iter().cloned()),
            );
            let metadata =
                serde_json::to_value(dependencies).map_err(|error| invalid(error.to_string()))?;
            if let Some(object) = request.constraints.as_object_mut() {
                object.insert("task_dependencies".into(), metadata);
            } else {
                request.constraints = serde_json::json!({"operator_constraints":request.constraints,"task_dependencies":metadata});
            }
        }
        let request = match &route.memory {
            Some(policy) => host.recall_context(request, policy, inputs)?,
            None => request,
        };
        let recovery = self.recovery_definition(host, sequence, &request, inputs)?;
        let decision_now = self.recovery_now(now_unix_ms)?;
        let call = recovery
            .as_ref()
            .map(|definition| Self::prepare_recovery(host, definition, decision_now))
            .transpose()?;
        let recovery_index = call.as_ref().map(|call| call.index);
        if let Some(call) = &call {
            self.journal
                .bind_recovery(sequence, &call.definition_version_id)?;
        }
        let request = call.map_or(request, |call| call.request);
        let budget = self.reasoning_request_budget_for_task(sequence)?;
        let orphan = if route.task_budget.is_some() {
            host.orphaned_reasoning_dispatch(&request)?
        } else {
            None
        };
        self.journal.bind_reasoning(
            sequence,
            &request.request_id,
            budget,
            route
                .task_budget
                .as_ref()
                .map(|limit| (limit, &request.budget)),
            orphan.as_ref(),
        )?;
        let unavailable = recovery.is_some() && host.recovery_adapter_unavailable(&request)?;
        let request_id = request.request_id.clone();
        let mut admission = ReasoningAdmission::Unchanged;
        let poll = if unavailable {
            host.reject_quarantined_recovery(request, inputs)
                .map(Some)
                .map_err(Into::into)
        } else {
            host.poll_reason_with_data(
                request,
                inputs,
                self.config.max_concurrent_reasoning,
                &self.journal.path,
                &mut admission,
            )
        };
        match admission {
            ReasoningAdmission::Waiting(endpoints) => {
                self.reasoning_waiters
                    .0
                    .entry((route.priority, endpoints))
                    .or_insert(sequence);
            }
            outcome => {
                self.reasoning_waiters.0.retain(|_, seq| *seq != sequence);
                if matches!(outcome, ReasoningAdmission::Started) {
                    self.journal.reasoning_started(route.priority)?;
                }
            }
        }
        self.record_reasoning_poll(host, sequence, &request_id, &poll)?;
        match poll {
            Ok(result) => Ok(result),
            Err(failure) => {
                let error = failure.into_host_error();
                match recovery.as_ref() {
                    Some(definition) if !is_core_failure(&error) => match host
                        .prepare_reasoning_recovery(definition, self.recovery_now(now_unix_ms)?)?
                    {
                        arcs::reasoning::recovery::RecoveryPreparation::Ready(next)
                            if Some(next.index) != recovery_index =>
                        {
                            Ok(None)
                        }
                        arcs::reasoning::recovery::RecoveryPreparation::Waiting { .. } => Ok(None),
                        _ => Err(error),
                    },
                    _ => Err(error),
                }
            }
        }
    }

    /// Attribute collected calls to their task even when it is paused.
    pub(super) fn record_reasoning_poll(
        &self,
        host: &Host,
        sequence: u64,
        request_id: &str,
        poll: &crate::runtime::ReasoningPoll,
    ) -> Result<(), HostError> {
        match poll {
            Ok(Some(result)) => self.record_reasoning_usage(host, sequence, request_id, result),
            Err(crate::runtime::ReasoningPollError::AfterCall { latency_ms, .. }) => {
                self.record_model_call(host, sequence, None, *latency_ms, false)
            }
            _ => Ok(()),
        }
    }
}
