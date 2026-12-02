// Daemon HTTP client (D1/D18): one JSON endpoint map for both the pi extension
// and the MCP stdio server. The Rust daemon (port 7461, D27-PA10) is not built
// yet, so every call resolves — never throws — and a stopped daemon is a
// first-class `offline` result the chrome/widget can render.
//
// No error caching and no payload caching: the next event retries on its own
// (freshness over staleness, D25).

/** @typedef {import("./types.d.ts").DaemonResult} DaemonResult */

const DEFAULT_BASE_URL = "http://127.0.0.1:7461";

/** The frozen endpoint map (D1). `{id}` is substituted by the client. */
export const ENDPOINTS = Object.freeze({
  summary: "/summary",
  capture: "/capture",
  link: "/link",
  search: "/search",
  trace: "/trace/{id}",
  graphQuery: "/graph/query",
  sync: "/sync",
  review: "/review",
  status: "/status",
});

function queryString(query) {
  if (!query) return "";
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(query)) {
    if (value === undefined || value === null || value === "") continue;
    params.set(key, Array.isArray(value) ? value.join(",") : String(value));
  }
  const serialized = params.toString();
  return serialized ? `?${serialized}` : "";
}

/**
 * @param {{ baseUrl?: string, timeoutMs?: number, fetchImpl?: typeof fetch }} [options]
 */
export function createDaemonClient(options = {}) {
  const baseUrl = (options.baseUrl ?? process.env.MNEMORA_QUIPU_URL ?? DEFAULT_BASE_URL).replace(/\/+$/, "");
  const timeoutMs = options.timeoutMs ?? 2000;
  const fetchImpl = options.fetchImpl ?? ((...args) => globalThis.fetch(...args));

  async function request(method, path, { query, body } = {}) {
    const url = `${baseUrl}${path}${queryString(query)}`;
    try {
      const response = await fetchImpl(url, {
        method,
        headers: body === undefined ? undefined : { "content-type": "application/json" },
        body: body === undefined ? undefined : JSON.stringify(body),
        signal: AbortSignal.timeout(timeoutMs),
      });
      const text = await response.text();
      let data = null;
      if (text.length > 0) {
        try {
          data = JSON.parse(text);
        } catch {
          return { ok: false, offline: false, status: response.status, error: `invalid JSON from ${path}` };
        }
      }
      if (!response.ok) {
        return { ok: false, offline: false, status: response.status, error: `HTTP ${response.status} ${path}`, data };
      }
      return { ok: true, data };
    } catch (error) {
      // fetch-level rejection: nothing listening, DNS failure, timeout abort.
      return { ok: false, offline: true, error: error?.message ?? "daemon unreachable" };
    }
  }

  return {
    baseUrl,
    request,
    /** GET /summary — widget/brief snapshot (totals only, H1). */
    summary: (query) => request("GET", ENDPOINTS.summary, { query }),
    /** POST /capture — curated capture (What/Why/Where, D9). */
    capture: (body) => request("POST", ENDPOINTS.capture, { body }),
    /** POST /link — the sole bridge author (D24-H3). */
    link: (body) => request("POST", ENDPOINTS.link, { body }),
    /** GET /search — preview rows + ids first (D28-P1). */
    search: (query) => request("GET", ENDPOINTS.search, { query }),
    /** GET /trace/{id} — provenance + freshness verdict (D25). */
    trace: (id, query) => request("GET", ENDPOINTS.trace.replace("{id}", encodeURIComponent(String(id))), { query }),
    /** GET /graph/query — bounded traversal (D13 caps). */
    graphQuery: (query) => request("GET", ENDPOINTS.graphQuery, { query }),
    /** POST /sync — filesystem-first code/evidence sync (D13/D27-PA4). */
    sync: (body) => request("POST", ENDPOINTS.sync, { body }),
    /** POST /review — typed review candidates and lifecycle transitions (D11/D27-PA7). */
    review: (body) => request("POST", ENDPOINTS.review, { body }),
    /** GET /status — daemon health/scope/model info. */
    status: (query) => request("GET", ENDPOINTS.status, { query }),
  };
}
