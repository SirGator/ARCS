//! Erzeugung und Lesen der gespeicherten Prozessartefakte.

use super::*;
use serde::{Deserialize, Serialize};

use crate::core::security::SecurityProfile;
use crate::core::{
    Actor, ActorType, Artifact, ArtifactId, Classification, Clock, Provenance, SchemaId,
    SchemaRegistry, Source, SourceKind, SubjectId, Trust, TrustLevel, VersionId, validate_artifact,
};

/// Fachliches Subject einer Vorlage.
pub(super) fn template_subject(template_id: &str) -> SubjectId {
    SubjectId(format!("process-template:{template_id}"))
}

/// Fachliches Subject einer Ausführung.
pub(super) fn run_subject(run_id: &str) -> SubjectId {
    SubjectId(format!("process-run:{run_id}"))
}

/// Gespeicherter Payload einer Prozessvorlage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TemplatePayload {
    pub template_id: String,
    pub title: String,
    pub steps: Vec<ProcessStep>,
}

/// Gespeicherter Payload einer Prozessausführung.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RunPayload {
    pub run_id: String,
    pub template_id: String,
    pub template_version: u64,
    pub template_version_id: VersionId,
    pub case_id: String,
    pub state: ProcessState,
    pub current_step: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub completed: Vec<CompletedStep>,
    pub spent_micros: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_id: Option<String>,
}

/// Liest eine Prozessvorlage aus einem gespeicherten Artefakt.
pub(super) fn parse_template(artifact: &Artifact) -> Result<ProcessTemplate, ProcessError> {
    if artifact.schema_id.0 != TEMPLATE_SCHEMA
        || artifact.created_by.actor_type != ActorType::System
        || artifact.created_by.id != PUBLISHER
        || artifact.source.kind != SourceKind::Internal
    {
        return Err(invalid("untrusted process template"));
    }
    let payload: TemplatePayload =
        serde_json::from_value(artifact.payload.clone()).map_err(|e| invalid(e.to_string()))?;
    if artifact.artifact_id.0 != payload.template_id
        || artifact.version_id.0 != format!("{}:v{}", payload.template_id, artifact.version)
        || artifact.subject.as_ref() != Some(&template_subject(&payload.template_id))
    {
        return Err(invalid("process template identity changed"));
    }
    Ok(ProcessTemplate {
        template_id: payload.template_id,
        title: payload.title,
        steps: payload.steps,
        version: artifact.version,
        version_id: artifact.version_id.clone(),
        classification: artifact.security.effective(),
    })
}

/// Liest eine Prozessausführung aus einem gespeicherten Artefakt.
pub(super) fn parse_run(artifact: &Artifact) -> Result<ProcessRun, ProcessError> {
    if artifact.schema_id.0 != RUN_SCHEMA
        || artifact.created_by.actor_type != ActorType::System
        || artifact.created_by.id != PUBLISHER
        || artifact.source.kind != SourceKind::Internal
    {
        return Err(invalid("untrusted process run"));
    }
    let payload: RunPayload =
        serde_json::from_value(artifact.payload.clone()).map_err(|e| invalid(e.to_string()))?;
    if artifact.artifact_id.0 != payload.run_id
        || artifact.version_id.0 != format!("{}:v{}", payload.run_id, artifact.version)
        || artifact.subject.as_ref() != Some(&run_subject(&payload.run_id))
    {
        return Err(invalid("process run identity changed"));
    }
    Ok(ProcessRun {
        run_id: payload.run_id,
        template_id: payload.template_id,
        template_version: payload.template_version,
        template_version_id: payload.template_version_id,
        case_id: payload.case_id,
        state: payload.state,
        current_step: payload.current_step,
        completed: payload.completed,
        spent_micros: payload.spent_micros,
        budget_id: payload.budget_id,
        version: artifact.version,
        version_id: artifact.version_id.clone(),
        classification: artifact.security.effective(),
    })
}

/// Erzeugt die nächste Version einer Prozessvorlage.
pub(super) fn make_template(
    payload: &TemplatePayload,
    version: u64,
    previous: Option<&VersionId>,
    classification: Classification,
    clock: &dyn Clock,
    schemas: &SchemaRegistry,
) -> Result<Artifact, ProcessError> {
    let schema = schemas
        .get(&SchemaId(TEMPLATE_SCHEMA.into()))
        .ok_or_else(|| invalid("missing process template schema"))?;
    let mut parents = Vec::new();
    if let Some(previous) = previous {
        parents.push(previous.0.clone());
    }
    let artifact = Artifact {
        artifact_id: ArtifactId(payload.template_id.clone()),
        version_id: VersionId(format!("{}:v{version}", payload.template_id)),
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
            reference: payload.template_id.clone(),
        },
        trust: Trust {
            level: TrustLevel::High,
            source_class: crate::core::SourceClass::System,
        },
        stream_key: format!("process-template:{}", payload.template_id),
        subject: Some(template_subject(&payload.template_id)),
        tags: vec![],
        payload: serde_json::to_value(payload).map_err(|e| invalid(e.to_string()))?,
        provenance: Some(Provenance {
            parents,
            rules_applied: vec!["organisation.process".into()],
            models_used: vec![],
            transform: Some("organisation.process".into()),
        }),
        security: SecurityProfile::declared(classification),
    };
    validate_artifact(&artifact, schemas)
        .map_err(|e| invalid(format!("invalid process template artifact: {e:?}")))?;
    Ok(artifact)
}

/// Erzeugt die nächste Version einer Prozessausführung.
pub(super) fn make_run(
    payload: &RunPayload,
    version: u64,
    previous: Option<&VersionId>,
    classification: Classification,
    clock: &dyn Clock,
    schemas: &SchemaRegistry,
) -> Result<Artifact, ProcessError> {
    let schema = schemas
        .get(&SchemaId(RUN_SCHEMA.into()))
        .ok_or_else(|| invalid("missing process run schema"))?;
    let mut parents = Vec::new();
    if let Some(previous) = previous {
        parents.push(previous.0.clone());
    }
    let artifact = Artifact {
        artifact_id: ArtifactId(payload.run_id.clone()),
        version_id: VersionId(format!("{}:v{version}", payload.run_id)),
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
            reference: payload.run_id.clone(),
        },
        trust: Trust {
            level: TrustLevel::High,
            source_class: crate::core::SourceClass::System,
        },
        stream_key: format!("process-run:{}", payload.run_id),
        subject: Some(run_subject(&payload.run_id)),
        tags: vec![format!("state:{}", payload.state.as_str())],
        payload: serde_json::to_value(payload).map_err(|e| invalid(e.to_string()))?,
        provenance: Some(Provenance {
            parents,
            rules_applied: vec!["organisation.process".into()],
            models_used: vec![],
            transform: Some("organisation.process".into()),
        }),
        security: SecurityProfile::declared(classification),
    };
    validate_artifact(&artifact, schemas)
        .map_err(|e| invalid(format!("invalid process run artifact: {e:?}")))?;
    Ok(artifact)
}
