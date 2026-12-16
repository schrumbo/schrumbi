# Moodle

Schrumbi holt neue Folien und Übungsblätter aus deinen Moodle-Kursen und legt sie in deine Ordner. {key:goMoodle} öffnet die Seite.

## Anmelden

Gib die Adresse deines Moodle, deinen Benutzernamen und dein Passwort ein und klicke {ui:Anmelden}.

````example Moodle-Adresse
moodle.uni-beispiel.de
````

- Hast du einen Moodle-Kalender abonniert, steht die Adresse schon da.
- Die Adresse muss mit „https“ beginnen, damit dein Passwort geschützt übertragen wird.
- Das Passwort geht nur einmal an dein Moodle und wird nicht gespeichert. Schrumbi merkt sich nur den Schlüssel, den Moodle zurückgibt, außerhalb deines Studienordners.
- Leitet dein Moodle dich zum Anmelden auf eine Seite der Uni weiter, nimm {ui:Mit Schlüssel anmelden}. {ui:Schlüssel-Seite öffnen} bringt dich zum Schlüssel; kopiere den bei „Moodle mobile web service“ und füge ihn ein. Steht dort keiner, melde dich einmal in der Moodle-App an.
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
- Unten steht, wann Schrumbi zuletzt nachgesehen hat.
- Laden, Aktualisieren, der Ort für neue Dateien, „Bereits geladene zeigen“ und Abmelden gibt es auch in der Befehlspalette unter „Moodle“.

## Aktualisieren

{ui:Aktualisieren} oben fragt Moodle sofort nach allem: Dateien und, wenn eingeschaltet, Abgaben und Neues. {key:refresh} macht dasselbe. Danach sagt ein Kasten, was dabei herauskam.

````example Ergebnis
Aktualisiert · 14:32
Dateien: 3 neue Dateien
Abgaben und Neues: 1 neue Aufgabe, 1 neue Note
````

- Klappt etwas nicht, steht dort, was und warum, zum Beispiel ein Kurs, den Moodle gerade nicht herausgibt, oder dass dein Moodle etwas nur im Browser erlaubt. Der Stand von vorhin bleibt dann erhalten.
- Ist die Anmeldung abgelaufen, bietet der Kasten {ui:Neu anmelden} an.
- Auch ohne Klick schaut Schrumbi alle halbe Stunde nach, solange die App läuft.

## Schon geladen

Geladene Dateien verschwinden aus der Liste. Ist alles geladen, steht da {ui:Alles geladen.}; {ui:Bereits geladene zeigen (%@)} unten rechts holt sie zurück.

- Als geladen gilt auch eine Datei, die mit gleichem Namen und gleicher Größe schon in der Inbox oder im Modulordner liegt.
- Ändert jemand die Datei in Moodle, erscheint sie wieder mit {ui:Neue Fassung}. Die neue Fassung bekommt das Datum im Namen, die alte bleibt liegen.

````example Neue Fassung
Folien 03 (2026-12-09).pdf
````

## Abgaben

Schrumbi kann deine Aufgaben aus Moodle zeigen und sie direkt abgeben. Das ist aus, bis du es einschaltest: im Menü oben rechts {ui:Abgaben einschalten} oder in den Einstellungen {ui:Abgaben aus Moodle}.

Dann hat die Seite drei Teile: {ui:Dateien}, {ui:Abgaben} ({key:goMoodleTasks}) und {ui:Neues} ({key:goMoodleNews}).

- Die Fristen stehen auch in der Übersicht und im Semester, mit einer kleinen Wolke. Schrumbi schreibt dafür nichts in deinen Studienordner.
- Hast du den Moodle-Kalender abonniert, ersetzt die Aufgabe den Kalendereintrag; Notizen und Status bleiben.
- {ui:Abgeben} bei einer Frist führt hierher.

| Zustand | Heißt |
|---|---|
| {ui:Entwurf} | liegt in Moodle, ist aber noch nicht abgegeben |
| {ui:Abgegeben} | Moodle hat die Abgabe bestätigt |
| {ui:Bewertet} | Note und Feedback sind da |
| {ui:Noch möglich} | Frist vorbei, Moodle nimmt aber noch an |
| {ui:Geschlossen} | nichts geht mehr |

### Fristen mit Vorsicht

Moodle-Fristen sind oft nur Platzhalter. Deshalb warnt Schrumbi erst rot, wenn du die Aufgabe angefasst hast: Status gesetzt, Datei zugeordnet, eigene Frist oder etwas in Moodle hochgeladen.

| Aktion | Wirkung |
|---|---|
| {ui:Entfällt · nichts abzugeben} am Zeilenende (beim Darüberfahren), im Rechtsklick oder im Menü {ui:Mehr} | nichts abzugeben, keine Warnung; {ui:Wieder offen} holt sie zurück |
| {ui:Eigene Frist…} oder Eintrag auf einen Tag ziehen | dein Datum gilt, das von Moodle steht daneben |
| {ui:Fristen dieses Kurses} → {ui:Nur als Hinweis} | Fristen des Kurses sind optional und verschwinden, wenn sie vorbei sind |
| {ui:Fristen dieses Kurses} → {ui:Nicht einplanen} | Fristen stehen nur hier unter {ui:Abgaben} |

- Ändert Moodle eine Frist, für die du ein eigenes Datum hast, bleibt deins. Schrumbi zeigt die Änderung mit {ui:Übernehmen} und ×.
- Aufgaben ohne Frist stehen unter {ui:Ohne Frist}. Mit einer eigenen Frist kommen sie in die Planung.
- Abgegebene, bewertete und entfallene Aufgaben stehen unter {ui:Vorbei (%@)}, die zuletzt abgegebene oder bewertete zuerst. Zugeklappt siehst du die drei neuesten. Gerade abgegeben bleibt die Aufgabe an ihrem Platz, bis du eine andere wählst.
- Ist in einem Kurs oft nichts abzugeben, fragt Schrumbi einmal oben in der Liste. × fragt nie wieder.

### Abgeben

1. Dateien hineinziehen oder {ui:Dateien wählen …} ({key:addSubmissionFiles}). {ui:Passt vielleicht} schlägt passende Dateien aus dem Modul vor.
2. Reihenfolge per Ziehen am Griff, {ui:Entfernen} mit ×. Für Text: {ui:Text schreiben}.
3. {ui:Abgeben} ({key:submitAssignment}). Schrumbi fragt einmal mit Aufgabe, Dateien und Frist; verlangt Moodle eine Erklärung, steht sie zum Abhaken da.

- Typ, Größe und Anzahl prüft Schrumbi vorher; was nicht passt, steht in der Zeile, und {ui:Abgeben} bleibt aus.
- {ui:Als Entwurf sichern} ({key:saveSubmissionDraft}) lädt hoch, ohne abzugeben.
- Erfolg meldet Schrumbi erst, wenn Moodle die Abgabe zurückgemeldet hat.
- Während des Hochladens gibt es {ui:Abbrechen}; dann ändert sich in Moodle nichts, und {ui:Noch einmal} versucht es erneut.
- Was du auswählst oder tippst, bleibt gespeichert, auch offline oder nach einem Absturz.
- Das Auge zeigt eine Datei im Vorschaufenster, ebenso Doppelklick, {key:space} auf der Zeile oder Rechtsklick → {ui:Vorschau}. Dort steht auch {ui:Mit Standard-App öffnen}. Das gilt für deine Dateien, die in Moodle und die Feedbackdateien.
- Dateien, die du einer Moodle-Frist zuordnest, stehen schon in der Abgabe, solange du sie nicht geändert hast und in Moodle nichts liegt. Zuordnen: Datei auf die Frist ziehen, {ui:Datei zuordnen…} an der Frist, Rechtsklick auf die Datei → {ui:Abgabe zuordnen} oder in der Palette. Hebst du die Zuordnung auf, verschwindet die Datei wieder. Abgegeben wird erst nach deiner Bestätigung.
- {ui:Abgabe ändern} und im Menü {ui:Abgabe entfernen} oder {ui:Entwurf entfernen}, solange Moodle es erlaubt. Deine Dateien und dein Text bleiben danach hier als Entwurf.
- Erlaubt dein Moodle das Abgeben nur im Browser, steht das da, mit {ui:In Moodle öffnen}.

### Kommentare und Feedback

- Unter der Abgabe stehen die Kommentare; {ui:Kommentar schreiben …}, {key:return} sendet.
- Feedbackdateien holt {ui:Laden} in den Abgabeordner, danach {ui:Öffnen}.
- Hat ein Fach noch keine Note, bietet Schrumbi die erste Note aus seinem Kurs einmal für deine Leistungen an: {ui:Übernehmen} oder ×. Ohne Klick ändert sich nichts.

## Neues

{ui:Neues} sammelt Kommentare, Feedback, Noten, neue Aufgaben, geänderte und nahe Fristen und die Mitteilungen von Moodle. Ein Klick führt hin und markiert es gelesen; {ui:Alle gelesen} ({key:markAllRead}) markiert alles.

- Die Zahl an „Moodle“ in der Seitenleiste zählt Ungelesenes.
- Systemmitteilungen schaltest du je Art in den Einstellungen unter {ui:Aus Moodle}. An sind Kommentare, Feedback und Noten; eine Note steht nie in der Mitteilung.
- Schrumbi sieht etwa alle halbe Stunde nach, still im Hintergrund. Braucht das Uni-Netz dich, wartet es, bis du die Moodle-Seite öffnest.
- Ohne Verbindung bleibt der letzte Stand lesbar.

## Über das Uni-Netz

Geht Moodle nur auf dem Campus oder mit VPN? Dann nutzt Schrumbi den Zugang deiner Uni, nur für Moodle. Der Rest deines Computers bleibt, wie er ist. Unter der Anmeldung oder im Menü oben rechts: {ui:Über das Uni-Netz verbinden…}. Ist ein Zugang gespeichert, heißt der Menüpunkt {ui:Uni-Netz-Zugang…}.

1. Datei hineinziehen, auswählen oder die Adresse einfügen.
2. Uni-Benutzername und Passwort eingeben, wenn Schrumbi danach fragt, und {ui:Verbinden} klicken. Schrumbi prüft, ob Moodle antwortet, und speichert erst dann.

````example Adressen
socks5://proxy.uni-beispiel.de:1080
vpn.uni-beispiel.de
````

| Zugang | Geht |
|---|---|
| WireGuard-Datei (.conf), auch von eduVPN | ja, eingebaut |
| SOCKS5- oder HTTP-Proxy | ja, eingebaut |
| OpenVPN-Datei (.ovpn mit allem darin) | macOS und Linux mit OpenVPN 2.7 oder neuer |
| Cisco-AnyConnect-Profil oder VPN-Adresse, GlobalProtect, Pulse, Fortinet | macOS und Linux mit OpenConnect |
| IPsec, unter Windows auch OpenVPN und AnyConnect | nur für den ganzen Computer: VPN wie gewohnt einschalten |

- Fehlt OpenConnect oder OpenVPN, bietet Schrumbi {ui:Installieren} mit Homebrew an; sonst führt {ui:Anleitung öffnen} zur Anleitung.
- Eine OpenVPN-Datei, die Schrumbi nicht sicher lesen kann, lehnt es ab; lade dann bei deiner Uni eine neue herunter.
- Fragt deine Uni nach einem Code, steht die Frage im Fenster. Der Code wird nie gespeichert. Beim nächsten Mal fragt die Uni wieder, dann hilft {ui:Code eingeben}.
- Kann Schrumbi das Zertifikat nicht prüfen, fragt es einmal. {ui:Vertrauen} nur, wenn die Adresse von deiner Uni stammt.
- Nutzt deine Uni eduVPN, lade auf deren eduVPN-Seite eine WireGuard-Datei herunter und zieh sie hinein.
- Schlüssel und Passwörter liegen geschützt außerhalb deines Studienordners. Die Datei selbst wird nicht kopiert.
- Die Verbindung steht nur, solange Schrumbi mit Moodle spricht, und schließt nach einer stillen Minute.
- Stimmen Benutzername oder Passwort nicht, versucht Schrumbi es nicht von selbst noch einmal.
- {ui:Testen} prüft die Verbindung jederzeit, {ui:Entfernen} löscht den Zugang.
- {ui:In Moodle öffnen} startet deinen Browser; der nutzt diesen Zugang nicht.
