// Tool chrome (D19a/D23): one fact per surface, per-call only.
//
//   call   → 🧠 <verb> <first arg, <=32 chars>
//   result → ↳ ✓ saved #<id> · <n> written · dedup:<outcome> · <n> bridge
//            ↳ ✓ <n> hits · truncated          (reading tools with preview rows)
//            ↳ ✓ saved #<id>                    (legacy payload, no counters)
//            ↳ ⌁ offline · <reason>             (daemon stopped)
//            ↳ ⌁ timeout after <n>ms — …       (daemon busy, not gone)
//
// Totals never appear here: they belong to the widget (H1). Visual pass is
// deferred (D23), so the lines are plain text wrapped in a minimal pi
// `Component` ({ render(width), invalidate() }).

export const ARG_MAX = 32;

/**
 * First meaningful argument, whitespace-collapsed and trimmed to ARG_MAX —
 * `entity_id`/`entity` are the partnerships tool's own argument names, because
 * the call line shows the first argument a tool was given, whatever it is called.
 */
const ARG_KEYS = [
  "query",
  "text",
  "ids",
  "id",
  "fact_id",
  "candidate_id",
  "node_id",
  "entity_id",
  "entity",
  "path",
  "name",
];

export function summarizeArgs(args) {
  if (!args || typeof args !== "object") return "";
  for (const key of ARG_KEYS) {
    const value = args[key];
    if (value === undefined || value === null || value === "") continue;
    const rendered =
      Array.isArray(value)
        ? value.join(",")
        : typeof value === "object"
          ? JSON.stringify(value)
          : String(value);
    const collapsed = rendered.replace(/\s+/g, " ").trim();
    if (!collapsed) continue;
    const chars = [...collapsed];
    if (chars.length <= ARG_MAX) return collapsed;
    return `${chars.slice(0, ARG_MAX - 1).join("")}…`;
  }
  return "";
}

export function shortToolName(name) {
  return typeof name === "string" && name.startsWith("quipu_") ? name.slice("quipu_".length) : String(name);
}

export function formatCall(name, args) {
  const arg = summarizeArgs(args);
  return arg ? `🧠 ${shortToolName(name)} ${arg}` : `🧠 ${shortToolName(name)}`;
}

function writtenCount(counts) {
  if (typeof counts === "number") return counts;
  if (!counts || typeof counts !== "object") return undefined;
  return Object.values(counts).reduce((sum, value) => sum + (typeof value === "number" ? value : 0), 0);
}

export function formatResult(details) {
  if (!details || typeof details !== "object") return "↳ ✓ ok";
  if (details.timeout) return `↳ ⌁ ${details.error ?? "timeout"}`;
  if (details.offline) return `↳ ⌁ offline · ${details.error ?? "daemon unreachable"}`;

  const data = details.data && typeof details.data === "object" ? details.data : details;
  if (Array.isArray(data.rows)) {
    const count = data.rows.length;
    return `↳ ✓ ${count} ${count === 1 ? "hit" : "hits"}${data.truncated ? " · truncated" : ""}`;
  }

  const id = data.fact_id ?? data.id;
  const counts = writtenCount(data.counts_written);
  const dedup = typeof data.dedup_outcome === "string" ? data.dedup_outcome : undefined;
  const bridge = typeof data.bridge_edges === "number" ? data.bridge_edges : undefined;

  const base = id === undefined ? "↳ ✓ done" : `↳ ✓ saved #${id}`;
  if (counts === undefined && dedup === undefined && bridge === undefined) return base;

  const parts = [base];
  if (counts !== undefined) parts.push(`${counts} written`);
  if (dedup !== undefined) parts.push(`dedup:${dedup}`);
  if (bridge !== undefined) parts.push(`${bridge} bridge`);
  return parts.join(" · ");
}

function truncateLine(text, width) {
  if (!Number.isFinite(width) || width <= 0) return text;
  const chars = [...text];
  if (chars.length <= width) return text;
  return `${chars.slice(0, Math.max(0, width - 1)).join("")}…`;
}

/** Minimal pi TUI component for one immutable text line. */
export function createTextComponent(text) {
  return {
    render(width) {
      return [truncateLine(text, width)];
    },
    invalidate() {},
  };
}

/** pi `renderCall` slot for a tool name. */
export function callRenderer(name) {
  return (args) => createTextComponent(formatCall(name, args));
}

/** pi `renderResult` slot: the chrome reads only `result.details`. */
export function resultRenderer() {
  return (result) => createTextComponent(formatResult(result?.details));
}
