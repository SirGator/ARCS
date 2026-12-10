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

## Reichweite

Der Versuch bildet wartende Prüfentscheidungen und die Bearbeitung zusätzlicher
CPU-Aufgaben mit einem aktiven Solver ab. Für die vollständige Abnahme von TEST-12 stehen Messungen
mit gleichzeitig aktiven Solvern, der Fairness bei gemischten Prioritäten,
VRAM, Modelltoken und Kosten noch aus. Die Rohwerte dienen dem Vergleich auf derselben Maschine.
