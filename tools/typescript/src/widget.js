// Summary surface (D19/D21/D23): sidebar widget + footer status, totals only.
//
// H1 boundary: the widget carries snapshot totals and the last-sync age. It
// never carries per-call data (that is chrome) and never a "last capture" line.
// Refreshes are coalesced into one window (D24) and rendered only when the
// snapshot hash actually changed, so an idle session costs no TUI work.
//
// Health (T9): the widget and the footer chip tell three different situations
// apart — the graph is empty, the daemon is offline, or it answered degraded
// (unhealthy `/status`, or a failing/warning `/doctor` check). The widget only
// exists to report a problem: while the daemon is healthy the screen keeps the
// footer chip alone and the widget is cleared.

import { HEALTH } from "./daemon.js";

/** @typedef {import("./types.d.ts").SummaryPayload} SummaryPayload */

export const WIDGET_ID = "mnemora-quipu";
export const STATUS_ID = "mnemora-quipu";
export const DEBOUNCE_MS = 250;
/** The product mark every chip state carries, next to the title-cased name. */
export const CHIP_ICON = "🧠";
/** The green dot that follows the state text while the chip pulses. */
export const PULSE_DOT = "🟢";
/** How long one interaction keeps the chip green (F2). */
export const PULSE_MS = 700;
export const ONLINE_STATUS = `${CHIP_ICON} Mnemora Quipu · Online`;
export const OFFLINE_STATUS = `${CHIP_ICON} Mnemora Quipu · offline`;
/** No probe has resolved yet, so the chip claims nothing about the daemon. */
export const STARTING_STATUS = `${CHIP_ICON} Mnemora Quipu · starting`;
/** The online chip during the ~0.7 s after an interaction (F2). */
export const PULSE_STATUS = `${ONLINE_STATUS} ${PULSE_DOT}`;
/** Hash of the hidden widget, so hiding is itself a change the surface tracks. */
const HIDDEN_HASH = "\u0000hidden";
/** Explicit emptiness: a reachable daemon with nothing captured yet. */
export const EMPTY_LINE = "sin datos todavía";

/** Compact age for the last-sync line: 12s / 2m / 3h / 2d, `never` when absent. */
export function formatAge(seconds) {
  if (typeof seconds !== "number" || !Number.isFinite(seconds) || seconds < 0) return "never";
  if (seconds < 60) return `${Math.floor(seconds)}s ago`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m ago`;
  if (seconds < 86400) return `${Math.floor(seconds / 3600)}h ago`;
  return `${Math.floor(seconds / 86400)}d ago`;
}

/**
 * Absolute local clock for a failure: `HH:MM`, plus `YYYY-MM-DD ` when it did
 * not happen on the current local day. Absolute on purpose — the surface only
 * re-renders when its text changes (D24), so a relative age would freeze.
 * @param {number} atMs
 * @param {number} nowMs
 */
export function formatClock(atMs, nowMs) {
  const at = new Date(atMs);
  const now = new Date(nowMs);
  const hh = String(at.getHours()).padStart(2, "0");
  const mm = String(at.getMinutes()).padStart(2, "0");
  const sameDay =
    at.getFullYear() === now.getFullYear() && at.getMonth() === now.getMonth() && at.getDate() === now.getDate();
  if (sameDay) return `${hh}:${mm}`;
  const month = String(at.getMonth() + 1).padStart(2, "0");
  const day = String(at.getDate()).padStart(2, "0");
  return `${at.getFullYear()}-${month}-${day} ${hh}:${mm}`;
}

/**
 * Widget lines for one `/summary` payload — totals only, stable order.
 * A reachable daemon with an empty graph states it instead of showing zeros.
 * @param {SummaryPayload} summary
 * @returns {string[]}
 */
export function formatWidget(summary) {
  const totals = summary?.totals ?? {};
  const facts = totals.facts ?? 0;
  const nodes = totals.nodes ?? 0;
  const edges = totals.edges ?? 0;
  const lines = [`Mnemora Quipu · ${summary?.scope ?? "unscoped"}`];
  if (facts === 0 && nodes === 0 && edges === 0) {
    lines.push(EMPTY_LINE);
  } else {
    lines.push(`facts ${facts} · nodes ${nodes} · edges ${edges}`);
    if (typeof totals.pending_reviews === "number") {
      // S13 queue composition: the daemon counts the pending queue by kind, so
      // the line names what waits. An older daemon sends no map and the plain
      // count stays.
      const byKind = totals.pending_reviews_by_kind ?? {};
      const kinds = Object.keys(byKind)
        .sort()
        .map((kind) => `${kind} ${byKind[kind]}`);
      lines.push(
        kinds.length > 0
          ? `review ${totals.pending_reviews} pending · ${kinds.join(", ")}`
          : `review ${totals.pending_reviews} pending`,
      );
    }
  }
  lines.push(`sync ${formatAge(summary?.last_sync?.age_seconds)}`);
  return lines;
}

/** Clock time of the failure that broke the state, `null` when none is known. */
function errorClock(lastError) {
  if (!lastError || typeof lastError.at !== "number") return null;
  return formatClock(lastError.at, Date.now());
}

/**
 * Footer chip for a tracked health snapshot. `ok`/`offline` keep their wording;
 * `degraded` carries the check names when the daemon named them; `unknown` (no
 * probe resolved yet) stays neutral instead of claiming the online green.
 * @param {{ state: string, reasons?: string[] }} health
 */
export function formatStatus(health) {
  if (health?.state === HEALTH.degraded) {
    const reasons = Array.isArray(health.reasons) ? health.reasons : [];
    return reasons.length > 0
      ? `${CHIP_ICON} Mnemora Quipu · degraded: ${reasons.join(", ")}`
      : `${CHIP_ICON} Mnemora Quipu · degraded`;
  }
  if (health?.state === HEALTH.offline) return OFFLINE_STATUS;
  return health?.state === HEALTH.ok ? ONLINE_STATUS : STARTING_STATUS;
}

/** Offline widget: the H1 surface without totals, saying since when. */
function formatOfflineWidget(health) {
  const at = errorClock(health?.lastError);
  return ["Mnemora Quipu", at ? `offline since ${at}` : "offline"];
}

/**
 * Widget lines for one refresh: the totals block plus the health distinction.
 * A failed `/summary` still proves nothing about totals, so it renders offline
 * unless the daemon already told us it is merely degraded.
 * @param {SummaryPayload} summary
 * @param {{ state: string, reasons?: string[], lastError?: object | null }} health
 * @param {boolean} [summaryOk]
 * @returns {string[]}
 */
export function formatHealthWidget(summary, health, summaryOk = true) {
  const state = health?.state ?? HEALTH.unknown;
  if (state === HEALTH.offline || (!summaryOk && state !== HEALTH.degraded)) {
    return formatOfflineWidget(health);
  }
  const lines = summaryOk ? formatWidget(summary) : ["Mnemora Quipu"];
  if (state === HEALTH.degraded) {
    const reasons = Array.isArray(health.reasons) ? health.reasons : [];
    const parts = ["degraded", ...(reasons.length > 0 ? [reasons.join(", ")] : [])];
    const at = errorClock(health.lastError);
    if (at) parts.push(`error since ${at}`);
    lines.push(parts.join(" · "));
  }
  return lines;
}

/**
 * Coalescing widget/status surface.
 *
 * `refresh()` schedules at most one refresh per `debounceMs` window. Each
 * refresh probes `/status` (cheap) and `/summary`, then re-renders the widget
 * only when the snapshot text changed — including the change into and out of
 * the hidden state. While the daemon is healthy the widget is hidden and only
 * the footer chip reports it. Failures render the offline form and flip the
 * chip; they never throw. `/doctor` is never fetched here.
 *
 * The chip also pulses (F2): `activity()` paints the green dot while the daemon
 * is online and re-arms one revert timer, so any interaction blinks green for
 * ~0.7 s and a problem state never does. The surface owns every chip write,
 * the pulse included, so a refresh landing inside the window cannot eat it.
 * Its own snapshot probes are not interactions — the pill reports what the
 * session did, not that it just looked at itself — so they never pulse.
 *
 * @param {{ client: { status: () => Promise<import("./types.d.ts").DaemonResult>, summary: () => Promise<import("./types.d.ts").DaemonResult<SummaryPayload>>, health: () => { state: string, reasons: string[], lastError: { at: number } | null } }, ui: import("./types.d.ts").UiApi, debounceMs?: number, widgetId?: string, statusId?: string }} options
 */
export function createSummarySurface(options) {
  const { client, ui } = options;
  const debounceMs = options.debounceMs ?? DEBOUNCE_MS;
  const widgetId = options.widgetId ?? WIDGET_ID;
  const statusId = options.statusId ?? STATUS_ID;

  let timer = null;
  let pulseTimer = null;
  /** Requests the surface itself has in flight right now: its own probes. */
  let rendering = 0;
  let disposed = false;
  let lastHash = null;

  /**
   * The chip text for one health snapshot: the plain state, except that the
   * pulsing form replaces the online one while a pulse is live.
   */
  function chipText(health) {
    const plain = formatStatus(health);
    return pulseTimer !== null && plain === ONLINE_STATUS ? PULSE_STATUS : plain;
  }

  async function render() {
    rendering += 1;
    try {
      // Routine health probe: `/status` only. `/doctor` is heavier and stays on
      // demand (the panel, or a write while already degraded in main.js).
      await client.status();
      if (disposed) return;
      const response = await client.summary();
      if (disposed) return;
      const health = client.health();
      // The widget only reports a problem: offline or degraded. A healthy daemon
      // clears it, and the unchanged hidden state never repeats the call.
      const lines =
        health.state === HEALTH.offline || health.state === HEALTH.degraded
          ? formatHealthWidget(response.data, health, response.ok)
          : null;
      const hash = lines === null ? HIDDEN_HASH : lines.join("\n");
      if (hash !== lastHash) {
        ui.setWidget(widgetId, lines ?? undefined);
        lastHash = hash;
      }
      ui.setStatus(statusId, chipText(health));
    } finally {
      rendering -= 1;
    }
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
    /**
     * One completed interaction (F3): pulse the chip green, then revert. Only
     * the online state pulses — a starting, offline or degraded chip states a
     * problem and must not blink green. A second interaction inside the window
     * re-arms the single timer instead of stacking another one.
     */
    activity() {
      if (disposed || rendering > 0 || formatStatus(client.health()) !== ONLINE_STATUS) return;
      ui.setStatus(statusId, PULSE_STATUS);
      if (pulseTimer !== null) clearTimeout(pulseTimer);
      pulseTimer = setTimeout(() => {
        pulseTimer = null;
        if (disposed) return;
        // Repaint from the current health, so a state that broke during the
        // window is never overwritten with a stale green online chip.
        ui.setStatus(statusId, chipText(client.health()));
      }, PULSE_MS);
      if (typeof pulseTimer.unref === "function") pulseTimer.unref();
    },
    /** Stop future refreshes (session_shutdown, D27-PA11). */
    dispose() {
      disposed = true;
      if (timer !== null) {
        clearTimeout(timer);
        timer = null;
      }
      if (pulseTimer !== null) {
        clearTimeout(pulseTimer);
        pulseTimer = null;
      }
    },
    get disposed() {
      return disposed;
    },
  };
}
