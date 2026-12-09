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
- At the bottom it says when Schrumbi last looked; the arrow next to it checks right away.
- Download, refresh, where new files go, “show already downloaded” and sign out are also in the command palette under “Moodle”.

## Already Downloaded

Downloaded files leave the list. When everything is in, it says {ui:Alles geladen.}; {ui:Bereits geladene zeigen (%@)} at the bottom right brings them back.

- A file also counts as downloaded when one with the same name and size already lies in the Inbox or the module folder.
- When someone changes the file in Moodle, it comes back with {ui:Neue Fassung}. The new version gets the date in its name; the old one stays.

````example New version
Slides 03 (2026-12-09).pdf
````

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
