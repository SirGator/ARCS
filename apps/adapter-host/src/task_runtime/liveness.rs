//! Nachweis der Lebensfähigkeit der laufenden Host-Instanz.
//!
//! Ein dauerhaft laufender Host muss erkennbar sein, auch wenn er nichts
//! zu tun hat. Der Herzschlag ist dieser Nachweis: Er entsteht im Core, ist
//! damit Teil des Artefaktnetzes und kann von Operatoren geprüft werden.
//!
//! Der Herzschlag trägt die Epoche der Instanz. Jede neue Verkörperung der
//! Hostidentität übernimmt eine höhere Epoche und sperrt damit die ältere
//! aus. Die Sperre wirkt gegen überholte Instanzen; der gegenseitige
//! Ausschluss überlappender ausschließlicher Arbeiten bleibt bei den
//! Aufgaben-Leases.
//!
//! Der Zustand `waiting` ist eine zugesagte Aussage: Im gemeldeten Zeitraum
//! lief keine Modellinference. Der Core weist widersprüchliche Meldungen
//! zurück; die Zusage aus OPS-01 ist damit überprüfbar.

use std::cell::Cell;
use std::time::{Duration, Instant};

use arcs::core::{Clock, SystemClock};
use arcs::runtime::liveness::{HeartbeatRequest, HostActivity, LivenessService};
use serde::Serialize;

use super::{HostError, TaskRuntime};
use crate::Host;

/// Gemeinsame Uhr der Lebensfähigkeitsmeldung.
static CLOCK: SystemClock = SystemClock;

/// Voreinstellung des Abstands zweier Herzschläge.
pub const DEFAULT_HEARTBEAT_INTERVAL_MS: u64 = 30_000;
/// Voreinstellung des Alters, bis zu dem eine Instanz als abwesend gilt.
pub const DEFAULT_HEARTBEAT_MAX_AGE_MS: u64 = 90_000;

/// Sichtbarer Zustand der Host-Instanz.
///
/// Der Bericht nennt nur Zustand und Zählwerte. Er enthält keine Nutzdaten
/// und verrät nichts über den Inhalt der bearbeiteten Aufgaben.
#[derive(Debug, Clone, Serialize)]
pub struct LivenessReport {
    pub host_id: String,
    pub epoch: u64,
    pub sequence: u64,
    pub activity: String,
    pub liveness: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub age_seconds: Option<u64>,
    pub active_tasks: u32,
    pub waiting_tasks: u32,
    pub model_calls: u32,
}

/// Meldung der Lebensfähigkeit einer Host-Instanz.
///
/// Die Meldung zählt die Tätigkeiten und Modellaufrufe des letzten Zeitraums.
pub(super) struct LivenessReporter {
    host_id: String,
    epoch: u64,
    sequence: u64,
    interval: Duration,
    max_age_seconds: u64,
    last_beat: Instant,
    activity: HostActivity,
    tasks: Cell<u32>,
    model_calls: Cell<u32>,
}

impl LivenessReporter {
    /// Nimmt die Identität der Host-Instanz auf.
    ///
    /// Die Epoche wird aus dem Core gelesen und erhöht. Ein Neustart nach
    /// einem Ausfall beginnt damit in einer neuen Epoche, ohne dass der alte
    /// Stand überschrieben wird.
    pub(super) fn open(
        host: &Host,
        host_id: &str,
        interval_ms: u64,
        max_age_ms: u64,
    ) -> Result<Self, HostError> {
        let epoch = service(host)
            .open_epoch(host_id)
            .map_err(HostError::Liveness)?;
        Ok(Self {
            host_id: host_id.to_owned(),
            epoch,
            sequence: 0,
            interval: Duration::from_millis(interval_ms.max(1)),
            max_age_seconds: (max_age_ms / 1_000).max(1),
            last_beat: Instant::now(),
            activity: HostActivity::Waiting,
            tasks: Cell::new(0),
            model_calls: Cell::new(0),
        })
    }

    /// Zählt eine bearbeitete Tätigkeit des laufenden Zeitraums.
    pub(super) fn note_task(&self) {
        self.tasks.set(self.tasks.get().saturating_add(1));
    }

    /// Zählt einen Modellaufruf des laufenden Zeitraums.
    pub(super) fn note_model_call(&self) {
        self.model_calls
            .set(self.model_calls.get().saturating_add(1));
    }

    /// Schreibt den Herzschlag, wenn die Frist abgelaufen ist oder der
    /// Zustand der Instanz sich geändert hat.
    ///
    /// Ein Zustandswechsel wird sofort gemeldet. Das hält den Nachweis auch
    /// dann aktuell, wenn die Instanz zwischen zwei Meldungen arbeitet.
    pub(super) fn beat(&mut self, host: &Host, waiting_tasks: u32) -> Result<bool, HostError> {
        let activity = self.activity();
        let due = self.last_beat.elapsed() >= self.interval;
        if !due && activity == self.activity {
            return Ok(false);
        }
        self.write(host, activity, waiting_tasks)?;
        Ok(true)
    }

    /// Meldet die kontrollierte Beendigung der Instanz.
    ///
    /// Der letzte Herzschlag trägt den Zustand `stopping`. Er belegt, dass
    /// die Instanz geordnet endete und kein Wiederanlauf auf sie wartet.
    pub(super) fn stop(&mut self, host: &Host) -> Result<(), HostError> {
        self.write(host, HostActivity::Stopping, 0)
    }

    /// Berichtet den gespeicherten Zustand der Instanz.
    pub(super) fn report(&self, host: &Host) -> Result<LivenessReport, HostError> {
        let now = CLOCK.now_rfc3339();
        let status = service(host)
            .status(&self.host_id, &now, self.max_age_seconds)
            .map_err(HostError::Liveness)?;
        Ok(LivenessReport {
            host_id: status.host_id,
            epoch: status.epoch.unwrap_or(self.epoch),
            sequence: status.sequence.unwrap_or(self.sequence),
            activity: status
                .activity
                .map(|activity| activity.as_str().to_owned())
                .unwrap_or_else(|| self.activity.as_str().to_owned()),
            liveness: status.liveness.as_str().to_owned(),
            last_seen: status.last_seen,
            age_seconds: status.age_seconds,
            active_tasks: status.active_tasks,
            waiting_tasks: status.waiting_tasks,
            model_calls: status.model_calls,
        })
    }

    /// Zustand der Instanz im laufenden Zeitraum.
    fn activity(&self) -> HostActivity {
        if self.tasks.get() == 0 && self.model_calls.get() == 0 {
            HostActivity::Waiting
        } else {
            HostActivity::Working
        }
    }

    /// Schreibt einen Herzschlag in den Core.
    fn write(
        &mut self,
        host: &Host,
        activity: HostActivity,
        waiting_tasks: u32,
    ) -> Result<(), HostError> {
        let request = HeartbeatRequest {
            host_id: self.host_id.clone(),
            epoch: self.epoch,
            sequence: self.sequence.saturating_add(1),
            activity,
            active_tasks: self.tasks.get(),
            waiting_tasks,
            model_calls: self.model_calls.get(),
        };
        let heartbeat = service(host).beat(&request).map_err(HostError::Liveness)?;
        self.sequence = heartbeat.sequence;
        self.activity = activity;
        self.last_beat = Instant::now();
        self.tasks.set(0);
        self.model_calls.set(0);
        Ok(())
    }
}

/// Erzeugt den Dienst der Lebensfähigkeit aus dem Core der Instanz.
fn service(host: &Host) -> LivenessService<'_> {
    LivenessService::new(host.store(), host.schemas(), &CLOCK)
}

impl TaskRuntime {
    /// Meldet den Zustand der Host-Instanz.
    pub fn liveness_report(&self, host: &Host) -> Result<LivenessReport, HostError> {
        self.liveness.report(host)
    }
}
