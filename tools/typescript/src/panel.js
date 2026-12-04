// Quipu panel (D23 interaction contract; visual pass deferred).
//
// Opened by /quipu (review view) or /quipu doctor (diagnostics view) and by
// ctrl+q. Keys are the frozen contract: ↑↓ move · ↵ accept · e detail · s sync ·
// q close for review; ↑↓ move · q close for diagnostics. `e` is one reveal: on a
// kind's header it opens that kind's candidates, on a candidate it shows the full
// payload. The panel reads the same daemon client as the tools; a stopped
// daemon degrades to an offline banner instead of throwing. The doctor view is
// the on-demand `/doctor` surface (routine refreshes never call it) and may show
// each check's full detail.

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

function rowKind(row) {
  return row?.kind ?? row?.type ?? "candidate";
}

function rowLabel(row) {
  const kind = rowKind(row);
  const label = row?.label ?? row?.status ?? "";
  return `#${row?.id ?? "?"} ${kind}${label ? ` · ${label}` : ""}`;
}

/**
 * What the review panel navigates: one header per candidate kind, in queue
 * order (the daemon lists by id, so the order is stable), and — only for an
 * expanded kind — that kind's own candidates right under its header.
 *
 * Grouping is what makes a 20+ candidate queue workable, and it costs the
 * daemon nothing: `POST /review {action:list}` already names each candidate's
 * `kind`. Nothing here ranks or hides a candidate the daemon returned.
 *
 * @returns {{ kind: string, count: number, row?: any }[]} the selectable items
 */
function visibleItems(rows, expanded) {
  const groups = new Map();
  for (const row of rows) {
    const kind = rowKind(row);
    if (!groups.has(kind)) groups.set(kind, []);
    groups.get(kind).push(row);
  }
  const items = [];
  for (const [kind, members] of groups) {
    items.push({ kind, count: members.length });
    if (expanded.has(kind)) for (const row of members) items.push({ kind, count: members.length, row });
  }
  return items;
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
      /** Kinds whose candidates are visible; a cold start shows headers only. */
      expanded: new Set(),
      loaded: false,
      message: null,
      closed: false,
    };

    const items = () => visibleItems(state.rows, state.expanded);

    /** Keep the cursor on a real item after the queue or an expansion changed. */
    const clampIndex = () => {
      state.index = Math.min(state.index, Math.max(0, items().length - 1));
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
      clampIndex();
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
        // Compact per kind: a collapsed header names the kind and how many wait
        // under it; an expanded one lists its candidates, still one line each.
        items().forEach((item, index) => {
          const marker = index === state.index ? "›" : " ";
          if (item.row) {
            lines.push(`${marker}   ${rowLabel(item.row)}`);
          } else {
            lines.push(`${marker} ${state.expanded.has(item.kind) ? "▾" : "▸"} ${item.kind} · ${item.count}`);
          }
        });
        if (state.loaded && state.rows.length === 0 && !state.message) lines.push("no pending candidates");
        const selected = items()[state.index];
        if (state.detail && selected?.row) lines.push(`detail: ${JSON.stringify(selected.row)}`);
        lines.push(HINTS);
        return lines.map((line) => truncateLine(line, width));
      },
      handleInput(data) {
        if (matches(data, "tui.select.up", "\u001b[A")) {
          if (state.index > 0) state.index -= 1;
        } else if (matches(data, "tui.select.down", "\u001b[B")) {
          const length = view === "doctor" ? state.checks.length : items().length;
          if (state.index < length - 1) state.index += 1;
        } else if (view === "review" && matches(data, "tui.select.confirm", "\r")) {
          // Only a candidate can be accepted: a group header is not a candidate.
          const selected = items()[state.index];
          if (selected?.row) accept(selected.row).catch(() => {});
        } else if (view === "review" && data === "e") {
          // The existing reveal on the selected item: a group header expands or
          // collapses its kind, a candidate shows its full payload.
          const selected = items()[state.index];
          if (selected?.row) {
            state.detail = !state.detail;
          } else if (selected) {
            if (state.expanded.has(selected.kind)) state.expanded.delete(selected.kind);
            else state.expanded.add(selected.kind);
            state.detail = false;
            clampIndex();
          }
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
