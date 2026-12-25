// A server without a sign-in does not sync, and only the person can change that.
export function serversToSignIn(connections) {
  return connections.filter(({ lifecycle, view }) => lifecycle === "active"
    && view.status === "needs_reconnect" && !view.disconnectCleanupPending);
}

export function renderSignInNotice(servers, withButton, escape) {
  if (!servers.length) return "";
  const one = servers.length === 1;
  const names = servers.map(({ name }) => escape(name)).join(", ");
  const button = withButton ? `<button class="button" data-action="notice-signin" data-connection-id="${escape(servers[0].id)}">Sign in again</button>` : "";
  return `<section class="desktop-update-notice" role="status" aria-label="Sign in again"><div><strong>${names} ${one ? "needs" : "need"} you to sign in again</strong> <span>${one ? "Its" : "Their"} files do not sync until then.</span></div>${button}</section>`;
}
