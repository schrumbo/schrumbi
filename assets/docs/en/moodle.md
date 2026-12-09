# Moodle

Schrumbi fetches new slides and exercise sheets from your Moodle courses and puts them in your folders. {key:goMoodle} opens the page.

## Sign In

Enter your Moodle address, your username and your password, and click {ui:Anmelden}.

````example Moodle address
moodle.uni-example.edu
````

- If you subscribed to a Moodle calendar, the address is already filled in.
- Your password goes to your Moodle once and is not saved. Schrumbi only keeps the key Moodle hands back, outside your study folder.
- If you sign in through your university's login page, choose {ui:Ich habe schon einen Schlüssel}. You find the key in Moodle under profile picture → Preferences → Security keys, next to “Moodle mobile web service”.
- {ui:Abmelden} in the menu at the top right deletes the key. Downloaded files stay.

## Download New Files

The list only shows what you don't have yet, by course and newest first.

| Action | Effect |
|---|---|
| {ui:Alle neuen laden} | downloads everything new at once |
| Double-click or {key:return} | downloads the selected file |
| {key:shift-return} | downloads it to the other place |
| {key:space} | marks the file or folds the course |
| {key:shift-down} / {key:shift-up} | extends the selection |
| {key:shift-return} on a course | downloads everything new in it |
| {key:cmd-a} | selects all new files |
| {key:left} / {key:right} | folds or unfolds a course |
| {key:escape} | clears the selection |

- New files go to the Inbox. In the menu at the top right choose {ui:Neue Dateien: gleich einsortieren}; then they go to their module's material folder.
- Filing works for courses linked to a module. Right-click a course → {ui:Kurs einem Modul zuordnen}. Without a link the file goes to the Inbox.
- Schrumbi never overwrites: if a file with that name is already there, the new one gets a number.
- A download is one step you can undo.
- Download, refresh and sign out are also in the command palette under “Moodle”.

## Already Downloaded

Downloaded files leave the list. When everything is in, it says {ui:Alles geladen.}; {ui:Bereits geladene zeigen (%@)} brings them back.

- A file also counts as downloaded when one with the same name and size already lies in the Inbox or the module folder.
- When someone changes the file in Moodle, it comes back with {ui:Neue Fassung}. The new version gets the date in its name.

````example New version
Slides 03 (2026-12-09).pdf
````
