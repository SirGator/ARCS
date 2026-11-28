//! Dienste des Organisations- und Fallmodells.
//!
//! Die Dienste kennen keine konkrete Organisation und keine Fachbranche. Sie
//! sichern lediglich die Trennung zwischen organisationaler Struktur und
//! epistemischem Register: Ein Element beschreibt, wer was verantwortet; ein
//! Fall beschreibt, was belegt, angenommen, abgeleitet oder offen ist.

use super::*;
use crate::core::security::Classification;
use crate::core::{Clock, SchemaId, SchemaRegistry, VersionId};
use crate::store::SqliteArtifactStore;

/// Dienst für die organisationalen Elemente.
///
/// Der Dienst speichert Elemente als versionierte Core-Artefakte. Er beweist
/// damit die Arbeitshistorie eines Elements, ohne ein eigenes Rollenmodell zu
/// erfinden: Eine Rolle ist ein Element der Art `Role`.
pub struct OrganisationService<'a> {
    store: &'a SqliteArtifactStore,
    schemas: &'a SchemaRegistry,
    clock: &'a dyn Clock,
}

impl<'a> OrganisationService<'a> {
    /// Erzeugt den Dienst.
    pub fn new(
        store: &'a SqliteArtifactStore,
        schemas: &'a SchemaRegistry,
        clock: &'a dyn Clock,
    ) -> Self {
        Self {
            store,
            schemas,
            clock,
        }
    }

    /// Schreibt ein organisationales Element.
    ///
    /// Ein Element mit bekannter Kennung wird als neue Version fortgeschrieben.
    /// Damit bleiben frühere Stände sichtbar und die Arbeitshistorie des
    /// Elements nachvollziehbar.
    pub fn publish(&self, draft: &ElementDraft) -> Result<OrganisationElement, OrganisationError> {
        validate_element(draft)?;
        let existing = self.current(&draft.element_id)?;
        self.require_references(draft)?;
        let payload = records::element_payload(&OrganisationElement {
            element_id: draft.element_id.clone(),
            kind: draft.kind,
            title: draft.title.clone(),
            status: draft.status,
            parent: draft.parent.clone(),
            peers: draft.peers.clone(),
            responsibilities: draft.responsibilities.clone(),
            goals: draft.goals.clone(),
            policies: draft.policies.clone(),
            capabilities: draft.capabilities.clone(),
            budget: draft.budget.clone(),
            deadline: draft.deadline.clone(),
            decision_authority: draft.decision_authority.clone(),
            risks: draft.risks.clone(),
            version: 0,
            version_id: VersionId(String::new()),
            classification: Classification::DEFAULT,
        });
        let version = existing.as_ref().map_or(1, |element| element.version + 1);
        let artifact = records::make_element(
            &payload,
            version,
            existing.as_ref().map(|element| &element.version_id),
            Classification::DEFAULT,
            self.clock,
            self.schemas,
        )?;
        let stored = self
            .store
            .append_current_resolved(&artifact, self.schemas)?;
        records::parse_element(&stored)
    }

    /// Liest das aktuelle Element.
    pub fn current(
        &self,
        element_id: &str,
    ) -> Result<Option<OrganisationElement>, OrganisationError> {
        let Some(artifact) = self.store.current(
            &records::element_subject(element_id),
            &SchemaId(ELEMENT_SCHEMA.into()),
        )?
        else {
            return Ok(None);
        };
        Ok(Some(records::parse_element(&artifact)?))
    }

    /// Liest die vollständige Historie eines Elements.
    pub fn history(&self, element_id: &str) -> Result<Vec<OrganisationElement>, OrganisationError> {
        let artifacts = self.store.history(
            &records::element_subject(element_id),
            &SchemaId(ELEMENT_SCHEMA.into()),
        )?;
        artifacts.iter().map(records::parse_element).collect()
    }

    /// Ermittelt die entscheidungsverantwortliche Instanz.
    ///
    /// Die Suche folgt der übergeordneten Kette nach oben. Nennt ein Element
    /// selbst eine entscheidungsverantwortliche Instanz, gilt diese; sonst
    /// entscheidet die nächste übergeordnete Instanz. Damit bleibt die
    /// heterarchische Ordnung erhalten: Ohne eine solche Angabe entscheidet
    /// niemand automatisch, und es entsteht keine feste Befehlsfolge.
    pub fn resolve_authority(&self, element_id: &str) -> Result<Option<String>, OrganisationError> {
        let mut current = self.current(element_id)?;
        let Some(mut element) = current.take() else {
            return Err(OrganisationError::UnknownElement(element_id.to_owned()));
        };
        let mut visited = vec![element.element_id.clone()];
        for _ in 0..MAX_ANCESTRY {
            if let Some(authority) = &element.decision_authority {
                return Ok(Some(authority.clone()));
            }
            if element.kind == ElementKind::DecisionAuthority {
                return Ok(Some(element.element_id.clone()));
            }
            let Some(parent) = element.parent.clone() else {
                return Ok(None);
            };
            if visited.contains(&parent) {
                return Err(invalid("organisation element ancestry contains a cycle"));
            }
            visited.push(parent.clone());
            let Some(next) = self.current(&parent)? else {
                return Err(OrganisationError::UnknownElement(parent));
            };
            element = next;
        }
        Err(invalid("organisation element ancestry is too deep"))
    }

    /// Ermittelt das wirksame Budget einer Instanz.
    ///
    /// Ein eigenes Budget hat Vorrang. Fehlt es, trägt das nächste
    /// übergeordnete Element das Budget. Die Grenze wird nur benannt; ihre
    /// Durchsetzung bleibt beim bestehenden Budgetkonzept der kontrollierten
    /// Autonomie.
    pub fn effective_budget(
        &self,
        element_id: &str,
    ) -> Result<Option<OrganisationalBudget>, OrganisationError> {
        let mut current = self.current(element_id)?;
        let Some(mut element) = current.take() else {
            return Err(OrganisationError::UnknownElement(element_id.to_owned()));
        };
        let mut visited = vec![element.element_id.clone()];
        for _ in 0..MAX_ANCESTRY {
            if let Some(budget) = &element.budget {
                return Ok(Some(budget.clone()));
            }
            let Some(parent) = element.parent.clone() else {
                return Ok(None);
            };
            if visited.contains(&parent) {
                return Err(invalid("organisation element ancestry contains a cycle"));
            }
            visited.push(parent.clone());
            let Some(next) = self.current(&parent)? else {
                return Err(OrganisationError::UnknownElement(parent));
            };
            element = next;
        }
        Err(invalid("organisation element ancestry is too deep"))
    }

    /// Prüft, ob alle referenzierten Elemente existieren.
    fn require_references(&self, draft: &ElementDraft) -> Result<(), OrganisationError> {
        let mut references = Vec::new();
        if let Some(parent) = &draft.parent {
            references.push(parent.clone());
        }
        references.extend(draft.peers.iter().cloned());
        if let Some(authority) = &draft.decision_authority {
            references.push(authority.clone());
        }
        for reference in references {
            // Eine Instanz, die für sich selbst entscheidet, braucht keinen
            // fremden Verweis.
            if reference == draft.element_id {
                continue;
            }
            if self.current(&reference)?.is_none() {
                return Err(OrganisationError::UnknownElement(reference));
            }
        }
        Ok(())
    }
}

/// Dienst für Fälle mit epistemischem Register.
///
/// Der Dienst nimmt Aussagen nur an, wenn sie zu ihrer Art passende Nachweise
/// tragen. Er hält damit die Trennung aus BIZ-02 aufrecht: Eine bestätigte
/// Anforderung ohne Beleg ist keine bestätigte Anforderung.
pub struct CaseService<'a> {
    store: &'a SqliteArtifactStore,
    schemas: &'a SchemaRegistry,
    clock: &'a dyn Clock,
}

impl<'a> CaseService<'a> {
    /// Erzeugt den Dienst.
    pub fn new(
        store: &'a SqliteArtifactStore,
        schemas: &'a SchemaRegistry,
        clock: &'a dyn Clock,
    ) -> Self {
        Self {
            store,
            schemas,
            clock,
        }
    }

    /// Nimmt einen Fall auf.
    ///
    /// Der Aufruf ist idempotent: Existiert der Fall bereits, wird er
    /// unverändert zurückgegeben. So entsteht durch einen Neustart kein
    /// zweiter Fall.
    pub fn open(&self, draft: &CaseDraft) -> Result<BusinessCase, OrganisationError> {
        validate_case(draft)?;
        self.require_elements(draft)?;
        if let Some(existing) = self.current(&draft.case_id)? {
            return Ok(existing);
        }
        let classification = self.classification_of(&draft.statements, None)?;
        let payload = records::case_payload(&BusinessCase {
            case_id: draft.case_id.clone(),
            title: draft.title.clone(),
            state: CaseState::Intake,
            objective: draft.objective.clone(),
            roles: draft.roles.clone(),
            budget: draft.budget.clone(),
            risks: draft.risks.clone(),
            statements: draft.statements.clone(),
            version: 0,
            version_id: VersionId(String::new()),
            classification,
        });
        let artifact =
            records::make_case(&payload, 1, None, classification, self.clock, self.schemas)?;
        let stored = self
            .store
            .append_current_resolved(&artifact, self.schemas)?;
        records::parse_case(&stored)
    }

    /// Liest den aktuellen Fall.
    pub fn current(&self, case_id: &str) -> Result<Option<BusinessCase>, OrganisationError> {
        let Some(artifact) = self.store.current(
            &records::case_subject(case_id),
            &SchemaId(CASE_SCHEMA.into()),
        )?
        else {
            return Ok(None);
        };
        Ok(Some(records::parse_case(&artifact)?))
    }

    /// Nimmt ein Ereignis als belegte Anforderung in einen Fall auf.
    ///
    /// Das Ereignis ist der Beleg: Ohne Ereignis entsteht keine bestätigte
    /// Anforderung. Der Aufruf ist idempotent, damit ein Neustart weder
    /// einen zweiten Fall noch eine zweite Aussage erzeugt. Ein bereits
    /// vorhandener Fall behält Titel und Register; nur die fehlende Aussage
    /// wird ergänzt.
    pub fn intake(
        &self,
        case_id: &str,
        title: &str,
        statement_id: &str,
        text: &str,
        evidence: VersionId,
    ) -> Result<BusinessCase, OrganisationError> {
        // Der Beleg wird vor dem Fall geprüft: Ohne Ereignis entsteht weder
        // ein offener Fall noch eine halb bestätigte Anforderung.
        if self.store.get(&evidence)?.is_none() {
            return Err(OrganisationError::UnknownArtifact(evidence));
        }
        let current = match self.current(case_id)? {
            Some(case) => case,
            None => self.open(&CaseDraft::new(case_id, title))?,
        };
        if current
            .statements
            .iter()
            .any(|entry| entry.statement_id == statement_id)
        {
            return Ok(current);
        }
        let statement = CaseStatement::new(statement_id, StatementKind::Requirement, text)
            .with_evidence([evidence]);
        let current = self.add_statement(&current, statement)?;
        // Der Zustand folgt dem Register: Sobald eine belegte Anforderung
        // vorliegt und nichts blockiert, ist der Fall planungsreif.
        if self.assess(&current).ready_for_planning
            && matches!(current.state, CaseState::Intake | CaseState::Clarifying)
        {
            return self.set_state(&current, CaseState::Ready);
        }
        Ok(current)
    }

    /// Liest die vollständige Historie eines Falls.
    pub fn history(&self, case_id: &str) -> Result<Vec<BusinessCase>, OrganisationError> {
        let artifacts = self.store.history(
            &records::case_subject(case_id),
            &SchemaId(CASE_SCHEMA.into()),
        )?;
        artifacts.iter().map(records::parse_case).collect()
    }

    /// Ergänzt das Register eines Falls um eine Aussage.
    ///
    /// Die Aussage wird gegen die bestehenden Aussagen geprüft. Eine Aussage,
    /// die sich selbst herleitet oder beantwortet, oder die einen unbekannten
    /// Verweis trägt, wird abgewiesen und nicht geschrieben.
    pub fn add_statement(
        &self,
        current: &BusinessCase,
        statement: CaseStatement,
    ) -> Result<BusinessCase, OrganisationError> {
        validate_statement(&statement)?;
        let mut statements = current.statements.clone();
        if statements
            .iter()
            .any(|entry| entry.statement_id == statement.statement_id)
        {
            return Err(invalid("statement id already exists in this case"));
        }
        self.require_element_refs(&statement.covers)?;
        statements.push(statement);
        validate_case(&CaseDraft {
            case_id: current.case_id.clone(),
            title: current.title.clone(),
            objective: current.objective.clone(),
            roles: current.roles.clone(),
            budget: current.budget.clone(),
            risks: current.risks.clone(),
            statements: statements.clone(),
        })?;
        self.write(current, current.state, statements)
    }

    /// Zieht eine Aussage aus dem Register zurück.
    ///
    /// Der Eintrag bleibt im Artefakt erhalten; die Aussage wird als
    /// zurückgezogen markiert. Damit bleibt die Historie nachvollziehbar und
    /// eine belegte Aussage verschwindet nicht lautlos.
    pub fn retract_statement(
        &self,
        current: &BusinessCase,
        statement_id: &str,
    ) -> Result<BusinessCase, OrganisationError> {
        let mut statements = current.statements.clone();
        let Some(entry) = statements
            .iter_mut()
            .find(|entry| entry.statement_id == statement_id)
        else {
            return Err(invalid("statement does not exist in this case"));
        };
        if entry.status == StatementStatus::Retracted {
            return Ok(current.clone());
        }
        entry.status = StatementStatus::Retracted;
        self.write(current, current.state, statements)
    }

    /// Setzt den Zustand eines Falls.
    ///
    /// Der Übergang in den planungsreifen Zustand ist an die Prüfung des
    /// Registers gebunden: Solange eine offene Frage oder eine unbelegte
    /// Anforderung im Register steht, wird der Übergang abgelehnt.
    pub fn set_state(
        &self,
        current: &BusinessCase,
        state: CaseState,
    ) -> Result<BusinessCase, OrganisationError> {
        if state == CaseState::Ready {
            let assessment = self.assess(current);
            if !assessment.ready_for_planning {
                return Err(invalid(format!(
                    "case '{}' is not ready for planning",
                    current.case_id
                )));
            }
        }
        if current.state == state {
            return Ok(current.clone());
        }
        self.write(current, state, current.statements.clone())
    }

    /// Prüft das Register eines Falls.
    ///
    /// Die Prüfung trennt bestätigte Anforderungen, Annahmen, Hypothesen und
    /// offene Fragen und benennt, was der Planung noch fehlt. Sie erfindet
    /// keinen Fortschritt: Ein Fall ohne Register ist nicht planungsreif.
    pub fn assess(&self, current: &BusinessCase) -> CaseAssessment {
        assess_case(current)
    }

    fn write(
        &self,
        current: &BusinessCase,
        state: CaseState,
        statements: Vec<CaseStatement>,
    ) -> Result<BusinessCase, OrganisationError> {
        let classification = self.classification_of(&statements, Some(current.classification))?;
        let payload = records::case_payload(&BusinessCase {
            case_id: current.case_id.clone(),
            title: current.title.clone(),
            state,
            objective: current.objective.clone(),
            roles: current.roles.clone(),
            budget: current.budget.clone(),
            risks: current.risks.clone(),
            statements,
            version: 0,
            version_id: VersionId(String::new()),
            classification,
        });
        let version = current.version + 1;
        let artifact = records::make_case(
            &payload,
            version,
            Some(&current.version_id),
            classification,
            self.clock,
            self.schemas,
        )?;
        let stored = self
            .store
            .append_current_resolved(&artifact, self.schemas)?;
        records::parse_case(&stored)
    }

    /// Ermittelt die stärkste Schutzstufe der belegten Artefakte.
    fn classification_of(
        &self,
        statements: &[CaseStatement],
        previous: Option<Classification>,
    ) -> Result<Classification, OrganisationError> {
        let mut effective = previous.unwrap_or(Classification::DEFAULT);
        for statement in statements {
            for version in &statement.evidence {
                let artifact = self
                    .store
                    .get(version)?
                    .ok_or_else(|| OrganisationError::UnknownArtifact(version.clone()))?;
                effective = effective.strongest(artifact.security.effective());
            }
        }
        Ok(effective)
    }

    /// Prüft, ob die referenzierten Elemente existieren.
    fn require_element_refs(&self, references: &[String]) -> Result<(), OrganisationError> {
        for reference in references {
            let subject = records::element_subject(reference);
            let artifact = self
                .store
                .current(&subject, &SchemaId(ELEMENT_SCHEMA.into()))?;
            if artifact.is_none() {
                return Err(OrganisationError::UnknownElement(reference.clone()));
            }
        }
        Ok(())
    }

    /// Prüft, ob alle referenzierten Elemente existieren.
    fn require_elements(&self, draft: &CaseDraft) -> Result<(), OrganisationError> {
        let mut references = Vec::new();
        if let Some(objective) = &draft.objective {
            references.push(objective.clone());
        }
        references.extend(draft.roles.iter().cloned());
        references.extend(draft.risks.iter().cloned());
        for statement in &draft.statements {
            references.extend(statement.covers.iter().cloned());
        }
        self.require_element_refs(&references)
    }
}

/// Wertet das Register eines Falls aus.
pub(super) fn assess_case(current: &BusinessCase) -> CaseAssessment {
    let mut confirmed = Vec::new();
    let mut assumptions = Vec::new();
    let mut hypotheses = Vec::new();
    let mut questions = Vec::new();
    let mut missing_evidence = Vec::new();
    let mut blocking = Vec::new();
    let mut covered = Vec::new();

    for statement in &current.statements {
        if statement.status == StatementStatus::Retracted {
            continue;
        }
        match statement.kind {
            StatementKind::Requirement => {
                if statement.evidence.is_empty() {
                    missing_evidence.push(statement.statement_id.clone());
                    blocking.push(BlockingReason::MissingEvidence {
                        statement_id: statement.statement_id.clone(),
                    });
                } else {
                    confirmed.push(statement.statement_id.clone());
                }
                covered.extend(statement.covers.iter().cloned());
            }
            StatementKind::Assumption => assumptions.push(statement.statement_id.clone()),
            StatementKind::Hypothesis => hypotheses.push(statement.statement_id.clone()),
            StatementKind::OpenQuestion => questions.push(statement.statement_id.clone()),
        }
        for reference in statement
            .derived_from
            .iter()
            .chain(statement.answers.iter())
        {
            if !current
                .statements
                .iter()
                .any(|entry| entry.statement_id == *reference)
            {
                blocking.push(BlockingReason::DanglingReference {
                    statement_id: statement.statement_id.clone(),
                    referenced_id: reference.clone(),
                });
            }
        }
    }

    // Eine Frage gilt als beantwortet, wenn eine belegte Anforderung sie
    // ausdrücklich beantwortet.
    let answered: Vec<String> = current
        .statements
        .iter()
        .filter(|statement| statement.status == StatementStatus::Open)
        .flat_map(|statement| statement.answers.iter().cloned())
        .collect();
    let open_questions: Vec<String> = questions
        .iter()
        .filter(|question| !answered.contains(question))
        .cloned()
        .collect();
    let answered_questions: Vec<String> = questions
        .iter()
        .filter(|question| answered.contains(question))
        .cloned()
        .collect();
    for question in &open_questions {
        blocking.push(BlockingReason::OpenQuestion {
            statement_id: question.clone(),
        });
    }

    let uncovered_risks: Vec<String> = current
        .risks
        .iter()
        .filter(|risk| !covered.contains(risk))
        .cloned()
        .collect();

    let ready_for_planning = blocking.is_empty() && !confirmed.is_empty();
    let state = if current.statements.is_empty() {
        CaseState::Intake
    } else if ready_for_planning {
        CaseState::Ready
    } else {
        CaseState::Clarifying
    };
    CaseAssessment {
        case_id: current.case_id.clone(),
        confirmed,
        assumptions,
        hypotheses,
        missing_requirements: open_questions.clone(),
        open_questions,
        answered_questions,
        missing_evidence,
        uncovered_risks,
        blocking,
        ready_for_planning,
        state,
    }
}

/// Prüft einen Entwurf eines organisationalen Elements.
fn validate_element(draft: &ElementDraft) -> Result<(), OrganisationError> {
    check_id("element_id", &draft.element_id)?;
    check_text("title", &draft.title)?;
    for (field, value) in [
        ("parent", draft.parent.as_deref()),
        ("decision_authority", draft.decision_authority.as_deref()),
        ("deadline", draft.deadline.as_deref()),
    ] {
        if let Some(value) = value {
            check_id(field, value)?;
        }
    }
    for (field, values) in [
        ("peers", &draft.peers),
        ("responsibilities", &draft.responsibilities),
        ("goals", &draft.goals),
        ("policies", &draft.policies),
        ("capabilities", &draft.capabilities),
        ("risks", &draft.risks),
    ] {
        check_list(field, values)?;
    }
    if draft.peers.contains(&draft.element_id) {
        return Err(invalid("element cannot be its own peer"));
    }
    if draft.parent.as_deref() == Some(draft.element_id.as_str()) {
        return Err(invalid("element cannot be its own parent"));
    }
    if let Some(budget) = &draft.budget {
        check_id("budget.budget_id", &budget.budget_id)?;
        check_text("budget.currency", &budget.currency)?;
    }
    // Die Art verlangt die Angaben, ohne die sie nicht sinnvoll ist.
    match draft.kind {
        ElementKind::Objective if draft.goals.is_empty() => {
            return Err(invalid("an objective needs at least one goal"));
        }
        ElementKind::Role if draft.responsibilities.is_empty() => {
            return Err(invalid("a role needs at least one responsibility"));
        }
        ElementKind::Budget if draft.budget.is_none() => {
            return Err(invalid("a budget element needs a budget"));
        }
        ElementKind::Rule if draft.policies.is_empty() => {
            return Err(invalid("a rule needs at least one policy"));
        }
        ElementKind::Stakeholder if draft.goals.is_empty() && draft.responsibilities.is_empty() => {
            return Err(invalid(
                "a stakeholder needs at least one goal or responsibility",
            ));
        }
        ElementKind::Risk if draft.risks.is_empty() => {
            return Err(invalid("a risk needs at least one risk"));
        }
        ElementKind::Deadline if draft.deadline.is_none() => {
            return Err(invalid("a deadline needs a deadline"));
        }
        ElementKind::DecisionAuthority if draft.decision_authority.is_none() => {
            return Err(invalid(
                "a decision authority needs the element that decides",
            ));
        }
        _ => {}
    }
    Ok(())
}

/// Prüft einen Entwurf eines Falls.
fn validate_case(draft: &CaseDraft) -> Result<(), OrganisationError> {
    let statements = &draft.statements;
    check_id("case_id", &draft.case_id)?;
    check_text("title", &draft.title)?;
    if statements.len() > MAX_STATEMENTS {
        return Err(invalid("too many statements in one case"));
    }
    let mut seen = std::collections::HashSet::new();
    for statement in statements {
        validate_statement(statement)?;
        if !seen.insert(statement.statement_id.clone()) {
            return Err(invalid("duplicate statement id in one case"));
        }
    }
    for statement in statements {
        for reference in statement
            .derived_from
            .iter()
            .chain(statement.answers.iter())
        {
            if statement.derived_from.contains(reference) && statement.answers.contains(reference) {
                return Err(invalid("statement reference is used inconsistently"));
            }
        }
    }
    Ok(())
}

/// Prüft eine Aussage auf die Nachweise ihrer Art.
///
/// Die Regel ist der Kern der epistemischen Trennung: Eine bestätigte
/// Anforderung trägt einen Beleg, eine Hypothese eine Herleitung, eine
/// Annahme und eine offene Frage weder Beleg noch Herleitung. Was nicht
/// belegt ist, wird nicht als bestätigt geführt.
fn validate_statement(statement: &CaseStatement) -> Result<(), OrganisationError> {
    check_id("statement_id", &statement.statement_id)?;
    check_text("text", &statement.text)?;
    if statement.evidence.len() > MAX_EVIDENCE {
        return Err(invalid("too many evidence references"));
    }
    for version in &statement.evidence {
        check_version("evidence", &version.0)?;
    }
    check_list("derived_from", &statement.derived_from)?;
    check_list("answers", &statement.answers)?;
    check_list("covers", &statement.covers)?;
    if statement.derived_from.contains(&statement.statement_id)
        || statement.answers.contains(&statement.statement_id)
    {
        return Err(invalid("statement cannot refer to itself"));
    }
    match statement.kind {
        StatementKind::Requirement => {
            if statement.evidence.is_empty() {
                return Err(invalid("a confirmed requirement needs evidence"));
            }
        }
        StatementKind::Hypothesis => {
            if statement.evidence.is_empty() && statement.derived_from.is_empty() {
                return Err(invalid("a hypothesis needs a derivation"));
            }
        }
        StatementKind::Assumption => {
            if !statement.evidence.is_empty() || !statement.derived_from.is_empty() {
                return Err(invalid(
                    "an assumption cannot carry evidence or a derivation",
                ));
            }
        }
        StatementKind::OpenQuestion => {
            if !statement.evidence.is_empty()
                || !statement.derived_from.is_empty()
                || !statement.answers.is_empty()
            {
                return Err(invalid(
                    "an open question cannot carry evidence or a derivation",
                ));
            }
        }
    }
    Ok(())
}

/// Prüft eine Artefaktversion.
fn check_version(field: &str, value: &str) -> Result<(), OrganisationError> {
    if value.trim().is_empty()
        || value.len() > MAX_ID_BYTES * 2
        || value.chars().any(char::is_control)
    {
        return Err(invalid(format!(
            "{field} is empty, too long, or has control characters"
        )));
    }
    Ok(())
}

/// Prüft eine Kennung.
fn check_id(field: &str, value: &str) -> Result<(), OrganisationError> {
    if value.trim().is_empty()
        || value.len() > MAX_ID_BYTES
        || value.chars().any(char::is_control)
        || value.contains(['/', ':', ' '])
    {
        return Err(invalid(format!(
            "{field} must be a short identifier without separators"
        )));
    }
    Ok(())
}

/// Prüft ein Freitextfeld.
fn check_text(field: &str, value: &str) -> Result<(), OrganisationError> {
    if value.trim().is_empty()
        || value.len() > MAX_TEXT_BYTES
        || value.chars().any(char::is_control)
    {
        return Err(invalid(format!(
            "{field} is empty, too long, or has control characters"
        )));
    }
    Ok(())
}

/// Prüft eine Merkmalsliste auf Länge, Eindeutigkeit und Inhalt.
fn check_list(field: &str, values: &[String]) -> Result<(), OrganisationError> {
    if values.len() > MAX_LIST_ITEMS {
        return Err(invalid(format!("{field} has too many entries")));
    }
    let mut seen = std::collections::HashSet::new();
    for value in values {
        check_text(field, value)?;
        if !seen.insert(value.clone()) {
            return Err(invalid(format!("{field} contains a duplicate entry")));
        }
    }
    Ok(())
}
