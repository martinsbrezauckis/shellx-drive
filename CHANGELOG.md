# Changelog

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
