//! Begrenzte externe Reasoning-Arbeit. Nur der Host schreibt in den Core-Store.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use arcs::adapters::AdapterCallError;
use arcs::adapters::input_data::{InputDataSelection, InputDataService};
use arcs::reasoning::general::{
    GeneralReasoningAdapter, GeneralReasoningService, PreparedReasoning, ReasoningPreparation,
    ReasoningResult,
};
use arcs::reasoning::{ReasoningError, ReasoningRequestV2, ReasoningResponseV2};
use arcs::runtime::InvocationStatus;

use super::*;

/// A failed poll can precede adapter delivery (e.g. resource contention).
pub(crate) enum ReasoningPollError {
    BeforeCall(HostError),
    AfterCall {
        source: ReasoningError,
        latency_ms: Option<u64>,
    },
}

impl ReasoningPollError {
    pub(crate) fn into_host_error(self) -> HostError {
        match self {
            Self::BeforeCall(error) => error,
            Self::AfterCall { source, .. } => HostError::Reasoning(source),
        }
    }
}

impl From<HostError> for ReasoningPollError {
    fn from(source: HostError) -> Self {
        Self::BeforeCall(source)
    }
}

pub(crate) type ReasoningPoll = Result<Option<ReasoningResult>, ReasoningPollError>;

#[derive(Default)]
pub(crate) enum ReasoningAdmission {
    #[default]
    Unchanged,
    Waiting(Vec<AdapterId>),
    Started,
}

pub(in crate::runtime) struct PendingReasoning {
    // The worker claims the call immediately before invoking the reasoner.
    // On timeout the collector closes this gate before aborting the endpoints.
    call_claimed: Arc<AtomicBool>,
    pub(super) prepared: PreparedReasoning,
    pub(super) journal: std::path::PathBuf,
    pub(super) collection_requested: bool,
    fingerprint: String,
    pub(in crate::runtime) resources: HashSet<AdapterId>,
    pub(super) response: Receiver<Result<ReasoningResponseV2, ReasoningError>>,
    pub(super) worker: JoinHandle<()>,
    pub(super) deadline: Instant,
    pub(super) discarded: bool,
    pub(in crate::runtime) claims: crate::runtime::resources::ResourceClaims,
}

impl Host {
    fn reasoning_service(&mut self) -> GeneralReasoningService<'_> {
        GeneralReasoningService {
            registry: &self.registry,
            schemas: &self.schemas,
            store: &self.store,
            ids: &mut self.ids,
            clock: &SystemClock,
        }
    }

    /// None bedeutet laufend oder wartend auf Kapazität. Der gleiche Auftrag
    /// wird anhand seiner stabilen Identität abgeholt, niemals doppelt gestartet.
    pub(crate) fn poll_reason_with_data(
        &mut self,
        request: ReasoningRequestV2,
        inputs: &[InputDataSelection],
        limit: usize,
        journal: &Path,
        admission: &mut ReasoningAdmission,
    ) -> ReasoningPoll {
        self.reap_discarded_reasoning();
        let key = Self::reasoning_key(&request);
        let fingerprint = serde_json::to_string(&(&request, inputs))
            .map_err(|error| invalid(error.to_string()))?;
        if let Some(job) = self.reasoning_jobs.get_mut(&key) {
            if job.journal != journal {
                job.collection_requested |= !job.discarded;
                return Ok(None);
            }
            if job.discarded {
                return Err(invalid("reasoning request was cancelled").into());
            }
            if job.fingerprint != fingerprint {
                return Err(invalid("running reasoning request identity changed").into());
            }
            return self.collect_pending_reasoning(&key);
        }
        let recorded = matches!(
            self.reasoning_status(&key)?,
            Some(InvocationStatus::Succeeded | InvocationStatus::Failed)
        );
        let resources: HashSet<_> = std::iter::once(request.capability.adapter_id.clone())
            .chain(inputs.iter().map(|input| input.source.adapter_id.clone()))
            .collect();
        let waiting = || {
            let mut endpoints: Vec<_> = resources.iter().cloned().collect();
            endpoints.sort_unstable();
            ReasoningAdmission::Waiting(endpoints)
        };
        if !recorded && self.reasoning_jobs.len() >= limit {
            self.request_reasoning_collection(|_| true);
            *admission = waiting();
            return Ok(None);
        }
        for resource in resources.iter().filter(|_| !recorded) {
            match self.ensure_adapter_available(resource) {
                Err(HostError::AdapterBusy(_)) => {
                    self.request_reasoning_collection(|job| job.resources.contains(resource));
                    *admission = waiting();
                    return Ok(None);
                }
                other => other?,
            }
        }
        let claims = if recorded {
            crate::runtime::resources::ResourceClaims::new()
        } else {
            self.reasoning_claims(&resources)?
        };
        if !recorded && let Err(error) = self.ensure_resources_available(&claims) {
            if let HostError::ResourceBusy { resource, .. } = &error {
                self.request_reasoning_collection(|job| job.claims.contains_key(resource));
                *admission = waiting();
            }
            return Err(error.into());
        }
        let endpoint = self
            .adapters
            .iter()
            .find(|adapter| adapter.config.grant.adapter_id == request.capability.adapter_id)
            .map(|adapter| Arc::clone(&adapter.endpoint))
            .ok_or_else(|| invalid("unknown reasoning adapter"))?;
        let prepared = match self
            .reasoning_service()
            .prepare_for_worker(endpoint.as_ref(), request, inputs)
            .map_err(HostError::Reasoning)?
        {
            ReasoningPreparation::Complete(result) => return Ok(Some(result)),
            ReasoningPreparation::Dispatch(prepared) => *prepared,
        };
        if recorded {
            return Err(invalid("recorded reasoning state changed during admission").into());
        }
        let invocation = prepared.invocation().clone();
        let deadline = Instant::now() + Duration::from_millis(invocation.budget.max_runtime_ms);
        let registry = self.registry.clone();
        let sources: Vec<_> = self
            .adapters
            .iter()
            .filter(|adapter| resources.contains(&adapter.config.grant.adapter_id))
            .map(|adapter| Arc::clone(&adapter.endpoint))
            .collect();
        let (send, response) = mpsc::sync_channel(1);
        let call_claimed = Arc::new(AtomicBool::new(false));
        let worker_claim = Arc::clone(&call_claimed);
        let worker = thread::Builder::new()
            .name("arcs-reasoning".into())
            .spawn(move || {
                let response = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let sources: Vec<_> = sources
                        .iter()
                        .map(|source| source.as_ref() as &dyn arcs::adapters::data::DataAdapter)
                        .collect();
                    let inputs = InputDataService::read_prepared(
                        &registry,
                        &invocation.input_data,
                        &sources,
                    )?;
                    if Instant::now() >= deadline || worker_claim.swap(true, Ordering::Relaxed) {
                        return Err(ReasoningError::AdapterCall(AdapterCallError::Timeout));
                    }
                    let result = endpoint.propose_with_data(&invocation, &inputs)?;
                    if Instant::now() > deadline {
                        return Err(ReasoningError::AdapterCall(AdapterCallError::Timeout));
                    }
                    Ok(result)
                }))
                .unwrap_or_else(|_| {
                    Err(ReasoningError::AdapterCall(AdapterCallError::Unavailable(
                        "reasoning worker panicked".into(),
                    )))
                });
                let _ = send.send(response);
            });
        match worker {
            Ok(worker) => {
                *admission = ReasoningAdmission::Started;
                self.reasoning_jobs.insert(
                    key,
                    PendingReasoning {
                        call_claimed,
                        prepared,
                        journal: journal.to_owned(),
                        collection_requested: false,
                        fingerprint,
                        resources,
                        response,
                        worker,
                        deadline,
                        discarded: false,
                        claims,
                    },
                );
                Ok(None)
            }
            Err(error) => self
                .reasoning_service()
                .finish(
                    prepared,
                    Err(ReasoningError::AdapterCall(AdapterCallError::Unavailable(
                        format!("cannot start reasoning worker: {error}"),
                    ))),
                )
                .map(Some)
                .map_err(|error| HostError::Reasoning(error).into()),
        }
    }

    /// Collect only an existing worker. This entry point never prepares or
    /// dispatches a new request, including after a host restart.
    fn collect_pending_reasoning(&mut self, key: &str) -> ReasoningPoll {
        let Some(job) = self.reasoning_jobs.get(key) else {
            return Ok(None);
        };
        let (response, aborted) = match job.response.try_recv() {
            Ok(response) => (response, false),
            Err(TryRecvError::Empty) if Instant::now() < job.deadline => return Ok(None),
            Err(TryRecvError::Empty) => (
                Err(ReasoningError::AdapterCall(AdapterCallError::Timeout)),
                true,
            ),
            Err(TryRecvError::Disconnected) => (
                Err(ReasoningError::AdapterCall(AdapterCallError::Unavailable(
                    "reasoning worker disconnected".into(),
                ))),
                false,
            ),
        };
        let called_adapter = job.call_claimed.swap(true, Ordering::Relaxed);
        if aborted {
            for adapter in &self.adapters {
                if job.resources.contains(&adapter.config.grant.adapter_id) {
                    adapter.endpoint.abort();
                }
            }
        }
        let job = self
            .reasoning_jobs
            .remove(key)
            .expect("checked running job");
        if let Err(error) = &response {
            self.quarantine_reasoning_failure(
                &job.prepared.invocation().capability.adapter_id,
                &job.resources,
                error,
            );
        }
        // An elapsed overall deadline aborts every session reserved for
        // this call; none may be reused while a late worker unwinds.
        if aborted {
            self.unavailable_adapters
                .extend(job.resources.iter().cloned());
        }
        if job.worker.is_finished() {
            let _ = job.worker.join();
        }
        self.reasoning_service()
            .finish_with_latency(job.prepared, response)
            .map(Some)
            .map_err(|(source, latency_ms)| {
                if called_adapter {
                    ReasoningPollError::AfterCall { source, latency_ms }
                } else {
                    HostError::Reasoning(source).into()
                }
            })
    }

    // A selected task really needed this slot, adapter or pool. Ask the owner
    // to settle finished calls before its next dispatch round. Pending calls
    // keep their original reservation and deadline.
    fn request_reasoning_collection(&mut self, holds_resource: impl Fn(&PendingReasoning) -> bool) {
        for job in self.reasoning_jobs.values_mut() {
            if !job.discarded && holds_resource(job) {
                job.collection_requested = true;
            }
        }
    }

    pub(crate) fn can_retry_reasoning(&self, resources: &[AdapterId], limit: usize) -> bool {
        self.reasoning_jobs.len() < limit
            && resources
                .iter()
                .all(|id| self.ensure_adapter_available(id).is_ok())
            && self
                .reasoning_claims(&resources.iter().cloned().collect())
                .is_ok_and(|claims| self.ensure_resources_available(&claims).is_ok())
    }

    pub(crate) fn collect_owned_reasoning(
        &mut self,
        journal: &Path,
        invocation: &str,
    ) -> ReasoningPoll {
        if self
            .reasoning_jobs
            .get(invocation)
            .is_some_and(|job| job.journal == journal && !job.discarded)
        {
            self.collect_pending_reasoning(invocation)
        } else {
            Ok(None)
        }
    }

    pub(in crate::runtime) fn cancel_reasoning_jobs(&mut self) -> HashSet<AdapterId> {
        let resources = self
            .reasoning_jobs
            .values()
            .flat_map(|job| job.resources.iter().cloned())
            .collect::<HashSet<_>>();
        for adapter in &self.adapters {
            if resources.contains(&adapter.config.grant.adapter_id) {
                adapter.endpoint.abort();
            }
        }
        // Workers never write Core state. Uncommitted dispatches retain their
        // unknown outcome and can only be recovered using the same invocation.
        for (_, job) in self.reasoning_jobs.drain() {
            let _ = job.worker.join();
        }
        self.unavailable_adapters.extend(resources.iter().cloned());
        resources
    }
}

impl Host {
    /// A known quarantined port rejects a new explicitly authorized recovery
    /// request locally. This records an admission failure, without contacting
    /// the old session, reading binary sources, or fabricating backend work.
    pub(crate) fn reject_quarantined_recovery(
        &mut self,
        request: ReasoningRequestV2,
        inputs: &[InputDataSelection],
    ) -> Result<ReasoningResult, HostError> {
        if request
            .constraints
            .get(arcs::reasoning::recovery::CONSTRAINT)
            .is_none()
            || !self
                .unavailable_adapters
                .contains(&request.capability.adapter_id)
        {
            return Err(invalid(
                "local recovery rejection requires a quarantined recovery endpoint",
            ));
        }
        let endpoint = self
            .adapters
            .iter()
            .find(|adapter| adapter.config.grant.adapter_id == request.capability.adapter_id)
            .map(|adapter| Arc::clone(&adapter.endpoint))
            .ok_or_else(|| invalid("unknown recovery endpoint"))?;
        match self.reasoning_service().prepare_for_worker(endpoint.as_ref(),request,inputs).map_err(HostError::Reasoning)? {
            ReasoningPreparation::Complete(result)=>Ok(result),
            ReasoningPreparation::Dispatch(prepared)=>self.reasoning_service().finish(*prepared,Err(ReasoningError::AdapterCall(AdapterCallError::Unavailable("reasoning session is quarantined; request rejected locally before backend delivery".into())))).map_err(HostError::Reasoning),
        }
    }
}
