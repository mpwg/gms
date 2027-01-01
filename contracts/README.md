<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Jellyfin-Vertrag

Der Ausgangsstand verbindet [Server 12.4](https://github.com/jellyfin/jellyfin/releases/tag/v12.4)
mit der [OpenAPI-Beschreibung 12.4.0](https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json).
Die Datei [jellyfin.tsv](jellyfin.tsv) gibt für jede Methode und Pfadvorlage
die zugehörige Operations-ID, die Kennzeichnung veralteter Aufrufe und die
zuständige Teilaufgabe aus [#2](https://github.com/mpwg/gms/issues/2) an.

## Reproduzieren

Die folgenden Befehle im Projektstamm laden nur die veröffentlichte Schnittstelle.
Die Download-Datei bleibt ausserhalb des versionierten Projektbestands.

```sh
mkdir -p target/reference
curl -fsSL https://api.jellyfin.org/openapi/stable/jellyfin-openapi-12.4.json -o target/reference/jellyfin-12.4.json
printf '%s  %s\n' 02a6064916b7e08f1f1d8d7ffc1fb1c7623df0e378729fcd7fd353766868036e target/reference/jellyfin-12.4.json | shasum -a 256 -c -
cargo run --locked -p xtask --bin inventory -- target/reference/jellyfin-12.4.json contracts/jellyfin.tsv > target/inventory.json
cargo test --locked -p xtask --test inventory -- --ignored
```

Der Referenztest prüft 364 HTTP-Operationen auf 294 Pfaden, darunter
12 veraltete Aufrufe, und die Aufteilung auf 23 Teilaufgaben. Die
Offline-Tests prüfen veränderte Verträge mit eigenen Beispielen. Das
Inventar setzt den Status anfangs für jede Operation auf «ungeprüft».
Eine bestandene Zuordnungsprüfung belegt noch keine erfolgreiche Wiedergabe.

## Versionswechsel

1. [Aktuelles Release](https://github.com/jellyfin/jellyfin/releases/latest)
   mit dem erfassten Stand vergleichen und die passende Beschreibung
   versioniert speichern. Den vorherigen Stand für den Vergleich behalten.
2. Die Tabelle anhand der gemeldeten Differenzen aktualisieren. Die
   Spalten sind durch Tabulatoren getrennt. Jedes Paar aus Methode und
   Pfad braucht genau eine fachliche Zuständigkeit. Werden neue Issues
   aufgenommen, die erlaubten Nummern und die unabhängigen Erwartungen
   im Referenztest aktualisieren.
3. Dem Programm `inventory` die vorherige JSON-Datei als drittes Argument
   übergeben. Im Feld `changes` erscheinen neue und entfallene Operationen
   und geänderte Felder, auch hinter lokalen Schema-Verweisen. Externe
   Verweise werden nicht nachgeladen.
4. Rechte, Status, Header, Nutzdaten und Folgezustand an der unveränderten
   Serverversion prüfen. Zusätzliche WebSocket-Ereignisse, HLS-Segmente,
   Streaming-Adressen und ältere Clientrouten separat nachweisen. Nur
   bereinigte, synthetische Beispiele veröffentlichen.
