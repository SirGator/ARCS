# Zwischenbericht: Betriebskette im Host (BIZ-04)

> Stand: 28. November 2026 · Vierzehnter Slice der Zielbilderweiterung
> Bezug: [Zielbilderweiterung §22, BIZ-04](ZIELBILD_ERWEITERUNG_2026-11-27.md),
> [Prozesskette im Core](ZWISCHENBERICHT_2026-11-28_PROZESSKETTE.md),
> [Implementierungsplan EXT-BIZ](IMPLEMENTATION_PLAN.md)

## 1. Ausgangslage

Der zwölfte Slice hatte die Prozesskette im Core geschaffen: Vorlage, Lauf,
Stufen und überprüfbare Bedingungen. Der Bericht benannte als bewusste
Grenze: „Die Aufnahme von Ereignissen ist noch nicht verdrahtet. Die Kette
existiert im Core, aber der Host erzeugt aus einem eingehenden Ereignis noch
keinen Fall und keinen Lauf."

Damit war BIZ-04 zur Hälfte erfüllt: Die Bedingungen waren belegbar, aber
niemand führte sie. Ein Ereignis wurde wie bisher eine Aufgabe mit einem
Vorschlag; es wurde weder ein Fall, noch gab es eine Stufe, deren Abschluss
nachweislich geprüft wurde.

## 2. Was gebaut wurde

### 2.1 Zwei neue Kernfähigkeiten, keine neue Architektur

Der Core bekam genau zwei Erweiterungen, beide in bestehende Dienste:

- `CaseService::intake` nimmt ein Ereignis als **belegte Anforderung** in
  einen Fall auf. Das Ereignis ist der Beleg; ohne Ereignis entsteht keine
  bestätigte Anforderung. Der Aufruf ist idempotent: Ein Neustart erzeugt
  weder einen zweiten Fall noch eine zweite Aussage. Der Beleg wird *vor*
  dem Fall geprüft, damit kein halb aufgenommener Fall zurückbleibt.
- `ProcessService::open_run_for_case` leitet die Laufkennung **im Core** aus
  Fall und Vorlage ab. Der Host muss die Regel nicht kennen, um denselben
  Lauf wiederzufinden; ein Neustart öffnet keinen zweiten Lauf.

Beide Fähigkeiten liegen in den vorhandenen Diensten. Es gibt keine zweite
Fallverwaltung, keine zweite Prozesslogik und kein zweites Gedächtnis.

### 2.2 Die Kette als Betreiberangabe

`apps/adapter-host/src/task_runtime/process.rs` führt die Kette als
Konfiguration, nicht als Sonderlogik:

```json
"processes": [{
  "id": "kette-1",
  "template_id": "kette-1",
  "title": "Fehlerbehandlung",
  "steps": [
    {"step_id": "untersuchen", "title": "Untersuchen", "route_id": "a",
     "gate": {"gate": "open"}},
    {"step_id": "pruefen", "title": "Pruefen", "route_id": "b",
     "gate": {"gate": "independent_verification"}}
  ]
}]
```

Die Kette benennt **Stufen und Routen**, nicht Abläufe. Der Host kennt keine
Abteilung, kein Produkt und keinen festen Prozess. Jede Route bearbeitet
höchstens eine Stufe; ein gemeinsamer Bezeichner würde die Nachvollziehbarkeit
aufheben, weil ein Beleg nicht zwei Stufen belegen darf.

Die Vorlage wird beim Öffnen der Laufzeit in den Core geschrieben – nur, wenn
sie fehlt. Eine abweichende Vorlage wird abgewiesen: Ein laufender Prozess
bleibt an seine Version gebunden, und ein stilles Überschreiben würde den
Nachweis verfälschen.

### 2.3 Der Weg vom Ereignis zur abgeschlossenen Stufe

1. **Aufnahme.** Das Ereignis wird als Fall aufgenommen. Fallkennung und
   Aussagenkennung werden aus dem Ereignis abgeleitet (deterministischer
   Hash, keine Sonderzeichen). Alle Versionen desselben Ereignisses gehören zu
   einem Fall, jede Version zu genau einer Aussage.
2. **Lauf.** Der Lauf wird für den Fall geöffnet. Ist der Fall nicht
   planungsreif (offene Frage, unbelegte Anforderung), startet der Lauf nicht
   – die Stufe bleibt offen und der Grund wird gemeldet.
3. **Belege.** Die Belege einer Stufe sind die Vorschläge der Aufgabe, der
   Nachweis der Aufgabe, vorhandene Prüfberichte **und** vorhandene
   Freigaben. Eine menschliche Entscheidung ist ein Beleg, keine Behauptung.
4. **Abschluss.** Der Core prüft die Bedingung der Stufe. Erst danach gilt
   der Auftrag als fertig.

### 2.4 Ablehnung ist ein Zustand, kein Fehler

Trägt die Evidenz die Bedingung nicht, ist das **kein Fehler des Laufs**:

- Die Stufe bleibt offen; der Lauf rückt nicht vor.
- Der Auftrag wird blockiert (`blocked`) statt als fertig gemeldet. Sein
  Ergebnis bleibt erhalten, weil die Belege der Grund der Prüfung sind.
- Der Grund steht im Bericht der Laufzeit und im Journal.

Bei jeder Runde prüft der Host blockierte Stufen erneut. Kommt der fehlende
Beleg nach – etwa eine menschliche Freigabe oder ein Prüfbericht –, rückt die
Kette ohne neue Aufgabe nach, und der blockierte Auftrag wird freigegeben.
Damit ist „warte auf die Entscheidung" ein Zustand des Systems und kein
Zeitfenster, in dem eine Aufgabe verfällt.

## 3. Nachweise

`apps/adapter-host/tests/process_chain.rs` (7 Tests) prüft:

| Test | Aussage |
| --- | --- |
| `an_event_becomes_a_case_and_advances_the_chain` | Ein Ereignis wird Fall und Lauf; beide Stufen schließen mit unabhängigen Belegen; der Fall trägt die belegte Anforderung. |
| `a_proposal_does_not_verify_itself_in_the_chain` | Prüft dieselbe Instanz die eigene Stufe, bleibt der Lauf vor der zweiten Stufe stehen und der Auftrag ist blockiert. |
| `a_step_without_its_evidence_stays_open` | Fehlender Nachweisvertrag blockiert die Stufe; der Lauf rückt nicht vor. |
| `a_blocked_step_advances_when_the_missing_evidence_arrives` | Ein nachgelieferter Prüfbericht lässt die blockierte Stufe ohne neue Aufgabe abschließen. |
| `a_restart_does_not_duplicate_the_case_or_the_run` | Ein Neustart erzeugt weder einen zweiten Fall noch einen zweiten Lauf. |
| `a_route_without_a_chain_is_not_bound_to_a_case` | Routen ohne Kette erzeugen keine Fälle: Der Host erfindet keinen Vorgang. |
| `a_chain_needs_a_known_route_and_contract` | Eine Kette mit unbekannter Route wird beim Öffnen abgewiesen. |

Im Core (`crates/arcs-core/src/organisation/`): 5 neue Tests für Aufnahme,
Idempotenz, Belegpflicht und die fallbasierte Lauferöffnung.

In `apps/adapter-host/tests/formal_evidence.rs` kam ein Test für die
Laufzeitgrenze hinzu (`the_formal_request_fits_the_transport_deadline`).

## 4. Erkenntnisse

- **Die Ablehnung gehört in den Auftrag, nicht in den Tick.** Ein Tick, der
  abbricht, verliert den Grund. Ein blockierter Auftrag behält ihn und ist
  nachvollziehbar.
- **Fehlende Belege sind ein Wartezustand.** Die Kette darf nicht „abbrechen,
  wenn der Beleg fehlt" – sonst ginge die Freigabe verloren, die Minuten
  später eintrifft.
- **Die Identität einer Laufzeit ohne Ketten bleibt unverändert.** Ketten
  erscheinen erst in der Laufzeitidentität, wenn sie vorhanden sind. Sonst
  würde ein Versionswechsel bestehende Journale entwerten.
- **Absolute Artefaktzählungen in Tests sind nach dem Herzschlag
  unbrauchbar** (Slice 13). Der Zählhelper `support::artifacts_without_liveness`
  trennt deshalb den Lebensfähigkeitsnachweis vom Arbeitsergebnis.

## 4a. Ein Fund aus dem Nachweis: Laufzeit gegen Anschlussgrenze

Beim Nachweis der Slice-Tests fiel eine Schwachstelle auf, die nicht dem Slice
galt, aber dieselbe Ursache hat: **ein Auftrag, der länger laufen will als der
Anschluss erlaubt**.

Der Host bricht einen Adapteraufruf ab, wenn die zugesagte Antwortzeit
überschritten wird. Für die formale Prüfung bestellte der Betreiber 60
Sekunden Laufzeit, während der Anschluss nur 15 Sekunden zusagte. Bei
hinreichender Last – mehrere Prüfungen parallel – brach der Host den Aufruf
ab. Das Ergebnis war kein Befund, sondern ein Abbruch: Die Prüfung lieferte
nichts, der Vorgang wartete und endete mit „der formale Nachweis kam nicht
innerhalb des Wartebudgets". Die Ursache des Wartens (Werkzeug nicht
verfügbar) war damit nicht mehr vom eigentlichen Fehler (Nachweis fehlt)
unterscheidbar.

Die Behebung folgt derselben Regel wie die Stufenbedingungen: **ein Zustand
muss den Grund nennen.**

- Die bestellte Laufzeit wird vor dem Aufruf an die zugesagte Antwortzeit des
  Anschlusses angepasst. Die Prüfung läuft damit nie über ihre Frist hinaus.
- Überschreitet sie die Frist, meldet die Engine das selbst als Befund
  („the Lean engine exceeded the runtime limit"). Das ist ein Nachweis über
  den Zustand des Werkzeugs, kein Abbruch.
- Der Grund des Wartens bleibt beim Erschöpfen des Wartebudgets erhalten.

Der Nachweis ist ein Test, der die bestellte Laufzeit am Artefakt des
Prüfauftrags abliest: `the_formal_request_fits_the_transport_deadline`.

## 5. Bewusste Grenzen

- **Ketten laufen über normale Reasoning-Routen.** Routen mit Ziel- oder
  Plansteuerung bringen ihren eigenen Ablauf mit; ihre Runden sind nicht
  Stufen einer Kette. Das ist eine bewusste Verkleinerung: Die Kette prüft
  Bedingungen, sie führt keine Rundensteuerung nach.
- **Die Wirkung einer Stufe bleibt bei der Aufgabenruntime.** Die Kette
  belegt, dass eine Stufe abgeschlossen ist; welche Handlung daraus folgt,
  entscheidet weiterhin die kontrollierte Autonomie.
- **Ein Ereignis wird zu einem Fall, nicht zu einem Auftrag mit Vollmacht.**
  Die Autorisierung der Aufgabe bleibt bei der vorhandenen Admission des
  Hosts.

## 6. Offene Punkte

- `BIZ-04` ist nun durchgehend umgesetzt: Ereignis → Fall → Lauf → Stufe mit
  Nachweisen → geprüftes Ergebnis. Offen bleibt die Wirkung von Stufen in
  Produktion, die weiterhin der kontrollierten Autonomie unterliegt.
- `TEST-11` ist **noch nicht vollständig abgenommen**: Der unvollständige
  Kundenauftrag mit Hypothesen und Rückfragen wird im Fallregister geführt,
  die Planung und Umsetzung als Stufen einer Kette sind aber nicht mit
  den vorhandenen Ziel- und Planrouten verdrahtet.
