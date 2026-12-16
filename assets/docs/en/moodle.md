# Moodle

Schrumbi fetches new slides and exercise sheets from your Moodle courses and puts them in your folders. {key:goMoodle} opens the page.

## Sign In

Enter your Moodle address, your username and your password, and click {ui:Anmelden}.

````example Moodle address
moodle.uni-example.edu
````

- If you subscribed to a Moodle calendar, the address is already filled in.
- The address must start with “https” so your password is sent protected.
- Your password goes to your Moodle once and is not saved. Schrumbi only keeps the key Moodle hands back, outside your study folder.
- If your Moodle sends you to a university page to sign in, choose {ui:Mit Schlüssel anmelden}. {ui:Schlüssel-Seite öffnen} takes you to the key; copy the one for “Moodle mobile web service” and paste it. If there is none, sign in once in the Moodle app.
- {ui:Abmelden} in the menu at the top right deletes the key. Downloaded files stay.

## Download New Files

The list only shows what you don't have yet, by course and newest first. When a course has many new files, you see the newest five; {ui:%@ weitere zeigen} unfolds the rest.

| Action | Effect |
|---|---|
| {ui:Alle %@ laden} | downloads everything new at once |
| {ui:Laden} in the row, double-click or {key:return} | downloads the selected file |
| Box in front of the file | adds it to the selection; {ui:%@ ausgewählte laden} then downloads only the selection |
| {key:shift-return} | downloads it to the other place |
| {key:space} | marks the file or folds the course |
| {key:shift-down} / {key:shift-up} | extends the selection |
| {key:shift-return} on a course | downloads everything new in it |
| {key:cmd-a} | selects all visible new files |
| {key:left} / {key:right} | folds or unfolds a course |
| {key:escape} | clears the selection |

- Below the title it says where new files go. Click {ui:die Inbox} and choose {ui:Gleich in die Ordner der Module}; then they go to their module's material folder.
- This works for courses linked to a module. Click {ui:Modul zuordnen} in the course row, or right-click the course. Without a link the file goes to the Inbox.
- Click the module name on a course to change the link or remove it ({ui:Zuordnung aufheben}).
- Schrumbi never overwrites: if a file with that name is already there, the new one gets a number.
- A download is one step you can undo.
- At the bottom it says when Schrumbi last looked.
- Download, refresh, where new files go, “show already downloaded” and sign out are also in the command palette under “Moodle”.

## Refresh

{ui:Aktualisieren} at the top asks Moodle for everything right away: files and, if switched on, assignments and news. {key:refresh} does the same. Afterwards a box says what came of it.

````example Result
Updated · 14:32
Files: 3 new files
Assignments and news: 1 new assignment, 1 new grade
````

- If something fails, the box says what and why, for example a course Moodle does not hand out right now, or that your Moodle only allows something in the browser. What was there before stays.
- If the sign-in has expired, the box offers {ui:Neu anmelden}.
- Even without a click Schrumbi looks every half hour while the app runs.

## Already Downloaded

Downloaded files leave the list. When everything is in, it says {ui:Alles geladen.}; {ui:Bereits geladene zeigen (%@)} at the bottom right brings them back.

- A file also counts as downloaded when one with the same name and size already lies in the Inbox or the module folder.
- When someone changes the file in Moodle, it comes back with {ui:Neue Fassung}. The new version gets the date in its name; the old one stays.

````example New version
Slides 03 (2026-12-09).pdf
````

## Assignments

Schrumbi can show your assignments from Moodle and hand them in directly. It stays off until you turn it on: {ui:Abgaben einschalten} in the menu at the top right, or {ui:Abgaben aus Moodle} in the settings.

Then the page has three parts: {ui:Dateien}, {ui:Abgaben} ({key:goMoodleTasks}) and {ui:Neues} ({key:goMoodleNews}).

- The due dates also show in the overview and the semester, with a small cloud. Schrumbi writes nothing into your study folder for this.
- If you subscribed to the Moodle calendar, the assignment replaces the calendar entry; notes and status stay.
- {ui:Abgeben} on a deadline leads here.

| State | Means |
|---|---|
| {ui:Entwurf} | in Moodle, but not handed in yet |
| {ui:Abgegeben} | Moodle confirmed the submission |
| {ui:Bewertet} | grade and feedback are there |
| {ui:Noch möglich} | due date passed, but Moodle still accepts it |
| {ui:Geschlossen} | nothing goes anymore |

### Deadlines with Care

Moodle due dates are often just placeholders. So Schrumbi only warns in red once you have touched the assignment: set a status, linked a file, set your own date or uploaded something in Moodle.

| Action | Effect |
|---|---|
| {ui:Entfällt · nichts abzugeben} at the end of the row (on hover), in the right-click menu or the {ui:Mehr} menu | nothing to hand in, no warning; {ui:Wieder offen} brings it back |
| {ui:Eigene Frist…} or drag the entry to a day | your date counts, Moodle's stays next to it |
| {ui:Fristen dieses Kurses} → {ui:Nur als Hinweis} | the course's deadlines are optional and disappear once they pass |
| {ui:Fristen dieses Kurses} → {ui:Nicht einplanen} | deadlines show only here under {ui:Abgaben} |

- If Moodle changes a due date you set your own date for, yours stays. Schrumbi shows the change with {ui:Übernehmen} and ×.
- Assignments without a due date show under {ui:Ohne Frist}. With your own date they join the planner.
- Handed in, graded and skipped assignments are under {ui:Vorbei (%@)}, the most recently handed in or graded first. Collapsed, you see the three newest. Right after handing in, the assignment stays in its place until you choose another.
- If a course often has nothing to hand in, Schrumbi asks once at the top of the list. × never asks again.

### Hand In

1. Drag files in or {ui:Dateien wählen …} ({key:addSubmissionFiles}). {ui:Passt vielleicht} suggests matching files from the module.
2. Reorder by dragging the handle, {ui:Entfernen} with ×. For text: {ui:Text schreiben}.
3. {ui:Abgeben} ({key:submitAssignment}). Schrumbi asks once, naming the assignment, files and due date; if Moodle requires a statement, it is there to tick.

- Schrumbi checks type, size and count first; what doesn't fit shows in the row, and {ui:Abgeben} stays off.
- {ui:Als Entwurf sichern} ({key:saveSubmissionDraft}) uploads without handing in.
- Schrumbi reports success only after Moodle has reported the submission back.
- While uploading there is {ui:Abbrechen}; nothing changes in Moodle then, and {ui:Noch einmal} tries again.
- What you choose or type stays saved, even offline or after a crash.
- The eye shows a file in the preview window, as do a double-click, {key:space} on the row or right-click → {ui:Vorschau}. {ui:Mit Standard-App öffnen} is there too. This works for your files, those in Moodle and feedback files.
- Files you link to a Moodle deadline are already in the submission as long as you have not changed it and Moodle holds nothing. To link: drag the file onto the deadline, {ui:Datei zuordnen…} on the deadline, right-click the file → {ui:Abgabe zuordnen}, or the palette. Unlink it and the file is gone again. Nothing is handed in without your confirmation.
- {ui:Abgabe ändern}, and in the menu {ui:Abgabe entfernen} or {ui:Entwurf entfernen}, as long as Moodle allows it. Your files and your text stay here as a draft afterwards.
- If your Moodle only allows handing in through the browser, it says so, with {ui:In Moodle öffnen}.

### Comments and Feedback

- Comments are below the submission; {ui:Kommentar schreiben …}, {key:return} sends.
- {ui:Laden} puts feedback files into the submission folder, then {ui:Öffnen}.
- When a module has no grade yet, Schrumbi offers the first grade from its course once for your record: {ui:Übernehmen} or ×. Nothing changes without a click.

## News

{ui:Neues} collects comments, feedback, grades, new assignments, changed and upcoming due dates and Moodle's notifications. A click leads there and marks it read; {ui:Alle gelesen} ({key:markAllRead}) marks everything.

- The number on “Moodle” in the sidebar counts what is unread.
- Turn system notifications on or off per kind in the settings under {ui:Aus Moodle}. Comments, feedback and grades are on; a notification never names a grade.
- Schrumbi looks about every half hour, quietly in the background. If the university network needs you, it waits until you open the Moodle page.
- Without a connection, the last state stays readable.

## Through the University Network

Does Moodle only work on campus or with a VPN? Then Schrumbi uses your university's access, for Moodle only. The rest of your computer stays as it is. Below the sign-in or in the menu at the top right: {ui:Über das Uni-Netz verbinden…}. Once an access is saved, the menu item is called {ui:Uni-Netz-Zugang…}.

1. Drag in a file, choose one or paste the address.
2. Enter your university username and password when Schrumbi asks, and click {ui:Verbinden}. Schrumbi checks that Moodle answers and only then saves it.

````example Addresses
socks5://proxy.uni-example.edu:1080
vpn.uni-example.edu
````

| Access | Works |
|---|---|
| WireGuard file (.conf), also from eduVPN | yes, built in |
| SOCKS5 or HTTP proxy | yes, built in |
| OpenVPN file (.ovpn with everything inside) | macOS and Linux with OpenVPN 2.7 or newer |
| Cisco AnyConnect profile or VPN address, GlobalProtect, Pulse, Fortinet | macOS and Linux with OpenConnect |
| IPsec, on Windows also OpenVPN and AnyConnect | only for the whole computer: turn the VPN on as usual |

- If OpenConnect or OpenVPN is missing, Schrumbi offers {ui:Installieren} with Homebrew; otherwise {ui:Anleitung öffnen} leads to the instructions.
- Schrumbi refuses an OpenVPN file it cannot read safely; download a new one from your university then.
- If your university asks for a code, the question is in the window. The code is never saved. Next time the university asks again, then {ui:Code eingeben} helps.
- If Schrumbi cannot check the certificate, it asks once. Only choose {ui:Vertrauen} if the address comes from your university.
- If your university uses eduVPN, download a WireGuard file from its eduVPN page and drag it in.
- Keys and passwords are kept protected outside your study folder. The file itself is not copied.
- The connection is only up while Schrumbi talks to Moodle and closes after a quiet minute.
- If the username or password is wrong, Schrumbi does not try again by itself.
- {ui:Testen} checks the connection any time, {ui:Entfernen} deletes the access.
- {ui:In Moodle öffnen} starts your browser; it doesn't use this access.
