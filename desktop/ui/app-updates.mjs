export function emptyDesktopUpdateState() {
  return { status: "idle", info: null, error: "", received: 0, total: null };
}

export function desktopUpdatePercent(state) {
  if (!Number.isFinite(state.total) || state.total <= 0) return null;
  return Math.min(100, Math.floor((state.received / state.total) * 100));
}

export function applyDesktopUpdateEvent(state, message) {
  if (!message || typeof message.event !== "string") return state;
  if (message.event === "started") {
    const total = Number(message.data?.contentLength);
    return { ...state, status: "downloading", received: 0, total: Number.isFinite(total) && total > 0 ? total : null };
  }
  if (message.event === "progress") {
    const chunk = Number(message.data?.chunkLength);
    return { ...state, status: "downloading", received: state.received + (Number.isFinite(chunk) && chunk > 0 ? chunk : 0) };
  }
  if (message.event === "downloaded") return { ...state, status: "installing" };
  if (message.event === "verified" || message.event === "restarting") return { ...state, status: "restarting" };
  return state;
}

// What moves while an update is installed, the same on every page. The page paints
// this part alone while the pieces arrive.
export function renderDesktopUpdateProgress(state) {
  if (state.status === "downloading") {
    const percent = desktopUpdatePercent(state);
    const text = percent === null ? "Downloading the update…" : `Downloading the update… ${percent}%`;
    return `<div class="desktop-update-progress" data-update-progress role="status"><span>${text}</span><progress ${percent === null ? "" : `value="${percent}"`} max="100"></progress></div>`;
  }
  if (state.status === "installing") return `<p class="update-current" role="status">Installing the update…</p>`;
  if (state.status === "restarting") return `<p class="update-current" role="status">ShellX Drive restarts now to finish the update.</p>`;
  return "";
}

export function renderDesktopUpdateNotice(state, escape) {
  const version = escape(state.info?.version || "new");
  const progress = renderDesktopUpdateProgress(state);
  if (progress) return `<section class="desktop-update-notice" aria-label="Update"><div><strong>ShellX Drive ${version}</strong>${progress}</div></section>`;
  if (state.status !== "available") return "";
  const notes = state.info?.notes ? `<span>${escape(state.info.notes.slice(0, 500))}</span>` : "";
  const next = state.failure ? `<span role="alert">${escape(state.failure.text)}${state.failure.details ? " App settings shows the details." : ""}</span>` : "<span>ShellX Drive restarts after the update.</span>";
  const install = state.failure?.retry === false ? "" : `<button class="button" data-action="desktop-update-install">Download and install</button>`;
  return `<section class="desktop-update-notice" role="status" aria-label="New version"><div><strong>ShellX Drive ${version} is available</strong>${notes}${next}</div>${install}</section>`;
}

export function renderDesktopUpdateRecoveryNotice(targetVersion, currentVersion, escape) {
  if (!targetVersion) return "";
  const target = escape(targetVersion);
  const current = escape(currentVersion || "an earlier version");
  return `<section class="desktop-update-notice" role="alert" aria-label="Update not installed"><div><strong>The update was not installed</strong><span>ShellX Drive could not change to version ${target}. Version ${current} is still running.</span></div><button class="button" data-action="desktop-update-open">Open App settings</button></section>`;
}

function renderFailure(state, escape) {
  const text = state.failure?.text || state.error || "The update could not be checked. Try again.";
  const details = state.failure?.details ? `<p class="when">Details: ${escape(state.failure.details)}</p>` : "";
  return `<p class="diagnostic" role="alert">${escape(text)}</p>${details}`;
}

export function renderDesktopUpdate(state, currentVersion, escape) {
  const version = escape(currentVersion || "version unavailable");
  let body = `<p class="when">Every update is checked before it is installed.</p><p class="when">Third-party licences: see THIRD-PARTY-NOTICES.txt, installed with the app.</p>`;
  if (state.status === "checking") {
    body += `<p class="when" role="status">Checking for updates…</p>`;
  } else if (state.status === "current") {
    body += `<p class="update-current" role="status">ShellX Drive is up to date.</p>`;
  } else if (state.status === "available") {
    body += `<div class="desktop-update-available" role="status"><strong>Version ${escape(state.info?.version || "new")} is available</strong>${state.info?.notes ? `<p>${escape(state.info.notes.slice(0, 500))}</p>` : ""}<p>ShellX Drive restarts after the update.</p></div>`;
    if (state.failure) body += renderFailure(state, escape);
  } else if (state.status === "error") {
    body += renderFailure(state, escape);
  } else {
    body += renderDesktopUpdateProgress(state);
  }
  const busy = ["checking", "downloading", "installing", "restarting"].includes(state.status);
  const stuck = state.status === "available" && state.failure?.retry === false;
  const action = !stuck && ["available", "downloading", "installing", "restarting"].includes(state.status)
    ? ""
    : `<div class="action-row"><button class="button" data-action="desktop-update-check" ${busy ? "disabled" : ""}>Check for updates</button></div>`;
  const availableAction = state.status === "available" && !stuck
    ? `<div class="action-row"><button class="button primary" data-action="desktop-update-install">Download and install</button></div>`
    : "";
  return `<section class="settings-section" aria-labelledby="desktop-update-heading"><h3 id="desktop-update-heading">Updates</h3><p class="app-version">Installed version ${version}</p>${body}${action}${availableAction}</section>`;
}
