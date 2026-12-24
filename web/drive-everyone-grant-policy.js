// Server-admin control for Drive-wide human item grants. It deliberately uses
// a separate endpoint: workspace owners cannot broaden this server policy.
(() => {
  function createController({ api, relativeTime, showToast } = {}) {
    const form = document.getElementById("admin-everyone-grant-policy-form");
    const enabled = document.getElementById("admin-everyone-grant-policy-enabled");
    const output = document.getElementById("admin-everyone-grant-policy-output");
    const card = form?.closest("article");
    const saveButton = form?.querySelector('button[type="submit"]');
    let policy = null;
    let latestLoad = 0;

    function setEditable(editable) {
      if (enabled) enabled.disabled = !editable;
      if (saveButton) saveButton.disabled = !editable;
    }

    // Without a policy read from the server the control shows no value and
    // cannot be saved, so a default is never taken for the current setting.
    function forget(message) {
      policy = null;
      setEditable(false);
      if (enabled) enabled.selectedIndex = -1;
      if (output) output.textContent = message;
    }

    function setAvailable(available) {
      if (card) card.hidden = !available;
      if (!available) {
        latestLoad += 1;
        forget("");
      }
    }

    function render() {
      if (!policy) return;
      if (enabled) enabled.value = String(policy.everyone_grants_enabled === true);
      setEditable(true);
      if (output) {
        const state = policy.everyone_grants_enabled ? "Allowed" : "Blocked";
        const updated = policy.updated_at ? ` Last changed ${relativeTime(policy.updated_at)}.` : "";
        output.textContent = `${state}. Turning this off keeps existing everyone access active until its owner removes it, but blocks new or changed everyone access.${updated}`;
      }
    }

    async function load() {
      const request = ++latestLoad;
      forget("Loading the current policy.");
      try {
        const data = await api("/admin/human-sharing-policy");
        if (request !== latestLoad) return data;
        if (!data?.policy) throw new Error("The server returned no policy.");
        policy = data.policy;
        render();
        return data;
      } catch (error) {
        if (request === latestLoad) {
          forget(`Could not load the everyone access policy. Close and reopen Workspace settings to try again. ${error?.message || ""}`.trim());
        }
        throw error;
      }
    }

    async function save(event) {
      event?.preventDefault();
      if (!policy) return null;
      const data = await api("/admin/human-sharing-policy", {
        method: "PATCH",
        body: JSON.stringify({ everyone_grants_enabled: enabled?.value === "true" }),
      });
      policy = data?.policy || null;
      render();
      showToast?.("Everyone access policy saved.");
      return data;
    }

    form?.addEventListener("submit", (event) => {
      save(event).catch(async (error) => {
        // Show what the server holds now, not the choice that was not saved.
        await load().catch(() => {});
        if (output) output.textContent = String(error?.message || "Could not save everyone access policy.");
      });
    });
    forget("");
    return Object.freeze({ load, save, setAvailable });
  }

  window.ShellXDriveEveryoneGrantPolicy = Object.freeze({ createController });
})();
