export const HISTORY_PAGE_SIZE = 5;
export const HISTORY_RANGES = new Set(["24h", "7d", "30d", "all"]);

export function emptyHistoryState() {
  return { query: "", range: "7d", page: 1 };
}

export function activityHistoryPage(entries, state, now = new Date()) {
  const query = String(state.query ?? "").trim().toLocaleLowerCase();
  const range = HISTORY_RANGES.has(state.range) ? state.range : "7d";
  const cutoff = rangeCutoff(range, now);
  const filtered = (Array.isArray(entries) ? entries : [])
    .filter((entry) => {
      const at = new Date(entry.at);
      if (Number.isNaN(at.valueOf()) || (cutoff && at < cutoff)) return false;
      if (!query) return true;
      return [entry.direction, entry.path, entry.relativePath, entry.relative_path, entry.result]
        .some((value) => String(value ?? "").toLocaleLowerCase().includes(query));
    })
    .sort((left, right) => new Date(right.at) - new Date(left.at));
  const pageCount = Math.max(1, Math.ceil(filtered.length / HISTORY_PAGE_SIZE));
  const requestedPage = Number.isFinite(Number(state.page)) ? Math.trunc(Number(state.page)) : 1;
  const page = Math.min(pageCount, Math.max(1, requestedPage));
  const start = (page - 1) * HISTORY_PAGE_SIZE;
  return {
    entries: filtered.slice(start, start + HISTORY_PAGE_SIZE),
    page,
    pageCount,
    total: filtered.length,
  };
}

export function bindActivityHistory(root, state, onChange) {
  root.querySelector("#history-filter-form")?.addEventListener("submit", (event) => {
    event.preventDefault();
    const data = new FormData(event.currentTarget);
    const range = String(data.get("historyRange"));
    onChange({
      query: String(data.get("historyQuery") ?? "").trim(),
      range: HISTORY_RANGES.has(range) ? range : "7d",
      page: 1,
    }, "#history-filter-form input[name='historyQuery']");
  });
  root.querySelector("[data-action='history-clear']")?.addEventListener("click", () => {
    onChange(emptyHistoryState(), "#history-filter-form input[name='historyQuery']");
  });
  // The pressed button keeps the focus. At the first and the last page it is
  // switched off, and the other one gets it.
  const [previous, next] = ["[data-action='history-previous']", "[data-action='history-next']"];
  root.querySelector(previous)?.addEventListener("click", () => {
    const page = Math.max(1, state.page - 1);
    onChange({ ...state, page }, page > 1 ? previous : next);
  });
  root.querySelector(next)?.addEventListener("click", (event) => {
    const page = state.page + 1;
    onChange({ ...state, page }, page < Number(event.currentTarget.dataset.pages) ? next : previous);
  });
}

function rangeCutoff(range, now) {
  const milliseconds = { "24h": 24 * 60 * 60 * 1000, "7d": 7 * 24 * 60 * 60 * 1000, "30d": 30 * 24 * 60 * 60 * 1000 }[range];
  return milliseconds ? new Date(now.valueOf() - milliseconds) : null;
}
