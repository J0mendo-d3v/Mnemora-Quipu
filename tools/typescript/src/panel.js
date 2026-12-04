// Quipu panel (D23 interaction contract; visual pass deferred).
//
// Opened by /quipu (review view) or /quipu doctor (diagnostics view) and by
// ctrl+q. Keys are the frozen contract: ↑↓ move · ↵ accept · e detail · s sync ·
// q close for review; ↑↓ move · q close for diagnostics. The panel reads the
// same daemon client as the tools; a stopped daemon degrades to an offline
// banner instead of throwing. The doctor view is the on-demand `/doctor`
// surface (routine refreshes never call it) and may show each check's full
// detail.

/** @typedef {import("./types.d.ts").PanelComponent} PanelComponent */

const HINTS = "↑↓ move · ↵ accept · e detail · s sync · q close";
const DOCTOR_HINTS = "↑↓ move · q close";

function truncateLine(text, width) {
  if (!Number.isFinite(width) || width <= 0) return text;
  const chars = [...text];
  if (chars.length <= width) return text;
  return `${chars.slice(0, Math.max(0, width - 1)).join("")}…`;
}

/** Banner for a failed panel load: only an unreachable daemon is offline. */
function failureMessage(response) {
  return response.offline === true ? `offline: ${response.error}` : response.error;
}

function rowLabel(row) {
  const kind = row?.kind ?? row?.type ?? "candidate";
  const label = row?.label ?? row?.status ?? "";
  return `#${row?.id ?? "?"} ${kind}${label ? ` · ${label}` : ""}`;
}

/**
 * Build the `ui.custom` factory for the review or diagnostics panel.
 * @param {{ client: import("./types.d.ts").DaemonClient, view?: "review" | "doctor" }} options
 */
export function createPanel(options) {
  const { client } = options;
  const view = options.view === "doctor" ? "doctor" : "review";

  return (tui, _theme, keybindings, done) => {
    const state = {
      rows: [],
      checks: [],
      index: 0,
      detail: false,
      loaded: false,
      message: null,
      closed: false,
    };

    const matches = (data, id, fallback) =>
      keybindings && typeof keybindings.matches === "function" ? keybindings.matches(data, id) : data === fallback;

    const repaint = () => {
      if (typeof tui?.requestRender === "function") tui.requestRender();
    };

    async function load() {
      if (view === "doctor") {
        const response = await client.doctor();
        if (state.closed) return;
        if (!response.ok) {
          state.checks = [];
          state.message = failureMessage(response);
        } else {
          const checks = response.data?.checks ?? [];
          state.checks = Array.isArray(checks) ? checks : [];
          state.message = null;
        }
        state.index = Math.min(state.index, Math.max(0, state.checks.length - 1));
        state.loaded = true;
        repaint();
        return;
      }

      const response = await client.review({ action: "list" });
      if (state.closed) return;
      if (!response.ok) {
        state.rows = [];
        state.message = failureMessage(response);
      } else {
        const rows = response.data?.candidates ?? response.data?.rows ?? [];
        state.rows = Array.isArray(rows) ? rows : [];
        state.message = null;
      }
      state.index = Math.min(state.index, Math.max(0, state.rows.length - 1));
      state.loaded = true;
      repaint();
    }

    async function accept(row) {
      const response = await client.review({ action: "accept", candidate_id: row.id });
      state.message = response.ok ? `accepted #${row.id}` : `accept failed: ${response.error}`;
      repaint();
      if (response.ok) await load();
    }

    async function sync() {
      const response = await client.sync({});
      state.message = response.ok ? "sync requested" : `sync failed: ${response.error}`;
      repaint();
      if (response.ok) await load();
    }

    load().catch(() => {
      state.message = "offline: daemon unreachable";
      state.loaded = true;
      repaint();
    });

    const component = {
      render(width) {
        if (view === "doctor") {
          const lines = ["Quipu doctor" + (state.checks.length > 0 ? ` · ${state.checks.length} checks` : "")];
          if (!state.loaded) lines.push("loading…");
          if (state.message) lines.push(state.message);
          state.checks.forEach((check, index) => {
            const marker = index === state.index ? "›" : " ";
            lines.push(`${marker} ${check?.status ?? "?"} ${check?.name ?? "?"} · ${check?.detail ?? ""}`);
          });
          if (state.loaded && state.checks.length === 0 && !state.message) lines.push("no checks reported");
          lines.push(DOCTOR_HINTS);
          return lines.map((line) => truncateLine(line, width));
        }

        const lines = ["Quipu review" + (state.rows.length > 0 ? ` · ${state.rows.length} candidate(s)` : "")];
        if (!state.loaded) lines.push("loading…");
        if (state.message) lines.push(state.message);
        state.rows.forEach((row, index) => {
          lines.push(`${index === state.index ? "›" : " "} ${rowLabel(row)}`);
        });
        if (state.loaded && state.rows.length === 0 && !state.message) lines.push("no pending candidates");
        const selected = state.rows[state.index];
        if (state.detail && selected) lines.push(`detail: ${JSON.stringify(selected)}`);
        lines.push(HINTS);
        return lines.map((line) => truncateLine(line, width));
      },
      handleInput(data) {
        if (matches(data, "tui.select.up", "\u001b[A")) {
          if (state.index > 0) state.index -= 1;
        } else if (matches(data, "tui.select.down", "\u001b[B")) {
          const length = view === "doctor" ? state.checks.length : state.rows.length;
          if (state.index < length - 1) state.index += 1;
        } else if (view === "review" && matches(data, "tui.select.confirm", "\r")) {
          const selected = state.rows[state.index];
          if (selected) accept(selected).catch(() => {});
        } else if (view === "review" && data === "e") {
          state.detail = !state.detail;
        } else if (view === "review" && data === "s") {
          sync().catch(() => {});
        } else if (data === "q" || matches(data, "tui.select.cancel", "\u001b")) {
          state.closed = true;
          done(null);
          return;
        }
        repaint();
      },
      invalidate() {},
    };

    return component;
  };
}
