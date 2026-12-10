//! Freigabefähige positive Nachweise für abgeschlossene Arbeit.

use super::*;
use crate::core::SourceClass;
use crate::store::relation_kinds;

impl ReleaseService<'_> {
    pub(super) fn evidenced(
        &self,
        context: &WorkContext,
        query: &ReleaseQuery,
        additional_sources: &mut Vec<(VersionId, Classification)>,
    ) -> Result<Option<Classification>, ReleaseError> {
        let through = self.store.latest_sequence()?;
        for operation in &context.operations {
            if operation.state == OperationState::Succeeded
                && let Some(target) = &operation.version_id
                && let Some(level) =
                    self.positive_evidence(target, query, through, additional_sources)?
            {
                return Ok(Some(level));
            }
        }
        Ok(None)
    }

    fn positive_evidence(
        &self,
        target: &VersionId,
        query: &ReleaseQuery,
        through: u64,
        additional_sources: &mut Vec<(VersionId, Classification)>,
    ) -> Result<Option<Classification>, ReleaseError> {
        let Some(report) = self.store.latest_subject_artifact_at(
            &SchemaId("arcs.verification_report.v1".into()),
            &SubjectId(format!("verification:{}", target.0)),
            through,
        )?
        else {
            return Ok(None);
        };
        if !query.allows(&report.security)
            || report.created_by.actor_type != ActorType::System
            || report.created_by.id != "arcs.verification"
            || report.source.kind != SourceKind::Internal
            || report.trust.level != TrustLevel::High
            || report.trust.source_class != SourceClass::System
            || report.payload["target_version"].as_str() != Some(&target.0)
            || report.payload["verdict"] != "pass"
        {
            return Ok(None);
        }
        let relations = self.store.outgoing_relations(&report.version_id)?;
        if !relations
            .iter()
            .any(|r| r.to == *target && r.kind == relation_kinds::verifies())
        {
            return Ok(None);
        }

        // Der jüngste Prüfbericht genügt für ein geprüftes Ergebnis. Liegt
        // eine Entscheidung vor, darf ein früheres Ja ein Nein nicht ersetzen.
        let report_level = report.security.effective();
        let mut level = report_level;
        if let Some(approval) = self.store.latest_subject_artifact_at(
            &SchemaId("arcs.approval.v1".into()),
            &SubjectId(format!("approval:{}", target.0)),
            through,
        )? {
            if !self.approval_confirms(&approval, &report, target, query)? {
                return Ok(None);
            }
            let approval_level = approval.security.effective();
            level = level.strongest(approval_level);
            additional_sources.push((approval.version_id, approval_level));
        }
        additional_sources.push((report.version_id, report_level));
        Ok(Some(level))
    }

    fn approval_confirms(
        &self,
        approval: &Artifact,
        report: &Artifact,
        target: &VersionId,
        query: &ReleaseQuery,
    ) -> Result<bool, ReleaseError> {
        if !query.allows(&approval.security)
            || !matches!(
                (approval.created_by.actor_type, approval.trust.source_class),
                (ActorType::Human, SourceClass::Human) | (ActorType::System, SourceClass::System)
            )
            || approval.source.kind != SourceKind::Internal
            || approval.trust.level != TrustLevel::High
            || approval.payload["target_version"].as_str() != Some(&target.0)
            || approval.payload["decision"] != "approved"
            || approval.payload["verification_report_version"].as_str()
                != Some(&report.version_id.0)
        {
            return Ok(false);
        }
        let relations = self.store.outgoing_relations(&approval.version_id)?;
        let approves = relations
            .iter()
            .any(|r| r.to == *target && r.kind == relation_kinds::approves());
        let based_on_report = relations
            .iter()
            .any(|r| r.to == report.version_id && r.kind == relation_kinds::based_on());
        Ok(approves && based_on_report)
    }
}
