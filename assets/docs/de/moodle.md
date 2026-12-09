# Moodle

Schrumbi holt neue Folien und Übungsblätter aus deinen Moodle-Kursen und legt sie in deine Ordner. {key:goMoodle} öffnet die Seite.

## Anmelden

Gib die Adresse deines Moodle, deinen Benutzernamen und dein Passwort ein und klicke {ui:Anmelden}.

````example Moodle-Adresse
moodle.uni-beispiel.de
````

- Hast du einen Moodle-Kalender abonniert, steht die Adresse schon da.
- Das Passwort geht nur einmal an dein Moodle und wird nicht gespeichert. Schrumbi merkt sich nur den Schlüssel, den Moodle zurückgibt, außerhalb deines Studienordners.
- Leitet dein Moodle dich zum Anmelden auf eine Seite der Uni weiter, nimm {ui:Mit Schlüssel anmelden}. {ui:Schlüssel-Seite öffnen} bringt dich zum Schlüssel; kopiere den bei „Moodle mobile web service“ und füge ihn ein.
- {ui:Abmelden} im Menü oben rechts löscht den Schlüssel. Geladene Dateien bleiben.

## Neue Dateien laden

Die Liste zeigt nur, was du noch nicht hast, nach Kurs und neueste zuerst. Hat ein Kurs viele neue Dateien, siehst du die neuesten fünf; {ui:%@ weitere zeigen} klappt den Rest auf.

| Aktion | Wirkung |
|---|---|
| {ui:Alle %@ laden} | lädt alles Neue auf einmal |
| {ui:Laden} in der Zeile, Doppelklick oder {key:return} | lädt die gewählte Datei |
| Kästchen vor der Datei | wählt sie mit aus; dann lädt {ui:%@ ausgewählte laden} nur die Auswahl |
| {key:shift-return} | lädt sie an den anderen Ort |
| {key:space} | markiert die Datei oder klappt den Kurs |
| {key:shift-down} / {key:shift-up} | erweitert die Auswahl |
| {key:shift-return} auf einem Kurs | lädt alles Neue dieses Kurses |
| {key:cmd-a} | wählt alle sichtbaren neuen Dateien |
| {key:left} / {key:right} | klappt einen Kurs zu oder auf |
| {key:escape} | hebt die Auswahl auf |

- Unter dem Titel steht, wohin neue Dateien kommen. Klick auf {ui:die Inbox} und wähle {ui:Gleich in die Ordner der Module}; dann kommen sie in den Material-Ordner ihres Moduls.
- Das klappt für Kurse, die einem Modul zugeordnet sind. Klick in der Kurszeile auf {ui:Modul zuordnen} oder Rechtsklick auf den Kurs. Ohne Zuordnung landet die Datei in der Inbox.
- Ein Klick auf den Modulnamen am Kurs ändert die Zuordnung oder hebt sie auf ({ui:Zuordnung aufheben}).
- Schrumbi überschreibt nie: liegt schon eine Datei mit dem Namen da, bekommt die neue eine Nummer.
- Ein Laden ist ein Schritt, den du rückgängig machen kannst.
- Unten steht, wann Schrumbi zuletzt nachgesehen hat; der Pfeil daneben prüft sofort.
- Laden, Aktualisieren, der Ort für neue Dateien, „Bereits geladene zeigen“ und Abmelden gibt es auch in der Befehlspalette unter „Moodle“.

## Schon geladen

Geladene Dateien verschwinden aus der Liste. Ist alles geladen, steht da {ui:Alles geladen.}; {ui:Bereits geladene zeigen (%@)} unten rechts holt sie zurück.

- Als geladen gilt auch eine Datei, die mit gleichem Namen und gleicher Größe schon in der Inbox oder im Modulordner liegt.
- Ändert jemand die Datei in Moodle, erscheint sie wieder mit {ui:Neue Fassung}. Die neue Fassung bekommt das Datum im Namen, die alte bleibt liegen.

````example Neue Fassung
Folien 03 (2026-12-09).pdf
````

## Über das Uni-Netz

Geht Moodle nur auf dem Campus oder mit VPN? Dann nutzt Schrumbi den Zugang deiner Uni, nur für Moodle. Der Rest deines Computers bleibt, wie er ist. Unter der Anmeldung oder im Menü oben rechts: {ui:Über das Uni-Netz verbinden…}.

1. WireGuard-Datei hineinziehen, auswählen oder eine Proxy-Adresse einfügen.
2. {ui:Verbinden} klicken. Schrumbi prüft, ob Moodle antwortet, und speichert erst dann.

````example Proxy-Adresse
socks5://proxy.uni-beispiel.de:1080
````

| Zugang | Geht |
|---|---|
| WireGuard (.conf) | ja, eingebaut |
| SOCKS5- oder HTTP-Proxy | ja, eingebaut |
| OpenVPN, Cisco AnyConnect, IPsec | nur für den ganzen Computer: VPN wie gewohnt einschalten |

- Schlüssel und Passwörter liegen geschützt außerhalb deines Studienordners. Die Datei selbst wird nicht kopiert.
- Die Verbindung steht nur, solange Schrumbi mit Moodle spricht, und schließt nach einer stillen Minute.
- {ui:Verbindung testen} prüft sie jederzeit, {ui:Entfernen} löscht den Zugang.
- {ui:In Moodle öffnen} startet deinen Browser; der nutzt diesen Zugang nicht.
