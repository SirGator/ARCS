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

Aufgabe und gemeinsam genutzter Dienst erhalten dieselbe Verbrauchsprobe in
einer SQLite-Transaktion. Wenn eine konkurrierende Buchung einen der beiden
Stände fortschreibt, liest der Core beide Stände erneut. Ein Schreibfehler
beim Dienst rollt auch die Änderung am Task-Zähler zurück. Die Rückgabe nennt
die tatsächlich gespeicherten Versionen beider Zähler. Die Transaktionsgrenze
umfasst die beiden Verbrauchsartefakte. Das Aufgabenjournal wird separat
fortgeschrieben.

Bei konkurrierenden Tasks zählt der Host einen fehlgeschlagenen Modellaufruf
erst, wenn der Worker den Reasoner aufgerufen hat. Warten auf einen
Ressourcenpool und lokale Ablehnungen erzeugen keine Verbrauchsprobe. Trifft
eine Antwort während einer Aufgabenpause ein, bucht der Host sie beim Abholen.
Beim Fortsetzen liest die Aufgabe das gespeicherte Ergebnis. Die Tests
vergleichen die Zählerstände mit den tatsächlich im Adapter eingegangenen
Aufrufen, auch nach einem Neustart mit gespeichertem Fehler.

Der Freigabebeleg trägt den Zweck der Anfrage. Seine Herkunft nennt die
freigegebenen Kontextversionen und die tatsächlich verwendeten Versionen der
Prüfberichte, Entscheidungen und Messungen. Bei konkurrierenden Anfragen
vergleicht der Store die vorige Belegversion innerhalb der Schreibtransaktion.
Auch ein späterer leerer Beleg erbt die Schutzstufe seiner Vorgängerversion.

## Wie viele Aufrufe einen Messwert liefern

Für CTX-07 zählt der Core in `arcs.resource_usage.v2`, wie viele Proben
Ausgabetoken, Laufzeit oder Kosten melden. Ein Hosttest ruft vier externe
Adapter auf. Einer meldet 13 Token, einer meldet ausdrücklich null, einer
lässt die Angabe aus und ein Aufruf schlägt fehl. Für den
gemeinsamen Dienst ergeben sich 13 gemeldete Ausgabetoken aus zwei von
vier Aufrufen. Alle vier haben eine gemessene Laufzeit, keiner einen
Geldbetrag. Der Test vergleicht jede Laufzeit mit dem zugehörigen
Versuchsbeleg und prüft nach einem Neustart die unveränderten Zählerstände.
[Hosttest zur Ressourcenmessung](../apps/adapter-host/tests/resource_usage.rs)

Das Upgrade führt vorhandene Artefaktidentitäten und Versionsnummern fort.
Alte Summen stehen weiter zur Verfügung. Die Zahl der alten Proben erscheint
in `legacy_samples`, weil aus einer Summe die Zahl der einzelnen Meldungen
nicht folgt. Im CLI-Test mit einem von einem V1-Host geschriebenen Store
blieb der bestehende Auftrag beim Neustart bei einem Aufruf. Nach einem
weiteren Auftrag enthielt der Dienst zwei Proben, darunter eine Altprobe
und eine neu erfasste Laufzeit.

Die lesende Core-Budgetprüfung meldet `incomplete`, wenn für eine
begrenzte Dimension Proben fehlen. Sie gibt die Dimension, die Zahl der
beobachteten Werte und die Gesamtzahl der Proben an. Überschreitet schon
die bekannte Summe eine Grenze, meldet sie `exceeded`. Die Entscheidung,
ob ein weiterer Aufruf starten darf, trifft weiterhin das Aufgabenjournal
anhand der gebundenen Beträge.

Der Statusbeleg `arcs.information_release.v2` übernimmt die Abdeckung der
freigegebenen Messversion. Ein neuer Beleg über eine ältere Messung kann
deren Gesamtsumme und die Anzahl alter Proben ausweisen. Bei gesperrtem
Zweck oder teilweise sichtbarer Aufgabe fehlt das gesamte Estimate.
[Freigabetests zur Messabdeckung](../crates/arcs-core/src/runtime/release/coverage_tests.rs)

## Aufgabenbudgets vor dem Solveraufruf

Ein explizites `task_budget` der Route begrenzt die Reasoning-Versuche einer
Task-Sequenz. Das Journal schreibt die Reservierung und die Zuordnung zur
Request-ID in einer Transaktion. Vor einer freigegebenen Goal-Aktion prüft der
Host dort auch den Platz für die Bewertung ihrer Wirkung. Eine unzureichende
Reserve führt zum Aufgabenstatus `budget_exhausted`.

Zu einem bestätigten Ergebnis verrechnet der Host die gemeldeten Ausgabetoken
und die gemessene Zeit. Ein fehlgeschlagener oder unterbrochener Aufruf
behält seine reservierte Obergrenze für unbelegte Werte. Muss ein verwaister
Aufruf erneut gesendet werden, bindet das Journal die neue Reservierung an
die Version des vorausgegangenen Dispatchs. Wiederholte Scheduler-Abfragen
derselben Reservierung belasten das Budget einmal. Bei einem bereits
gespeicherten Erfolg kann der Host die Abrechnung mit dem zum Ergebnis
gehörenden Versuchsbeleg nachholen.

Die Budgetgrenze gilt pro Aufgabe einschließlich ihrer eigenen Fallbacks.
Generierte Kinder nutzen das Budget ihrer jeweiligen Routenvorlage. Ein
zusätzlich eingestelltes `max_reasoning_requests` zählt die unterschiedlichen
Anfragen des gesamten Plans. Routen ohne explizites `task_budget` behalten
beim Öffnen vorhandener Journale ihre bisherige Bedeutung.
[Einstellungen und Beispiel](../apps/adapter-host/README.md#kumulatives-reasoning-budget-einer-aufgabe)

## Prüfung und Arbeitsteilung

| Auftrag | Umsetzung | Prüfung |
| --- | --- | --- |
| Zweck und Schutzstufe der Ergebnisse prüfen | Codex, Core-Freigabedienst und `release/purpose_tests.rs` | Teilfreigabe nach Zweck, gesperrte Operationsverweise, Wiederöffnen des Stores |
| Nachweise für abgeschlossene Operationen prüfen | Codex, `release/evidence.rs` und `release/evidence_tests.rs` | Zustimmungen, Ablehnungen, veraltete oder unverbundene Nachweise und erneute Abfrage nach Neustart |
| Verbrauch der Runtime zuordnen | Codex, Ressourcenmessung im Core und Adapterhost | Gleiche Tasknummer in zwei Runtimes, Altdaten, Schutz des Zählerstands und gespeicherter Messbeleg |
| Task- und Dienstverbrauch gemeinsam buchen | Codex, `ResourceMeter::record_task_and_service` und Ressourcenmeldungen des Hosts | Fehler beim zweiten Schreiben, konkurrierende Tasks, Summen und Versionskennungen nach Neustart |
| Kumulatives Reasoning-Budget durchsetzen | Codex, Routenkonfiguration, Dispatch und Journal | Budgetreservierung vor externem Aufruf und vor der Bewertung einer Goal-Wirkung |
| Angerechnete Mengen in der Taskqueue zeigen | Codex, `task_runtime/queue.rs` und Journal | Gemeinsame Summenabfrage mit der Zulassung, unveränderte Anzeige nach Neustart und getrennte Plankinder |
| Aufgabenbudget unabhängig prüfen | Codex, `tests/task_work_budget.rs` | Getrennte Aufgaben, Planvorlagen, Fehlversuche, ausstehende Bestätigung beim Neustart und Zustellung an den Adapter |
| CLI und Belegversionen integrieren | Codex, CLI, Host- und Core-Tests | Gast und berechtigte Rolle am laufenden Host, vier gleichzeitige Anfragen und engere Folgesicht |

Die Tests sind mit `cargo test --locked -p arcs-core --lib runtime::release`, `cargo test --locked -p arcs-core --lib runtime::resources`
und `cargo test --locked -p arcs-host --test status_view --test resource_usage`
ausführbar. Die Aussage über Zweckbindung gilt für die hier gelesenen
Artefakte und ihre direkten Bindungen. Die ersten CPU-Messungen für TEST-12 stehen im
[Vergleich gemeinsamer und getrennter Hosts](ZWISCHENBERICHT_2026-12-10_KONTEXTVERGLEICH.md).
