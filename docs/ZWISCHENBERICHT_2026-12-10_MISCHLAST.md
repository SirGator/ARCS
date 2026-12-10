# Interaktive und Hintergrundaufgaben bei voller Queue

Der Benchmark zu TEST-12 speist zwei unabhängige Eingangsadapter eines
laufenden Hosts. Beide Routen teilen sich einen externen CPU-Solver. In
der gewichteten Variante hat die interaktive Route Priorität 3 und die
Hintergrundroute Priorität 0. Die Kontrollvariante legt beide auf 0.
Eingaben, Rechenarbeit, Queuegröße und Solverzahl sind identisch.

## Aufbau und Prüfkriterien

Vier Aufgaben passen gleichzeitig in die Runtime, je Scheduler-Takt darf
eine Aufgabe fortschreiten. Zu Beginn stehen je sechs Eingaben in den
beiden FIFO-Quellen. Der erste Solveraufruf wartet an einer Schranke, bis
das Journal vier belegte Plätze ausweist. Als sicher ungelesen zählt der
Benchmark Eingaben hinter einem noch unquittierten FIFO-Kopf, für die
auch im Core und Journal keine Aufnahme vorliegt.

Nach Öffnen der Schranke beginnt bei höchstens vier ausstehenden
Review-Abschlüssen die nächste Welle mit vier Hintergrundaufgaben und
zwei interaktiven Aufgaben. Vor jeder Welle muss mindestens ein früherer
Auftrag seine Berechnung noch vor sich haben oder gerade rechnen. Die
Aufgabe mit ID `j` bestimmt die Zahl der zu `n` teilerfremden Zahlen von
1 bis `n`. Für Hintergrundaufgaben ist `n = 250000 + j`, für interaktive
Aufgaben `n = 35000 + j`.

Der Solver zählt mittels größtem gemeinsamen Teiler. Die unabhängige
Prüfung berechnet die erwartete Eulersche Phi-Funktion aus der
Primfaktorzerlegung. Für jeden Auftrag verknüpft sie quittierte Eingabe,
Journalzustand, physischen Aufruf, Core-Ergebnis und gespeicherten
Kandidaten. Nach einem geordneten Neustart müssen zwei neue Aufgaben
hinzukommen und alle vorherigen Ergebnisse und Aufrufzahlen stimmen.

Die Wartezeit beginnt unmittelbar vor dem CLI-Aufruf des Eingangsadapters
und endet beim physischen Empfang durch den Solver. Die zweite Latenz
endet, sobald der Beobachter den Zustand `ready_for_review` im Journal
sieht. Die künstlich gehaltene Startwelle und die beiden Aufgaben nach
dem Neustart sind von den Latenzen der Nachfüllwellen getrennt.

Der aktuelle Runner zeigt zusätzlich, wie sich die Wartezeit auf die
Aufnahme in das Journal und das anschließende Warten bis zum Solver
verteilt. Das Journal veröffentlicht keinen monotonen Commit-Zeitstempel.
Deshalb begrenzen der Beginn der letzten Abfrage ohne die Aufgabe und das
Ende der ersten Abfrage mit der Aufgabe das Zeitfenster. Das Angebot und
der physische Empfang beim Solver engen es weiter ein. Für beide Teilzeiten
enthalten die JSON-Berichte untere und obere Grenzen, auch wenn der
Solvertakt kürzer war als der Abstand zweier Abfragen.

Ein Abschluss unter beobachteter Konkurrenz zählt nur dann, wenn
bereits vor seinem physischen Aufruf eine Aufgabe der anderen Klasse
im Journal aufgenommen war und deren Solveraufruf erst nach dem Ende
seiner Berechnung erfolgte. Die Beobachtung kann kurze Überschneidungen
verpassen. Ein Wert von null bezeichnet fehlende positive Beobachtungen
nach diesem Kriterium.

## Ergebnisse vom 10. Dezember 2026

Drei Vergleichspaare auf dem damaligen Hoststand `c9c9b45` lieferten 288 Aufgaben vor und zwölf weitere nach
dem Neustart. Alle 300 Ergebnisse stimmten mit der Primfaktorzerlegung
überein. Für jede Aufgabe lag genau ein physischer Aufruf vor. Bei der
Eingangsprüfung waren in allen sechs Läufen vier Plätze belegt und in
beiden Quellen je drei weitere Eingaben nachweisbar ungelesen.

Die Tabelle fasst ausschließlich die Nachfüllwellen zusammen. Die
Perzentile stammen aus den einzelnen Aufträgen der jeweils drei Läufe
nach dem Nearest-Rank-Verfahren. Alle Zeiten sind Sekunden.

| Prioritäten Hintergrund / interaktiv | Klasse | Aufträge | Angebot bis Solver p50 | Angebot bis Solver p95 | Angebot bis Review p95 | Abschlüsse unter beobachteter Konkurrenz |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 0 / 3 | interaktiv | 36 | 1,961 | 3,951 | 4,369 | 36 |
| 0 / 0 | interaktiv | 36 | 3,625 | 4,615 | 5,291 | 36 |
| 0 / 3 | Hintergrund | 72 | 5,337 | 9,933 | 11,204 | 0 |
| 0 / 0 | Hintergrund | 72 | 5,166 | 7,569 | 8,402 | 33 |

Die höhere interaktive Priorität verkürzte hier die typische Wartezeit
bis zum Solver. Hintergrundaufgaben erreichten bei gleicher Priorität in
jedem Lauf elf Abschlüsse, während eine interaktive Aufgabe nachweislich
auf den Solver wartete. Bei 0 / 3 wurde dies für keine der 72
Hintergrundaufgaben beobachtet. Bis zum Ende der endlichen Eingabefolge
erreichten alle ihren Review-Zustand. Wie lange Hintergrundaufgaben bei
ununterbrochenem Eingang warten, ist weiterhin offen.
[Einzelmessungen und Konkurrenzbeobachtungen](MESSWERTE_2026-12-10_MISCHLAST.jsonl)

## Reproduzieren

Die Messung verwendet den Stand `c9c9b45` unter Linux
6.6.87.2-microsoft-standard-WSL2 auf einem AMD Ryzen 9 7900X mit
Rust 1.98.1 und Python 3.12.3. Jeder Lauf erhält leere Datenbanken.
Die Reihenfolge der beiden Varianten wechselt zwischen den Paaren.

```bash
cargo build --locked --release --bins -p arcs-host -p arcs-json-input
python3 apps/adapter-host/benchmarks/mixed_queue.py --bin-dir target/release \
  --policy compare --waves 6 --repeats 3 --timeout 240 > mixed-queue.jsonl
```

In GitHub Actions laufen bei Änderungen an der Runtime drei Nachfüllwellen
für beide Varianten. Harte Prüfkriterien sind unter anderem die belegte
Aufnahmekapazität, die Nachfüllung vor Abschluss früherer Berechnungen,
die korrekten Ergebnisse und die physischen Aufrufzahlen über den Neustart.
Die gemessenen Wartezeiten sind im herunterladbaren Artefakt
`runtime-benchmark-results` jedes erfolgreichen Laufs enthalten.
[GitHub-Workflow](../.github/workflows/runtime-benchmarks.yml)

## Wer den nächsten freien Solverplatz bekommt

Für diese Messung arbeitet ein externer Solver mit einem einzigen Platz.
Ein erster Hintergrundauftrag belegt ihn. Drei weitere Hintergrundaufträge
und 16 interaktive Aufträge melden ihren Bedarf an. Alle verwenden dieselbe
Berechnung mit `n = 100000 + Auftragsnummer`. An der geschlossenen Schranke
prüft der Beobachter, dass das Journal für jeden Konkurrenten bereits eine
aktive Request-ID enthält. Nach 15 einzelnen Freigaben schickt er eine
zweite Gruppe gleicher Größe, während frühere Aufgaben noch warten.

Sobald ein neuer Aufruf den Peer erreicht, hält der Peer ihn an. Solange
beide Klassen konkurrieren, wartet der Beobachter auf eine reguläre Auswahl
eines konkreten wartenden Hintergrundauftrags und danach auf eine Auswahl
der interaktiven Klasse. Erst dann darf der Peer rechnen. Auf diese Weise
fällt der Auswahlversuch des Hintergrundauftrags gezielt in die Zeit, in der
der einzige Workerplatz schon belegt ist.

Für jeden gebundenen Hintergrundauftrag betrachtet der Benchmark die
Aufnahmen beim Peer bis zur eigenen Aufnahme. Jede tatsächliche
Hintergrundaufnahme unterbricht die Serie interaktiver Aufnahmen. Das
Nachfüllen der Queue unterbricht sie nicht. Die Abnahme verlangt höchstens
acht interaktive Aufnahmen hintereinander, während ein gebundener
Hintergrundauftrag wartet. In beiden Gruppen muss die Hintergrundklasse
unter Konkurrenz zum Zug kommen. Zugleich muss die interaktive Klasse
mehr Zulassungen unter Konkurrenz erhalten. Pro Lauf prüft der Benchmark
alle 39 Solverergebnisse, ihre Eingabe- und Ergebnisbezüge sowie die
Aufrufzahlen in Dienst- und Aufgabenverbrauch.

```bash
python3 apps/adapter-host/benchmarks/physical_admissions.py --bin-dir target/release
```

Der Prozess schreibt den JSON-Bericht auch bei einer verletzten
Fairnessgrenze und endet dann mit Status 1. Mit `--observe-only` kann eine
Vergleichsmessung des alten Hosts dieselben Daten liefern und nach einer
solchen Verletzung regulär enden.

Der Vergleich verwendet für beide Hosts denselben Benchmarkstand
`d5cef84`. Verglichen werden die Release-Binaries aus `74ba211` und
`b2becf0`. Zur Reproduktion in beiden Checkouts `arcs-host` und
`arcs-json-input` mit dem Build-Befehl oben bauen. Anschließend vom
Benchmark-Checkout aus `--bin-dir` auf das jeweilige Release-Verzeichnis
setzen. Jeder Lauf startet mit leeren Datenbanken. Zwischen den
Vergleichspaaren wechselt die Ausführungsreihenfolge. Die Abnahme basiert
auf der Reihenfolge der beim Peer empfangenen Aufträge. Sie setzt keine
Maschinengeschwindigkeit oder feste Antwortzeit voraus.
Ein Versuch mit dem alten Host brach beim Lesen einer vorübergehend von
SQLite gesperrten Datenbank ab. Er lieferte keinen Messwert und wurde
mit demselben Benchmarkstand wiederholt.

| Vergleichspaar | Längste interaktive Serie auf `74ba211` | Längste interaktive Serie auf `b2becf0` |
| --- | ---: | ---: |
| 1 | 29 | 8 |
| 2 | 26 | 8 |
| 3 | 11 | 8 |

Alle sechs Läufe zusammen lieferten 234 korrekte Ergebnisse mit jeweils
genau einem physischen Aufruf. Der alte Host überschritt die Grenze in
jedem Paar. Der neue Host ließ im ersten Fenster jedes Laufs bei
nachgewiesener Konkurrenz eine Hintergrundaufgabe und 14 interaktive
Aufgaben zu, im Nachfüllfenster zwei Hintergrundaufgaben und 18
interaktive Aufgaben. Die Serie zählt Überholungen der wartenden Klasse.
Innerhalb dieser Klasse können mehrere Hintergrundaufgaben auf ihren
eigenen Aufruf warten. Der Nachweis gilt für zwei Prioritäten in einem
Journal mit gemeinsamem Solverplatz.
[Rohdaten der sechs Zulassungstests und drei Mischlastläufe](MESSWERTE_2026-12-10_SOLVERZULASSUNG.jsonl)

Mit `ddbe736` wiederholt der laufende Beobachter eine durch eine
SQLite-Sperre unterbrochene Leseprobe bis zur Versuchsfrist. Die
Zeitklammer umfasst dabei auch die Wiederholungen. Als Beleg für die
Aufnahme zählt eine vollständig gelesene Probe. Fünf schnelle Prüfungen
laufen in CI vor dem Release-Build. Sie erzeugen unter anderem echte Lesesperren und prüfen den
Fall, dass sich acht interaktive Aufnahmen auf jeder Seite der
Nachfüllgrenze zu einer Serie von 16 addieren.

Beim erneuten Durchlauf des ursprünglichen Mischlastversuchs mit dem
korrigierten Host, vier Queueplätzen und sechs Nachfüllwellen wurden in
drei Läufen alle 150 Ergebnisse einschließlich Neustart bestätigt.
Von den 72 Hintergrundaufgaben in den Nachfüllwellen schloss weiterhin
keine ab, während nach dem Beobachtungskriterium oben ein bereits
aufgenommener interaktiver Auftrag wartete. Alle 36 interaktiven
Aufgaben schlossen bei beobachteter Konkurrenz ab. Diese kleinere Queue
mit zwei neuen interaktiven Aufgaben pro Welle belegt eine andere
Lastsituation als die einzeln freigegebenen Solverplätze mit 16 neuen
interaktiven Aufgaben pro Gruppe.
