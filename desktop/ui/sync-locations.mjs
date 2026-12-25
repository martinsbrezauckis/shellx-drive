export function normalizeSyncLocations(rawLocations, activePairId, fallback = null) {
  const normalized = (Array.isArray(rawLocations) ? rawLocations : []).map((location) => ({
    id: String(location.id ?? ""),
    driveLocation: String(location.driveLocation ?? location.drive_location ?? ""),
    localRoot: String(location.localRoot ?? location.local_root ?? ""),
    active: Boolean(location.active),
    syncStatus: String(location.syncStatus ?? location.sync_status ?? location.status ?? ""),
    error: String(location.error ?? location.lastError ?? location.last_error ?? ""),
  })).filter((location) => location.id && location.driveLocation && location.localRoot);
  if (normalized.length) {
    return normalized.map((location) => ({
      ...location,
      active: activePairId ? location.id === activePairId : location.active,
    }));
  }
  return fallback?.driveLocation && fallback?.localRoot ? [{
    id: activePairId || "active-location",
    driveLocation: fallback.driveLocation,
    localRoot: fallback.localRoot,
    active: true,
    syncStatus: "",
    error: "",
  }] : [];
}

// The words, and the class that gives them the colour of the state above.
function rootStatus(location, serverStatus = "", isOnly = false) {
  const explicit = location.syncStatus.trim();
  if (explicit === "needs_review") return ["Needs review", "needs-review"];
  if (location.error || explicit === "error") return ["Error", "error"];
  if (explicit === "paused") return ["Paused", "paused"];
  // Without its server nothing syncs, and nobody knows whether a location is in step.
  if (["offline", "needs_reconnect"].includes(serverStatus)) return ["", ""];
  const inStep = ["current", "managed", "synced"].includes(explicit);
  // The state of a location is from its last sync. With several, the running one may be
  // about another; the only one says what its server says.
  if (explicit === "syncing" || (inStep && isOnly && serverStatus === "syncing")) return ["Syncing", "syncing"];
  return inStep ? ["Synced", "synced"] : ["", ""];
}

export function filterSyncLocations(locations, query = "") {
  const needle = String(query).trim().toLocaleLowerCase();
  if (!needle) return locations;
  return locations.filter((location) => [
    location.driveLocation,
    location.localRoot,
    rootStatus(location)[0],
    location.error,
  ].some((value) => String(value ?? "").toLocaleLowerCase().includes(needle)));
}

export function renderSyncLocations(view, escapeHtml, filter = "") {
  if (!view.syncLocations.length) return "";
  const matching = filterSyncLocations(view.syncLocations, filter);
  const total = view.syncLocations.length;
  const matchingCopy = matching.length === total ? `${total} locations` : `${matching.length} of ${total} locations`;
  const rows = matching.map((location) => {
    const [status, statusClass] = rootStatus(location, view.status, total === 1);
    const reviewDetails = !location.active && location.syncStatus === "needs_review"
      ? `<button class="button sync-location-review" type="button" data-action="review-location" data-pair-id="${escapeHtml(location.id)}" aria-label="Show questions for ${escapeHtml(location.driveLocation)}">Show questions</button>`
      : "";
    return `<li class="sync-location${location.active ? " current-details" : ""}${location.error ? " has-error" : statusClass === "needs-review" ? " has-question" : ""}" data-root-id="${escapeHtml(location.id)}">
    <div class="sync-location-copy">
      <strong>${escapeHtml(location.driveLocation)}</strong>
      <span>${escapeHtml(location.localRoot)}</span>
      ${location.error ? `<small class="sync-location-error">${escapeHtml(location.error)}</small>` : ""}
    </div>
    <div class="sync-location-state">
      <span class="root-status ${statusClass}">${escapeHtml(status)}</span>
      ${reviewDetails}
    </div>
  </li>`;
  }).join("");
  return `<section class="settings-section" aria-labelledby="sync-locations-heading">
    <h3 id="sync-locations-heading" tabindex="-1">Locations</h3>${total > 1 ? `
    <div class="sync-location-tools"><label>Find a location<input type="search" data-sync-locations-filter autocomplete="off" placeholder="Name, folder or status" value="${escapeHtml(filter)}" /></label><output data-sync-locations-count role="status" aria-live="polite">${escapeHtml(matchingCopy)}</output></div>` : ""}
    ${rows ? `<ul class="sync-location-list">${rows}</ul>` : `<p class="empty sync-location-empty">No location matches “${escapeHtml(filter)}”.</p>`}
  </section>`;
}

/** With `showConnected`, what is connected already cannot be chosen again. */
export function renderDiscoveredRoots(locations, escapeHtml, selectedSyncRootId = "", inputName = "syncRootId", showConnected = false) {
  const rows = locations.map((location) => {
    const connected = showConnected && location.connected;
    const state = connected ? "disabled" : location.syncRootId === selectedSyncRootId ? "checked" : "";
    return `<li><label><input type="radio" name="${inputName}" value="${escapeHtml(location.syncRootId)}" ${state} />${escapeHtml(location.label)}${connected ? ` <span class="root-status synced">Connected</span>` : ""}</label></li>`;
  }).join("");
  return `<ul class="discovered-root-list">${rows}</ul>`;
}

export function formatByteSize(bytes) {
  if (bytes === null || bytes === undefined || !Number.isFinite(Number(bytes)) || Number(bytes) < 0) return "Not known yet";
  const value = Number(bytes);
  if (value < 1024) return `${value} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let scaled = value;
  let unit = -1;
  do {
    scaled /= 1024;
    unit += 1;
  } while (scaled >= 1024 && unit < units.length - 1);
  return `${scaled >= 10 ? scaled.toFixed(1) : scaled.toFixed(2)} ${units[unit]}`;
}
