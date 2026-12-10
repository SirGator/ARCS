//! Reason-Manager: kontrollierte synchrone und parallele Modellaufrufe.
mod cancellation;
mod jobs;
pub(crate) use cancellation::PendingReasoningRequest;
pub(super) use jobs::PendingReasoning;
pub(crate) use jobs::{ReasoningAdmission, ReasoningPoll, ReasoningPollError};

use super::*;
use arcs::adapters::input_data::{InputDataDescriptor, InputDataSelection, InputDataService};
use arcs::reasoning::{ContextSelection, ReasoningError};

impl Host {
    pub(crate) fn recovery_adapter_unavailable(
        &self,
        request: &arcs::reasoning::ReasoningRequestV2,
    ) -> Result<bool, HostError> {
        Ok(!self.has_reasoning_result(&Self::reasoning_key(request))?
            && self
                .unavailable_adapters
                .contains(&request.capability.adapter_id)
            && !self.reconnect_can_wait(&request.capability.adapter_id))
    }
    pub(super) fn quarantine_reasoning_failure(
        &mut self,
        reasoner: &AdapterId,
        resources: &HashSet<AdapterId>,
        error: &arcs::reasoning::ReasoningError,
    ) {
        if matches!(error, arcs::reasoning::ReasoningError::AdapterCall(_)) {
            self.unavailable_adapters.insert(reasoner.clone());
        }
        if matches!(error, arcs::reasoning::ReasoningError::InputData(_)) {
            self.unavailable_adapters
                .extend(resources.iter().filter(|id| *id != reasoner).cloned());
        }
    }

    pub fn reasoning_attempts(
        &self,
        query: &arcs::reasoning::attempts::AttemptQuery,
    ) -> Result<arcs::reasoning::attempts::AttemptPage, HostError> {
        arcs::reasoning::attempts::history(&self.registry, &self.schemas, &self.store, query)
            .map_err(HostError::Reasoning)
    }
    pub(crate) fn reasoner_choice_availability(
        &self,
        choice: &arcs::reasoning::selection::ReasonerChoice,
        inputs: &[InputDataDescriptor],
    ) -> Result<arcs::reasoning::selection::ReasonerAvailability, HostError> {
        use arcs::reasoning::selection::ReasonerAvailability;
        let resources: HashSet<_> = std::iter::once(choice.capability.adapter_id.clone())
            .chain(
                inputs
                    .iter()
                    .map(|input| input.selection.source.adapter_id.clone()),
            )
            .collect();
        let accepts = InputDataService::new(&self.registry, &self.schemas, &self.store)
            .receiver_accepts(&choice.capability, inputs)
            .map_err(|error| HostError::Reasoning(ReasoningError::InputData(error)))?;
        if !accepts {
            return Ok(ReasonerAvailability::Incompatible);
        }
        let claims = match self.reasoning_claims(&resources) {
            Ok(claims) => claims,
            Err(HostError::InvalidConfig(_)) => return Ok(ReasonerAvailability::Incompatible),
            Err(error) => return Err(error),
        };
        if resources.iter().any(|id| {
            self.unavailable_adapters.contains(id)
                || !self
                    .adapters
                    .iter()
                    .any(|adapter| &adapter.config.grant.adapter_id == id)
        }) {
            return Ok(ReasonerAvailability::Unavailable);
        }
        let busy = self.busy_adapters();
        if resources.iter().any(|id| busy.contains(id)) {
            return Ok(ReasonerAvailability::Busy);
        }
        match self.ensure_resources_available(&claims) {
            Ok(()) => Ok(ReasonerAvailability::Ready),
            Err(HostError::ResourceBusy { .. }) => Ok(ReasonerAvailability::Busy),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn load_reasoner_selection(
        &self,
        owner: &arcs::reasoning::selection::SelectionOwner,
        policy: &arcs::reasoning::selection::SelectionPolicy,
    ) -> Result<Option<arcs::reasoning::selection::SelectedReasoner>, HostError> {
        arcs::reasoning::selection::load_selection(
            &self.registry,
            &self.schemas,
            &self.store,
            owner,
            policy,
        )
        .map_err(HostError::Reasoning)
    }

    pub(crate) fn has_reasoner_selection(
        &self,
        owner: &arcs::reasoning::selection::SelectionOwner,
    ) -> Result<bool, HostError> {
        arcs::reasoning::selection::selection_exists(&self.store, owner)
            .map_err(HostError::Reasoning)
    }

    pub(crate) fn select_reasoner(
        &mut self,
        owner: &arcs::reasoning::selection::SelectionOwner,
        policy: &arcs::reasoning::selection::SelectionPolicy,
        context: &[ContextSelection],
        selections: &[InputDataSelection],
    ) -> Result<arcs::reasoning::selection::SelectionPreparation, HostError> {
        // Load before looking at transient occupancy. Replay must not switch
        // providers because the old worker is busy or another one became free.
        if let Some(saved) = self.load_reasoner_selection(owner, policy)? {
            return Ok(arcs::reasoning::selection::SelectionPreparation::Selected(
                Box::new(saved),
            ));
        }
        let inputs = arcs::reasoning::selection::describe_inputs(
            &self.registry,
            &self.schemas,
            &self.store,
            context,
            selections,
        )
        .map_err(HostError::Reasoning)?;
        let availability = policy
            .choices
            .iter()
            .map(|choice| self.reasoner_choice_availability(choice, &inputs))
            .collect::<Result<Vec<_>, _>>()?;
        arcs::reasoning::selection::ReasonerSelectionService {
            registry: &self.registry,
            schemas: &self.schemas,
            store: &self.store,
            ids: &mut self.ids,
            clock: &SystemClock,
        }
        .select(owner, policy, &availability)
        .map_err(HostError::Reasoning)
    }

    fn reasoning_key(request: &arcs::reasoning::ReasoningRequestV2) -> String {
        arcs::reasoning::general::reasoning_invocation_id(request)
    }

    pub(crate) fn reasoning_status(
        &self,
        key: &str,
    ) -> Result<Option<arcs::runtime::InvocationStatus>, HostError> {
        // Admission hint only. The Core still validates the complete request,
        // grants, and persisted input fingerprint before replay.
        arcs::runtime::InvocationService::new(&self.store, &self.schemas, &SystemClock)
            .lookup(key)
            .map(|state| state.map(|state| state.status))
            .map_err(|e| HostError::Reasoning(arcs::reasoning::ReasoningError::Invocation(e)))
    }

    pub(crate) fn orphaned_reasoning_dispatch(
        &self,
        request: &arcs::reasoning::ReasoningRequestV2,
    ) -> Result<Option<arcs::core::VersionId>, HostError> {
        let key = Self::reasoning_key(request);
        if self.reasoning_jobs.contains_key(&key) {
            return Ok(None);
        }
        arcs::runtime::InvocationService::new(&self.store, &self.schemas, &SystemClock)
            .lookup(&key)
            .map(|state| state.and_then(|state| state.unconfirmed_dispatch()))
            .map_err(|error| {
                HostError::Reasoning(arcs::reasoning::ReasoningError::Invocation(error))
            })
    }

    fn has_reasoning_result(&self, key: &str) -> Result<bool, HostError> {
        Ok(self.reasoning_status(key)? == Some(arcs::runtime::InvocationStatus::Succeeded))
    }
    pub fn reason(
        &mut self,
        request: arcs::reasoning::ReasoningRequestV2,
    ) -> Result<arcs::reasoning::general::ReasoningResult, HostError> {
        self.reason_with_data(request, &[])
    }
    pub fn reason_with_data(
        &mut self,
        request: arcs::reasoning::ReasoningRequestV2,
        inputs: &[arcs::adapters::input_data::InputDataSelection],
    ) -> Result<arcs::reasoning::general::ReasoningResult, HostError> {
        let cached = self.has_reasoning_result(&Self::reasoning_key(&request))?;
        let resources: HashSet<_> = std::iter::once(request.capability.adapter_id.clone())
            .chain(inputs.iter().map(|input| input.source.adapter_id.clone()))
            .collect();
        if !cached {
            self.ensure_adapter_available(&request.capability.adapter_id)?;
            for input in inputs {
                self.ensure_adapter_available(&input.source.adapter_id)?;
            }
            let claims = self.reasoning_claims(&resources)?;
            self.ensure_resources_available(&claims)?;
        }
        let adapter = self
            .adapters
            .iter()
            .find(|adapter| adapter.config.grant.adapter_id == request.capability.adapter_id)
            .ok_or_else(|| invalid("unknown reasoning adapter"))?;
        let sources: Vec<&dyn arcs::adapters::data::DataAdapter> = self
            .adapters
            .iter()
            .map(|adapter| adapter.endpoint.as_ref() as &dyn arcs::adapters::data::DataAdapter)
            .collect();
        let mut service = arcs::reasoning::general::GeneralReasoningService {
            registry: &self.registry,
            schemas: &self.schemas,
            store: &self.store,
            ids: &mut self.ids,
            clock: &SystemClock,
        };
        if cached {
            return match service
                .prepare(adapter.endpoint.as_ref(), request, inputs)
                .map_err(HostError::Reasoning)?
            {
                arcs::reasoning::general::ReasoningPreparation::Complete(result) => Ok(result),
                arcs::reasoning::general::ReasoningPreparation::Dispatch(_) => {
                    Err(invalid("cached reasoning state changed during admission"))
                }
            };
        }
        let reasoner = request.capability.adapter_id.clone();
        let result = service.reason_with_data(adapter.endpoint.as_ref(), request, inputs, &sources);
        if let Err(error @ arcs::reasoning::ReasoningError::AdapterCall(_)) = &result {
            self.quarantine_reasoning_failure(&reasoner, &resources, error);
        }
        result.map_err(HostError::Reasoning)
    }
}

impl Host {
    pub(crate) fn recall_context(
        &mut self,
        request: arcs::reasoning::ReasoningRequestV2,
        policy: &arcs::reasoning::context::MemoryPolicy,
        inputs: &[arcs::adapters::input_data::InputDataSelection],
    ) -> Result<arcs::reasoning::ReasoningRequestV2, HostError> {
        arcs::reasoning::context::ReasoningContextService {
            registry: &self.registry,
            schemas: &self.schemas,
            store: &self.store,
            ids: &mut self.ids,
            clock: &SystemClock,
        }
        .augment(request, policy, inputs)
        .map_err(|error| match error {
            arcs::reasoning::ReasoningError::Retrieval(
                arcs::store::retrieval::RetrievalError::TextIndexPending {
                    indexed_through,
                    target,
                },
            ) => HostError::ResourceBusy {
                resource: "memory-text-index".into(),
                requested: target,
                available: indexed_through,
            },
            other => HostError::Reasoning(other),
        })
    }
}

impl Host {
    pub(crate) fn prepare_reasoning_recovery(
        &mut self,
        definition: &arcs::reasoning::recovery::RecoveryDefinition,
        now: u64,
    ) -> Result<arcs::reasoning::recovery::RecoveryPreparation, HostError> {
        arcs::reasoning::recovery::RecoveryService {
            registry: &self.registry,
            schemas: &self.schemas,
            store: &self.store,
            ids: &mut self.ids,
            clock: &SystemClock,
        }
        .prepare(definition, now)
        .map_err(HostError::Reasoning)
    }
}
