# Wartende Aufgaben nach einem Hostneustart wecken

Der Release-Benchmark zu TEST-12 misst den Wiederanlauf eines Hosts mit
vollständig belegter Aufgabenqueue. Je eine Hälfte der Aufgaben wartet
auf ein anderes Signal desselben Eingangsadapters. Vor dem Neustart gibt
es für jede Aufgabe eine dauerhafte Sequenz, Eingabeversion und Aktivierung
im Runtime-Journal. Der erste Solveraufruf steht noch aus.

## Versuchsablauf

1. Zwei reale JSON-Eingangsadapter liefern abwechselnd Hintergrund- und
   interaktive Aufgaben. Sobald alle auf ein Ereignis warten, endet der
   Host geordnet. Ein dritter Eingangsadapter erhält während des Stillstands
   ein Signal mit passendem Schema und einem von beiden Gruppen abweichenden
   Subject.
2. Der neu gestartete Host liest das Signal auch bei voller Aufgabenqueue.
   Erst wenn der gespeicherte Ereigniszeiger jeder Aufgabe die Commit-Sequenz
   des Signals erreicht hat, zählt die Kontrollphase als abgeschlossen.
   Alle Aufgaben müssen noch auf ihr ursprüngliches Ereignis warten.
   Beim Solver darf bis zu diesem Zeitpunkt kein Aufruf vorliegen.
3. Ein passendes Signal weckt die interaktive Gruppe. Alle ihre Aufgaben
   müssen das Review erreichen, während die Hintergrundgruppe weiter wartet.
   Ein zweites passendes Signal weckt die Hintergrundgruppe. Das Journal
   muss jeder Aufgabe genau die Signalversion ihrer Gruppe zuordnen.
4. Der physische Solver zählt für `n = 30000 + Auftragsnummer` die zu `n`
   teilerfremden Zahlen. Eine unabhängige Berechnung durch Primfaktorzerlegung
   prüft jedes Ergebnis. Der Benchmark gleicht die Peerbelege mit den
   Eingaben, Core-Kandidaten, Aufgaben- und Dienstverbrauchszählern ab.
   Ein weiterer Hoststart über zwei Ticks muss dieselben Ergebnisse und
   physischen Aufrufe liefern.

Alle Zeitdifferenzen verwenden die monotone Uhr desselben Rechners. Die
Wiederanlaufmessung beginnt unmittelbar vor dem Start des Hostprozesses und
endet mit der Beobachtung, dass alle Wartenden das Kontrollsignal untersucht
haben. Die Latenz zum Solver beginnt unmittelbar vor der Einreichung des
passenden Signals über die CLI und endet beim tatsächlichen Empfang des
Aufrufs im Peerprozess. Die Dauer bis zum letzten Review enthält auch die
Verarbeitung und Beobachtung der Ergebnisse. Der Betriebssystemcache bleibt
beim Neustart erhalten. Dateigrößen bezeichnen logische Bytes aller
vorhandenen SQLite-Dateien einschließlich ihrer Sidecars vor dem Neustart,
PSS eine Momentaufnahme des wartenden Host- und Adapterprozessbaums.

## Reproduzieren

```bash
cargo build --locked --release --bins -p arcs-host -p arcs-json-input
python3 -B apps/adapter-host/benchmarks/event_resume.py \
  --bin-dir target/release --sizes 8 32 --repeats 3 --timeout 180
```

In GitHub Actions laufen die Queuegrößen 8 und 32 direkt nach dem
Release-Build. Jeder Lauf erzeugt frische Datenbanken. Die JSONL-Datei
`event-resume.jsonl` im Artefakt `runtime-benchmark-results` enthält
die beiden Wartegruppen und die Einzelzeiten ihrer Aufgaben.
[Benchmark und Prüfkriterien](../apps/adapter-host/benchmarks/event_resume.py)

Die CI baut zusätzlich den früheren Host aus `0dcbc0876a1adc1034bb62aea183c17080ee6050`
und lässt ihn die 16 ursprünglichen Einträge schreiben. Ab dem ersten
Neustart übernimmt der aktuelle Host das Journal. Die Eingangsadapter
stammen durchgehend aus dem aktuellen Build. Das Artefakt enthält in
`event-resume-upgrade.jsonl` beide Binär-Hashes sowie den Zustand des
partiellen Index vor und nach dem Neustart. Mit einem bereits gebauten
älteren Host lässt sich dieselbe Prüfung lokal ausführen.

```bash
python3 -B apps/adapter-host/benchmarks/event_resume.py --bin-dir target/release \
  --seed-host /pfad/zum/frueheren/arcs-host --sizes 16
```

## Ergebnisse der Release-Läufe

Zwölf Läufe unter WSL2 vergleichen den früheren Host `0dcbc08` mit
`cd4c206`. Beide verwenden denselben Benchmark aus `834a855`. Für jede
Queuegröße gab es drei Laufpaare. Der frühere Host lief im ersten und
dritten Paar zuerst, der aktuelle im zweiten. Alle 240 Aufgaben erreichten
das Review mit der erwarteten Signalversion, genau einem physischen
Solveraufruf und dem unabhängig nachgerechneten Ergebnis. Nach dem
abschließenden Neustart blieb die Zahl der Aufrufe unverändert.

Die Zeiten sind Mediane der drei Läufe je Host und Queuegröße, gerundet
auf ganze Millisekunden. Jede Signalmessung beginnt mit der Einreichung
des jeweiligen Signals. Bei 32 Wartenden umfasst jedes Signal 16 Aufgaben.

| Wartende | Messstrecke | Früherer Host (ms) | Host mit Index (ms) |
|---:|---|---:|---:|
| 8 | Neustart bis alle das Kontrollsignal gelesen haben | 426 | 553 |
| 8 | Interaktives Signal bis zum letzten Review der Gruppe | 2.072 | 2.036 |
| 8 | Hintergrundsignal bis zum letzten Review der Gruppe | 1.936 | 1.967 |
| 32 | Neustart bis alle das Kontrollsignal gelesen haben | 1.176 | 1.163 |
| 32 | Interaktives Signal bis zum letzten Review der Gruppe | 8.502 | 7.433 |
| 32 | Hintergrundsignal bis zum letzten Review der Gruppe | 7.744 | 7.657 |

Bei 32 Wartenden sank die gemessene Zeit der interaktiven Gruppe um rund
1,07 Sekunden. Bei acht Wartenden dauerte die Kontrollphase im neuen Host
127 Millisekunden länger. Die drei Laufpaare auf dem lokal genutzten Rechner
mit warmem Betriebssystemcache zeigen keinen einheitlichen Laufzeitvorteil.
Die Einzelmessungen enthalten die Zeitstempel, Journalidentitäten, Signalversionen
und Ergebnisse jeder Aufgabe. [Rohdaten aller zwölf Läufe](MESSWERTE_2026-12-10_EREIGNISWARTEN.jsonl)

Die CI führte beide Größen zusätzlich auf einem GitHub-Runner aus.
Alle 40 Solverergebnisse im Artefakt ließen sich aus den protokollierten
Eingaben nachrechnen. Die Kontrollphase dauerte dort bei acht Wartenden
178 ms und bei 32 Wartenden 498 ms. Die vier SQLite-Regressionstests
bestanden im selben Lauf.
[CI-Lauf zu `cd4c206`](https://github.com/SirGator/ARCS/actions/runs/48636058347)

Ein separater Upgradeversuch verwendete ein vom früheren Release-Host
gefülltes Journal mit 16 Wartenden. Der neue Host übernahm alle 16 in den
Index. Nach dem Kontrollsignal waren weiterhin 16 vorhanden, nach dem
interaktiven Signal acht und nach dem Hintergrundsignal null. Alle 16
ursprünglichen Aufgaben erhielten genau einen Solveraufruf. Ein erneuter
Start über fünf Ticks bestätigte die Belege und Aufrufzahlen.

## Auswahl der nächsten wartenden Aufgabe

Ein Journal kann viele abgeschlossene Revisionen, reine Zeitwartende und
abgebrochene Aufgaben mit einem alten, noch offenen Ereignisbeleg enthalten.
Bislang sortierte SQLite bei jedem Auswahlschritt die passenden Aufgaben
relativ zum gespeicherten Umlaufzeiger. Seit `cd4c206` erfasst ein partieller
Index die Sequenzen der ausstehenden Aufgaben mit offenem Ereignisbeleg. Der
Scheduler sucht den ersten Treffer hinter dem Zeiger. Am Ende des Umlaufs
beginnt die Suche am Anfang des Index. Bei voller Queue ermittelt der Host
über denselben Index, welche Eingangsadapter noch ein Wecksignal liefern dürfen.

Die Journalmigration leitet das Merkmal `has_open_event` einmalig aus den
vorhandenen Aktivierungen ab. Danach halten SQLite-Trigger das Merkmal in der
Transaktion der jeweiligen Aktivierung aktuell. Der Aufgabenstatus entscheidet
zusätzlich über die Mitgliedschaft im Index. So kann der Beleg eines
abgebrochenen Auftrags für die Historie erhalten bleiben. Der Migrationstest
erzwingt einen Abbruch während der Befüllung und prüft beim nächsten Versuch
den Erhalt von Cursor, Revisionen und Signalbelegen.

Die Tabelle zählt Befehle der SQLite-VM für den einzelnen Lesevorgang auf
derselben Testdatenbank mit 16.384 Aufgaben. Die erste und zweite Spalte mit
Messwerten verwenden die frühere und die aktuelle Produktionsabfrage.

| Datenbestand und Abfrage | Vorher | Mit Index |
| --- | ---: | ---: |
| Gemischte Wartende, erster Treffer nach Cursor 0 | 157.335 | 52 |
| Gemischte Wartende, erster Treffer nach dem Umlaufende | 150.781 | 64 |
| Abwechselnd 8.192 ausstehende Timer und 8.192 abgebrochene Ereignisaufgaben, kein Treffer | 65.548 | 37 |
| Ein ausstehender Timer, alle übrigen Aufgaben abgebrochen, kein Treffer | 20 | 37 |
| Eingangsadapter für drei tatsächlich wartende Ereignisaufgaben auf zwei Adaptern ermitteln | 57.386 | 39 |

Beim einzelnen Timer stieg der Aufwand der Abfrage um 17 Befehle. Bei der
Auswahl aus dem gemischten Bestand entfiel die Sortierung vollständig. Die
Zahlen messen die Arbeit der Leseabfrage. Beim Release-Benchmark legt jeder
Host das Journal vor der Zeitmessung an. Die Zeitfenster umfassen anschließend
auch die Verarbeitung der Core-Ereignisse, die Indexpflege beim Freigeben und
die Solverarbeit bis zum Review. Die einmalige Migration eines Altjournals
wird separat geprüft. Die Werte der SQLite-VM lassen sich reproduzieren.

```bash
cargo test --locked --release -p arcs-host --lib \
  task_runtime::journal::scheduling::tests -- --nocapture
```
