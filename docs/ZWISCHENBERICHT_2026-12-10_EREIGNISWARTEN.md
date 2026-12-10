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
