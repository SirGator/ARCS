# Zwischenbericht: Lebensfähigkeit des Dauerbetriebs (OPS-01)

> Stand: 28. November 2026 · Dreizehnter Slice der Zielbilderweiterung
> Bezug: [Zielbilderweiterung §21, OPS-01](ZIELBILD_ERWEITERUNG_2026-11-27.md),
> [Implementierungsplan EXT-OPS](IMPLEMENTATION_PLAN.md)

## 1. Ausgangslage

Der Host konnte bereits dauerhaft laufen: Der Monitor taktet, Ereignisse
werden entdeckt, geplante Aktivierungen und Wiederkehrungen liegen im
Journal, Wiederaufnahme und begrenzter Retry sind vorhanden, und der
Abschluss über die Stoppdatei ist geregelt.

Zwei Dinge fehlten:

1. **Ein Nachweis, dass die Instanz lebt.** Der Journal wusste, was eine
   Aufgabe tat; der Core wusste nicht, ob der Host, der sie bearbeitet,
   überhaupt noch arbeitet. Ein Ausfall war damit nur an der Wirkung zu
   erkennen, nicht am Zustand des Hosts.
2. **Eine überprüfbare Zusage zum Wartezustand.** OPS-01 verlangt: „Keine
   permanente LLM-Inferenz während Wartezuständen." Diese Zusage war im
   System nirgends festgehalten. Sie galt als Beobachtung, nicht als
   Vertrag.

Beides ist jetzt eine Eigenschaft des Artefaktnetzes und damit prüfbar.

## 2. Was gebaut wurde

### 2.1 Kernvertrag `crates/arcs-core/src/runtime/liveness.rs`

- `HostHeartbeat` (`arcs.host_heartbeat.v1`): der gespeicherte Nachweis einer
  Instanz mit Epoche, laufender Nummer, Zeitpunkt, Zustand, Zahl der
  bearbeiteten und wartenden Tätigkeiten sowie Zahl der Modellaufrufe des
  gemeldeten Zeitraums.
- `LivenessService`: schreibt den Nachweis, verwaltet die Epoche und
  beurteilt den Zustand zu einem **übergebenen** Zeitpunkt. Die Beurteilung
  hängt damit nicht an einer verdeckten Uhr und ist nachrechenbar.
- `Liveness`: `alive`, `stale` oder `unknown` – mit dem Alter des letzten
  Nachweises als Grundlage.

Der Zustand `waiting` ist eine zugesagte Aussage: Im gemeldeten Zeitraum lief
keine Modellinference und keine Tätigkeit wurde bearbeitet. Der Core weist
widersprüchliche Meldungen zurück (`ActivityMismatch`). Damit ist die Zusage
aus OPS-01 eine geprüfte Bedingung und keine Beschreibung.

### 2.2 Epoche und Wiederanlauf

Die Epoche kennzeichnet die **Verkörperung** einer Hostidentität, nicht ihre
Berechtigung. Jede neue Instanz übernimmt die nächste Epoche und schreibt
`previous_epoch`; der alte Stand bleibt in der Historie sichtbar.

Die Sperre wirkt in der Gegenrichtung: Eine Instanz mit kleinerer Epoche wird
abgewiesen (`Superseded`) und darf den Stand der neueren nicht
überschreiben. Das schützt den Wiederanlauf vor einer zurückkehrenden
verwaisten Instanz.

Der gegenseitige Ausschluss zweier gleichzeitig laufender Instanzen derselben
Installation bleibt bei den vorhandenen Mitteln: Das Journal wird exklusiv
gesperrt, und die Runtime-Definition ist im Core an die Identität gebunden.
Der Herzschlag führt diese Sperre nicht ein zweites Mal ein, sondern macht
den Zustand der Instanz sichtbar.

### 2.3 Verdrahtung im Host

- Der Adapterhost zählt je Zeitraum die bearbeiteten Tätigkeiten und die
  Modellaufrufe. Die Zählung hängt an den vorhandenen Stellen: Die
  Tätigkeit am Aufgabenloop, der Modellaufruf an der Verbrauchsmeldung.
- Der Herzschlag geht in den **Core**, nicht in ein zweites Gedächtnis. Er
  ist damit Teil des Artefaktnetzes und über die bestehende Zugriffsgrenze
  prüfbar.
- Die Meldung folgt zwei Regeln: Ein Zustandswechsel wird sofort gemeldet,
  ein gleichbleibender Zustand nur nach Ablauf der Frist. Der Voreinstellung
  folgen 30 Sekunden Abstand und 90 Sekunde Höchstalter; beide Werte sind
  Bestandteil der Runtime-Konfiguration.
- Der kontrollierte Shutdown schreibt einen letzten Herzschlag mit dem
  Zustand `stopping`. Er belegt, dass die Instanz geordnet endete.
- Der Monitorbericht führt den Zustand der Instanz (`liveness`) neben den
  übrigen Betriebsgrößen. Der Bericht nennt nur Zustand und Zählwerte, keine
  Nutzdaten.

## 3. Nachweise

### 3.1 Kern (`crates/arcs-core/src/runtime/liveness/tests.rs`, 17 Tests)

| Test | Nachweis |
| --- | --- |
| `writes_a_heartbeat_as_a_core_artifact` | Der Nachweis liegt im Core und ist der aktuelle Stand seines Subjects. |
| `keeps_the_history_of_a_host_instance` | Jede Meldung bleibt als Version nachvollziehbar. |
| `repeats_a_heartbeat_without_a_new_artifact` | Eine identische Wiederholung erzeugt kein zweites Artefakt. |
| `rejects_a_reused_sequence_with_different_content` | Dieselbe Nummer mit anderem Inhalt wird abgelehnt. |
| `rejects_a_heartbeat_out_of_order` | Eine veraltete Meldung überschreibt den Stand nicht. |
| `refuses_a_waiting_state_with_running_inference` | „Warten“ bei laufender Inferenz wird abgelehnt. |
| `refuses_a_waiting_state_with_active_tasks` | „Warten“ bei laufender Tätigkeit wird abgelehnt. |
| `a_working_host_may_report_model_calls` | Arbeit wird ehrlich gemeldet. |
| `a_new_instance_takes_a_new_epoch_and_fences_the_previous_one` | Die Übernahme ist eindeutig und sperrt die ältere Instanz. |
| `a_restarted_instance_takes_a_new_epoch` | Der Wiederanlauf beginnt in einer neuen Epoche. |
| `the_outdated_instance_may_not_write_after_the_takeover` | Der alte Stand kann nicht zurückkehren. |
| `judges_a_fresh_heartbeat_as_alive` | Die Beurteilung folgt dem Alter des Nachweises. |
| `judges_an_old_heartbeat_as_stale` | Ein zu alter Nachweis gilt als abwesend. |
| `reports_an_unknown_host_without_a_heartbeat` | Ohne Nachweis wird nichts behauptet. |
| `rejects_an_unusable_host_identity` | Unbrauchbare Kennungen werden abgelehnt. |
| `rejects_an_epoch_below_one` | Die Epoche beginnt bei eins. |
| `a_heartbeat_of_another_host_is_not_read_as_this_host` | Die Sicht bleibt je Identität getrennt. |

### 3.2 Host (`apps/adapter-host/tests/host_liveness.rs`, 6 Tests)

| Test | Nachweis |
| --- | --- |
| `a_working_host_proves_its_liveness_in_the_core` | Der Nachweis einer arbeitenden Instanz nennt Epoche, Zustand, bearbeitete Tätigkeit und Modellaufruf. |
| `a_waiting_host_reports_no_inference` | Eine wartende Instanz meldet keine Inferenz. |
| `the_status_names_the_instance_and_its_state` | Der Bericht nennt Instanz, Epoche und Zustand. |
| `a_second_instance_of_the_same_installation_is_refused` | Das Journal bleibt exklusiv; zwei Instanzen derselben Installation arbeiten nicht gleichzeitig. |
| `a_restarted_instance_takes_the_next_epoch` | Der Wiederanlauf nimmt die nächste Epoche, ohne den alten Stand zu überschreiben. |
| `the_monitor_reports_the_liveness_of_the_instance` | Der Monitorbericht führt den Zustand der Instanz. |

### 3.3 Negativfälle und Recovery

Abgewiesen werden: widersprüchliche Zustandsmeldungen, veraltete Nummern,
wiederverwendete Nummern mit anderem Inhalt, überholte Epochen, unbrauchbare
Kennungen und Epochen unter eins. In keinem Fall entsteht eine
Fortschreibung; ein abgelehnter Aufruf lässt den gespeicherten Stand
unverändert.

Recovery: Jede Meldung ist eine neue Version, die Historie bleibt
vollständig. Der Wiederanlauf nimmt die nächste Epoche und schreibt die
vorherige mit. Die ältere Instanz wird abgewiesen, sobald sie erneut meldet.

## 4. Bewusste Grenzen

- **Der Core führt den Host nicht aus.** Er schreibt und beurteilt den
  Nachweis. Scheduling, Wiederkehrung und Wiederaufnahme bleiben in der
  Aufgabenruntime.
- **Die Epoche sperrt keine zweite Instanz.** Das macht der vorhandene
  Journalverschluss. Der Herzschlag macht den Zustand sichtbar und sperrt
  die überholte Instanz.
- **Die Erkennung eines Ausfalls ist zeitgebunden.** Eine Instanz gilt nach
  dem Höchstalter als abwesend. Der Aufrufer bestimmt den Zeitpunkt der
  Beurteilung; der Host meldet seinen Zustand laufend.
- **Ein Herzschlag ist kein Ersatz für ein Health-Check der Adapter.** Der
  Zustand der Adapter und der Verbindungen bleibt in den vorhandenen
  Berichten.

## 5. Offene Punkte

- `OPS-01` ist in der Grundlage umgesetzt: Ereignisse, geplante
  Aktivierungen, Wiederkehrung, Nachweis, Status, Wiederaufnahme, begrenzter
  Retry und kontrollierter Shutdown sind vorhanden, der Zustand `waiting`
  trägt die geprüfte Zusage ohne Inferenz. Offen bleiben `OPS-02`,
  `OPS-04`, `OPS-05` (Knoten, Kosten und Übernahme) und `OPS-06`.
- `TEST-10` ist nicht neu abgenommen; die Zuordnung und die ausbleibende
  doppelte Wirkung bleiben beim Buch der externen Wirkungen nachgewiesen.
- `TEST-12` bleibt offen: Der Vergleich mit getrennten Vollinstanzen und die
  Wiederaufnahmekosten fehlen weiterhin.
