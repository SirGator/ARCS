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
use arcs::reasoning::general::ReportedUsage;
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
        usage: ReportedUsage,
    ) -> Result<(), HostError> {
        self.liveness.note_model_call();
        let mut sample = ResourceSample::new(self.task_scope(sequence));
        sample.model_calls = 1;
        sample.operations = 1;
        sample.context_tokens = usage.output_tokens.unwrap_or(0);
        sample.wall_clock_ms = usage.latency_ms.unwrap_or(0);
        sample.reported_by = Some("arcs.adapter-host".into());
        self.record_resource_sample(host, sample)
    }

    /// Meldet einen Modellaufruf, der ohne Ergebnis endete.
    ///
    /// Ein fehlgeschlagener Aufruf hat dennoch Ressourcen gebunden. Seine
    /// Token und Laufzeit sind nicht belegt; deshalb werden sie nicht
    /// behauptet.
    pub(super) fn record_failed_reasoning(
        &self,
        host: &Host,
        sequence: u64,
    ) -> Result<(), HostError> {
        self.liveness.note_model_call();
        let mut sample = ResourceSample::new(self.task_scope(sequence));
        sample.model_calls = 1;
        sample.reported_by = Some("arcs.adapter-host".into());
        self.record_resource_sample(host, sample)
    }

    /// Schreibt eine Probe in den Geltungsbereich der Tätigkeit und in den
    /// gemeinsam genutzten Dienst.
    fn record_resource_sample(&self, host: &Host, sample: ResourceSample) -> Result<(), HostError> {
        let meter = self.resource_meter(host);
        meter.record(&sample).map_err(HostError::Resource)?;
        let mut service = sample;
        service.scope = self.service_scope();
        meter.record(&service).map_err(HostError::Resource)?;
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
