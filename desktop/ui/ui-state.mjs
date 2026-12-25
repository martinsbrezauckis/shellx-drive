export const STATUS = Object.freeze([
  "needs_setup",
  "needs_reconnect",
  "synced",
  "syncing",
  "paused",
  "offline",
  "needs_review",
  "error",
]);

const STATUS_COPY = Object.freeze({
  needs_setup: { label: "Needs setup", action: "Set up Drive", detail: "Adding this server is not finished." },
  needs_reconnect: { label: "Needs sign-in", action: "Sign in again", detail: "Sign in again to go on syncing. Your files stay where they are." },
  synced: { label: "Synced", action: "Open folder", detail: "Your files are up to date." },
  syncing: { label: "Syncing", action: "Show activity", detail: "Files are being compared and copied." },
  paused: { label: "Paused", action: "Resume", detail: "Nothing is synced until you choose Resume sync." },
  offline: { label: "Offline", action: "Try again", detail: "The server cannot be reached. ShellX Drive tries again by itself. You can go on working in your folder." },
  needs_review: { label: "Needs review", action: "Review", detail: "ShellX Drive has a question about your files. The files it is about wait for your answer. Everything else keeps syncing." },
  error: { label: "Error", action: "View error", detail: "Something needs your attention." },
});

export function statusCopy(status) {
  return STATUS_COPY[status] ?? STATUS_COPY.error;
}

// Between two passes the status stays "syncing" while work is left, and then
// Sync now starts the next pass at once.
export function mayRunSync(status, running = status === "syncing") {
  return !running && !["needs_setup", "needs_reconnect", "paused"].includes(status);
}

/** Files that another program has open. That is ordinary work, so it is only said. */
export function openFilesCopy(files) {
  const names = files.map((name) => `“${name}”`);
  if (!names.length) return "";
  if (names.length === 1) return `${names[0]} is open in another program. It will sync when it is closed.`;
  const more = names.length - 3;
  const list = more > 0
    ? `${names.slice(0, 3).join(", ")} and ${more} more ${more === 1 ? "item" : "items"}`
    : `${names.slice(0, -1).join(", ")} and ${names.at(-1)}`;
  return `${list} are open in another program. They will sync when they are closed.`;
}

/** No later sync can find these bytes again, so only the person can end the question. */
export function endsWhenPersonHasLooked(item) {
  return String(item.id ?? "").includes("inbound-replacement");
}

const DELETION_ACTIONS = Object.freeze({
  delete_from_drive: "Move to Drive trash",
  restore_local_copy: "Restore local copy",
  remove_local_copy: "Move local copy to recovery",
  restore_to_drive: "Restore to Drive",
});

export function normalizedReviewAction(action) {
  return String(action ?? "")
    .replace(/([a-z])([A-Z])/g, "$1_$2")
    .replaceAll("-", "_")
    .toLowerCase();
}

export function deletionReviewChoices(item) {
  const kind = String(item.kind ?? item.review_kind ?? "").toLowerCase();
  if (kind !== "local_deletion" && kind !== "remote_deletion" && kind !== "access_removed") return [];
  const choices = (item.actions ?? [])
    .map(normalizedReviewAction)
    .filter((action) => !(Boolean(item.isDirectory ?? item.is_directory) && action === "delete_from_drive"))
    .filter((action) => Object.hasOwn(DELETION_ACTIONS, action));
  return kind === "access_removed"
    ? choices.filter((action) => action === "remove_local_copy")
    : choices;
}

export function reviewActionLabel(action) {
  return DELETION_ACTIONS[normalizedReviewAction(action)] ?? "Unavailable action";
}

export function reviewConfirmationCopy(item, action) {
  // The whole location, which has no path in it and is not counted.
  if (String(item.kind ?? item.review_kind ?? "").toLowerCase() === "access_removed") {
    return `${reviewActionLabel(action)}? This affects the folder of this location on this computer, with everything in it.`;
  }
  const path = item.relativePath ?? item.relative_path ?? "this item";
  const descendants = Number(item.descendantCount ?? item.descendant_count ?? 0);
  const folder = Boolean(item.isDirectory ?? item.is_directory) || descendants > 0;
  const impact = !folder ? "This affects this file."
    : descendants === 0 ? "This affects this empty folder."
    : `This affects this folder and ${descendants} ${descendants === 1 ? "item" : "items"} in it.`;
  return `${reviewActionLabel(action)}: “${path}”? ${impact}`;
}
