# Zwischenbericht: Verbrauchsmessung je Tätigkeit und Dienst (CTX-07)

> Stand: 28. November 2026 · Zehnter Slice der Zielbilderweiterung
> Bezug: [Zielbilderweiterung §18.1, CTX-07](ZIELBILD_ERWEITERUNG_2026-11-27.md),
> [Implementierungsplan EXT-CTX](IMPLEMENTATION_PLAN.md)

## 1. Ausgangslage

ARCS konnte keine Ressourcen messen. Das war keine Lücke im Detail, sondern
eine Lücke im Kern des Betriebsmodells:

- `WorkBudget` im Arbeitskontext (`crates/arcs-core/src/runtime/work_context.rs`)
  nannte vier Grenzen (`max_model_calls`, `max_tokens`, `max_cost_micros`,
  `max_wall_clock_ms`). Sie wurden **nirgends geprüft und nirgends
  fortgeschrieben**. Das Budget war dekorativ.
- Es gab keinen Ort, an dem ein Verbrauch hätte festgehalten werden können.
  Das Journal des Hosts zählte Reasoning-Anfragen je *Budget-Scope*, nicht
  je Tätigkeit, und kannte weder Token noch Latenz noch Speicher.
- Der Core hätte Messwerte nicht erfinden können: Die Uhr des Core liefert
  Sekundenauflösung, und RAM/VRAM kennt nur der Host. Es fehlte also ein
  Vertrag, der *gemeldete* Werte sauber aufnimmt, statt sie zu schätzen.

Damit waren weder `CTX-07` noch die Messgrößen aus `TEST-12` belegbar.

## 2. Was gebaut wurde

### 2.1 Kernvertrag: `crates/arcs-core/src/runtime/resources.rs`

Der Core bekommt einen eigenen, kleinen Messdienst. Er kennt keine Fachlogik
und keine Aufgabe; er kennt nur Geltungsbereiche und Zählwerte.

- `ResourceScopeKind` – `Task` oder `Service`. Dieselbe Zählweise gilt für
  eine einzelne Tätigkeit und für einen gemeinsam genutzten Dienst.
- `ResourceScope` – die eindeutige Kennung eines Geltungsbereichs. Daraus
  leitet sich das Subject `resource:<kind>:<id>` ab.
- `ResourceSample` – eine gemeldete **Zuwachs**messung: Kontexttoken,
  Modellaufrufe, Laufzeit, Operationen, Kosten sowie optional gemeldetes RAM
  und VRAM samt der Kennung des Meldenden.
- `ResourceUsage` – der **kumulierte** Stand eines Geltungsbereichs mit
  Spitzenwerten für RAM und VRAM und der Zahl der verarbeiteten Proben.
- `BudgetDimension`, `BudgetRemaining`, `BudgetVerdict` – die Prüfung des
  Standes gegen ein Budget.
- `ResourceMeter` – der Dienst mit `record`, `usage`, `history`, `check`.

Der Stand ist ein Core-Artefakt (`arcs.resource_usage.v1`). Die Versionen
folgen je Geltungsbereich, die Artefaktidentität leitet sich allein aus dem
Subject ab. Damit findet ein Neustart denselben Stand wieder, und die
Historie der Zählungen bleibt nachvollziehbar.

### 2.2 Bestehende Verträge werden erweitert, nicht ersetzt

- **Budget:** Die Prüfung verwendet das bestehende `WorkBudget` des
  Arbeitskontexts. Es gibt kein zweites Limitkonzept. Eine Grenze von null
  bedeutet „kein eigenes Limit"; die Dimension bleibt dann unbegrenzt und
  entscheidet nicht nach ihr.
- **Modellverbrauch:** Der Core meldet den Verbrauch eines Aufrufs jetzt mit
  dem Ergebnis (`ReasoningResult.usage`). Die Token und Iterationen stammen
  unverändert aus der Trace des Adapters, die Laufzeit aus der Messung des
  Hosts. Fehlende Angaben bleiben `None` und werden **nicht** geschätzt.
- **Host:** `apps/adapter-host/src/task_runtime/resources.rs` meldet den
  Verbrauch nach jedem abgeschlossenen Modellaufruf – einmal für die
  Tätigkeit, einmal für den gemeinsam genutzten Dienst dieser Installation.
  Die Meldung ist additiv; ein Neustart setzt den Zähler fort.

### 2.3 Keine doppelte Zählung unter Parallelität

Der Stand wird optimistisch verglichen (`append_current_compared`). Zwei
gleichzeitige Meldungen für denselben Geltungsbereich werden nicht
verworfen, sondern begrenzt oft wiederholt. Erst wenn der Stand dabei erneut
verändert wurde, meldet der Dienst eine Konkurrenz (`ResourceError::Contended`),
statt eine Probe doppelt zu zählen. Die Zählung ist damit unter Parallelität
verlustfrei.

Damit die Meldung zweier Instanzen nicht an einem gesperrten Datenbankfile
scheidit, wartet der Core-Store mit einem begrenzten `busy_timeout` auf einen
freien Moment, statt sofort zu scheitern.

### 2.4 Sichtbarer Stand ohne Nutzdaten

`TaskRuntime::resource_usages` liefert je Tätigkeit und für den gemeinsam
genutzten Dienst einen Bericht mit Zählwerten. Der Bericht enthält keine
Nutzlasten und verrät nichts über den Inhalt der Aufgaben. Er erscheint im
Snapshot des Monitors und im Bericht des Hosts.

## 3. Nachweis

### 3.1 Kern (`crates/arcs-core/src/runtime/resources/tests.rs`, 12 Tests)

| Test | Aussage |
| --- | --- |
| `reports_accumulate_and_keep_a_history` | Zwei Proben ergeben einen kumulierten Stand; die Historie bleibt vollständig. |
| `peaks_keep_the_highest_measurement` | Ein späterer kleinerer RAM-Wert löscht die beobachtete Spitze nicht. |
| `task_and_service_scopes_stay_separate` | Tätigkeit und Dienst werden getrennt gezählt. |
| `budget_reports_remaining_and_the_exceeded_dimension` | Die Prüfung nennt die Restreserve und die überschrittene Dimension. |
| `a_zero_limit_dimension_never_exceeds` | Eine Grenze von null ist unbegrenzt und entscheidet nicht. |
| `checking_the_budget_does_not_change_the_stand` | Die Prüfung ist rein lesend. |
| `an_invalid_report_is_rejected_and_writes_nothing` | Leere, zu lange oder steuerzeichenbehaftete Meldungen werden abgewiesen; es entsteht kein Artefakt. |
| `an_unknown_scope_has_no_usage` | Ein unbekannter Geltungsbereich hat keinen Stand. |
| `a_foreign_artifact_in_the_same_slot_is_rejected` | Ein Artefakt mit gültigem Vertrag, aber fremder Identität, wird nicht als Messung anerkannt. |
| `an_artifact_of_another_producer_is_rejected` | Ein Artefakt eines anderen Erzeugers wird abgewiesen. |
| `concurrent_reports_keep_every_sample` | Zwei Instanzen melden gleichzeitig: kein Zählerverlust, keine Doppelzählung. |
| `the_subject_of_a_scope_is_stable` | Das Subject eines Geltungsbereichs ist eindeutig. |

### 3.2 Core – gemeldeter Verbrauch (`crates/arcs-core/src/reasoning/general/tests.rs`, 3 Tests)

| Test | Aussage |
| --- | --- |
| `the_result_reports_the_measured_consumption_of_the_call` | Das Ergebnis nennt die vom Adapter gemeldeten Token und Iterationen sowie die gemessene Laufzeit. |
| `a_replayed_result_reports_no_further_dispatch` | Eine gespeicherte Antwort meldet keinen neuen Aufruf; der Zähler wird nicht ein zweites Mal belastet. |
| `an_unreported_consumption_stays_unreported` | Ein nicht gemeldeter Verbrauch bleibt leer statt geschätzt. |

### 3.3 Host (`apps/adapter-host/tests/resource_usage.rs`, 7 Tests)

| Test | Aussage |
| --- | --- |
| `a_task_reports_its_measured_consumption` | Eine abgeschlossene Aufgabe meldet einen Modellaufruf und eine Operation als Core-Artefakt. |
| `the_shared_service_counts_the_calls_of_all_tasks` | Der gemeinsam genutzte Dienst zählt die Aufrufe aller Tätigkeiten. |
| `the_report_lists_tasks_and_the_shared_service` | Der Bericht nennt Tätigkeit und Dienst ohne Nutzdaten. |
| `further_ticks_do_not_count_the_same_call_twice` | Weitere Ticks zählen denselben Aufruf nicht erneut. |
| `a_restart_keeps_the_measured_consumption` | Der Zähler überlebt den Neustart und zählt nicht neu. |
| `a_replayed_completion_does_not_count_the_call_twice` | Ein Aufruf im Crash-Fenster, der ohne neuen Adapteraufruf wiedergegeben wird, belastet den Zähler nicht erneut. |
| `a_task_without_a_finished_call_reports_no_consumption` | Ohne abgeschlossenen Aufruf entsteht keine Messung. |

## 4. Bewusste Grenzen

- **Der Core misst nicht selbst.** RAM, VRAM und Wandzeit kennt nur der Host.
  Der Core nimmt gemeldete Werte auf und führt sie zusammen. Ein Wert, der
  nicht belegt ist, bleibt leer.
- **Der Zähler ist keine Durchsatzmessung.** Durchsatz und Wiederaufnahmekosten
  aus `TEST-12` brauchen eine über mehrere Ticks laufende Beobachtung; dieser
  Slice liefert die Zählgrößen, nicht die Auswertung.
- **Kein zweiter Budgetpfad.** Die Durchsetzung von Grenzen bleibt bei den
  vorhandenen Mechanismen: dem Journal je Budget-Scope, dem Grant des Adapters
  und dem Scheduler. Der Core bietet mit `ResourceMeter::check` die
  Prüffunktion an, aber keine konkurrierende Erzwingung.
- **Budgetdimensionen haben unterschiedliche Bezugsgrößen.** `max_output_tokens`
  und `max_runtime_ms` der Route begrenzen einen *Aufruf*, nicht die
  Tätigkeit. Eine kumulative Prüfung gegen das Arbeitskontextbudget wäre
  deshalb irreführend. Der Host leitet die Task-Grenzen deshalb nicht in
  eine erzwungene Prüfung um.
- **Fehlgeschlagene Aufrufe zählen als Aufruf, nicht als Verbrauch.** Ein
  Aufruf ohne Ergebnis bindet Ressourcen, aber ohne belegte Token und ohne
  belegte Laufzeit. Der Host zählt deshalb den Aufruf und lässt die übrigen
  Werte leer.
- **Nur ausgelöste Aufrufe zählen.** Der Core meldet zu jedem Ergebnis, ob er
  den Adapter tatsächlich aufgerufen hat (`ReportedUsage.dispatched`). Eine
  gespeicherte Antwort, die nach einem Absturz ohne neuen Aufruf wiedergegeben
  wird, bindet keine Ressourcen erneut. Ohne diese Unterscheidung würde der
  Zähler im Crash-Fenster doppelt zählen; der erste Testlauf dieses Slices hat
  genau diesen Fehler in zwei Alt-Tests aufgedeckt. Ebenso zählt ein Fehler des
  Core nicht als Aufruf, weil der Core dann gar keinen Adapter berührt hat, und
  ein bereits aufgezeichneter Fehler wird nicht erneut gezählt.

## 5. Offene Punkte

- `CTX-07` ist in der Grundlage umgesetzt: Messung je Tätigkeit und je
  gemeinsamem Dienst mit kumulativem, versioniertem Stand, Budgetprüfung gegen
  das bestehende `WorkBudget` und sichtbarem Bericht. Offen bleiben
  Durchsatz, Wiederaufnahmekosten und der Vergleich mit getrennten
  Vollinstanzen aus `TEST-12`.
- Ein **kumulatives Budget je Tätigkeit** fehlt. Die vorhandenen Routenlimits
  gelten je Aufruf oder je Budget-Scope. Eine Ausweitung des Routenvertrags
  um ein Task-Budget ist die Voraussetzung dafür, dass die Prüfung des Core
  eine Handlung stoppen kann.
- Die **RAM- und VRAM-Werte** werden noch von keinem Adapter gemeldet. Der
  Vertrag ist vorhanden und geprüft; die Meldung muss der Host oder der
  Adapter noch liefern.
- `TEST-12` insgesamt ist nicht abgenommen: Fairness, interaktive
  Reaktionsfähigkeit und der Vergleich mit getrennten Vollinstanzen fehlen.
- Die Auswertung der Zählgrößen für eine *Durchsatz*- oder
  *Wiederaufnahmekosten*-Aussage braucht eine eigene Beobachtung über
  mehrere Ticks und ist als eigener Schnitt vorgesehen.
