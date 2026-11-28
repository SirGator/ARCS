# Zwischenbericht: Organisationsmodell und epistemisches Register (BIZ-01, BIZ-02)

> Stand: 28. November 2026 · Elfter Slice der Zielbilderweiterung
> Bezug: [Zielbilderweiterung §22, BIZ-01 und BIZ-02](ZIELBILD_ERWEITERUNG_2026-11-27.md),
> [Implementierungsplan EXT-BIZ](IMPLEMENTATION_PLAN.md)

## 1. Ausgangslage

Der Core konnte Ziele, Rollen und Budgets nur als Konfiguration der
Aufgabenruntime ausdrücken. Es gab keine Artefakte, die einen Betrieb
beschrieben, und keine Form, in der ein Kundenauftrag oder ein Fehlerbericht
als fachliches Objekt existierte. Das war eine Lücke im Grundsatz, nicht im
Detail:

- **Keine Organisationsstruktur als Daten.** Rollen, Ziele, Regeln, Budgets,
  Fristen, Stakeholder, Risiken und Entscheidungsverantwortung existierten
  nicht als Artefakte. Der Core konnte sie deshalb weder ablegen noch
  versionieren noch in einer Arbeitshistorie nachvollziehen.
- **Keine epistemische Trennung.** Ein Arbeitsauftrag wurde als Text an ein
  Modell gereicht. Bestätigte Anforderungen, unbelegte Annahmen, abgeleitete
  Hypothesen und offene Fragen waren nicht unterscheidbar. Damit war die
  entscheidende Aussage von BIZ-02 – eine unvollständige Beschreibung in
  belegte Anforderungen, Hypothesen und Rückfragen zu überführen – nicht
  abbildbar.
- **Keine prüfbare Planungsreife.** Es gab keinen Zustand, in dem sich die
  Belastbarkeit eines Auftrags ausdrücken ließ. Die Frage „darf schon
  geplant werden?“ konnte nicht beantwortet werden.

BIZ-01 verlangt dabei ausdrücklich, dass Rollen, Ziele, Budgets und
betriebliche Prozesse durch Artefakte, Policies und Capabilities ausgedrückt
werden und **nicht** als fest verdrahtete Unternehmenslogik im Core. Der
nachfolgende Slice baut deshalb Daten und Prüfverträge, keine Firmenlogik.

## 2. Was gebaut wurde

### 2.1 Kernmodul `crates/arcs-core/src/organisation/`

Das Modul hat zwei Hälften, die sich ergänzen, aber getrennt bleiben.

#### Organisationale Elemente (BIZ-01)

Ein Element ist ein versioniertes Core-Artefakt
(`arcs.organisation_element.v1`) mit einer Art und den dazu nötigen
Angaben:

| Art | Mindestangabe |
| --- | --- |
| `objective` | mindestens ein Ziel |
| `role` | mindestens eine Zuständigkeit |
| `budget` | ein Budget mit Kennung, Währung und Grenze |
| `rule` | mindestens eine bindende Regel |
| `stakeholder` | mindestens ein Ziel oder eine Zuständigkeit |
| `risk` | mindestens ein Risiko |
| `deadline` | eine Frist |
| `decision_authority` | keine; die Art trägt die Verantwortung selbst |

Die heterarchische Ordnung bleibt erhalten und wird nicht zur Befehlsfolge:

- `parent` benennt eine übergeordnete Instanz, `peers` gleichrangige
  Partner. Beides sind Beziehungen, keine Rangfolge.
- `resolve_authority` folgt der übergeordneten Kette nach oben. Nennt ein
  Element selbst eine entscheidungsverantwortliche Instanz, gilt diese;
  sonst trägt die nächste übergeordnete Instanz die Verantwortung; ein
  Element der Art `decision_authority` trägt sie selbst. Findet sich keine
  solche Instanz, **entscheidet niemand automatisch**. Das ist der
  Unterschied zu einer Hierarchie.
- `effective_budget` liefert das nächstliegende Budget der Kette. Die Grenze
  wird nur *benannt*: Die Durchsetzung bleibt beim bestehenden Budgetkonzept
  der kontrollierten Autonomie (`arcs.autonomy_budget.v1`) und beim Grant
  des Adapters. Das Organisationsmodell führt kein zweites Limitkonzept.

Zyklen in der Kette werden erkannt und abgewiesen, statt eine Endlossuche zu
erzeugen.

#### Fälle mit epistemischem Register (BIZ-02)

Ein Fall (`arcs.business_case.v1`) bündelt eine Angelegenheit mit dem
Register ihrer Aussagen. Die Arten tragen je eigene Nachweise:

| Art | Zulässige Nachweise | Bedeutung |
| --- | --- | --- |
| `requirement` | mindestens ein Beleg | bestätigte Anforderung |
| `hypothesis` | mindestens eine Herleitung, kein Beleg | abgeleitete Hypothese |
| `assumption` | weder Beleg noch Herleitung | unbelegte Annahme |
| `open_question` | weder Beleg noch Herleitung | offene Frage |

Die Regel ist streng und damit überprüfbar: **Was belegt ist, wird als
bestätigt geführt; was nicht belegt ist, nicht.** Eine bestätigte Anforderung
ohne Beleg wird abgewiesen und nicht gespeichert; eine Annahme mit Beleg
ebenfalls, denn sie wäre dann eine Anforderung.

`CaseService::assess` wertet das Register aus und benennt:

- bestätigte Anforderungen, Annahmen, Hypothesen,
- offene und bereits beantwortete Fragen,
- Aussagen ohne Beleg,
- **fehlende Anforderungen** (unbeantwortete Fragen),
- **ungedeckte Risiken** (Risiken des Falls, die keine bestätigte Anforderung
  abdeckt),
- blockierende Gründe: offene Frage, fehlender Beleg, unbekannter Verweis.

Daraus folgt die planungsreife Zustand des Falls. Der Übergang in den
planungsreifen Zustand wird verweigert, solange eine offene Frage oder eine
unbelegte Anforderung im Register steht. Ein Fall ohne Register ist nicht
planungsreif – es wird kein Fortschritt behauptet, der nicht aus dem
Register hervorgeht (vgl. CTX-09).

### 2.2 Bestehende Verträge werden erweitert, nicht ersetzt

- **Persistenz:** Beide Objekte sind gewöhnliche Core-Artefakte. Sie nutzen
  die vorhandene Versionsfolge, die Artefaktvalidierung, die Auflösung der
  Schutzstufe und den Current-State-Zeiger. Es gibt kein zweites Gedächtnis.
- **Schutzstufen:** Der Fall trägt die stärkste Stufe seiner Belege. Ein Fall,
  der auf vertrauliche Belege verweist, ist selbst nicht weniger
  schutzbedürftig.
- **Budget:** Die Budgetangabe des Elements und des Falls beschreibt nur die
  Grenze. Gebucht und geprüft wird weiterhin über das Budget der
  kontrollierten Autonomie.
- **Organisation:** Der Core kennt keine konkrete Organisation. Rollen sind
  Elemente der Art `role`; es gibt keine eigene Rollenverwaltung und keine
  Sonderlogik für einzelne Organisationen.

### 2.3 Keine fest verdrahtete Fachlogik

Die Arten der Elemente und die Arten der Aussagen sind die einzigen Stellen,
an denen Fachbegriffe benannt werden. Sie sind eine Taxonomie, keine
Ablaufsteuerung:

- Welche Rolle einen Fall bearbeitet, entscheidet der Fall, nicht der Core.
- Welche Aussage wie belegt ist, entscheidet der Fall, nicht der Core.
- Ob eine Wirkung wirken darf, entscheiden weiterhin die bestehenden
  Mechanismen: Betreiberregel, Freigabekette, formale Nachweise und der
  Grant des Adapters.

## 3. Nachweis

### 3.1 Kern (`crates/arcs-core/src/organisation/tests.rs`, 23 Tests)

| Test | Aussage |
| --- | --- |
| `an_element_is_stored_as_a_versioned_core_artifact` | Ein Element liegt als Core-Artefakt mit Vertrag und Erzeuger im Store. |
| `a_changed_element_keeps_its_history` | Eine Fortschreibung erzeugt Version 2 und lässt die Historie vollständig. |
| `an_incomplete_element_is_rejected_and_writes_nothing` | Ein Ziel ohne Zielangabe wird abgewiesen; es entsteht kein Artefakt. |
| `a_budget_element_needs_a_budget` | Ein Budgetelement ohne Budget wird abgewiesen, mit Budget angenommen. |
| `an_element_with_an_unknown_parent_is_rejected` | Ein Verweis auf ein nicht vorhandenes Element wird abgewiesen. |
| `the_decision_authority_is_resolved_along_the_hierarchy` | Die Verantwortung wird über die Kette nach oben gefunden. |
| `an_element_without_an_authority_decides_nothing` | Ohne benannte Verantwortung entscheidet niemand automatisch. |
| `an_ancestry_cycle_is_refused` | Ein Zyklus in der Kette wird erkannt und nicht endlos verfolgt. |
| `the_effective_budget_comes_from_the_nearest_ancestor` | Das wirksame Budget stammt aus der nächstliegenden Instanz. |
| `a_confirmed_requirement_needs_evidence` | Eine bestätigte Anforderung ohne Beleg wird abgewiesen und nicht gespeichert. |
| `a_hypothesis_needs_a_derivation` | Eine Hypothese ohne Herleitung wird abgewiesen. |
| `an_assumption_may_not_carry_evidence` | Eine Annahme mit Beleg wird abgewiesen. |
| `a_statement_may_only_cover_existing_risks` | Ein Verweis auf ein nicht vorhandenes Risiko wird abgewiesen. |
| `the_register_separates_requirements_assumptions_hypotheses_and_questions` | Die vier Arten bleiben getrennt und werden getrennt berichtet. |
| `an_answered_question_unblocks_the_planning` | Eine belegte Antwort macht den Fall planungsreif. |
| `a_case_with_open_questions_cannot_become_ready` | Der Übergang in den planungsreifen Zustand wird verweigert. |
| `a_case_without_requirements_is_not_ready_for_planning` | Ein leeres Register ist nicht planungsreif. |
| `a_case_may_only_reference_existing_elements` | Verweise auf fehlende Elemente werden abgewiesen. |
| `a_retracted_statement_keeps_its_place_in_the_register` | Ein zurückgezogener Eintrag bleibt sichtbar und zählt nicht mehr. |
| `a_dangling_reference_is_reported_as_a_blocker` | Ein unbekannter Verweis wird als blockierender Grund benannt. |
| `a_risk_without_a_covering_requirement_is_reported` | Ein ungedecktes Risiko wird benannt, ohne die Planung zu blockieren. |
| `a_covering_requirement_clears_the_risk` | Eine abdeckende Anforderung behebt die Meldung. |
| `the_case_keeps_the_protection_level_of_its_evidence` | Der Fall trägt die Schutzstufe seiner Belege. |

### 3.2 Negativfälle und Recovery

Der Slice prüft die Ablehnung ausdrücklich: unvollständige Elemente, unbekannte
Verweise, Zyklen, unbelegte Anforderungen, Hypothesen ohne Herleitung,
Annahmen mit Beleg, blockierte Übergänge und unbekannte Verweise im Register.
Ein abgelehnter Eintrag erzeugt **kein** Artefakt; die Historie des Falls
enthält nur angenommene Änderungen.

Recovery: Wird ein Element fortgeschrieben, entsteht Version 2, und die
Historie bleibt vollständig. Wird eine Aussage zurückgezogen, bleibt sie im
Register sichtbar und wird nur nicht mehr gewertet. Der Zustand eines Falls
lässt sich jederzeit aus dem gespeicherten Artefakt wiederherstellen, weil
er als dessen Payload geschrieben wird.

## 4. Bewusste Grenzen

- **Der Core führt keine Organisation.** Er speichert Elemente und prüft
  ihre Konsistenz. Wer welche Rolle übernimmt, entscheidet der Betreiber
  außerhalb des Core.
- **Das Budget wird nur benannt.** Die Durchsetzung der Grenze bleibt beim
  bestehenden Budgetkonzept der kontrollierten Autonomie. Eine
  organisationsweite Budgetauswertung über mehrere Fälle hinweg ist nicht
  Teil dieses Slices.
- **Keine Prozesskette.** Dieser Slice liefert die Elemente und das
  Register, aber noch keine Stufenfolge, die einen Fall von der Aufnahme bis
  zur Freigabe führt. Das ist der nächste Schnitt.
- **Verbesserungspotenziale aus BIZ-02** – also Vorschläge zur Verbesserung
  des Prozesses selbst – sind nicht Teil des Registers. Sie gehören zu den
  alternativen Vorschlägen aus BIZ-03.
- **Der Fall ist noch nicht an die Aufgabenruntime gebunden.** Die
  Aufnahme eines Ereignisses als autorisierte Aufgabe und der Ablauf der
  Stufen mit ihren Nachweisen folgen im nächsten Schnitt.

## 5. Offene Punkte

- `BIZ-01` ist in der Grundlage umgesetzt: Ziele, Rollen, Budgets, Regeln,
  Stakeholder, Risiken, Fristen und Entscheidungsverantwortung sind
  versionierte Artefakte mit prüfbarer Auflösung. Offen bleibt die
  Verbindung zur Aufgabenruntime und die Durchsetzung der Budgetgrenze über
  mehrere Fälle.
- `BIZ-02` ist in der Grundlage umgesetzt: Das Register trennt die vier
  Arten, verlangt je Art eigene Nachweise und benennt fehlende Anforderungen
  sowie ungedeckte Risiken. Offen bleiben Verbesserungspotenziale und die
  Erzeugung des Registers aus einer unvollständigen Beschreibung heraus.
- `BIZ-04` ist **nicht** umgesetzt: Ereignisse werden noch nicht zu
  autorisierten Aufgaben, und die Stufenfolge (Untersuchung, Vorschlag,
  Umsetzung, unabhängige Prüfung, Freigabe, Auslieferung) existiert noch
  nicht. `TEST-11` ist damit nicht abgenommen.
