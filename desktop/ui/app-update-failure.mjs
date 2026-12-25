// Plain words for an update that did not happen. The offer stays; `retry` says whether
// pressing "Download and install" again can work while the app runs where it does.
// `details` is for App settings only. The technical text is in the log of the app.

export function describeUpdateFailure(raw, { mac = false, checking = false } = {}) {
  // The folder of the app has a name of the person, which must not choose the text.
  const words = raw.replace(/ at path "[^"]*"/g, "");
  // On macOS the updater first makes this folder beside the app. A read-only refusal there is
  // certain to repeat; a read-only temporary folder, or any other refusal, can pass.
  const readOnly = /read-only file system|os error 30\b/i.test(words);
  if (mac && readOnly && raw.includes("/.tauri-verified-app-")) {
    return { retry: false, text: "ShellX Drive cannot be updated from where it runs now, such as its disk image. Drag ShellX Drive Desktop to Applications, quit this one and open the one in Applications." };
  }
  if (/authentication failed or was cancelled/i.test(words)) {
    return { retry: true, text: "The password was not accepted or the question was closed. Try again." };
  }
  if (readOnly) {
    return { retry: true, text: "The update could not be written, because a folder it needs is read-only. Try again when it can be written.", details: /at path "([^"]+)"/.exec(raw)?.[1] ?? raw };
  }
  if (/permission denied|access is denied|operation not permitted|os error (5|13)\b/i.test(words)) {
    return { retry: true, text: "ShellX Drive was not allowed to write the update. Close other programs that may be using it and try again." };
  }
  if (/release identity|signature/i.test(words)) {
    return { retry: true, text: `The update did not pass the safety check, so it was not ${checking ? "offered" : "installed"}. Try again later. If it happens again, get the app from the releases page.` };
  }
  if (/error sending request|error decoding response|could not fetch a valid release|download request failed|connection|connect error|timed out|timeout|dns|network/i.test(words)) {
    return { retry: true, text: `The update could not be ${checking ? "checked" : "downloaded"}. Check your connection and try again.` };
  }
  if (/^a sync is running/i.test(raw)) return { retry: true, text: raw };
  return { retry: true, text: checking ? "The update could not be checked. Try again." : "The update was not installed. Try again.", details: raw };
}

// A failed install or check keeps the offered version on screen.
export function keepUpdateOffer(state, raw, options) {
  return { ...state, status: "available", received: 0, total: null, error: raw, failure: describeUpdateFailure(raw, options) };
}
