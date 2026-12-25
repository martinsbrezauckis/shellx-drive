# Changelog

## 0.1.18

- Desktop: a question, a locked file or an item that Drive refuses no longer
  stops a whole folder. Only that item waits, and the app says which one and why.
- Desktop: file names in every language sync, also with emoji and signs such as
  "–", "№" and "€". On a Mac, names typed in Finder with letters such as ā, ģ or
  ü never synced before.
- Desktop: the app asks about a deleted file also when another item next to it
  cannot sync.
- Desktop: closing the window no longer stops the sync. ShellX Drive goes on in
  the background with its icon; **Quit** in the menu of the icon ends it. With
  **Launch at login** only the icon appears.
- Desktop: a large upload goes on where it stopped after a lost connection or a
  restart, and a slow answer of the server no longer leaves the file in Drive
  twice.
- Desktop: a first sync with thousands of small files goes through in one go. It
  stopped again and again with "There was too much for one sync".
- Desktop: a location with more than 20 GB syncs too, and files that did not
  change are no longer read again in every sync. That saves disk and battery.
- Desktop: the app uses far less data while nothing changes. It asks Drive whether
  something is new, and no longer fetches the list of all files every time.
- Desktop: **Pause sync**, **Add location**, **Remove server**, the answer to a
  question and an update no longer wait for a large file, and after **Sync now** the
  window can be used while the sync runs.
- Desktop: a new file always goes into the folder it was meant for, also when
  somebody exchanges two shared folders in Drive at that moment.
- Desktop: an older version of a file can no longer replace a newer one in Drive
  after two files had swapped their names.
- Desktop: a power cut or closing the app during a transfer no longer blocks the
  later transfers of that folder.
- Desktop: after a crash or a power cut the app no longer asks about files that it
  had just brought from Drive itself.
- Desktop: **Add server** connects the location that is marked. With more than
  one location, another one could be connected.
- Desktop: when a server needs you to sign in again, every page says so, and a
  closed window opens once.
- Desktop: every page, message and notification says in plain words what happened
  and what to do. What syncs is called a **location** everywhere.
- Desktop: after **Remove server** you can empty the local folder and choose it
  again. The app takes its own hidden folders away; your files stay.
- Desktop: a folder on a FAT32 or exFAT disk is refused with the reason, before
  anything is written there.
- Desktop: the window fits on the screen of a notebook with large text, and the
  buttons of a form stay in view.
- Desktop: the history goes back further than an hour. Only a sync that did
  something is in it, and every line has its day.
- Desktop: a removed or renamed server is right in the menu of the icon at once,
  **Add location** shows what is connected already, and **Last sync** goes on when
  a single item waits.
- Desktop: a notification comes only for something new.
- Desktop: a file whose name begins with a space is no longer in the folder
  twice. The app says why it waits and asks you to rename it.
- Desktop: a new location gets a local folder with its own name. Every workspace
  of your own was called "My files".
- Desktop: the first sync of a new server begins at once. It waited for the time
  between two checks, up to an hour. When the network is back, the app goes on
  within a minute.
- macOS and Windows: after an update the window comes back in front.
- macOS: if 0.1.17 was started at login, open the app once by hand after this
  update. From this version on it comes back by itself.
- Windows: a document that is open in another program holds nothing back. The app
  names it and syncs it when you close it.
- Windows: the menu of the icon stays open during a sync, and **Open ShellX
  Drive** also brings back a minimized window.
- Windows: a file named `.shellx-drive-replaced-...` no longer stays in your
  folder when the computer stops during a sync.
- Windows: an older installer that runs without a window no longer replaces a
  newer version, and the installer closes a hanging 0.1.15.
- Linux: sharp text in the light theme; signing in without a default keyring says
  how to create one.

## 0.1.17

- Security, for computers with several users: a new location no longer uses a
  folder that another user prepared in your local Drive folder. That user could
  have added files to your Drive.
- macOS and Linux: a synced folder goes on after a restart of the computer. It
  could stop with "the configured Drive folder was replaced", on Linux mainly
  with external or several disks. A folder that stands still now goes on by
  itself after this update; there is no need to add the server again.
- macOS: the disk image shows where the app belongs: drag it to
  **Applications**. An app that was started from the disk image cannot update
  itself and now says so.
- Desktop: when an update fails, the app says why, and the update stays on offer.
- Desktop: a folder that was deleted in Drive while 0.1.15 was running can be
  moved to recovery without choosing **Recheck review** first.
- Windows: the window that asks you to confirm a review stays in front of the
  app. Behind it, the app looked frozen.
- Linux: empty boxes and buttons for a choice no longer look selected.

## 0.1.16

- Security: a single request, sent without signing in, could stop the Drive
  server. Update your server.
- Desktop: large files finish downloading on slow connections. Hidden files such
  as `.DS_Store` and Office lock files no longer stop a sync.
- Desktop: **Needs review** clears once it is settled, **Restore to Drive**
  works, and you have time to confirm. The guides explain how to settle a
  conflict.
- Desktop: a folder that is renamed or moved while files in it change follows on
  the other side instead of ending in **Needs review**.
- Windows and macOS: renaming something in Drive only by upper and lower case,
  such as **Report** to **report**, no longer stops the sync.
- Desktop: a server can be removed after its local folder or its sign-in is
  gone, a missing folder is reported, and each problem notifies only once.
- Windows: the app starts on a PC that does not have the Microsoft Visual C++
  runtime. If 0.1.15 did not start, install this version over it.
- Windows: the installer offers to install over an older version, which keeps
  your servers and settings.
- Linux: after an update the app opens again by itself.
- Linux: the AppImage no longer opens an empty window on Ubuntu 26.04. If yours
  does, download the new AppImage; the empty window cannot update itself.
- Linux: the menus in the app are readable when the app is dark and the system is
  light, or the other way round.
- Linux: the desktop app now needs Ubuntu 24.04, Debian 13 or newer. On an older
  system stay on 0.1.15 and do not install this update: the AppImage would
  replace itself with one that cannot start there.
- Servers with more than about 5,700 stored items can be backed up again.
  Validating a backup now proves that it can be restored.
- A backup of a server that has been upgraded over time can be restored on a new
  server.
- Eight interrupted uploads no longer block every further upload of an account
  for a day.
- A file that has 512 versions can be saved again: the oldest version that is
  not pinned is dropped.
- Restoring a folder from Trash no longer brings back items that were deleted
  from it earlier.
- Web: **Everyone access** shows the current setting, file names are readable in
  the list of all workspaces, and the Documents filter includes PowerPoint.
- The bundled agent skill is shorter and corrected.

## 0.1.15

Bugfixes.

## 0.1.14

- Multiple independent desktop server connections, including distinct accounts
  on the same server, with a dedicated local folder for each connection.
- App preferences before setup, guided server/account/folder onboarding, and
  scoped editing, sign-in renewal, folder replacement, and removal that retain
  local files.
- App-wide and per-connection sync check intervals, clickable folder paths,
  and a combined History tab with filters, search, and paging.
- Direct **Download and install** for signed desktop updates in App settings.
- Existing desktop connections retain their folders, history, pause state,
  preferences, and remote-agent enrollment when upgrading.

Minor fixes.

## 0.1.13

Minor fixes.

## 0.1.12

Minor fixes.

## 0.1.11

Minor fixes.

## 0.1.1

Initial release.
