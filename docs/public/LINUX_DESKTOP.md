# ShellX Drive Desktop for Linux

Use the signed Linux x86_64 desktop package from ShellX Drive's authenticated
release channel. Choose either the Debian package or the AppImage.

Both need glibc 2.39 or newer: Ubuntu 24.04, Debian 13, or a newer system. On an
older one, such as Ubuntu 22.04 or Debian 12, the Debian package refuses to
install and the AppImage says so and stops. Version 0.1.15 stays available for
those systems on the releases page.

The desktop requires GTK 3, WebKitGTK 4.1, an Ayatana or compatible AppIndicator
tray runtime, and an ordinary-user graphical session with Secret Service for
saved credentials. The selected package must support your host's runtime
libraries. Support depends on these runtime capabilities. A Debian package also
needs a compatible package manager; an AppImage
needs working AppImage mounting support.

## Verify and install one package

Download your chosen package and its matching `.sig`. Before running or
installing it, verify that package's Tauri/minisign updater signature using the
verification instructions and Drive public key from the authenticated release
channel. Proceed once the signature verifies against that authenticated key.
Use the published SHA-256 checksum to confirm package bytes and the signature
to authenticate their origin.

For the verified Debian package, install it with your normal package manager.
On an apt-based system, run this from the download directory:

```bash
sudo apt install ./shellx-drive_0.1.18_amd64.deb
```

Then launch **ShellX Drive Desktop** from the application menu as your ordinary user.

Alternatively, keep the verified AppImage in a stable folder that only you can
change, make it executable, and launch it there. In a folder that others can change
too, it cannot start at login:

```bash
chmod u+x ./ShellX_Drive_0.1.18_amd64.AppImage
./ShellX_Drive_0.1.18_amd64.AppImage
```

Run the desktop as your ordinary user, including when the Debian installer
needed administrator privileges.

## Add a server

1. On first launch, choose the appearance, **Launch at login**, and **Check for
   changes every** in **App settings**, then **Save and continue**.
2. In **Servers**, select **Add server**. Enter the address of your server, which
   starts with `https://`, and any name, then select **Continue**. If the server
   is new, finish its setup in the browser first.
3. Enter **Account email** and **Server password**. After a change or reset on the
   server, use the new password. You are asked for a code from your authenticator
   app, or a recovery code, only when the account needs one. Your computer needs
   a default keyring for the sign-in. If it has none, open **Passwords and Keys**,
   add a **Password keyring**, then right-click it and choose **Set as default**.
4. Choose the location in Drive that syncs: your own, or one shared with you.
5. Use **Browse…** to select an existing empty folder. Choose a separate folder
   for each server, outside the folders of other servers and of other sync tools.
   The folder must be on a disk with a Linux format such as ext4. FAT32 and exFAT
   do not work.
6. Choose how often to check for changes, or keep the app setting, then select
   **Connect and start syncing**. The location appears as a folder in the one you
   chose.

ShellX Drive syncs all locations of a server by itself. Use **Sync now** to sync
at once, or **Pause sync** and **Resume sync** to stop and go on.
Click a folder path in **Servers** to open the local folder of that server, also
while it is paused or needs a sign-in. **Open folder** in its details opens the
same folder. It contains one folder for each location. Use **Add location** to
sync more, up to 100 locations for each server. Opening a server or a location
only changes what you see; everything goes on syncing. A location that you may
only view is downloaded, and changes you make in it wait under **Needs review**.
The app makes the folder of each location itself, with the name of the location. If
a folder with that name is already there, it has to be empty: move your files out of
it first, and move back what is missing after the first sync. A location from an older
version of the app keeps the folder that it has.
Files and folders whose name begins with a dot, and Office owner files whose
name begins with `~$`, are not synced: Drive leaves them where they are.

## Manage servers

You can add several servers, and several accounts of the same server. Each entry
in **Servers** has its own name, sign-in, folder, settings and status. When you
sign in to an account that is already there, choose **Open that server**. All
servers that are not paused go on syncing while you look at one of them.

Choose **Edit server** in the details of a server to change its name or how
often it checks for changes. After a new password, choose **Sign in again**; the
folder and the settings stay. To use another folder, answer the open questions
under **Needs review** first, choose a new empty folder with **Browse…**, tick
the box, and choose **Save server**. Your old files stay where they are, and
everything is downloaded to the new folder. If the old folder is missing, you
can replace it with questions still open; they end with that change.

An update of the app keeps your servers, folders, history and settings.

## Close the window, or quit

Closing the window does not stop the sync. ShellX Drive goes on, and its icon
stays in the top bar or the panel of your desktop. Open the window again from the
icon or from your apps. To stop, choose **Quit** in the menu of the icon. **Pause
sync** stops one server only.

Without a server, closing the window ends the app. If your desktop has no
place for the icon, the app asks before it quits. If the icon disappears later,
for example with an extension that you switch off, the sync goes on: open ShellX
Drive from your apps.

With **Launch at login**, only the icon appears after you log in. The window comes
up by itself when a server needs a new sign-in, because nothing syncs with that
server until then.

## App settings, history, and updates

**App settings** has the appearance, **Launch at login**, and **Check for changes
every**: 20 seconds at first, or 1 minute, 5 minutes, 15 minutes, 30 minutes, or
1 hour. It is used for every server that has no time of its own in **Edit
server**. The time counts from the end of a sync. While a server cannot be
reached, the app waits at least one minute between two tries.

The third tab, **History**, shows for all servers when a sync did something, what
went wrong, and what you decided. It does not list every file that was synced.
Choose one server, a time, or search for a word.

**App settings** also shows a new version with its notes. Select **Download and
install** there or in the notice on the other pages. The app checks the signature
of the update, installs it, and restarts.

## Questions, and files that wait

A question under **Needs review** is about one file or folder. Only that item waits
for your answer. Everything else in the location goes on syncing.

- **Deleted on one side.** Nothing is deleted on the other side without you. For an
  item that you deleted here, choose **Move to Drive trash** or **Restore local
  copy**. For one that was deleted in Drive, choose **Move local copy to recovery**
  or **Restore to Drive**. Recovery is the folder `.shellx-drive-recovery` in your
  local Drive folder.
- **Changed on both sides.** You get both versions, see below.
- **Cannot sync.** For example a link, a file over 2 GB, or a name that is not
  possible on every system. The question names the item and says what to do. Names
  in every language and with emoji sync. A name cannot have any of
  `< > : " / \ | ? *`, end with a dot, or begin or end with a space. Two names in
  one folder cannot differ only in capital letters.
- **No room in Drive.** New and larger files wait until there is room. Downloads,
  renames and moves go on.

A large upload that was interrupted goes on where it stopped, also after a restart of
the app or the computer, for up to a day. A large download begins again.

One location can have up to 10,000 files and folders together.

## Settle a conflict

When a file changes both on this computer and in Drive, your folder keeps both
versions: `report.txt` is yours, and `report (Drive conflict <date>).txt` is the
one from Drive. To keep both, rename yours, give the Drive version the original
name `report.txt`, and choose **Sync now**. To keep only the Drive version,
move yours out of the Drive folder instead of renaming it. To keep only yours,
first keep only the Drive version, choose **Sync now**, and copy your file over
`report.txt` once the status is **Synced**. If you only rename, move or delete
yours, the version from Drive comes back as `report.txt` with the next sync, and
the conflict copy stays as one more file. Deleting only the conflict copy does
not settle the conflict.

## Remove a server and recover safely

Choose **Remove server** in the details of the server and confirm its name,
account, and folder. The app stops syncing with it, signs this computer out, and
removes the saved sign-in. Your files stay in their folders, and the other
servers and the app settings stay as they are.

The server has to be reachable for this. If it is not, the page says that the
server is not removed yet: check your connection and choose **Remove server**
again, or choose **Remove without signing out**.

The app also takes away what it made itself in the local Drive folder: its own
transfer folders, and the folders of your locations when they are empty. So you
can choose the same local Drive folder again once it is empty: move your files
somewhere else first, and move back what is missing after the first sync. A folder
with anything in it stays as it is. The folder `.shellx-drive-recovery` stays too when an answer
under **Needs review** moved files of yours into it.

When the app asks for it, use **Sign in again** or answer the questions under
**Needs review**. Leave the saved sign-ins in the keyring and the files of the
app as they are; the app needs them. When your access to a location ends, it stops syncing and your files stay.

## Remove the app

1. Choose **Remove server** for each server.
2. In **App settings**, turn off **Launch at login** and select **Save app
   settings**, then quit ShellX Drive from the menu of its icon.
3. Remove the package with `sudo apt remove shell-x-drive-desktop`, or delete the
   AppImage.

Your synced files stay in their folders. The app settings stay in your home
folder and are used again if you install the app later.
