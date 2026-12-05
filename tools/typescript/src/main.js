// Mnemora-Quipu pi extension entry (F5 / T9, contracts D19/D21/D23).
//
// What this file registers (all through the public `ExtensionAPI`, never by
// patching the harness — D9/D21):
//   • 12 quipu_* tools (tools.js) against one daemon HTTP client (daemon.js)
//   • session_start  → resolve this project's canonical scope once (GET
//                      /scope?root=<cwd>) so every quipu_* request names it,
//                      fetch /summary, set the footer status and show the
//                      totals-only widget only while the daemon is degraded or
//                      offline (setWidget/setStatus, T9); a healthy daemon keeps
//                      the chip alone and the widget hidden. With the scope
//                      resolved it also fetches the decision briefing once
//                      (GET /decisions, unit G6/F2)
//   • before_agent_start → hands that briefing to the agent context exactly
//                      once, at the first run a USER started (unit G6/F3)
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

/** Bytes the session asks the briefing for (unit G6, F2). */
const BRIEFING_MAX_BYTES = 1200;

/**
 * The injected briefing text (unit G6, F3): one header line and one line per
 * fact, plain text. No trim lives here on purpose — the byte budget above
 * bounds the whole payload, and bytes are never fewer than characters in UTF-8,
 * so the text stays well under the 1500-character ceiling.
 *
 * @param {{ scope: string, facts: Array<{ id: number, class: string, text: string }> }} briefing
 */
function briefingContent({ scope, facts }) {
  const count = facts.length === 1 ? "1 fact" : `${facts.length} facts`;
  return [`mnemora decisions for ${scope}: ${count}`, ...facts.map((fact) => `- ${fact.text}`)].join("\n");
}

/**
 * @param {import("./types.d.ts").ExtensionAPI} pi
 */
export default function activate(pi) {
  /** @type {{ refresh: () => void, activity: () => void, dispose: () => void } | null} */
  let surface = null;
  // F3: the session client is the one activity source — every request it
  // completes (a tool call, the scope probe, the briefing) reports here, and
  // only the surface decides whether the chip may pulse. MCP builds its own
  // client, so the stdio server never repaints this chip.
  const client = createDaemonClient({ onActivity: () => surface?.activity() });

  /** The pending decision briefing (unit G6): fetched at session_start, consumed at the first user turn. */
  /** @type {{ scope: string, facts: Array<{ id: number, class: string, text: string }> } | null} */
  let briefing = null;

  // Resolve this session's scope once (F3) and hand it to the client's single
  // choke point (daemon.js), which merges it into every scoped request.
  const rememberScope = async () => {
    const resolved = await client.resolveScope(process.cwd());
    const scope = resolved.ok && typeof resolved.data?.scope === "string" ? resolved.data.scope : undefined;
    client.setScope(scope);
    return scope;
  };

  // Unit G6 (F2): one briefing fetch per session, right after the scope is
  // known. Every failure — down, slow, an error, an empty list — leaves nothing
  // pending, so no turn ever injects one.
  const loadBriefing = async (scope) => {
    const result = await client.decisions({ max_bytes: BRIEFING_MAX_BYTES });
    const facts = result.ok && Array.isArray(result.data?.facts) ? result.data.facts : [];
    return facts.length > 0 ? { scope, facts } : null;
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

  // Unit G6 (F3): the briefing reaches the agent, not the user — it is returned
  // as an intercepted `before_agent_start` message, the documented injection
  // point (turn_start fires once the run already started and returns nothing).
  // Only the first run a USER started gets it, and it is consumed on the way
  // out: no later turn repeats it. Runs started by anything else (a custom
  // message) leave it pending.
  pi.on("before_agent_start", async (event) => {
    if (briefing === null || event?.messageType !== "user") return undefined;
    const pending = briefing;
    briefing = null;
    return {
      message: {
        customType: "mnemora-decisions",
        content: briefingContent(pending),
        display: true,
      },
    };
  });

  pi.on("session_start", async (_event, ctx) => {
    // Unit G5 (F3): the daemon may be a service whose own working directory is
    // not this project, so the session asks once for this project's canonical
    // scope and the client names it on every scoped request from then on. A
    // daemon that cannot answer (down, slow, no root) stores nothing and the
    // requests stay exactly as they were — no log line, no user-visible noise.
    surface?.dispose();
    surface = createSummarySurface({ client, ui: ctx.ui });
    const scope = await rememberScope();
    // F2: a session that could not name its scope asks for no briefing — the
    // daemon refuses an unnamed one instead of guessing the caller's project.
    briefing = scope === undefined ? null : await loadBriefing(scope);
    surface.refresh();
  });

  pi.on("session_shutdown", async (_event, ctx) => {
    surface?.dispose();
    surface = null;
    ctx.ui.setWidget(WIDGET_ID, undefined);
    ctx.ui.setStatus(STATUS_ID, OFFLINE_STATUS);
  });
}
