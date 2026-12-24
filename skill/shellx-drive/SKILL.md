---
name: shellx-drive
description: >-
  Work with files on a ShellX Drive server (a self-hosted cloud drive) for the
  user: find, search, upload, download, move, rename, share by link or with a
  person, make upload drops, restore from trash, comment, administer, and
  control the user's paired desktop app. Use it when the user mentions ShellX
  Drive or their own Drive server, or gives a /pub/shares/ or /pub/drops/ link
  or an sxd_agent_ token. Not for Google Drive.
---

# ShellX Drive

The Drive web app uses the same HTTP API as you, so you can do what the user can
do, with the same permissions. This file covers work for a user on a server that
is already running. [reference.md](reference.md) lists every route with its
fields; open the section you need.

To install or run a server, use [FIRST_INSTALL.md](../../docs/public/FIRST_INSTALL.md),
[CONFIG.md](../../docs/public/CONFIG.md) and
[OPERATIONS.md](../../docs/public/OPERATIONS.md) instead.

## Rules

1. **Keep secrets out of command arguments, URLs, logs and chat.** This covers
   tokens, passwords, 2FA and recovery codes, and one-time links. Read them from
   files that only the user can open. A share, drop or `/downloads/` link opens
   without sign-in: give it only to the user and do not log it.
2. **Never delete permanently without the user's word for that item.** Use Trash.
   `DELETE /files/{id}`, `trash/empty`, deleting revisions, workspaces or
   backups, and restoring a backup cannot be undone. Ask too before you open
   access: a link without a password, an Everyone grant, or a new agent token.
3. **Read back before you report success.** Check the returned `file`,
   `revision`, `receipt` and `conflict`, then read the item again. Say what is
   still pending or failed.
4. **Use the user's own token.** The server's operator token acts as
   `system@local` and bypasses workspace roles; it is for operator work only.
5. **The server operator can read stored files.** To hide content from the
   operator, encrypt it before upload and keep the key with the user.

## Connect

You need the server address and a token. The user creates the token in
**Account → Settings → Account-wide AI agents** and saves it in a file that only
they can read. Turn it into a private header file once:

```bash
umask 077
TOKEN_FILE=$HOME/.config/shellx-drive/token      # only the token, mode 0600
AUTH=$HOME/.config/shellx-drive/auth-header
printf 'Authorization: Bearer %s\n' "$(cat "$TOKEN_FILE")" >"$AUTH"   # built-in printf: not in any argument list
```

Then start every command with these two lines, because a new shell keeps no
variables:

```bash
B=https://drive.example.test
AUTH=$HOME/.config/shellx-drive/auth-header
curl -sS -H @"$AUTH" "$B/auth/me"             # actor, is_admin, auth_mode
curl -sS -H @"$AUTH" "$B/sync/workspaces"     # every workspace you can open, with your role
```

`auth_mode` is `delegated_agent` for an account-wide token: it can use every
route the user can. If `/auth/me` answers `401`, try `GET /agent/v1/access`. A
**folder token** works only there and on `/agent/v1/grants/{grant_id}/...`; see
[Folder-scoped agents](reference.md#folder-scoped-agents). Both kinds start with
`sxd_agent_`. If both routes answer `401`, the token has expired or was revoked:
ask for a new one.

Some steps stay with the person: pairing a desktop, and anything that asks for
their current password or a 2FA code.

### Errors

| Status | Meaning | Do this |
|---|---|---|
| `400` | A rule refused the values; `message` says which | Fix the named value |
| `401` | Bad token, or a folder token on an ordinary route | See above |
| `403` | You can see the item but your role is too low | Tell the user which role is needed |
| `404` | Unknown id, no access, or the item is in Trash | List again |
| `409` | Name taken, wrong offset, or stale revision | Read the current state, then decide |
| `412` | Stale `base_revision` or `access_generation` | Fetch the new value |
| `413` | Body too large, or a list above 10,000 items | Use the raw upload route, or `/browse/files` |
| `415`, `422` | JSON header missing, or a field missing or misspelled; the body is plain text | Read the text; it names the field |
| `429` | Rate limit or lockout | Wait; do not loop |
| `503` | A restore is running | Retry later |

Build JSON with `jq -n --arg`, so that names with quotes or spaces stay intact.
Quote every URL. `jq -er` stops you when an expected id is missing.

## Find files

There is no `GET /workspaces`; `GET /sync/workspaces` is the list. Each user has
a private workspace named `My files` with an id like `private-v1:<uuid>`. Other
workspace and file ids are plain UUIDs.

| Need | Route |
|---|---|
| Browse, newest or by folder | `GET /browse/files?scope=files\|mine\|shared\|recent&limit=100`, optional `workspace_id`, `folder_id`, `type_filter`, `modified_since`; follow `next_cursor` |
| One workspace with full paths | `GET /workspaces/{WS}/tree` |
| Text in names, content, labels | `GET /search?q=` (first 100 matches; `has_more` says there are others) |
| Items that people shared with the user | `GET /sharing/shared-with-me` |
| Starred, activity, inbox | `GET /starred`, `GET /activity`, `GET /notifications?unread_only=true` |

With `folder_id` you get the folder itself and everything below it; compare
`parent_id` for direct children. `/tree` and `GET /files` also return trashed
rows: use `trashed == false` for live files and `trashed == true` to show the
Trash.

```bash
curl -sS -H @"$AUTH" "$B/workspaces/$WS/tree" |
  jq -r '.nodes[] | select(.trashed|not) | "\(.id)  r\(.revision)  \(.path)"'
curl -sS -H @"$AUTH" -G --data-urlencode "q=quarterly plan" "$B/search" |
  jq -r '.results[] | "\(.file.id)  \(.file.name)  \(.snippet // "")"'
```

A file made with `POST /files` is searchable at once. For uploads, the search
text, previews and thumbnails follow within a few seconds; poll with a limit and
report it if they do not appear.

## Create, read and change

```bash
# Small text file (JSON bodies are limited to 2 MiB), or "kind":"folder" without content
R=$(jq -n --arg w "$WS" '{workspace_id:$w, name:"notes.txt", kind:"file", content:"hello"}' |
  curl -sS --fail-with-body -H @"$AUTH" -H 'Content-Type: application/json' "$B/files" --data-binary @-) &&
FID=$(jq -er .file.id <<<"$R")

curl -sS -H @"$AUTH" "$B/files/$FID/content"

# Replace the text. base_revision is the revision you last read.
jq -n '{base_revision:1, content:"hello v2"}' |
  curl -sS -H @"$AUTH" -H 'Content-Type: application/json' -X PUT "$B/files/$FID/content" --data-binary @-
```

- Creating a file whose name is taken answers `409`; it does not keep both.
  `path: "a/b/c.txt"` creates the missing folders.
- **A stale `base_revision` answers `409` and has already saved your text as a
  conflict copy** (`conflict_file_id`). Read the current version, apply the
  change to it, and save with the new revision. Do not resend the same body:
  each try makes another copy. Trash your conflict copy when you no longer need it.
- **Move, rename, label:** `PATCH /files/{FID}` with `name`, `parent_id`,
  `move_to_root:true`, `labels` or `custom_metadata`. `parent_id:null` does not
  move. Add `base_revision` to be safe against other edits.
- **Name collisions on a move:** the default `keep_both` picks a new name such as
  `photo (copy).png`. `collision_policy:"cancel"` answers `409` and changes
  nothing. `"replace"` works for a file on a file; it needs `base_revision`,
  `replace_target_id` and `replace_target_revision`, keeps the target's history,
  and moves the source to Trash. Report the returned name, not the one you asked for.
- **Copy:** `POST /files/{FID}/copy` with `{}` for the same folder, or
  `{"parent_id":"..."}`; here `null` means the workspace root.
- **Trash:** `POST /files/{FID}/trash` and `/restore`. A trashed item answers
  `404` on content and metadata. Repeating either action answers `400`.
- **Many at once:** `POST /files/bulk` with
  `{"action":"trash|restore|star|unstar","file_ids":[...]}`. It changes nothing
  if one item is already in that state.
- **History:** `GET /files/{FID}/revisions`, then
  `POST /files/{FID}/revisions/{n}/restore`, which adds a new revision.
- **Permanent, ask first:** `DELETE /files/{FID}` also deletes a folder's content.
  `POST /workspaces/{WS}/trash/empty` deletes only items past the workspace's
  retention time and lists the ones it kept.

## Upload

Use this for binary files and for anything above 1 MiB. Up to 2 GiB; a chunk is
at most 8 MiB. Create an empty file with `POST /files` instead.

```bash
SIZE=$(wc -c <"$SRC" | tr -d ' '); OFF=0
UP=$(jq -n --arg w "$WS" --arg n "$(basename -- "$SRC")" --argjson s "$SIZE" \
    '{workspace_id:$w, name:$n, total_size:$s}' |
  curl -sS -H @"$AUTH" -H 'Content-Type: application/json' "$B/uploads/resumable" --data-binary @- |
  jq -er .session.id)
while [ -n "$UP" ] && [ "$OFF" -lt "$SIZE" ]; do
  FIN=false; [ $((OFF + 8388608)) -ge "$SIZE" ] && FIN=true
  OUT=$(tail -c +$((OFF + 1)) "$SRC" | head -c 8388608 |
    curl -sS --fail-with-body -H @"$AUTH" -H 'Content-Type: application/octet-stream' \
      -X PUT "$B/uploads/resumable/$UP/content?offset=$OFF&finish=$FIN" --data-binary @-) || { echo "$OUT"; break; }
  OFF=$(jq -er .session.received_bytes <<<"$OUT")
done
jq '{id:.file.id, name:.file.name, sha256:.file.content_hash, conflict}' <<<"$OUT"
sha256sum "$SRC"          # must equal sha256 above
```

- **Into a folder:** add `parent_id`. **Taken name:** the default keeps both under
  a new name; `duplicate_policy:"cancel"` answers `409`.
- **Replace an existing file:** create the session with only `target_file_id`,
  `base_revision` and `total_size`. Then **check `conflict`**. If the file changed
  meanwhile, the server still answers `200`, leaves the file as it was, and saves
  your bytes as a conflict copy, which is what `file` then shows. The file was
  replaced only when `conflict` is `null`.
- **Broken connection:** `GET /uploads/resumable/{UP}` gives `received_bytes`;
  continue from there. Cancel with `POST /uploads/resumable/{UP}/cancel`.
  Unfinished sessions are cancelled after 24 hours.
- **Many files:** `POST /uploads/preflight` reports missing quota and name
  conflicts before you send anything. It reserves nothing.

## Download

```bash
curl -sS --fail-with-body -H @"$AUTH" "$B/files/$FID/download" -o "$DEST"
sha256sum "$DEST"         # compare with content_hash of the file
```

- `GET /files/{FID}/content` also accepts a `Range` header.
- **A folder as ZIP:** `POST /files/{FID}/download-zip`. **Several items of one
  folder:** `POST /files/download-zip` with `{"file_ids":[...]}`. Fetch `$B` plus the
  returned `download_url` within 120 seconds. It works once.
- `GET /files/{FID}/preview` and `/thumbnail` serve generated previews.
  `PUT /files/{FID}/cover` sets a folder picture.

## Share

**With a person who has an account.** Only the workspace owner or an
administrator can do this. Find the person first, then grant `viewer` or
`editor`, optionally with `expires_at`:

```bash
curl -sS -H @"$AUTH" -G -d "file_id=$FID" -d kind=account --data-urlencode "query=anna" "$B/share-principals"
jq -n --arg p "$REFERENCE" '{principal_kind:"account", principal_ref:$p, role:"viewer"}' |
  curl -sS -H @"$AUTH" -H 'Content-Type: application/json' "$B/files/$FID/human-grants" --data-binary @-
```

`GET /files/{FID}/human-grants` lists grants; `DELETE /human-grants/{id}` ends
one. For a whole workspace use `/workspaces/{WS}/members` or an invitation.

**With a link.** A link gives read access to one file or folder. The user's
password is in `PW_FILE`, a private file, with 12 or more characters. **An empty
password makes an open link**, so nothing is sent unless it is long enough:

```bash
BODY=$(jq -n --arg f "$FID" --rawfile p "$PW_FILE" '($p|rtrimstr("\n")) as $pw |
  if ($pw|length) < 12 then error("password missing or too short: ask the user")
  else {file_id:$f, password:$pw, expires_in_seconds:86400} end') || exit 2
SHARE=$(printf '%s' "$BODY" |                # built-in printf: not in any argument list
  curl -sS --fail-with-body -H @"$AUTH" -H 'Content-Type: application/json' "$B/shares" --data-binary @-)
jq -r --arg b "$B" '.share | "\($b)/pub/shares/\(.id)  password: \(.password_required)  expires: \(.expires_at)"' <<<"$SHARE"
```

`password_required` must be `true`. For an open link the user must agree, and you
send `"password":""`. Optional fields: `max_uses`, `allow_download`,
`recipient_note`. `GET /files/{FID}/shares` lists links,
`PATCH /shares/{id}` changes one, `POST /shares/{id}/revoke` ends it.

**An upload drop** lets guests send files into a workspace but see nothing. Send
the same kind of body to `POST /drops`:
`{workspace_id, name, password, expires_in_seconds}`. The link is
`$B/pub/drops/{id}`. Files arrive in the drop's own folder, `inbox_file_id`.

The workspace policy (`GET /workspaces/{WS}/policy`) can refuse links, require
passwords, and limit the lifetime (30 days by default). Links that never expire
(`expires_in_seconds:0`) work only when the owner allows them there. Drive sends
no email: give the link to the user to pass on, and the password separately.

## Open a link that someone gave you

You need no token. Put the password in a private header file, one line:
`X-Share-Password: <password>`. For an open link leave out that `-H`.

```bash
JAR=$(mktemp); META=$(mktemp); GRANT=$(mktemp)
curl -sS -H @"$PW_HEADER" -H 'Accept: application/json' -c "$JAR" "$B/pub/shares/$SID" -o "$META"
jq '{requires_password, kind, name, max_uses, entries}' "$META"
jq -r 'select(.access_token) | "X-Share-Access-Token: \(.access_token)"' "$META" >"$GRANT"
curl -sS --fail-with-body -b "$JAR" -H @"$GRANT" -G --data-urlencode 'path=docs/readme.txt' \
  "$B/pub/shares/$SID/content" -o readme.txt      # a file link needs no path
rm -f -- "$JAR" "$META" "$GRANT"
```

Only `requires_password` in the answer means the password is missing; `401`
means it is wrong. A link with `max_uses` spends one visit on the first request,
so keep the cookie and the grant for all reads. An expired, revoked or used-up
link answers `404`.

**Sending files to a drop** works the same way. The header is
`X-ShellX-Drop-Password-B64: <password in Base64>`:

```bash
JAR=$(mktemp); GRANT=$(mktemp)
curl -sS -X POST -H @"$PW_HEADER" -c "$JAR" "$B/pub/drops/$DROP/preflight" |
  jq -er '"X-ShellX-Drop-Access-Token: \(.access_token)"' >"$GRANT"
S=$(jq -n --arg n "$(basename -- "$SRC")" --argjson s "$(wc -c <"$SRC" | tr -d ' ')" '{name:$n, total_size:$s}' |
  curl -sS -b "$JAR" -H @"$GRANT" -H 'Content-Type: application/json' "$B/pub/drops/$DROP/uploads" --data-binary @- |
  jq -er .session.id)
curl -sS -b "$JAR" -H @"$GRANT" -H 'Content-Type: application/octet-stream' \
  -X PUT "$B/pub/drops/$DROP/uploads/$S?offset=0&finish=true" --data-binary @"$SRC" | jq .session
rm -f -- "$JAR" "$GRANT"
```

Above 8 MiB, send chunks as in [Upload](#upload). Success is
`"status":"completed"`.

## Comments and notifications

`GET` and `POST /files/{FID}/comments` with `{"body":"..."}`; answer with
`POST /comments/{id}/replies`; close a thread with `POST /comments/{id}/resolve`.
`PATCH` and `DELETE` on `/comments/{id}` and `/comment-replies/{id}` change the
user's own text. Workspace members are notified in Drive. Mark notifications read
with `POST /notifications/{id}/read` only when the user has dealt with them.

## Control the user's desktop app

This works after the user has paired the desktop and turned on agent control
there. The desktop fetches commands itself, so it must be running.

```bash
curl -sS -H @"$AUTH" "$B/desktop-agent/devices" | jq '.devices[] | {id, platform, state, last_seen_at}'
CMD=$(jq -n --arg d "$DEVICE" --arg r "$(uuidgen | tr A-F a-f)" \
    '{request_id:$r, device_id:$d, kind:"sync_now", payload:{}}' |
  curl -sS --fail-with-body -H @"$AUTH" -H 'Content-Type: application/json' "$B/desktop-agent/commands" --data-binary @- |
  jq -er .id)
for _ in $(seq 60); do
  ST=$(curl -sS -H @"$AUTH" "$B/desktop-agent/commands/$CMD")
  case $(jq -r .status <<<"$ST") in queued|leased|acknowledged|running|relaunch_pending|cancel_requested) sleep 5;; *) break;; esac
done
jq '{status, terminal_code, result}' <<<"$ST"
```

- Only `succeeded` is success. `expired` means the desktop never took the command:
  check `last_seen_at`. `requires_local_gesture` means the person must act at the
  desktop, for example to add a new folder.
- `payload` is always required. The kinds and their payloads are in
  [Remote desktop actions](reference.md#remote-desktop-actions).
- After a lost answer, send the identical request again. For a new action use a
  new lowercase `request_id`.
- `desktop_view` with `{"section":"reviews"}` lists files that wait for a
  decision. Show them to the user and act with `prepare_review_action`, then
  `confirm_review_action`, only on their choice: some actions delete a copy.
- Ask before `disconnect` and `install_desktop_update`.
- `sync_now` does not name files. To prove that a file was synced, find it in
  Drive and compare `content_hash`.

## Administrator work

Only when `/auth/me` says `is_admin: true`; other tokens get `403`. Typed
confirmations and passwords that a route asks for still come from the person.

- `POST /workspaces` with `{name, owner_email}`; `/admin/auth/users` for accounts.
- `POST /admin/auth/users/{email}/password-reset-link` returns a secret one-time
  link. Save it to a private file for the administrator; do not print it.
- `POST /admin/backups`, `/validate` and `/restore` answer `202` with a job. Poll
  `GET /admin/backup-jobs/{job_id}` until `succeeded`, `failed` or `interrupted`.
  A backup file is not encrypted.
- `/debug/...` routes are diagnostics with most ids replaced by opaque
  references. You do not need them to check your own work.

## More in the reference

[Files](reference.md#files) ·
[Uploads](reference.md#resumable-uploads) ·
[Sync, manifests and delta](reference.md#sync) ·
[Sharing and drops](reference.md#sharing-and-drops) ·
[Folder templates](reference.md#folder-templates) ·
[Office](reference.md#office-edit-bridge) ·
[rclone import and export](reference.md#import--export-rclone-style) ·
[Google Drive subset](reference.md#google-drive-api-subset) ·
[WebDAV](reference.md#webdav) ·
[Accounts and 2FA](reference.md#local-auth-and-2fa) ·
[Agent tokens](reference.md#account-wide-delegated-agents) ·
[Admin](reference.md#admin) ·
[Debug](reference.md#debug-api)

Behaviour in full: [API.md](../../docs/public/API.md).
