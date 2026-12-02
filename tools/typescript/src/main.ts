/**
 * Mnemora-Quipu — pi extension entry (independent pi-package, D20).
 *
 * Usage
 *   • Install: `pi install npm:mnemora-quipu@0.1.0`, or add
 *     `"mnemora-quipu"` to the `packages` array in `~/.pi/agent/settings.json`.
 *     The daemon and its data live in `~/.mnemora/`; nothing is written inside
 *     harness-owned trees (D20).
 *   • Run the daemon first: `mnemora daemon` (HTTP 127.0.0.1:7461; override the
 *     extension's target with `MNEMORA_QUIPU_URL`).
 *   • Tools: quipu_brief · quipu_capture · quipu_link · quipu_search ·
 *     quipu_graph_query · quipu_trace · quipu_review · quipu_code_map ·
 *     quipu_sync · quipu_status · quipu_lifecycle.
 *   • TUI: per-call chrome on tool rows (🧠 / ↳), a totals-only sidebar widget
 *     that appears only while the daemon is degraded or offline, plus a
 *     health-aware footer chip (`🧠 Mnemora Quipu · Online`, `🧠 Mnemora Quipu ·
 *     degraded: <check>`, `🧠 Mnemora Quipu · offline`, setWidget/setStatus, D21)
 *     that turns into `🧠 Mnemora Quipu · Online 🟢` for ~0.7 s after every
 *     interaction the daemon answered. Also the
 *     `/quipu` panel (also `ctrl+q`) with keys ↑↓ / ↵ / e / s / q (D23).
 *     `/quipu doctor` renders the daemon's eight `/doctor` checks on demand
 *     (↑↓ / q); it is never polled on a routine refresh.
 *   • MCP for external agents: `mnemora-quipu-mcp` (dist/mcp.js) speaks stdio
 *     JSON-RPC against the same daemon.
 *
 * Implementation note: the shipped entry re-exports the plain-ESM modules in
 * `src/*.js`. Pi loads this TypeScript entry through jiti, while the unit
 * tests run the same `.js` modules directly under `node --test` without a
 * build step (only the hand-written `types.d.ts` shim documents the shapes).
 */
export { default } from "./main.js";
