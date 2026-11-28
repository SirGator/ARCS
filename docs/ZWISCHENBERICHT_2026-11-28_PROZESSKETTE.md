# Zwischenbericht: betriebliche Prozesskette (BIZ-04)

> Stand: 28. November 2026 · Zwölfter Slice der Zielbilderweiterung
> Bezug: [Zielbilderweiterung §22, BIZ-04](ZIELBILD_ERWEITERUNG_2026-11-27.md),
> [Implementierungsplan EXT-BIZ](IMPLEMENTATION_PLAN.md)

## 1. Ausgangslage

Nach dem elften Slice gab es organisationale Elemente und Fälle mit
epistemischem Register, aber keinen Ablauf. Es fehlte die Kette, die einen
Fall von der Aufnahme bis zur Auslieferung zurückschreibt, und – wichtiger –
die **Bedingungen**, unter denen eine Stufe überhaupt als abgeschlossen gilt.

BIZ-04 verlangt beides:

- Eingehende Ereignisse können automatisch zu autorisierten Aufgaben werden.
- Untersuchung, Lösungsvorschlag, Umsetzung, unabhängige Tests, Freigabe und
  Deployment sind nachweisbare Schritte.
- **Ein bestandener Modellvorschlag allein berechtigt nicht zur
  Produktionsänderung.**

Der letzte Satz war im vorhandenen System nicht abbildbar. Die vorhandene
Kette (Kandidat, Verifikation, Freigabe, Ausführung) prüft Verifikation und
Freigabe, aber sie stellt nicht fest, *dass* die Prüfung unabhängig von der
Umsetzung war. Ein Modell konnte Vorschlag und Prüfung aus derselben
Quelle liefern, ohne dass der Core das beanstandete.

## 2. Was gebaut wurde

### 2.1 Kernverträge `crates/arcs-core/src/organisation/process/`

- `ProcessTemplate` (`arcs.process_template.v1`): eine Vorlage mit den Stufen
  der Kette. Sie ist fachneutral und trägt erst die fachlichen Inhalte.
- `ProcessRun` (`arcs.process_run.v1`): die belegte Ausführung. Sie bindet
  **die Version der Vorlage**, mit der sie begonnen hat. Eine spätere
  Änderung der Vorlage verändert einen laufenden Prozess nicht.
- `ProcessStep`: Kennung, Titel, verantwortliche Rolle, Umgebung, Fähigkeit,
  verlangte Nachweisverträge, Bedingung und Kosten.
- `StepGate`: die Bedingung, unter der eine Stufe als abgeschlossen gilt.

### 2.2 Die Bedingungen sind überprüfbar und artefaktbasiert

| Bedingung | Nachweis |
| --- | --- |
| `open` | keine zusätzliche Bedingung |
| `independent_verification` | die Belege müssen von einer Instanz stammen, die keine bisherige Stufe ausgeführt oder belegt hat |
| `human_decision` | unter den Belegen muss ein Artefakt eines Menschen liegen |
| `evidence` | unter den Belegen muss ein Artefakt des in der Vorlage genannten Vertrags liegen (etwa ein formaler Nachweis) |

Alle Bedingungen lesen nur Artefakte, die bereits im Store liegen. Der Core
erfindet keine Freigabe und keine Prüfung.

Die Unabhängigkeitsprüfung ist der Kern der Sache: **Wer eine Stufe
ausgeführt hat, darf keine spätere Stufe selbst prüfen** – auch dann nicht,
wenn er die unmittelbar vorangehende Stufe nicht berührt hat. Damit gilt ein
bestandener Modellvorschlag allein nicht als Prüfung.

### 2.3 Die Kette hängt an zwei vorhandenen Verträgen

- **Epistemisches Register:** Ein Lauf darf nur für einen planungsreifen Fall
  beginnen. Steht im Register noch eine offene Frage oder eine unbelegte
  Anforderung, wird der Lauf abgelehnt. Damit beginnt kein Prozess an einem
  ungeklärten Sachverhalt.
- **Budgetkonzept der Autonomie:** Die Grenze eines Laufs stammt aus dem
  bestehenden Budget (`arcs.autonomy_budget.v1`). Der Lauf führt nur seine
  eigene Summe der verbrauchten Kosten. Eine überschreitende Stufe wird
  blockiert. Ein zweites Limitkonzept entsteht dadurch nicht.

### 2.4 Ehrliche Zustände

- `running`, `completed`, `failed`. Ein abgebrochener Lauf behauptet keine
  abgeschlossene Stufe.
- Jede Fortschreibung erzeugt eine neue Version; die Historie des Laufs bleibt
  vollständig und nach einem Neustart wieder lesbar.

## 3. Nachweis

### 3.1 Kern (`crates/arcs-core/src/organisation/process/tests.rs`, 16 Tests)

| Test | Aussage |
| --- | --- |
| `a_template_is_stored_as_a_versioned_core_artifact` | Eine Vorlage liegt als Core-Artefakt mit Vertrag und Erzeuger im Store. |
| `a_template_without_steps_is_rejected` | Eine Vorlage ohne Stufen wird abgewiesen. |
| `a_run_cannot_start_for_a_case_with_open_questions` | Ein Lauf beginnt nicht bei einem Fall mit offenen Fragen. |
| `a_run_walks_through_its_steps` | Der Lauf rückt Stufe für Stufe vor und endet als `completed`. |
| `a_step_must_be_the_current_one` | Eine Stufe darf nicht übersprungen werden. |
| `a_missing_contract_is_refused` | Ein verlangter Nachweisvertrag wird durchgesetzt. |
| `a_proposal_does_not_verify_itself` | Dieselbe Instanz darf ihren Vorschlag nicht selbst prüfen. |
| `an_instance_that_worked_before_may_not_verify_later` | Wer schon gearbeitet hat, darf auch später nicht selbst prüfen. |
| `a_step_that_needs_a_human_finds_no_human` | Eine menschliche Entscheidung wird verlangt und nicht ersetzt. |
| `a_step_can_require_a_named_contract` | Eine Vorlage kann einen bestimmten Vertrag verlangen, etwa einen formalen Nachweis. |
| `a_budget_overrun_blocks_the_step` | Eine Stufe, die das bestehende Budget überschreitet, wird blockiert. |
| `a_run_without_a_budget_is_not_blocked_by_one` | Ohne benanntes Budget greift keine Budgetgrenze. |
| `a_run_keeps_its_history` | Die Historie des Laufs bleibt vollständig. |
| `a_changed_template_does_not_change_a_running_process` | Der Lauf bleibt an die Version seiner Vorlage gebunden. |
| `an_aborted_run_claims_no_completed_step` | Ein abgebrochener Lauf behauptet keine abgeschlossene Stufe. |
| `a_run_refers_to_existing_elements_of_the_organisation` | Stufen können Rollen der Organisation benennen. |

### 3.2 Negativfälle und Recovery

Abgewiesen werden: unvollständige Vorlagen, Läufe bei nicht planungsreifen
Fällen, falsche Stufen, fehlende Nachweisverträge, nicht unabhängige
Prüfungen, fehlende menschliche Entscheidungen, fehlende Vertragsnachweise
und Budgetüberschreitungen. In keinem Fall entsteht eine Fortschreibung; ein
abgelehnter Aufruf lässt den Lauf unverändert.

Recovery: Jede Fortschreibung ist eine neue Version, die Historie bleibt
vollständig. Ein abgebrochener Lauf wird als eigener Zustand geschrieben und
nicht durch Fortschritt ersetzt. Nach einem Neustart findet der Lauf denselben
Stand wieder.

## 4. Bewusste Grenzen

- **Der Core führt den Prozess nicht aus.** Er prüft die Bedingungen und
  schreibt den Fortschritt. Die Ausführung der Stufen bleibt bei der
  Aufgabenruntime und den Adaptern.
- **Die Aufnahme von Ereignissen ist noch nicht verdrahtet.** Die Kette
  existiert im Core, aber der Host erzeugt aus einem eingehenden Ereignis
  noch keinen Fall und keinen Lauf. Das ist der nächste Schnitt.
- **Die Umgebung einer Stufe wird benannt, nicht erzwungen.** Ob eine Stufe
  in der Produktion wirken darf, entscheidet weiterhin die Betreiberregel der
  kontrollierten Autonomie. Die Prozesskette fügt keine zweite Freigabeebene
  hinzu.
- **Die Autorisierung der Aufgaben aus Ereignissen** – wer darf ein Ereignis
  überhaupt zu einer Aufgabe machen? – ist nicht Teil dieses Slices. Sie
  hängt an der bestehenden Admission des Hosts.

## 5. Offene Punkte

- `BIZ-04` ist in der Grundlage umgesetzt: Die Stufenfolge ist als Vorlage
  beschrieben, jede Stufe verlangt eigene Nachweise, und die unabhängige
  Prüfung verhindert, dass ein bestandener Vorschlag allein genügt. Offen
  bleibt die Verdrahtung mit der Aufgabenruntime.
- `TEST-11` ist **nicht** abgenommen: Der Auftrag wird noch nicht vom
  eingehenden Ereignis über die Stufen bis zum geprüften Ergebnis geführt.
