//! Messung des Ressourcenverbrauchs der Aufgabenruntime.
//!
//! Die Runtime startet für eine Tätigkeit keine eigene Instanz. Sie misst
//! deshalb den Verbrauch im gemeinsamen Core: einmal je Tätigkeit und einmal
//! für den gemeinsam genutzten Dienst. Die Messung selbst liegt im Core; der
//! Host meldet nur, was er beobachtet hat.
//!
//! Die Meldung ist additiv. Jeder abgeschlossene Modellaufruf meldet seinen
//! Zuwachs, sodass ein Neustart den Stand fortschreibt, ohne ihn zu verlieren.

use arcs::core::SystemClock;
use arcs::reasoning::general::ReasoningResult;
use arcs::runtime::resources::{ResourceMeter, ResourceSample, ResourceScope, ResourceUsage};
use serde::Serialize;

use super::{HostError, TaskRuntime};
use crate::Host;

/// Gemeinsame Uhr der Verbrauchsmessung. Der Core braucht keine eigene
/// Zeitquelle je Tätigkeit.
static CLOCK: SystemClock = SystemClock;

/// Sichtbarer Verbrauch eines Geltungsbereichs.
///
/// Der Bericht nennt nur Zählwerte. Er enthält keine Nutzdaten und verrät
/// nichts über den Inhalt der bearbeiteten Aufgaben.
#[derive(Debug, Clone, Serialize)]
pub struct ResourceReport {
    pub kind: String,
    pub id: String,
    pub model_calls: u64,
    pub context_tokens: u64,
    pub wall_clock_ms: u64,
    pub operations: u64,
    pub cost_micros: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peak_ram_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peak_vram_bytes: Option<u64>,
    pub samples: u64,
}

impl ResourceReport {
    /// Erzeugt den Bericht aus einem gespeicherten Stand.
    fn from_usage(usage: &ResourceUsage) -> Self {
        Self {
            kind: usage.scope.kind.as_str().to_owned(),
            id: usage.scope.id.clone(),
            model_calls: usage.model_calls,
            context_tokens: usage.context_tokens,
            wall_clock_ms: usage.wall_clock_ms,
            operations: usage.operations,
            cost_micros: usage.cost_micros,
            peak_ram_bytes: usage.peak_ram_bytes,
            peak_vram_bytes: usage.peak_vram_bytes,
            samples: usage.samples,
        }
    }
}

impl TaskRuntime {
    /// Erzeugt den Messdienst des Core.
    pub(super) fn resource_meter<'a>(&self, host: &'a Host) -> ResourceMeter<'a> {
        ResourceMeter::new(host.store(), host.schemas(), &CLOCK)
    }

    /// Geltungsbereich einer Tätigkeit.
    fn task_scope(&self, sequence: u64) -> ResourceScope {
        ResourceScope::runtime_task(&self.config.runtime_id, sequence)
    }

    /// Geltungsbereich des gemeinsam genutzten Dienstes dieser Installation.
    ///
    /// Die Kennung bindet den Zähler an die Runtime. Zwei Installationen
    /// teilen sich damit keinen Verbrauchszähler.
    fn service_scope(&self) -> ResourceScope {
        ResourceScope::service(&self.config.runtime_id)
    }

    /// Meldet den Verbrauch eines abgeschlossenen Modellaufrufs.
    ///
    /// Der Aufruf zählt als ein Modellaufruf und als eine Operation. Token und
    /// Laufzeit kommen aus der Messung des Core; fehlen sie, bleiben sie leer,
    /// statt geschätzt zu werden.
    pub(super) fn record_reasoning_usage(
        &self,
        host: &Host,
        sequence: u64,
        request_id: &str,
        result: &ReasoningResult,
    ) -> Result<(), HostError> {
        let mut usage = result.usage;
        if usage.dispatched {
            self.liveness.note_model_call();
            let mut sample = ResourceSample::new(self.task_scope(sequence));
            sample.model_calls = 1;
            sample.operations = 1;
            sample.context_tokens = usage.output_tokens.unwrap_or(0);
            sample.wall_clock_ms = usage.latency_ms.unwrap_or(0);
            sample.reported_by = Some("arcs.adapter-host".into());
            self.record_resource_sample(host, &sample)?;
        }
        if self.has_task_budgets {
            if !usage.dispatched && self.journal.task_has_time_charge(request_id)? {
                usage.latency_ms = arcs::reasoning::attempts::completion_latency(
                    host.store(),
                    host.schemas(),
                    &CLOCK,
                    &result.result_version_id,
                )
                .map_err(HostError::Reasoning)?;
            }
            self.journal.settle_task_budget(request_id, usage)?;
        }
        Ok(())
    }

    /// Meldet einen Modellaufruf, der ohne Ergebnis endete.
    ///
    /// Die Laufzeit stammt aus derselben Messung wie der Versuchsbeleg.
    /// Ohne validierte Antwort bleiben die Ausgabetoken unbekannt.
    pub(super) fn record_failed_reasoning(
        &self,
        host: &Host,
        sequence: u64,
        latency_ms: Option<u64>,
    ) -> Result<(), HostError> {
        self.liveness.note_model_call();
        let mut sample = ResourceSample::new(self.task_scope(sequence));
        sample.model_calls = 1;
        sample.wall_clock_ms = latency_ms.unwrap_or(0);
        sample.reported_by = Some("arcs.adapter-host".into());
        self.record_resource_sample(host, &sample)
    }

    /// Schreibt eine Probe in den Geltungsbereich der Tätigkeit und in den
    /// gemeinsam genutzten Dienst.
    fn record_resource_sample(
        &self,
        host: &Host,
        sample: &ResourceSample,
    ) -> Result<(), HostError> {
        self.resource_meter(host)
            .record_task_and_service(sample, &self.service_scope())
            .map_err(HostError::Resource)?;
        Ok(())
    }

    /// Liefert den Verbrauch je Tätigkeit und für den gemeinsam genutzten
    /// Dienst.
    ///
    /// Die Liste folgt der Commit-Reihenfolge der Aufgaben und ist begrenzt.
    /// Sie enthält nur Zählwerte.
    pub fn resource_usages(&self, host: &Host) -> Result<Vec<ResourceReport>, HostError> {
        let meter = self.resource_meter(host);
        let mut reports = Vec::new();
        for sequence in self.journal.recent_task_sequences(50)? {
            let scope = self.task_scope(sequence);
            if let Some(usage) = meter.usage(&scope).map_err(HostError::Resource)? {
                reports.push(ResourceReport::from_usage(&usage));
            }
        }
        let service = self.service_scope();
        if let Some(usage) = meter.usage(&service).map_err(HostError::Resource)? {
            reports.push(ResourceReport::from_usage(&usage));
        }
        Ok(reports)
    }
}
