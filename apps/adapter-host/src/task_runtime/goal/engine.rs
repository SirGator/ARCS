use arcs::adapters::input_data::InputDataSelection;
use arcs::core::{Artifact, SchemaId, VersionId};
use arcs::outcome::OutcomeVerdict;
use arcs::reasoning::{ContextSelection, ReasoningRequestV2, ReasoningStatus};
use arcs::runtime::{InvocationKind, deterministic_invocation_id};

use super::*;
use crate::task_runtime::TaskRuntime;

impl TaskRuntime {
    pub(in crate::task_runtime) fn goals_for_report(&self) -> Result<Vec<GoalTask>, HostError> {
        self.journal.goals_for_report()
    }
    pub fn goals_after(&self, sequence: u64, limit: usize) -> Result<Vec<GoalTask>, HostError> {
        self.journal.goals_after(sequence, limit)
    }
    pub(in crate::task_runtime) fn saved_goal(
        &self,
        sequence: u64,
    ) -> Result<Option<GoalTask>, HostError> {
        self.journal.saved_goal(sequence)
    }
    pub(in crate::task_runtime) fn save_goal(&self, task: &GoalTask) -> Result<(), HostError> {
        self.journal.save_goal(task)
    }

    pub(in crate::task_runtime) fn advance_goal(
        &mut self,
        host: &mut Host,
        sequence: u64,
        route: &ReasoningRoute,
        config: &GoalConfig,
        input: &Artifact,
        now_unix_ms: u64,
    ) -> Result<(), HostError> {
        self.acquire_control(host, sequence, config, &input.version_id)?;
        let mut task = match self.saved_goal(sequence)? {
            Some(task) => task,
            None => {
                // A generated goal may start long after its original input or
                // plan admission. Begin its freshness window at acquisition,
                // not at the old input cursor; persist it before any query.
                let input_cursor = if let Some(barrier) = self.journal.resume_barrier(sequence)? {
                    barrier
                } else if !config.exclusive_resources.is_empty()
                    || self.journal.dynamic_origin(sequence)?.is_some()
                {
                    host.store().latest_sequence().map_err(HostError::Store)?
                } else {
                    self.journal.source_sequence(sequence)?
                };
                let task = GoalTask {
                    resume_observation_cursor: None,
                    sequence,
                    route_id: route.id.clone(),
                    input_version_id: input.version_id.clone(),
                    state: GoalState::Acquiring,
                    round: 1,
                    observation_cursor: input_cursor,
                    dispatch_cursor: None,
                    wait_ticks: 0,
                    source_cursors: BTreeMap::new(),
                    source_versions: BTreeMap::new(),
                    before: vec![],
                    after: vec![],
                    candidate: None,
                    capability: None,
                    verification: None,
                    approval: None,
                    action: None,
                    execution: None,
                    assessment: None,
                    outcome: None,
                    latest_round_version_id: None,
                    detail: String::new(),
                };
                // Persist the freshness barrier before any acquisition can be retried.
                self.save_goal(&task)?;
                task
            }
        };
        // A resumed dispatched round may finish its old effect/assessment,
        // but its next planning round must start from new observations.
        if task.state == GoalState::Planning && task.resume_observation_cursor.is_some() {
            crate::task_runtime::journal::suspension::reset_goal(
                &mut task,
                host.store().latest_sequence().map_err(HostError::Store)?,
            );
            return self.save_goal(&task);
        }
        match task.state {
            GoalState::Acquiring | GoalState::Observing => {
                let after = task.state == GoalState::Observing;
                match self.acquire(host, route, config, &mut task, after)? {
                    super::acquisition::Acquisition::Complete(versions) => {
                        task.wait_ticks = 0;
                        task.source_cursors.clear();
                        task.source_versions.clear();
                        if after {
                            task.after = versions;
                            task.state = GoalState::Assessing;
                        } else {
                            task.before = versions;
                            task.state = if config.initial_assessment {
                                GoalState::Checking
                            } else {
                                GoalState::Planning
                            };
                        }
                    }
                    // Acquisition saves its partial evidence and read positions.
                    super::acquisition::Acquisition::PendingRequests => return Ok(()),
                    super::acquisition::Acquisition::WaitingObservations => {
                        task.wait_ticks += 1;
                        if task.wait_ticks >= config.max_wait_ticks {
                            task.state = GoalState::Blocked;
                            task.detail =
                                "fresh observations did not arrive within the configured wait budget"
                                    .into();
                        }
                    }
                }
            }
            GoalState::Checking => {
                let mut context = vec![ContextSelection {
                    version_id: input.version_id.clone(),
                    payload_fields: route.payload_fields.clone(),
                }];
                append_sources(&mut context, config, &task.before);
                let assessment = &config.assessment;
                let Some(result) = self.reason_for_task(
                    host,
                    task.sequence,
                    ReasoningRequestV2 {
                        request_id: self.goal_request_id(&task, "check"),
                        capability: assessment.capability.clone(),
                        method: assessment.method,
                        objective: assessment.objective.clone(),
                        context,
                        target_schema_id: SchemaId(ASSESSMENT_SCHEMA.into()),
                        allowed_capabilities: vec![],
                        constraints: goal_constraints(
                            &assessment.constraints,
                            config,
                            &task,
                            "check",
                        ),
                        budget: assessment.budget.clone(),
                    },
                    &binary_inputs(config, &task.before),
                    route,
                    now_unix_ms,
                )?
                else {
                    return Ok(());
                };
                if result.status != ReasoningStatus::Solved || result.candidates.len() != 1 {
                    task.state = GoalState::Blocked;
                    task.detail = reasoning_explanation(
                        host,
                        &result,
                        "initial goal assessment unavailable",
                    )?;
                } else {
                    let candidate = &result.candidates[0];
                    let verdict: GoalAssessment = serde_json::from_value(candidate.payload.clone())
                        .map_err(|e| invalid(format!("invalid goal assessment: {e}")))?;
                    let allowed = reasoning_context_versions(host, &result)?;
                    validate_assessment_evidence(&verdict, &allowed, &task.before)?;
                    task.assessment = Some(candidate.version_id.clone());
                    let next = match (verdict.goal_status, verdict.effect) {
                        (
                            GoalVerdict::Achieved,
                            OutcomeVerdict::Unknown | OutcomeVerdict::Success,
                        ) => GoalState::Completed,
                        (GoalVerdict::Continue, OutcomeVerdict::Unknown) => GoalState::Planning,
                        _ => GoalState::Blocked,
                    };
                    if next != GoalState::Planning {
                        task.latest_round_version_id =
                            Some(self.record_goal_round(host, &task, &verdict, next)?);
                    }
                    task.detail = verdict.detail;
                    task.state = next;
                }
            }
            GoalState::Planning => {
                let mut context = vec![ContextSelection {
                    version_id: input.version_id.clone(),
                    payload_fields: route.payload_fields.clone(),
                }];
                append_sources(&mut context, config, &task.before);
                if let Some(previous) = &task.assessment {
                    context.push(ContextSelection {
                        version_id: previous.clone(),
                        payload_fields: assessment_fields(),
                    });
                }
                // Freeze the binding only after the actual binary inputs are known.
                let inputs = binary_inputs(config, &task.before);
                let route =
                    self.bind_reasoner_route(host, sequence, route, input, &context, &inputs)?;
                let request = ReasoningRequestV2 {
                    request_id: self.goal_request_id(&task, "plan"),
                    capability: route.reasoner.clone(),
                    method: route.method,
                    objective: route.objective.clone(),
                    context,
                    target_schema_id: route.target_schema_id.clone(),
                    allowed_capabilities: route.allowed_capabilities.clone(),
                    constraints: goal_constraints(&route.constraints, config, &task, "plan"),
                    budget: route.budget.clone(),
                };
                let Some(result) = self.reason_for_task(
                    host,
                    task.sequence,
                    request,
                    &inputs,
                    &route,
                    now_unix_ms,
                )?
                else {
                    return Ok(());
                };
                if result.status != ReasoningStatus::Solved || result.candidates.len() != 1 {
                    task.state = GoalState::Blocked;
                    task.detail = reasoning_explanation(
                        host,
                        &result,
                        &format!(
                            "planner returned {:?}; no executable proposal",
                            result.status
                        ),
                    )?;
                } else {
                    let candidate = &result.candidates[0];
                    let capabilities: Vec<_> = config
                        .actions
                        .iter()
                        .filter(|action| {
                            candidate.tags.contains(&format!(
                                "requires:{}:{}",
                                action.capability.adapter_id.0, action.capability.capability_id.0
                            ))
                        })
                        .collect();
                    let required = candidate
                        .tags
                        .iter()
                        .filter(|tag| tag.starts_with("requires:"))
                        .count();
                    if capabilities.len() != 1 || required != 1 {
                        task.state = GoalState::Blocked;
                        task.detail =
                            "planner must propose exactly one configured action capability".into();
                    } else {
                        task.candidate = Some(candidate.version_id.clone());
                        task.capability = Some(capabilities[0].capability.clone());
                        task.verification = None;
                        task.approval = None;
                        task.action = None;
                        task.execution = None;
                        task.outcome = None;
                        task.dispatch_cursor = None;
                        task.state = GoalState::Verifying;
                    }
                }
            }
            GoalState::Verifying => self.verify_goal(host, route, config, &mut task)?,
            GoalState::AwaitingApproval => self.recover_goal_review(host, &mut task)?,
            GoalState::Executing => {
                // Reserve the independent assessment before issuing any effect.
                // The eventual assessment uses this same request ID on every replay.
                let request_limit = self.reasoning_request_budget_for_task(task.sequence)?;
                if request_limit.is_some() || route.task_budget.is_some() {
                    self.journal.bind_reasoning(
                        task.sequence,
                        &self.goal_request_id(&task, "assess"),
                        request_limit,
                        route
                            .task_budget
                            .as_ref()
                            .map(|limit| (limit, &config.assessment.budget)),
                        None,
                    )?;
                }
                let Some(execution) = self.execute_goal(host, route, config, &mut task)? else {
                    return Ok(());
                };
                // Observe only after Core has recorded the validated reply.
                task.observation_cursor = host
                    .store()
                    .committed_sequence(&execution)
                    .map_err(HostError::Store)?
                    .ok_or_else(|| invalid("missing committed execution"))?;
                task.execution = Some(execution);
                task.wait_ticks = 0;
                task.state = if config.sources.is_empty() {
                    GoalState::Assessing
                } else {
                    GoalState::Observing
                };
            }
            GoalState::Assessing => {
                let candidate = load(
                    host,
                    task.candidate
                        .as_ref()
                        .ok_or_else(|| invalid("missing goal candidate"))?,
                )?;
                let execution = task
                    .execution
                    .as_ref()
                    .ok_or_else(|| invalid("missing goal execution"))?;
                let mut context = vec![
                    ContextSelection {
                        version_id: input.version_id.clone(),
                        payload_fields: route.payload_fields.clone(),
                    },
                    ContextSelection {
                        version_id: candidate.version_id.clone(),
                        payload_fields: payload_fields(&candidate)?,
                    },
                    ContextSelection {
                        version_id: execution.clone(),
                        payload_fields: config.execution_payload_fields.clone(),
                    },
                ];
                append_sources(&mut context, config, &task.before);
                append_sources(&mut context, config, &task.after);
                let assessment = &config.assessment;
                let Some(result) = self.reason_for_task(
                    host,
                    task.sequence,
                    ReasoningRequestV2 {
                        request_id: self.goal_request_id(&task, "assess"),
                        capability: assessment.capability.clone(),
                        method: assessment.method,
                        objective: assessment.objective.clone(),
                        context,
                        target_schema_id: SchemaId(ASSESSMENT_SCHEMA.into()),
                        allowed_capabilities: vec![],
                        constraints: goal_constraints(
                            &assessment.constraints,
                            config,
                            &task,
                            "assess",
                        ),
                        budget: assessment.budget.clone(),
                    },
                    &binary_inputs(config, &task.after),
                    route,
                    now_unix_ms,
                )?
                else {
                    return Ok(());
                };
                if result.status != ReasoningStatus::Solved || result.candidates.len() != 1 {
                    task.state = GoalState::Blocked;
                    task.detail =
                        "effect assessment unavailable; execution is not proof of goal completion"
                            .into();
                } else {
                    let artifact = &result.candidates[0];
                    let verdict: GoalAssessment = serde_json::from_value(artifact.payload.clone())
                        .map_err(|e| invalid(format!("invalid goal assessment: {e}")))?;
                    let allowed = reasoning_context_versions(host, &result)?;
                    validate_assessment_evidence(&verdict, &allowed, &task.after)?;
                    task.assessment = Some(artifact.version_id.clone());
                    task.outcome = Some(self.record_goal_outcome(host, config, &task, &verdict)?);
                    let next = match (verdict.goal_status, verdict.effect) {
                        (GoalVerdict::Achieved, OutcomeVerdict::Success) => GoalState::Completed,
                        (
                            GoalVerdict::Continue,
                            OutcomeVerdict::Success | OutcomeVerdict::Failure,
                        ) if task.round < config.max_rounds => match &config.between_rounds {
                            Some(activation) if activation.event_source().is_some() => {
                                GoalState::WaitingEvent
                            }
                            Some(_) => GoalState::WaitingTime,
                            None => GoalState::Planning,
                        },
                        (GoalVerdict::Continue, _) if task.round >= config.max_rounds => {
                            GoalState::BudgetExhausted
                        }
                        _ => GoalState::Blocked,
                    };
                    task.latest_round_version_id =
                        Some(self.record_goal_round(host, &task, &verdict, next)?);
                    if matches!(
                        next,
                        GoalState::Planning | GoalState::WaitingEvent | GoalState::WaitingTime
                    ) {
                        task.round += 1;
                        task.before = task.after.clone();
                        task.after.clear();
                    }
                    task.detail = verdict.detail;
                    task.state = next;
                }
            }
            GoalState::WaitingTime | GoalState::WaitingEvent => {
                if !self.resume_waiting_goal(host, &mut task)? {
                    return Ok(());
                }
            }
            _ => return Ok(()),
        }
        self.persist_goal_step(host, config, &task, now_unix_ms)?;
        self.cleanup_control(host, sequence)
    }

    pub(in crate::task_runtime) fn goal_request_id(&self, task: &GoalTask, phase: &str) -> String {
        deterministic_invocation_id(
            InvocationKind::Reasoning,
            &[
                "goal-runtime",
                &self.config.runtime_id,
                &task.route_id,
                &task.input_version_id.0,
                &task.round.to_string(),
                phase,
            ],
        )
    }
}

fn append_sources(
    context: &mut Vec<ContextSelection>,
    config: &GoalConfig,
    versions: &[VersionId],
) {
    for (source, version) in config.sources.iter().zip(versions) {
        if !context
            .iter()
            .any(|selection| &selection.version_id == version)
        {
            context.push(ContextSelection {
                version_id: version.clone(),
                payload_fields: source.payload_fields.clone(),
            });
        }
    }
}
fn binary_inputs(config: &GoalConfig, versions: &[VersionId]) -> Vec<InputDataSelection> {
    config
        .sources
        .iter()
        .zip(versions)
        .filter_map(|(source, version)| {
            source.binary.as_ref().map(|binary| InputDataSelection {
                name: binary.name.clone(),
                source: binary.source.clone(),
                source_version_id: version.clone(),
                reference_pointer: binary.reference_pointer.clone(),
            })
        })
        .collect()
}
fn goal_constraints(
    operator: &serde_json::Value,
    config: &GoalConfig,
    task: &GoalTask,
    phase: &str,
) -> serde_json::Value {
    let sources = |versions: &[VersionId]| {
        config
            .sources
            .iter()
            .zip(versions)
            .map(|(source, version)| (source.id.clone(), version.clone()))
            .collect::<BTreeMap<_, _>>()
    };
    serde_json::json!({"operator_constraints":operator,"goal_runtime":{
        "phase":phase,"round":task.round,"task_version_id":task.input_version_id,
        "before":sources(&task.before),"after":sources(&task.after),
        "candidate_version_id":task.candidate,"execution_version_id":task.execution,
        "previous_assessment_version_id":task.assessment
    }})
}
pub(super) fn assessment_fields() -> Vec<String> {
    ["goal_status", "effect", "detail", "evidence_version_ids"]
        .map(str::to_owned)
        .to_vec()
}
fn validate_assessment_evidence(
    verdict: &GoalAssessment,
    allowed: &HashSet<VersionId>,
    required: &[VersionId],
) -> Result<(), HostError> {
    let evidence: HashSet<_> = verdict.evidence_version_ids.iter().collect();
    if verdict.detail.trim().is_empty()
        || verdict.detail.len() > 2000
        || verdict.evidence_version_ids.len() > 32
        || evidence.len() != verdict.evidence_version_ids.len()
        || !evidence.iter().all(|version| allowed.contains(*version))
        || !required.iter().all(|version| evidence.contains(version))
    {
        return Err(invalid(
            "assessment must reference every fresh source and only supplied evidence",
        ));
    }
    Ok(())
}
fn reasoning_explanation(
    host: &Host,
    result: &arcs::reasoning::general::ReasoningResult,
    fallback: &str,
) -> Result<String, HostError> {
    let artifact = load(host, &result.result_version_id)?;
    Ok(artifact
        .payload
        .pointer("/response/trace/details/explanation")
        .and_then(serde_json::Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .map(|text| text.chars().take(1000).collect())
        .unwrap_or_else(|| fallback.into()))
}
pub(super) fn payload_fields(artifact: &Artifact) -> Result<Vec<String>, HostError> {
    artifact
        .payload
        .as_object()
        .map(|object| object.keys().cloned().collect())
        .ok_or_else(|| invalid("goal candidate must have an object payload"))
}
pub(super) fn load(host: &Host, version: &VersionId) -> Result<Artifact, HostError> {
    host.store()
        .get(version)
        .map_err(HostError::Store)?
        .ok_or_else(|| invalid("missing goal artifact"))
}

// Evidence may include recalled context, but it must come from the actual
// immutable Core request. Fresh after-observations remain mandatory separately.
fn reasoning_context_versions(
    host: &Host,
    result: &arcs::reasoning::general::ReasoningResult,
) -> Result<HashSet<VersionId>, HostError> {
    let request = load(host, &result.request_version_id)?;
    if request.schema_id.0 != "arcs.reasoning_request.v2"
        || request.created_by.id != "arcs.reasoning.v2"
    {
        return Err(invalid("invalid goal reasoning request"));
    }
    let invocation: arcs::reasoning::ReasoningInvocationV2 =
        serde_json::from_value(request.payload["invocation"].clone())
            .map_err(|error| invalid(format!("invalid goal context: {error}")))?;
    Ok(invocation
        .context
        .into_iter()
        .map(|item| item.version_id)
        .collect())
}
