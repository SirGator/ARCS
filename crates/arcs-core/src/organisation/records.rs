//! Erzeugung und Lesen der gespeicherten Organisations- und Fallartefakte.

use super::*;
use serde::{Deserialize, Serialize};

use crate::core::security::SecurityProfile;
use crate::core::{
    Actor, ActorType, Artifact, ArtifactId, Classification, Clock, Provenance, SchemaId,
    SchemaRegistry, Source, SourceKind, SubjectId, Trust, TrustLevel, VersionId, validate_artifact,
};

/// Fachliches Subject eines Elements; zugleich der Current-State-Schlüssel.
pub(super) fn element_subject(element_id: &str) -> SubjectId {
    SubjectId(format!("organisation:{element_id}"))
}

/// Stream, in dem alle Versionen eines Elements liegen.
pub(super) fn element_stream(element_id: &str) -> String {
    format!("organisation:{element_id}")
}

/// Fachliches Subject eines Falls; zugleich der Current-State-Schlüssel.
pub(super) fn case_subject(case_id: &str) -> SubjectId {
    SubjectId(format!("case:{case_id}"))
}

/// Stream, in dem alle Versionen eines Falls liegen.
pub(super) fn case_stream(case_id: &str) -> String {
    format!("case:{case_id}")
}

/// Gespeicherter Payload eines organisationalen Elements.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ElementPayload {
    pub element_id: String,
    pub kind: ElementKind,
    pub title: String,
    pub status: ElementStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub responsibilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub goals: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub policies: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<OrganisationalBudget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_authority: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub risks: Vec<String>,
}

/// Gespeicherter Payload eines Falls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CasePayload {
    pub case_id: String,
    pub title: String,
    pub state: CaseState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub objective: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<OrganisationalBudget>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub risks: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub statements: Vec<CaseStatement>,
}

/// Rekonstruiert den Payload eines Elements aus dem gelesenen Element.
pub(super) fn element_payload(element: &OrganisationElement) -> ElementPayload {
    ElementPayload {
        element_id: element.element_id.clone(),
        kind: element.kind,
        title: element.title.clone(),
        status: element.status,
        parent: element.parent.clone(),
        peers: element.peers.clone(),
        responsibilities: element.responsibilities.clone(),
        goals: element.goals.clone(),
        policies: element.policies.clone(),
        capabilities: element.capabilities.clone(),
        budget: element.budget.clone(),
        deadline: element.deadline.clone(),
        decision_authority: element.decision_authority.clone(),
        risks: element.risks.clone(),
    }
}

/// Rekonstruiert den Payload eines Falls aus dem gelesenen Fall.
pub(super) fn case_payload(case: &BusinessCase) -> CasePayload {
    CasePayload {
        case_id: case.case_id.clone(),
        title: case.title.clone(),
        state: case.state,
        objective: case.objective.clone(),
        roles: case.roles.clone(),
        budget: case.budget.clone(),
        risks: case.risks.clone(),
        statements: case.statements.clone(),
    }
}

/// Liest ein organisationales Element aus einem gespeicherten Artefakt.
///
/// Der Abgleich von Schema, Erzeuger, Identität und Subject schützt vor
/// fremden oder umgebauten Artefakten, die denselben Vertrag tragen.
pub(super) fn parse_element(artifact: &Artifact) -> Result<OrganisationElement, OrganisationError> {
    if artifact.schema_id.0 != ELEMENT_SCHEMA
        || artifact.created_by.actor_type != ActorType::System
        || artifact.created_by.id != PUBLISHER
        || artifact.source.kind != SourceKind::Internal
    {
        return Err(invalid("untrusted organisation element"));
    }
    let payload: ElementPayload =
        serde_json::from_value(artifact.payload.clone()).map_err(|e| invalid(e.to_string()))?;
    if artifact.artifact_id.0 != payload.element_id
        || artifact.version_id.0 != format!("{}:v{}", payload.element_id, artifact.version)
        || artifact.subject.as_ref() != Some(&element_subject(&payload.element_id))
    {
        return Err(invalid("organisation element identity changed"));
    }
    Ok(OrganisationElement {
        element_id: payload.element_id,
        kind: payload.kind,
        title: payload.title,
        status: payload.status,
        parent: payload.parent,
        peers: payload.peers,
        responsibilities: payload.responsibilities,
        goals: payload.goals,
        policies: payload.policies,
        capabilities: payload.capabilities,
        budget: payload.budget,
        deadline: payload.deadline,
        decision_authority: payload.decision_authority,
        risks: payload.risks,
        version: artifact.version,
        version_id: artifact.version_id.clone(),
        classification: artifact.security.effective(),
    })
}

/// Liest einen Fall aus einem gespeicherten Artefakt.
pub(super) fn parse_case(artifact: &Artifact) -> Result<BusinessCase, OrganisationError> {
    if artifact.schema_id.0 != CASE_SCHEMA
        || artifact.created_by.actor_type != ActorType::System
        || artifact.created_by.id != PUBLISHER
        || artifact.source.kind != SourceKind::Internal
    {
        return Err(invalid("untrusted business case"));
    }
    let payload: CasePayload =
        serde_json::from_value(artifact.payload.clone()).map_err(|e| invalid(e.to_string()))?;
    if artifact.artifact_id.0 != payload.case_id
        || artifact.version_id.0 != format!("{}:v{}", payload.case_id, artifact.version)
        || artifact.subject.as_ref() != Some(&case_subject(&payload.case_id))
    {
        return Err(invalid("business case identity changed"));
    }
    Ok(BusinessCase {
        case_id: payload.case_id,
        title: payload.title,
        state: payload.state,
        objective: payload.objective,
        roles: payload.roles,
        budget: payload.budget,
        risks: payload.risks,
        statements: payload.statements,
        version: artifact.version,
        version_id: artifact.version_id.clone(),
        classification: artifact.security.effective(),
    })
}

/// Erzeugt die nächste Version eines organisationalen Elements.
pub(super) fn make_element(
    payload: &ElementPayload,
    version: u64,
    previous: Option<&VersionId>,
    classification: Classification,
    clock: &dyn Clock,
    schemas: &SchemaRegistry,
) -> Result<Artifact, OrganisationError> {
    let schema = schemas
        .get(&SchemaId(ELEMENT_SCHEMA.into()))
        .ok_or_else(|| invalid("missing organisation element schema"))?;
    let mut parents = Vec::new();
    if let Some(previous) = previous {
        parents.push(previous.0.clone());
    }
    let artifact = Artifact {
        artifact_id: ArtifactId(payload.element_id.clone()),
        version_id: VersionId(format!("{}:v{version}", payload.element_id)),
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
            reference: payload.element_id.clone(),
        },
        trust: Trust {
            level: TrustLevel::High,
            source_class: crate::core::SourceClass::System,
        },
        stream_key: element_stream(&payload.element_id),
        subject: Some(element_subject(&payload.element_id)),
        tags: vec![format!("kind:{}", payload.kind.as_str())],
        payload: serde_json::to_value(payload).map_err(|e| invalid(e.to_string()))?,
        provenance: Some(Provenance {
            parents,
            rules_applied: vec!["organisation.element".into()],
            models_used: vec![],
            transform: Some("organisation.element".into()),
        }),
        security: SecurityProfile::declared(classification),
    };
    validate_artifact(&artifact, schemas)
        .map_err(|e| invalid(format!("invalid organisation element artifact: {e:?}")))?;
    Ok(artifact)
}

/// Erzeugt die nächste Version eines Falls.
pub(super) fn make_case(
    payload: &CasePayload,
    version: u64,
    previous: Option<&VersionId>,
    classification: Classification,
    clock: &dyn Clock,
    schemas: &SchemaRegistry,
) -> Result<Artifact, OrganisationError> {
    let schema = schemas
        .get(&SchemaId(CASE_SCHEMA.into()))
        .ok_or_else(|| invalid("missing business case schema"))?;
    let mut parents = Vec::new();
    if let Some(previous) = previous {
        parents.push(previous.0.clone());
    }
    let artifact = Artifact {
        artifact_id: ArtifactId(payload.case_id.clone()),
        version_id: VersionId(format!("{}:v{version}", payload.case_id)),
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
            reference: payload.case_id.clone(),
        },
        trust: Trust {
            level: TrustLevel::High,
            source_class: crate::core::SourceClass::System,
        },
        stream_key: case_stream(&payload.case_id),
        subject: Some(case_subject(&payload.case_id)),
        tags: vec![format!("state:{}", payload.state.as_str())],
        payload: serde_json::to_value(payload).map_err(|e| invalid(e.to_string()))?,
        provenance: Some(Provenance {
            parents,
            rules_applied: vec!["organisation.case".into()],
            models_used: vec![],
            transform: Some("organisation.case".into()),
        }),
        security: SecurityProfile::declared(classification),
    };
    validate_artifact(&artifact, schemas)
        .map_err(|e| invalid(format!("invalid business case artifact: {e:?}")))?;
    Ok(artifact)
}
