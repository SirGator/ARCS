# Arbeitsstände im laufenden Host abfragen

Am 10. Dezember 2026 wurde der Statuspfad aus CTX-09 und CTX-10 vom
Kommandozeilenaufruf bis zum gespeicherten Freigabebeleg überprüft.

Der CLI-Befehl öffnet eine eigene Verbindung zum Core-Store. Dadurch kann er
einen Arbeitsstand abfragen, während der Host das Journal hält und ein Adapter
arbeitet. Die Antwort enthält ein einziges Feld `status`.
[Aufruf und Beispielanfrage](../apps/adapter-host/README.md#arbeitsstände-abfragen)

Für einen freigegebenen Kontext prüft der Core den Verwendungszweck und die
Schutzstufe sowohl der Quellen als auch der gebundenen Operationsergebnisse.
Bei einer Teilsicht entfallen die betreffenden Operationen, freie Wartehinweise
und der Verbrauch der gesamten Aufgabe. Ein abgeschlossener Kontext erhält
`evidenced`, wenn für das Ergebnis einer erfolgreich beendeten Operation ein
zulässiger, positiver Prüfbericht vorliegt. Eine vorhandene Entscheidung muss
die betroffene Version auf Basis dieses Prüfberichts freigeben. Maßgeblich
sind jeweils die jüngsten gespeicherten Belege zur Ergebnisversion.

Für CTX-07 verwendet der Host beim Buchen einer Probe die Kennung der Runtime
und die laufende Nummer der Aufgabe. Alte Task-Zähler, die nur eine Nummer
enthalten, bleiben im Store über den bisherigen Schlüssel lesbar. Ihre
Zuordnung zu einer Runtime ist unbestimmt. Das Feld `estimates` berücksichtigt
daher ausschließlich eindeutig zugeordnete Messungen.

Der Freigabebeleg trägt den Zweck der Anfrage. Seine Herkunft nennt die
freigegebenen Kontextversionen und die tatsächlich verwendeten Versionen der
Prüfberichte, Entscheidungen und Messungen. Bei konkurrierenden Anfragen
vergleicht der Store die vorige Belegversion innerhalb der Schreibtransaktion.
Auch ein späterer leerer Beleg erbt die Schutzstufe seiner Vorgängerversion.

## Prüfung und Arbeitsteilung

| Auftrag | Umsetzung | Prüfung |
| --- | --- | --- |
| Zweck und Schutzstufe der Ergebnisse prüfen | Codex, Core-Freigabedienst und `release/purpose_tests.rs` | Teilfreigabe nach Zweck, gesperrte Operationsverweise, Wiederöffnen des Stores |
| Nachweise für abgeschlossene Operationen prüfen | Codex, `release/evidence.rs` und `release/evidence_tests.rs` | Zustimmungen, Ablehnungen, veraltete oder unverbundene Nachweise und erneute Abfrage nach Neustart |
| Verbrauch der Runtime zuordnen | Codex, Ressourcenmessung im Core und Adapterhost | Gleiche Tasknummer in zwei Runtimes, Altdaten, Schutz des Zählerstands und gespeicherter Messbeleg |
| CLI und Belegversionen integrieren | Codex, CLI, Host- und Core-Tests | Gast und berechtigte Rolle am laufenden Host, vier gleichzeitige Anfragen und engere Folgesicht |

Die Tests sind mit `cargo test --locked -p arcs-core --lib runtime::release`
und `cargo test --locked -p arcs-host --test status_view --test resource_usage`
ausführbar. Die Aussage über Zweckbindung gilt für die hier gelesenen
Artefakte und ihre direkten Bindungen. Der Ressourcenvergleich aus TEST-12
steht weiterhin aus.
