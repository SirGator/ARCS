//! Erzeugung und Lesen der gespeicherten Herzschläge.

use super::*;
use crate::core::security::{Classification, SecurityProfile};
use crate::core::{
    Actor, ActorType, Artifact, ArtifactId, Provenance, SchemaId, Source, SourceKind, SubjectId,
    Trust, TrustLevel, validate_artifact,
};

/// Fachliches Subject einer Host-Instanz; zugleich der Current-State-Schlüssel.
pub(super) fn subject(host_id: &str) -> SubjectId {
    SubjectId(format!("host-heartbeat:{host_id}"))
}

/// Stream, in dem alle Herzschläge einer Instanz liegen.
pub(super) fn stream_key(host_id: &str) -> String {
    format!("host-heartbeat:{host_id}")
}

/// Gespeicherter Payload eines Herzschlags.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HeartbeatPayload {
    pub host_id: String,
    pub epoch: u64,
    pub sequence: u64,
    pub observed_at: String,
    pub activity: HostActivity,
    pub active_tasks: u32,
    pub waiting_tasks: u32,
    pub model_calls: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_epoch: Option<u64>,
}

/// Liest einen Herzschlag aus einem gespeicherten Artefakt.
///
/// Der Abgleich von Schema, Erzeuger, Identität und Subject schützt vor
/// fremden oder umgebauten Artefakten, die denselben Vertrag tragen.
pub(super) fn parse(artifact: &Artifact) -> Result<HostHeartbeat, LivenessError> {
    if artifact.schema_id.0 != SCHEMA
        || artifact.created_by.actor_type != ActorType::System
        || artifact.created_by.id != PUBLISHER
        || artifact.source.kind != SourceKind::Internal
    {
        return Err(invalid("untrusted host heartbeat"));
    }
    let payload: HeartbeatPayload =
        serde_json::from_value(artifact.payload.clone()).map_err(|e| invalid(e.to_string()))?;
    let id = artifact_id(&payload.host_id);
    if artifact.artifact_id.0 != id
        || artifact.version_id.0 != format!("{id}:v{}", artifact.version)
        || artifact.subject.as_ref() != Some(&subject(&payload.host_id))
    {
        return Err(invalid("host heartbeat identity changed"));
    }
    Ok(HostHeartbeat {
        host_id: payload.host_id,
        epoch: payload.epoch,
        sequence: payload.sequence,
        observed_at: payload.observed_at,
        activity: payload.activity,
        active_tasks: payload.active_tasks,
        waiting_tasks: payload.waiting_tasks,
        model_calls: payload.model_calls,
        previous_epoch: payload.previous_epoch,
        version: artifact.version,
        version_id: artifact.version_id.clone(),
        classification: artifact.security.effective(),
    })
}

/// Erzeugt die nächste Version eines Herzschlags.
pub(super) fn make(
    payload: &HeartbeatPayload,
    version: u64,
    previous: Option<&VersionId>,
    classification: Classification,
    clock: &dyn Clock,
    schemas: &SchemaRegistry,
) -> Result<Artifact, LivenessError> {
    let schema = schemas
        .get(&SchemaId(SCHEMA.into()))
        .ok_or_else(|| invalid("missing host heartbeat schema"))?;
    let id = artifact_id(&payload.host_id);
    let mut parents = Vec::new();
    if let Some(previous) = previous {
        parents.push(previous.0.clone());
    }
    let artifact = Artifact {
        artifact_id: ArtifactId(id.clone()),
        version_id: VersionId(format!("{id}:v{version}")),
        version,
        artifact_type: schema.artifact_type.clone(),
        schema_id: schema.id.clone(),
        schema_version: schema.version,
        created_at: clock.now_rfc3339(),
        created_by: Actor {
            actor_type: ActorType::System,
            id: PUBLISHER.into(),
        },
        source: Source {
            kind: SourceKind::Internal,
            reference: payload.host_id.clone(),
        },
        trust: Trust {
            level: TrustLevel::High,
            source_class: crate::core::SourceClass::System,
        },
        stream_key: stream_key(&payload.host_id),
        subject: Some(subject(&payload.host_id)),
        tags: vec![],
        payload: serde_json::to_value(payload).map_err(|e| invalid(e.to_string()))?,
        provenance: Some(Provenance {
            parents,
            rules_applied: vec!["runtime.liveness".into()],
            models_used: vec![],
            transform: Some("runtime.liveness".into()),
        }),
        security: SecurityProfile::declared(classification),
    };
    validate_artifact(&artifact, schemas)
        .map_err(|e| invalid(format!("invalid host heartbeat artifact: {e:?}")))?;
    Ok(artifact)
}

/// Deterministische Identität der Herzschläge einer Host-Instanz.
fn artifact_id(host_id: &str) -> String {
    format!("host-heartbeat:{host_id}")
}
