// Summary surface (D19/D21/D23): sidebar widget + footer status, totals only.
//
// H1 boundary: the widget carries snapshot totals and the last-sync age. It
// never carries per-call data (that is chrome) and never a "last capture" line.
// Refreshes are coalesced into one window (D24) and rendered only when the
// snapshot hash actually changed, so an idle session costs no TUI work.

/** @typedef {import("./types.d.ts").SummaryPayload} SummaryPayload */

export const WIDGET_ID = "mnemora-quipu";
export const STATUS_ID = "mnemora-quipu";
export const DEBOUNCE_MS = 250;
export const ONLINE_STATUS = "quipu · online";
export const OFFLINE_STATUS = "quipu · offline";

/** Compact age for the last-sync line: 12s / 2m / 3h / 2d, `never` when absent. */
export function formatAge(seconds) {
  if (typeof seconds !== "number" || !Number.isFinite(seconds) || seconds < 0) return "never";
  if (seconds < 60) return `${Math.floor(seconds)}s ago`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m ago`;
  if (seconds < 86400) return `${Math.floor(seconds / 3600)}h ago`;
  return `${Math.floor(seconds / 86400)}d ago`;
}

/**
 * Widget lines for one `/summary` payload — totals only, stable order.
 * @param {SummaryPayload} summary
 * @returns {string[]}
 */
export function formatWidget(summary) {
  const totals = summary?.totals ?? {};
  const lines = [
    `Quipu · ${summary?.scope ?? "unscoped"}`,
    `facts ${totals.facts ?? 0} · nodes ${totals.nodes ?? 0} · edges ${totals.edges ?? 0}`,
  ];
  if (typeof totals.pending_reviews === "number") {
    lines.push(`review ${totals.pending_reviews} pending`);
  }
  lines.push(`sync ${formatAge(summary?.last_sync?.age_seconds)}`);
  return lines;
}

/**
 * Coalescing widget/status surface.
 *
 * `refresh()` schedules at most one `/summary` fetch per `debounceMs` window;
 * the fetch re-renders the widget only when the snapshot text changed. Failures
 * flip the status to offline and drop a stale widget; they never throw.
 *
 * @param {{ client: { summary: () => Promise<import("./types.d.ts").DaemonResult<SummaryPayload>> }, ui: import("./types.d.ts").UiApi, debounceMs?: number, widgetId?: string, statusId?: string }} options
 */
export function createSummarySurface(options) {
  const { client, ui } = options;
  const debounceMs = options.debounceMs ?? DEBOUNCE_MS;
  const widgetId = options.widgetId ?? WIDGET_ID;
  const statusId = options.statusId ?? STATUS_ID;

  let timer = null;
  let disposed = false;
  let lastHash = null;
  let rendered = false;

  async function render() {
    const response = await client.summary();
    if (disposed) return;
    if (!response.ok) {
      lastHash = null;
      if (rendered) {
        ui.setWidget(widgetId, undefined);
        rendered = false;
      }
      ui.setStatus(statusId, OFFLINE_STATUS);
      return;
    }
    const lines = formatWidget(response.data);
    const hash = lines.join("\n");
    if (hash !== lastHash) {
      ui.setWidget(widgetId, lines);
      lastHash = hash;
      rendered = true;
    }
    ui.setStatus(statusId, ONLINE_STATUS);
  }

  return {
    /** Request a snapshot; coalesced inside the debounce window. */
    refresh() {
      if (disposed || timer !== null) return;
      timer = setTimeout(() => {
        timer = null;
        render().catch(() => {});
      }, debounceMs);
      // An idle harness may be waiting on an empty event loop; the refresh
      // must not keep the process alive on its own.
      if (typeof timer.unref === "function") timer.unref();
    },
    /** Stop future refreshes (session_shutdown, D27-PA11). */
    dispose() {
      disposed = true;
      if (timer !== null) {
        clearTimeout(timer);
        timer = null;
      }
    },
    get disposed() {
      return disposed;
    },
  };
}
