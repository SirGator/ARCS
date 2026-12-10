//! Allgemeiner V2-Port; Solver und Modelle teilen keine erfundenen LLM-Metadaten.
use super::service::{
    ensure_candidate_schema, select_payload_fields, validate_allowed_capabilities,
    validate_candidate_capabilities, validate_candidate_references,
};
use super::{
    ReasoningContextItem, ReasoningError, ReasoningInvocationV2, ReasoningRequestV2,
    ReasoningResponseV2, ReasoningStatus,
};
use crate::adapters::{
    AdapterCallError, AdapterGrant, AdapterManifest, AdapterRegistry, ProducerClass,
};
use crate::core::security::SecurityProfile;
use crate::core::{
    Actor, ActorType, Artifact, ArtifactIdGenerator, Clock, Provenance, SchemaId, SchemaRegistry,
    Source, SourceClass, SourceKind, Trust, TrustLevel, VersionId, validate_artifact,
};
use crate::runtime::{
    InvocationKind, InvocationService, InvocationSpec, InvocationState, InvocationStatus,
    deterministic_invocation_id,
};
use crate::store::{SqliteArtifactStore, relation_kinds};
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// Shared stable identity for a concrete V2 capability/request pair.
pub fn reasoning_invocation_id(request: &ReasoningRequestV2) -> String {
    deterministic_invocation_id(
        InvocationKind::Reasoning,
        &[
            "v2",
            &request.capability.adapter_id.0,
            &request.capability.capability_id.0,
            &request.request_id,
        ],
    )
}

#[cfg(test)]
mod tests;

pub trait GeneralReasoningAdapter: Send + Sync {
    fn propose_with_data(
        &self,
        invocation: &ReasoningInvocationV2,
        inputs: &[arcs_adapter_protocol::ReceivedInputData],
    ) -> Result<ReasoningResponseV2, AdapterCallError> {
        if !inputs.is_empty() {
            return Err(AdapterCallError::Rejected(
                "binary input unsupported".into(),
            ));
        }
        self.propose_v2(invocation)
    }
    fn manifest(&self) -> &AdapterManifest;
    fn propose_v2(
        &self,
        invocation: &ReasoningInvocationV2,
    ) -> Result<ReasoningResponseV2, AdapterCallError>;
}

/// Verbrauch eines einzelnen Modellaufrufs.
///
/// Der Core erfindet keine Werte: Die Token und Iterationen meldet der
/// Adapter, die Laufzeit misst der Host. Fehlende Angaben bleiben `None`,
/// damit ein Bericht eine Luecke als Luecke zeigt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
pub struct ReportedUsage {
    /// Vom Adapter gemeldete Ausgabetoken.
    pub output_tokens: Option<u64>,
    /// Vom Adapter gemeldete Iterationen.
    pub iterations: Option<u64>,
    /// Vom Host gemessene Laufzeit des Aufrufs.
    pub latency_ms: Option<u64>,
    /// Ob der Core für dieses Ergebnis einen Aufruf ausgelöst hat.
    ///
    /// Eine gespeicherte Antwort, die ohne neuen Aufruf wiedergegeben wird,
    /// verbraucht keine Ressourcen erneut. Nur ein ausgelöster Aufruf darf
    /// einmal gezählt werden.
    pub dispatched: bool,
}

#[derive(Debug, serde::Serialize)]
pub struct ReasoningResult {
    pub status: ReasoningStatus,
    pub request_version_id: VersionId,
    pub result_version_id: VersionId,
    pub candidates: Vec<Artifact>,
    /// Gemeldeter Verbrauch des Aufrufs.
    pub usage: ReportedUsage,
}

/// Vorbereiteter Auftrag ohne Store-Zugriff für den externen Worker.
/// Die Felder bleiben privat: Nur der Core darf einen Dispatch erzeugen.
pub struct PreparedReasoning {
    invocation: ReasoningInvocationV2,
    state: InvocationState,
    trust: Trust,
    actor: ActorType,
    manifest: AdapterManifest,
    grant: AdapterGrant,
    prepared_at: Option<Instant>,
}
impl PreparedReasoning {
    pub fn invocation(&self) -> &ReasoningInvocationV2 {
        &self.invocation
    }
}

/// Replay benötigt keinen erneuten externen Aufruf.
pub enum ReasoningPreparation {
    Complete(ReasoningResult),
    Dispatch(Box<PreparedReasoning>),
}

pub struct GeneralReasoningService<'a> {
    pub registry: &'a AdapterRegistry,
    pub schemas: &'a SchemaRegistry,
    pub store: &'a SqliteArtifactStore,
    pub ids: &'a mut dyn ArtifactIdGenerator,
    pub clock: &'a dyn Clock,
}
fn invalid(message: &str) -> ReasoningError {
    ReasoningError::InvalidReasoningRequest(message.into())
}
fn invalid_response(message: &str) -> ReasoningError {
    ReasoningError::InvalidResponse(message.into())
}
fn minimum(a: TrustLevel, b: TrustLevel) -> TrustLevel {
    match (a, b) {
        (TrustLevel::Low, _) | (_, TrustLevel::Low) => TrustLevel::Low,
        (TrustLevel::Medium, _) | (_, TrustLevel::Medium) => TrustLevel::Medium,
        _ => TrustLevel::High,
    }
}

impl GeneralReasoningService<'_> {
    pub fn reason(
        &mut self,
        endpoint: &dyn GeneralReasoningAdapter,
        request: ReasoningRequestV2,
    ) -> Result<ReasoningResult, ReasoningError> {
        self.reason_with_data(endpoint, request, &[], &[])
    }
    pub fn reason_with_data(
        &mut self,
        endpoint: &dyn GeneralReasoningAdapter,
        request: ReasoningRequestV2,
        selections: &[arcs_adapter_protocol::InputDataSelection],
        sources: &[&dyn crate::adapters::data::DataAdapter],
    ) -> Result<ReasoningResult, ReasoningError> {
        let prepared = match self.prepare(endpoint, request, selections)? {
            ReasoningPreparation::Complete(result) => return Ok(result),
            ReasoningPreparation::Dispatch(prepared) => *prepared,
        };
        let response = (|| {
            let inputs = crate::adapters::input_data::InputDataService::new(
                self.registry,
                self.schemas,
                self.store,
            )
            .read(&prepared.invocation.input_data, sources)?;
            let started = Instant::now();
            let response = endpoint.propose_with_data(&prepared.invocation, &inputs)?;
            if started.elapsed() > Duration::from_millis(prepared.invocation.budget.max_runtime_ms)
            {
                return Err(ReasoningError::AdapterCall(AdapterCallError::Timeout));
            }
            Ok(response)
        })();
        self.finish(prepared, response)
    }

    /// Prüft Kontext und Grants und persistiert den Dispatch vor externer I/O.
    /// Darf keine Adapteroperation ausführen und hält keine DB-Transaktion offen.
    pub fn prepare(
        &mut self,
        endpoint: &dyn GeneralReasoningAdapter,
        request: ReasoningRequestV2,
        selections: &[arcs_adapter_protocol::InputDataSelection],
    ) -> Result<ReasoningPreparation, ReasoningError> {
        self.prepare_dispatch(endpoint, request, selections, true)
    }

    /// Runtime tasks adopt a recorded failure after restart. An explicit
    /// synchronous call can still retry a failure marked retryable by the Core.
    pub fn prepare_for_worker(
        &mut self,
        endpoint: &dyn GeneralReasoningAdapter,
        request: ReasoningRequestV2,
        selections: &[arcs_adapter_protocol::InputDataSelection],
    ) -> Result<ReasoningPreparation, ReasoningError> {
        self.prepare_dispatch(endpoint, request, selections, false)
    }

    fn prepare_dispatch(
        &mut self,
        endpoint: &dyn GeneralReasoningAdapter,
        request: ReasoningRequestV2,
        selections: &[arcs_adapter_protocol::InputDataSelection],
        retry_failed: bool,
    ) -> Result<ReasoningPreparation, ReasoningError> {
        for schema in [
            "arcs.reasoning_request.v2",
            "arcs.reasoning_result.v2",
            super::attempts::SCHEMA,
        ] {
            if self.schemas.get(&SchemaId(schema.into())).is_none() {
                return Err(ReasoningError::MissingRegisteredSchema(SchemaId(
                    schema.into(),
                )));
            }
        }
        if request.request_id.trim().is_empty()
            || request.request_id.len() > 256
            || request.request_id.chars().any(char::is_control)
            || request.objective.trim().is_empty()
            || !request.budget.supports(request.method)
        {
            return Err(invalid(
                "invalid request identity, objective or resource budget",
            ));
        }
        let (registered, descriptor) = self.registry.authorized_capability(
            &request.capability.adapter_id,
            &request.capability.capability_id,
        )?;
        if endpoint.manifest() != registered.manifest() {
            return Err(invalid("reasoning endpoint manifest mismatch"));
        }
        if !descriptor.contract.is_reasoning() {
            return Err(invalid("capability is not Reason"));
        }
        let grant = registered.grant().clone();
        let limits = grant
            .reasoning_limits_v2
            .as_ref()
            .ok_or(ReasoningError::ReasoningBudgetExceedsGrant)?;
        if !limits.methods.contains(&request.method)
            || !request.budget.fits_within(&limits.resources)
            || (request.method.uses_model() && grant.producer_class != ProducerClass::Model)
            || grant.producer_class == ProducerClass::Executor
        {
            return Err(ReasoningError::ReasoningBudgetExceedsGrant);
        }
        if !descriptor
            .contract
            .emitted_schemas()
            .contains(&request.target_schema_id)
        {
            return Err(invalid("undeclared reasoning output schema"));
        }
        ensure_candidate_schema(self.schemas, &request.target_schema_id)?;
        validate_allowed_capabilities(self.registry, &request.allowed_capabilities)?;
        let recovery = super::recovery::request_recovery(
            self.registry,
            self.schemas,
            self.store,
            &request,
            selections,
        )?;
        let reasoner_selection = super::selection::request_selection(
            self.registry,
            self.schemas,
            self.store,
            recovery.as_ref().map_or(&request, |(_, base)| base),
        )?;
        let bindings = reasoner_selection
            .into_iter()
            .chain(recovery.map(|(version, _)| version))
            .collect::<Vec<_>>();
        if request.context.len() > request.budget.max_context_items {
            return Err(invalid("context item limit exceeded"));
        }
        let mut seen = HashSet::new();
        let mut context = Vec::new();
        let mut parents = Vec::new();
        let mut level = grant.assigned_trust;
        let mut model = grant.producer_class == ProducerClass::Model;
        let mut system = grant.producer_class == ProducerClass::System;
        for selection in &request.context {
            if !seen.insert(selection.version_id.clone()) {
                return Err(ReasoningError::DuplicateContextArtifact(
                    selection.version_id.clone(),
                ));
            }
            let input = self.store.get(&selection.version_id)?.ok_or_else(|| {
                ReasoningError::MissingContextArtifact(selection.version_id.clone())
            })?;
            validate_artifact(&input, self.schemas)
                .map_err(|_| invalid("invalid persisted context"))?;
            // Vor der Offenlegung: Der Kontext muss die Grenze des Adapters
            // einhalten. Die Prüfung steht hier am Rand und damit unabhängig
            // davon, wie der Auftrag zustande kam.
            let classification = input.security.effective();
            if !classification.allows(grant.data_classification_ceiling()) {
                return Err(ReasoningError::DataClassExceedsGrant {
                    requested: classification,
                    permitted: grant.data_classification_ceiling(),
                });
            }
            // Eine Abstraktion darf nur den Reasoner sehen, dem der
            // Betreiber sie zugedacht hat.
            if input.schema_id.0 == crate::privacy::ABSTRACT_PROBLEM_SCHEMA {
                crate::privacy::ensure_authorized_reasoner(&input.payload, &request.capability)
                    .map_err(|error| ReasoningError::InvalidReasoningRequest(error.to_string()))?;
            }
            level = minimum(level, input.trust.level);
            model |= input.trust.source_class == SourceClass::Model
                || input.created_by.actor_type == ActorType::Model;
            system &= input.trust.source_class == SourceClass::System;
            parents.push(input.version_id.clone());
            context.push(ReasoningContextItem {
                payload: select_payload_fields(&input, &selection.payload_fields)?,
                version_id: input.version_id,
                schema_id: input.schema_id,
                artifact_type: input.artifact_type,
                trust_level: input.trust.level,
            });
        }
        let trust = Trust {
            level: if model { TrustLevel::Low } else { level },
            source_class: if model {
                SourceClass::Model
            } else if system {
                SourceClass::System
            } else {
                SourceClass::External
            },
        };
        for version in &bindings {
            parents.push(version.clone());
        }
        let actor = match grant.producer_class {
            ProducerClass::Model => ActorType::Model,
            ProducerClass::System => ActorType::System,
            _ => ActorType::Adapter,
        };
        context.sort_by(|a, b| a.version_id.0.cmp(&b.version_id.0));
        let invocation_id = reasoning_invocation_id(&request);
        let input_data = crate::adapters::input_data::InputDataService::new(
            self.registry,
            self.schemas,
            self.store,
        )
        .prepare(&request.capability, &context, selections)?;
        let invocation = ReasoningInvocationV2 {
            invocation_id: invocation_id.clone(),
            request_id: request.request_id,
            capability: request.capability,
            method: request.method,
            objective: request.objective,
            context,
            input_data,
            target_schema_id: request.target_schema_id,
            allowed_capabilities: request.allowed_capabilities,
            constraints: request.constraints,
            budget: request.budget,
        };
        if serde_json::to_vec(&invocation)?.len() > invocation.budget.max_context_bytes {
            return Err(invalid("serialized context budget exceeded"));
        }
        let fingerprint = serde_json::to_string(&(endpoint.manifest(), &invocation))?;
        let capability = format!(
            "{}/{}",
            invocation.capability.adapter_id.0, invocation.capability.capability_id.0
        );
        let existing =
            InvocationService::new(self.store, self.schemas, self.clock).lookup(&invocation_id)?;
        let prepared = if let Some(existing) = existing {
            InvocationService::new(self.store, self.schemas, self.clock).assert_identity(
                &existing,
                &InvocationSpec {
                    invocation_id: invocation_id.clone(),
                    kind: InvocationKind::Reasoning,
                    capability: capability.clone(),
                    input_version: existing.input_version.clone(),
                    input_fingerprint: fingerprint.clone(),
                },
            )?;
            existing
        } else {
            let audit = self.artifact(
                "arcs.reasoning_request.v2",
                serde_json::json!({"invocation":invocation}),
                &invocation_id,
                parents.clone(),
                None,
            );
            InvocationService::new(self.store, self.schemas, self.clock).prepare_with_event(
                InvocationSpec {
                    invocation_id: invocation_id.clone(),
                    kind: InvocationKind::Reasoning,
                    capability,
                    input_version: audit.version_id.clone(),
                    input_fingerprint: fingerprint,
                },
                &audit,
            )?
        };
        if prepared.status == InvocationStatus::Failed && !retry_failed {
            return Err(ReasoningError::RecordedFailure(prepared.error.ok_or_else(
                || {
                    crate::runtime::InvocationError::InvalidState(
                        "failed reasoning has no error".into(),
                    )
                },
            )?));
        }
        let cached = prepared.status == InvocationStatus::Succeeded;
        let state = if cached {
            prepared
        } else {
            let service = InvocationService::new(self.store, self.schemas, self.clock);
            service.dispatch(&service.recover(&prepared)?)?
        };
        let prepared = PreparedReasoning {
            invocation,
            state,
            trust,
            actor,
            manifest: endpoint.manifest().clone(),
            grant: grant.clone(),
            prepared_at: (!cached).then(Instant::now),
        };
        for version in bindings {
            let relations = crate::store::ArtifactRelations::new(self.store);
            if !relations
                .outgoing(&prepared.state.input_version)?
                .iter()
                .any(|edge| edge.to == version && edge.kind == relation_kinds::based_on())
            {
                relations.connect(
                    prepared.state.input_version.clone(),
                    version,
                    relation_kinds::based_on(),
                )?;
            }
        }
        if cached {
            Ok(ReasoningPreparation::Complete(
                self.finish_inner(prepared, None, None)?,
            ))
        } else {
            Ok(ReasoningPreparation::Dispatch(Box::new(prepared)))
        }
    }

    /// Validiert und persistiert eine Worker-Antwort im Core. Der Worker darf
    /// weder Artefakte schreiben noch einen Auftrag freigeben.
    pub fn finish(
        &mut self,
        prepared: PreparedReasoning,
        response: Result<ReasoningResponseV2, ReasoningError>,
    ) -> Result<ReasoningResult, ReasoningError> {
        self.finish_with_latency(prepared, response)
            .map_err(|(error, _)| error)
    }

    /// Gibt bei einem Fehler dieselbe gemessene Zeit zurück, die der Core
    /// bei einem abgeschlossenen Versuch in dessen Beleg schreibt.
    pub fn finish_with_latency(
        &mut self,
        prepared: PreparedReasoning,
        response: Result<ReasoningResponseV2, ReasoningError>,
    ) -> Result<ReasoningResult, (ReasoningError, Option<u64>)> {
        let latency = prepared
            .prepared_at
            .map(|start| start.elapsed().as_millis().min(u64::MAX as u128) as u64);
        self.finish_inner(prepared, Some(response), latency)
            .map_err(|error| (error, latency))
    }

    fn finish_inner(
        &mut self,
        prepared: PreparedReasoning,
        response: Option<Result<ReasoningResponseV2, ReasoningError>>,
        latency: Option<u64>,
    ) -> Result<ReasoningResult, ReasoningError> {
        let PreparedReasoning {
            invocation,
            state: prepared,
            trust,
            actor,
            manifest,
            grant,
            ..
        } = prepared;
        let dispatched = latency.is_some();
        let invocations = InvocationService::new(self.store, self.schemas, self.clock);
        if invocations.lookup(&invocation.invocation_id)?.as_ref() != Some(&prepared) {
            return Err(crate::runtime::InvocationError::InvalidState(
                "stale reasoning completion".into(),
            )
            .into());
        }
        let result = if prepared.status == InvocationStatus::Succeeded {
            self.store
                .get(
                    prepared
                        .result_version
                        .as_ref()
                        .ok_or(crate::runtime::InvocationError::MissingResult)?,
                )?
                .ok_or(crate::runtime::InvocationError::MissingResult)?
        } else {
            let outcome = (|| {
                let (registered, _) = self.registry.authorized_capability(
                    &invocation.capability.adapter_id,
                    &invocation.capability.capability_id,
                )?;
                if registered.manifest() != &manifest || registered.grant() != &grant {
                    return Err(invalid("reasoning grant changed during dispatch"));
                }
                validate_allowed_capabilities(self.registry, &invocation.allowed_capabilities)?;
                for input in &invocation.input_data {
                    crate::adapters::data::DataService::new(self.registry)
                        .authorize(&input.selection.source, &input.reference)
                        .map_err(crate::adapters::input_data::InputDataError::from)?;
                }
                let response = response.ok_or_else(|| invalid("missing reasoning response"))??;
                self.validate(&invocation, &response)?;
                Ok(response)
            })();
            let response = match outcome {
                Ok(response) => response,
                Err(
                    error @ (ReasoningError::Store(_)
                    | ReasoningError::Invocation(_)
                    | ReasoningError::InputData(
                        crate::adapters::input_data::InputDataError::Store(_),
                    )),
                ) => return Err(error),
                Err(error) => {
                    let retryable = matches!(
                        error,
                        ReasoningError::AdapterCall(
                            AdapterCallError::Timeout | AdapterCallError::Unavailable(_)
                        ) | ReasoningError::InputData(
                            crate::adapters::input_data::InputDataError::Data(
                                crate::adapters::data::DataError::Adapter(
                                    AdapterCallError::Timeout | AdapterCallError::Unavailable(_)
                                )
                            )
                        )
                    );
                    let attempt = super::attempts::create(
                        &invocation,
                        &prepared,
                        super::attempts::AttemptOutcome::Failed {
                            failure: super::attempts::failure_kind(&error),
                            retryable,
                        },
                        latency,
                        self.schemas,
                        self.ids,
                        self.clock,
                    )?;
                    let relations = super::attempts::relations(&attempt, &invocation)?;
                    InvocationService::new(self.store, self.schemas, self.clock)
                        .fail_with_attempt(
                            &prepared,
                            format!("{error:?}"),
                            retryable,
                            &attempt,
                            &relations,
                        )?;
                    return Err(error);
                }
            };
            let result = self.artifact(
                "arcs.reasoning_result.v2",
                serde_json::json!({"response":response}),
                &invocation.invocation_id,
                vec![prepared.input_version.clone()],
                None,
            );
            let attempt = super::attempts::create(
                &invocation,
                &prepared,
                super::attempts::response_outcome(&response, &result.version_id),
                latency,
                self.schemas,
                self.ids,
                self.clock,
            )?;
            let attempt_relations = super::attempts::relations(&attempt, &invocation)?;
            InvocationService::new(self.store, self.schemas, self.clock).succeed_with_attempt(
                &prepared,
                &result,
                &[(prepared.input_version.clone(), relation_kinds::result_of())],
                &attempt,
                &attempt_relations,
            )?;
            result
        };
        validate_artifact(&result, self.schemas)
            .map_err(|_| invalid_response("invalid cached result artifact"))?;
        if result.schema_id.0 != "arcs.reasoning_result.v2"
            || result.created_by.id != "arcs.reasoning.v2"
        {
            return Err(invalid_response("wrong cached result identity"));
        }
        let response: ReasoningResponseV2 =
            serde_json::from_value(result.payload["response"].clone())?;
        self.validate(&invocation, &response)?;
        let mut candidates = Vec::new();
        for (index, proposal) in response.candidates.iter().enumerate() {
            let id = deterministic_invocation_id(
                InvocationKind::Reasoning,
                &["v2.candidate", &result.version_id.0, &index.to_string()],
            );
            let service = InvocationService::new(self.store, self.schemas, self.clock);
            let state = service.prepare(InvocationSpec {
                invocation_id: id.clone(),
                kind: InvocationKind::Reasoning,
                capability: format!(
                    "{}/{}",
                    invocation.capability.adapter_id.0, invocation.capability.capability_id.0
                ),
                input_version: result.version_id.clone(),
                input_fingerprint: serde_json::to_string(proposal)?,
            })?;
            if state.status == InvocationStatus::Succeeded {
                let cached = self
                    .store
                    .get(
                        state
                            .result_version
                            .as_ref()
                            .ok_or(crate::runtime::InvocationError::MissingResult)?,
                    )?
                    .ok_or(crate::runtime::InvocationError::MissingResult)?;
                validate_artifact(&cached, self.schemas)
                    .map_err(|_| invalid_response("invalid cached candidate"))?;
                if cached.payload != proposal.payload
                    || cached.schema_id != proposal.schema_id
                    || cached.created_by.actor_type != actor
                    || cached.created_by.id != invocation.capability.adapter_id.0
                    || cached.trust.source_class != trust.source_class
                    || minimum(cached.trust.level, trust.level) != cached.trust.level
                {
                    return Err(invalid_response(
                        "cached candidate exceeds current identity or trust grant",
                    ));
                }
                candidates.push(cached);
                continue;
            }
            let dispatched = service.dispatch(&service.recover(&state)?)?;
            let mut candidate = self.artifact(
                &proposal.schema_id.0,
                proposal.payload.clone(),
                &id,
                proposal.referenced_versions.clone(),
                Some((
                    Actor {
                        actor_type: actor,
                        id: invocation.capability.adapter_id.0.clone(),
                    },
                    trust.clone(),
                )),
            );
            candidate.tags = proposal
                .required_capabilities
                .iter()
                .map(|cap| format!("requires:{}:{}", cap.adapter_id.0, cap.capability_id.0))
                .collect();
            let relations = proposal
                .referenced_versions
                .iter()
                .cloned()
                .map(|id| (id, relation_kinds::supported_by()))
                .chain([
                    (
                        prepared.input_version.clone(),
                        relation_kinds::generated_by(),
                    ),
                    (result.version_id.clone(), relation_kinds::derived_from()),
                ])
                .collect::<Vec<_>>();
            InvocationService::new(self.store, self.schemas, self.clock).succeed_with_event(
                &dispatched,
                &candidate,
                &relations,
            )?;
            candidates.push(candidate);
        }
        Ok(ReasoningResult {
            status: response.status,
            request_version_id: prepared.input_version,
            result_version_id: result.version_id,
            candidates,
            usage: ReportedUsage {
                output_tokens: response.trace.output_tokens.map(|value| value as u64),
                iterations: response.trace.iterations,
                latency_ms: latency,
                dispatched,
            },
        })
    }

    fn validate(
        &self,
        request: &ReasoningInvocationV2,
        response: &ReasoningResponseV2,
    ) -> Result<(), ReasoningError> {
        if response.invocation_id != request.invocation_id
            || response.request_id != request.request_id
            || response.trace.method != request.method
            || response.candidates.len() > request.budget.max_candidates
            || (response.status == ReasoningStatus::Solved) == response.candidates.is_empty()
        {
            return Err(invalid_response(
                "reasoning correlation, status or candidate count mismatch",
            ));
        }
        if serde_json::to_vec(response)?.len() > request.budget.max_output_bytes {
            return Err(invalid_response("reasoning response exceeds output limit"));
        }
        for name in [&response.trace.implementation, &response.trace.version] {
            if name.trim().is_empty() || name.len() > 512 || name.chars().any(char::is_control) {
                return Err(invalid_response("invalid implementation trace"));
            }
        }
        if response
            .trace
            .iterations
            .is_some_and(|value| request.budget.max_iterations.is_none_or(|max| value > max))
            || response.trace.output_tokens.is_some_and(|value| {
                request
                    .budget
                    .max_output_tokens
                    .is_none_or(|max| value > max)
            })
            || (matches!(
                request.method,
                super::ReasoningMethod::Solver | super::ReasoningMethod::Rules
            ) && response.trace.iterations.is_none())
            || (request.method == super::ReasoningMethod::Llm
                && response.trace.output_tokens.is_none())
        {
            return Err(invalid_response(
                "reported resource usage exceeds budget or is missing",
            ));
        }
        let versions = request
            .context
            .iter()
            .map(|item| item.version_id.clone())
            .collect::<HashSet<_>>();
        let allowed = request
            .allowed_capabilities
            .iter()
            .cloned()
            .collect::<HashSet<_>>();
        let (registered, _) = self.registry.authorized_capability(
            &request.capability.adapter_id,
            &request.capability.capability_id,
        )?;
        for proposal in &response.candidates {
            if serde_json::to_vec(&proposal.payload)?.len() > registered.grant().max_payload_bytes {
                return Err(invalid_response("candidate exceeds grant payload limit"));
            }
            if proposal.schema_id != request.target_schema_id {
                return Err(ReasoningError::UnexpectedCandidateSchema(
                    proposal.schema_id.clone(),
                ));
            }
            ensure_candidate_schema(self.schemas, &proposal.schema_id)?;
            self.schemas
                .validate(&proposal.schema_id, &proposal.payload)
                .map_err(ReasoningError::InvalidPayload)?;
            validate_candidate_capabilities(&proposal.required_capabilities, &allowed)?;
            validate_candidate_references(&proposal.referenced_versions, &versions)?;
        }
        Ok(())
    }

    fn artifact(
        &mut self,
        schema: &str,
        payload: serde_json::Value,
        key: &str,
        parents: Vec<VersionId>,
        producer: Option<(Actor, Trust)>,
    ) -> Artifact {
        let definition = self
            .schemas
            .get(&SchemaId(schema.into()))
            .expect("schema checked before artifact creation");
        let generated = self.ids.next(&definition.artifact_type);
        let internal = producer.is_none();
        let (actor, trust) = producer.unwrap_or((
            Actor {
                actor_type: ActorType::System,
                id: "arcs.reasoning.v2".into(),
            },
            Trust {
                level: TrustLevel::High,
                source_class: SourceClass::System,
            },
        ));
        Artifact {
            artifact_id: generated.artifact_id,
            version_id: generated.version_id,
            version: 1,
            artifact_type: definition.artifact_type.clone(),
            schema_id: definition.id.clone(),
            schema_version: definition.version,
            created_at: self.clock.now_rfc3339(),
            created_by: actor,
            source: Source {
                kind: if internal {
                    SourceKind::Internal
                } else {
                    SourceKind::External
                },
                reference: format!("reasoning-v2:{key}"),
            },
            trust,
            stream_key: format!("reasoning-v2:{key}"),
            subject: None,
            tags: vec![],
            payload,
            provenance: Some(Provenance {
                parents: parents.into_iter().map(|id| id.0).collect(),
                rules_applied: vec!["reasoning.v2.validated".into()],
                models_used: vec![],
                transform: Some("reasoning.v2".into()),
            }),
            security: SecurityProfile::default(),
        }
    }
}
