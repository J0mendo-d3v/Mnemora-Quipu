// Mnemora-Quipu pi extension entry (F5 / T9, contracts D19/D21/D23).
//
// What this file registers (all through the public `ExtensionAPI`, never by
// patching the harness — D9/D21):
//   • 11 quipu_* tools (tools.js) against one daemon HTTP client (daemon.js)
//   • session_start  → fetch /summary, inject the totals-only widget +
//                      footer status (setWidget/setStatus)
//   • session_shutdown → clear widget, status offline (D27-PA11)
//   • /quipu command + ctrl+q shortcut → review panel (`ctx.ui.custom`, D23)
//   • a coalesced (≥250ms), hash-compared widget refresh after every successful
//     quipu_* write and after quipu_sync (D24)
//
// Daemon: local HTTP on 127.0.0.1:7461 (override MNEMORA_QUIPU_URL).
// MCP: the same daemon client is exposed by `dist/mcp.js` (mnemora-quipu-mcp).

import { createDaemonClient } from "./daemon.js";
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

  const openPanel = async (ctx) => {
    if (!ctx?.hasUI) {
      ctx?.ui?.notify?.("Quipu panel needs the interactive TUI", "info");
      return;
    }
    await ctx.ui.custom(createPanel({ client }));
  };

  for (const tool of buildTools({ client, onWrite: () => surface?.refresh() })) {
    pi.registerTool(tool);
  }

  pi.registerCommand("quipu", {
    description: "Open the Quipu graph panel (review queue, sync)",
    handler: (_args, ctx) => openPanel(ctx),
  });

  pi.registerShortcut("ctrl+q", {
    description: "Open the Quipu panel",
    handler: (ctx) => openPanel(ctx),
  });

  pi.on("session_start", async (_event, ctx) => {
    surface?.dispose();
    surface = createSummarySurface({ client, ui: ctx.ui });
    surface.refresh();
  });

  pi.on("session_shutdown", async (_event, ctx) => {
    surface?.dispose();
    surface = null;
    ctx.ui.setWidget(WIDGET_ID, undefined);
    ctx.ui.setStatus(STATUS_ID, OFFLINE_STATUS);
  });
}
