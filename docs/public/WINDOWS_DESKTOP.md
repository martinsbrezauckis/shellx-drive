# ShellX Drive Desktop for Windows

Install the signed Windows x64 desktop package using its published release
manifest and publisher identity. Follow the installation and recovery steps
below and the [runtime requirements](SUPPORT_AND_COMPATIBILITY.md).

## Before installation

Obtain these items from the Drive service owner or the official release:

- the public Drive HTTPS origin: scheme, hostname, and optional port;
- the signed NSIS installer and its release manifest;
- the expected installer SHA-256, exact source revision, publisher subject, and
  publisher certificate thumbprint; and
- an existing Drive account, with first-administrator setup completed in the
  browser when setting up a new server.

Prepare a dedicated empty ordinary local folder (the **Drive folder**) for each
server, separate from the folders of other servers and of other sync tools.
It must be on a disk with the NTFS format. FAT32 and exFAT do not work.
ShellX Drive makes one folder in it for each location that syncs. The folder has
to be empty, so that nothing of yours is mixed in. Files in it must be ordinary
files. Links, also hard links, stay under **Needs review** until you put an
ordinary copy in their place.
Files and folders whose name begins with a dot, and Office owner files whose
name begins with `~$`, are not synced: Drive leaves them where they are.

## Verify and install

1. Compare the installer SHA-256 with the independently obtained release
   manifest.
2. In Windows Explorer, open **Properties → Digital Signatures**. The signature
   must be valid and its publisher subject and thumbprint must match the release
   manifest. Stop if any identity is missing or different.
3. Run the installer. It can download the Microsoft WebView2 bootstrapper when
   WebView2 is absent, so initial installation may need network access.
4. Launch **ShellX Drive Desktop** from the installed shortcut.

## Add a server

1. On first launch, choose the appearance, **Launch at login**, and **Check for
   changes every** in **App settings**. Select **Save and continue**.
2. In **Servers**, select **Add server**. Enter the address of your server, which
   starts with `https://`, and any name, then select **Continue**. If the server
   is new, finish its setup in the browser first.
3. Enter **Account email** and **Server password**. After a change or reset on the
   server, use the new password. A field for a code from your authenticator app,
   or a recovery code, appears only when the account needs one.
4. Choose the location in Drive that syncs: your own, or one shared with you. You
   can add more later with **Add location**.
5. Select **Browse…** and choose the empty folder you prepared. Choose how often
   to check for changes, or keep the app setting, then select **Connect and start
   syncing**.
6. Wait for **Synced**, then check a small file. A location that you may only view
   is downloaded; one that you may edit syncs in both directions.

Enter passwords and codes only in the sign-in fields, and share only the support
information listed below.

## Manage servers and locations

Connect multiple servers, including distinct accounts on the same server. Each
entry in **Servers** has its own name, local folder, sign-in, settings, and
status. When you sign in to an account that is already there, choose **Open that
server**.

Use **Edit server** in the details of a server to change its name or how often it
checks for changes, or to choose a new empty folder with **Browse…**. Answer the
open questions under **Needs review** first, and tick the box: files stay in the
old folder, and everything is downloaded to the new one. If the old folder is
missing, you can replace it with questions still open; they end with that change.
After a new password, choose **Sign in again**; the folder and the settings stay.

Each server supports up to 100 selected locations, each in its own folder and
with its own status. Use **Add location** for more. Opening a server or a location
only changes what you see; all servers that are not paused continue syncing.
The app makes the folder of each location itself, with the name of the location. If
a folder with that name is already there, it has to be empty: move your files out of
it first, and move back what is missing after the first sync. A location from an older
version of the app keeps the folder that it has.

- A location that is newly shared with you syncs after you add it. When your
  access to a location ends, it stops syncing and your files stay.
- Click a folder path in **Servers** to open the local folder of that server, also
  while it is paused or needs a sign-in. **Open folder** in its details opens the
  same folder. It contains one folder for each location.
- An update of the app keeps your servers, folders, history and settings.

## Close the window, or quit

Closing the window does not stop the sync. ShellX Drive goes on, and its icon
stays next to the clock. If you do not see it there, click the small arrow (^)
first. Open the window again from the icon or from the Start menu. To stop,
choose **Quit** in the menu of the icon. **Pause sync** stops one server only.

Without a server, closing the window ends the app.

With **Launch at login**, only the icon appears after you sign in to Windows. The
window comes up by itself when a server needs a new sign-in, because nothing syncs
with that server until then.

## App settings and history

**App settings** has the appearance, **Launch at login**, and **Check for changes
every**: 20 seconds at first, or 1 minute, 5 minutes, 15 minutes, 30 minutes, or
1 hour. It is used for every server that has no time of its own in **Edit
server**. The time counts from the end of a sync. While a server cannot be
reached, the app waits at least one minute between two tries.

The third tab, **History**, shows for all servers when a sync did something, what
went wrong, and what you decided. It does not list every file that was synced.
Choose one server, a time, or search for a word.

## Understand status

| Status | Meaning and action |
| --- | --- |
| **Synced** | Your files are up to date. |
| **Syncing** | Files are being compared or copied. It stays between two sync checks while files keep changing; wait for **Synced**. |
| **Paused** | Automatic transfers are paused; select **Resume sync** when ready. |
| **Offline** | Local edits remain local; the app tries again by itself. Use **Try again** to try at once. |
| **Needs sign-in** | Select **Sign in again**. Your folder and your files stay. |
| **Needs review** | There is a question about a file or folder. Only that item waits for your answer; everything else goes on syncing. |
| **Error** | The page says what happened and what to do. |

Use **Sync now** and wait for the terminal status before shutting down or
editing the same file on a
second device.

## Desktop updates

The desktop app checks the official signed update manifest after launch. A
new version and its release notes appear in **App settings** and in a notice on
the other pages. Select **Download and install** to approve the exact displayed
update. An authenticated account owner or their account-wide delegated agent
can also request installation of an exact checked, signed candidate through an
enrolled desktop agent. The owner's or delegate's authenticated request
authorizes installation on that device, so grant agent access only to operators
you trust with updates. The app reports download progress and closes only after
the signed package has been verified
and handed to the installer.

Install updates after signature verification succeeds and the publisher
identity matches the installed release. Server software updates are separate: a
server administrator can see the server release notice and package links, and
applying a server update remains an explicit backup, checksum, and maintenance
operation. Server-update controls are reserved for server administrators.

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
- **Open in another program.** The app names a file that another program keeps
  open, and syncs it when you close it there. It is no error, and everything else
  is up to date.
- **No room in Drive.** New and larger files wait until there is room. Downloads,
  renames and moves go on.

A large upload that was interrupted goes on where it stopped, also after a restart of
the app or the computer, for up to a day. A large download begins again.

One location can have up to 10,000 files and folders together.

## Conflicts, deletion, and offline work

Simultaneous edits preserve both bodies and enter **Needs review**.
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

Deletions require explicit confirmation, including folder deletion. While
offline, keep edits inside the folder of the location, and let the app sync them
before you edit the same files elsewhere. When the app asks for it, use **Sign in
again** or answer the questions under **Needs review**. Leave the entries in
Credential Manager and the files of the app as they are; the app needs them.

## Remove a server and uninstall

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

### Uninstall the app

1. Choose **Remove server** for each server, then close ShellX Drive from its
   tray menu.
2. Uninstall **ShellX Drive Desktop** in the Windows settings, under **Apps**.

The uninstaller stops and removes nothing while a server or a saved sign-in is
left. It removes the program, its shortcuts, and the start at login.

These stay:

- your synced files and the local Drive folders;
- the app settings (appearance, launch at login, how often to check for changes) in
  `%LOCALAPPDATA%\ShellX\Drive Desktop`. They are used again if you install the
  app later. To remove them as well, delete that folder after uninstalling.

**Also delete the app's cache** is a tick box of the uninstaller; up to version
0.1.17 it is called **Delete the application data**. It deletes the cache of the
app window in `%LOCALAPPDATA%\com.shellx.drive.desktop` and forgets where the
program was installed. It does not delete your files or the app settings.

### Install and uninstall without a window

Started with `/S`, the installer asks nothing. When a newer version is installed
it changes nothing and returns 1638. This is so from version 0.1.18 on.

To uninstall without a window, run this in the Windows session of the person who
uses Drive. The path after `_?=` comes last and has no quotes:

```bat
"%LOCALAPPDATA%\ShellX Drive Desktop\uninstall.exe" /S _?=%LOCALAPPDATA%\ShellX Drive Desktop
```

It returns 0 when the app was removed. Only `uninstall.exe` itself is left then,
and you can delete it. It returns 2 when nothing was removed, for one of these
reasons:

- a server or a saved sign-in is left;
- the app is open;
- Windows does not show the saved sign-ins of the person to this session, as in a
  remote session through SSH or in a service.

Without the `_?=` part, the command returns 0 before the uninstaller has done its
work, also when it then removes nothing.

## Safe support information

Provide only the app version, status/error wording, timestamp with time zone,
and server hostname. Keep passwords, two-factor and recovery codes, session
values, Credential Manager contents, and share capabilities confined to their
account and credential flows. Operator debug/support
exports must follow Drive's redaction contract in
[`DEBUG_API.md`](DEBUG_API.md).
