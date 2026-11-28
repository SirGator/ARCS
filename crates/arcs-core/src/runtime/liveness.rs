//! Lebensfähigkeit einer dauerhaft laufenden Host-Instanz.
//!
//! Ein dauerhafter Host muss beweisen können, dass er noch arbeitet, ohne
//! dafür eine Modellinstanz zu halten. Der Herzschlag ist dieser Nachweis:
//! Er wird als Core-Artefakt geschrieben und trägt Epoche, Zustand und
//! Zählwerte der laufenden Tätigkeiten.
//!
//! Die Epoche trennt die Instanzen einer Hostidentität. Eine neue Instanz darf
//! die Identität erst übernehmen, wenn die vorherige Epoche nicht mehr
//! nachweislich lebt. Damit ist der Wiederanlauf nach einem Ausfall geregelt
//! und zwei lebende Instanzen derselben Identität schließen sich aus.
//!
//! Der Zustand `waiting` ist eine zugesagte Aussage: Es läuft in diesem
//! Moment keine Modellinference. Ein Herzschlag, der beides zugleich behauptet,
//! wird abgelehnt. Damit ist die Zusage aus OPS-01 überprüfbar und nicht nur
//! dokumentiert.

mod records;
#[cfg(test)]
mod tests;

use crate::core::artifact_factory::unix_seconds_from_rfc3339;
use crate::core::security::Classification;
use crate::core::{Clock, SchemaRegistry, VersionId};
use crate::store::{SqliteArtifactStore, StoreError};
use serde::{Deserialize, Serialize};

pub const SCHEMA: &str = "arcs.host_heartbeat.v1";
pub const PUBLISHER: &str = "arcs.runtime.liveness";

/// Obergrenze für die Kennung einer Hostidentität.
pub const MAX_HOST_ID_BYTES: usize = 128;

/// Voreinstellung für das Höchstalter eines Herzschlags, bis eine Instanz
/// als abwesend gilt.
pub const DEFAULT_MAX_AGE_SECONDS: u64 = 30;

/// Zustand einer Host-Instanz zum Zeitpunkt des Herzschlags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostActivity {
    /// Der Host wartet auf eine äußere Bedingung; es läuft keine Inferenz.
    Waiting,
    /// Der Host bearbeitet Tätigkeiten.
    Working,
    /// Der Host stellt den Zustand nach einem Ausfall wieder her.
    Recovering,
    /// Der Host fährt kontrolliert herunter.
    Stopping,
}

impl HostActivity {
    /// Stabile Kurzbezeichnung für Berichte und Protokolle.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Working => "working",
            Self::Recovering => "recovering",
            Self::Stopping => "stopping",
        }
    }

    /// Zustände, in denen nachweislich keine Modellinference läuft.
    pub fn is_idle(self) -> bool {
        matches!(self, Self::Waiting)
    }
}

/// Der gespeicherte Nachweis einer Host-Instanz.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostHeartbeat {
    /// Stabile Identität der Host-Instanz.
    pub host_id: String,
    /// Epoche der Instanz. Sie steigt bei jedem Wiederanlauf.
    pub epoch: u64,
    /// Fortlaufende Nummer des Herzschlags innerhalb der Epoche.
    pub sequence: u64,
    /// Zeitpunkt der Beobachtung.
    pub observed_at: String,
    /// Zustand der Instanz.
    pub activity: HostActivity,
    /// Zahl der zurzeit bearbeiteten Tätigkeiten.
    pub active_tasks: u32,
    /// Zahl der wartenden Tätigkeiten.
    pub waiting_tasks: u32,
    /// Zahl der Modellaufrufe seit dem vorigen Herzschlag.
    pub model_calls: u32,
    /// Epoche, die dieser Epoche vorausging, falls die Instanz wiederanlief.
    pub previous_epoch: Option<u64>,
    /// Wirksame Schutzstufe des gespeicherten Artefakts.
    pub classification: Classification,
    /// Version und Version-ID des gespeicherten Artefakts.
    pub version: u64,
    pub version_id: VersionId,
}

/// Ein gemeldeter Herzschlag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeartbeatRequest {
    /// Stabile Identität der Host-Instanz.
    pub host_id: String,
    /// Epoche der meldenden Instanz.
    pub epoch: u64,
    /// Fortlaufende Nummer des Herzschlags innerhalb der Epoche.
    ///
    /// Die Nummer steigt mit jedem gemeldeten Herzschlag. Sie beginnt bei
    /// eins. Nimmt eine neue Epoche die Identität über, vergibt der Core die
    /// Nummer selbst; die Meldung startet dort ohne eigene Zählung.
    pub sequence: u64,
    /// Zustand der Instanz.
    pub activity: HostActivity,
    /// Zahl der zurzeit bearbeiteten Tätigkeiten.
    pub active_tasks: u32,
    /// Zahl der wartenden Tätigkeiten.
    pub waiting_tasks: u32,
    /// Zahl der Modellaufrufe seit dem vorigen Herzschlag.
    pub model_calls: u32,
}

/// Lebenszeichen einer Host-Instanz.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Liveness {
    /// Der letzte Herzschlag ist jung genug.
    Alive,
    /// Der letzte Herzschlag ist zu alt; die Instanz gilt als abwesend.
    Stale,
    /// Für diese Identität wurde noch kein Herzschlag geschrieben.
    Unknown,
}

impl Liveness {
    /// Stabile Kurzbezeichnung für Berichte.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Alive => "alive",
            Self::Stale => "stale",
            Self::Unknown => "unknown",
        }
    }
}

/// Beurteilung des Zustands einer Host-Instanz.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostStatus {
    /// Stabile Identität der Host-Instanz.
    pub host_id: String,
    /// Lebenszeichen der Instanz.
    pub liveness: Liveness,
    /// Zuletzt gemeldeter Zustand.
    pub activity: Option<HostActivity>,
    /// Zuletzt gemeldete Epoche.
    pub epoch: Option<u64>,
    /// Zuletzt gemeldete Nummer des Herzschlags.
    pub sequence: Option<u64>,
    /// Zeitpunkt der letzten Beobachtung.
    pub last_seen: Option<String>,
    /// Alter des letzten Herzschlags in Sekunden.
    pub age_seconds: Option<u64>,
    /// Zahl der zuletzt bearbeiteten Tätigkeiten.
    pub active_tasks: u32,
    /// Zahl der zuletzt wartenden Tätigkeiten.
    pub waiting_tasks: u32,
    /// Zahl der zuletzt gemeldeten Modellaufrufe.
    pub model_calls: u32,
}

/// Fehler der Lebensfähigkeitsgrenze.
#[derive(Debug)]
pub enum LivenessError {
    /// Der Store hat die Änderung nicht angenommen.
    Store(StoreError),
    /// Die Anfrage ist strukturell unzulässig.
    Invalid(String),
    /// Eine ältere Instanz versucht zu schreiben; ihre Epoche ist abgelöst.
    Superseded { current_epoch: u64 },
    /// Ein Herzschlag wurde in veralteter Reihenfolge gemeldet.
    OutOfOrder { current_sequence: u64 },
    /// Dieselbe Nummer wurde mit abweichendem Inhalt wiederverwendet.
    SequenceConflict { sequence: u64 },
    /// Der gemeldete Zustand widerspricht den gemeldeten Zählwerten.
    ActivityMismatch {
        activity: HostActivity,
        active_tasks: u32,
        model_calls: u32,
    },
}

impl From<StoreError> for LivenessError {
    fn from(value: StoreError) -> Self {
        LivenessError::Store(value)
    }
}

fn invalid(message: impl Into<String>) -> LivenessError {
    LivenessError::Invalid(message.into())
}

/// Dienst für die Lebensfähigkeit dauerhaft laufender Host-Instanzen.
///
/// Der Dienst kennt keine Fachlogik. Er verwaltet Epochen, Reihenfolge und die
/// Konsistenz zwischen gemeldetem Zustand und gemeldeten Zählwerten.
pub struct LivenessService<'a> {
    store: &'a SqliteArtifactStore,
    schemas: &'a SchemaRegistry,
    clock: &'a dyn Clock,
    max_age_seconds: u64,
}

impl<'a> LivenessService<'a> {
    /// Erzeugt den Dienst mit der voreingestellten Höchstaltergrenze.
    pub fn new(
        store: &'a SqliteArtifactStore,
        schemas: &'a SchemaRegistry,
        clock: &'a dyn Clock,
    ) -> Self {
        Self {
            store,
            schemas,
            clock,
            max_age_seconds: DEFAULT_MAX_AGE_SECONDS,
        }
    }

    /// Setzt die Höchstaltergrenze, bis zu der eine Instanz als abwesend gilt.
    pub fn with_max_age_seconds(mut self, max_age_seconds: u64) -> Self {
        self.max_age_seconds = max_age_seconds;
        self
    }

    /// Höchstaltergrenze des Dienstes.
    pub fn max_age_seconds(&self) -> u64 {
        self.max_age_seconds
    }

    /// Ermittelt die Epoche, mit der eine Instanz ihre Arbeit aufnimmt.
    ///
    /// Existiert kein Herzschlag, beginnt die Instanz mit Epoche eins. Sonst
    /// ist die Epoche nur dann übernehmbar, wenn die vorherige Instanz nicht
    /// steigt um eins: Die Epoche kennzeichnet die Verkörperung einer
    /// Hostidentität. Die Übernahme ist damit nach einem Ausfall möglich,
    /// ohne auf das Alter eines Herzschlags zu warten.
    ///
    /// Der Schutz gegen überholte Instanzen läuft in der Gegenrichtung: Eine
    /// Instanz mit kleinerer Epoche wird abgewiesen. Der gegenseitige
    /// Ausschluss überlappender ausschließlicher Arbeiten bleibt bei den
    /// Aufgaben-Leases.
    pub fn open_epoch(&self, host_id: &str) -> Result<u64, LivenessError> {
        check_host_id(host_id)?;
        let Some(current) = self.current(host_id)? else {
            return Ok(1);
        };
        Ok(current.epoch.saturating_add(1))
    }

    /// Schreibt einen Herzschlag.
    ///
    /// Der Aufruf ist gegenüber einer wiederholten Meldung mit identischem
    /// Inhalt idempotent: Es entsteht kein zweites Artefakt. Eine ältere
    /// Instanz wird abgelehnt, eine neuere Instanz nur, wenn die vorherige
    /// Epoche nicht mehr lebt.
    pub fn beat(&self, request: &HeartbeatRequest) -> Result<HostHeartbeat, LivenessError> {
        check_host_id(&request.host_id)?;
        if request.epoch == 0 {
            return Err(invalid("epoch must be at least 1"));
        }
        if request.sequence == 0 {
            return Err(invalid("sequence must be at least 1"));
        }
        if request.activity.is_idle() && (request.active_tasks > 0 || request.model_calls > 0) {
            return Err(LivenessError::ActivityMismatch {
                activity: request.activity,
                active_tasks: request.active_tasks,
                model_calls: request.model_calls,
            });
        }
        let current = self.current(&request.host_id)?;
        let (sequence, previous_epoch, version) = match &current {
            None => (request.sequence, None, 1),
            Some(current) => {
                if request.epoch < current.epoch {
                    return Err(LivenessError::Superseded {
                        current_epoch: current.epoch,
                    });
                }
                if request.epoch > current.epoch {
                    (
                        current.sequence.saturating_add(1),
                        Some(current.epoch),
                        current.version.saturating_add(1),
                    )
                } else if request.sequence == 0 {
                    return Err(invalid("sequence must be at least 1"));
                } else if request.sequence < current.sequence {
                    return Err(LivenessError::OutOfOrder {
                        current_sequence: current.sequence,
                    });
                } else if request.sequence == current.sequence {
                    if same_report(current, request) {
                        return Ok(current.clone());
                    }
                    return Err(LivenessError::SequenceConflict {
                        sequence: request.sequence,
                    });
                } else {
                    (
                        request.sequence,
                        current.previous_epoch,
                        current.version.saturating_add(1),
                    )
                }
            }
        };
        let payload = records::HeartbeatPayload {
            host_id: request.host_id.clone(),
            epoch: request.epoch,
            sequence,
            observed_at: self.clock.now_rfc3339(),
            activity: request.activity,
            active_tasks: request.active_tasks,
            waiting_tasks: request.waiting_tasks,
            model_calls: request.model_calls,
            previous_epoch,
        };
        let artifact = records::make(
            &payload,
            version,
            current.as_ref().map(|heartbeat| &heartbeat.version_id),
            Classification::DEFAULT,
            self.clock,
            self.schemas,
        )?;
        let stored = self
            .store
            .append_current_resolved(&artifact, self.schemas)?;
        records::parse(&stored)
    }

    /// Liest den aktuellen Herzschlag einer Host-Instanz.
    pub fn current(&self, host_id: &str) -> Result<Option<HostHeartbeat>, LivenessError> {
        check_host_id(host_id)?;
        let Some(artifact) = self.store.current(
            &records::subject(host_id),
            &crate::core::SchemaId(SCHEMA.into()),
        )?
        else {
            return Ok(None);
        };
        Ok(Some(records::parse(&artifact)?))
    }

    /// Liest die vollständige Historie der Herzschläge einer Host-Instanz.
    pub fn history(&self, host_id: &str) -> Result<Vec<HostHeartbeat>, LivenessError> {
        check_host_id(host_id)?;
        let artifacts = self.store.history(
            &records::subject(host_id),
            &crate::core::SchemaId(SCHEMA.into()),
        )?;
        artifacts.iter().map(records::parse).collect()
    }

    /// Beurteilt den Zustand einer Host-Instanz zu einem gegebenen Zeitpunkt.
    ///
    /// Der Zeitpunkt wird übergeben, damit die Beurteilung prüfbar und nicht
    /// von einer verdeckten Uhr abhängig ist.
    pub fn status(
        &self,
        host_id: &str,
        now: &str,
        max_age_seconds: u64,
    ) -> Result<HostStatus, LivenessError> {
        let Some(heartbeat) = self.current(host_id)? else {
            return Ok(HostStatus {
                host_id: host_id.to_owned(),
                liveness: Liveness::Unknown,
                activity: None,
                epoch: None,
                sequence: None,
                last_seen: None,
                age_seconds: None,
                active_tasks: 0,
                waiting_tasks: 0,
                model_calls: 0,
            });
        };
        let age = self.age_seconds(&heartbeat.observed_at, now);
        let liveness = match age {
            Some(age) if age <= max_age_seconds => Liveness::Alive,
            Some(_) => Liveness::Stale,
            None => Liveness::Stale,
        };
        Ok(HostStatus {
            host_id: heartbeat.host_id,
            liveness,
            activity: Some(heartbeat.activity),
            epoch: Some(heartbeat.epoch),
            sequence: Some(heartbeat.sequence),
            last_seen: Some(heartbeat.observed_at),
            age_seconds: age,
            active_tasks: heartbeat.active_tasks,
            waiting_tasks: heartbeat.waiting_tasks,
            model_calls: heartbeat.model_calls,
        })
    }

    /// Alter eines Zeitstempels gegenüber einem Referenzzeitpunkt.
    ///
    /// Ein Zeitstempel in der Zukunft gilt als gerade eben; eine nicht
    /// lesbare Angabe wird nicht geschätzt, sondern als unbekannt behandelt.
    fn age_seconds(&self, observed_at: &str, now: &str) -> Option<u64> {
        let observed = unix_seconds_from_rfc3339(observed_at)?;
        let reference = unix_seconds_from_rfc3339(now)?;
        Some(reference.saturating_sub(observed))
    }
}

/// Prüft, ob ein gemeldeter Herzschlag denselben Stand beschreibt.
fn same_report(current: &HostHeartbeat, request: &HeartbeatRequest) -> bool {
    current.activity == request.activity
        && current.active_tasks == request.active_tasks
        && current.waiting_tasks == request.waiting_tasks
        && current.model_calls == request.model_calls
}

/// Prüft die Kennung einer Host-Instanz.
fn check_host_id(host_id: &str) -> Result<(), LivenessError> {
    let trimmed = host_id.trim();
    if trimmed.is_empty() {
        return Err(invalid("host_id must not be empty"));
    }
    if host_id.len() > MAX_HOST_ID_BYTES {
        return Err(invalid("host_id exceeds the maximum length"));
    }
    if !host_id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
    {
        return Err(invalid("host_id contains unsupported characters"));
    }
    Ok(())
}
