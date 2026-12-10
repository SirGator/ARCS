//! Autorisierte Sicht auf den Arbeitszustand der Instanz.
//!
//! Die Sicht beantwortet die Frage, die persönliche Assistenz und
//! betriebliche Überwachung gemeinsam stellt: Was arbeitet gerade, was ist
//! belegt, was wartet, was ist blockiert und welche Entscheidung steht aus?
//!
//! Die Antwort kommt aus demselben Core und aus denselben Arbeitskontexten,
//! die die Tätigkeiten selbst führen. Es gibt keinen zweiten Bestand, keine
//! zweite Wahrheit und keinen zweiten Core. Der Befehl liest nur; er startet
//! und beendet nichts.
//!
//! Die Freigabe folgt den Regeln des Core: Authority, Schutzstufe und
//! Zweck. Was der Fragende nicht sehen darf, erscheint nicht — auch nicht
//! als Platzhalter, als Zähler oder als Grund.

use std::path::Path;

use crate::config::PreparedConfig;
use arcs::core::{Classification, SchemaRegistry};
use arcs::runtime::release::{InformationRelease, ReleaseAuthority, ReleaseQuery, ReleaseService};
use arcs::runtime::work_context::AuthorityScope;
use arcs::store::SqliteArtifactStore;
use serde::{Deserialize, Serialize};

use crate::{Host, HostError};

/// Die Anfrage nach einer autorisierten Sicht.
///
/// Die Anfrage kommt aus der vertrauenswürdigen Anwendung. Sie nennt, wer
/// fragt und wofür; der Core entscheidet, was daraus folgt.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StatusCommand {
    /// Wer fragt.
    pub requester: String,
    /// Die Rolle des Fragenden.
    ///
    /// Die Rolle entscheidet über den Umfang der Sicht: Ein Fragender sieht
    /// die Tätigkeiten derselben Rolle. Eine ausdrückliche Berechtigung
    /// erweitert den Umfang über die Rolle hinaus.
    pub role_id: String,
    /// Fähigkeiten des Fragenden.
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Berechtigungen des Fragenden.
    #[serde(default)]
    pub permissions: Vec<String>,
    /// Höchste Schutzstufe, die offengelegt werden darf.
    pub max_classification: Classification,
    /// Der Zweck der Anfrage.
    pub purpose: String,
    /// Optionale Eingrenzung auf eine Runtime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_id: Option<String>,
    /// Höchstzahl der freigegebenen Einträge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

/// Der Bericht einer autorisierten Sicht.
#[derive(Debug, Clone, Serialize)]
pub struct StatusReport {
    /// Beleg der Freigabe im Core.
    pub receipt_version_id: String,
    /// Wer gefragt hat.
    pub requester: String,
    /// Zweck der Anfrage.
    pub purpose: String,
    /// Angewandte Obergrenze der Schutzstufe.
    pub max_classification: Classification,
    /// Die freigegebenen Arbeitsstände.
    pub entries: Vec<arcs::runtime::release::ReleasedEntry>,
    /// Die freigegebenen Verbrauchsmessungen.
    pub estimates: Vec<arcs::runtime::release::ReleasedEstimate>,
}

impl From<InformationRelease> for StatusReport {
    fn from(release: InformationRelease) -> Self {
        Self {
            receipt_version_id: release.receipt_version_id.0,
            requester: release.requester,
            purpose: release.purpose,
            max_classification: release.max_classification,
            entries: release.entries,
            estimates: release.estimates,
        }
    }
}

impl StatusCommand {
    /// Fragt den konfigurierten Core ab. Auch bei laufendem Host genügt eine
    /// eigene Store-Verbindung für die Sicht und ihren Freigabebeleg.
    pub fn apply_to_config(self, path: &Path) -> Result<StatusReport, HostError> {
        let config = PreparedConfig::load(path)?;
        let store = config.open_store()?;
        store
            .bind_schemas(&config.schemas)
            .map_err(HostError::Store)?;
        self.release(&config.schemas, &store)
    }

    /// Beantwortet die Anfrage aus dem Core.
    ///
    /// Der Aufruf schreibt einen Beleg: Auch eine Sicht ohne Inhalt ist ein
    /// nachvollziehbarer Vorgang.
    pub fn apply(self, host: &Host) -> Result<StatusReport, HostError> {
        self.release(host.schemas(), host.store())
    }

    fn release(
        self,
        schemas: &SchemaRegistry,
        store: &SqliteArtifactStore,
    ) -> Result<StatusReport, HostError> {
        let query = ReleaseQuery {
            authority: ReleaseAuthority {
                requester: self.requester,
                scope: AuthorityScope {
                    role_id: self.role_id,
                    capabilities: self.capabilities,
                    permissions: self.permissions,
                },
                max_classification: self.max_classification,
            },
            purpose: self.purpose,
            runtime_id: self.runtime_id,
            limit: self.limit.unwrap_or(64),
        };
        let release = ReleaseService::new(schemas, store, &arcs::core::SystemClock)
            .release(&query)
            .map_err(status_error)?;
        Ok(StatusReport::from(release))
    }
}

/// Überführt einen Fehler des Core in einen Fehler des Hosts.
fn status_error(error: arcs::runtime::release::ReleaseError) -> HostError {
    match error {
        arcs::runtime::release::ReleaseError::Invalid(message) => {
            crate::task_runtime::config::invalid(message)
        }
        arcs::runtime::release::ReleaseError::Store(source) => HostError::Store(source),
        arcs::runtime::release::ReleaseError::Context(source) => HostError::WorkContext(source),
        arcs::runtime::release::ReleaseError::MissingSchema => {
            crate::task_runtime::config::invalid("the release receipt schema is missing")
        }
    }
}
