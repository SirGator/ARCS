# Ressourcenvergleich für wartende Arbeitskontexte

Dieser Versuch zu CTX-07 und TEST-12 misst den Speicherbedarf und die
Antwortzeiten, wenn mehrere abgeschlossene Solveraufgaben auf menschliche
Prüfung warten. Ein Lauf verwendet einen gemeinsamen Core, der Vergleichslauf
für jede Aufgabe einen eigenen Host mit eigenem Core, Journal, Solver und
Eingabeadaptern.

## Reproduzieren

Die Messung verwendet die lokale Beispielroute zur Suche nach der nächsten
Zahl, die Host-CLI und die Python-Standardbibliothek. Die benötigten Binaries
lassen sich aus dem Workspace-Verzeichnis bauen. Alle Laufdaten entstehen in
temporären Verzeichnissen.

```bash
cargo build --locked --release --bins -p arcs-host -p arcs-json-input -p arcs-example-reasoner
python3 apps/adapter-host/benchmarks/context_scaling.py \
  --bin-dir target/release --sizes 1 2 4 8 --repeats 3 > context-scaling.jsonl
```

Der Host-Monitor muss jede vorbereitete Aufgabe als `ready_for_review` melden.
Nach dem geordneten Neustart prüft der Lauf die Identitäten der Arbeitskontexte
und die unveränderte Anzahl der Solveraufrufe. Dann erhält genau ein Host eine
zusätzliche interaktive Aufgabe. Der Versuch prüft die numerische Lösung, die
Zahl der fertigen Aufgaben und die Zahl der Aufrufe im Solver und im Core. Die
abschließende autorisierte CLI-Abfrage muss den Kontext dieser Aufgabe liefern.

Die Speichermessung summiert Linux-PSS (Proportional Set Size) der Host- und
Adapterprozesse nach dem Neustart. Gemeinsam belegte Seiten werden anteilig
gezählt. Bei fehlendem Zugriff oder wechselndem Prozessbaum erscheint
`unavailable`. Die Wiederanlaufzeit beginnt vor dem Start des ersten Hosts und
endet mit dem letzten erforderlichen Monitorbericht. Die Latenz der Aufgabe
umfasst Eingabeprozess, Verarbeitung und Beobachtung des Ergebnisses. Die
Statuslatenz umfasst den CLI-Aufruf und den gespeicherten Freigabebeleg.

## Messung vom 10. Dezember 2026

Die Release-Binaries stammen aus Commit `e686c65`. Gemessen wurde unter
Linux 6.6.87.2 (WSL2) auf einem AMD Ryzen 9 7900X mit Cargo 1.98.1 und
Python 3.12.3. Jeder Tabellenwert ist der Median aus drei Durchläufen. Die
Reihenfolge der beiden Betriebsarten wechselte zwischen den Durchläufen.

| Wartende Kontexte | Hosts | PSS nach Neustart (MiB) | Neustart bis Status (ms) | Eingabe bis prüfbares Ergebnis (ms) | Status-CLI (ms) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | gemeinsam | 16,3 | 73,8 | 479,0 | 26,5 |
| 1 | getrennt | 16,2 | 72,7 | 475,0 | 24,3 |
| 2 | gemeinsam | 16,3 | 82,3 | 468,8 | 27,5 |
| 2 | getrennt | 19,6 | 97,9 | 753,2 | 27,8 |
| 4 | gemeinsam | 16,3 | 70,9 | 501,3 | 26,1 |
| 4 | getrennt | 25,9 | 115,7 | 489,5 | 26,8 |
| 8 | gemeinsam | 16,7 | 75,9 | 478,2 | 26,7 |
| 8 | getrennt | 37,2 | 122,8 | 486,4 | 28,6 |

Bei acht wartenden Aufgaben benötigte der gemeinsame Host einschließlich
Adaptern 16,7 MiB, die acht getrennten Instanzen zusammen 37,2 MiB.
In jedem der 24 Läufe blieb die Zahl der Aufrufe über den Neustart konstant.
Die zusätzliche Aufgabe erzeugte jeweils genau einen weiteren Solveraufruf
und ein korrektes Ergebnis. [Einzelmessungen im JSONL-Format](MESSWERTE_2026-12-10_KONTEXTVERGLEICH.jsonl)

## Durchsatz bei mehreren Eingaben

Mit `--interactive-jobs` erhält der zuständige Host eine Folge verschiedener
Aufgaben. In beiden Betriebsarten ist für diese Folge genau ein Solverplatz
konfiguriert. Damit bleibt die verfügbare Ausführungskapazität gleich,
während sich die wartenden Hintergrundaufgaben auf einen oder mehrere Hosts
verteilen. Der Lauf vergleicht die bearbeiteten Eingaben je Solver mit den
eingereichten Werten und prüft das numerische Ergebnis jeder Aufgabe.

```bash
python3 apps/adapter-host/benchmarks/context_scaling.py \
  --bin-dir target/release --sizes 1 8 --interactive-jobs 8 --repeats 3 \
  --timeout 60 > context-batch.jsonl
```

Der Durchsatz zählt die fertigen interaktiven Aufgaben pro Sekunde vom
Beginn der ersten Einreichung bis zum Monitorbericht über die letzte
fertige Aufgabe. Die Status-CLI wird separat gemessen.

Gemessen mit dem Benchmark aus Commit `a0acf15` und denselben Release-Binaries
wie beim Einzellauf. Die Tabelle zeigt den Median aus drei Durchläufen je
Betriebsart.

| Wartende Kontexte | Hosts | Gesamtdauer für acht Aufgaben (s) | Aufgaben pro Sekunde |
| ---: | --- | ---: | ---: |
| 1 | gemeinsam | 3,78 | 2,12 |
| 1 | getrennt | 4,08 | 1,96 |
| 8 | gemeinsam | 3,70 | 2,16 |
| 8 | getrennt | 3,71 | 2,16 |

Alle zwölf Läufe bestätigten acht zusätzliche Solveraufrufe und acht
korrekte Ergebnisse. Die Zahl der Aufrufe blieb beim Neustart jeweils
konstant. [Einzelmessungen im JSONL-Format](MESSWERTE_2026-12-10_KONTEXTDURCHSATZ.jsonl)

## Gleichzeitige CPU-Arbeit bei gleicher Solverzahl

Je Welle bearbeiteten zwei, vier oder acht unabhängige Solverprozesse
unterschiedliche Zahlen. Gleichzeitig warteten ebenso viele bereits fertige
Aufgaben auf Prüfung. Beide Betriebsarten erhielten dieselben Zahlen und
dieselbe Anzahl einthreadiger Solver. Ein gemeinsamer Host nahm eine Eingabe
für alle Routen an. Bei getrennten Hosts erfolgte eine Einreichung pro Host.
Die Zeit bis zur Zulassung schließt diesen Unterschied ein.

Jeder Solver zählt für eine Zahl ab 2 000 000 alle teilerfremden positiven
ganzen Zahlen bis zu ihrem Wert. Die eigentliche Berechnung beginnt,
sobald alle Solver ihren Auftrag empfangen haben und der Benchmark sie
gemeinsam freigibt. Er prüft die gespeicherten Ergebnisse unabhängig anhand
der Primfaktorzerlegung, die Anzahl der Aufrufe und die Identitäten der
wartenden Kontexte. Die Prozess-CPU-Zeit schließt das Warten auf die
Freigabe aus.

Der Vergleich verwendet die Release-Binaries und das Skript aus Commit
`eb87485` auf der oben beschriebenen Maschine.

```bash
cargo build --locked --release --bins -p arcs-host -p arcs-json-input -p arcs-example-reasoner
python3 apps/adapter-host/benchmarks/parallel_solver_scaling.py \
  --bin-dir target/release --lanes 2 4 8 --repeats 3 > parallel-solvers.jsonl
```

Die Tabelle zeigt Mediane aus drei Wiederholungen. PSS umfasst die Hosts und
alle ihre Adapterprozesse, gemessen nach Zulassung aller Aufträge und vor
dem gemeinsamen Start der Berechnung. Die letzte Spalte reicht vom Startsignal
bis zum letzten Monitorbericht mit allen prüfbaren Ergebnissen.

| Solver | Hosts | PSS vor Rechenstart (MiB) | Eingabe bis alle zugelassen (ms) | Rechenfenster (ms) | Summe CPU-Zeit / Rechenfenster | Freigabe bis alle Ergebnisse sichtbar (ms) |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 2 | gemeinsam | 30,8 | 420 | 140 | 1,97 | 579 |
| 2 | getrennt | 34,2 | 491 | 140 | 1,94 | 498 |
| 4 | gemeinsam | 42,0 | 810 | 151 | 3,93 | 1 163 |
| 4 | getrennt | 52,2 | 649 | 171 | 3,88 | 534 |
| 8 | gemeinsam | 63,8 | 1 311 | 160 | 7,65 | 1 938 |
| 8 | getrennt | 86,1 | 1 045 | 180 | 7,54 | 653 |

Alle 84 Ergebnisse aus 18 Wellen stimmten mit der unabhängigen Berechnung
überein. Bei acht Solvern belegte die kumulierte Prozess-CPU-Zeit in allen
drei Läufen des gemeinsamen Hosts mindestens acht gleichzeitig rechnende
Prozesse. Bei den getrennten Hosts lag diese konservative Untergrenze je
Durchlauf bei acht, sechs und acht. Der gemeinsame Host benötigte im Median
22,4 MiB weniger PSS. Bis alle Ergebnisse im Monitor sichtbar waren,
vergingen ab Rechenfreigabe 1,94 s im gemeinsamen Host und 0,65 s in
den getrennten Hosts. Die Messung erfasst dabei auch Verarbeitung und
Berichterstellung nach der Berechnung. [Einzelmessungen und Solver-Traces](MESSWERTE_2026-12-10_PARALLELE_SOLVER.jsonl)

Die Solver-Fixture, der Topologievergleich und die PSS-Erfassung wurden als
abgegrenzter Implementierungsauftrag bearbeitet. Die Integration prüfte
den Standardlauf, den Kontrollwert für die Eulersche Phi-Funktion und die
Release-Messungen beider Topologien.

## Statusabfrage während der Berechnung

Mit `--status-under-load` stellt die Host-CLI zwei Anfragen, sobald alle
Solver rechnen. Die Betreiberrolle fragt einen wartenden Arbeitskontext
ab. Danach fragt ein Gast beim selben Host den Arbeitsstand ab. Der Timer
umfasst den CLI-Prozessstart, den Zugriff auf den laufenden Store, den
gespeicherten Freigabebeleg und das Ende des CLI-Prozesses. Bei getrennten
Instanzen richten sich beide Anfragen an den ersten Host.

```bash
python3 apps/adapter-host/benchmarks/parallel_solver_scaling.py \
  --status-under-load --bin-dir target/release --lanes 2 4 8 --repeats 3
```

Die Release-Binaries und das Skript entsprechen Commit `48f0230`.
Die erste zu untersuchende Zahl ist im Lasttest 8 000 000. Die Solver
erfassen ihre Prozess-CPU-Zeit nach jeweils 2 048 ggT-Berechnungen. Zu
jedem CLI-Aufruf werden vollständige Rechenintervalle sowie der nachweisbare
CPU-Fortschritt zwischen Messpunkten innerhalb des CLI-Zeitfensters gezählt.

| Rechnende Solver | Hosts | Betreiberabfrage (ms) | Gastabfrage (ms) |
| ---: | --- | ---: | ---: |
| 2 | gemeinsam | 39,6 | 27,3 |
| 2 | getrennt | 40,8 | 61,0 |
| 4 | gemeinsam | 43,1 | 33,8 |
| 4 | getrennt | 43,2 | 39,1 |
| 8 | gemeinsam | 60,6 | 41,3 |
| 8 | getrennt | 52,1 | 60,2 |

Die Werte sind Mediane aus drei Wiederholungen. Bei allen 36 Aufrufen
rechnete jeder zugelassene Solver während des Aufrufs nachweisbar weiter.
Jede Betreiberantwort enthielt den erwarteten Arbeitsstand, seine
Verbrauchsschätzung und den Beleg mit zwei Herkunftsverweisen. Alle
Gastantworten enthielten leere Eintrags- und Schätzlisten, auch die
zugehörigen Belege hatten keine Herkunftsverweise. Die gemessenen
Einzellatenzen lagen zwischen 23,0 und 125,4 ms.
[Einzelmessungen und CPU-Nachweise](MESSWERTE_2026-12-10_STATUS_UNTER_LAST.jsonl)

Der Implementierungsauftrag umfasste Worker-Zeitmessung, beide CLI-Aufrufe
und den Abgleich mit den gespeicherten Belegen. Geprüft wurden auch die
Zurückweisung unvollständiger Zeitüberlappung und fehlenden CPU-Fortschritts.
Die Integration hat die Intervalle und Beleganzahlen aller Release-Läufe
aus den Rohdaten überprüft.

## Ein interaktiver Auftrag hinter einem fertigen Worker

Ein gesonderter Hostversuch untersucht bereits aufgenommene Aufgaben. Eine
Hintergrundaufgabe mit Priorität 0 belegt den einzigen Reasoning-Platz. Ein
interaktiver Auftrag mit Priorität 3 wird fällig. Solange der
Hintergrundadapter rechnet, muss der interaktive Auftrag warten. Im früheren
Host hielt der fertige Worker seinen Platz auch nach seiner Antwort, bis
sein Besitzer wieder einen Turn im gewichteten Scheduler erhielt.

Seit Commit `474c770` kann der wartende Auftrag das Abholen eines fertigen
Workers anstoßen. Das Besitzerjournal prüft Kontrollzustand und Frist,
persistiert die Antwort und ordnet den Verbrauch der ursprünglichen Aufgabe
zu. Der nächste reguläre Turn dieser Aufgabe kann das gespeicherte Ergebnis
wiederverwenden. Bei direkter Zulassung greift das Verfahren für das
globale Workerlimit, einen belegten Adapter und beanspruchte Ressourcenpools.

| Hintergrundaufgaben | Takte bis zum interaktiven Adapteraufruf vor der Änderung | Takte danach |
| ---: | ---: | ---: |
| 1 | 11 | 3 |
| 4 | 38 | 3 |
| 8 | 74 | 3 |

Die Werte stammen aus je einem Vorher-/Nachher-Lauf mit demselben lokalen
Adapter und `max_jobs_per_tick=1`. Der Versuchsaufbau wartet auf die
Bestätigung, dass der Hintergrundadapter seine Antwort in die Prozess-Pipe
geschrieben hat, dann weitere 5 ms. Anschließend zählt er Ticks bis zum
beim interaktiven Adapter beobachteten Aufruf. Der Vergleich misst
Scheduler-Takte. Die Dauer eines Takts hängt von Host und Systemlast ab.

Zwei dauerhafte Regressionstests prüfen die Fälle mit acht
Hintergrundaufgaben, einmal mit einem globalen Workerplatz und einmal mit
einer einzigen Pool-Einheit. Beide prüfen zusätzlich die neun tatsächlich
bearbeiteten Aufgaben bei einem Budget von einem Versuch je Aufgabe. Ein
dritter Test verwendet zwei Journale am selben Host und überprüft das
Persistieren und Abrechnen durch den Besitzer. Die Reproduktion und die
Tests wurden unabhängig von der Hostkorrektur entwickelt.
[Integrationstests für die Prioritätsverteilung](../apps/adapter-host/tests/task_priorities.rs)

```bash
cargo test --locked -p arcs-host --test task_priorities
```

## Reichweite

Der Vergleich deckt wartende Prüfentscheidungen, eine interaktive CPU-Route
und parallele CPU-Solver einschließlich Statusabfragen unter Last ab.
Ein weiterer Versuch füllt die Aufnahmekapazität und speist beide
Prioritätsklassen über mehrere Wellen nach. Langzeitmessungen sowie
Messungen von VRAM, Modelltoken und Kosten stehen für TEST-12 noch aus.
[Mischlast, Prioritäten und Neustart](ZWISCHENBERICHT_2026-12-10_MISCHLAST.md)
