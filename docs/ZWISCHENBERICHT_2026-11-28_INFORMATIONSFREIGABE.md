# Zwischenbericht: Autorisiertes Freigeben von Arbeitsständen (CTX-09, CTX-10)

> Stand: 28. November 2026 · Fünfzehnter Slice der Zielbilderweiterung
> Bezug: [Zielbilderweiterung §18](ZIELBILD_ERWEITERUNG_2026-11-27.md),
> [Architekturvertrag](ARCHITECTURE.md),
> [Arbeitskontexte](ZWISCHENBERICHT_2026-11-28_ARBEITSKONTEXTE.md),
> [Schutzstufen](ZWISCHENBERICHT_2026-11-28_SCHUTZSTUFEN.md)

## 1. Ausgangslage

Der zweite Slice hatte die Arbeitskontexte geschaffen: eine Tätigkeit führt
keinen eigenen Agenten, sondern einen leichtgewichtigen, persistenten Kontext
im Core. Der Host konnte diese Kontexte bereits auflisten – über
`TaskRuntime::work_contexts`.

Diese Liste war jedoch ein *innerbetrieblicher* Blick: Sie umfasste alle
Kontexte der Instanz, ohne Rücksicht auf die Rolle des Fragenden, und sie
stand am Journal, nicht am gemeinsamen Artifact-Memory. Damit waren zwei
Anforderungen der Zielbilderweiterung offen:

- **CTX-09:** Persönliche Assistenz ist eine *Interaktionsform desselben
  Systems*. Autorisierte Abfragen greifen direkt auf persistente Arbeitsstände
  zu und unterscheiden belegte Ergebnisse, laufende Arbeit, Schätzungen,
  blockierte Aufgaben und offene Entscheidungen.
- **CTX-10:** Bereichsübergreifende Zusammenarbeit erfolgt über *explizite,
  minimal erforderliche und überprüfte* Informationsfreigaben. Zugriff
  erfolgt nach der tatsächlich geltenden Authority, nicht aufgrund der Rolle
  „Assistent“.

Der Kern fehlte: Es gab keinen Dienst, der die Authority des Fragenden prüft,
keinen Beleg über eine Freigabe und keine epistemische Trennung der Zustände.

## 2. Was gebaut wurde

### 2.1 Ein Kerndienst, kein zweiter Bestand

`crates/arcs-core/src/runtime/release.rs` ergänzt den Core um genau einen
Dienst: `ReleaseService`. Er liest die Arbeitskontexte aus demselben Store,
in dem sie geschrieben wurden, und beantwortet die Frage „Was darf dieser
Fragende sehen?“.

Die Freigabe folgt vier Regeln, die alle als Daten vorliegen:

1. **Authority.** `AuthorityScope::covers` prüft den Scope des Fragenden
   gegen den Scope der Tätigkeit. Ein Blick auf fremde Arbeit ist die
   Ausnahme: Er entsteht aus derselben Rolle mit mindestens denselben
   Fähigkeiten oder aus einer ausdrücklich erteilten Berechtigung
   (`status.read.all`). Der Name „Assistent“ gewährt nichts.
2. **Schutzstufe.** Die wirksame Stufe der Tätigkeit muss unter der
   Obergrenze des Fragenden liegen. Die Stufe wird – wie im gesamten System –
   aus den Quellen geerbt und nicht behauptet.
3. **Zweck.** Eine Tätigkeit, die nur für einen Zweck verarbeitet werden darf,
   wird für einen anderen Zweck nicht freigegeben. Wie die Schutzstufe wird
   der Zweck von den Quellen geerbt: Eine Tätigkeit, die auf zweckgebundene
   Artefakte zeigt, ist selbst zweckgebunden.
4. **Herkunft.** Der Beleg über die Freigabe (`arcs.information_release.v1`)
   führt die freigegebenen Kontextversionen als Herkunft. Seine eigene
   Schutzstufe ist die stärkste der freigegebenen Stufen: Der Beleg darf
   nicht unterhalb der Information stehen, die er belegt.

Was **nicht** offengelegt wird, erscheint nicht: kein Platzhalter, kein
Zähler, kein Grund. Der Beleg entsteht trotzdem – auch eine abgewiesene
Freigabe ist ein nachvollziehbarer Vorgang.

### 2.2 Epistemische Trennung der Zustände

Der Bericht trennt die Fragen „was weiß der Fragende?“ und „was ist belegt?“
in getrennten Feldern:

| Feld | Bedeutung |
| --- | --- |
| `status: evidenced` | Die Tätigkeit ist abgeschlossen und das Ergebnis trägt einen Prüfbericht oder eine Freigabe. |
| `status: running` | Die Tätigkeit arbeitet. |
| `status: waiting` | Die Tätigkeit wartet auf eine Bedingung; es läuft keine Modellinstanz. |
| `status: blocked` | Die Tätigkeit ist gescheitert oder abgebrochen. |
| `status: open_decision` | Das Ergebnis liegt vor, die Freigabe steht aus – oder es fehlt ein Prüfbericht. |
| `status: estimate` | Eine gemessene Größe, kein Beleg für Fortschritt. |

Die Verbrauchsmessung steht deshalb in einem eigenen Feld (`estimates`) und
wird nie als Ergebnis geführt. Ein abgeschlossener Stand ohne Prüfbericht
ist ausdrücklich *kein* belegtes Ergebnis: Der Dienst prüft den Store, statt
aus dem Zustand auf Beleg zu schließen.

### 2.3 Minimale Verweise

Die Freigabe nennt Zustand und Verweise, keine Inhalte. Auch die Verweise
sind minimal erforderlich: Ein Artefakt, das für einen anderen Zweck
bestimmt ist oder über der Schutzgrenze des Fragenden liegt, wird nicht
genannt. Der Zustand der Tätigkeit bleibt sichtbar – die Information über
einen fremden Zweck oder eine fremde Stufe entfällt, nicht der Zustand.

### 2.4 Verdrahtung im Host

`apps/adapter-host/src/task_runtime/status.rs` bindet den Dienst an den
Host. Der Befehl kommt aus der vertrauenswürdigen Anwendung
(`OperatorCommand::Status`, CLI: `--status-command <command.json>`), liest
nur und startet oder beendet nichts. Der Host kennt keine Assistenzlogik:
Er übergibt Fragenden, Rolle, Fähigkeiten, Berechtigungen, Stufengrenze,
Zweck und optionale Runtime an den Core.

## 3. Nachweis

### 3.1 Kern (`cargo test -p arcs-core runtime::release`)

16 Tests, darunter:

- **positiv:** eine autorisierte Anfrage gibt die eigene laufende Arbeit frei;
  eine ausdrückliche Berechtigung reicht über die Rolle hinaus; ein
  abgeschlossenes Ergebnis mit Prüfbericht wird zum belegten Ergebnis.
- **negativ:** eine fremde Rolle erhält nichts; eine höhere Schutzstufe wird
  nicht freigegeben; eine unpassende Anfrage (Zweck, Fragender, Grenze) wird
  abgewiesen; ein zweckgebundenes Artefakt wird für einen anderen Zweck
  nicht genannt und der Stand gar nicht freigegeben.
- **Recovery/Determinismus:** wiederholte Anfragen erzeugen Versionen
  *eines* Belegs; ein geänderter Zustand erscheint in der nächsten
  Freigabe; der Beleg trägt keine Nutzdaten.

### 3.2 Host (`cargo test -p arcs-host --test status_view`)

5 Tests, darunter **TEST-06**:

- Ein Hintergrundtask läuft in einem externen Prozess und wartet dort auf
  eine Freigabe. Währenddessen beantwortet dieselbe Instanz eine persönliche
  Anfrage und liefert einen autorisierten Statusbericht. Der Hintergrundtask
  läuft unverändert weiter (ein Versuch, kein Abbruch), und nach der Freigabe
  läuft er korrekt fertig. Beide Tätigkeiten teilen sich einen Core, einen
  Store und eine Runtime; die Kontexte sind getrennt.

Und **TEST-07**:

- Eine unbeteiligte Rolle erhält nichts; die Assistenz sieht ohne
  ausdrückliche Berechtigung nur ihre eigene Rolle; mit der Berechtigung
  wird auch die Arbeit der fremden Rolle sichtbar. Die abgewiesene Anfrage
  hinterlässt einen Beleg ohne Einträge, ohne Herkunftsbezug und ohne
  Nutzdaten; auch der Bericht selbst trägt keinen fremden Inhalt.

Weitere Nachweise: ein fehlgeschlagener Auftrag wird als `blocked` berichtet,
während die Instanz weiter antwortet und der Auftrag nicht stillschweigend
wiederholt wird; eine Anfrage ohne Zweck oder ohne Rolle wird abgewiesen.

## 4. Erkenntnisse

- **Die Authority-Regel brauchte Fähigkeiten, nicht nur Rollen.** Die erste
  Fassung verglich nur Rollen und gab der Assistenz damit zu viel: Sie sah
  jede Arbeit ihrer Rolle, auch wenn die Tätigkeit eine Fähigkeit voraussetzte,
  die der Fragende gar nicht hatte. Die Prüfung vergleicht deshalb die
  Fähigkeiten mit.
- **Ein Beleg braucht einen Zweck, nicht nur einen Empfänger.** Die ersten
  Tests prüften Authority und Schutzstufe, aber nicht den Zweck. Eine
  zweckgebundene Tätigkeit hätte damit für jeden Zweck offengelegt werden
  können. Der Zweck wird jetzt – analog zur Schutzstufe – von den Quellen
  geerbt und an der Kante geprüft.
- **Der Beleg über eine Ablehnung ist nicht entbehrlich.** Ohne ihn wäre eine
  abgewiesene Freigabe nicht nachvollziehbar. Der Beleg nennt die Regeln und
  den Zweck, aber keine Inhalte; das ist im Test festgeschrieben.
- **Die Trennung von Messung und Ergebnis ist eine Designentscheidung, kein
  Detail.** Die Verbrauchsmessung ist eine Schätzung der Größe. Sie steht in
  einem eigenen Feld, damit sie nie als Beleg für Fortschritt gelesen wird.

## 5. Offen

- `CTX-09` und `CTX-10` sind in der Grundlage umgesetzt; offen bleiben die
  Teile, die eine *zweite* Instanz oder eine physische Trennung betreffen
  (`CTX-11`).
- `TEST-06` und `TEST-07` sind nachgewiesen. `TEST-12` (Ressourcen- und
  Fairnessvergleich) bleibt offen.
- Zweckbindung ist im Freigabepfad belegt; eine durchgängige Zweckbindung über
  alle Ableitungen (Caches, Logs, Exporte) ist noch nicht nachgewiesen und
  gehört zu `PRIV-06`.
