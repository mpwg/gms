<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Géhri Media Server

## Projektgrenzen

- GMS ist eine eigenständige Cleanroom-Implementierung für Filme und Serien. Nutze veröffentlichte Schnittstellen, Dokumentation und beobachtbares Verhalten unveränderter Programme mit eigenen Testdaten. Übernimm keinen fremden Implementierungscode. Dokumentiere Quelle, Version und erwartetes Verhalten je Kompatibilitätstest.
- Orientiere dich an der aktuellen stabilen Jellyfin-API. Ergänze ältere Aufrufe gezielt für nachgewiesene Clientanforderungen. Prüfe Infuse, Plezy, Sonarr, Radarr, Seerr und Bazarr ohne Änderungen an diesen Anwendungen.
- Der Rust-Server, der eigenständige Rust-Transcoder und PostgreSQL laufen in Docker. Die Weboberfläche dient ausschliesslich der Administration. Halte Medien und Plex-Quellen beim Import schreibgeschützt.
- GitHub Issues sind öffentlich. Verwende synthetische Beispiele. Halte private Infrastruktur, persönliche Daten, Tokens, Datenbankkopien und unbereinigte Protokolle aus Repository, Issues und Testdaten heraus.

## Rust-Workspace

- Halte `apps/gms-server` und `apps/gms-transcoder` einzeln baubar. Die beiden Programme hängen weder voneinander noch von den Prüfwerkzeugen ab.
- Lege nur gemeinsam verwendete Schnittstellentypen in `crates/gms-types` ab. Projektprüfungen gehören in `xtask`.
- Verwende die gemeinsame `Cargo.lock` und prüfe beide Ziele mit `--locked`. Die Befehle stehen in [README.md](README.md).

## Sprachen

- Schreibe Anwendungslogik, Server, Transcoder, Werkzeuge, Prüfprogramme, Automatisierungslogik und Tests in Rust. Rendere die Administration in Rust als HTML mit CSS. Nutze Formulare und die Funktionen des Browsers, wo sie ausreichen.
- Kein handgeschriebenes JavaScript, auch nicht inline, in Konfigurationen, Skripten oder Tests. TypeScript nur für tatsächlich notwendige Browserinteraktionen. Begründe den Bedarf im jeweiligen Issue oder Review. Verwende dafür Bun und die neueste stabile TypeScript-Version. Erzeugte Browserdateien sind ausschliesslich Build-Ausgaben.
- Verwende für Schemata und deklarative Dateien die jeweils nötige Syntax, etwa SQL, TOML oder YAML. Halte Geschäftslogik und Berechtigungsprüfungen in Rust.

## Medienverarbeitung und Abhängigkeiten

- Implementiere die für GMS benötigte Medienverarbeitung in Rust. Kein FFmpeg oder ffprobe als Prozess, keine libav-Bibliotheken, keine FFmpeg-Wrapper und kein versteckter Rückfall darauf. Das gilt auch für Analyse, Vorschaubilder, Remux, Transcoding, Segmentierung und die Erzeugung von Testdaten.
- Bevorzuge durchgängig reine Rust-Abhängigkeiten. Prüfe direkte und transitive Abhängigkeiten, aktivierte Features, Build-Skripte, native Verknüpfungen und ausgelieferte Images. Beurteile den tatsächlichen Codepfad einer Bibliothek. Ein Rust-Wrapper um einen C-Codec erfüllt das Ziel nicht.
- Nutze geeignete Rust-Bausteine nach Prüfung oder implementiere fehlende Funktionen als abgegrenzte Rust-Module anhand öffentlicher Spezifikationen. Erhalte bei Direct Play die Originaldatei. Prüfe Erkennung, unveränderte Weitergabe, Dekodierung und Kodierung getrennt je Format und Profil.
- Trenne externe Infrastruktur und unvermeidbare Betriebssystem- oder GPU-Treiberschnittstellen vom Rust-Anwendungscode. Isoliere solche Grenzen, begründe jede native Abhängigkeit und dokumentiere die getesteten Fähigkeiten. Melde fehlende Codec-Unterstützung offen.

## Lizenz und Dateiköpfe

- GMS steht unter der GNU Affero General Public License, Version 3 oder später. Verwende in eigenen Paketmanifesten und im Projekt den exakten SPDX-Ausdruck `AGPL-3.0-or-later`.
- Jede eigene, von Hand gepflegte und kommentierbare Datei erhält direkt am Anfang `SPDX-License-Identifier: AGPL-3.0-or-later` in gültiger Kommentarsyntax. Das gilt auch für Tests, Migrationen, Dokumentation und Konfiguration. Technisch notwendige erste Zeilen wie Shebang oder Dockerfile-Parserdirektive bleiben davor.
- Beispiele sind `// SPDX-License-Identifier: AGPL-3.0-or-later` für Rust und TypeScript sowie `-- SPDX-License-Identifier: AGPL-3.0-or-later` für SQL. In Markdown verwende den HTML-Kommentar am Anfang dieser Datei.
- **Keine Begleitdateien** wie `*.license` anlegen. Formate ohne Kommentarsyntax, Binärdaten, generierte Dateien, Lockdateien und unveränderte Lizenztexte von der Headerprüfung ausnehmen. Dokumentiere die Ausnahmen zentral im Prüfwerkzeug. Bewahre Lizenzangaben Dritter unverändert.
- Prüfe bei Releases auch die Lizenzen ausgelieferter Abhängigkeiten, Medienmodule und Treiberkomponenten. Stelle den zur laufenden Version gehörenden Quellcode samt Bauanleitung für Netzwerknutzer zugänglich bereit.

## Arbeitsweise und Skills

Lies die einschlägigen Skills vor dem jeweiligen Arbeitspaket. Verwende die installierten Skills nach Namen. Die folgenden Regeln gelten auch in einer Umgebung ohne diese Skills.

- `rust-skills-map` ordnet Rust-Entscheidungen den passenden Fachskills zu. Nutze etwa `type-driven-design` für IDs und Zustände, `rust-serde` an der API-Grenze, `async-rust` für asynchrone Abläufe, `rust-testing` für Testformen und `rust-code-review` zur Prüfung von Spezifikation und Codequalität.
- `test-driven-development` gilt für Funktionen, Fehlerbehebungen und Verhaltensänderungen. Sichere vor Refactorings das betroffene Verhalten ab.
- `delegate-work-efficiently` gilt für Planung, Recherche, Analyse und Dokumentation. Trenne unabhängige Fragen und prüfe Ergebnisse gegen die Originalquellen.
- `delegate-coding-efficiently` gilt für Implementierung, technische Tests und Fehleranalyse. Vereinbare gemeinsame Schnittstellen vor paralleler Arbeit. Weise Pakete nach Verhalten und getrennten Schreibbereichen zu. Koordiniere Änderungen an gemeinsamen Dateien, Migrationen und Lockdateien nacheinander.

### Delegation

- Delegiere nur bei erkennbarem Nutzen. Bündle eng gekoppelte Änderungen. Nur der Hauptagent vergibt Arbeit. Starte neue Subagenten in Codex mit `fork_turns="none"`. Wenn Kontextisolation unmöglich ist, bearbeite das Paket selbst.
- Gib Ziel, Abnahmekriterien, Zuständigkeit, Grenzen, nötige Eingaben und Prüfungen mit. Ergänze jeden Auftrag um den folgenden Hinweis.

  > Du bearbeitest dieses Paket und berichtest an den Hauptagenten. Starte keine weiteren Agenten. Du darfst zusätzliche Delegation mit Teilaufgabe und Nutzenbegründung vorschlagen. Der Hauptagent entscheidet und beauftragt.

- Der Hauptagent prüft Status, Ergebnis, Nachweise, Unsicherheiten und das Zusammenspiel der Änderungen. Er koordiniert Veröffentlichungen und bewahrt fremde Änderungen. Ein Teilauftrag erweitert keine Berechtigungen.

### Testgetriebene Entwicklung

1. Benenne die konkrete Regression und schreibe zuerst einen kleinen Test für beobachtbares Verhalten. Lies für neue oder geänderte Tests auch `writing-good-tests.md` aus dem TDD-Skill, sofern vorhanden.
2. Führe ihn aus und prüfe, dass er wegen des fehlenden Verhaltens fehlschlägt. Ein kaputter Testaufbau zählt nicht. Schreibe erst danach den minimalen Produktionscode.
3. Prüfe den einzelnen Test und die gesamte Projekttestsuite. Vereinfache den Code erst bei grünen Tests und prüfe erneut. Melde fehlgeschlagene oder ausgelassene Prüfungen konkret.
4. Verwende reproduzierbare Testdaten und unabhängig ermittelte Erwartungen. Trenne lokale Tests von Integrationsprüfungen gegen echte Dienste, Apps und Hardware. Nenne beim Abschluss die geprüften Versionen und die verbleibenden Grenzen.

## Abhängigkeiten und Abschluss

- Verwende immer die neuesten stabilen Abhängigkeiten. Prüfe vor Änderungen alle betroffenen Ökosysteme einschliesslich Rust, Bun, TypeScript, Build- und Testwerkzeugen, Container-Basisimages und Laufzeitkomponenten auf Updates. Berücksichtige neue Hauptversionen, passe Schnittstellen und Migrationen an und aktualisiere die zugehörigen Lockdateien. Benenne jede unvermeidbare ältere Version samt aktuellem Ziel und konkretem Hindernis.
- Verwende immer die neueste stabile TypeScript-Version. Bevorzuge Bun, wo kompatibel. Prüfe TypeScript separat vom Bundling.
- Führe nach Updates und vor Abschluss die relevanten Builds, Format-, Lint-, Typ- und Lizenzprüfungen sowie die vollständigen Tests aus. Nutze die im Projekt definierten Befehle und die konfigurierten Lintstufen. Dokumentiere fehlende Voraussetzungen.
- **Während der Hauptentwicklung regelmässig committen und pushen.** Committe jeden abgeschlossenen, geprüften Schritt mit Bezug zum jeweiligen GitHub Issue. Pushe die geprüften Commits zeitnah auf den zugehörigen Arbeitsbranch und prüfe den Stand auf dem Remote. Halte fremde Änderungen aus den Commits heraus. Bei Konflikten den Verlauf erhalten und die Zusammenführung erneut testen.
- Arbeite bis auf Widerruf auf `main` und pushe die geprüften Schritte direkt auf `origin/main`. Übernimm Änderungen anderer vor dem Push unter Erhalt des Verlaufs.
- **Codex immer als Co-Autor eintragen.** Ergänze in jedem von Codex erstellten Commit nach einer Leerzeile den Git-Trailer `Co-authored-by: Codex <noreply@openai.com>`. Behalte die konfigurierte Autorenschaft und weitere Co-Autoren bei. Prüfe den Trailer vor dem Push.
- Ein Push ist keine Freigabe für Änderungen an produktiven Diensten. Für deren Umstellung gilt der erteilte Betriebsauftrag.
