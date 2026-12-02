// Mnemora-Quipu pi extension entry (F5 / T9, contracts D19/D21/D23).
//
// What this file registers (all through the public `ExtensionAPI`, never by
// patching the harness — D9/D21):
//   • 11 quipu_* tools (tools.js) against one daemon HTTP client (daemon.js)
//   • session_start  → resolve this project's canonical scope once (GET
//                      /scope?root=<cwd>) so every quipu_* request names it,
//                      fetch /summary, set the footer status and show the
//                      totals-only widget only while the daemon is degraded or
//                      offline (setWidget/setStatus, T9); a healthy daemon keeps
//                      the chip alone and the widget hidden
//   • session_shutdown → clear widget, status offline (D27-PA11)
//   • /quipu command (review panel) and /quipu doctor (on-demand diagnostics)
//     + ctrl+q shortcut → review panel (`ctx.ui.custom`, D23)
//   • a coalesced (≥250ms), hash-compared widget refresh after every successful
//     quipu_* write and after quipu_sync (D24); while degraded that write also
//     refreshes /doctor, the only other time the heavy endpoint is fetched.
//
// Daemon: local HTTP on 127.0.0.1:7461 (override MNEMORA_QUIPU_URL).
// MCP: the same daemon client is exposed by `dist/mcp.js` (mnemora-quipu-mcp).

import { createDaemonClient, HEALTH } from "./daemon.js";
import { buildTools } from "./tools.js";
import { createSummarySurface, OFFLINE_STATUS, STATUS_ID, WIDGET_ID } from "./widget.js";
import { createPanel } from "./panel.js";

/**
 * @param {import("./types.d.ts").ExtensionAPI} pi
 */
export default function activate(pi) {
  const client = createDaemonClient();
  /** @type {{ refresh: () => void, dispose: () => void } | null} */
  let surface = null;

  // Resolve this session's scope once (F3) and hand it to the client's single
  // choke point (daemon.js), which merges it into every scoped request.
  const rememberScope = async () => {
    const resolved = await client.resolveScope(process.cwd());
    const scope = resolved.ok && typeof resolved.data?.scope === "string" ? resolved.data.scope : undefined;
    client.setScope(scope);
  };

  const openPanel = async (ctx, args) => {
    if (!ctx?.hasUI) {
      ctx?.ui?.notify?.("Quipu panel needs the interactive TUI", "info");
      return;
    }
    const view = String(args ?? "").trim().split(/\s+/)[0] === "doctor" ? "doctor" : "review";
    await ctx.ui.custom(createPanel({ client, view }));
    // The doctor view refreshed the client's checks; repaint the chip/widget
    // once it closes so the footer reflects what the user just saw.
    if (view === "doctor") surface?.refresh();
  };

  // Successful writes refresh the snapshot; while degraded they also refresh
  // the heavier /doctor checks, so recovery needs no extra manual call.
  const onWrite = () => {
    if (client.health().state === HEALTH.degraded) {
      client
        .doctor()
        .then(() => surface?.refresh())
        .catch(() => {});
      return;
    }
    surface?.refresh();
  };

  for (const tool of buildTools({ client, onWrite })) {
    pi.registerTool(tool);
  }

  pi.registerCommand("quipu", {
    description: "Open the Quipu panel (review queue, sync; `/quipu doctor` for diagnostics)",
    handler: (args, ctx) => openPanel(ctx, args),
  });

  pi.registerShortcut("ctrl+q", {
    description: "Open the Quipu review panel",
    handler: (ctx) => openPanel(ctx, ""),
  });

  pi.on("session_start", async (_event, ctx) => {
    // Unit G5 (F3): the daemon may be a service whose own working directory is
    // not this project, so the session asks once for this project's canonical
    // scope and the client names it on every scoped request from then on. A
    // daemon that cannot answer (down, slow, no root) stores nothing and the
    // requests stay exactly as they were — no log line, no user-visible noise.
    surface?.dispose();
    surface = createSummarySurface({ client, ui: ctx.ui });
    await rememberScope();
    surface.refresh();
  });

  pi.on("session_shutdown", async (_event, ctx) => {
    surface?.dispose();
    surface = null;
    ctx.ui.setWidget(WIDGET_ID, undefined);
    ctx.ui.setStatus(STATUS_ID, OFFLINE_STATUS);
  });
}
